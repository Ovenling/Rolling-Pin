#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
output="$root/target/native-input"
mkdir -p "$output"
for protocol in virtual-keyboard virtual-pointer; do
  wayland-scanner client-header "$root/tests/native/protocols/$protocol.xml" "$output/$protocol.h"
  wayland-scanner private-code "$root/tests/native/protocols/$protocol.xml" "$output/$protocol.c"
done
cc "$root/tests/native/native-input.c" "$output/virtual-keyboard.c" "$output/virtual-pointer.c" \
  -I"$output" $(pkg-config --cflags --libs wayland-client xkbcommon) -o "$output/native-input"
echo "$output/native-input"
