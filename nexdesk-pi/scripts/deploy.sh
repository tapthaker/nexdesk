#!/usr/bin/env bash
set -euo pipefail

TARGET=aarch64-unknown-linux-gnu
PI_HOST=${NEXDESK_PI_HOST:-root@nexdesk-pi.lan}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
ARTIFACT="$CRATE_DIR/target/$TARGET/release/nexdesk-pi"
read -r MODEL_SHA256 MODEL_NAME <"$CRATE_DIR/models/SHA256SUMS"
MODEL_PATH="$CRATE_DIR/models/$MODEL_NAME"
REMOTE_BINARY_TEMP=/tmp/nexdesk-pi.new
REMOTE_MODEL_TEMP="/tmp/$MODEL_NAME.new"
REMOTE_BINARY=/usr/local/bin/nexdesk-pi
REMOTE_MODEL_DIR=/usr/local/share/nexdesk/models
REMOTE_MODEL="$REMOTE_MODEL_DIR/$MODEL_NAME"

if [[ ! -x $ARTIFACT ]]; then
    echo "Cross-compiled artifact not found: $ARTIFACT" >&2
    echo "Run $SCRIPT_DIR/cross-build.sh first." >&2
    exit 1
fi
if [[ ! -f $MODEL_PATH ]] || ! printf '%s  %s\n' "$MODEL_SHA256" "$MODEL_PATH" | sha256sum --check --status; then
    echo "YuNet model is missing or invalid: $MODEL_PATH" >&2
    echo "Run $SCRIPT_DIR/download-models.sh first." >&2
    exit 1
fi

binary_checksum=$(sha256sum "$ARTIFACT" | awk '{print $1}')
scp "$ARTIFACT" "$PI_HOST:$REMOTE_BINARY_TEMP"
scp "$MODEL_PATH" "$PI_HOST:$REMOTE_MODEL_TEMP"
ssh "$PI_HOST" "set -e
    install -m 0755 '$REMOTE_BINARY_TEMP' '$REMOTE_BINARY'
    install -d -m 0755 '$REMOTE_MODEL_DIR'
    install -m 0644 '$REMOTE_MODEL_TEMP' '$REMOTE_MODEL'
    rm -f '$REMOTE_BINARY_TEMP' '$REMOTE_MODEL_TEMP'
    test \"\$(sha256sum '$REMOTE_BINARY' | awk '{print \$1}')\" = '$binary_checksum'
    test \"\$(sha256sum '$REMOTE_MODEL' | awk '{print \$1}')\" = '$MODEL_SHA256'"

printf 'Deployed binary %s and YuNet model %s to %s\n' \
    "$binary_checksum" "$MODEL_SHA256" "$PI_HOST"
