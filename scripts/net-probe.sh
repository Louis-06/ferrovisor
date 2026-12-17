#!/bin/bash
# Étape 15e : compile la sonde de faisabilité réseau (vmnet en root, BPF).
#
#   scripts/net-probe.sh            compile dans build/net-probe (signature ad hoc, SANS entitlement)
#   sudo build/net-probe [enX …]    à lancer par l'utilisateur ; rapport dans
#                                   ~/Library/Caches/Ferrovisor/net-probe.txt
#
# La sonde ne modifie aucun réglage du Mac (voir tools/net-probe/main.swift).
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p build
xcrun swiftc -O -o build/net-probe tools/net-probe/main.swift -framework vmnet
codesign --force --sign - build/net-probe
echo "Sonde prête : build/net-probe"
echo "À lancer :   sudo $(pwd)/build/net-probe"
