#!/usr/bin/env bash
if [ -z "${BASH_VERSION:-}" ]; then
    exec bash "$0" "$@"
fi

set -euo pipefail

# Meep Discord Music Bot — Distro-Agnostic Linux One-Shot Installer
# Builds and configures the Rust `meep` binary and its runtime dependencies.

DEFAULT_GIT_REPO="https://github.com/ghcr96/meep_rust_rewrite.git"
MIN_RUST_VERSION="1.85.0"

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

print_status()  { printf '%b[INFO]%b %s\n' "${BLUE}" "${NC}" "$1"; }
print_success() { printf '%b[OK]%b %s\n' "${GREEN}" "${NC}" "$1"; }
print_warning() { printf '%b[WARN]%b %s\n' "${YELLOW}" "${NC}" "$1"; }
print_error()   { printf '%b[ERROR]%b %s\n' "${RED}" "${NC}" "$1" >&2; }

usage() {
    cat <<EOF
Usage: install.sh [OPTIONS]

Distro-agnostic one-shot installer for the Rust Meep Discord Music Bot.

Options:
  --dir <path>          Installation directory (default: in-place if run inside
                        the meep repo, else /opt/meep-bot as root or ~/meep-bot)
  --repo <url>          Git repository URL (default: ${DEFAULT_GIT_REPO})
  --branch <name>       Git branch or tag to clone
  --token <token>       Discord bot token for .env
  --ffmpeg <path>       Custom ffmpeg executable path for .env
  --dedicated-user      Create and run the service as a dedicated 'meep' system
                        user (optional; defaults to running as the invoking user)
  --service-user <name> Run the service as <name> (created if missing)
  --no-service          Skip systemd / OpenRC service installation
  --no-start            Install/enable service, but do not start it
  -y, --non-interactive Run without interactive prompts
  --dry-run             Detect environment and print planned actions only
  -h, --help            Show this help message and exit

Environment variables:
  MEEP_DIR, MEEP_GIT_REPO, MEEP_GIT_BRANCH, DISCORD_TOKEN, FFMPEG_EXECUTABLE,
  MEEP_SERVICE_USER
EOF
}

# ─── Configuration & Argument Parsing ─────────────────────────────────────────
MEEP_DIR="${MEEP_DIR:-}"
MEEP_DIR_EXPLICIT=0
if [ -n "${MEEP_DIR}" ]; then
    MEEP_DIR_EXPLICIT=1
fi
MEEP_GIT_REPO="${MEEP_GIT_REPO:-$DEFAULT_GIT_REPO}"
MEEP_GIT_BRANCH="${MEEP_GIT_BRANCH:-}"
DISCORD_TOKEN="${DISCORD_TOKEN:-}"
FFMPEG_EXECUTABLE="${FFMPEG_EXECUTABLE:-}"
SERVICE_USER="${MEEP_SERVICE_USER:-}"
USE_DEDICATED_USER=0
if [ -n "${SERVICE_USER}" ] && [ "${SERVICE_USER}" != "root" ]; then
    USE_DEDICATED_USER=1
fi
NO_SERVICE=0
NO_START=0
NON_INTERACTIVE=0
DRY_RUN=0

require_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        print_error "Option $1 requires a non-empty value."
        exit 1
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dir)
            require_arg "$@"
            MEEP_DIR="$2"
            MEEP_DIR_EXPLICIT=1
            shift 2
            ;;
        --dir=*)
            MEEP_DIR="${1#*=}"
            MEEP_DIR_EXPLICIT=1
            shift
            ;;
        --repo)
            require_arg "$@"
            MEEP_GIT_REPO="$2"
            shift 2
            ;;
        --repo=*)
            MEEP_GIT_REPO="${1#*=}"
            shift
            ;;
        --branch)
            require_arg "$@"
            MEEP_GIT_BRANCH="$2"
            shift 2
            ;;
        --branch=*)
            MEEP_GIT_BRANCH="${1#*=}"
            shift
            ;;
        --token)
            require_arg "$@"
            DISCORD_TOKEN="$2"
            shift 2
            ;;
        --token=*)
            DISCORD_TOKEN="${1#*=}"
            shift
            ;;
        --ffmpeg)
            require_arg "$@"
            FFMPEG_EXECUTABLE="$2"
            shift 2
            ;;
        --ffmpeg=*)
            FFMPEG_EXECUTABLE="${1#*=}"
            shift
            ;;
        --dedicated-user)
            SERVICE_USER="meep"
            USE_DEDICATED_USER=1
            shift
            ;;
        --service-user)
            require_arg "$@"
            SERVICE_USER="$2"
            if [ "${SERVICE_USER}" != "root" ]; then
                USE_DEDICATED_USER=1
            else
                USE_DEDICATED_USER=0
            fi
            shift 2
            ;;
        --service-user=*)
            SERVICE_USER="${1#*=}"
            if [ -z "${SERVICE_USER}" ]; then
                print_error "Option --service-user requires a non-empty value."
                exit 1
            fi
            if [ "${SERVICE_USER}" != "root" ]; then
                USE_DEDICATED_USER=1
            else
                USE_DEDICATED_USER=0
            fi
            shift
            ;;
        --no-service)
            NO_SERVICE=1
            shift
            ;;
        --no-start)
            NO_START=1
            shift
            ;;
        -y|--non-interactive)
            NON_INTERACTIVE=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            print_error "Unknown option: $1"
            usage >&2
            exit 1
            ;;
    esac
done

if [ ! -r /dev/tty ] || [ ! -w /dev/tty ]; then
    NON_INTERACTIVE=1
fi

# ─── Helpers ──────────────────────────────────────────────────────────────────
CURRENT_EUID="${EUID:-$(id -u)}"
CURRENT_USER="${USER:-$(id -un)}"
if [ "${CURRENT_EUID}" -eq 0 ]; then
    CURRENT_USER="root"
fi
if [ -z "${SERVICE_USER}" ]; then
    SERVICE_USER="${CURRENT_USER}"
fi

run_root() {
    if [ "${CURRENT_EUID}" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    elif command -v doas >/dev/null 2>&1; then
        doas "$@"
    else
        print_error "Root privileges are required for '$*', and neither sudo nor doas is installed."
        exit 1
    fi
}

prompt_tty() {
    local prompt="$1"
    local var_name="$2"
    local secret="${3:-0}"
    local value=""
    if [ "${NON_INTERACTIVE}" -eq 1 ]; then
        return 1
    fi
    if [ "${secret}" -eq 1 ]; then
        printf '%s' "${prompt}" > /dev/tty
        IFS= read -r -s value < /dev/tty || true
        printf '\n' > /dev/tty
    else
        printf '%s' "${prompt}" > /dev/tty
        IFS= read -r value < /dev/tty || true
    fi
    printf -v "${var_name}" '%s' "${value}"
    return 0
}

version_ge() {
    # Returns 0 if version $1 >= version $2 (dot-separated integers).
    local a="$1" b="$2"
    local i a_part b_part
    local IFS='.'
    read -r -a a_parts <<< "${a%%-*}"
    read -r -a b_parts <<< "${b%%-*}"
    local max_len="${#a_parts[@]}"
    if [ "${#b_parts[@]}" -gt "${max_len}" ]; then
        max_len="${#b_parts[@]}"
    fi
    for ((i = 0; i < max_len; i++)); do
        a_part="${a_parts[i]:-0}"
        b_part="${b_parts[i]:-0}"
        a_part="${a_part%%[!0-9]*}"
        b_part="${b_part%%[!0-9]*}"
        a_part="${a_part:-0}"
        b_part="${b_part:-0}"
        if [ "${a_part}" -gt "${b_part}" ]; then
            return 0
        elif [ "${a_part}" -lt "${b_part}" ]; then
            return 1
        fi
    done
    return 0
}

is_meep_cargo_toml() {
    local file="$1"
    [ -f "${file}" ] && grep -Eq '^[[:space:]]*name[[:space:]]*=[[:space:]]*"meep"' "${file}"
}

abs_path() {
    local target="$1"
    if [ -d "${target}" ]; then
        (cd "${target}" && pwd)
    else
        local parent base
        parent="$(dirname "${target}")"
        base="$(basename "${target}")"
        if [ -d "${parent}" ]; then
            printf '%s/%s\n' "$(cd "${parent}" && pwd)" "${base}"
        elif [[ "${target}" = /* ]]; then
            printf '%s\n' "${target}"
        else
            printf '%s/%s\n' "${PWD}" "${target}"
        fi
    fi
}

# ─── Environment Detection ────────────────────────────────────────────────────
OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"

detect_libc() {
    if ls /lib/ld-musl-*.so* >/dev/null 2>&1; then
        printf 'musl\n'
    elif command -v ldd >/dev/null 2>&1 && ldd --version 2>&1 | grep -qi musl; then
        printf 'musl\n'
    else
        printf 'glibc\n'
    fi
}

detect_pkg_manager() {
    if command -v apt-get >/dev/null 2>&1; then
        printf 'apt-get\n'
    elif command -v dnf >/dev/null 2>&1; then
        printf 'dnf\n'
    elif command -v yum >/dev/null 2>&1; then
        printf 'yum\n'
    elif command -v pacman >/dev/null 2>&1; then
        printf 'pacman\n'
    elif command -v zypper >/dev/null 2>&1; then
        printf 'zypper\n'
    elif command -v apk >/dev/null 2>&1; then
        printf 'apk\n'
    elif command -v xbps-install >/dev/null 2>&1; then
        printf 'xbps-install\n'
    else
        printf 'unknown\n'
    fi
}

detect_init_system() {
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        printf 'systemd\n'
    elif command -v rc-service >/dev/null 2>&1 && command -v rc-update >/dev/null 2>&1 && [ -d /run/openrc ]; then
        printf 'openrc\n'
    else
        printf 'none\n'
    fi
}

IN_PLACE=0
resolve_install_dir() {
    if [ "${MEEP_DIR_EXPLICIT}" -eq 1 ]; then
        MEEP_DIR="$(abs_path "${MEEP_DIR}")"
        if is_meep_cargo_toml "${MEEP_DIR}/Cargo.toml"; then
            IN_PLACE=1
        fi
        return
    fi

    if is_meep_cargo_toml "${PWD}/Cargo.toml"; then
        MEEP_DIR="${PWD}"
        IN_PLACE=1
        return
    fi

    if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
        local script_dir
        script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
        if is_meep_cargo_toml "${script_dir}/Cargo.toml"; then
            MEEP_DIR="${script_dir}"
            IN_PLACE=1
            return
        fi
    fi

    if [ "${USE_DEDICATED_USER}" -eq 1 ] || [ "${CURRENT_EUID}" -eq 0 ]; then
        MEEP_DIR="/opt/meep-bot"
    else
        MEEP_DIR="${HOME}/meep-bot"
    fi
}

PKG_MGR="$(detect_pkg_manager)"
INIT_SYS="$(detect_init_system)"
LIBC_TYPE="$(detect_libc)"
resolve_install_dir

# ─── Step 1: System Dependencies ──────────────────────────────────────────────
check_unknown_distro_tools() {
    local missing=()
    local tool
    for tool in git curl cmake; do
        if ! command -v "${tool}" >/dev/null 2>&1; then
            missing+=("${tool}")
        fi
    done
    if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
        missing+=("C compiler (cc/gcc/clang)")
    fi
    if ! command -v pkg-config >/dev/null 2>&1 && ! command -v pkgconf >/dev/null 2>&1; then
        missing+=("pkg-config/pkgconf")
    fi
    if [ -z "${FFMPEG_EXECUTABLE}" ] && ! command -v ffmpeg >/dev/null 2>&1; then
        missing+=("ffmpeg")
    fi
    if [ "${#missing[@]}" -gt 0 ]; then
        print_error "Unsupported package manager and missing required tools: ${missing[*]}"
        print_error "Install those tools (plus libopus development headers) via your system package manager and re-run."
        exit 1
    fi
    print_success "All required build/runtime tools found on PATH"
}

verify_ffmpeg() {
    if [ -n "${FFMPEG_EXECUTABLE}" ]; then
        if [ -x "${FFMPEG_EXECUTABLE}" ]; then
            return 0
        fi
        print_error "Specified FFMPEG_EXECUTABLE is not executable: ${FFMPEG_EXECUTABLE}"
        exit 1
    fi
    if command -v ffmpeg >/dev/null 2>&1; then
        return 0
    fi
    print_error "ffmpeg is not installed and FFMPEG_EXECUTABLE was not provided."
    print_error "On RHEL/Fedora/openSUSE you may need RPM Fusion or Packman enabled for ffmpeg."
    exit 1
}

install_system_deps() {
    print_status "Installing system dependencies via ${PKG_MGR}..."
    case "${PKG_MGR}" in
        apt-get)
            run_root env DEBIAN_FRONTEND=noninteractive apt-get update -qq
            run_root env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
                ca-certificates curl git build-essential pkg-config cmake ffmpeg libopus-dev
            ;;
        dnf|yum)
            run_root "${PKG_MGR}" install -y \
                ca-certificates curl git gcc gcc-c++ make pkgconf-pkg-config cmake opus-devel
            if ! command -v ffmpeg >/dev/null 2>&1; then
                if ! run_root "${PKG_MGR}" install -y ffmpeg 2>/dev/null; then
                    if ! run_root "${PKG_MGR}" install -y ffmpeg-free 2>/dev/null; then
                        print_warning "Could not install ffmpeg or ffmpeg-free from configured ${PKG_MGR} repos."
                        print_warning "Enable RPM Fusion (or set FFMPEG_EXECUTABLE) if ffmpeg is missing."
                    fi
                fi
            fi
            ;;
        pacman)
            run_root pacman -Sy --needed --noconfirm \
                ca-certificates curl git base-devel pkgconf cmake ffmpeg opus
            ;;
        zypper)
            run_root zypper --non-interactive install -y \
                ca-certificates curl git gcc gcc-c++ make pkg-config cmake libopus-devel
            if ! command -v ffmpeg >/dev/null 2>&1; then
                if ! run_root zypper --non-interactive install -y ffmpeg 2>/dev/null; then
                    if ! run_root zypper --non-interactive install -y ffmpeg-4 2>/dev/null; then
                        print_warning "Could not install ffmpeg from configured zypper repos (Packman may be required)."
                    fi
                fi
            fi
            ;;
        apk)
            run_root apk add --no-cache \
                bash ca-certificates curl git build-base pkgconf cmake ffmpeg opus-dev yt-dlp
            ;;
        xbps-install)
            run_root xbps-install -Sy \
                ca-certificates curl git base-devel pkg-config cmake ffmpeg opus-devel
            ;;
        unknown)
            check_unknown_distro_tools
            ;;
    esac
    verify_ffmpeg
    print_success "System dependencies ready"
}

# ─── Step 2: Repository Setup ─────────────────────────────────────────────────
setup_repo() {
    print_status "Preparing Meep directory at ${MEEP_DIR}..."
    if [ ! -d "${MEEP_DIR}" ]; then
        if ! mkdir -p "${MEEP_DIR}" 2>/dev/null; then
            run_root mkdir -p "${MEEP_DIR}"
            run_root chown "${CURRENT_USER}:$(id -gn)" "${MEEP_DIR}"
        fi
    elif [ ! -w "${MEEP_DIR}" ] && [ "${USE_DEDICATED_USER}" -eq 1 ]; then
        run_root chown -R "${CURRENT_USER}:$(id -gn)" "${MEEP_DIR}"
    fi

    if [ ! -d "${MEEP_DIR}/.git" ]; then
        if is_meep_cargo_toml "${MEEP_DIR}/Cargo.toml"; then
            print_status "Using existing non-git Meep source directory at ${MEEP_DIR}"
            return
        fi
        if [ -n "$(ls -A "${MEEP_DIR}" 2>/dev/null)" ]; then
            print_error "Target directory ${MEEP_DIR} exists and is not empty (and has no .git)."
            exit 1
        fi
        print_status "Cloning ${MEEP_GIT_REPO} into ${MEEP_DIR}..."
        if [ -n "${MEEP_GIT_BRANCH}" ]; then
            git clone --branch "${MEEP_GIT_BRANCH}" "${MEEP_GIT_REPO}" "${MEEP_DIR}"
        else
            git clone "${MEEP_GIT_REPO}" "${MEEP_DIR}"
        fi
        print_success "Repository cloned"
        return
    fi

    if [ "${IN_PLACE}" -eq 1 ] && [ -n "$(git -C "${MEEP_DIR}" status --porcelain)" ]; then
        print_warning "Uncommitted local changes detected in ${MEEP_DIR}; skipping git pull."
        return
    fi

    local do_pull=1
    if [ "${NON_INTERACTIVE}" -eq 0 ]; then
        local reply=""
        if prompt_tty "Existing git repo detected at ${MEEP_DIR}. Pull latest changes? (Y/n): " reply; then
            case "${reply}" in
                [Nn]*) do_pull=0 ;;
            esac
        fi
    fi

    if [ "${do_pull}" -eq 1 ]; then
        if ! git -C "${MEEP_DIR}" pull --ff-only; then
            print_warning "git pull --ff-only did not fast-forward; continuing with existing checkout."
        fi
    else
        print_status "Skipping git pull."
    fi
}

# ─── Step 3: yt-dlp Installation ──────────────────────────────────────────────
download_ytdlp_asset() {
    local asset="$1"
    local dest="$2"
    local tmp="${dest}.tmp"
    local url="https://github.com/yt-dlp/yt-dlp/releases/latest/download/${asset}"
    print_status "Downloading ${asset}..."
    if curl -fsSL --retry 3 --connect-timeout 10 -o "${tmp}" "${url}"; then
        chmod 0755 "${tmp}"
        if "${tmp}" --version >/dev/null 2>&1; then
            mv -f "${tmp}" "${dest}"
            return 0
        fi
    fi
    rm -f "${tmp}"
    return 1
}

install_ytdlp() {
    local bin_dir="${MEEP_DIR}/bin"
    local target="${bin_dir}/yt-dlp"
    mkdir -p "${bin_dir}"

    if [ "${LIBC_TYPE}" = "glibc" ]; then
        local asset=""
        case "${ARCH_NAME}" in
            x86_64|amd64)   asset="yt-dlp_linux" ;;
            aarch64|arm64)  asset="yt-dlp_linux_aarch64" ;;
        esac
        if [ -n "${asset}" ] && download_ytdlp_asset "${asset}" "${target}"; then
            print_success "Installed standalone yt-dlp ($("${target}" --version)) to ${target}"
            return
        fi
    fi

    if command -v yt-dlp >/dev/null 2>&1; then
        local sys_ytdlp
        sys_ytdlp="$(command -v yt-dlp)"
        if "${sys_ytdlp}" --version >/dev/null 2>&1; then
            if [ "${sys_ytdlp}" != "${target}" ]; then
                ln -sf "${sys_ytdlp}" "${target}"
            fi
            print_success "Linked system yt-dlp ($("${target}" --version)) at ${target}"
            return
        fi
    fi

    if command -v python3 >/dev/null 2>&1; then
        if download_ytdlp_asset "yt-dlp" "${target}"; then
            print_success "Installed python3-backed yt-dlp ($("${target}" --version)) to ${target}"
            return
        fi
    fi

    print_error "Could not install a working yt-dlp binary for ${ARCH_NAME}/${LIBC_TYPE}."
    exit 1
}

# ─── Step 4: Rust Toolchain ───────────────────────────────────────────────────
ensure_rust() {
    if [ -f "${HOME}/.cargo/env" ]; then
        # shellcheck disable=SC1091
        . "${HOME}/.cargo/env"
    fi

    local need_install=0
    if ! command -v rustc >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1; then
        need_install=1
    else
        local current_ver
        current_ver="$(rustc --version | awk '{print $2}')"
        if ! version_ge "${current_ver}" "${MIN_RUST_VERSION}"; then
            print_warning "Detected rustc ${current_ver}; Rust ${MIN_RUST_VERSION}+ is required."
            need_install=1
        fi
    fi

    if [ "${need_install}" -eq 1 ]; then
        if command -v rustup >/dev/null 2>&1; then
            print_status "Updating Rust toolchain via rustup..."
            rustup update stable
            rustup default stable
        else
            print_status "Installing Rust toolchain via rustup..."
            curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | \
                sh -s -- -y --profile minimal --default-toolchain stable
        fi
        if [ -f "${HOME}/.cargo/env" ]; then
            # shellcheck disable=SC1091
            . "${HOME}/.cargo/env"
        fi
    fi

    if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
        print_error "Rust toolchain installation failed: cargo/rustc not found on PATH."
        exit 1
    fi
    local final_ver
    final_ver="$(rustc --version | awk '{print $2}')"
    if ! version_ge "${final_ver}" "${MIN_RUST_VERSION}"; then
        print_error "rustc ${final_ver} is below required ${MIN_RUST_VERSION}."
        exit 1
    fi
    print_success "Rust toolchain ready: $(rustc --version), $(cargo --version)"
}

# ─── Step 5: Build Meep ───────────────────────────────────────────────────────
build_meep() {
    print_status "Building meep in release mode (this may take a few minutes)..."
    (cd "${MEEP_DIR}" && cargo build --release)
    mkdir -p "${MEEP_DIR}/bin"
    cp "${MEEP_DIR}/target/release/meep" "${MEEP_DIR}/bin/meep.tmp"
    chmod 0755 "${MEEP_DIR}/bin/meep.tmp"
    mv -f "${MEEP_DIR}/bin/meep.tmp" "${MEEP_DIR}/bin/meep"
    print_success "Built and installed ${MEEP_DIR}/bin/meep"
}

# ─── Step 6: .env Setup ───────────────────────────────────────────────────────
TOKEN_CONFIGURED=0
setup_env() {
    local env_file="${MEEP_DIR}/.env"
    if [ -f "${env_file}" ]; then
        chmod 600 "${env_file}"
        if grep -Eq '^DISCORD_TOKEN=.+' "${env_file}"; then
            TOKEN_CONFIGURED=1
            print_warning ".env already exists with DISCORD_TOKEN configured; leaving untouched."
        else
            TOKEN_CONFIGURED=0
            print_warning ".env already exists, but DISCORD_TOKEN is empty."
        fi
        return
    fi

    local token="${DISCORD_TOKEN}"
    local ffmpeg_path="${FFMPEG_EXECUTABLE}"

    if [ -z "${token}" ] && [ "${NON_INTERACTIVE}" -eq 0 ]; then
        prompt_tty "Enter your Discord bot token (leave blank to configure later): " token 1 || true
    fi
    if [ -z "${ffmpeg_path}" ] && [ "${NON_INTERACTIVE}" -eq 0 ]; then
        prompt_tty "Optional custom ffmpeg path (leave blank for PATH default): " ffmpeg_path 0 || true
    fi

    if [ -n "${token}" ]; then
        TOKEN_CONFIGURED=1
    else
        TOKEN_CONFIGURED=0
    fi

    (
        umask 077
        printf 'DISCORD_TOKEN=%s\n' "${token}" > "${env_file}"
        if [ -n "${ffmpeg_path}" ]; then
            printf 'FFMPEG_EXECUTABLE=%s\n' "${ffmpeg_path}" >> "${env_file}"
        fi
    )
    chmod 600 "${env_file}"
    if [ "${TOKEN_CONFIGURED}" -eq 1 ]; then
        print_success "Created ${env_file} (mode 600)"
    else
        print_warning "Created ${env_file} without DISCORD_TOKEN. Add your token before starting."
    fi
}

# ─── Step 7: Dedicated Service User, Service & Management Scripts ─────────────
ensure_service_user() {
    if [ "${USE_DEDICATED_USER}" -eq 0 ] || [ "${SERVICE_USER}" = "root" ]; then
        return
    fi

    if id -u "${SERVICE_USER}" >/dev/null 2>&1; then
        print_status "Using existing service user '${SERVICE_USER}'."
        return
    fi

    local nologin_shell="/bin/false"
    if [ -x /usr/sbin/nologin ]; then
        nologin_shell="/usr/sbin/nologin"
    elif [ -x /sbin/nologin ]; then
        nologin_shell="/sbin/nologin"
    fi

    print_status "Creating dedicated system user '${SERVICE_USER}'..."
    if command -v useradd >/dev/null 2>&1; then
        run_root useradd --system --home-dir "${MEEP_DIR}" --no-create-home --shell "${nologin_shell}" "${SERVICE_USER}"
    elif command -v adduser >/dev/null 2>&1; then
        run_root adduser -S -D -H -h "${MEEP_DIR}" -s "${nologin_shell}" "${SERVICE_USER}"
    else
        print_error "Cannot create user '${SERVICE_USER}': neither useradd nor adduser is available."
        exit 1
    fi
    print_success "Created system user '${SERVICE_USER}'"
}

apply_service_ownership() {
    if [ "${USE_DEDICATED_USER}" -eq 1 ] && [ "${SERVICE_USER}" != "${CURRENT_USER}" ]; then
        local service_group
        service_group="$(id -gn "${SERVICE_USER}")"
        print_status "Setting ownership of ${MEEP_DIR} to ${SERVICE_USER}:${service_group}..."
        run_root chown -R "${SERVICE_USER}:${service_group}" "${MEEP_DIR}"
        if [ -f "${MEEP_DIR}/.env" ]; then
            run_root chmod 600 "${MEEP_DIR}/.env"
        fi
    fi
}

setup_service() {
    if [ "${NO_SERVICE}" -eq 1 ]; then
        print_status "Skipping service setup (--no-service)."
        return
    fi

    local service_user="${SERVICE_USER}"
    local hardening=""
    if [ "${service_user}" != "root" ]; then
        hardening="NoNewPrivileges=true
PrivateTmp=true"
    fi

    case "${INIT_SYS}" in
        systemd)
            print_status "Creating systemd service meep-bot.service (User=${service_user})..."
            run_root tee /etc/systemd/system/meep-bot.service >/dev/null <<EOF
[Unit]
Description=Meep Discord Music Bot
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${service_user}
WorkingDirectory=${MEEP_DIR}
Environment="PATH=${MEEP_DIR}/bin:/usr/local/bin:/usr/bin:/bin"
ExecStart=${MEEP_DIR}/bin/meep
Restart=on-failure
RestartSec=10
${hardening}

[Install]
WantedBy=multi-user.target
EOF
            run_root systemctl daemon-reload
            run_root systemctl enable meep-bot.service
            print_success "Enabled systemd service meep-bot.service"
            if [ "${NO_START}" -eq 0 ] && [ "${TOKEN_CONFIGURED}" -eq 1 ]; then
                run_root systemctl restart meep-bot.service
                print_success "Started meep-bot.service"
            elif [ "${TOKEN_CONFIGURED}" -eq 0 ]; then
                print_warning "Not starting service yet because DISCORD_TOKEN is not set in ${MEEP_DIR}/.env"
            fi
            ;;
        openrc)
            print_status "Creating OpenRC service /etc/init.d/meep-bot..."
            run_root tee /etc/init.d/meep-bot >/dev/null <<EOF
#!/sbin/openrc-run

name="meep-bot"
description="Meep Discord Music Bot"
command="${MEEP_DIR}/bin/meep"
directory="${MEEP_DIR}"
command_user="${service_user}"
command_background=true
pidfile="/run/meep-bot.pid"
output_log="${MEEP_DIR}/musicbot.log"
error_log="${MEEP_DIR}/musicbot.log"

export PATH="${MEEP_DIR}/bin:/usr/local/bin:/usr/bin:/bin"

depend() {
    need net
}
EOF
            run_root chmod 0755 /etc/init.d/meep-bot
            run_root rc-update add meep-bot default
            print_success "Added OpenRC service meep-bot to default runlevel"
            if [ "${NO_START}" -eq 0 ] && [ "${TOKEN_CONFIGURED}" -eq 1 ]; then
                run_root rc-service meep-bot restart || run_root rc-service meep-bot start
                print_success "Started OpenRC service meep-bot"
            elif [ "${TOKEN_CONFIGURED}" -eq 0 ]; then
                print_warning "Not starting service yet because DISCORD_TOKEN is not set in ${MEEP_DIR}/.env"
            fi
            ;;
        none)
            print_warning "No active systemd or OpenRC init detected; skipping service registration."
            print_status "Use ${MEEP_DIR}/start.sh or ${MEEP_DIR}/bin/meep directly."
            ;;
    esac
}

generate_scripts() {
    print_status "Generating management scripts in ${MEEP_DIR}..."

    cat > "${MEEP_DIR}/start.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
MEEP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export PATH="${MEEP_DIR}/bin:${PATH}"

run_root() {
    if [ "${EUID:-$(id -u)}" -eq 0 ]; then "$@"
    elif command -v sudo >/dev/null 2>&1; then sudo "$@"
    elif command -v doas >/dev/null 2>&1; then doas "$@"
    else echo "Need root/sudo/doas for $*" >&2; exit 1
    fi
}

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ] && [ -f /etc/systemd/system/meep-bot.service ]; then
    run_root systemctl start meep-bot.service
    echo "Meep started (systemd)."
elif command -v rc-service >/dev/null 2>&1 && [ -d /run/openrc ] && [ -f /etc/init.d/meep-bot ]; then
    run_root rc-service meep-bot start
    echo "Meep started (OpenRC)."
else
    PID_FILE="${MEEP_DIR}/meep.pid"
    if [ -f "${PID_FILE}" ] && kill -0 "$(cat "${PID_FILE}")" 2>/dev/null; then
        echo "Meep is already running (PID $(cat "${PID_FILE}"))."
        exit 0
    fi
    cd "${MEEP_DIR}"
    nohup "${MEEP_DIR}/bin/meep" >/dev/null 2>&1 &
    echo "$!" > "${PID_FILE}"
    echo "Meep started in background (PID $!)."
fi
EOF

    cat > "${MEEP_DIR}/stop.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
MEEP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

run_root() {
    if [ "${EUID:-$(id -u)}" -eq 0 ]; then "$@"
    elif command -v sudo >/dev/null 2>&1; then sudo "$@"
    elif command -v doas >/dev/null 2>&1; then doas "$@"
    else echo "Need root/sudo/doas for $*" >&2; exit 1
    fi
}

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ] && [ -f /etc/systemd/system/meep-bot.service ]; then
    run_root systemctl stop meep-bot.service
    echo "Meep stopped (systemd)."
elif command -v rc-service >/dev/null 2>&1 && [ -d /run/openrc ] && [ -f /etc/init.d/meep-bot ]; then
    run_root rc-service meep-bot stop
    echo "Meep stopped (OpenRC)."
else
    PID_FILE="${MEEP_DIR}/meep.pid"
    if [ -f "${PID_FILE}" ]; then
        PID="$(cat "${PID_FILE}")"
        if kill -0 "${PID}" 2>/dev/null; then
            kill "${PID}"
            echo "Sent SIGTERM to Meep (PID ${PID})."
        fi
        rm -f "${PID_FILE}"
    else
        echo "Meep is not running (no ${PID_FILE})."
    fi
fi
EOF

    cat > "${MEEP_DIR}/status.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
MEEP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ] && [ -f /etc/systemd/system/meep-bot.service ]; then
    systemctl status meep-bot.service --no-pager
elif command -v rc-service >/dev/null 2>&1 && [ -d /run/openrc ] && [ -f /etc/init.d/meep-bot ]; then
    rc-service meep-bot status
else
    PID_FILE="${MEEP_DIR}/meep.pid"
    if [ -f "${PID_FILE}" ] && kill -0 "$(cat "${PID_FILE}")" 2>/dev/null; then
        echo "Meep is running (PID $(cat "${PID_FILE}"))."
    else
        echo "Meep is not running."
        exit 1
    fi
fi
EOF

    cat > "${MEEP_DIR}/logs.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
MEEP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ] && [ -f /etc/systemd/system/meep-bot.service ]; then
    journalctl -u meep-bot.service -f
else
    touch "${MEEP_DIR}/musicbot.log"
    tail -n 100 -f "${MEEP_DIR}/musicbot.log"
fi
EOF

    cat > "${MEEP_DIR}/update.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
MEEP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "${MEEP_DIR}"

if [ -f "${HOME}/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "${HOME}/.cargo/env"
fi

echo "Pulling latest changes..."
git -c safe.directory="${MEEP_DIR}" pull --ff-only

echo "Building new release binary before stopping service..."
cargo build --release

dir_owner=""
if [ "${EUID:-$(id -u)}" -eq 0 ]; then
    dir_owner="$(stat -c '%u:%g' "${MEEP_DIR}" 2>/dev/null || true)"
fi

if [ -w "${MEEP_DIR}/bin/yt-dlp" ] && [ ! -L "${MEEP_DIR}/bin/yt-dlp" ]; then
    "${MEEP_DIR}/bin/yt-dlp" -U >/dev/null 2>&1 || true
    if [ -n "${dir_owner}" ]; then
        chown "${dir_owner}" "${MEEP_DIR}/bin/yt-dlp" || true
    fi
fi

"${MEEP_DIR}/stop.sh" || true

cp "${MEEP_DIR}/target/release/meep" "${MEEP_DIR}/bin/meep.tmp"
chmod 0755 "${MEEP_DIR}/bin/meep.tmp"
if [ -n "${dir_owner}" ]; then
    chown "${dir_owner}" "${MEEP_DIR}/bin/meep.tmp" || true
fi
mv -f "${MEEP_DIR}/bin/meep.tmp" "${MEEP_DIR}/bin/meep"

"${MEEP_DIR}/start.sh"
echo "Meep updated and restarted."
EOF

    chmod 0755 \
        "${MEEP_DIR}/start.sh" \
        "${MEEP_DIR}/stop.sh" \
        "${MEEP_DIR}/status.sh" \
        "${MEEP_DIR}/logs.sh" \
        "${MEEP_DIR}/update.sh"
    print_success "Management scripts created"
}

# ─── Main / Dry-Run ───────────────────────────────────────────────────────────
print_status "Meep Rust Installer"
print_status "  OS / Arch / Libc : ${OS_NAME} / ${ARCH_NAME} / ${LIBC_TYPE}"
print_status "  Package Manager  : ${PKG_MGR}"
print_status "  Init System      : ${INIT_SYS}"
print_status "  Install Dir      : ${MEEP_DIR} (in-place=${IN_PLACE})"
print_status "  Service User     : ${SERVICE_USER} (dedicated=${USE_DEDICATED_USER})"

if [ "${USE_DEDICATED_USER}" -eq 1 ] && [ "${SERVICE_USER}" != "${CURRENT_USER}" ]; then
    case "${MEEP_DIR}" in
        "${HOME}"|"${HOME}/"*)
            print_warning "${MEEP_DIR} is inside ${HOME}; ensure '${SERVICE_USER}' has traverse (+x) access to parent directories, or pass --dir /opt/meep-bot."
            ;;
    esac
fi

if [ "${DRY_RUN}" -eq 1 ]; then
    print_status "Dry-run mode enabled; planned steps:"
    echo "  1. Install build & runtime deps via ${PKG_MGR} (C compiler, pkg-config, cmake, libopus dev, git, curl, ffmpeg)"
    if [ "${USE_DEDICATED_USER}" -eq 1 ] && [ "${SERVICE_USER}" != "root" ]; then
        echo "  2. Ensure dedicated non-login system user '${SERVICE_USER}' exists"
    else
        echo "  2. Use invoking user '${SERVICE_USER}' for service execution"
    fi
    echo "  3. Prepare source repository at ${MEEP_DIR} (repo=${MEEP_GIT_REPO})"
    echo "  4. Install yt-dlp into ${MEEP_DIR}/bin/yt-dlp (${ARCH_NAME}/${LIBC_TYPE})"
    echo "  5. Ensure Rust >= ${MIN_RUST_VERSION} via rustup"
    echo "  6. Build target/release/meep and install to ${MEEP_DIR}/bin/meep"
    echo "  7. Create/secure ${MEEP_DIR}/.env (chmod 600)"
    echo "  8. Generate start.sh, stop.sh, status.sh, logs.sh, update.sh"
    if [ "${NO_SERVICE}" -eq 1 ]; then
        echo "  9. Skip service setup (--no-service)"
    else
        echo "  9. Configure service for init=${INIT_SYS} (User=${SERVICE_USER}, start=$((1 - NO_START)))"
    fi
    exit 0
fi

if [ "${OS_NAME}" != "Linux" ]; then
    print_warning "Detected ${OS_NAME}; this installer targets Linux distributions."
fi

install_system_deps
ensure_service_user
setup_repo
install_ytdlp
ensure_rust
build_meep
setup_env
generate_scripts
apply_service_ownership
setup_service

echo
print_success "Installation complete!"
print_status "Binary : ${MEEP_DIR}/bin/meep"
print_status "yt-dlp : ${MEEP_DIR}/bin/yt-dlp"
print_status "Env    : ${MEEP_DIR}/.env"
print_status "Scripts: ./start.sh | ./stop.sh | ./status.sh | ./logs.sh | ./update.sh"
if [ "${TOKEN_CONFIGURED}" -eq 0 ]; then
    print_warning "Remember to set DISCORD_TOKEN in ${MEEP_DIR}/.env before starting the bot."
fi
