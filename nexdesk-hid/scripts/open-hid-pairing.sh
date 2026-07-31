#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-${NEXDESK_PI_HOST:-nexdesk-pi}}}
ADAPTER=${NEXDESK_HID_ADAPTER:-88:A2:9E:5E:6D:88}
PAIRING_SECONDS=${NEXDESK_HID_PAIRING_SECONDS:-180}

if [[ ! $PAIRING_SECONDS =~ ^[1-9][0-9]*$ ]]; then
    echo "NEXDESK_HID_PAIRING_SECONDS must be a positive integer" >&2
    exit 1
fi

ssh "$HOST" "set -e
    sudo systemctl stop nexdesk-hid.service nexdesk-hid-pairing.service 2>/dev/null || true
    sudo systemctl reset-failed nexdesk-hid-pairing.service 2>/dev/null || true
    sudo systemd-run --collect --unit=nexdesk-hid-pairing \
        /usr/local/bin/nexdesk-hid hid-server --adapter '$ADAPTER' \
        --pairing-seconds '$PAIRING_SECONDS'"

printf 'Opened Nexdesk Keyboard pairing on %s for %s seconds.\n' \
    "$HOST" "$PAIRING_SECONDS"
printf 'The HID server remains active after discovery closes. The persistent service resumes on reboot.\n'
