#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
POLICY=$SCRIPT_DIR/lan-only-routing.sh
HOOK=$SCRIPT_DIR/nexdesk-lan-only-dhclient-hook
UNIT=$SCRIPT_DIR/../systemd/nexdesk-lan-only.service
INSTALLER=$SCRIPT_DIR/install-lan-only-routing.sh
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT
LOG=$TMP_DIR/ip.log
STATE=$TMP_DIR/lan-only.enabled

cat >"$TMP_DIR/ip" <<'MOCK'
#!/bin/sh
printf '%s\n' "$*" >>"$NEXDESK_TEST_IP_LOG"
case "$*" in
    '-4 route del default dev eth0'|'-6 route del default dev eth0')
        exit 1
        ;;
    '-4 rule show')
        printf '%s\n' \
            '0: from all lookup local' \
            '100: from all to 192.168.86.0/24 lookup main' \
            '200: from all prohibit' \
            '32766: from all lookup main'
        ;;
    '-6 rule show')
        printf '%s\n' \
            '0: from all lookup local' \
            '100: from all to fe80::/10 lookup main' \
            '110: from all to fc00::/7 lookup main' \
            '200: from all prohibit' \
            '32766: from all lookup main'
        ;;
esac
MOCK
chmod +x "$TMP_DIR/ip"

run_policy() {
    NEXDESK_IP_BIN=$TMP_DIR/ip \
    NEXDESK_LAN_ONLY_STATE=$STATE \
    NEXDESK_TEST_IP_LOG=$LOG \
        "$POLICY" "$@"
}

run_policy apply >/dev/null
test -e "$STATE"
grep -Fxq -- '-4 rule add priority 100 to 192.168.86.0/24 lookup main' "$LOG"
grep -Fxq -- '-4 rule add priority 200 prohibit' "$LOG"
grep -Fxq -- '-6 rule add priority 100 to fe80::/10 lookup main' "$LOG"
grep -Fxq -- '-6 rule add priority 110 to fc00::/7 lookup main' "$LOG"
grep -Fxq -- '-6 rule add priority 200 prohibit' "$LOG"
grep -Fxq -- '-4 route del default dev eth0' "$LOG"
grep -Fxq -- '-6 route del default dev eth0' "$LOG"

: >"$LOG"
run_policy remove >/dev/null
test ! -e "$STATE"
grep -Fxq -- '-4 rule del priority 200 prohibit' "$LOG"
grep -Fxq -- '-6 rule del priority 200 prohibit' "$LOG"
grep -Fxq -- '-4 route replace default via 192.168.86.1 dev eth0' "$LOG"

: >"$LOG"
run_policy refresh >/dev/null
test ! -s "$LOG"

bash -n "$POLICY" "$HOOK" "$INSTALLER"
grep -Fxq 'Wants=network-pre.target' "$UNIT"
grep -Fxq 'Before=network-pre.target' "$UNIT"
grep -Fxq 'ExecStart=/usr/local/libexec/nexdesk-lan-only apply' "$UNIT"
grep -Fxq 'ExecStop=/usr/local/libexec/nexdesk-lan-only remove' "$UNIT"
grep -Fq 'BOUND|RENEW|REBIND|REBOOT|TIMEOUT' "$HOOK"
grep -Fq '/usr/local/libexec/nexdesk-lan-only refresh' "$HOOK"
grep -Fq '/run/nexdesk-lan-only.enabled' "$POLICY"
grep -Fq '/run/nexdesk-lan-only.enabled' "$HOOK"
if grep -Fq '/run/nexdesk-hid/' "$POLICY" "$HOOK"; then
    echo 'LAN-only state must not use the keyboard service RuntimeDirectory' >&2
    exit 1
fi

if "$INSTALLER" >/dev/null 2>&1; then
    echo 'installer changed routing without explicit opt-in' >&2
    exit 1
fi

printf 'LAN-only routing tests passed\n'
