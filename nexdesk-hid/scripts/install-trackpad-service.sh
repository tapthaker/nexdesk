#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

scp "$CRATE_DIR/systemd/nexdesk-trackpad.service" \
    "$HOST:/tmp/nexdesk-trackpad.service"
scp "$CRATE_DIR/scripts/bluez-device-id.sh" \
    "$HOST:/tmp/nexdesk-bluez-device-id"
ssh "$HOST" 'set -e
    was_active=0
    if sudo systemctl is-active --quiet nexdesk-trackpad.service; then
        was_active=1
    fi
    sudo systemctl stop nexdesk-trackpad.service 2>/dev/null || true
    sudo install -m 0644 /tmp/nexdesk-trackpad.service \
        /etc/systemd/system/nexdesk-trackpad.service
    sudo install -d -m 0755 /usr/local/libexec
    sudo install -m 0755 /tmp/nexdesk-bluez-device-id \
        /usr/local/libexec/nexdesk-bluez-device-id
    rm -f /tmp/nexdesk-trackpad.service /tmp/nexdesk-bluez-device-id
    sudo systemctl daemon-reload
    if [ "$was_active" = 1 ]; then
        sudo systemctl start nexdesk-trackpad.service
    fi'

printf 'Installed nexdesk-trackpad.service on %s while preserving its prior state.\n' "$HOST"
