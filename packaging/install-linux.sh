#!/usr/bin/env bash
# install-linux.sh — Install greggd on Linux with systemd (legacy local-build helper).
# For prebuilt release binaries, prefer: curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh | sudo bash -s -- greggd
# This helper remains for operator-managed local builds where a checkout is present.
#
# Usage: sudo ./install-linux.sh [BINARY_PATH]
#
# This script:
# 1. Validates the binary exists and is executable.
# 2. Creates the configuration directory and default config.
# 3. Installs the binary to /usr/local/bin.
# 4. Installs the systemd unit file.
# 5. Reloads systemd.
# 6. Prints instructions to enable and start the service.
#
# Idempotent: safe to rerun. Preserves existing configuration.

set -euo pipefail

BINARY_PATH="${1:-}"
CONFIG_DIR="/etc/gregg"
CONFIG_FILE="${CONFIG_DIR}/greggd.toml"
BIN_DIR="/usr/local/bin"
SERVICE_FILE="/etc/systemd/system/greggd.service"
UNIT_SOURCE="$(dirname "$0")/systemd/greggd.service"

# --- Functions ---

usage() {
    echo "Usage: sudo $0 [BINARY_PATH]"
    echo ""
    echo "Install greggd as a systemd service on Linux."
    echo ""
    echo "Arguments:"
    echo "  BINARY_PATH  Path to the greggd binary (default: built from source)"
    exit 1
}

die() {
    echo "error: $*" >&2
    exit 1
}

# --- Architecture pre-flight ---

# Canonical architecture family for a host `uname -m` value.
host_arch_family() {
    case "$1" in
        x86_64|amd64) echo "x86_64" ;;
        aarch64|arm64) echo "aarch64" ;;
        armv7l|armv7) echo "armv7l" ;;
        i386|i486|i586|i686) echo "x86" ;;
        *) echo "" ;;
    esac
}

# Canonical architecture family reported by `file` for an ELF binary.
# GNU file spells x86-64 with a hyphen and 32-bit ARM as `ARM`; other
# implementations emit x86_64/aarch64. Match aarch64 before ARM because GNU
# file describes an AArch64 binary as `ARM aarch64`.
file_arch_family() {
    local out="$1"
    if [[ "$out" =~ x86[-_]64 ]]; then
        echo "x86_64"
    elif [[ "$out" =~ aarch64 ]]; then
        echo "aarch64"
    elif [[ "$out" =~ 80386|i[3-6]86 ]]; then
        echo "x86"
    elif [[ "$out" =~ (^|[^[:alnum:]_])ARM([^[:alnum:]_]|$) ]]; then
        echo "armv7l"
    else
        echo ""
    fi
}

# Compare the binary's architecture against the host before any mutation.
arch_preflight() {
    local binary="$1"
    local host_arch="$2"
    local expected file_out file_arch
    expected="$(host_arch_family "$host_arch")"
    if command -v file >/dev/null 2>&1; then
        # -b omits the leading pathname so path components cannot be mistaken
        # for architecture tokens.
        file_out="$(file -b "$binary" 2>/dev/null || true)"
        file_arch="$(file_arch_family "$file_out")"
    else
        file_out=""
        file_arch=""
        echo "warning: 'file' command not found; skipping binary architecture check" >&2
    fi
    if [[ -z "$expected" ]]; then
        return 0
    fi
    if [[ -z "$file_arch" ]]; then
        echo "warning: could not determine binary architecture; continuing" >&2
    elif [[ "$file_arch" != "$expected" ]]; then
        die "binary architecture ($file_arch from '$file_out') for '$binary' does not match host ($host_arch)"
    fi
}

# Test seam: with GREGG_INSTALL_LINUX_TEST_ARCH=1, run only the architecture
# preflight against BINARY_PATH and exit before requiring root. The host
# architecture may be overridden with GREGG_TEST_HOST_ARCH; no system
# mutation happens in this mode.
if [[ "${GREGG_INSTALL_LINUX_TEST_ARCH:-0}" == "1" ]]; then
    [[ -n "$BINARY_PATH" ]] || die "test mode requires a BINARY_PATH argument"
    arch_preflight "$BINARY_PATH" "${GREGG_TEST_HOST_ARCH:-$(uname -m)}"
    echo "architecture check passed"
    exit 0
fi

# --- Pre-flight checks ---

[[ $EUID -eq 0 ]] || die "this script must be run as root (use sudo)"

# Find the binary and validate it before any system mutation (useradd).
if [[ -z "$BINARY_PATH" ]]; then
    BINARY_PATH="$(cd "$(dirname "$0")/.." && pwd)/target/release/greggd"
fi

[[ -f "$BINARY_PATH" ]] || die "binary not found: $BINARY_PATH"
[[ -x "$BINARY_PATH" ]] || die "binary is not executable: $BINARY_PATH"

# Validate architecture matches host.
arch_preflight "$BINARY_PATH" "$(uname -m)"

# Ensure the dedicated group exists first: some hosts/configs do not create a
# user-private group, and the chown below needs greggd:greggd either way.
if ! getent group greggd >/dev/null 2>&1; then
    groupadd --system greggd
    echo "  Created system group: greggd"
fi

# Create dedicated service user if it doesn't exist, attached to that group.
if ! id -u greggd >/dev/null 2>&1; then
    useradd --system --no-create-home --shell /usr/sbin/nologin --gid greggd greggd
    echo "  Created system user: greggd"
fi

# --- Installation ---

echo "Installing greggd..."

# Create configuration directory.
mkdir -p "$CONFIG_DIR"
echo "  Created $CONFIG_DIR"

# Install default config if it doesn't exist.
if [[ ! -f "$CONFIG_FILE" ]]; then
    cat > "$CONFIG_FILE" <<'EOF'
name = "greggd"
host = "0.0.0.0"
port = 11310
sample_interval_ms = 1000
stale_after_ms = 10000
EOF
    echo "  Created default config: $CONFIG_FILE"
else
    echo "  Preserved existing config: $CONFIG_FILE"
fi

# Install binary.
install -m 755 "$BINARY_PATH" "${BIN_DIR}/greggd"
echo "  Installed binary: ${BIN_DIR}/greggd"

# Set config ownership for the service user.
chown -R greggd:greggd "$CONFIG_DIR"
echo "  Set config ownership: greggd:greggd"

# Install systemd unit.
if [[ -f "$UNIT_SOURCE" ]]; then
    install -m 644 "$UNIT_SOURCE" "$SERVICE_FILE"
    echo "  Installed systemd unit: $SERVICE_FILE"
else
    die "systemd unit not found: $UNIT_SOURCE"
fi

# Reload systemd.
systemctl daemon-reload
echo "  Reloaded systemd"

echo ""
echo "Installation complete."
echo ""
echo "To enable and start the service:"
echo "  sudo systemctl enable --now greggd"
echo ""
echo "To check status:"
echo "  sudo systemctl status greggd"
echo ""
echo "Configuration: $CONFIG_FILE"
echo "Logs:          journalctl -u greggd -f"
