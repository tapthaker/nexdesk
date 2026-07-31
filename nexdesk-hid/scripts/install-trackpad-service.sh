#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

scp "$CRATE_DIR/systemd/nexdesk-trackpad.service" \
    "$HOST:/tmp/nexdesk-trackpad.service"
ssh "$HOST" 'set -e
    sudo systemctl stop nexdesk-trackpad.service 2>/dev/null || true
    sudo install -m 0644 /tmp/nexdesk-trackpad.service \
        /etc/systemd/system/nexdesk-trackpad.service
    rm -f /tmp/nexdesk-trackpad.service
    sudo systemctl daemon-reload'

printf 'Installed nexdesk-trackpad.service on %s without starting it.\n' "$HOST"
