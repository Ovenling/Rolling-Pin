#!/usr/bin/env bash
# Cross-compile the AVIF decoder, without runtime DLLs.
set -euo pipefail
prefix=$(realpath -m -- "${1:?Expected the output prefix for OVENLING_AVIF_PREFIX}")
jobs=${CARGO_BUILD_JOBS:-6}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

# Pin the official tag archives. Verify their checksums before extraction.
fetch() {
    local name=$1 tag=$2 sha=$3
    curl --proto '=https' --fail --show-error --silent --location --retry 3 \
        "https://codeload.github.com/${tag%/*}/tar.gz/refs/tags/${tag##*/}" -o "$work/$name.tar.gz"
    printf '%s  %s\n' "$sha" "$work/$name.tar.gz" | sha256sum --check -
    mkdir "$work/$name"
    tar -xzf "$work/$name.tar.gz" --strip-components=1 -C "$work/$name"
}
fetch dav1d videolan/dav1d/1.5.3 cbe212b02faf8c6eed5b6d55ef8a6e363aaab83f15112e960701a9c3df813686
fetch libavif AOMediaCodec/libavif/v1.4.2 2b645287340ba5a631d268b551dc2d72bd73ac33335962dd36dcdb6d8366921d

# Do not use a host installation from a Linux development shell.
unset CC CXX CFLAGS CXXFLAGS CPPFLAGS LDFLAGS PKG_CONFIG_PATH
# NASM otherwise inserts the current time in every COFF object.
export NASMENV=--reproducible
export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig"
meson setup "$work/build-dav1d" "$work/dav1d" \
    --cross-file "$work/dav1d/package/crossfiles/x86_64-w64-mingw32.meson" \
    --prefix "$prefix" --libdir lib --buildtype release --default-library static \
    --wrap-mode nodownload -Denable_tests=false -Denable_tools=false
meson compile -C "$work/build-dav1d" -j "$jobs"
meson install -C "$work/build-dav1d" --no-rebuild

cmake -G Ninja -S "$work/libavif" -B "$work/build-avif" \
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64 \
    -DCMAKE_C_COMPILER=x86_64-w64-mingw32-gcc -DCMAKE_RC_COMPILER=x86_64-w64-mingw32-windres \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=OFF -DAVIF_CODEC_DAV1D=SYSTEM \
    -DDAV1D_INCLUDE_DIR="$prefix/include" -DDAV1D_LIBRARY="$prefix/lib/libdav1d.a" \
    -DAVIF_LIBYUV=OFF -DAVIF_LIBSHARPYUV=OFF -DAVIF_LIBXML2=OFF -DAVIF_CODEC_AOM=OFF \
    -DAVIF_BUILD_APPS=OFF -DAVIF_BUILD_TESTS=OFF
# In static builds the avif target is named libavif_internal.a on disk.
# Link dav1d separately, avoiding the archive merger's unquoted ar -M paths.
cmake --build "$work/build-avif" --target avif --parallel "$jobs"
install -Dm644 "$work/build-avif/libavif_internal.a" "$prefix/lib/libavif.a"
install -Dm644 "$work/libavif/include/avif/avif.h" "$prefix/include/avif/avif.h"

install -Dm644 "$work/libavif/LICENSE" "$prefix/share/licenses/libavif/LICENSE"
install -Dm644 "$work/dav1d/COPYING" "$prefix/share/licenses/dav1d/COPYING"
test -s "$prefix/lib/libavif.a"
test -s "$prefix/lib/libdav1d.a"
