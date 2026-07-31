#!/usr/bin/env bash
set -euo pipefail

PI_HOST=${NEXDESK_PI_HOST:-root@nexdesk-pi.lan}
PAIRING_SECONDS=${NEXDESK_HID_PAIRING_SECONDS:-180}

if [[ ! $PAIRING_SECONDS =~ ^[1-9][0-9]*$ ]]; then
    echo "NEXDESK_HID_PAIRING_SECONDS must be a positive integer" >&2
    exit 1
fi

ssh "$PI_HOST" "set -e
    systemctl stop nexdesk-hid.service nexdesk-hid-pairing.service 2>/dev/null || true
    systemctl reset-failed nexdesk-hid-pairing.service 2>/dev/null || true
    systemd-run --collect --unit=nexdesk-hid-pairing \
        /usr/local/bin/nexdesk-pi hid-server --pairing-seconds '$PAIRING_SECONDS'"

printf 'Opened Nexdesk Keyboard pairing on %s for %s seconds.\n' \
    "$PI_HOST" "$PAIRING_SECONDS"
printf 'The HID server remains active after discovery closes. The persistent service resumes on reboot.\n'
