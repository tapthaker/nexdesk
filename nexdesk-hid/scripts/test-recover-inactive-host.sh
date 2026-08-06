#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
RECOVER=$SCRIPT_DIR/recover-inactive-host.sh
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT
mkdir -p "$TMP_DIR/bin" "$TMP_DIR/sys/class/bluetooth"/{hci0,hci1,hci2} "$TMP_DIR/state"

cat >"$TMP_DIR/bin/busctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_BUSCTL_LOG"
[[ ${1:-} == --system ]]
operation=${2:-}
path=${4:-}
interface=${5:-}
member=${6:-}
adapter=${path#/org/bluez/}
adapter=${adapter%%/*}
case "$operation:$interface:$member" in
    get-property:org.bluez.Adapter1:Alias)
        case $adapter in
            hci0) printf 's "Nexdesk Keyboard"\n' ;;
            hci1) printf 's "Nexdesk Trackpad"\n' ;;
            *) printf 's "Unrelated Adapter"\n' ;;
        esac
        ;;
    get-property:org.bluez.Device1:Connected)
        cat "$FAKE_STATE_DIR/$adapter"
        ;;
    call:org.bluez.Device1:Disconnect)
        if [ "${FAKE_STICKY:-0}" != 1 ]; then
            printf 'b false\n' >"$FAKE_STATE_DIR/$adapter"
        fi
        if [ "${FAKE_CHANGE_ROUTE_AFTER_TRACKPAD:-0}" = 1 ] && [ "$adapter" = hci1 ]; then
            printf 'right\n' >"$FAKE_ROUTE_STATE"
        fi
        ;;
    *)
        echo "unexpected busctl invocation: $*" >&2
        exit 1
        ;;
esac
EOF

cat >"$TMP_DIR/bin/sleep" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_SLEEP_LOG"
EOF
chmod 0755 "$TMP_DIR/bin/busctl" "$TMP_DIR/bin/sleep"

export NEXDESK_BUSCTL=$TMP_DIR/bin/busctl
export NEXDESK_SLEEP=$TMP_DIR/bin/sleep
export NEXDESK_BLUETOOTH_SYSFS=$TMP_DIR/sys/class/bluetooth
export NEXDESK_ROUTE_STATE=$TMP_DIR/selected
export NEXDESK_HOST_RECOVERY_STABLE_POLLS=2
export NEXDESK_HOST_RECOVERY_POLL_ATTEMPTS=2
export FAKE_BUSCTL_LOG=$TMP_DIR/busctl.log
export FAKE_SLEEP_LOG=$TMP_DIR/sleep.log
export FAKE_STATE_DIR=$TMP_DIR/state
export FAKE_ROUTE_STATE=$NEXDESK_ROUTE_STATE

reset_connected() {
    : >"$FAKE_BUSCTL_LOG"
    : >"$FAKE_SLEEP_LOG"
    printf 'b true\n' >"$FAKE_STATE_DIR/hci0"
    printf 'b true\n' >"$FAKE_STATE_DIR/hci1"
    printf 'b true\n' >"$FAKE_STATE_DIR/hci2"
}

printf 'left\n' >"$NEXDESK_ROUTE_STATE"
reset_connected
output=$("$RECOVER" 68:5e:dd:55:7f:56 left)
[[ $output == 'host-recovery state=disconnected peer=68:5E:DD:55:7F:56 adapters=hci1,hci0 action=router-managed-reconnect' ]]
grep -Fq 'call org.bluez /org/bluez/hci0/dev_68_5E_DD_55_7F_56 org.bluez.Device1 Disconnect' "$FAKE_BUSCTL_LOG"
grep -Fq 'call org.bluez /org/bluez/hci1/dev_68_5E_DD_55_7F_56 org.bluez.Device1 Disconnect' "$FAKE_BUSCTL_LOG"
if grep -Fq 'call org.bluez /org/bluez/hci2/' "$FAKE_BUSCTL_LOG"; then
    echo 'recovery must ignore non-Nexdesk adapters' >&2
    exit 1
fi

printf 'b false\n' >"$FAKE_STATE_DIR/hci0"
printf 'b false\n' >"$FAKE_STATE_DIR/hci1"
: >"$FAKE_BUSCTL_LOG"
output=$("$RECOVER" 68:5E:DD:55:7F:56 left)
[[ $output == 'host-recovery state=already-disconnected peer=68:5E:DD:55:7F:56 adapters=none action=none' ]]
if grep -Fq ' call ' "$FAKE_BUSCTL_LOG"; then
    echo 'already-disconnected recovery must not request a disconnect' >&2
    exit 1
fi

reset_connected
export FAKE_STICKY=1
if "$RECOVER" 68:5E:DD:55:7F:56 left >"$TMP_DIR/sticky.out" 2>"$TMP_DIR/sticky.err"; then
    echo 'recovery should fail when links remain connected' >&2
    exit 1
fi
grep -Fq 'timed out disconnecting inactive host 68:5E:DD:55:7F:56' "$TMP_DIR/sticky.err"
unset FAKE_STICKY

reset_connected
printf 'left\n' >"$NEXDESK_ROUTE_STATE"
export FAKE_CHANGE_ROUTE_AFTER_TRACKPAD=1
output=$("$RECOVER" 68:5E:DD:55:7F:56 left)
[[ $output == 'host-recovery state=deferred peer=68:5E:DD:55:7F:56 expected_route=left current_route=right action=none' ]]
grep -Fq 'call org.bluez /org/bluez/hci1/dev_68_5E_DD_55_7F_56 org.bluez.Device1 Disconnect' "$FAKE_BUSCTL_LOG"
if grep -Fq 'call org.bluez /org/bluez/hci0/dev_68_5E_DD_55_7F_56 org.bluez.Device1 Disconnect' "$FAKE_BUSCTL_LOG"; then
    echo 'route changes during recovery must preserve the keyboard link' >&2
    exit 1
fi
unset FAKE_CHANGE_ROUTE_AFTER_TRACKPAD

reset_connected
printf 'right\n' >"$NEXDESK_ROUTE_STATE"
: >"$FAKE_BUSCTL_LOG"
output=$("$RECOVER" 68:5E:DD:55:7F:56 left)
[[ $output == 'host-recovery state=deferred peer=68:5E:DD:55:7F:56 expected_route=left current_route=right action=none' ]]
if grep -Fq ' call ' "$FAKE_BUSCTL_LOG"; then
    echo 'route-changed recovery must not request a disconnect' >&2
    exit 1
fi

if "$RECOVER" invalid left >"$TMP_DIR/invalid.out" 2>"$TMP_DIR/invalid.err"; then
    echo 'recovery should reject an invalid peer address' >&2
    exit 1
fi
grep -Fq 'invalid Bluetooth peer address: INVALID' "$TMP_DIR/invalid.err"

printf 'inactive host recovery tests passed\n'
