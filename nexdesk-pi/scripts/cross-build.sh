#!/usr/bin/env bash
set -euo pipefail

TARGET=aarch64-unknown-linux-gnu
PI_HOST=${NEXDESK_PI_HOST:-root@nexdesk-pi.lan}
CACHE_ROOT=${NEXDESK_PI_CROSS_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/nexdesk-pi-cross}
CARGO_HOME="$CACHE_ROOT/cargo"
RUSTUP_HOME="$CACHE_ROOT/rustup"
SYSROOT="$CACHE_ROOT/sysroot"
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
ARTIFACT="$CRATE_DIR/target/$TARGET/release/nexdesk-pi"
OPENCV_MODULES=(core imgproc imgcodecs videoio dnn objdetect)

require_command() {
    if ! command -v "$1" >/dev/null; then
        printf 'Missing required command: %s\n' "$1" >&2
        return 1
    fi
}

require_command aarch64-linux-gnu-gcc || {
    echo 'On Arch Linux, install it with: sudo pacman -S aarch64-linux-gnu-gcc aarch64-linux-gnu-glibc' >&2
    exit 1
}
require_command curl
require_command rsync
require_command ssh

(
    cd "$CRATE_DIR/models"
    sha256sum --check SHA256SUMS
) || {
    echo "Vision models are missing or invalid. Run $SCRIPT_DIR/download-models.sh." >&2
    exit 1
}

mkdir -p "$CACHE_ROOT" "$CARGO_HOME" "$RUSTUP_HOME" "$SYSROOT/usr/include"

if [[ ! -x $CARGO_HOME/bin/rustup ]]; then
    rustup_init="$CACHE_ROOT/rustup-init.sh"
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$rustup_init"
    RUSTUP_INIT_SKIP_PATH_CHECK=yes \
        CARGO_HOME="$CARGO_HOME" \
        RUSTUP_HOME="$RUSTUP_HOME" \
        sh "$rustup_init" -y --profile minimal --default-toolchain stable --no-modify-path
fi

export CARGO_HOME RUSTUP_HOME
export PATH="$CARGO_HOME/bin:$PATH"
rustup toolchain install stable --profile minimal
rustup target add --toolchain stable "$TARGET"

printf 'Synchronizing the DietPi OpenCV sysroot from %s...\n' "$PI_HOST"
if ssh "$PI_HOST" test -f /usr/include/opencv4/opencv2/core.hpp \
    -a -f /usr/include/aarch64-linux-gnu/opencv4/opencv2/cvconfig.h; then
    rsync -a "$PI_HOST:/usr/include/opencv4/" "$SYSROOT/usr/include/opencv4/"
    mkdir -p "$SYSROOT/usr/include/aarch64-linux-gnu"
    rsync -a \
        "$PI_HOST:/usr/include/aarch64-linux-gnu/opencv4/" \
        "$SYSROOT/usr/include/aarch64-linux-gnu/opencv4/"
elif [[ -f $SYSROOT/usr/include/opencv4/opencv2/core.hpp \
    && -f $SYSROOT/usr/include/aarch64-linux-gnu/opencv4/opencv2/cvconfig.h ]]; then
    echo 'The Pi has no development headers; using the cached OpenCV headers.'
else
    cat >&2 <<EOF
The Pi has no OpenCV development headers and no cached header sysroot exists.
Temporarily install libopencv-dev on $PI_HOST, run this script once, and then
remove the development package. The Pi does not need these headers at runtime.
EOF
    exit 1
fi

file_list=$(mktemp)
trap 'rm -f "$file_list"' EXIT
module_paths=()
for module in "${OPENCV_MODULES[@]}"; do
    module_paths+=("/usr/lib/aarch64-linux-gnu/libopencv_${module}.so.410")
done

ssh "$PI_HOST" bash -s -- "${module_paths[@]}" >"$file_list" <<'REMOTE'
set -euo pipefail
for library in "$@"; do
    printf '%s\n' "$library"
    readlink -f "$library"
done
ldd "$@" | awk '/=> \// {print $3} /^\// && $1 !~ /:$/ {print $1}'
find /usr/lib/aarch64-linux-gnu -maxdepth 1 -type f \
    \( -name '*crt*.o' -o -name 'libc.so' -o -name 'libm.so' \
       -o -name 'libpthread.so' -o -name 'lib*_nonshared.a' \) -print
printf '%s\n' /lib/ld-linux-aarch64.so.1
REMOTE
sort -u -o "$file_list" "$file_list"
rsync -aRL --files-from="$file_list" "$PI_HOST:/" "$SYSROOT/"
for module in "${OPENCV_MODULES[@]}"; do
    ln -sfn "libopencv_${module}.so.410" \
        "$SYSROOT/usr/lib/aarch64-linux-gnu/libopencv_${module}.so"
done

opencv_link_libs=
for module in "${OPENCV_MODULES[@]}"; do
    opencv_link_libs+="${opencv_link_libs:+,}opencv_$module"
done
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export OPENCV_DISABLE_PROBES=pkg_config,cmake,vcpkg_cmake,vcpkg
export OPENCV_LINK_LIBS="$opencv_link_libs"
export OPENCV_LINK_PATHS="$SYSROOT/usr/lib/aarch64-linux-gnu"
export OPENCV_INCLUDE_PATHS="$SYSROOT/usr/include/opencv4,$SYSROOT/usr/include/aarch64-linux-gnu/opencv4"
export RUSTFLAGS="-C link-arg=--sysroot=$SYSROOT -C link-arg=-Wl,-rpath-link,$SYSROOT/usr/lib/aarch64-linux-gnu -C link-arg=-Wl,-rpath-link,$SYSROOT/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined"

cargo build \
    --manifest-path "$CRATE_DIR/Cargo.toml" \
    --release \
    --locked \
    --target "$TARGET"

echo "Built $ARTIFACT"
file "$ARTIFACT"
sha256sum "$ARTIFACT"
