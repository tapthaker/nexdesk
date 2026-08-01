#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CAPTURE=$SCRIPT_DIR/capture-backlog-evidence.sh
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT
mkdir -p "$TMP_DIR/events" "$TMP_DIR/evidence"
printf 'timestamp_unix_ms=1 bluetooth-acl peer=test state=measured\n' \
    >"$TMP_DIR/events/trackpad-events.log"

run_capture() {
    NEXDESK_BACKLOG_EVIDENCE_DIR="$TMP_DIR/evidence" \
    NEXDESK_EVENT_LOG_DIR="$TMP_DIR/events" \
    NEXDESK_BACKLOG_EVIDENCE_KEEP=2 \
        "$CAPTURE" 68:5E:DD:55:7F:56 64 10000 700000 800000 900000 2
}

OUTPUT=$(run_capture)
BUNDLE=$(printf '%s\n' "$OUTPUT" | grep -o 'bundle=[^ ]*' | cut -d= -f2-)
test -f "$BUNDLE"
test -f "$BUNDLE.sha256"
sha256sum -c "$BUNDLE.sha256" >/dev/null
VERIFY_DIR="$TMP_DIR/verify"
mkdir -p "$VERIFY_DIR"
tar -xzf "$BUNDLE" -C "$VERIFY_DIR"
(
    cd "$VERIFY_DIR"
    sha256sum -c SHA256SUMS >/dev/null
)
grep -Fxq 'schema=nexdesk-backlog-evidence-v1' "$VERIFY_DIR/manifest.txt"
grep -Fxq 'peer=68:5E:DD:55:7F:56' "$VERIFY_DIR/manifest.txt"
grep -Fq 'bluetooth-acl peer=test state=measured' \
    "$VERIFY_DIR/persistent-trackpad-events.log"

run_capture >/dev/null
run_capture >/dev/null
test "$(find "$TMP_DIR/evidence" -maxdepth 1 -type f -name 'nexdesk-backlog-*.tar.gz' | wc -l)" -eq 2
test "$(find "$TMP_DIR/evidence" -maxdepth 1 -type f -name 'nexdesk-backlog-*.tar.gz.sha256' | wc -l)" -eq 2

if NEXDESK_BACKLOG_EVIDENCE_DIR="$TMP_DIR/evidence" \
    "$CAPTURE" invalid-peer 64 1 2 3 4 2 >/dev/null 2>&1; then
    echo 'invalid peer unexpectedly accepted' >&2
    exit 1
fi

printf 'backlog evidence tests passed\n'
