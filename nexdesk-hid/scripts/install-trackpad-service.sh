#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

scp "$CRATE_DIR/systemd/nexdesk-trackpad.service" \
    "$HOST:/tmp/nexdesk-trackpad.service"
scp "$CRATE_DIR/scripts/bluez-device-id.sh" \
    "$HOST:/tmp/nexdesk-bluez-device-id"
scp "$CRATE_DIR/scripts/trackpad-link-mode.sh" \
    "$HOST:/tmp/nexdesk-trackpad-link-mode"
scp "$CRATE_DIR/scripts/trackpad-source-disconnect.sh" \
    "$HOST:/tmp/nexdesk-trackpad-source-disconnect"
scp "$CRATE_DIR/scripts/capture-backlog-evidence.sh" \
    "$HOST:/tmp/nexdesk-capture-backlog-evidence"
scp "$CRATE_DIR/scripts/recover-inactive-host.sh" \
    "$HOST:/tmp/nexdesk-recover-inactive-host"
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
    sudo install -m 0755 /tmp/nexdesk-trackpad-link-mode \
        /usr/local/libexec/nexdesk-trackpad-link-mode
    sudo install -m 0755 /tmp/nexdesk-trackpad-source-disconnect \
        /usr/local/libexec/nexdesk-trackpad-source-disconnect
    sudo install -m 0755 /tmp/nexdesk-capture-backlog-evidence \
        /usr/local/libexec/nexdesk-capture-backlog-evidence
    sudo install -m 0755 /tmp/nexdesk-recover-inactive-host \
        /usr/local/libexec/nexdesk-recover-inactive-host
    rm -f /tmp/nexdesk-trackpad.service /tmp/nexdesk-bluez-device-id \
        /tmp/nexdesk-trackpad-link-mode \
        /tmp/nexdesk-trackpad-source-disconnect \
        /tmp/nexdesk-capture-backlog-evidence \
        /tmp/nexdesk-recover-inactive-host
    sudo systemctl daemon-reload
    if [ "$was_active" = 1 ]; then
        sudo systemctl start nexdesk-trackpad.service
    fi'

printf 'Installed nexdesk-trackpad.service on %s while preserving its prior state.\n' "$HOST"
