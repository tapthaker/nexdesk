#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
UNIT=$SCRIPT_DIR/../systemd/nexdesk-trackpad.service
INSTALLER=$SCRIPT_DIR/install-trackpad-service.sh

grep -Fxq 'After=bluetooth.service nexdesk-hid.service' "$UNIT"
grep -Fxq 'Requires=bluetooth.service' "$UNIT"
grep -Fxq 'Wants=nexdesk-hid.service' "$UNIT"
if grep -E '^Requires=.*nexdesk-hid\.service' "$UNIT" >/dev/null; then
    echo 'trackpad service must survive keyboard service restarts' >&2
    exit 1
fi

grep -Fq 'capture-backlog-evidence.sh' "$INSTALLER"
grep -Fq '/usr/local/libexec/nexdesk-capture-backlog-evidence' "$INSTALLER"

printf 'trackpad unit dependency tests passed\n'
