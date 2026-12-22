#!/usr/bin/env bash
# Pile 3D AUTONOME de Ferrovisor (aucun QEMU) :
#
#   virglrenderer (utmapp macos-next + scripts/lib/virgl-venus-hvf.patch) + DXMT (D3D11 -> Metal, LLVM 15.0.7 compilé ici)
#   + ANGLE et libepoxy (nécessaires à la COMPILATION de virglrenderer ; ANGLE n'est pas livré, voir package-3d-stack.sh)
#
#   scripts/build-3d-stack.sh [étape...]
#       étapes : deps llvm gn angle epoxy dxmt virgl package verify     (défaut : toutes ; `package` = package-3d-stack.sh)
#
# Variables : FV_3D_WORK    sources, compilation ET préfixe d'installation intermédiaire (défaut ~/.ferrovisor/build-3d ;
#                           SANS espace). Volontairement HORS de ~/Library/Caches : macOS le purge (c'est ce qui est arrivé
#                           aux sources de l'ancienne construction).
#             FV_3D_PREFIX  préfixe FINAL relocalisable (défaut ~/.ferrovisor/3d ; SANS espace). Écrit
#                           uniquement par l'étape `package` (jamais compilé « en place » : les chemins absolus de meson
#                           sont réécrits en @rpath).
#             FV_3D_PYTHON  Python 3 utilisé pour gn et ANGLE (défaut Homebrew python@3.15)
#             FV_DXMT_D3D12 0 (défaut) : D3D11 seul ; 1 : tente le D3D12 expérimental de DXMT (ne compile pas à la révision figée)
#             FV_PACKAGE_ARGS  options passées à package-3d-stack.sh (ex. --with-moltenvk)
#
# Réseau : les étapes `deps` (Homebrew, pip), `llvm`, `gn`, `angle`, `epoxy`, `dxmt` et `virgl` TÉLÉCHARGENT (git, pip,
# brew). `package` et `verify` sont locales. Pour ne rien télécharger : scripts/package-3d-stack.sh sur une pile déjà construite.
# Aucun binaire précompilé tiers : tout est construit depuis des sources git (outils Homebrew core, Xcode).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${FV_3D_WORK:-$HOME/.ferrovisor/build-3d}"
PREFIX="${FV_3D_PREFIX:-$HOME/.ferrovisor/3d}"
INSTALL="$WORK/install"
PY="${FV_3D_PYTHON:-/opt/homebrew/opt/python@3.15/bin/python3.15}"
BREW="${HOMEBREW_PREFIX:-/opt/homebrew}"
D3D12="${FV_DXMT_D3D12:-0}"

LLVM_TAG="llvmorg-15.0.7"                                                 # DXMT exige LLVM 15 exact
DXMT_URL="https://github.com/utmapp/dxmt.git";            DXMT_REV="1fe2e752c98207518a99c9322482f63ebb9f0232"       # main
DXMT_HEADERS_URL="https://github.com/misyltoad/mingw-directx-headers.git"; DXMT_HEADERS_REV="9df86f2341616ef1888ae59919feaa6d4fad693d"  # sous-module include/native/directx
VIRGL_URL="https://github.com/utmapp/virglrenderer.git";  VIRGL_REV="dd0652b13e589c4c124ea79123a3adcd85173f4f"      # macos-next

# Sans révision imposée, la tête du dépôt officiel est prise au premier clonage. La révision utilisée est
# toujours notée dans $WORK/SOURCES.txt : la reporter dans ces variables pour refaire la même construction.
GN_REV="${FV_3D_GN_REV:-}"; ANGLE_REV="${FV_3D_ANGLE_REV:-}"; EPOXY_REV="${FV_3D_EPOXY_REV:-}"

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }
case "${1:-}" in -h|--help) usage; exit 0;; esac

case "$WORK$PREFIX" in *" "*) echo "FV_3D_WORK et FV_3D_PREFIX ne doivent pas contenir d'espace (meson)" >&2; exit 1;; esac
case "$WORK/" in "$HOME/Library/Caches/"*) echo "FV_3D_WORK ne doit pas être dans ~/Library/Caches (purgé par macOS)" >&2; exit 1;; esac
case "$PREFIX" in */.ferrovisor/qemu-3d|*/.ferrovisor/qemu-3d-*) echo "refus : $PREFIX est un ancien préfixe qemu-3d*" >&2; exit 1;; esac
[ "$PREFIX" != "$INSTALL" ] || { echo "FV_3D_PREFIX ne peut pas être le préfixe intermédiaire ($INSTALL)" >&2; exit 1; }

STAGES=("$@"); [ ${#STAGES[@]} -gt 0 ] || STAGES=(deps llvm gn angle epoxy dxmt virgl package verify)
want() { local s; for s in "${STAGES[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
for s in "${STAGES[@]}"; do
    case "$s" in deps|llvm|gn|angle|epoxy|dxmt|virgl|package|verify) ;; *) echo "étape inconnue : $s" >&2; usage >&2; exit 2;; esac
done
say() { echo; echo "==> $*"; }
mkdir -p "$WORK" "$INSTALL/lib" "$INSTALL/include"
cd "$WORK"
# git_pin <dossier> <url> <révision> : récupère exactement une révision (sans historique)
git_pin() {
    [ -d "$1/.git" ] || { git init -q "$1" && git -C "$1" remote add origin "$2"; }
    [ "$(git -C "$1" rev-parse HEAD 2>/dev/null || true)" = "$3" ] || { git -C "$1" fetch -q --depth 1 origin "$3" && git -C "$1" checkout -q --force FETCH_HEAD; }
}

# git_source <dossier> <url> <révision ou vide> : révision imposée si elle est donnée ; note celle utilisée
git_source() {
    if [ -n "$3" ]; then git_pin "$1" "$2" "$3"
    elif [ ! -d "$1/.git" ]; then git clone -q --filter=blob:none "$2" "$1"; fi
    echo "$1 $2 $(git -C "$1" rev-parse HEAD)" >> "$WORK/SOURCES.txt"
}

export PATH="$WORK/venv/bin:$WORK/tools:$BREW/bin:$PATH"
export PKG_CONFIG_PATH="$INSTALL/lib/pkgconfig:$BREW/opt/vulkan-loader/lib/pkgconfig:$BREW/opt/spice-protocol/share/pkgconfig:$BREW/opt/epoll-shim/lib/pkgconfig:$BREW/lib/pkgconfig"

if want deps; then
    say "Prérequis : Xcode + Metal Toolchain, dépendances Homebrew core, venv Python (RÉSEAU)"
    xcrun -sdk macosx metal --version >/dev/null 2>&1 || { echo "compilateur Metal introuvable (installer Xcode puis : xcodebuild -downloadComponent MetalToolchain)" >&2; exit 1; }
    xcrun -sdk macosx metallib --help >/dev/null 2>&1 || { echo "metallib introuvable" >&2; exit 1; }
    # molten-vk n'est utile qu'à la compilation de virglrenderer (en-têtes/pkg-config Vulkan de Venus) : il n'est pas livré.
    for f in meson ninja cmake pkgconf molten-vk vulkan-loader vulkan-headers spice-protocol epoll-shim rapidjson; do
        brew list --versions "$f" >/dev/null 2>&1 || HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_UPGRADE=1 brew install "$f"
    done
    [ -x "$WORK/venv/bin/python3" ] || "$PY" -m venv "$WORK/venv"
    "$WORK/venv/bin/pip" install -q mako pyyaml packaging
fi

if want llvm; then
    say "LLVM $LLVM_TAG (bibliothèques seulement, arm64) pour le convertisseur DXBC -> AIR de DXMT (RÉSEAU : dépôt llvm-project)"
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
    say "gn (depuis les sources ; CXX imposé : sinon gen.py télécharge une chaîne clang précompilée via cipd) (RÉSEAU : dépôt gn)"
    git_source gn https://gn.googlesource.com/gn "$GN_REV"
    (cd gn && CXX=clang++ "$PY" build/gen.py && ninja -C out gn)
    mkdir -p tools && cp gn/out/gn tools/gn
fi

if want angle; then
    say "ANGLE (backend Metal ; nécessaire pour compiler virglrenderer/libepoxy avec EGL) (RÉSEAU : dépôt angle)"
    git_source angle https://chromium.googlesource.com/angle/angle "$ANGLE_REV"
    "$PY" "$ROOT/scripts/lib/angle-stage.py" angle "$PY" "$BREW/opt/rapidjson/include"
    (cd angle && rm -rf out && gn gen out/Release --args='mac_sdk_min="0" is_official_build=true is_clang=false treat_warnings_as_errors=false fatal_linker_warnings=false use_custom_libcxx=false angle_build_tests=false angle_enable_gl=true angle_enable_vulkan=false' \
        && ninja -C out/Release libEGL libGLESv2)
    cp angle/out/Release/libEGL.dylib angle/out/Release/libGLESv2.dylib "$INSTALL/lib/"
    install_name_tool -id @rpath/libEGL.dylib "$INSTALL/lib/libEGL.dylib"
    install_name_tool -id @rpath/libGLESv2.dylib "$INSTALL/lib/libGLESv2.dylib"
    for d in EGL GLES GLES2 GLES3 KHR; do rm -rf "$INSTALL/include/$d"; cp -R "angle/include/$d" "$INSTALL/include/"; done
fi

if want epoxy; then
    say "libepoxy avec EGL (ANGLE) (RÉSEAU : dépôt libepoxy)"
    git_source libepoxy https://github.com/anholt/libepoxy "$EPOXY_REV"
    (cd libepoxy && rm -rf build && meson setup build --prefix="$INSTALL" --buildtype=release -Degl=yes -Dx11=false -Dglx=no -Dtests=false \
        "-Dc_args=-I$INSTALL/include" "-Dc_link_args=-L$INSTALL/lib" && ninja -C build install)
fi

if want dxmt; then
    say "DXMT ($DXMT_REV) : D3D11 -> Metal, build natif (libdxmt-native.dylib), D3D12 expérimental=$D3D12 (RÉSEAU : dépôts dxmt et mingw-directx-headers)"
    [ -x "$WORK/llvm/bin/llvm-config" ] || [ -f "$WORK/llvm/lib/libLLVMCore.a" ] || { echo "LLVM absent : lancer l'étape llvm" >&2; exit 1; }
    git_pin dxmt "$DXMT_URL" "$DXMT_REV"
    # sous-module des en-têtes D3D (include/native/directx), épinglé comme dans le gitlink de DXMT
    git_pin dxmt/include/native/directx "$DXMT_HEADERS_URL" "$DXMT_HEADERS_REV"
    d3d12_opt=-Denable_d3d12=false; [ "$D3D12" = 1 ] && d3d12_opt=-Denable_d3d12=true
    (cd dxmt && rm -rf build && meson setup build --prefix="$INSTALL" --buildtype=release -Dnative_llvm_path="$WORK/llvm" "$d3d12_opt" \
        && meson compile -C build && meson install -C build)
    # (install names et signature : refaits par scripts/package-3d-stack.sh)
fi

if want virgl; then
    say "virglrenderer utmapp macos-next ($VIRGL_REV) : Venus + Neptune (D3D dlopen : libdxmt-native) (RÉSEAU : dépôt virglrenderer)"
    git_pin virglrenderer "$VIRGL_URL" "$VIRGL_REV"
    # Correctifs Venus sous HVF/ANGLE (bit IDLE initial de vkr_ring, interrogation des clôtures sans fil de synchro,
    # repli vrend sans contexte de synchro) : voir scripts/lib/virgl-venus-hvf.patch. Revenir d'abord à la révision figée.
    git -C virglrenderer reset -q --hard "$VIRGL_REV" && git -C virglrenderer apply "$ROOT/scripts/lib/virgl-venus-hvf.patch"
    (cd virglrenderer && rm -rf build && CPPFLAGS="-I$INSTALL/include" LDFLAGS="-L$INSTALL/lib" \
        meson setup build --prefix="$INSTALL" --buildtype=release -Dplatforms=egl -Dvenus=true -Dneptune=true -Dtests=false \
        && meson compile -C build && meson install -C build)
fi

if want package; then
    say "Empaquetage relocalisable : $INSTALL -> $PREFIX (local)"
    # shellcheck disable=SC2086
    "$ROOT/scripts/package-3d-stack.sh" --source "$INSTALL" ${FV_PACKAGE_ARGS:-} "$PREFIX"
fi

if want verify; then
    say "Vérifications (local)"
    FV_3D_INCLUDE="${FV_3D_INCLUDE:-$INSTALL/include}" "$ROOT/scripts/lib/verify-3d-stack.sh" "$PREFIX" "$WORK"
fi
say "Terminé : $PREFIX"
