#!/usr/bin/env bash
# Phase 7a : construit un QEMU 3D (virglrenderer + Venus + ANGLE/Metal) depuis les sources, dans un
# préfixe dédié (jamais le QEMU Homebrew de la VM « win11 »).
#
#   scripts/build-qemu-3d.sh [étape...]      étapes : deps gn angle epoxy virgl qemu   (défaut : toutes)
#
# Variables : FV_3D_WORK   sources et compilation (défaut ~/Library/Caches/Ferrovisor/3d ; SANS espace)
#             FV_3D_PREFIX préfixe d'installation   (défaut ~/.ferrovisor/qemu-3d ; SANS espace)
#
# Provenance : QEMU 11.1.4 (archive qemu.org), virglrenderer (gitlab.freedesktop.org, révision de base
# figée), ANGLE + dépendances (chromium.googlesource.com, révisions lues dans DEPS), libepoxy
# (anholt/libepoxy), gn (gn.googlesource.com), venus-protocol. Aucun binaire précompilé tiers n'est
# exécuté. Deux correctifs viennent du dépôt de référence « milesbuckton » (QEMU et virglrenderer :
# GL Apple Silicon/ANGLE dans cocoa, blobs alignés, Venus sous HVF, contexte Neptune) : on les
# EXTRAIT de ses commits figés ci-dessous et on les applique sur les sources officielles. Outils :
# Homebrew core (meson, molten-vk, vulkan-loader/headers, spice-protocol, epoll-shim, rapidjson, …),
# Python (venv local : mako, pyyaml). Command Line Tools suffisent : pas de Xcode (voir ANGLE).
# Prérequis Homebrew : brew install meson molten-vk vulkan-loader vulkan-headers spice-protocol \
#   epoll-shim rapidjson libslirp dtc glib pixman jpeg-turbo libpng gnutls libusb ncurses libssh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${FV_3D_WORK:-$HOME/Library/Caches/Ferrovisor/3d}"
PREFIX="${FV_3D_PREFIX:-$HOME/.ferrovisor/qemu-3d}"
PY="${FV_3D_PYTHON:-/opt/homebrew/opt/python@3.15/bin/python3.15}"
BREW="${HOMEBREW_PREFIX:-/opt/homebrew}"
QEMU_VERSION="11.1.4"
# Révisions de référence (milesbuckton) dont on extrait les correctifs.
MB_QEMU_URL="https://gitlab.com/milesbuckton/qemu.git";                       MB_QEMU_REV="ea5c43aba7"
MB_VIRGL_URL="https://gitlab.freedesktop.org/miles.buckton/virglrenderer.git"; MB_VIRGL_REV="0ff9cd7"
# Base amont de ce correctif virglrenderer (son parent).
VIRGL_URL="https://gitlab.freedesktop.org/virgl/virglrenderer.git";            VIRGL_BASE="48bea09"
VENUS_PROTO_TAG="v1.1.3"
DIRECTX_NATIVE_REV="942bd55dc51c06ec6b905bbf64ebab8e913aed43"   # sous-projet de Neptune (en-têtes D3D)

case "$WORK$PREFIX" in *" "*) echo "FV_3D_WORK et FV_3D_PREFIX ne doivent pas contenir d'espace (meson/QEMU)" >&2; exit 1;; esac
mkdir -p "$WORK" "$PREFIX/lib" "$PREFIX/include"
cd "$WORK"

STAGES=("$@"); [ ${#STAGES[@]} -gt 0 ] || STAGES=(deps gn angle epoxy virgl qemu)
want() { local s; for s in "${STAGES[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
say() { echo; echo "==> $*"; }

export PATH="$WORK/venv/bin:$WORK/tools:$BREW/bin:$PATH"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:$BREW/opt/vulkan-loader/lib/pkgconfig:$BREW/opt/spice-protocol/share/pkgconfig:$BREW/opt/epoll-shim/lib/pkgconfig:$BREW/lib/pkgconfig"

if want deps; then
    say "Dépendances Homebrew core et venv Python"
    for f in meson molten-vk vulkan-loader vulkan-headers spice-protocol epoll-shim rapidjson; do
        brew list --versions "$f" >/dev/null 2>&1 || HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_UPGRADE=1 brew install "$f"
    done
    [ -x "$WORK/venv/bin/python3" ] || "$PY" -m venv "$WORK/venv"
    "$WORK/venv/bin/pip" install -q mako pyyaml packaging
fi

if want gn; then
    say "gn (depuis les sources ; CXX imposé : sinon gen.py télécharge une chaîne clang précompilée via cipd)"
    [ -d gn/.git ] || git clone -q https://gn.googlesource.com/gn gn
    (cd gn && CXX=clang++ "$PY" build/gen.py && ninja -C out gn)
    mkdir -p tools && cp gn/out/gn tools/gn
fi

if want angle; then
    say "ANGLE (backend Metal ; shaders internes compilés à l'exécution car Xcode est absent)"
    [ -d angle/.git ] || git clone -q --depth 1 https://chromium.googlesource.com/angle/angle angle
    "$PY" "$ROOT/scripts/lib/angle-stage.py" angle "$PY" "$BREW/opt/rapidjson/include"
    (cd angle && rm -rf out && gn gen out/Release --args='mac_sdk_min="0" is_official_build=true is_clang=false treat_warnings_as_errors=false fatal_linker_warnings=false use_custom_libcxx=false angle_build_tests=false angle_enable_gl=true angle_enable_vulkan=false' \
        && ninja -C out/Release libEGL libGLESv2)
    cp angle/out/Release/libEGL.dylib angle/out/Release/libGLESv2.dylib "$PREFIX/lib/"
    install_name_tool -id @rpath/libEGL.dylib "$PREFIX/lib/libEGL.dylib"
    install_name_tool -id @rpath/libGLESv2.dylib "$PREFIX/lib/libGLESv2.dylib"
    for d in EGL GLES GLES2 GLES3 KHR; do rm -rf "$PREFIX/include/$d"; cp -R "angle/include/$d" "$PREFIX/include/"; done
fi

if want epoxy; then
    say "libepoxy avec EGL (ANGLE)"
    [ -d libepoxy/.git ] || git clone -q --depth 1 https://github.com/anholt/libepoxy libepoxy
    (cd libepoxy && rm -rf build && meson setup build --prefix="$PREFIX" --buildtype=release -Degl=yes -Dx11=false -Dglx=no -Dtests=false \
        "-Dc_args=-I$PREFIX/include" "-Dc_link_args=-L$PREFIX/lib" && ninja -C build install)
fi

if want virgl; then
    say "virglrenderer (Venus + Neptune), base $VIRGL_BASE + correctif $MB_VIRGL_REV de la référence"
    [ -d mb_virglrenderer/.git ] || git clone -q --filter=blob:none --single-branch -b main "$MB_VIRGL_URL" mb_virglrenderer
    git -C mb_virglrenderer format-patch -1 "$MB_VIRGL_REV" --stdout > patches-mb-virgl.patch
    [ -d virglrenderer/.git ] || git clone -q "$VIRGL_URL" virglrenderer
    git -C virglrenderer checkout -q --force "$VIRGL_BASE" && git -C virglrenderer clean -fdq -e subprojects
    git -C virglrenderer apply ../patches-mb-virgl.patch
    sp=virglrenderer/subprojects
    [ -d $sp/venus-protocol-1.1.3 ] || git clone -q --depth 1 -b "$VENUS_PROTO_TAG" https://gitlab.freedesktop.org/virgl/venus-protocol.git $sp/venus-protocol-1.1.3
    ln -sfn include/vulkan $sp/venus-protocol-1.1.3/venus-protocol
    if [ ! -d $sp/directx-native/.git ]; then
        git init -q $sp/directx-native && git -C $sp/directx-native remote add origin https://github.com/osy/directx-native.git
        git -C $sp/directx-native fetch -q --depth 1 origin "$DIRECTX_NATIVE_REV" && git -C $sp/directx-native checkout -q FETCH_HEAD
    fi
    (cd virglrenderer && rm -rf build && CPPFLAGS="-I$PREFIX/include" LDFLAGS="-L$PREFIX/lib" \
        meson setup build --prefix="$PREFIX" --buildtype=release -Dplatforms=egl -Dvenus=true -Dneptune=true -Dtests=false --wrap-mode=nodownload \
        && meson compile -C build && meson install -C build)
fi

if want qemu; then
    say "QEMU $QEMU_VERSION (archive officielle) + correctif $MB_QEMU_REV de la référence (sans audio ni hda)"
    [ -f qemu-$QEMU_VERSION.tar.xz ] || curl -fsSLO "https://download.qemu.org/qemu-$QEMU_VERSION.tar.xz"
    [ -d mb_qemu/.git ] || git clone -q --filter=blob:none --single-branch -b master "$MB_QEMU_URL" mb_qemu
    git -C mb_qemu format-patch -1 "$MB_QEMU_REV" --stdout -- . ':!audio/coreaudio.m' ':!hw/audio/hda-codec.c' ':!hw/core/machine.c' > mbqemu.patch
    rm -rf qemu-$QEMU_VERSION && tar xf qemu-$QEMU_VERSION.tar.xz
    (cd qemu-$QEMU_VERSION && patch -p1 < ../mbqemu.patch >/dev/null && patch -p1 < "$ROOT/scripts/lib/qemu-fv-scanout.patch" >/dev/null && mkdir build && cd build \
        && ../configure --prefix="$PREFIX" --target-list=aarch64-softmmu --disable-docs --disable-guest-agent \
            --disable-sdl --disable-gtk --enable-cocoa --enable-opengl --enable-virglrenderer --enable-slirp \
            --enable-curses --enable-fdt=system --disable-pvg --disable-werror \
            "--extra-cflags=-I$PREFIX/include -I$BREW/opt/dtc/include" \
            "--extra-ldflags=-L$PREFIX/lib -L$BREW/opt/dtc/lib -Wl,-rpath,$PREFIX/lib" \
        && ninja && ninja install)
    # --disable-pvg : ParavirtualizedGraphics est obsolète dans le SDK macOS 27 (comme la formule QEMU Homebrew).
    "$PREFIX/bin/qemu-system-aarch64" --version | head -1
    "$PREFIX/bin/qemu-system-aarch64" -device virtio-gpu-gl-pci,help | grep -E "venus|neptune|blob"
fi
say "Terminé : $PREFIX/bin/qemu-system-aarch64"
