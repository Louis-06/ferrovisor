#!/usr/bin/env bash
# Vérifications SANS VM ET SANS QEMU de la pile 3D relocalisable (scripts/package-3d-stack.sh) : fichiers, otool,
# absence de qemu, DXMT chargé comme le fait virglrenderer, virglrenderer + Neptune (capset 7, contexte).
#   Usage : verify-3d-stack.sh <préfixe> [dossier de travail]
# Variables : FV_3D_INCLUDE  dossier de virglrenderer.h (défaut <préfixe>/include/virgl, puis <préfixe>/include) ; sans lui,
#                            l'essai [5] (sonde C) est sauté et signalé.
#             FV_3D_SCRATCH  dossier des exécutables de sonde (défaut : dossier temporaire)
# Remplace lib/verify-3d-next.sh (qui testait aussi QEMU : étapes 4 et 5 de l'ancien script).
set -uo pipefail
PREFIX="$(cd "$1" && pwd -P)"; WORK="${2:-}"; HERE="$(cd "$(dirname "$0")" && pwd)"
SCRATCH="${FV_3D_SCRATCH:-$(mktemp -d)}"; mkdir -p "$SCRATCH"
fail=0; ok() { echo "  OK   $*"; }; ko() { echo "  ECHEC $*"; fail=1; }
rpaths() { otool -l "$1" | awk '/LC_RPATH/{r=1} r&&/ path /{print $2; r=0}'; }

echo "[1] Fichiers présents et otool -L : aucun chemin absolu hors système, rpath introuvable ou dossier de travail"
FILES="lib/libvirglrenderer.1.dylib lib/libepoxy.0.dylib lib/libdxmt-native.dylib libexec/virgl_render_server"
for opt in lib/libEGL.dylib lib/libGLESv2.dylib lib/libMoltenVK.dylib; do [ -f "$PREFIX/$opt" ] && FILES="$FILES $opt"; done
for f in $FILES; do
    [ -f "$PREFIX/$f" ] || { ko "absent : $f"; continue; }
    bad=""
    while read -r dep; do
        case "$dep" in
            /usr/lib/*|/System/*) ;;
            @rpath/*)
                found=0
                for rp in $(rpaths "$PREFIX/$f"); do
                    d="${rp/@loader_path/$(dirname "$PREFIX/$f")}"
                    [ -e "$d/${dep#@rpath/}" ] && found=1
                done
                [ $found = 1 ] || bad="$bad $dep(rpath introuvable)";;
            *) bad="$bad $dep(chemin non relocalisable)";;
        esac
    done < <(otool -L "$PREFIX/$f" | tail -n +2 | awk '{print $1}')
    for rp in $(rpaths "$PREFIX/$f"); do case "$rp" in @loader_path|@loader_path/*) ;; *) bad="$bad rpath:$rp";; esac; done
    codesign --verify "$PREFIX/$f" 2>/dev/null || bad="$bad (signature invalide)"
    [ -z "$bad" ] && ok "$f" || ko "$f :$bad"
done
[ -z "$(find "$PREFIX" -iname '*qemu*' | head -1)" ] && ok "aucun fichier qemu dans le préfixe" || ko "fichier qemu présent : $(find "$PREFIX" -iname '*qemu*' | head -3)"
otool -L "$PREFIX/lib/libdxmt-native.dylib" | tail -n +2 | awk '{print "       " $1}'

echo "[2] Shaders Metal de DXMT compilés (xcrun metal -> .air -> metallib embarqué)"
if [ -n "$WORK" ] && [ -d "$WORK/dxmt/build" ]; then
    n=$(find "$WORK/dxmt/build" -name '*.air' | wc -l | tr -d ' ')
    [ "$n" -gt 0 ] && ok "$n fichiers .air produits par le compilateur Metal" || ko "aucun .air"
else
    echo "  (sauté : pas de dossier de construction de DXMT)"
fi

echo "[3] DXMT chargé comme le fait virglrenderer (dlopen + D3D11CreateDevice sur Metal)"
cc -o "$SCRATCH/dxmt-smoke" "$HERE/dxmt-smoke.c" 2>&1 | head -5
"$SCRATCH/dxmt-smoke" "$PREFIX/lib/libdxmt-native.dylib" && ok "dxmt-smoke" || ko "dxmt-smoke (code $?)"

echo "[4] virglrenderer chargé par chemin complet depuis le préfixe (dlopen, @rpath résolu)"
cat > "$SCRATCH/dl.c" <<'EOF'
#include <dlfcn.h>
#include <stdio.h>
int main(int c, char **v) {
    void *h = dlopen(v[1], RTLD_NOW | RTLD_LOCAL);
    if (!h) { printf("dlopen KO : %s\n", dlerror()); return 1; }
    printf("dlopen OK, virgl_renderer_init : %s\n", dlsym(h, "virgl_renderer_init") ? "présent" : "ABSENT");
    return dlsym(h, "virgl_renderer_init") ? 0 : 1;
}
EOF
cc -o "$SCRATCH/dl" "$SCRATCH/dl.c" && "$SCRATCH/dl" "$PREFIX/lib/libvirglrenderer.1.dylib" && ok "dlopen par chemin complet" || ko "dlopen"

echo "[5] virglrenderer + Neptune + DXMT sans VM (init Neptune, capset 7, contexte Neptune dans le serveur de rendu)"
INC="${FV_3D_INCLUDE:-}"
[ -n "$INC" ] || for c in "$PREFIX/include/virgl" "$PREFIX/include"; do [ -f "$c/virglrenderer.h" ] || [ -f "$c/virgl/virglrenderer.h" ] && INC="$c" && break; done
if [ -z "$INC" ]; then
    echo "  (sauté : virglrenderer.h introuvable ; indiquer FV_3D_INCLUDE=<dossier>)"
else
    cc -I"$INC" -I"$INC/virgl" "$PREFIX/lib/libvirglrenderer.1.dylib" -Wl,-rpath,"$PREFIX/lib" \
        "$HERE/virgl-neptune-probe.c" -o "$SCRATCH/virgl-neptune-probe" 2>&1 | head -5
    log=$(NPT_BACKEND=dxmt NPT_D3D11_LIBRARY_PATH="$PREFIX/lib/libdxmt-native.dylib" NPT_DXGI_LIBRARY_PATH="$PREFIX/lib/libdxmt-native.dylib" \
        NPT_D3D12_LIBRARY_PATH="$PREFIX/lib/libdxmt-native.dylib" RENDER_SERVER_EXEC_PATH="$PREFIX/libexec/virgl_render_server" \
        VIRGL_LOG_LEVEL=debug timeout 60 "$SCRATCH/virgl-neptune-probe" 2>&1); echo "$log" | sed 's/^/       /'
    echo "$log" | grep -q "loaded D3D11 library" && echo "$log" | grep -q "Neptune renderer initialized" && echo "$log" | grep -q "created Neptune context" \
        && ok "contexte Neptune créé, DXMT chargé" || ko "contexte Neptune"
fi

[ -n "${FV_3D_SCRATCH:-}" ] || rm -rf "$SCRATCH"
[ $fail = 0 ] && echo "VERIFICATIONS OK" || { echo "VERIFICATIONS : ECHECS"; exit 1; }
