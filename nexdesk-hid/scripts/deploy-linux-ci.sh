#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
REMOTE_DIR=${NEXDESK_ROUTER_BUILD_DIR:-${NEXDESK_LINUX_BUILD_DIR:-nexdesk-hid}}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

rsync -az --delete \
    --exclude target/ \
    "$CRATE_DIR/" "$HOST:$REMOTE_DIR/"

ssh "$HOST" "set -e
    if [ -f \"\$HOME/.cargo/env\" ]; then . \"\$HOME/.cargo/env\"; fi
    cd \"\$HOME/$REMOTE_DIR\"
    cargo build --release --locked
    checksum=\$(sha256sum target/release/nexdesk-hid | awk '{print \$1}')
    sudo install -o root -g root -m 0755 target/release/nexdesk-hid /usr/local/bin/nexdesk-hid
    test \"\$(sha256sum /usr/local/bin/nexdesk-hid | awk '{print \$1}')\" = \"\$checksum\"
    printf 'Deployed native binary %s to %s\\n' \"\$checksum\" '$HOST'"
