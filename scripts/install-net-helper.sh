#!/usr/bin/env bash
# Étape 15e : installe (ou met à jour) l'assistant réseau privilégié `fv-net-helper`.
#
#   sudo scripts/install-net-helper.sh [--binary CHEMIN] [--uid N] [--no-sandbox]
#
# À lancer une seule fois avec sudo (ou par l'app : « Installer l'assistant réseau… »). Installe :
#   /Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper        le démon (root:wheel 755)
#   /Library/LaunchDaemons/io.github.ferrovisor.net-helper.plist          launchd (root:wheel 644)
#   /Library/Logs/Ferrovisor/net-helper.log                               journal (créé par le démon)
# Le démon n'accepte que l'utilisateur donné par --uid (par défaut celui qui a lancé sudo).
# --no-sandbox : démon SANS bac à sable (diagnostic seulement ; relancer sans l'option pour le rétablir).
# Désinstallation : sudo scripts/uninstall-net-helper.sh. Modèle de menace : docs/phase-15e.md.
set -euo pipefail
# Exécuté par root : seuls les outils du système, jamais ceux d'un PATH hérité.
export PATH=/usr/bin:/bin:/usr/sbin:/sbin

LABEL="io.github.ferrovisor.net-helper"
BIN_DST="/Library/PrivilegedHelperTools/$LABEL"
PLIST_DST="/Library/LaunchDaemons/$LABEL.plist"
LOG_DIR="/Library/Logs/Ferrovisor"
SOCK="/var/run/ferrovisor-net/net-helper.sock"
HERE="$(cd "$(dirname "$0")" && pwd)"

die() { echo "install-net-helper : $*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "à lancer avec les droits administrateur : sudo $0 $*"

SRC=""
TARGET_UID="${SUDO_UID:-}"
NO_SANDBOX=""
while [ $# -gt 0 ]; do
    case "$1" in
        --binary) SRC="${2:-}"; shift 2;;
        --uid) TARGET_UID="${2:-}"; shift 2;;
        --no-sandbox) NO_SANDBOX="        <string>--no-sandbox</string>"; shift;;
        *) die "option inconnue : $1";;
    esac
done
# Binaire : option, sinon à côté du script (app), sinon construction du dépôt.
if [ -z "$SRC" ]; then
    for c in "$HERE/fv-net-helper" "$HERE/../target/release/fv-net-helper"; do
        [ -f "$c" ] && { SRC="$c"; break; }
    done
fi
[ -n "$SRC" ] && [ -f "$SRC" ] || die "binaire introuvable : lancer scripts/build-net-helper.sh d'abord (ou --binary)"
case "$TARGET_UID" in ''|*[!0-9]*) die "uid de l'utilisateur autorisé inconnu : --uid N";; esac
[ "$TARGET_UID" -gt 0 ] || die "l'utilisateur autorisé ne peut pas être root"
dscl . -search /Users UniqueID "$TARGET_UID" 2>/dev/null | grep -q . || die "aucun utilisateur d'uid $TARGET_UID"

# 1. Copie dans un dossier réservé à root, puis vérifications SUR LA COPIE (le fichier source peut
#    être modifié par l'utilisateur : on ne contrôle et n'installe que ce que root a copié).
STAGE="$(mktemp -d /var/root/.fv-net-helper.XXXXXX)"
trap 'rm -rf "$STAGE"' EXIT
cp "$SRC" "$STAGE/helper"
chmod 755 "$STAGE/helper"
file -b "$STAGE/helper" | grep -q 'Mach-O.*arm64' || die "$SRC n'est pas un exécutable arm64"
bad="$(otool -L "$STAGE/helper" | tail -n +2 | awk '{print $1}' | grep -v '^/usr/lib/\|^/System/' || true)"
[ -z "$bad" ] || die "dépendances dynamiques refusées (le démon root ne charge rien hors du système) : $bad"
NEW_VERSION="$("$STAGE/helper" --version)" || die "le binaire ne répond pas à --version"
case "$NEW_VERSION" in [0-9]*.[0-9]*.[0-9]*) ;; *) die "version illisible : $NEW_VERSION";; esac
nm "$STAGE/helper" 2>/dev/null | grep -q _vmnet_start_interface || die "binaire sans appel à vmnet (scripts/build-net-helper.sh)"
codesign --force -s - "$STAGE/helper" >/dev/null 2>&1 || true

OLD_VERSION=""
[ -x "$BIN_DST" ] && OLD_VERSION="$("$BIN_DST" --version 2>/dev/null || true)"

# 2. Arrêt de l'ancienne version (ferme les interfaces ouvertes ; fv-netd les rouvre seul).
launchctl bootout "system/$LABEL" >/dev/null 2>&1 || true

# 3. Fichiers (propriétaire root, jamais modifiables par l'utilisateur).
install -d -o root -g wheel -m 755 /Library/PrivilegedHelperTools "$LOG_DIR"
[ -f "$LOG_DIR/net-helper.log" ] && chmod 644 "$LOG_DIR/net-helper.log" || true
[ -f "$LOG_DIR/net-helper.log.1" ] && chmod 644 "$LOG_DIR/net-helper.log.1" || true
install -o root -g wheel -m 755 "$STAGE/helper" "$BIN_DST"
cat > "$STAGE/plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>$LABEL</string>
    <key>ProgramArguments</key>
    <array>
        <string>$BIN_DST</string>
        <string>--uid</string>
        <string>$TARGET_UID</string>
${NO_SANDBOX:+$NO_SANDBOX
}    </array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>ThrottleInterval</key><integer>10</integer>
    <key>ProcessType</key><string>Interactive</string>
    <key>StandardOutPath</key><string>/dev/null</string>
    <key>StandardErrorPath</key><string>/dev/null</string>
</dict>
</plist>
PLIST
plutil -lint "$STAGE/plist" >/dev/null || die "plist invalide"
install -o root -g wheel -m 644 "$STAGE/plist" "$PLIST_DST"

# 4. Démarrage.
launchctl bootstrap system "$PLIST_DST" || die "launchctl bootstrap a échoué"
launchctl kickstart -k "system/$LABEL" >/dev/null 2>&1 || true
for _ in $(seq 1 50); do [ -S "$SOCK" ] && break; sleep 0.1; done
[ -S "$SOCK" ] || die "le démon n'a pas créé son socket ($SOCK) : voir $LOG_DIR/net-helper.log"

# 5. Vérification de bout en bout, SOUS L'UTILISATEUR (root est refusé comme client) : le démon
#    doit répondre à `hello` avec la bonne version.
sleep 0.3
if ! SELF="$(sudo -u "#$TARGET_UID" "$BIN_DST" --selftest 2>&1)"; then
    die "le démon ne répond pas correctement : $SELF (voir $LOG_DIR/net-helper.log)"
fi

if [ -n "$OLD_VERSION" ] && [ "$OLD_VERSION" != "$NEW_VERSION" ]; then
    echo "Assistant réseau mis à jour : $OLD_VERSION -> $NEW_VERSION (utilisateur autorisé : uid $TARGET_UID)."
else
    echo "Assistant réseau installé : version $NEW_VERSION (utilisateur autorisé : uid $TARGET_UID)."
fi
echo "$SELF"
[ -z "$NO_SANDBOX" ] || echo "ATTENTION : démon lancé SANS bac à sable (--no-sandbox, diagnostic) ; relancer sans l'option pour le rétablir."
echo "Journal : $LOG_DIR/net-helper.log ; état : fvctl net-helper status ; retrait : sudo scripts/uninstall-net-helper.sh"
