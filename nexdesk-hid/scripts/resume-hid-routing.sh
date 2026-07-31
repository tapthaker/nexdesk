#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
KEYBOARD_ADAPTER=${NEXDESK_KEYBOARD_ADAPTER:-88:A2:9E:5E:6D:88}

ssh "$HOST" "set -e
    sudo systemctl stop nexdesk-trackpad-pairing.service nexdesk-hid-pairing.service 2>/dev/null || true
    keyboard_hci=\$(for address in /sys/class/bluetooth/hci*/address; do
        if [ \"\$(cat \"\$address\")\" = '$KEYBOARD_ADAPTER' ]; then
            basename \"\$(dirname \"\$address\")\"
            break
        fi
    done)
    test -n \"\$keyboard_hci\"
    sudo busctl set-property org.bluez /org/bluez/\"\$keyboard_hci\" \
        org.bluez.Adapter1 Powered b true
    sudo systemctl enable nexdesk-hid.service nexdesk-trackpad.service
    sudo systemctl start nexdesk-hid.service nexdesk-trackpad.service"

printf 'Resumed keyboard and trackpad routing on %s.\n' "$HOST"
