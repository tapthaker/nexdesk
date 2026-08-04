#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: $0 TRACKPAD_ADAPTER_ADDRESS PHYSICAL_TRACKPAD_ADDRESS" >&2
    exit 2
fi

adapter_address=$1
trackpad_address=$2
for address in "$adapter_address" "$trackpad_address"; do
    if [[ ! $address =~ ^([[:xdigit:]]{2}:){5}[[:xdigit:]]{2}$ ]]; then
        echo "invalid Bluetooth address: $address" >&2
        exit 2
    fi
done

HCICONFIG=${NEXDESK_HCICONFIG:-hciconfig}
BUSCTL=${NEXDESK_BUSCTL:-busctl}
SYSTEMCTL=${NEXDESK_SYSTEMCTL:-systemctl}
SLEEP=${NEXDESK_SLEEP:-sleep}
POLL_ATTEMPTS=${NEXDESK_DISCONNECT_POLL_ATTEMPTS:-40}
SETTLE_SECONDS=2

if [[ ! $POLL_ATTEMPTS =~ ^[1-9][0-9]*$ ]]; then
    echo "NEXDESK_DISCONNECT_POLL_ATTEMPTS must be a positive integer" >&2
    exit 2
fi

adapter_name=$(
    "$HCICONFIG" -a | awk -v target="$adapter_address" '
        /^hci[0-9]+:/ {
            sub(/:/, "", $1)
            hci = $1
        }
        /^[[:space:]]+BD Address:/ && toupper($3) == toupper(target) {
            print hci
            exit
        }
    '
)

normalized_adapter=${adapter_address^^}
normalized_trackpad=${trackpad_address^^}
if [[ -z $adapter_name ]]; then
    printf 'trackpad-source-disconnect adapter=unavailable adapter_address=%s peer=%s state=skipped cause=adapter-unavailable\n' \
        "$normalized_adapter" "$normalized_trackpad"
    exit 0
fi

quiesce_adapter() {
    local system_state
    system_state=$("$SYSTEMCTL" is-system-running 2>/dev/null || true)
    if [[ $system_state == stopping ]]; then
        if ! "$HCICONFIG" "$adapter_name" down; then
            echo "failed to power down Trackpad adapter $adapter_name during shutdown" >&2
            return 1
        fi
    fi

    "$SLEEP" "$SETTLE_SECONDS"
    if [[ $system_state == stopping ]]; then
        printf 'trackpad-adapter-shutdown adapter=%s adapter_address=%s state=powered-down settle_seconds=%s\n' \
            "$adapter_name" "$normalized_adapter" "$SETTLE_SECONDS"
    fi
}

device_path="/org/bluez/$adapter_name/dev_${normalized_trackpad//:/_}"
if ! connected=$(
    "$BUSCTL" --system get-property \
        org.bluez "$device_path" org.bluez.Device1 Connected 2>/dev/null
); then
    quiesce_adapter
    printf 'trackpad-source-disconnect adapter=%s adapter_address=%s peer=%s state=already-disconnected cause=device-unavailable settle_seconds=%s\n' \
        "$adapter_name" "$normalized_adapter" "$normalized_trackpad" \
        "$SETTLE_SECONDS"
    exit 0
fi

if [[ $connected != 'b true' ]]; then
    quiesce_adapter
    printf 'trackpad-source-disconnect adapter=%s adapter_address=%s peer=%s state=already-disconnected settle_seconds=%s\n' \
        "$adapter_name" "$normalized_adapter" "$normalized_trackpad" \
        "$SETTLE_SECONDS"
    exit 0
fi

if ! "$BUSCTL" --system call \
    org.bluez "$device_path" org.bluez.Device1 Disconnect; then
    echo "failed to request physical Trackpad disconnect on $adapter_name" >&2
    exit 1
fi

for ((attempt = 1; attempt <= POLL_ATTEMPTS; attempt++)); do
    if ! connected=$(
        "$BUSCTL" --system get-property \
            org.bluez "$device_path" org.bluez.Device1 Connected 2>/dev/null
    ); then
        quiesce_adapter
        printf 'trackpad-source-disconnect adapter=%s adapter_address=%s peer=%s state=disconnected cause=device-removed settle_seconds=%s\n' \
            "$adapter_name" "$normalized_adapter" "$normalized_trackpad" \
            "$SETTLE_SECONDS"
        exit 0
    fi
    if [[ $connected != 'b true' ]]; then
        quiesce_adapter
        printf 'trackpad-source-disconnect adapter=%s adapter_address=%s peer=%s state=disconnected settle_seconds=%s\n' \
            "$adapter_name" "$normalized_adapter" "$normalized_trackpad" \
            "$SETTLE_SECONDS"
        exit 0
    fi
    "$SLEEP" 0.05
done

echo "physical Trackpad remained connected on $adapter_name after the disconnect request" >&2
exit 1
