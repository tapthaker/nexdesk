#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
HELPER=$SCRIPT_DIR/trackpad-source-disconnect.sh
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT

cat >"$TMP_DIR/hciconfig" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_HCICONFIG_LOG"
if [[ ${1:-} == -a ]]; then
    printf '%s\n' \
        'hci0: Type: Primary  Bus: UART' \
        '    BD Address: 88:A2:9E:5E:6D:88  ACL MTU: 1021:8'
    if [[ ${FAKE_NO_TRACKPAD_ADAPTER:-0} != 1 ]]; then
        printf '%s\n' \
            'hci1: Type: Primary  Bus: USB' \
            '    BD Address: 6C:4C:BC:B5:44:FE  ACL MTU: 1021:6'
    fi
elif [[ ${1:-} == hci1 && ${2:-} == down ]]; then
    [[ ${FAKE_HCICONFIG_DOWN_FAILURE:-0} != 1 ]]
else
    exit 2
fi
EOF

cat >"$TMP_DIR/busctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_BUSCTL_LOG"
[[ ${1:-} == --system ]]
case ${2:-} in
    get-property)
        if [[ ${FAKE_DEVICE_MISSING:-0} == 1 ]]; then
            exit 1
        fi
        if [[ ${FAKE_CONNECTED:-1} == 0 ]]; then
            printf 'b false\n'
        elif [[ -e $FAKE_DISCONNECTED_MARKER && ${FAKE_STAYS_CONNECTED:-0} != 1 ]]; then
            printf 'b false\n'
        else
            printf 'b true\n'
        fi
        ;;
    call)
        [[ ${FAKE_DISCONNECT_FAILURE:-0} != 1 ]]
        touch "$FAKE_DISCONNECTED_MARKER"
        ;;
    *)
        exit 2
        ;;
esac
EOF

cat >"$TMP_DIR/systemctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ ${1:-} == is-system-running ]]
printf '%s\n' "${FAKE_SYSTEM_STATE:-running}"
EOF

cat >"$TMP_DIR/sleep" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_SLEEP_LOG"
EOF
chmod 0755 "$TMP_DIR/hciconfig" "$TMP_DIR/busctl" \
    "$TMP_DIR/systemctl" "$TMP_DIR/sleep"

export NEXDESK_HCICONFIG=$TMP_DIR/hciconfig
export NEXDESK_BUSCTL=$TMP_DIR/busctl
export NEXDESK_SYSTEMCTL=$TMP_DIR/systemctl
export NEXDESK_SLEEP=$TMP_DIR/sleep
export NEXDESK_DISCONNECT_POLL_ATTEMPTS=2
export FAKE_BUSCTL_LOG=$TMP_DIR/busctl.log
export FAKE_HCICONFIG_LOG=$TMP_DIR/hciconfig.log
export FAKE_SLEEP_LOG=$TMP_DIR/sleep.log
export FAKE_DISCONNECTED_MARKER=$TMP_DIR/disconnected

reset_fakes() {
    rm -f "$FAKE_BUSCTL_LOG" "$FAKE_HCICONFIG_LOG" \
        "$FAKE_SLEEP_LOG" "$FAKE_DISCONNECTED_MARKER"
    unset FAKE_CONNECTED FAKE_DEVICE_MISSING FAKE_DISCONNECT_FAILURE \
        FAKE_STAYS_CONNECTED FAKE_NO_TRACKPAD_ADAPTER \
        FAKE_SYSTEM_STATE FAKE_HCICONFIG_DOWN_FAILURE
}

reset_fakes
output=$(
    "$HELPER" 6c:4c:bc:b5:44:fe 00:81:2a:90:96:9a </dev/null
)
[[ $output == *"adapter=hci1 adapter_address=6C:4C:BC:B5:44:FE peer=00:81:2A:90:96:9A state=disconnected settle_seconds=2"* ]]
grep -Fq 'get-property org.bluez /org/bluez/hci1/dev_00_81_2A_90_96_9A org.bluez.Device1 Connected' "$FAKE_BUSCTL_LOG"
grep -Fq 'call org.bluez /org/bluez/hci1/dev_00_81_2A_90_96_9A org.bluez.Device1 Disconnect' "$FAKE_BUSCTL_LOG"
grep -Fxq '2' "$FAKE_SLEEP_LOG"

reset_fakes
export FAKE_CONNECTED=0
output=$(
    "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A </dev/null
)
[[ $output == *"state=already-disconnected settle_seconds=2"* ]]
if grep -Fq ' call ' "$FAKE_BUSCTL_LOG"; then
    echo 'an already-disconnected source received a disconnect call' >&2
    exit 1
fi
grep -Fxq '2' "$FAKE_SLEEP_LOG"
if grep -Fxq 'hci1 down' "$FAKE_HCICONFIG_LOG"; then
    echo 'a normal service stop unexpectedly powered down the adapter' >&2
    exit 1
fi

reset_fakes
export FAKE_CONNECTED=0
export FAKE_SYSTEM_STATE=stopping
output=$(
    "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A </dev/null
)
[[ $output == *"trackpad-adapter-shutdown adapter=hci1 adapter_address=6C:4C:BC:B5:44:FE state=powered-down settle_seconds=2"* ]]
[[ $output == *"state=already-disconnected settle_seconds=2"* ]]
grep -Fxq 'hci1 down' "$FAKE_HCICONFIG_LOG"
grep -Fxq '2' "$FAKE_SLEEP_LOG"

reset_fakes
export FAKE_DEVICE_MISSING=1
output=$(
    "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A </dev/null
)
[[ $output == *"state=already-disconnected cause=device-unavailable settle_seconds=2"* ]]
grep -Fxq '2' "$FAKE_SLEEP_LOG"

reset_fakes
export FAKE_NO_TRACKPAD_ADAPTER=1
output=$(
    "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A </dev/null
)
[[ $output == *"state=skipped cause=adapter-unavailable"* ]]
if [[ -e $FAKE_SLEEP_LOG ]]; then
    echo 'an unavailable adapter unexpectedly entered the settle delay' >&2
    exit 1
fi

reset_fakes
export FAKE_DISCONNECT_FAILURE=1
if "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A \
    >"$TMP_DIR/call-failure.out" 2>"$TMP_DIR/call-failure.err"; then
    echo 'failed BlueZ disconnect unexpectedly succeeded' >&2
    exit 1
fi
grep -Fq 'failed to request physical Trackpad disconnect on hci1' \
    "$TMP_DIR/call-failure.err"

reset_fakes
export FAKE_CONNECTED=0
export FAKE_SYSTEM_STATE=stopping
export FAKE_HCICONFIG_DOWN_FAILURE=1
if "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A \
    >"$TMP_DIR/down-failure.out" 2>"$TMP_DIR/down-failure.err"; then
    echo 'failed adapter shutdown unexpectedly succeeded' >&2
    exit 1
fi
grep -Fq 'failed to power down Trackpad adapter hci1 during shutdown' \
    "$TMP_DIR/down-failure.err"

reset_fakes
export FAKE_STAYS_CONNECTED=1
if "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A \
    >"$TMP_DIR/still-connected.out" 2>"$TMP_DIR/still-connected.err"; then
    echo 'a source that stayed connected unexpectedly succeeded' >&2
    exit 1
fi
grep -Fq 'physical Trackpad remained connected on hci1' \
    "$TMP_DIR/still-connected.err"
[[ $(wc -l <"$FAKE_SLEEP_LOG") -eq 2 ]]

reset_fakes
if "$HELPER" invalid 00:81:2A:90:96:9A \
    >"$TMP_DIR/invalid.out" 2>"$TMP_DIR/invalid.err"; then
    echo 'invalid adapter address unexpectedly succeeded' >&2
    exit 1
fi
grep -Fq 'invalid Bluetooth address: invalid' "$TMP_DIR/invalid.err"

if NEXDESK_DISCONNECT_POLL_ATTEMPTS=0 \
    "$HELPER" 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A \
    >"$TMP_DIR/invalid-poll.out" 2>"$TMP_DIR/invalid-poll.err"; then
    echo 'invalid poll count unexpectedly succeeded' >&2
    exit 1
fi
grep -Fq 'NEXDESK_DISCONNECT_POLL_ATTEMPTS must be a positive integer' \
    "$TMP_DIR/invalid-poll.err"

printf 'trackpad source-disconnect tests passed\n'
