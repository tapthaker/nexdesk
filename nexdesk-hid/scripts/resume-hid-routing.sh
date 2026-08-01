#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
KEYBOARD_ADAPTER=${NEXDESK_KEYBOARD_ADAPTER:-88:A2:9E:5E:6D:88}
ENABLE_TRACKPAD=${NEXDESK_ENABLE_TRACKPAD:-0}

if [[ $ENABLE_TRACKPAD != 0 && $ENABLE_TRACKPAD != 1 ]]; then
    echo "NEXDESK_ENABLE_TRACKPAD must be 0 or 1" >&2
    exit 1
fi

ssh "$HOST" "set -e
    sudo systemctl stop nexdesk-trackpad-pairing.service nexdesk-hid-pairing.service 2>/dev/null || true
    sudo /usr/local/libexec/nexdesk-bluez-device-id restore
    sudo systemctl restart bluetooth.service
    keyboard_hci=\$(btmgmt info | awk -v target='$KEYBOARD_ADAPTER' '
        /^hci[0-9]+:/ { sub(/:/, \"\", \$1); hci=\$1 }
        /^[[:space:]]+addr / && \$2 == target { print hci; exit }
    ')
    test -n \"\$keyboard_hci\"
    sudo busctl set-property org.bluez /org/bluez/\"\$keyboard_hci\" \
        org.bluez.Adapter1 Powered b true
    sudo systemctl enable nexdesk-hid.service
    sudo systemctl start nexdesk-hid.service
    if [ '$ENABLE_TRACKPAD' = 1 ]; then
        sudo systemctl enable --now nexdesk-trackpad.service
    else
        sudo systemctl disable --now nexdesk-trackpad.service 2>/dev/null || true
    fi"

if [[ $ENABLE_TRACKPAD == 1 ]]; then
    printf 'Resumed keyboard and experimental trackpad routing on %s.\n' "$HOST"
else
    printf 'Resumed stable keyboard-only routing on %s.\n' "$HOST"
fi
