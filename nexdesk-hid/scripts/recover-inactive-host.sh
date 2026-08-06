#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ]; then
    echo "usage: $0 HOST_BLUETOOTH_ADDRESS EXPECTED_SELECTED_ROUTE" >&2
    exit 2
fi

PEER=${1^^}
EXPECTED_ROUTE=$2
if ! [[ $PEER =~ ^([[:xdigit:]]{2}:){5}[[:xdigit:]]{2}$ ]]; then
    echo "invalid Bluetooth peer address: $PEER" >&2
    exit 2
fi
if ! [[ $EXPECTED_ROUTE =~ ^[[:alnum:]_.-]+$ ]]; then
    echo "invalid expected route: $EXPECTED_ROUTE" >&2
    exit 2
fi

BUSCTL=${NEXDESK_BUSCTL:-busctl}
SLEEP=${NEXDESK_SLEEP:-sleep}
BLUETOOTH_SYSFS=${NEXDESK_BLUETOOTH_SYSFS:-/sys/class/bluetooth}
ROUTE_STATE=${NEXDESK_ROUTE_STATE:-/run/nexdesk-hid/selected}
STABLE_POLLS=${NEXDESK_HOST_RECOVERY_STABLE_POLLS:-10}
POLL_ATTEMPTS=${NEXDESK_HOST_RECOVERY_POLL_ATTEMPTS:-40}
for value in "$STABLE_POLLS" "$POLL_ATTEMPTS"; do
    if ! [[ $value =~ ^[1-9][0-9]*$ ]]; then
        echo "invalid host recovery poll count: $value" >&2
        exit 2
    fi
done

current_route() {
    local route
    if ! IFS= read -r route <"$ROUTE_STATE"; then
        printf 'unavailable'
        return
    fi
    printf '%s' "$route"
}

route_is_stable() {
    [ "$(current_route)" = "$EXPECTED_ROUTE" ]
}

defer_for_route_change() {
    printf 'host-recovery state=deferred peer=%s expected_route=%s current_route=%s action=none\n' \
        "$PEER" "$EXPECTED_ROUTE" "$(current_route)"
}

# A quick handoff away and back must not disconnect a host that has become
# active again. Require the new route to remain stable before touching BlueZ.
for ((attempt = 1; attempt <= STABLE_POLLS; attempt++)); do
    if ! route_is_stable; then
        defer_for_route_change
        exit 0
    fi
    "$SLEEP" 0.05
done

peer_path=dev_${PEER//:/_}
declare -a trackpad_adapters=()
declare -a trackpad_devices=()
declare -a keyboard_adapters=()
declare -a keyboard_devices=()
shopt -s nullglob
for adapter_path in "$BLUETOOTH_SYSFS"/hci*; do
    adapter=${adapter_path##*/}
    alias=$(
        "$BUSCTL" --system get-property \
            org.bluez "/org/bluez/$adapter" org.bluez.Adapter1 Alias 2>/dev/null \
            || true
    )
    case $alias in
        *"Nexdesk Trackpad"*)
            adapter_group=trackpad
            ;;
        *"Nexdesk Keyboard"*)
            adapter_group=keyboard
            ;;
        *)
            continue
            ;;
    esac

    device="/org/bluez/$adapter/$peer_path"
    connected=$(
        "$BUSCTL" --system get-property \
            org.bluez "$device" org.bluez.Device1 Connected 2>/dev/null \
            || true
    )
    if [ "$connected" = "b true" ]; then
        if [ "$adapter_group" = trackpad ]; then
            trackpad_adapters+=("$adapter")
            trackpad_devices+=("$device")
        else
            keyboard_adapters+=("$adapter")
            keyboard_devices+=("$device")
        fi
    fi
done

# Drop the Trackpad path first. If the route changes during this narrow window,
# preserve the keyboard path so the newly active host still has a recovery key.
adapters=("${trackpad_adapters[@]}" "${keyboard_adapters[@]}")
devices=("${trackpad_devices[@]}" "${keyboard_devices[@]}")
if [ "${#devices[@]}" -eq 0 ]; then
    printf 'host-recovery state=already-disconnected peer=%s adapters=none action=none\n' "$PEER"
    exit 0
fi

for device in "${devices[@]}"; do
    if ! route_is_stable; then
        defer_for_route_change
        exit 0
    fi
    if ! "$BUSCTL" --system call \
        org.bluez "$device" org.bluez.Device1 Disconnect >/dev/null; then
        connected=$(
            "$BUSCTL" --system get-property \
                org.bluez "$device" org.bluez.Device1 Connected 2>/dev/null \
                || true
        )
        if [ "$connected" = "b true" ]; then
            echo "failed to disconnect inactive host device $device" >&2
            exit 1
        fi
    fi
done

for ((attempt = 1; attempt <= POLL_ATTEMPTS; attempt++)); do
    all_disconnected=1
    for device in "${devices[@]}"; do
        connected=$(
            "$BUSCTL" --system get-property \
                org.bluez "$device" org.bluez.Device1 Connected 2>/dev/null \
                || true
        )
        if [ "$connected" = "b true" ]; then
            all_disconnected=0
            break
        fi
    done
    if [ "$all_disconnected" -eq 1 ]; then
        adapters_csv=$(IFS=,; printf '%s' "${adapters[*]}")
        printf 'host-recovery state=disconnected peer=%s adapters=%s action=router-managed-reconnect\n' \
            "$PEER" "$adapters_csv"
        exit 0
    fi
    "$SLEEP" 0.05
done

echo "timed out disconnecting inactive host $PEER" >&2
exit 1
