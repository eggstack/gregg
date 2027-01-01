#!/usr/bin/env bash
# install-macos.sh — Install greggd on macOS with launchd (legacy local-build helper).
# For prebuilt release binaries, prefer: curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh | sudo bash -s -- greggd
# This helper remains for operator-managed local builds where a checkout is present.
#
# Usage: sudo ./install-macos.sh [BINARY_PATH]
#
# This script:
# 1. Validates the binary exists and is executable.
# 2. Creates the configuration directory and default config.
# 3. Installs the binary to /usr/local/bin.
# 4. Installs the launchd plist.
# 5. Prints instructions to bootstrap the service.
#
# Idempotent: safe to rerun. Preserves existing configuration.

set -euo pipefail

BINARY_PATH="${1:-}"
CONFIG_DIR="/Library/Application Support/gregg"
CONFIG_FILE="${CONFIG_DIR}/greggd.toml"
BIN_DIR="/usr/local/bin"
PLIST_NAME="com.eggstack.greggd"
PLIST_DIR="/Library/LaunchDaemons"
PLIST_FILE="${PLIST_DIR}/${PLIST_NAME}.plist"
PLIST_SOURCE="$(dirname "$0")/launchd/${PLIST_NAME}.plist"
LOG_FILE="/var/log/greggd.log"

# --- Functions ---

usage() {
    echo "Usage: sudo $0 [BINARY_PATH]"
    echo ""
    echo "Install greggd as a launchd system daemon on macOS."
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

# Check the binary's architecture against the host without letting a no-match
# grep pipeline abort the script under `set -euo pipefail`. A universal binary
# naming both architectures passes on either host.
arch_preflight() {
    local binary="$1"
    local host_arch="$2"
    local expected file_out file_arch
    case "$host_arch" in
        x86_64) expected="x86_64" ;;
        arm64)  expected="arm64" ;;
        *)      expected="" ;;
    esac
    if command -v file >/dev/null 2>&1; then
        # -b omits the leading pathname so path components cannot be mistaken
        # for architecture tokens.
        file_out="$(file -b "$binary" 2>/dev/null || true)"
        if [[ "$file_out" =~ x86_64 ]]; then
            file_arch="x86_64"
        elif [[ "$file_out" =~ arm64 ]]; then
            file_arch="arm64"
        else
            file_arch=""
        fi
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
    elif [[ "$file_arch" != "$expected" ]] && [[ "$file_out" != *"$expected"* ]]; then
        die "binary architecture ($file_arch) for '$binary' does not match host ($host_arch)"
    fi
}

# Test seam: with GREGG_INSTALL_MACOS_TEST_ARCH=1, run only the architecture
# preflight against BINARY_PATH and exit before requiring root. The host
# architecture may be overridden with GREGG_TEST_HOST_ARCH; no system
# mutation happens in this mode.
if [[ "${GREGG_INSTALL_MACOS_TEST_ARCH:-0}" == "1" ]]; then
    [[ -n "$BINARY_PATH" ]] || die "test mode requires a BINARY_PATH argument"
    arch_preflight "$BINARY_PATH" "${GREGG_TEST_HOST_ARCH:-$(uname -m)}"
    echo "architecture check passed"
    exit 0
fi

# --- Pre-flight checks ---

[[ $EUID -eq 0 ]] || die "this script must be run as root (use sudo)"

# Find the binary.
if [[ -z "$BINARY_PATH" ]]; then
    BINARY_PATH="$(cd "$(dirname "$0")/.." && pwd)/target/release/greggd"
fi

[[ -f "$BINARY_PATH" ]] || die "binary not found: $BINARY_PATH"
[[ -x "$BINARY_PATH" ]] || die "binary is not executable: $BINARY_PATH"

# Validate architecture matches host.
arch_preflight "$BINARY_PATH" "$(uname -m)"

# --- Installation ---

echo "Installing greggd..."

# Stop existing service if running.
if launchctl list 2>/dev/null | grep -F "$PLIST_NAME" >/dev/null; then
    echo "  Stopping existing service..."
    launchctl bootout "system/${PLIST_NAME}" 2>/dev/null || true
    sleep 1
fi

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

# Install launchd plist.
if [[ -f "$PLIST_SOURCE" ]]; then
    mkdir -p "$PLIST_DIR"
    install -m 644 "$PLIST_SOURCE" "$PLIST_FILE"
    echo "  Installed plist: $PLIST_FILE"
else
    die "launchd plist not found: $PLIST_SOURCE"
fi

# Create log file.
touch "$LOG_FILE"
chmod 644 "$LOG_FILE"
echo "  Created log file: $LOG_FILE"

# Bootstrap the service.
# The service is NOT auto-bootstrapped. Use explicit intent:
#   sudo launchctl bootstrap system "$PLIST_FILE"
echo ""
echo "To enable and start the service:"
echo "  sudo launchctl bootstrap system \"$PLIST_FILE\""

echo ""
echo "Installation complete."
echo ""
echo "To manage the service:"
echo "  sudo launchctl kickstart -k system/${PLIST_NAME}"
echo "  sudo launchctl bootout system/${PLIST_NAME}"
echo ""
echo "Configuration: $CONFIG_FILE"
echo "Logs:          log show --predicate 'process == \"greggd\"' --last 5m"
