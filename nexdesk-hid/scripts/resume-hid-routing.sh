#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
KEYBOARD_ADAPTER=${NEXDESK_KEYBOARD_ADAPTER:-88:A2:9E:5E:6D:88}
TRACKPAD_ADAPTER=${NEXDESK_TRACKPAD_ADAPTER:-6C:4C:BC:B5:44:FE}
LEFT_HOST=${NEXDESK_LEFT_HOST:-E8:BF:B8:59:59:06}
RIGHT_HOST=${NEXDESK_RIGHT_HOST:-68:5E:DD:55:7F:56}
ENABLE_TRACKPAD=${NEXDESK_ENABLE_TRACKPAD:-0}

if [[ $ENABLE_TRACKPAD != 0 && $ENABLE_TRACKPAD != 1 ]]; then
    echo "NEXDESK_ENABLE_TRACKPAD must be 0 or 1" >&2
    exit 1
fi

ssh "$HOST" "set -e
    sudo systemctl stop nexdesk-trackpad-pairing.service nexdesk-hid-pairing.service 2>/dev/null || true
    sudo /usr/local/libexec/nexdesk-bluez-device-id runtime
    sudo systemctl restart bluetooth.service
    keyboard_hci=\$(btmgmt info | awk -v target='$KEYBOARD_ADAPTER' '
        /^hci[0-9]+:/ { sub(/:/, \"\", \$1); hci=\$1 }
        /^[[:space:]]+addr / && \$2 == target { print hci; exit }
    ')
    trackpad_hci=\$(btmgmt info | awk -v target='$TRACKPAD_ADAPTER' '
        /^hci[0-9]+:/ { sub(/:/, \"\", \$1); hci=\$1 }
        /^[[:space:]]+addr / && \$2 == target { print hci; exit }
    ')
    test -n \"\$keyboard_hci\"
    test -n \"\$trackpad_hci\"
    for hci in \"\$keyboard_hci\" \"\$trackpad_hci\"; do
        powered_on=0
        for attempt in 1 2 3 4 5; do
            if sudo busctl set-property org.bluez /org/bluez/\"\$hci\" \
                org.bluez.Adapter1 Powered b true; then
                powered_on=1
                break
            fi
            sleep 1
        done
        test \"\$powered_on\" = 1
    done
    for peer in '$LEFT_HOST' '$RIGHT_HOST'; do
        device=/org/bluez/\"\$trackpad_hci\"/dev_\$(printf '%s' \"\$peer\" | tr : _)
        sudo busctl set-property org.bluez \"\$device\" \
            org.bluez.Device1 Trusted b true 2>/dev/null || true
    done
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
