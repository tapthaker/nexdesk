#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_LINUX_HOST:-tapan-linux-ci}
VERSION=1.22.0
ARCHIVE="onnxruntime-linux-x64-gpu-$VERSION.tgz"
URL="https://github.com/microsoft/onnxruntime/releases/download/v$VERSION/$ARCHIVE"
SHA256=2a19dbfa403672ec27378c3d40a68f793ac7a6327712cd0e8240a86be2b10c55
INSTALL_DIR="/opt/onnxruntime-gpu-$VERSION"

ssh "$HOST" "set -euo pipefail
    archive=/tmp/$ARCHIVE
    if [[ ! -f \"\$archive\" ]]; then
        curl --proto '=https' --tlsv1.2 --fail --location '$URL' --output \"\$archive\"
    fi
    printf '%s  %s\\n' '$SHA256' \"\$archive\" | sha256sum --check --status
    temporary=\$(mktemp -d)
    trap 'rm -rf \"\$temporary\"' EXIT
    tar -xzf \"\$archive\" -C \"\$temporary\"
    sudo rm -rf '$INSTALL_DIR'
    sudo mv \"\$temporary/onnxruntime-linux-x64-gpu-$VERSION\" '$INSTALL_DIR'
    sudo ln -sfn '$INSTALL_DIR' /opt/onnxruntime-gpu
    printf '%s\\n' /opt/onnxruntime-gpu/lib | sudo tee /etc/ld.so.conf.d/nexdesk-onnxruntime.conf >/dev/null
    sudo ldconfig
    test -r /opt/onnxruntime-gpu/lib/libonnxruntime.so
    ldconfig -p | grep -F libonnxruntime.so"
