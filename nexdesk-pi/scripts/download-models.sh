#!/usr/bin/env bash
set -euo pipefail

OPENCV_ZOO_COMMIT=47534e27c9851bb1128ccc0102f1145e27f23f98
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
read -r MODEL_SHA256 MODEL_NAME <"$CRATE_DIR/models/SHA256SUMS"
MODEL_URL="https://media.githubusercontent.com/media/opencv/opencv_zoo/$OPENCV_ZOO_COMMIT/models/face_detection_yunet/$MODEL_NAME"
MODEL_DIR=${NEXDESK_MODEL_DIR:-$CRATE_DIR/models}
MODEL_PATH="$MODEL_DIR/$MODEL_NAME"

if [[ -f $MODEL_PATH ]] && printf '%s  %s\n' "$MODEL_SHA256" "$MODEL_PATH" | sha256sum --check --status; then
    echo "Model already verified: $MODEL_PATH"
    exit 0
fi

command -v curl >/dev/null || {
    echo 'Missing required command: curl' >&2
    exit 1
}

mkdir -p "$MODEL_DIR"
temporary_model=$(mktemp "$MODEL_DIR/.${MODEL_NAME}.XXXXXX")
trap 'rm -f "$temporary_model"' EXIT

curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error \
    "$MODEL_URL" \
    --output "$temporary_model"
printf '%s  %s\n' "$MODEL_SHA256" "$temporary_model" | sha256sum --check --status || {
    echo "Checksum verification failed for $MODEL_URL" >&2
    exit 1
}

chmod 0644 "$temporary_model"
mv -f "$temporary_model" "$MODEL_PATH"
trap - EXIT
printf 'Downloaded and verified %s\n' "$MODEL_PATH"
