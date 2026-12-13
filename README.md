# Meep

A fast, Rust-powered Discord music bot with per-guild queues, buffered audio streaming, update checks, and a distro-agnostic one-shot Linux installer.

**Current Version: 2.0.0**

## Overview

Meep streams audio from YouTube via `yt-dlp` and `ffmpeg`, manages per-server playback queues and loops, and keeps you notified when new releases are published. Originally written in Python, Meep now runs as a compiled Rust binary built on `serenity` (0.12), `songbird` (0.6.1), `tokio`, and `symphonia` (PCM).

---

## Features

### Music Playback
- YouTube search and playback via `yt-dlp` + an asynchronous, bounded `ffmpeg` PCM pipeline
- Per-server queue management with automatic disconnect when the queue finishes
- Embedded YouTube thumbnail art when a track starts or loops
- `.skip` (when only the current track is playing, `.skip` stops and disconnects just like `.stop`), `.pause`, `.resume`, and `.stop` controls
- Volume control (`0–100%`) and single-track `.loop` / `.unloop`
- Dynamic Discord activity presence updates

### Update & Version Info
- Automatic GitHub `CHANGELOG.md` check on startup and every 6 hours
- Opt-in per-channel update notifications (`.updatenotify` / `.noupdatenotify`)
- Manual `.checkupdate`, `.changelog`, and `.version` commands

### Operations
- Distro-agnostic one-shot installer (`install.sh`) supporting major Linux package managers
- Automatic service setup for live `systemd` or `OpenRC` (with a standalone PID-file fallback)
- Build-before-stop `./update.sh` script for zero-downtime builds
- Dual output logging to `stderr` (captured by `journalctl`/service logs) and `musicbot.log`

---

## Commands

**Playback:**
- `.play <query>` — Search YouTube and play (or queue) the top result
- `.skip` — Skip the current track (stops and disconnects if nothing else is queued)
- `.stop` — Stop playback, clear the queue, and leave the voice channel
- `.pause` — Pause playback
- `.resume` — Resume playback

**Queue Management:**
- `.queue` — Show the current queue
- `.clear` — Clear the queue
- `.nowplaying` — Show the current track

**Settings:**
- `.volume <0-100>` — Set volume
- `.loop` — Enable loop (repeat the current song)
- `.unloop` — Disable loop

**Updates & Info:**
- `.checkupdate` — Manually check GitHub for updates
- `.updatenotify` — Enable update notifications in the current channel
- `.noupdatenotify` — Disable update notifications in the current channel
- `.changelog` — Show the bot changelog from GitHub
- `.version` — Show the current bot version
- `.ping` — Check bot Gateway latency

**Utility:**
- `.help` — Show the command list

---

## Quick Installation (Linux — Distro-Agnostic)

### Option 1: One-Shot Installer (`install.sh`)

`install.sh` detects your package manager via `PATH` (`apt-get` for Debian/Ubuntu/Proxmox, `dnf`/`yum` for Fedora/RHEL/Rocky/Alma, `pacman` for Arch/Manjaro, `zypper` for openSUSE, `apk` for Alpine, `xbps-install` for Void, or a `PATH` tool check on other distros) and installs everything needed to build and run Meep.

**Remote one-shot install:**
```bash
curl -fsSL https://raw.githubusercontent.com/ghcr96/meep_rust_rewrite/main/install.sh | bash
```

**Unattended / non-interactive install:**
```bash
curl -fsSL https://raw.githubusercontent.com/ghcr96/meep_rust_rewrite/main/install.sh -o install.sh
DISCORD_TOKEN="your_discord_bot_token_here" bash install.sh -y
```

**In-place install from a cloned repository:**
```bash
git clone https://github.com/ghcr96/meep_rust_rewrite.git meep-bot
cd meep-bot
bash ./install.sh
```

**Useful `install.sh` flags:**
- `--dir <path>` (or `MEEP_DIR`) — Custom install directory (defaults to in-place inside a `meep` repo, `/opt/meep-bot` as root, or `~/meep-bot` otherwise)
- `--repo <url>` / `--branch <name>` (or `MEEP_GIT_REPO` / `MEEP_GIT_BRANCH`) — Custom Git remote or branch
- `--token <token>` (or `DISCORD_TOKEN`) — Pre-populate `DISCORD_TOKEN` in `.env`
- `--ffmpeg <path>` (or `FFMPEG_EXECUTABLE`) — Custom `ffmpeg` executable path in `.env`
- `--dedicated-user` — Create and run the service under a dedicated non-login `meep` system user (optional; by default the service runs as the invoking user, suitable for a dedicated LXC/container)
- `--service-user <name>` (or `MEEP_SERVICE_USER`) — Run the service under a specific system user (created if it does not exist)
- `--no-service` — Skip `systemd` / `OpenRC` service registration
- `--no-start` — Enable the service without starting it immediately
- `-y`, `--non-interactive` — Run without prompts
- `-v`, `--verbose` — Stream full command output instead of the quiet progress UI
- `--dry-run` — Print detected environment and planned steps without modifying the system
- `-h`, `--help` — Show installer help

**What `install.sh` does:**
1. Installs native build and runtime dependencies (C compiler, `pkg-config`, `cmake`, `libopus` dev headers, `git`, `curl`, and `ffmpeg`)
2. Clones (or updates) the repository into the target directory (skipping `git pull` on dirty in-place checkouts)
3. Installs or links a working `yt-dlp` binary into `bin/yt-dlp`
4. Installs or updates Rust (`>= 1.85.0`) via `rustup`
5. Compiles `cargo build --release` and installs the binary to `bin/meep`
6. Creates and secures `.env` (`chmod 600`) without overwriting an existing `.env`
7. Registers and enables `meep-bot` on live `systemd` or `OpenRC` (when active)
8. Generates `./start.sh`, `./stop.sh`, `./status.sh`, `./logs.sh`, and `./update.sh`

### Option 2: Manual Build & Run

**Prerequisites:**
- **Rust 1.85.0+** (`rustup`)
- **C toolchain, `cmake`, `pkg-config`, and `libopus` dev headers** (for building `libopus_sys` / `songbird`)
- **`ffmpeg`**
- **`yt-dlp`** on `PATH`
- **`git`**
- **Discord Bot Token** (from the Discord Developer Portal)

**Steps:**
1. Clone the repository:
   ```bash
   git clone https://github.com/ghcr96/meep_rust_rewrite.git meep-bot
   cd meep-bot
   ```
2. Configure `.env`:
   ```bash
   cat > .env << 'EOF'
   DISCORD_TOKEN=your_discord_bot_token_here
   # Optional: override ffmpeg path if not on PATH
   # FFMPEG_EXECUTABLE=/custom/path/to/ffmpeg
   EOF
   chmod 600 .env
   ```
3. Build and run:
   ```bash
   cargo build --release
   ./target/release/meep
   ```

---

## Configuration

### Environment Variables (`.env`)
- `DISCORD_TOKEN` *(required)* — Bot token from the Discord Developer Portal.
- `FFMPEG_EXECUTABLE` *(optional)* — Path to `ffmpeg` binary (defaults to `ffmpeg` resolved via `PATH`).
- Ensure `yt-dlp` is available on `PATH` (handled automatically by `install.sh` via `<dir>/bin`, which is prepended to `PATH` in the generated services and scripts).

### Discord Developer Portal Setup
1. Enable **Message Content Intent** under **Bot → Privileged Gateway Intents** so `.` commands are received.
2. Invite the bot with permissions to **Connect**, **Speak**, **Send Messages**, and **Embed Links**.

### Forking / Custom Changelog URL
If you fork this repository and want `.checkupdate` / `.changelog` / auto-update notifications to track your fork, update `CHANGELOG_URL` in [src/commands.rs](src/commands.rs).

---

## Management & Services

The installer generates wrapper scripts in your install directory that work across `systemd`, `OpenRC`, and standalone PID-file (`meep.pid`) setups:

```bash
./start.sh     # Start the bot
./stop.sh      # Stop the bot
./status.sh    # Check bot status
./logs.sh      # Tail live logs
./update.sh    # Pull updates, build release binary first, update yt-dlp, and restart
```

> `./update.sh` runs `cargo build --release` **before** stopping the running service, so a failed build won't take the live bot offline.

### Direct Service Commands

**systemd:**
```bash
sudo systemctl start meep-bot
sudo systemctl stop meep-bot
sudo systemctl restart meep-bot
sudo systemctl status meep-bot
sudo journalctl -u meep-bot -f
```

**OpenRC (Alpine / Gentoo / Artix):**
```bash
sudo rc-service meep-bot start
sudo rc-service meep-bot stop
sudo rc-service meep-bot restart
sudo rc-service meep-bot status
```

---

## Project Structure

```text
meep/
├── Cargo.toml            # Rust package manifest and dependencies
├── Cargo.lock            # Locked dependency versions
├── src/
│   ├── main.rs           # Discord client, event handlers, guild player & commands
│   ├── audio.rs          # Bounded async FFmpeg PCM reader for Songbird
│   ├── commands.rs       # Command parser, version comparison, changelog formatter
│   └── model.rs          # Track, GuildState, completion state machine, yt-dlp parser
├── install.sh            # Distro-agnostic Linux one-shot installer
├── CHANGELOG.md          # Release history
├── README.md             # This file
└── LICENSE               # GNU GPL v3.0 license
```

When installed with `install.sh`, the target directory also contains:
- `bin/meep` — Compiled release binary
- `bin/yt-dlp` — Standalone (or linked) `yt-dlp` executable
- `.env` — Runtime environment variables (`chmod 600`)
- `start.sh`, `stop.sh`, `status.sh`, `logs.sh`, `update.sh` — Management scripts
- `install.log` — Installer execution log created by `install.sh`
- `musicbot.log` — Append-only runtime log created when the bot starts

---

## Development & Testing

```bash
cargo test
cargo clippy --all-targets
```

---

## Logging & Troubleshooting

Meep logs to both `stderr` and `musicbot.log` in the working directory:
```bash
./logs.sh                           # Auto-selects journalctl or musicbot.log
tail -f musicbot.log                # Follow log file directly
sudo journalctl -u meep-bot -f      # Follow systemd journal
```

- **Bot connects but ignores `.play` / `.help`:** Verify **Message Content Intent** is enabled in the Discord Developer Portal and `DISCORD_TOKEN` in `.env` is valid.
- **`ffmpeg` not found during install or playback:** On RHEL/Fedora/openSUSE, third-party repos (RPM Fusion or Packman) may be required for `ffmpeg`. Install `ffmpeg` or set `FFMPEG_EXECUTABLE=/path/to/ffmpeg` in `.env`.
- **`yt-dlp` errors or outdated YouTube extractors:** Ensure `bin/yt-dlp` (or `yt-dlp` on `PATH`) is up to date (`./bin/yt-dlp -U`, or update via your system package manager if symlinked).
- **Build fails during `cargo build --release`:** Confirm `rustc --version` is `1.85.0` or newer and that `cmake`, `pkg-config`/`pkgconf`, a C/C++ compiler, and `libopus` development headers are installed.
- **Service won't start after install:** Make sure `DISCORD_TOKEN` is populated in `.env`, then run `./start.sh` and check `./logs.sh`.

---

## License

This project is licensed under the **GNU General Public License v3.0 (GPL-3.0)** — see the [LICENSE](LICENSE) file for details.
