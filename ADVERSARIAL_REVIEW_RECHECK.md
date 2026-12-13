# Adversarial Review Re-Check: `meep_rust_rewrite`

**Build & test re-check (run against `/tmp` target dir):**
- `cargo test --offline`: **15/15 passed** (+4 new tests, 0 compiler warnings).
- `cargo clippy --offline --all-targets`: **0 warnings** (down from 1).
- Only `src/audio.rs`, `src/main.rs`, and `src/model.rs` were edited; `Cargo.toml`, `src/commands.rs`, `install.sh`, and `README.md` are unchanged.

---

## Fixed
- **#2 — `start_track` failure recovery:** Fixed at `src/main.rs:366-479` (`start_track` + `startup_failure_next`, with test `startup_failure_advances_queue_without_repeating_loop`). Also cleans up the voice connection if the initial `resolve()` fails (`src/main.rs:760-776`).
- **#3 — `extract_track` overwriting valid URLs with `None`:** Fixed at `src/model.rs:79-85` and `src/model.rs:107-113`, with test `ignores_unusable_urls_before_ranking`.
- **#10 — FFmpeg stderr, dead code, underrun allocs, Clippy warning:** All fixed in `src/audio.rs:41-56`, `src/audio.rs:102-115`, `src/audio.rs:142-160`, `src/audio.rs:167-168` (bounded 2 KB stderr tail logged on error, dead `sink().shutdown()` removed, `self.frame.fill(0)` reuses buffer, `io::Error::other` fixes Clippy, plus new `dropping_source_kills_and_reaps_producer` test).
- **#18 (partial):** Clippy `io_other_error` is gone (`src/audio.rs:52`), and the racy `sleep(100ms)` in `buffered_reader_reports_eof_and_child_failure` was replaced with a timeout poll (`src/audio.rs:212-227`).

---

## Partially Fixed (Remaining / New Edge Cases)
- **#1 — Voice rejoin & `.stop` race:**
  - Same-channel rejoin short-circuit (`src/main.rs:686-692`) and post-`send()` epoch check (`src/main.rs:711-713`) are **fixed**.
  - **Remaining edge case:** If `.stop` runs while `manager.join(...)` is in flight (`src/main.rs:698-703` or `src/main.rs:719-724`), `track_call` sees `p.epoch != epoch`, returns `false`, and `continue`s without calling `manager.remove(guild)`—so a late-completing join can still leave a dangling voice connection.
- **#6 — `voice_state_update` & `guild_delete` cleanup:**
  - `guild_delete` (`src/main.rs:972-1008`), `voice_state_update` (`src/main.rs:1010-1084`), and `VoiceDisconnected` (`src/main.rs:310-337`) now call `manager.remove(...)` and reset presence, and `voice_state_update` no longer bails out when `old` is `None`.
  - **Two new edge cases introduced:**
    1. `guild_delete` (`src/main.rs:981-1007`) now holds the **global** `self.players.lock().await` across `player.lock().await`, `manager.remove(incomplete.id).await`, and `update_presence().await`, blocking every other guild during teardown (the previous version dropped `self.players` immediately after `.remove()`).
    2. In `voice_state_update` (`src/main.rs:1071-1077`), when `player.worker.is_some()` and `old` is `None`, `deferred_leave` is skipped because it reads `old.session_id` instead of falling back to `player.session`.

---

## Still Not Fixed

### High
- **#4** — SSRF / unvalidated URL schemes & missing `ffmpeg -protocol_whitelist` (`src/main.rs:244-276`, `src/audio.rs:71-95`).
- **#5** — Duplicate startup `check_updates` because Tokio's `interval` ticks immediately (`src/main.rs:1089-1105`).
- **#7** — No `SIGTERM`/`SIGINT` graceful shutdown (`Cargo.toml:17`, `src/main.rs:914-968`).

### Medium
- **#8** — `Player` mutex still held across `manager.remove().await` / `call.lock().await` / `runners.lock().await`, and `.skip` still calls `p.cancel_session()` before `manager.remove()` (`src/main.rs:1357-1362`); plus the new global `self.players` lock hold in `guild_delete` noted above.
- **#9** — Pre-resolved stream URLs still expire and drop `yt-dlp` `http_headers`.
- **#11** — Default volume is still `1.0` (vs Python's `0.5`) and volume resets on next track/loop (`src/main.rs:405`, `src/main.rs:1219-1232`).
- **#12** — Unbounded `.queue` (`src/main.rs:1234-1249`) and `yt-dlp` stderr (`src/main.rs:267-272`) can still exceed Discord's 2,000-char limit.
- **#13** — `DriverDisconnect` handlers still accumulate on session rotation (`src/main.rs:584-596`), and read-only commands still allocate permanent `Bot::players` entries + mailbox tasks.
- **#14** — Still no `.gitignore`, `install.sh`/`README.md` still target Python (with `yt-dlp` only in `musicbot-venv`), version `"1.5.1"` still hardcoded at `src/main.rs:1127`, and `musicbot.log` remains unbounded.

### Low / Parity
- **#15** (`\\n` in update notifications) & **#16** (`discord.py` quote/int parser & DM `AttributeError`) — unchanged (presumably kept intentionally for parity).
- **#17** — Still uses `GatewayIntents::non_privileged()` (`src/main.rs:947-949`).
- **#18 (remaining)** — `Regex::new` per call in `latest_version()` (`src/commands.rs:161`), unpadded `newer()` (`src/commands.rs:165-172`), `HELP` omitting update commands (`src/commands.rs:1`), `.lock().unwrap()` on `terminal` (`src/audio.rs:44`, `src/audio.rs:51`, `src/audio.rs:161`, `src/main.rs:355`), hardcoded `/usr/bin/true` & `/usr/bin/false` (`src/audio.rs:214-215`), and `.ping` returning `0ms` before first heartbeat (`src/main.rs:1132-1152`).

---

## Summary
The previous fixes resolved **#2, #3, #10**, most of **#1** and **#6**, and 2 items in **#18**, leaving **12 items** (including High **#4, #5, #7**) untouched—plus introduced the global `self.players` lock hold in `guild_delete` (`src/main.rs:981-1007`) and the `old == None` skip on `deferred_leave` (`src/main.rs:1071-1077`).
