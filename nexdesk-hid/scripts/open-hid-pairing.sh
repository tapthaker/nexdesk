#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-${NEXDESK_PI_HOST:-nexdesk-pi}}}
ADAPTER=${NEXDESK_HID_ADAPTER:-88:A2:9E:5E:6D:88}
TRACKPAD_ADAPTER=${NEXDESK_TRACKPAD_ADAPTER:-6C:4C:BC:B5:44:FE}
PAIRING_SECONDS=${NEXDESK_HID_PAIRING_SECONDS:-180}

if [[ ! $PAIRING_SECONDS =~ ^[1-9][0-9]*$ ]]; then
    echo "NEXDESK_HID_PAIRING_SECONDS must be a positive integer" >&2
    exit 1
fi

ssh "$HOST" "set -e
    sudo systemctl stop nexdesk-hid.service nexdesk-trackpad.service \
        nexdesk-hid-pairing.service nexdesk-trackpad-pairing.service 2>/dev/null || true
    sudo /usr/local/libexec/nexdesk-bluez-device-id keyboard
    sudo systemctl restart bluetooth.service
    trackpad_hci=\$(btmgmt info | awk -v target='$TRACKPAD_ADAPTER' '
        /^hci[0-9]+:/ { sub(/:/, \"\", \$1); hci=\$1 }
        /^[[:space:]]+addr / && \$2 == target { print hci; exit }
    ')
    test -n \"\$trackpad_hci\"
    powered_off=0
    for attempt in 1 2 3 4 5; do
        if sudo busctl set-property org.bluez /org/bluez/\"\$trackpad_hci\" \
            org.bluez.Adapter1 Powered b false; then
            powered_off=1
            break
        fi
        sleep 1
    done
    test \"\$powered_off\" = 1
    sudo systemctl reset-failed nexdesk-hid-pairing.service 2>/dev/null || true
    sudo systemd-run --collect --unit=nexdesk-hid-pairing \
        /usr/local/bin/nexdesk-hid hid-server --adapter '$ADAPTER' \
        --pairing-seconds '$PAIRING_SECONDS'"

printf 'Opened Nexdesk Keyboard pairing on %s for %s seconds.\n' \
    "$HOST" "$PAIRING_SECONDS"
printf 'The HID server remains active after discovery closes. The persistent service resumes on reboot.\n'
