#!/usr/bin/env bash
# Pile 3D AUTONOME de Ferrovisor (aucun QEMU) :
#
#   virglrenderer (utmapp macos-next + scripts/lib/virgl-venus-hvf.patch) + DXMT (D3D11 et D3D12 -> Metal, LLVM 15.0.7 compilé ici)
#   + MoltenVK (Vulkan -> Metal) + libepoxy ; d'ANGLE, seuls les en-têtes EGL servent à la compilation
#
#   scripts/build-3d-stack.sh [étape...]
#       étapes : deps llvm egl moltenvk epoxy dxmt virgl package verify     (défaut : toutes ; `package` = package-3d-stack.sh)
#
# Variables : FV_3D_WORK    sources, compilation ET préfixe d'installation intermédiaire (défaut ~/.ferrovisor/build-3d ;
#                           SANS espace). Volontairement HORS de ~/Library/Caches : macOS le purge (c'est ce qui est arrivé
#                           aux sources de l'ancienne construction).
#             FV_3D_PREFIX  préfixe FINAL relocalisable (défaut ~/.ferrovisor/3d ; SANS espace). Écrit
#                           uniquement par l'étape `package` (jamais compilé « en place » : les chemins absolus de meson
#                           sont réécrits en @rpath).
#             FV_3D_PYTHON  Python 3 du venv de compilation (défaut Homebrew python@3.15)
#             FV_LLVM_MINGW racine de llvm-mingw (défaut : ../toolchains/llvm-mingw, comme xtask) : en-têtes D3D12 récents
#             FV_PACKAGE_ARGS  options passées à package-3d-stack.sh (ex. --without-moltenvk)
#             FV_3D_MACOS_MIN  version de macOS visée (défaut 15.0)
#
# Réseau : les étapes `deps` (Homebrew, pip), `llvm`, `egl`, `moltenvk`, `epoxy`, `dxmt` et `virgl` TÉLÉCHARGENT (git, pip,
# brew). `package` et `verify` sont locales. Pour ne rien télécharger : scripts/package-3d-stack.sh sur une pile déjà construite.
# Aucun binaire précompilé tiers : tout est construit depuis des sources git (outils Homebrew core, Xcode).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${FV_3D_WORK:-$HOME/.ferrovisor/build-3d}"
PREFIX="${FV_3D_PREFIX:-$HOME/.ferrovisor/3d}"
INSTALL="$WORK/install"
PY="${FV_3D_PYTHON:-/opt/homebrew/opt/python@3.15/bin/python3.15}"
BREW="${HOMEBREW_PREFIX:-/opt/homebrew}"
LLVM_MINGW="${FV_LLVM_MINGW:-$ROOT/../toolchains/llvm-mingw}"

LLVM_TAG="llvmorg-15.0.7"; LLVM_REV="8dfdcc7b7bf66834a761bd8de445840ef68e4d1a"                                                 # DXMT exige LLVM 15 exact
DXMT_URL="https://github.com/utmapp/dxmt.git";            DXMT_REV="0df22f61837f39c701f025aac1eb9783ec95a963"       # main (build natif)
# D3D12 : fusion du dépôt d'origine de DXMT, puis scripts/lib/dxmt-d3d12-native.patch (conflits et D3D12 natif)
DXMT_AMONT_URL="https://github.com/3Shain/dxmt.git";      DXMT_AMONT_REV="f9bff574266e135291e00099de2268738b1f72ce"  # main
DXMT_HEADERS_URL="https://github.com/misyltoad/mingw-directx-headers.git"; DXMT_HEADERS_REV="9df86f2341616ef1888ae59919feaa6d4fad693d"  # sous-module include/native/directx
VIRGL_URL="https://github.com/utmapp/virglrenderer.git";  VIRGL_REV="dd0652b13e589c4c124ea79123a3adcd85173f4f"      # macos-next

MVK_URL="https://github.com/KhronosGroup/MoltenVK.git";   MVK_REV="db66022459ffb663aa2b50f6b018bc2e124f5edf"        # v1.4.2
EPOXY_URL="https://github.com/anholt/libepoxy";           EPOXY_REV="d1f952c4565c389d82fd1657153e84e050f35b27"
ANGLE_REV="ae3838387db6d674dec0b7684d245d66d07e6062"                      # en-têtes seulement

# Version de macOS la plus ancienne visée par toutes les bibliothèques (lue par l'app dans libvirglrenderer).
export MACOSX_DEPLOYMENT_TARGET="${FV_3D_MACOS_MIN:-15.0}"

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }
case "${1:-}" in -h|--help) usage; exit 0;; esac

case "$WORK$PREFIX" in *" "*) echo "FV_3D_WORK et FV_3D_PREFIX ne doivent pas contenir d'espace (meson)" >&2; exit 1;; esac
case "$WORK/" in "$HOME/Library/Caches/"*) echo "FV_3D_WORK ne doit pas être dans ~/Library/Caches (purgé par macOS)" >&2; exit 1;; esac
case "$PREFIX" in */.ferrovisor/qemu-3d|*/.ferrovisor/qemu-3d-*) echo "refus : $PREFIX est un ancien préfixe qemu-3d*" >&2; exit 1;; esac
[ "$PREFIX" != "$INSTALL" ] || { echo "FV_3D_PREFIX ne peut pas être le préfixe intermédiaire ($INSTALL)" >&2; exit 1; }

STAGES=("$@"); [ ${#STAGES[@]} -gt 0 ] || STAGES=(deps llvm egl moltenvk epoxy dxmt virgl package verify)
want() { local s; for s in "${STAGES[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
for s in "${STAGES[@]}"; do
    case "$s" in deps|llvm|egl|moltenvk|epoxy|dxmt|virgl|package|verify) ;; *) echo "étape inconnue : $s" >&2; usage >&2; exit 2;; esac
done
say() { echo; echo "==> $*"; }
mkdir -p "$WORK" "$INSTALL/lib" "$INSTALL/include"
cd "$WORK"
# git_pin <dossier> <url> <révision> : récupère exactement une révision (sans historique)
git_pin() {
    [ -d "$1/.git" ] || { git init -q "$1" && git -C "$1" remote add origin "$2"; }
    [ "$(git -C "$1" rev-parse HEAD 2>/dev/null || true)" = "$3" ] || { git -C "$1" fetch -q --depth 1 origin "$3" && git -C "$1" checkout -q --force FETCH_HEAD; }
}

export PATH="$WORK/venv/bin:$WORK/tools:$BREW/bin:$PATH"
export PKG_CONFIG_PATH="$INSTALL/lib/pkgconfig:$BREW/opt/vulkan-loader/lib/pkgconfig:$BREW/opt/spice-protocol/share/pkgconfig:$BREW/opt/epoll-shim/lib/pkgconfig:$BREW/lib/pkgconfig"

if want deps; then
    say "Prérequis : Xcode + Metal Toolchain, dépendances Homebrew core, venv Python (RÉSEAU)"
    xcrun -sdk macosx metal --version >/dev/null 2>&1 || { echo "compilateur Metal introuvable (installer Xcode puis : xcodebuild -downloadComponent MetalToolchain)" >&2; exit 1; }
    xcrun -sdk macosx metallib --help >/dev/null 2>&1 || { echo "metallib introuvable" >&2; exit 1; }
    for f in meson ninja cmake pkgconf vulkan-loader vulkan-headers spice-protocol epoll-shim rapidjson; do
        brew list --versions "$f" >/dev/null 2>&1 || HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_UPGRADE=1 brew install "$f"
    done
    [ -x "$WORK/venv/bin/python3" ] || "$PY" -m venv "$WORK/venv"
    "$WORK/venv/bin/pip" install -q --require-hashes -r "$ROOT/scripts/lib/requirements-3d.txt"
fi

if want llvm; then
    say "LLVM $LLVM_TAG (bibliothèques seulement, arm64) pour le convertisseur DXBC -> AIR de DXMT (RÉSEAU : dépôt llvm-project)"
    [ -d llvm-project/.git ] || git clone -q --depth 1 --branch "$LLVM_TAG" https://github.com/llvm/llvm-project.git llvm-project
    # Une étiquette peut être déplacée, pas une révision.
    [ "$(git -C llvm-project rev-parse HEAD)" = "$LLVM_REV" ] || { echo "LLVM : révision inattendue" >&2; exit 1; }
    # Options de DXMT (docs/DEVELOPMENT.md) ; zlib/xml2/terminfo coupés (DXMT lie lz/lcurses/lxml2 du SDK lui-même).
    # CMAKE_POLICY_VERSION_MINIMUM : LLVM 15 est antérieur à CMake 4.
    cmake -B llvm-build -S llvm-project/llvm -G Ninja -DCMAKE_INSTALL_PREFIX="$WORK/llvm" \
        -DCMAKE_OSX_ARCHITECTURES=arm64 -DLLVM_HOST_TRIPLE=arm64-apple-darwin -DLLVM_ENABLE_ASSERTIONS=On \
        -DLLVM_ENABLE_ZSTD=Off -DLLVM_ENABLE_ZLIB=Off -DLLVM_ENABLE_LIBXML2=Off -DLLVM_ENABLE_TERMINFO=Off \
        -DCMAKE_BUILD_TYPE=Release -DLLVM_TARGETS_TO_BUILD="" -DLLVM_BUILD_TOOLS=Off \
        -DLLVM_INCLUDE_TESTS=Off -DLLVM_INCLUDE_BENCHMARKS=Off -DLLVM_INCLUDE_EXAMPLES=Off \
        -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DBUG_REPORT_URL="https://github.com/3Shain/dxmt" -DPACKAGE_VENDOR="DXMT" \
        -DLLVM_VERSION_PRINTER_SHOW_HOST_TARGET_INFO=Off
    cmake --build llvm-build
    cmake --install llvm-build
fi

if want egl; then
    say "En-têtes EGL/GLES d'ANGLE (compilation de libepoxy et virglrenderer ; aucune bibliothèque ANGLE) (RÉSEAU : dépôt angle)"
    [ -d angle/.git ] || { git init -q angle && git -C angle remote add origin https://chromium.googlesource.com/angle/angle; }
    git -C angle sparse-checkout set include
    [ "$(git -C angle rev-parse HEAD 2>/dev/null || true)" = "$ANGLE_REV" ] || { git -C angle fetch -q --depth 1 --filter=blob:none origin "$ANGLE_REV" && git -C angle checkout -q --force FETCH_HEAD; }
    for d in EGL GLES GLES2 GLES3 KHR; do rm -rf "$INSTALL/include/$d"; cp -R "angle/include/$d" "$INSTALL/include/"; done
fi

if want moltenvk; then
    say "MoltenVK ($MVK_REV) : Vulkan -> Metal, arm64 (RÉSEAU : dépôts MoltenVK et Khronos, révisions fixées par MoltenVK)"
    git_pin moltenvk "$MVK_URL" "$MVK_REV"
    (cd moltenvk && ./fetchDependencies --macos && xcodebuild build -quiet -project MoltenVKPackaging.xcodeproj \
        -scheme "MoltenVK Package (macOS only)" -configuration Release ARCHS=arm64 ONLY_ACTIVE_ARCH=NO)
    cp moltenvk/Package/Release/MoltenVK/dynamic/dylib/macOS/libMoltenVK.dylib "$INSTALL/lib/"
fi

if want epoxy; then
    say "libepoxy avec EGL (ANGLE) (RÉSEAU : dépôt libepoxy)"
    git_pin libepoxy "$EPOXY_URL" "$EPOXY_REV"
    (cd libepoxy && rm -rf build && meson setup build --prefix="$INSTALL" --buildtype=release -Degl=yes -Dx11=false -Dglx=no -Dtests=false \
        "-Dc_args=-I$INSTALL/include" "-Dc_link_args=-L$INSTALL/lib" && ninja -C build install)
fi

if want dxmt; then
    say "DXMT ($DXMT_REV + $DXMT_AMONT_REV) : D3D11 et D3D12 -> Metal, build natif (libdxmt-native.dylib) (RÉSEAU : dépôts dxmt et mingw-directx-headers)"
    [ -x "$WORK/llvm/bin/llvm-config" ] || [ -f "$WORK/llvm/lib/libLLVMCore.a" ] || { echo "LLVM absent : lancer l'étape llvm" >&2; exit 1; }
    MINGW_INC="$LLVM_MINGW/generic-w64-mingw32/include"
    [ -f "$MINGW_INC/d3d12shader.h" ] || { echo "llvm-mingw introuvable : $LLVM_MINGW (voir FV_LLVM_MINGW)" >&2; exit 1; }
    # L'historique est nécessaire à la fusion (pas de --depth 1).
    [ -d dxmt/.git ] || { git init -q dxmt && git -C dxmt remote add origin "$DXMT_URL" && git -C dxmt remote add amont "$DXMT_AMONT_URL"; }
    git -C dxmt cat-file -e "$DXMT_REV^{commit}" 2>/dev/null || git -C dxmt fetch -q origin "$DXMT_REV"
    git -C dxmt cat-file -e "$DXMT_AMONT_REV^{commit}" 2>/dev/null || git -C dxmt fetch -q amont "$DXMT_AMONT_REV"
    git -C dxmt checkout -q --force --detach "$DXMT_REV"
    git -C dxmt clean -fdq -e build
    git -C dxmt -c user.name=ferrovisor -c user.email=ferrovisor@localhost merge -q --no-edit -X ours "$DXMT_AMONT_REV"
    git -C dxmt apply "$ROOT/scripts/lib/dxmt-d3d12-native.patch"
    # sous-module des en-têtes D3D (include/native/directx), épinglé comme dans le gitlink de DXMT ; ses en-têtes D3D12
    # sont trop anciens (convention des retours par pointeur, interfaces récentes) : ceux de llvm-mingw les remplacent.
    git_pin dxmt/include/native/directx "$DXMT_HEADERS_URL" "$DXMT_HEADERS_REV"
    cp "$MINGW_INC/d3d12.h" "$MINGW_INC/d3d12sdklayers.h" "$MINGW_INC/d3d12shader.h" dxmt/include/native/directx/
    (cd dxmt && rm -rf build && meson setup build --prefix="$INSTALL" --buildtype=release -Dnative_llvm_path="$WORK/llvm" -Denable_d3d12=true \
        && meson compile -C build && meson install -C build)
    # (install names et signature : refaits par scripts/package-3d-stack.sh)
fi

if want virgl; then
    say "virglrenderer utmapp macos-next ($VIRGL_REV) : Venus + Neptune (D3D dlopen : libdxmt-native) (RÉSEAU : dépôt virglrenderer)"
    git_pin virglrenderer "$VIRGL_URL" "$VIRGL_REV"
    # Correctifs Venus sous HVF/ANGLE (bit IDLE initial de vkr_ring, interrogation des clôtures sans fil de synchro,
    # repli vrend sans contexte de synchro) : voir scripts/lib/virgl-venus-hvf.patch. Revenir d'abord à la révision figée.
    git -C virglrenderer reset -q --hard "$VIRGL_REV"
    git -C virglrenderer clean -fdq src server
    git -C virglrenderer apply "$ROOT/scripts/lib/virgl-venus-hvf.patch"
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
