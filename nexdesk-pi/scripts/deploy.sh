#!/usr/bin/env bash
set -euo pipefail

TARGET=aarch64-unknown-linux-gnu
PI_HOST=${NEXDESK_PI_HOST:-root@nexdesk-pi.lan}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
ARTIFACT="$CRATE_DIR/target/$TARGET/release/nexdesk-pi"
REMOTE_BINARY_TEMP=/tmp/nexdesk-pi.new
REMOTE_BINARY=/usr/local/bin/nexdesk-pi

if [[ ! -x $ARTIFACT ]]; then
    echo "Cross-compiled artifact not found: $ARTIFACT" >&2
    echo "Run $SCRIPT_DIR/cross-build.sh first." >&2
    exit 1
fi

binary_checksum=$(sha256sum "$ARTIFACT" | awk '{print $1}')
scp "$ARTIFACT" "$PI_HOST:$REMOTE_BINARY_TEMP"
ssh "$PI_HOST" "set -e
    install -m 0755 '$REMOTE_BINARY_TEMP' '$REMOTE_BINARY'
    rm -f '$REMOTE_BINARY_TEMP'
    test \"\$(sha256sum '$REMOTE_BINARY' | awk '{print \$1}')\" = '$binary_checksum'"

printf 'Deployed self-contained binary %s to %s\n' "$binary_checksum" "$PI_HOST"
