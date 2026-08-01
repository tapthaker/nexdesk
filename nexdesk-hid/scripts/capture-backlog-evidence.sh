#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 7 ]; then
    echo "usage: $0 PEER SAMPLES P50_US P95_US P99_US MAX_US CONSECUTIVE_WINDOWS" >&2
    exit 2
fi

PEER=$1
SAMPLES=$2
P50_US=$3
P95_US=$4
P99_US=$5
MAX_US=$6
CONSECUTIVE_WINDOWS=$7

if ! [[ $PEER =~ ^([[:xdigit:]]{2}:){5}[[:xdigit:]]{2}$ ]]; then
    echo "invalid Bluetooth peer address: $PEER" >&2
    exit 2
fi
for value in "$SAMPLES" "$P50_US" "$P95_US" "$P99_US" "$MAX_US" "$CONSECUTIVE_WINDOWS"; do
    if ! [[ $value =~ ^[0-9]+$ ]]; then
        echo "invalid numeric incident value: $value" >&2
        exit 2
    fi
done

EVIDENCE_DIR=${NEXDESK_BACKLOG_EVIDENCE_DIR:-/var/lib/nexdesk-hid/backlog-incidents}
EVENT_LOG_DIR=${NEXDESK_EVENT_LOG_DIR:-/var/lib/nexdesk-hid}
KEEP_BUNDLES=${NEXDESK_BACKLOG_EVIDENCE_KEEP:-6}
if ! [[ $KEEP_BUNDLES =~ ^[1-9][0-9]*$ ]]; then
    echo "invalid evidence retention count: $KEEP_BUNDLES" >&2
    exit 2
fi

umask 077
mkdir -p "$EVIDENCE_DIR"
WORK_DIR=$(mktemp -d "$EVIDENCE_DIR/.backlog-evidence.XXXXXX")
VERIFY_DIR=
BUNDLE_TMP=
CHECKSUM_TMP=
cleanup() {
    rm -rf "$WORK_DIR"
    if [ -n "$VERIFY_DIR" ]; then
        rm -rf "$VERIFY_DIR"
    fi
    if [ -n "$BUNDLE_TMP" ]; then
        rm -f "$BUNDLE_TMP"
    fi
    if [ -n "$CHECKSUM_TMP" ]; then
        rm -f "$CHECKSUM_TMP"
    fi
}
trap cleanup EXIT

TIMESTAMP=$(date -u +%Y%m%dT%H%M%S.%NZ)
SAFE_PEER=${PEER//:/_}
BASENAME="nexdesk-backlog-${TIMESTAMP}-${SAFE_PEER}"
BUNDLE="$EVIDENCE_DIR/$BASENAME.tar.gz"
BUNDLE_TMP="$EVIDENCE_DIR/.$BASENAME.tar.gz.tmp"
CHECKSUM_FILE="$BUNDLE.sha256"
CHECKSUM_TMP="$EVIDENCE_DIR/.$BASENAME.sha256.tmp"

{
    printf 'schema=nexdesk-backlog-evidence-v1\n'
    printf 'collected_utc=%s\n' "$TIMESTAMP"
    printf 'peer=%s\n' "$PEER"
    printf 'samples=%s\n' "$SAMPLES"
    printf 'latency_p50_us=%s\n' "$P50_US"
    printf 'latency_p95_us=%s\n' "$P95_US"
    printf 'latency_p99_us=%s\n' "$P99_US"
    printf 'latency_max_us=%s\n' "$MAX_US"
    printf 'consecutive_severe_windows=%s\n' "$CONSECUTIVE_WINDOWS"
    printf 'boot_id='; cat /proc/sys/kernel/random/boot_id 2>/dev/null || printf 'unavailable\n'
    printf 'selected='; cat /run/nexdesk-hid/selected 2>/dev/null || printf 'unavailable\n'
    printf 'binary_sha256='; sha256sum /usr/local/bin/nexdesk-hid 2>/dev/null | awk '{print $1}' || printf 'unavailable\n'
} >"$WORK_DIR/manifest.txt"

{
    printf '===== captured =====\n'
    date --iso-8601=ns 2>&1 || true
    printf '\n===== controllers =====\n'
    timeout 3s hciconfig -a 2>&1 || true
    for adapter in /sys/class/bluetooth/hci*; do
        [ -e "$adapter" ] || continue
        name=${adapter##*/}
        printf '\n===== %s connections =====\n' "$name"
        timeout 3s hcitool -i "$name" con 2>&1 || true
    done
    printf '\n===== trackpad service =====\n'
    timeout 3s systemctl show nexdesk-trackpad.service \
        -p ActiveState -p SubState -p MainPID -p InvocationID -p NRestarts \
        -p ExecMainStartTimestamp -p ExecMainStatus -p Result 2>&1 || true
    printf '\n===== keyboard service =====\n'
    timeout 3s systemctl show nexdesk-hid.service \
        -p ActiveState -p SubState -p MainPID -p InvocationID -p NRestarts \
        -p ExecMainStartTimestamp -p ExecMainStatus -p Result 2>&1 || true
    printf '\n===== bluetooth service =====\n'
    timeout 3s systemctl show bluetooth.service \
        -p ActiveState -p SubState -p MainPID -p NRestarts -p Result 2>&1 || true
} >"$WORK_DIR/runtime-state.txt"

{
    shopt -s nullglob
    logs=("$EVENT_LOG_DIR"/trackpad-events.log*)
    if [ "${#logs[@]}" -eq 0 ]; then
        printf 'trackpad persistent event log unavailable\n'
    else
        for log in "${logs[@]}"; do
            printf '===== %s =====\n' "$(basename "$log")"
            tail -n 1000 "$log" 2>&1 || true
        done
    fi
} >"$WORK_DIR/persistent-trackpad-events.log"

{
    printf '===== kernel Bluetooth messages =====\n'
    timeout 3s journalctl -b -k --since '-10 minutes' --no-pager -n 1000 \
        --output=short-iso-precise 2>&1 \
        | grep -Ei 'Bluetooth|hci[0-9]|btusb|hci_uart' || true
} >"$WORK_DIR/kernel-bluetooth.log"

(
    cd "$WORK_DIR"
    sha256sum manifest.txt runtime-state.txt persistent-trackpad-events.log \
        kernel-bluetooth.log >SHA256SUMS
)

tar -C "$WORK_DIR" -czf "$BUNDLE_TMP" .
VERIFY_DIR=$(mktemp -d "$EVIDENCE_DIR/.backlog-verify.XXXXXX")
tar -xzf "$BUNDLE_TMP" -C "$VERIFY_DIR"
(
    cd "$VERIFY_DIR"
    sha256sum -c SHA256SUMS >/dev/null
)
BUNDLE_SHA256=$(sha256sum "$BUNDLE_TMP" | awk '{print $1}')
mv "$BUNDLE_TMP" "$BUNDLE"
BUNDLE_TMP=
printf '%s  %s\n' "$BUNDLE_SHA256" "$BUNDLE" >"$CHECKSUM_TMP"
mv "$CHECKSUM_TMP" "$CHECKSUM_FILE"
CHECKSUM_TMP=

mapfile -t BUNDLES < <(
    find "$EVIDENCE_DIR" -maxdepth 1 -type f -name 'nexdesk-backlog-*.tar.gz' \
        -printf '%T@ %p\n' | sort -n | cut -d' ' -f2-
)
while [ "${#BUNDLES[@]}" -gt "$KEEP_BUNDLES" ]; do
    oldest=${BUNDLES[0]}
    rm -f "$oldest" "$oldest.sha256"
    BUNDLES=("${BUNDLES[@]:1}")
done

printf 'backlog-evidence state=verified bundle=%s sha256=%s retained=%s\n' \
    "$BUNDLE" "$BUNDLE_SHA256" "${#BUNDLES[@]}"
