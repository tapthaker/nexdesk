#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
TRACKPAD_ADAPTER=${NEXDESK_TRACKPAD_ADAPTER:-6C:4C:BC:B5:44:FE}
KEYBOARD_ADAPTER=${NEXDESK_KEYBOARD_ADAPTER:-88:A2:9E:5E:6D:88}
PAIRING_SECONDS=${NEXDESK_HID_PAIRING_SECONDS:-300}

if [[ ! $PAIRING_SECONDS =~ ^[1-9][0-9]*$ ]]; then
    echo "NEXDESK_HID_PAIRING_SECONDS must be a positive integer" >&2
    exit 1
fi

ssh "$HOST" "set -e
    sudo systemctl stop nexdesk-trackpad.service nexdesk-hid.service \
        nexdesk-trackpad-pairing.service nexdesk-hid-pairing.service 2>/dev/null || true
    sudo /usr/local/libexec/nexdesk-bluez-device-id trackpad
    sudo systemctl restart bluetooth.service
    keyboard_hci=\$(btmgmt info | awk -v target='$KEYBOARD_ADAPTER' '
        /^hci[0-9]+:/ { sub(/:/, \"\", \$1); hci=\$1 }
        /^[[:space:]]+addr / && \$2 == target { print hci; exit }
    ')
    test -n \"\$keyboard_hci\"
    sudo busctl set-property org.bluez /org/bluez/\"\$keyboard_hci\" \
        org.bluez.Adapter1 Powered b false
    sudo systemd-run --collect --unit=nexdesk-trackpad-pairing \
        /usr/local/bin/nexdesk-hid trackpad-server --adapter '$TRACKPAD_ADAPTER' \
        --pairing-seconds '$PAIRING_SECONDS'"

printf 'Opened isolated Apple-identified Nexdesk Trackpad pairing on %s for %s seconds.\n' \
    "$HOST" "$PAIRING_SECONDS"
printf 'Keyboard routing is paused until scripts/resume-hid-routing.sh runs.\n'
