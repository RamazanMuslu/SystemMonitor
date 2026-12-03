#!/usr/bin/env bash
# Rebuilds SystemMonitor after a code or toolchain change, re-applies the
# packet capture capabilities (they are removed on every rebuild), and
# restarts the systemd service if it is installed.

set -euo pipefail

SERVICE_NAME="system-monitor"
PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_PATH="${PROJECT_DIR}/target/release/SystemMonitor"
UNIT_PATH="/etc/systemd/system/${SERVICE_NAME}.service"

if [[ $EUID -eq 0 ]]; then
    echo "Error: run this script as a regular user. It will ask for sudo when needed." >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo not found. Install Rust from https://rustup.rs first." >&2
    exit 1
fi

# Proje klasörü veya target dizini root sahipliğindeyse otomatik düzelt
if [[ ! -w "$PROJECT_DIR" ]] || [[ -d "${PROJECT_DIR}/target" && ! -w "${PROJECT_DIR}/target/release" ]]; then
    echo "Fixing directory ownership for ${USER}..."
    sudo chown -R "${USER}:${USER}" "$PROJECT_DIR"
fi

echo "Building release version..."
cargo build --release --manifest-path "${PROJECT_DIR}/Cargo.toml"

echo "Granting packet capture capabilities..."
sudo setcap cap_net_raw,cap_net_admin=eip "$BIN_PATH"
getcap "$BIN_PATH"

if [[ -f "$UNIT_PATH" ]]; then
    echo "Restarting ${SERVICE_NAME}..."
    sudo systemctl restart "${SERVICE_NAME}.service"
    sudo systemctl --no-pager status "${SERVICE_NAME}.service" || true
else
    echo "Service is not installed. Run ./install-service.sh to set it up."
fi

echo "Upgrade finished."