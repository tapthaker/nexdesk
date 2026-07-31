#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_LINUX_HOST:-tapan-linux-ci}
REMOTE_DIR=${NEXDESK_LINUX_BUILD_DIR:-nexdesk-pi}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

rsync -az --delete \
    --exclude target/ \
    "$CRATE_DIR/" "$HOST:$REMOTE_DIR/"

ssh "$HOST" "set -e
    . \"\$HOME/.cargo/env\"
    cd \"\$HOME/$REMOTE_DIR\"
    (cd models && sha256sum --check SHA256SUMS)
    cargo build --release --locked
    checksum=\$(sha256sum target/release/nexdesk-pi | awk '{print \$1}')
    sudo install -o root -g root -m 0755 target/release/nexdesk-pi /usr/local/bin/nexdesk-pi
    test \"\$(sha256sum /usr/local/bin/nexdesk-pi | awk '{print \$1}')\" = \"\$checksum\"
    printf 'Deployed native binary %s to %s\\n' \"\$checksum\" '$HOST'"
