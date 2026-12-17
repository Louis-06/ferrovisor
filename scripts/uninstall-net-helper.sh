#!/usr/bin/env bash
# Étape 15e : retire l'assistant réseau privilégié (arrête le démon, ferme les ponts et interfaces
# hôte seul, supprime ses fichiers). Le journal est conservé (--purge-logs pour le supprimer aussi).
#
#   sudo scripts/uninstall-net-helper.sh [--purge-logs]
set -euo pipefail

LABEL="io.github.ferrovisor.net-helper"
[ "$(id -u)" = 0 ] || { echo "uninstall-net-helper : à lancer avec sudo" >&2; exit 1; }
PURGE=0
[ "${1:-}" = "--purge-logs" ] && PURGE=1

launchctl bootout "system/$LABEL" >/dev/null 2>&1 || true
rm -f "/Library/LaunchDaemons/$LABEL.plist" "/Library/PrivilegedHelperTools/$LABEL"
rm -rf /var/run/ferrovisor-net
if [ "$PURGE" = 1 ]; then
    rm -f /Library/Logs/Ferrovisor/net-helper.log /Library/Logs/Ferrovisor/net-helper.log.1
    rmdir /Library/Logs/Ferrovisor 2>/dev/null || true
fi
echo "Assistant réseau retiré. Les réseaux en pont ou hôte seul ne fonctionneront plus tant qu'il n'est pas réinstallé."
