#!/usr/bin/env bash
# QEMU 3D UNIQUE de Ferrovisor (référence ; scripts/build-qemu-3d.sh y délègue). Phase 7a (suite) : pile hôte Direct3D 11 pour l'accélération 3D de Windows 11 ARM, construite
# depuis les sources dans un préfixe SÉPARÉ de `build-qemu-3d.sh` :
#
#   QEMU 11.1.4 + virglrenderer (utmapp, Venus + Neptune) + DXMT (D3D11 -> Metal) + ANGLE/libepoxy
#
#   scripts/build-qemu-3d-d3d.sh [étape...]
#       étapes : deps llvm gn angle epoxy dxmt virgl usbredir qemu launcher verify    (défaut : toutes)
#
# Variables : FV_3D_WORK    sources et compilation (défaut ~/Library/Caches/Ferrovisor/3d-next ; SANS espace)
#             FV_3D_PREFIX  préfixe d'installation (défaut ~/.ferrovisor/qemu-3d-next ; SANS espace)
#             FV_3D_SEED    (Phase 9b) préfixe existant à COPIER dans FV_3D_PREFIX s'il est vide : permet de
#                           construire un QEMU avec usbredir dans un préfixe dédié sans toucher au QEMU en service :
#                           FV_3D_PREFIX=~/.ferrovisor/qemu-3d-usb FV_3D_SEED=~/.ferrovisor/qemu-3d-next \\
#                               scripts/build-qemu-3d-d3d.sh usbredir qemu launcher
#             FV_DXMT_D3D12 0 (défaut) : D3D11 seul ; 1 : tente le D3D12 expérimental de DXMT (-Denable_d3d12 : ne compile pas à la révision figée)
#
# Différences avec build-qemu-3d.sh (qui n'est PAS modifié et reste la référence du QEMU « virgl+Venus ») :
#   - virglrenderer vient de la branche `macos-next` du dépôt utmapp (le port macOS officiel de Neptune,
#     révision figée ci-dessous) au lieu de « amont + correctif milesbuckton » ;
#   - DXMT (fork utmapp de 3Shain/dxmt, `libdxmt-native.dylib`) est construit avec LLVM 15.0.7 compilé ici
#     et le compilateur Metal de Xcode (`xcrun metal`, nécessite le Metal Toolchain) ;
#   - le seul correctif repris de la référence milesbuckton est celui de QEMU (propriété `neptune` de
#     virtio-gpu-gl, GL ANGLE dans cocoa, blobs alignés pour HVF), extrait de son commit figé et appliqué
#     sur l'archive officielle qemu.org.
# Aucun binaire précompilé tiers : tout est construit depuis des sources git/tar (outils Homebrew core, Xcode).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${FV_3D_WORK:-$HOME/Library/Caches/Ferrovisor/3d-next}"
PREFIX="${FV_3D_PREFIX:-$HOME/.ferrovisor/qemu-3d-next}"
PY="${FV_3D_PYTHON:-/opt/homebrew/opt/python@3.15/bin/python3.15}"
BREW="${HOMEBREW_PREFIX:-/opt/homebrew}"
D3D12="${FV_DXMT_D3D12:-0}"
JOBS="$(sysctl -n hw.ncpu)"
SEED="${FV_3D_SEED:-}"

QEMU_VERSION="11.1.4"
LLVM_TAG="llvmorg-15.0.7"                                                 # DXMT exige LLVM 15 exact
DXMT_URL="https://github.com/utmapp/dxmt.git";            DXMT_REV="1fe2e752c98207518a99c9322482f63ebb9f0232"       # main
DXMT_HEADERS_URL="https://github.com/misyltoad/mingw-directx-headers.git"; DXMT_HEADERS_REV="9df86f2341616ef1888ae59919feaa6d4fad693d"  # sous-module include/native/directx
VIRGL_URL="https://github.com/utmapp/virglrenderer.git";  VIRGL_REV="dd0652b13e589c4c124ea79123a3adcd85173f4f"      # macos-next
USBREDIR_VERSION="0.15.0"; USBREDIR_SHA256="6dc2a380277688a068191245dac2ab7063a552999d8ac3ad8e841c10ff050961"      # usbredir (SPICE), phase 9b
MB_QEMU_URL="https://gitlab.com/milesbuckton/qemu.git";   MB_QEMU_REV="ea5c43aba7"                                  # correctif QEMU (référence)

case "$WORK$PREFIX" in *" "*) echo "FV_3D_WORK et FV_3D_PREFIX ne doivent pas contenir d'espace (meson/QEMU)" >&2; exit 1;; esac
[ "$PREFIX" != "$HOME/.ferrovisor/qemu-3d" ] || { echo "refus : ce script ne doit pas écrire dans ~/.ferrovisor/qemu-3d" >&2; exit 1; }
# Phase 9b : préfixe dédié amorcé par copie d'un préfixe existant (jamais modifié) ; seulement si le nôtre est vide.
if [ -n "$SEED" ] && [ ! -e "$PREFIX/bin" ]; then
    [ -d "$SEED/bin" ] && [ "$SEED" != "$PREFIX" ] || { echo "FV_3D_SEED ($SEED) invalide" >&2; exit 1; }
    mkdir -p "$PREFIX" && cp -R "$SEED/." "$PREFIX/"
fi
mkdir -p "$WORK" "$PREFIX/lib" "$PREFIX/include"
cd "$WORK"

STAGES=("$@"); [ ${#STAGES[@]} -gt 0 ] || STAGES=(deps llvm gn angle epoxy dxmt virgl usbredir qemu launcher verify)
want() { local s; for s in "${STAGES[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
say() { echo; echo "==> $*"; }
# git_pin <dossier> <url> <révision> : récupère exactement une révision (sans historique)
git_pin() {
    [ -d "$1/.git" ] || { git init -q "$1" && git -C "$1" remote add origin "$2"; }
    [ "$(git -C "$1" rev-parse HEAD 2>/dev/null || true)" = "$3" ] || { git -C "$1" fetch -q --depth 1 origin "$3" && git -C "$1" checkout -q --force FETCH_HEAD; }
}

export PATH="$WORK/venv/bin:$WORK/tools:$BREW/bin:$PATH"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:$BREW/opt/vulkan-loader/lib/pkgconfig:$BREW/opt/spice-protocol/share/pkgconfig:$BREW/opt/epoll-shim/lib/pkgconfig:$BREW/lib/pkgconfig"

if want deps; then
    say "Prérequis : Xcode + Metal Toolchain, dépendances Homebrew core, venv Python"
    xcrun -sdk macosx metal --version >/dev/null 2>&1 || { echo "compilateur Metal introuvable (installer Xcode puis : xcodebuild -downloadComponent MetalToolchain)" >&2; exit 1; }
    xcrun -sdk macosx metallib --help >/dev/null 2>&1 || { echo "metallib introuvable" >&2; exit 1; }
    for f in meson ninja cmake pkgconf molten-vk vulkan-loader vulkan-headers spice-protocol epoll-shim rapidjson; do
        brew list --versions "$f" >/dev/null 2>&1 || HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_UPGRADE=1 brew install "$f"
    done
    [ -x "$WORK/venv/bin/python3" ] || "$PY" -m venv "$WORK/venv"
    "$WORK/venv/bin/pip" install -q mako pyyaml packaging
fi

if want llvm; then
    say "LLVM $LLVM_TAG (bibliothèques seulement, arm64) pour le convertisseur DXBC -> AIR de DXMT"
    [ -d llvm-project/.git ] || git clone -q --depth 1 --branch "$LLVM_TAG" https://github.com/llvm/llvm-project.git llvm-project
    # Options de DXMT (docs/DEVELOPMENT.md) ; zlib/xml2/terminfo coupés (DXMT lie lz/lcurses/lxml2 du SDK lui-même).
    # CMAKE_POLICY_VERSION_MINIMUM : LLVM 15 est antérieur à CMake 4.
    cmake -B llvm-build -S llvm-project/llvm -G Ninja -DCMAKE_INSTALL_PREFIX="$WORK/llvm" \
        -DCMAKE_OSX_ARCHITECTURES=arm64 -DLLVM_HOST_TRIPLE=arm64-apple-darwin -DLLVM_ENABLE_ASSERTIONS=On \
        -DLLVM_ENABLE_ZSTD=Off -DLLVM_ENABLE_ZLIB=Off -DLLVM_ENABLE_LIBXML2=Off -DLLVM_ENABLE_TERMINFO=Off \
        -DCMAKE_BUILD_TYPE=Release -DLLVM_TARGETS_TO_BUILD="" -DLLVM_BUILD_TOOLS=Off \
        -DLLVM_INCLUDE_TESTS=Off -DLLVM_INCLUDE_BENCHMARKS=Off -DLLVM_INCLUDE_EXAMPLES=Off \
        -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DBUG_REPORT_URL="https://github.com/3Shain/dxmt" -DPACKAGE_VENDOR="DXMT" \
        -DLLVM_VERSION_PRINTER_SHOW_HOST_TARGET_INFO=Off
    cmake --build llvm-build && cmake --install llvm-build
fi

if want gn; then
    say "gn (depuis les sources ; CXX imposé : sinon gen.py télécharge une chaîne clang précompilée via cipd)"
    [ -d gn/.git ] || git clone -q https://gn.googlesource.com/gn gn
    (cd gn && CXX=clang++ "$PY" build/gen.py && ninja -C out gn)
    mkdir -p tools && cp gn/out/gn tools/gn
fi

if want angle; then
    say "ANGLE (backend Metal ; shaders internes compilés à l'exécution comme dans build-qemu-3d.sh)"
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

if want dxmt; then
    say "DXMT ($DXMT_REV) : D3D11 -> Metal, build natif (libdxmt-native.dylib), D3D12 expérimental=$D3D12"
    [ -x "$WORK/llvm/bin/llvm-config" ] || [ -f "$WORK/llvm/lib/libLLVMCore.a" ] || { echo "LLVM absent : lancer l'étape llvm" >&2; exit 1; }
    git_pin dxmt "$DXMT_URL" "$DXMT_REV"
    # sous-module des en-têtes D3D (include/native/directx), épinglé comme dans le gitlink de DXMT
    git_pin dxmt/include/native/directx "$DXMT_HEADERS_URL" "$DXMT_HEADERS_REV"
    d3d12_opt=-Denable_d3d12=false; [ "$D3D12" = 1 ] && d3d12_opt=-Denable_d3d12=true
    (cd dxmt && rm -rf build && meson setup build --prefix="$PREFIX" --buildtype=release -Dnative_llvm_path="$WORK/llvm" "$d3d12_opt" \
        && meson compile -C build && meson install -C build)
    # Le dylib est cherché par nom par virglrenderer : on fixe aussi un install_name absolu.
    install_name_tool -id "$PREFIX/lib/libdxmt-native.dylib" "$PREFIX/lib/libdxmt-native.dylib"
    codesign --force --sign - "$PREFIX/lib/libdxmt-native.dylib" 2>/dev/null || true
fi

if want virgl; then
    say "virglrenderer utmapp macos-next ($VIRGL_REV) : Venus + Neptune (D3D dlopen : libdxmt-native)"
    git_pin virglrenderer "$VIRGL_URL" "$VIRGL_REV"
    # Correctifs Venus sous HVF/ANGLE (bit IDLE initial de vkr_ring, interrogation des clôtures sans fil de synchro,
    # repli vrend sans contexte de synchro) : voir scripts/lib/virgl-venus-hvf.patch. Revenir d'abord à la révision figée.
    git -C virglrenderer reset -q --hard "$VIRGL_REV" && git -C virglrenderer apply "$ROOT/scripts/lib/virgl-venus-hvf.patch"
    (cd virglrenderer && rm -rf build && CPPFLAGS="-I$PREFIX/include" LDFLAGS="-L$PREFIX/lib" \
        meson setup build --prefix="$PREFIX" --buildtype=release -Dplatforms=egl -Dvenus=true -Dneptune=true -Dtests=false \
        && meson compile -C build && meson install -C build)
fi

if want usbredir; then
    say "usbredir $USBREDIR_VERSION (SPICE, depuis les sources, statique) : prérequis de usb-redir de QEMU"
    [ -f usbredir-$USBREDIR_VERSION.tar.xz ] || curl -fsSLO "https://www.spice-space.org/download/usbredir/usbredir-$USBREDIR_VERSION.tar.xz"
    [ "$(shasum -a 256 usbredir-$USBREDIR_VERSION.tar.xz | cut -d' ' -f1)" = "$USBREDIR_SHA256" ] || { echo "empreinte usbredir inattendue" >&2; exit 1; }
    rm -rf usbredir-$USBREDIR_VERSION && tar xf usbredir-$USBREDIR_VERSION.tar.xz
    (cd usbredir-$USBREDIR_VERSION && meson setup build --prefix="$PREFIX" --buildtype=release --default-library=static \
        -Dtools=disabled -Dtests=disabled && meson compile -C build && meson install -C build)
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
            --enable-curses --enable-fdt=system --enable-usb-redir --disable-pvg --disable-werror \
            "--extra-cflags=-I$PREFIX/include -I$BREW/opt/dtc/include" \
            "--extra-ldflags=-L$PREFIX/lib -L$BREW/opt/dtc/lib -Wl,-rpath,$PREFIX/lib" \
        && ninja && ninja install)
    # --disable-pvg : ParavirtualizedGraphics est obsolète dans le SDK macOS 27 (comme la formule QEMU Homebrew).
fi

if want launcher; then
    say "Lanceur $PREFIX/bin/qemu-system-aarch64-d3d (variables Neptune/DXMT)"
    cat > "$PREFIX/bin/qemu-system-aarch64-d3d" <<EOF
#!/bin/sh
# Lance le QEMU 3D « next » avec le backend D3D11 DXMT. Variables lues par virglrenderer (src/neptune/npt_library.c).
P="$PREFIX"
export NPT_BACKEND=dxmt
export NPT_D3D11_LIBRARY_PATH="\${NPT_D3D11_LIBRARY_PATH:-\$P/lib/libdxmt-native.dylib}"
export NPT_DXGI_LIBRARY_PATH="\${NPT_DXGI_LIBRARY_PATH:-\$P/lib/libdxmt-native.dylib}"
export NPT_D3D12_LIBRARY_PATH="\${NPT_D3D12_LIBRARY_PATH:-\$P/lib/libdxmt-native.dylib}"
export RENDER_SERVER_EXEC_PATH="\${RENDER_SERVER_EXEC_PATH:-\$P/libexec/virgl_render_server}"
# Venus : le serveur de rendu charge libMoltenVK.dylib par son nom nu (Homebrew core). Un lanceur /bin/sh perd
# les variables DYLD_* héritées (SIP) : on les (re)pose ici, après le démarrage du shell.
export DYLD_FALLBACK_LIBRARY_PATH="\${DYLD_FALLBACK_LIBRARY_PATH:+\$DYLD_FALLBACK_LIBRARY_PATH:}$BREW/lib:/usr/local/lib"
exec "\$P/bin/qemu-system-aarch64" "\$@"
EOF
    chmod +x "$PREFIX/bin/qemu-system-aarch64-d3d"
fi

if want verify; then
    say "Vérifications"
    "$ROOT/scripts/lib/verify-3d-next.sh" "$PREFIX" "$WORK"
fi
say "Terminé : $PREFIX/bin/qemu-system-aarch64-d3d"
