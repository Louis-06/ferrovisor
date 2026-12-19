#!/usr/bin/env bash
# Extrait d'un préfixe 3D déjà construit la pile que `fv-vmm` charge réellement et la rend relocalisable :
#
#   scripts/package-3d-stack.sh [--source PRÉFIXE] [--with-moltenvk] [--with-angle] <préfixe-cible>
#
# Source : `--source PRÉFIXE` (ou FV_3D_SOURCE), sinon le préfixe intermédiaire de scripts/build-3d-stack.sh
# (`$FV_3D_WORK/install`, défaut ~/.ferrovisor/build-3d/install). Aucun autre emplacement n'est supposé.
#
# Contenu du préfixe cible (observé avec otool/strings, voir docs/plan-retrait-qemu.md « 17c fait ») :
#   lib/libvirglrenderer.1.dylib   virglrenderer (utmapp macos-next + virgl-venus-hvf.patch) : chargé par dlopen (fv-vmm)
#   lib/libepoxy.0.dylib           lié en dur par libvirglrenderer
#   lib/libdxmt-native.dylib       DXMT (Direct3D 11 -> Metal), chargé par le serveur de rendu (NPT_*_LIBRARY_PATH)
#   libexec/virgl_render_server    serveur de rendu (un processus par contexte)
#   lib/libEGL.dylib, libGLESv2.dylib  ANGLE : NON copié par défaut (inutile sans GL, `--with-angle` pour le garder)
#   lib/libMoltenVK.dylib          MoltenVK : NON copié par défaut (Vulkan/Venus seulement, `--with-moltenvk`)
#
# Les install names et dépendances deviennent @rpath/@loader_path (install_name_tool), puis chaque fichier modifié est
# re-signé ad hoc (codesign --force -s -). Aucun entitlement n'est nécessaire : les originaux n'en ont pas (ils sont
# chargés dans fv-vmm, qui porte déjà ceux de l'hyperviseur, ou lancés comme processus fils sans droit particulier).
#
# Garanties : idempotent (le préfixe cible est reconstruit à neuf à chaque appel) ; REFUSE d'écrire dans le préfixe
# source, dans un ancien préfixe qemu-3d*, ou dans un dossier existant qui n'a pas été créé par ce script ; le préfixe cible ne
# contient aucun fichier dont le nom contient « qemu » ; `otool -L` ne renvoie que des chemins système (/usr/lib,
# /System) ou @rpath/@loader_path ; le préfixe source n'est jamais modifié (copie puis modification de la copie).
set -euo pipefail

SRC="${FV_3D_SOURCE:-${FV_3D_WORK:-$HOME/.ferrovisor/build-3d}/install}"
WITH_MVK=0
WITH_ANGLE=0
TARGET=""
usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }
while [ $# -gt 0 ]; do
    case "$1" in
        --source) SRC="$2"; shift 2;;
        --with-moltenvk) WITH_MVK=1; shift;;
        --with-angle) WITH_ANGLE=1; shift;;
        -h|--help) usage; exit 0;;
        -*) echo "option inconnue : $1" >&2; usage >&2; exit 2;;
        *) [ -z "$TARGET" ] || { echo "un seul préfixe cible" >&2; exit 2; }; TARGET="$1"; shift;;
    esac
done
[ -n "$TARGET" ] || { echo "préfixe cible manquant" >&2; usage >&2; exit 2; }

die() { echo "package-3d-stack : $*" >&2; exit 1; }
# chemin absolu normalisé, même si le dossier n'existe pas encore (remonte jusqu'au premier parent existant)
absolute() {
    local p="$1" tail=""
    [ "${p#/}" != "$p" ] || p="$PWD/$p"
    while [ ! -e "$p" ]; do tail="/$(basename "$p")$tail"; p="$(dirname "$p")"; done
    echo "$(cd "$p" && pwd -P)$tail"
}
SRC="$(absolute "$SRC")"
TARGET="$(absolute "$TARGET")"
MARK=".fv-3d-stack"

[ -f "$SRC/lib/libvirglrenderer.1.dylib" ] && [ -f "$SRC/libexec/virgl_render_server" ] \
    || die "préfixe source incomplet : $SRC (lib/libvirglrenderer.1.dylib ou libexec/virgl_render_server absent). Construisez-le avec scripts/build-3d-stack.sh."
case "$TARGET/" in "$SRC/"*) die "refus d'écrire dans le préfixe source ($SRC)";; esac
case "$SRC/" in "$TARGET/"*) die "le préfixe source ($SRC) est dans le préfixe cible";; esac
case "$TARGET" in */.ferrovisor/qemu-3d|*/.ferrovisor/qemu-3d-*|*/.ferrovisor/qemu-3d/*|*/.ferrovisor/qemu-3d-*/*) die "refus d'écrire dans un ancien préfixe qemu-3d* ($TARGET)";; esac
case "$TARGET" in "/"|"$HOME"|"$HOME/.ferrovisor") die "cible trop large : $TARGET";; esac
if [ -e "$TARGET" ]; then
    [ -d "$TARGET" ] || die "$TARGET existe et n'est pas un dossier"
    if [ -n "$(/bin/ls -A "$TARGET")" ] && [ ! -f "$TARGET/$MARK" ]; then
        die "$TARGET n'est pas vide et n'a pas été créé par package-3d-stack.sh (pas de $MARK) : refus de l'écraser"
    fi
fi
command -v install_name_tool >/dev/null && command -v codesign >/dev/null && command -v otool >/dev/null \
    || die "outils Xcode manquants (install_name_tool, codesign, otool)"

# Préparation dans un dossier voisin (même volume), puis remplacement du préfixe cible : idempotent, jamais à moitié fait.
STAGE="$TARGET.partiel.$$"
trap 'rm -rf "$STAGE"' EXIT
rm -rf "$STAGE"
mkdir -p "$STAGE/lib" "$STAGE/libexec"

copy() { # copy <relatif source> [relatif cible] : copie un fichier (déréférence les liens), le rend modifiable
    local rel="$1" to="${2:-$1}"
    [ -f "$SRC/$rel" ] || die "absent du préfixe source : $rel"
    cp -L "$SRC/$rel" "$STAGE/$to"
    chmod u+w "$STAGE/$to"
}
rpaths() { otool -l "$1" | awk '/LC_RPATH/{r=1} r&&/ path /{print $2; r=0}'; }

copy lib/libvirglrenderer.1.dylib
copy lib/libepoxy.0.dylib
copy lib/libdxmt-native.dylib
copy libexec/virgl_render_server
if [ $WITH_ANGLE = 1 ]; then copy lib/libEGL.dylib; copy lib/libGLESv2.dylib; fi
if [ $WITH_MVK = 1 ]; then
    MVK="${FV_MOLTENVK:-/opt/homebrew/lib/libMoltenVK.dylib}"
    [ -f "$MVK" ] || die "MoltenVK introuvable ($MVK) : brew install molten-vk, ou FV_MOLTENVK=…"
    cp -L "$MVK" "$STAGE/lib/libMoltenVK.dylib"; chmod u+w "$STAGE/lib/libMoltenVK.dylib"
fi

# Réécriture : chaque dépendance qui pointe vers un autre fichier du jeu devient @rpath/<nom> ; tout autre chemin non
# système est une erreur (on ne laisse rien d'absolu). RPATH : @loader_path (bibliothèques) ou @loader_path/../lib.
int() { install_name_tool "$@" 2> >(grep -v "invalidate the code signature" >&2 || true); }
fix() { # fix <fichier relatif> <rpath à poser>
    local f="$STAGE/$1" rp="$2" d base r
    local id; id="$(otool -D "$f" 2>/dev/null | tail -n +2 || true)"
    if [ -n "$id" ]; then int -id "@rpath/$(basename "$1")" "$f"; fi
    while read -r d; do
        [ -n "$d" ] || continue
        [ "$d" != "$id" ] || continue                          # install name d'origine (déjà réécrit)
        case "$d" in
            /usr/lib/*|/System/*|@rpath/*|@loader_path/*) ;;
            *) base="$(basename "$d")"
               [ -f "$STAGE/lib/$base" ] || die "$1 dépend de $d, absent du jeu copié"
               int -change "$d" "@rpath/$base" "$f";;
        esac
    done < <(otool -L "$f" | tail -n +2 | awk '{print $1}')
    # rpaths d'origine (absolus ou @executable_path) retirés, puis le nôtre
    for r in $(rpaths "$f"); do int -delete_rpath "$r" "$f"; done
    int -add_rpath "$rp" "$f"
}
fix lib/libvirglrenderer.1.dylib @loader_path
fix lib/libepoxy.0.dylib @loader_path
fix lib/libdxmt-native.dylib @loader_path
fix libexec/virgl_render_server @loader_path/../lib
[ $WITH_ANGLE = 1 ] && { fix lib/libEGL.dylib @loader_path; fix lib/libGLESv2.dylib @loader_path; }
[ $WITH_MVK = 1 ] && fix lib/libMoltenVK.dylib @loader_path

chmod 755 "$STAGE"/lib/*.dylib "$STAGE"/libexec/*
# Re-signature ad hoc (les modifications invalident la signature ; arm64 exige une signature valide)
for f in "$STAGE"/lib/*.dylib "$STAGE"/libexec/*; do codesign --force -s - "$f" 2>/dev/null || die "codesign a échoué : $f"; done

# Liens de compatibilité (noms sans version) : aucun, fv-vmm charge lib/libvirglrenderer.1.dylib par son nom complet.

# Contrôles sur le jeu préparé, avant de toucher à la cible
bad=0
if [ -n "$(find "$STAGE" -iname '*qemu*' | head -1)" ]; then echo "ECHEC : un fichier qemu est présent" >&2; bad=1; fi
for f in "$STAGE"/lib/*.dylib "$STAGE"/libexec/*; do
    while read -r d; do
        [ -n "$d" ] || continue
        case "$d" in
            /usr/lib/*|/System/*) ;;
            @rpath/*)
                rel="${d#@rpath/}"
                ok=0
                for rp in $(rpaths "$f"); do
                    dir="${rp/@loader_path/$(dirname "$f")}"
                    [ -e "$dir/$rel" ] && ok=1
                done
                [ $ok = 1 ] || { echo "ECHEC : $f : $d introuvable par ses rpaths" >&2; bad=1; };;
            *) echo "ECHEC : $f : dépendance non relocalisable : $d" >&2; bad=1;;
        esac
    done < <(otool -L "$f" | tail -n +2 | awk '{print $1}')
    for rp in $(rpaths "$f"); do
        case "$rp" in @loader_path|@loader_path/*) ;; *) echo "ECHEC : $f : rpath $rp" >&2; bad=1;; esac
    done
    codesign --verify "$f" 2>/dev/null || { echo "ECHEC : signature invalide : $f" >&2; bad=1; }
done
[ $bad = 0 ] || die "contrôles en échec : le préfixe cible n'a pas été touché"

# Manifeste (sans date, pour rester idempotent) : liste des fichiers et empreintes de la source.
{
    echo "Pile 3D Ferrovisor (scripts/package-3d-stack.sh) : relocalisable"
    echo "MoltenVK : $([ $WITH_MVK = 1 ] && echo inclus || echo absent '(Vulkan/Venus indisponible ; Direct3D 11 : sans effet)')"
    echo "ANGLE    : $([ $WITH_ANGLE = 1 ] && echo inclus || echo absent '(inutile sans moteur GL)')"
    (cd "$STAGE" && find lib libexec -type f | sort | while read -r f; do echo "$(shasum -a 256 "$f" | cut -c1-16)  $f"; done)
} > "$STAGE/MANIFEST.txt"
echo "stack" > "$STAGE/$MARK"

rm -rf "$TARGET"
mkdir -p "$(dirname "$TARGET")"
mv "$STAGE" "$TARGET"
trap - EXIT
echo "Pile 3D empaquetée : $TARGET ($(du -sh "$TARGET" | cut -f1))"
cat "$TARGET/MANIFEST.txt"
