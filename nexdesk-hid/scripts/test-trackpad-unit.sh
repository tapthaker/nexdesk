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

grep -Fxq 'ExecStopPost=/usr/local/libexec/nexdesk-trackpad-source-disconnect 6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A' "$UNIT"
if grep -Eq '^ExecStop=' "$UNIT"; then
    echo 'source cleanup must run after the Trackpad process closes its L2CAP channels' >&2
    exit 1
fi
grep -Fxq 'TimeoutStopSec=8' "$UNIT"
grep -Fq 'trackpad-source-disconnect.sh' "$INSTALLER"
grep -Fq '/usr/local/libexec/nexdesk-trackpad-source-disconnect' "$INSTALLER"
grep -Fq 'capture-backlog-evidence.sh' "$INSTALLER"
grep -Fq '/usr/local/libexec/nexdesk-capture-backlog-evidence' "$INSTALLER"
grep -Fq 'recover-inactive-host.sh' "$INSTALLER"
grep -Fq '/usr/local/libexec/nexdesk-recover-inactive-host' "$INSTALLER"

printf 'trackpad unit dependency tests passed\n'
