#!/usr/bin/env bash
# Phase 10 : construit le VMM natif `fv-vmm` et le signe (ad hoc) avec l'entitlement
# com.apple.security.hypervisor, requis par Hypervisor.framework. Aucun droit root, aucun kext.
#
#   scripts/build-vmm.sh [--install]
#       sans option : target/signed/fv-vmm (signé)
#       --install   : copie aussi dans ~/.ferrovisor/bin/fv-vmm (trouvé par le backend natif)
#
# Variables : CARGO_PROFILE  release (défaut) ou debug
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROFILE="${CARGO_PROFILE:-release}"
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$ROOT"

if [ "$PROFILE" = release ]; then cargo build --release -p fv-vmm; else cargo build -p fv-vmm; fi
mkdir -p target/signed
cp "target/$PROFILE/fv-vmm" target/signed/fv-vmm
codesign --force -s - --entitlements crates/fv-vmm/hypervisor.entitlements target/signed/fv-vmm
codesign --verify --strict target/signed/fv-vmm
codesign -d --entitlements - target/signed/fv-vmm 2>/dev/null | grep -q com.apple.security.hypervisor \
    || { echo "entitlement hyperviseur absent de la signature" >&2; exit 1; }
echo "OK : target/signed/fv-vmm (signé ad hoc, entitlement com.apple.security.hypervisor)"

if [ "${1:-}" = "--install" ]; then
    mkdir -p "$HOME/.ferrovisor/bin"
    cp target/signed/fv-vmm "$HOME/.ferrovisor/bin/fv-vmm"
    echo "installé : $HOME/.ferrovisor/bin/fv-vmm"
fi
