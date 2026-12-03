#!/usr/bin/env bash
# Builds SystemMonitor (if needed), grants packet capture capabilities,
# and installs + starts it as a systemd service.

set -euo pipefail

SERVICE_NAME="system-monitor"
PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_PATH="${PROJECT_DIR}/target/release/SystemMonitor"
UNIT_PATH="/etc/systemd/system/${SERVICE_NAME}.service"

if [[ $EUID -ne 0 ]]; then
    # Build as the regular user so cargo and rustup are available
    if [[ ! -x "$BIN_PATH" ]]; then
        echo "Binary not found, building release version..."
        if ! command -v cargo >/dev/null 2>&1; then
            echo "Error: cargo not found. Install Rust from https://rustup.rs first." >&2
            exit 1
        fi
        cargo build --release --manifest-path "${PROJECT_DIR}/Cargo.toml"
    fi

    # Re-run the privileged part with sudo
    exec sudo -E bash "$0" "$@"
fi

# From here on we are root.
RUN_USER="${SUDO_USER:-root}"

if [[ ! -x "$BIN_PATH" ]]; then
    echo "Error: ${BIN_PATH} does not exist. Build the project first." >&2
    exit 1
fi

if [[ ! -f "${PROJECT_DIR}/index.html" ]]; then
    echo "Error: index.html not found in ${PROJECT_DIR}." >&2
    exit 1
fi

if ! command -v setcap >/dev/null 2>&1; then
    echo "Error: setcap not found. Install libcap (e.g. apt install libcap2-bin)." >&2
    exit 1
fi

echo "Granting packet capture capabilities to the binary..."
setcap cap_net_raw,cap_net_admin=eip "$BIN_PATH"

echo "Writing systemd unit to ${UNIT_PATH}..."
cat > "$UNIT_PATH" <<EOF
[Unit]
Description=SystemMonitor hardware and network dashboard
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${RUN_USER}
WorkingDirectory=${PROJECT_DIR}
ExecStart=${BIN_PATH}
Restart=on-failure
RestartSec=3

[Install]
WantedBy=multi-user.target
EOF

echo "Reloading systemd and starting the service..."
systemctl daemon-reload
systemctl enable --now "${SERVICE_NAME}.service"

echo
systemctl --no-pager status "${SERVICE_NAME}.service" || true
echo
echo "Done. Open http://127.0.0.1:8844 in your browser."