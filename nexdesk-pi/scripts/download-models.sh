#!/usr/bin/env bash
set -euo pipefail

OPENCV_ZOO_COMMIT=47534e27c9851bb1128ccc0102f1145e27f23f98
FACE_LANDMARKER_URL=https://github.com/yakhyo/mediapipe-face-mesh-onnx/releases/download/weights/face_landmarker_Nx3x256x256.onnx
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
MODEL_DIR=${NEXDESK_MODEL_DIR:-$CRATE_DIR/models}
CHECKSUMS="$CRATE_DIR/models/SHA256SUMS"

command -v curl >/dev/null || {
    echo 'Missing required command: curl' >&2
    exit 1
}

mkdir -p "$MODEL_DIR"
temporary_dir=$(mktemp -d "$MODEL_DIR/.download.XXXXXX")
trap 'rm -rf "$temporary_dir"' EXIT

while read -r expected_checksum model_name; do
    [[ -n ${expected_checksum:-} && -n ${model_name:-} ]] || continue
    model_path="$MODEL_DIR/$model_name"
    if [[ -f $model_path ]] \
        && printf '%s  %s\n' "$expected_checksum" "$model_path" | sha256sum --check --status; then
        echo "Model already verified: $model_path"
        continue
    fi

    temporary_model="$temporary_dir/$model_name"
    case "$model_name" in
        face_detection_yunet_2023mar.onnx)
            model_url="https://media.githubusercontent.com/media/opencv/opencv_zoo/$OPENCV_ZOO_COMMIT/models/face_detection_yunet/$model_name"
            curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error \
                "$model_url" --output "$temporary_model"
            ;;
        face_landmarker_Nx3x256x256.onnx)
            curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error \
                "$FACE_LANDMARKER_URL" --output "$temporary_model"
            ;;
        *)
            echo "No download source configured for model: $model_name" >&2
            exit 1
            ;;
    esac

    printf '%s  %s\n' "$expected_checksum" "$temporary_model" \
        | sha256sum --check --status || {
        echo "Checksum verification failed for $model_name" >&2
        exit 1
    }
    chmod 0644 "$temporary_model"
    mv -f "$temporary_model" "$model_path"
    printf 'Downloaded and verified %s\n' "$model_path"
done <"$CHECKSUMS"
