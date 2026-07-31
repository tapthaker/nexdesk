#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_LINUX_HOST:-tapan-linux-ci}
GSTREAMER_COMMIT=d31ce8e5e1aacf8f5e5beabb5c81ce2e4da5c202
PLUGIN_DIR=/opt/nexdesk-gstreamer/lib/x86_64-linux-gnu/gstreamer-1.0

ssh "$HOST" "set -euo pipefail
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
        git meson ninja-build gstreamer1.0-plugins-bad gstreamer1.0-libav \
        libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
        libgstreamer-plugins-bad1.0-dev libdrm-dev libegl1-mesa-dev
    source_dir=\$(mktemp -d)
    build_dir=\$(mktemp -d)
    trap 'rm -rf \"\$source_dir\" \"\$build_dir\"' EXIT
    git clone --quiet --depth 1 --filter=blob:none --sparse --branch 1.26.0 \
        https://github.com/GStreamer/gstreamer.git \"\$source_dir\"
    cd \"\$source_dir\"
    test \"\$(git rev-parse HEAD)\" = '$GSTREAMER_COMMIT'
    git sparse-checkout set subprojects/gst-plugins-bad
    meson setup \"\$build_dir\" subprojects/gst-plugins-bad \
        -Dauto_features=disabled -Dnvcodec=enabled \
        -Dnvcodec-cuda-precompile=enabled
    meson compile -C \"\$build_dir\" gstnvcodec
    sudo install -d -m 0755 '$PLUGIN_DIR'
    sudo install -o root -g root -m 0755 \
        \"\$build_dir/sys/nvcodec/libgstnvcodec.so\" \
        '$PLUGIN_DIR/libgstnvcodec.so'
    GST_PLUGIN_PATH='$PLUGIN_DIR' gst-inspect-1.0 nvh264dec >/dev/null
    printf 'Installed GStreamer NVDEC plugin from commit %s\\n' '$GSTREAMER_COMMIT'"
