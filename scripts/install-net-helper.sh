#!/usr/bin/env bash
# Installe (ou met à jour) l'assistant réseau privilégié : appelle `fv-net-helper-setup`, le programme Rust qui fait tout
# (étape 19d). Gardé pour les habitudes prises ; l'app et `fvctl net-helper install-command` appellent le programme directement.
#
#   sudo scripts/install-net-helper.sh [--binary CHEMIN] [--client CHEMIN_DE_FV_NETD] [--uid N] [--no-sandbox]
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
HERE="$(cd "$(dirname "$0")" && pwd)"
for c in "$HERE/fv-net-helper-setup" "$HERE/../target/release/fv-net-helper-setup"; do
    if [ -x "$c" ]; then
        case " $* " in *" --uid "*) ;; *) set -- "$@" --uid "${SUDO_UID:?--uid N attendu}";; esac
        exec "$c" install "$@"
    fi
done
echo "install-net-helper : fv-net-helper-setup introuvable (cargo xtask net-helper)" >&2
exit 1
