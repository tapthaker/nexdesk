#!/usr/bin/env bash
set -euo pipefail

PI_HOST=${NEXDESK_PI_HOST:-root@nexdesk-pi.lan}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
SERVICE="$CRATE_DIR/systemd/nexdesk-hid.service"
BLUEZ_DROP_IN="$CRATE_DIR/systemd/bluetooth-nexdesk-hid.conf"

scp "$SERVICE" "$PI_HOST:/tmp/nexdesk-hid.service"
scp "$BLUEZ_DROP_IN" "$PI_HOST:/tmp/bluetooth-nexdesk-hid.conf"
ssh "$PI_HOST" 'set -e
    systemctl stop nexdesk-hid.service nexdesk-hid-server.service \
        nexdesk-hid-pairing.service 2>/dev/null || true
    install -d -m 0755 /etc/systemd/system/bluetooth.service.d
    install -m 0644 /tmp/bluetooth-nexdesk-hid.conf \
        /etc/systemd/system/bluetooth.service.d/nexdesk-hid.conf
    install -m 0644 /tmp/nexdesk-hid.service \
        /etc/systemd/system/nexdesk-hid.service
    rm -f /tmp/bluetooth-nexdesk-hid.conf /tmp/nexdesk-hid.service
    systemctl daemon-reload
    systemctl restart bluetooth.service
    systemctl enable --now nexdesk-hid.service'

cat <<EOF
Installed and started nexdesk-hid.service on $PI_HOST.
Restarting BlueZ disconnects the SliceMK. If it does not reconnect, advertise its
Pi profile and reconnect it while 2.4 GHz Wi-Fi is temporarily down.
EOF
