# Adversarial Review: `meep_rust_rewrite`

**Baseline verification (run against `/tmp` target dir so the repo stayed untouched):**
- `cargo test --offline`: **11/11 passed**, 0 compiler warnings.
- `cargo clippy --offline --all-targets`: **1 warning** (`clippy::io_other_error` at `src/audio.rs:55`).
- **Scope note:** The Rust code is clearly written for tight behavioral parity with `musicbot.py`. Where an issue was inherited from Python (or looks like intentional bug-for-bug parity), it is explicitly marked below so the next agent can decide whether to fix or preserve it.

---

## High Severity

### 1. Unconditional `manager.join()` on every `.play` + ghost-reconnect race after `.stop`
- **Where:** `src/main.rs:469-539` (`process_requests`)
- **Failure modes:**
  1. `process_requests` calls `manager.join(guild, request.voice)` on **every** `.play`, even when `previous_channel == Some(request.voice)` (unlike `musicbot.py:110-113`, which skips rejoining when already in the caller's channel). Any transient rejoin timeout triggers fallback recovery and can kill active playback via `p.state.stop()` + `manager.remove(guild)`.
  2. **Ghost-reconnect race:** On join error, line 507 checks `epoch == request.epoch`, then awaits `send(...)` on line 511, and then calls `manager.join(guild, previous)` on line 514 **without re-checking `epoch`**. If a user runs `.stop` while line 511 is awaiting Discord HTTP, line 514 reconnects the bot back into voice after `.stop` already disconnected it.
  3. On join success, if `.stop` bumped `p.epoch` before line 499 (`if p.epoch == request.epoch`), the code skips storing `p.session` but leaves the newly joined voice connection dangling instead of calling `manager.remove(guild)`.
- **Fix:** Short-circuit `manager.join` when `previous_channel == Some(request.voice)` and the call is connected; re-check `epoch` immediately before fallback `manager.join(guild, previous)` and tear down the call if `epoch` changed during a join.

### 2. `start_track` errors strand the queue and leave the bot parked in voice forever
- **Where:** `src/main.rs:288-309` (`start_track`)
- **Failure mode:** If `audio::spawn(...)` fails (bad `FFMPEG_EXECUTABLE`, spawn failure, resource limit) or `manager.get(guild)` returns `None`, `start_track` sets `current = None`, bumps `generation`, and returns without advancing or disconnecting. Remaining tracks in `player.state.queue` sit stranded (no completion event will ever fire), the bot stays connected silently in voice, and presence is never reset. Worse, on the next `.play C`, `process_requests` pushes `C` to the back and pops the stranded front track `B` instead—never telling the user `C` was queued.
- **Fix:** On `audio::spawn` failure, either trigger `advance()` (with a loop-breaker so a broken `ffmpeg` binary cannot infinite-loop through the queue) or disconnect and reset presence when nothing can be started.

### 3. `extract_track` overwrites a valid best audio/thumbnail URL with `None`
- **Where:** `src/model.rs:79-84` and `src/model.rs:94-110`
- **Failure mode:**
  ```rust
  if best.is_none() || abr > best_abr {
      best = format.get("url").and_then(|v| v.as_str());
      best_abr = abr;
  }
  ```
  If format #1 has `abr: 128` and a valid `url`, and format #2 has `abr: 256` with a missing/null `url`, `abr > best_abr` is true and **`best` is overwritten with `None`**, causing `extract_track` to fail with `"No playable audio format found."` despite having a valid format. The exact same bug exists in the thumbnail loop (a higher-area thumbnail missing `url` wipes out a valid smaller thumbnail).
- **Fix:** Filter `let Some(url) = ...filter(|s| !s.is_empty()) else { continue; };` **before** comparing `abr > best_abr` / `n > area`. Add unit tests covering higher-`abr`/higher-area entries with missing `url`.

### 4. SSRF and local-file read risk via unvalidated `.play` queries (`yt-dlp` + `ffmpeg`)
- **Where:** `src/main.rs:181-213` (`resolve`), `src/audio.rs:74-98` (`spawn`)
- **Failure mode:** `resolve()` uses `--` before `query` (blocking CLI flag injection), but `--default-search ytsearch` only applies when `query` is not a URL. Any Discord user can run `.play http://127.0.0.1:...`, `.play http://169.254.169.254/...`, or pass schemes that `yt-dlp`/`ffmpeg` accept (`file://`, `concat:`, `pipe:`, etc.). `ffmpeg` has no `-protocol_whitelist`, and `Track.url` is not scheme- or host-validated. *(Also present in `musicbot.py`.)*
- **Fix:** Validate `Track.url` is `http://` or `https://` (and reject loopback/link-local/private targets if untrusted users can invoke `.play`), pass `-protocol_whitelist https,http,tls,tcp` to `ffmpeg`, and consider restricting `yt-dlp` to `--allowed-extractors youtube,youtube:search` if YouTube-only is intended.

### 5. Duplicate `check_updates` execution on startup (Tokio `interval` immediate tick)
- **Where:** `src/main.rs:802-817` (`Bot::ready`)
- **Failure mode:** `tokio::time::interval(Duration::from_secs(6 * 3600))` resolves its **first** `.tick().await` immediately at `t = 0`. Because `ready()` spawns that loop and then immediately calls `check_updates(&ctx, &self.notifications).await` on line 817, startup runs two concurrent GitHub fetches (and double-notifies if any channels are subscribed).
- **Fix:** Use `tokio::time::interval_at(Instant::now() + period, period)` (or consume the first tick before entering the loop).

### 6. Incomplete cleanup on voice kick (`voice_state_update`) and `guild_delete`
- **Where:** `src/main.rs:743-797`
- **Failure modes:**
  1. `voice_state_update` bails out if `old` is `None` (line 771), so if the bot is kicked from voice before the voice-state cache entry is populated (or after a reconnect), the kick is ignored.
  2. When `voice_state_update` *does* run, it calls `player.cancel_session()` but **never calls `manager.remove(guild)`** and **never resets bot presence**, leaving a stale Songbird `Call` and a stuck "Now playing" status.
  3. `guild_delete` drops `Player` from `self.players`, but never calls `manager.remove(incomplete.id)` to tear down Songbird's voice driver for that guild.
- **Fix:** Call `manager.remove(guild).await` and reset presence on forced disconnect / `guild_delete`, and handle `old == None` when `new.user_id == bot_id && new.channel_id.is_none()`.

### 7. No graceful `SIGTERM`/`SIGINT` shutdown
- **Where:** `src/main.rs:685-739`, `Cargo.toml:17`
- **Failure mode:** `tokio` does not enable the `signal` feature and `main()` has no shutdown handler. Under systemd (`systemctl stop` / `SIGTERM`), the process exits abruptly without shutting down `shard_manager`, leaving voice channels cleanly, or letting `kill_on_drop` terminate active `ffmpeg`/`yt-dlp` child processes.
- **Fix:** Enable Tokio's `signal` feature, listen for `ctrl_c` and `SIGTERM`, abort workers, remove active Songbird calls, and call `shard_manager.shutdown_all().await`.

---

## Medium Severity

### 8. Holding the per-guild `Player` mutex across network/voice `.await` calls
- **Where:** `src/main.rs:335-342`, `src/main.rs:388-392`, `src/main.rs:1030-1084`
- **Issue:** `player.lock().await` is held across `call.lock().await`, `manager.remove(guild).await`, and `shard_manager.runners.lock().await` (inside `Player::update_presence`). If Discord voice teardown stalls or times out, every command in that guild (`.queue`, `.nowplaying`, `.stop`, `.play`) hangs behind the mutex. Also, `Player::update_presence` locks the global `shard_manager.runners` mutex for no clear reason while other call sites simply use `ctx.set_activity(...)` (`presence()`).
- **Also in `.skip`:** On line 1069, `p.cancel_session()` wipes state *before* `manager.remove(guild).await` (line 1070); if `remove()` fails, the bot remains connected to voice while `Player` has forgotten the session.
- **Fix:** Mutate `Player` state under a brief lock, release it before `manager.remove(guild).await`, and unify presence updates on `ctx.set_activity(...)`.

### 9. Pre-resolved YouTube stream URLs can expire and drop `yt-dlp` HTTP headers
- **Where:** `src/model.rs:60-120`, `src/audio.rs:74-93`
- **Issue:** `Track` stores only the direct CDN `url`, discarding `http_headers` (`User-Agent`, cookies, etc.) that `yt-dlp` emits for formats that require them, and resolving the stream URL at enqueue time rather than playback time means queued tracks (or long-looped tracks) will hit HTTP 403 once YouTube's signed URL expires. *(Inherited from `musicbot.py`.)*
- **Fix:** Pass `http_headers` to `ffmpeg` via `-headers`, and ideally store the original webpage/video URL to re-resolve fresh stream URLs on playback/retry if expired.

### 10. FFmpeg diagnostics swallowed + mixer-thread heap allocations on underrun
- **Where:** `src/audio.rs:44-52`, `src/audio.rs:105-108`
- **Issues:**
  1. FFmpeg `stderr` is piped straight into `tokio::io::sink()`, so real failures (HTTP 403, TLS error, missing codec, bad path) only surface as `"FFmpeg exited with exit status: 1"` with nothing useful in `musicbot.log`.
  2. Line 107 (`let _ = tokio::io::sink().shutdown().await;`) constructs a brand-new `Sink` and shuts it down—dead code.
  3. On every `TryRecvError::Empty` underrun, line 50 allocates a fresh `vec![0; FRAME]` (7,680 bytes) on the real-time mixer thread.
- **Fix:** Capture a bounded tail (e.g. last 2 KB) of `stderr` for error logging, remove line 107, and zero-fill `out` directly (or reuse a static zero slice) instead of allocating on underrun.

### 11. Volume parity mismatch (`100%` vs `50%` default) and reset on every track/loop
- **Where:** `src/main.rs:310`, `src/main.rs:931-944`
- **Issue:** `discord.py`'s `PCMVolumeTransformer` defaults to `0.5` (50%), whereas Songbird's `Track::new(input)` defaults to `1.0` (100% — twice as loud). In addition, `.volume` only updates the current `TrackHandle` and is lost as soon as the track loops or advances.
- **Fix:** Store `volume: f32` on `GuildState` (default `0.5` if matching Python, or `1.0` intentionally) and apply it to every newly created `Track` in `start_track`.

### 12. Discord 2,000-character limit breaks `.queue` and verbose `yt-dlp` errors
- **Where:** `src/main.rs:204-209`, `src/main.rs:951-958`
- **Issue:** A long queue (~40+ songs) or a verbose `yt-dlp` stderr dump will exceed Discord's 2,000-character message limit, causing `channel.say` to fail with HTTP 400 and `report_send_failure` to replace it with a generic error.
- **Fix:** Truncate `.queue` output cleanly (e.g. show first N tracks + `...and X more`) and cap `yt-dlp` stderr snippets before sending.

### 13. Accumulating `DriverDisconnect` handlers & unbounded `Bot::players` map
- **Where:** `src/main.rs:402-434`, `src/main.rs:487-496`
- **Issue:**
  1. Each time `session_id` rotates on an existing `Call`, `call.add_global_event(CoreEvent::DriverDisconnect, ...)` appends another handler without removing previous ones.
  2. Every guild that runs *any* playback command (even `.queue` or `.stop` while idle) permanently allocates a `Player` entry and background mailbox task in `Bot::players` until `guild_delete`.
- **Fix:** Register one persistent `DriverDisconnect` handler per `Call` (looking up the current `epoch`/`session` from `Player`), and avoid inserting into `Bot::players` for read-only commands (`.queue`, `.nowplaying`, `.stop` when absent).

### 14. Deployment, repo hygiene, and runtime dependency gaps
- **Where:** `install.sh:171-246`, `README.md`, `src/main.rs:840`, `src/commands.rs:2`, repo root
- **Issues:**
  1. **`yt-dlp` hidden dependency:** `install.sh:180` only installs `yt-dlp` inside `musicbot-venv`, not globally. Running the Rust binary without `musicbot-venv/bin` on `PATH` will fail at `Command::new("yt-dlp")`. Adding a `YTDLP_EXECUTABLE` env override (mirroring `FFMPEG_EXECUTABLE`) and updating `install.sh` / `README.md` avoids a broken deploy.
  2. **No `.gitignore`:** Running `cargo build` or creating `.env` / `musicbot.log` risks committing `target/`, `DISCORD_TOKEN` secrets, and logs.
  3. **Version string duplicated in 3 places:** `Cargo.toml:3`, `src/commands.rs:2`, and hardcoded literally in `src/main.rs:840` (`"**Version 1.5.1 (Current)**"` instead of using `VERSION` / `env!("CARGO_PKG_VERSION")`).
  4. **Unbounded `musicbot.log`:** Opened in append mode forever with no rotation, duplicating everything systemd already sends to journald via stderr.

---

## Low Severity & Parity-vs-Bug Decisions

15. **Literal `\\n` in update notifications** (`src/main.rs:608`, `src/main.rs:665-666`): Discord users see literal `\n\n` instead of line breaks. Inherited from `musicbot.py:433-436` — decide whether to fix or keep bug-for-bug parity.
16. **Intentional `discord.py` quirks adding complexity:** ~120 lines of `discord.py` quote/Unicode-digit parsing in `src/commands.rs:37-158` and fake Python `AttributeError` DM messages in `src/main.rs:136-145`. Keep only if an automated parity test suite requires them; otherwise simplify and return a clean `"❌ This command can only be used in a server."` in DMs.
17. **Over-broad gateway intents** (`src/main.rs:718-720`): `GatewayIntents::non_privileged()` subscribes to all non-privileged events (and redundantly ORs `GUILD_VOICE_STATES`). Narrow to `GUILDS | GUILD_VOICE_STATES | GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT`.
18. **Minor code hygiene:**
    - `src/commands.rs:161`: `latest_version()` recompiles its `Regex` on every call; use `LazyLock` (already used at line 142).
    - `src/commands.rs:165-172`: `newer()` doesn't zero-pad shorter version tuples (`"1.5.1.0" > "1.5.1"` evaluates `true`, unlike Python's padded comparison).
    - `src/commands.rs:1`: `HELP` omits `.checkupdate`, `.updatenotify`, and `.noupdatenotify` (inherited from `musicbot.py`).
    - `src/audio.rs:47`, `src/audio.rs:54`, `src/audio.rs:142`, `src/main.rs:266`: `.lock().unwrap()` can panic on lock poisoning inside audio/event callbacks; prefer `.unwrap_or_else(|e| e.into_inner())`.
    - `src/audio.rs:55`: Replace `io::Error::new(io::ErrorKind::Other, ...)` with `io::Error::other(...)` (fixes the only Clippy warning).
    - `src/audio.rs:193-201`: Test hardcodes `/usr/bin/true` and `/usr/bin/false` (non-portable across some Linux distros/containers where they live in `/bin/`) and relies on a racy `sleep(100ms)`.
    - `src/main.rs:846-864`: `.ping` reports `0ms` before the first shard heartbeat ACK arrives instead of indicating pending/unknown latency.

---

## Suggested Fix Order for the Other Agent
1. Fix **#3** (`extract_track`), **#1** (join short-circuit + epoch race), **#2** (`start_track` failure recovery), and **#5** (startup `interval` double-check) — all small, high-impact correctness bugs with clear unit-test coverage.
2. Fix **#6** (`voice_state_update` / `guild_delete` cleanup), **#7** (graceful shutdown), **#8** (mutex scope), and **#10** (`ffmpeg` stderr capture + Clippy warning).
3. Harden **#4** (URL/protocol restrictions), **#11** (persisted volume + default), **#12** (2,000-char truncation), and **#14** (`.gitignore`, single-source `VERSION`, `YTDLP_EXECUTABLE`, `install.sh`/`README.md`).
4. Decide explicitly on parity-vs-fix for **#15** (`\\n`) and **#16** (`discord.py` quirks).
