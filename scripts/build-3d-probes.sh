#!/usr/bin/env bash
# Compile les sondes 3D de la phase 7a (vk_probe.exe, d3d11_probe.exe) pour Windows ARM64 avec
# llvm-mingw (même chaîne que l'agent). Sortie : target/guest/3d/.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MINGW="${FV_LLVM_MINGW:-/Users/louis/Projets/toolchains/llvm-mingw}"
CC="$MINGW/bin/aarch64-w64-mingw32-clang"
VKINC="${FV_VULKAN_INCLUDE:-/opt/homebrew/opt/vulkan-headers/include}"
OUT="$ROOT/target/guest/3d"
mkdir -p "$OUT"
"$CC" -O2 -Wall -I"$VKINC" -o "$OUT/vk_probe.exe" -I"$ROOT/guest/3d-probes" "$ROOT/guest/3d-probes/vk_probe.c"
"$CC" -O2 -Wall -o "$OUT/d3d11_probe.exe" "$ROOT/guest/3d-probes/d3d11_probe.c" -ld3d11 -ldxgi -ldxguid
"$CC" -O2 -Wall -o "$OUT/d3d11_mapstress.exe" "$ROOT/guest/3d-probes/d3d11_mapstress.c" -ld3d11 -ldxgi -ldxguid
ls -la "$OUT"
