#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 TRACKPAD_ADAPTER_ADDRESS" >&2
    exit 2
fi

adapter_address=$1
if [[ ! $adapter_address =~ ^([[:xdigit:]]{2}:){5}[[:xdigit:]]{2}$ ]]; then
    echo "invalid Bluetooth adapter address: $adapter_address" >&2
    exit 2
fi

BTMGMT=${NEXDESK_BTMGMT:-btmgmt}
HCICONFIG=${NEXDESK_HCICONFIG:-hciconfig}

adapter_name=$(
    "$BTMGMT" info | awk -v target="$adapter_address" '
        /^hci[0-9]+:/ {
            sub(/:/, "", $1)
            hci = $1
        }
        /^[[:space:]]+addr / && toupper($2) == toupper(target) {
            print hci
            exit
        }
    '
)

if [[ -z $adapter_name ]]; then
    echo "Bluetooth adapter $adapter_address was not found" >&2
    exit 1
fi

"$HCICONFIG" "$adapter_name" lm CENTRAL,ACCEPT
link_mode=$("$HCICONFIG" "$adapter_name" lm)
if [[ $link_mode != *CENTRAL* || $link_mode != *ACCEPT* ]]; then
    echo "failed to verify CENTRAL,ACCEPT link mode on $adapter_name" >&2
    printf '%s\n' "$link_mode" >&2
    exit 1
fi

printf 'trackpad-link-mode adapter=%s address=%s mode=CENTRAL,ACCEPT\n' \
    "$adapter_name" "${adapter_address^^}"
