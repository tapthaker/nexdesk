#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_LINUX_HOST:-tapan-linux-ci}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

scp "$CRATE_DIR/systemd/nexdesk-hid.service" "$HOST:/tmp/nexdesk-hid.service"
scp "$CRATE_DIR/systemd/bluetooth-nexdesk-hid.conf" \
    "$HOST:/tmp/bluetooth-nexdesk-hid.conf"
ssh "$HOST" 'set -e
    sudo systemctl disable --now nexdesk-hid.service 2>/dev/null || true
    sudo install -d -m 0755 /etc/systemd/system/bluetooth.service.d
    sudo install -m 0644 /tmp/bluetooth-nexdesk-hid.conf \
        /etc/systemd/system/bluetooth.service.d/nexdesk-hid.conf
    sudo install -m 0644 /tmp/nexdesk-hid.service \
        /etc/systemd/system/nexdesk-hid.service
    rm -f /tmp/bluetooth-nexdesk-hid.conf /tmp/nexdesk-hid.service
    sudo systemctl daemon-reload
    sudo systemctl restart bluetooth.service
    sudo systemctl enable nexdesk-hid.service'

cat <<EOF
Installed nexdesk-hid.service on $HOST without starting it.
Pair the SliceMK and output computers, calibrate both displays, then start it with:
  ssh $HOST sudo systemctl start nexdesk-hid.service
EOF
