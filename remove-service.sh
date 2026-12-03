#!/usr/bin/env bash
# Stops and removes the SystemMonitor systemd service.
# The project files and the built binary are kept.

set -euo pipefail

SERVICE_NAME="system-monitor"
PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_PATH="${PROJECT_DIR}/target/release/SystemMonitor"
UNIT_PATH="/etc/systemd/system/${SERVICE_NAME}.service"

if [[ $EUID -ne 0 ]]; then
    exec sudo -E bash "$0" "$@"
fi

if systemctl list-unit-files "${SERVICE_NAME}.service" --no-legend 2>/dev/null | grep -q "${SERVICE_NAME}"; then
    echo "Stopping and disabling ${SERVICE_NAME}..."
    systemctl stop "${SERVICE_NAME}.service" || true
    systemctl disable "${SERVICE_NAME}.service" || true
else
    echo "Service ${SERVICE_NAME} is not installed."
fi

if [[ -f "$UNIT_PATH" ]]; then
    echo "Removing ${UNIT_PATH}..."
    rm -f "$UNIT_PATH"
fi

systemctl daemon-reload
systemctl reset-failed "${SERVICE_NAME}.service" 2>/dev/null || true

if [[ -f "$BIN_PATH" ]] && command -v setcap >/dev/null 2>&1; then
    echo "Removing capabilities from the binary..."
    setcap -r "$BIN_PATH" 2>/dev/null || true
fi

echo "Done. The project files were not deleted."