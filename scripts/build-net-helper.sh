#!/usr/bin/env bash
# Étape 15e : construit l'assistant réseau privilégié `fv-net-helper` (vmnet, BPF) depuis les
# sources du dépôt : aucune bibliothèque tierce, aucun téléchargement. Seuls le compilateur C de
# Xcode (shim vmnet) et les frameworks du système sont utilisés.
#
#   scripts/build-net-helper.sh            # construit target/release/fv-net-helper (signature ad hoc)
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$PATH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "==> fv-net-helper (Rust + shim C vmnet)"
cargo build --release -p fv-net-helper
BIN="$ROOT/target/release/fv-net-helper"

echo "==> Vérifications"
# Aucune bibliothèque hors du système : le démon root ne charge rien d'un dossier utilisateur.
bad="$(otool -L "$BIN" | tail -n +2 | awk '{print $1}' | grep -v '^/usr/lib/\|^/System/' || true)"
[ -z "$bad" ] || { echo "dépendances dynamiques inattendues :" >&2; echo "$bad" >&2; exit 1; }
file -b "$BIN" | grep -q 'Mach-O.*arm64' || { echo "pas un exécutable arm64" >&2; exit 1; }
nm "$BIN" 2>/dev/null | grep -q 'fvv_open' || { echo "shim vmnet non lié" >&2; exit 1; }
otool -L "$BIN" | grep -q 'vmnet.framework' || { echo "vmnet.framework non lié" >&2; exit 1; }

echo "==> Signature ad hoc"
codesign --force -s - "$BIN"
codesign --verify --strict "$BIN"
"$BIN" --version
echo "OK : $BIN"
echo "Installation (à lancer vous-même) : fvctl net-helper install-command"
