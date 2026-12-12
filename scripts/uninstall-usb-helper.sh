#!/usr/bin/env bash
# Phase 9b : retire l'assistant USB privilégié (arrête le démon, rend les appareils à macOS,
# supprime ses fichiers). Le journal est conservé (--purge-logs pour le supprimer aussi).
#
#   sudo scripts/uninstall-usb-helper.sh [--purge-logs]
set -euo pipefail

LABEL="io.github.ferrovisor.usb-helper"
[ "$(id -u)" = 0 ] || { echo "uninstall-usb-helper : à lancer avec sudo" >&2; exit 1; }
PURGE=0
[ "${1:-}" = "--purge-logs" ] && PURGE=1

launchctl bootout "system/$LABEL" >/dev/null 2>&1 || true
rm -f "/Library/LaunchDaemons/$LABEL.plist" "/Library/PrivilegedHelperTools/$LABEL"
rm -rf /var/run/ferrovisor-usb
if [ "$PURGE" = 1 ]; then
    rm -f /Library/Logs/Ferrovisor/usb-helper.log /Library/Logs/Ferrovisor/usb-helper.log.1
    rmdir /Library/Logs/Ferrovisor 2>/dev/null || true
fi
echo "Assistant USB retiré. Les appareils capturés sont revenus à macOS."
