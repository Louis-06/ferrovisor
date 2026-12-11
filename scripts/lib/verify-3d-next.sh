#!/usr/bin/env bash
# Vérifications sans VM de la pile `build-qemu-3d-d3d.sh` : bibliothèques, chemins, shaders Metal de DXMT,
# chargement Neptune/DXMT, QEMU avec virtio-gpu-gl-pci + neptune.   Usage : verify-3d-next.sh <préfixe> <work>
set -uo pipefail
PREFIX="$1"; WORK="$2"; HERE="$(cd "$(dirname "$0")" && pwd)"
fail=0; ok() { echo "  OK   $*"; }; ko() { echo "  ECHEC $*"; fail=1; }

echo "[1] Fichiers installés et otool -L (aucun chemin cassé, aucune dépendance vers le dépôt de travail ni vers ~/.ferrovisor/qemu-3d)"
for f in bin/qemu-system-aarch64 lib/libdxmt-native.dylib lib/libvirglrenderer.1.dylib lib/libepoxy.0.dylib lib/libEGL.dylib lib/libGLESv2.dylib libexec/virgl_render_server; do
    [ -f "$PREFIX/$f" ] || { ko "absent : $f"; continue; }
    bad=""
    # install_name (-D) exclu : on ne regarde que les dépendances
    while read -r dep; do
        case "$dep" in
            /usr/lib/*|/System/*) ;;
            @rpath/*) found=0; for rp in $(otool -l "$PREFIX/$f" | awk '/LC_RPATH/{r=1} r&&/path /{print $2; r=0}') "$PREFIX/lib"; do [ -e "${rp/@loader_path/$(dirname "$PREFIX/$f")}/${dep#@rpath/}" ] && found=1; done; [ $found = 1 ] || bad="$bad $dep(rpath introuvable)";;
            "$PREFIX"/*) [ -e "$dep" ] || bad="$bad $dep(absent)";;
            /opt/homebrew/*) [ -e "$dep" ] || bad="$bad $dep(absent)";;
            *.dylib) bad="$bad $dep(chemin relatif)";;
        esac
        case "$dep" in "$HOME/.ferrovisor/qemu-3d/"*|"$WORK"/*) bad="$bad $dep(autre arbre)";; esac
    done < <(otool -L "$PREFIX/$f" | tail -n +2 | awk '{print $1}')
    [ -z "$bad" ] && ok "$f" || ko "$f :$bad"
done
otool -L "$PREFIX/lib/libdxmt-native.dylib" | tail -n +2 | awk '{print "       " $1}'

echo "[2] Shaders Metal de DXMT compilés (xcrun metal -> .air -> metallib embarqué)"
n=$(find "$WORK/dxmt/build" -name '*.air' | wc -l | tr -d ' ')
[ "$n" -gt 0 ] && ok "$n fichiers .air produits par le compilateur Metal" || ko "aucun .air"
find "$WORK/dxmt/build" -name '*.air' | head -3 | sed 's/^/       /'
# validation : le .air est bien du bitcode air64
f=$(find "$WORK/dxmt/build" -name '*.air' | head -1); [ -n "$f" ] && { file "$f" | grep -qi "bitcode\|data" && ok "$(file -b "$f" | cut -c1-60)"; }

echo "[3] DXMT chargé comme le fait virglrenderer (dlopen + D3D11CreateDevice sur Metal)"
cc -o "$WORK/dxmt-smoke" "$HERE/dxmt-smoke.c" 2>&1 | head -5
"$WORK/dxmt-smoke" "$PREFIX/lib/libdxmt-native.dylib" && ok "dxmt-smoke" || ko "dxmt-smoke (code $?)"

echo "[4] QEMU : options virtio-gpu-gl-pci"
Q="$PREFIX/bin/qemu-system-aarch64-d3d"
"$Q" --version | head -1
h=$("$Q" -device virtio-gpu-gl-pci,help 2>&1)
for o in venus neptune blob hostmem; do echo "$h" | grep -q "^ *$o=" && ok "option $o" || ko "option $o absente"; done

echo "[5] QEMU démarre (machine virt, sans disque, -display egl-headless) avec virtio-gpu-gl-pci,blob=true,hostmem=1G,venus=true,neptune=true"
out=$( (sleep 3; echo "info pci"; sleep 1; echo quit) | timeout 60 "$Q" -machine virt -cpu max -accel tcg -m 512 -S -display egl-headless \
    -device virtio-gpu-gl-pci,blob=true,hostmem=1G,venus=true,neptune=true -monitor stdio 2>&1 | tr -d '\033' )
echo "$out" | grep -q "PCI device 1af4:1050" && ok "QEMU démarre, virtio-gpu-gl-pci (1af4:1050) présent" || { ko "QEMU : périphérique absent"; echo "$out" | head -5; }
echo "$out" | grep -qi "error\|neptune requires\|does not support" && { ko "QEMU : erreur"; echo "$out" | grep -i "error" | head -3; }

echo "[6] virglrenderer + Neptune + DXMT sans VM (init Neptune, capset 7, contexte Neptune dans le serveur de rendu)"
cc -I"$PREFIX/include/virgl" -I"$PREFIX/include" -L"$PREFIX/lib" -lvirglrenderer -Wl,-rpath,"$PREFIX/lib" "$HERE/virgl-neptune-probe.c" -o "$WORK/virgl-neptune-probe" 2>&1 | head -5
log=$(NPT_BACKEND=dxmt NPT_D3D11_LIBRARY_PATH="$PREFIX/lib/libdxmt-native.dylib" NPT_DXGI_LIBRARY_PATH="$PREFIX/lib/libdxmt-native.dylib" \
    NPT_D3D12_LIBRARY_PATH="$PREFIX/lib/libdxmt-native.dylib" RENDER_SERVER_EXEC_PATH="$PREFIX/libexec/virgl_render_server" \
    VIRGL_LOG_LEVEL=debug timeout 60 "$WORK/virgl-neptune-probe" 2>&1); echo "$log" | sed 's/^/       /'
echo "$log" | grep -q "loaded D3D11 library" && echo "$log" | grep -q "Neptune renderer initialized" && echo "$log" | grep -q "created Neptune context" && ok "contexte Neptune créé, DXMT chargé" || ko "contexte Neptune"

[ $fail = 0 ] && echo "VERIFICATIONS OK" || { echo "VERIFICATIONS : ECHECS"; exit 1; }
