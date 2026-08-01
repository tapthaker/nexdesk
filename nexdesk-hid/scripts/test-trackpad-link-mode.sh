#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
HELPER=$SCRIPT_DIR/trackpad-link-mode.sh
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT

cat >"$TMP_DIR/btmgmt" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ ${1:-} == info ]]
cat <<'INFO'
hci0:	Primary controller
	addr 88:A2:9E:5E:6D:88 version 9 manufacturer 305 class 0x002540
hci1:	Primary controller
	addr 6C:4C:BC:B5:44:FE version 10 manufacturer 93 class 0x002580
INFO
EOF

cat >"$TMP_DIR/hciconfig" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_HCICONFIG_LOG"
if [[ $# -eq 2 && $2 == lm ]]; then
    printf 'hci1:\tType: Primary  Bus: USB\n\tLink mode: %s \n' \
        "${FAKE_LINK_MODE:-ACCEPT CENTRAL}"
fi
EOF
chmod 0755 "$TMP_DIR/btmgmt" "$TMP_DIR/hciconfig"

export NEXDESK_BTMGMT=$TMP_DIR/btmgmt
export NEXDESK_HCICONFIG=$TMP_DIR/hciconfig
export FAKE_HCICONFIG_LOG=$TMP_DIR/hciconfig.log

output=$(
    "$HELPER" 6c:4c:bc:b5:44:fe
)
[[ $output == *"adapter=hci1 address=6C:4C:BC:B5:44:FE mode=CENTRAL,ACCEPT"* ]]
printf '%s\n' \
    "hci1 lm CENTRAL,ACCEPT" \
    "hci1 lm" >"$TMP_DIR/expected.log"
cmp "$TMP_DIR/expected.log" "$FAKE_HCICONFIG_LOG"

if "$HELPER" 00:00:00:00:00:00 >"$TMP_DIR/not-found.out" 2>"$TMP_DIR/not-found.err"; then
    echo "missing adapter unexpectedly succeeded" >&2
    exit 1
fi
grep -Fq "Bluetooth adapter 00:00:00:00:00:00 was not found" "$TMP_DIR/not-found.err"

export FAKE_LINK_MODE="PERIPHERAL ACCEPT"
if "$HELPER" 6C:4C:BC:B5:44:FE >"$TMP_DIR/bad-mode.out" 2>"$TMP_DIR/bad-mode.err"; then
    echo "invalid link mode unexpectedly succeeded" >&2
    exit 1
fi
grep -Fq "failed to verify CENTRAL,ACCEPT link mode on hci1" "$TMP_DIR/bad-mode.err"

if "$HELPER" invalid >"$TMP_DIR/invalid.out" 2>"$TMP_DIR/invalid.err"; then
    echo "invalid address unexpectedly succeeded" >&2
    exit 1
fi
grep -Fq "invalid Bluetooth adapter address: invalid" "$TMP_DIR/invalid.err"

printf 'trackpad link-mode tests passed\n'
