#!/usr/bin/env bash
# Compile l'agent invité Linux (binaire statique AArch64/musl) vers target/guest/fv-agent-linux.
# Aucune toolchain C : l'éditeur de liens `rust-lld` livré avec Rust suffit (réglages de la cible
# dans .cargo/config.toml). Prérequis : `rustup target add aarch64-unknown-linux-musl`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

TARGET="aarch64-unknown-linux-musl"
if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
    echo "Cible Rust $TARGET absente : installez-la avec « rustup target add $TARGET » (une seule fois)," >&2
    echo "puis relancez ce script. Aucun autre outil n'est nécessaire (éditeur de liens rust-lld de Rust)." >&2
    exit 1
fi

echo "==> Compilation de fv-agent-linux ($TARGET)"
cargo build --release -p fv-agent-linux --target "$TARGET"

BIN="target/$TARGET/release/fv-agent-linux"
[ -f "$BIN" ] || { echo "$BIN absent" >&2; exit 1; }

echo "==> Vérification : exécutable ELF AArch64 statique"
# En-tête ELF : classe 64 bits (octet 4 = 02), little-endian (octet 5 = 01), machine 0xB7 (octet 18).
HEAD="$(od -An -tx1 -N20 "$BIN" | tr -d ' \n')"
case "$HEAD" in
    7f454c46*) ;;
    *) echo "$BIN n'est pas un exécutable ELF" >&2; exit 1 ;;
esac
[ "${HEAD:8:4}" = "0201" ] || { echo "$BIN n'est pas un ELF 64 bits little-endian" >&2; exit 1; }
[ "${HEAD:36:4}" = "b700" ] || { echo "$BIN n'est pas pour AArch64" >&2; exit 1; }
# Statique : aucun segment d'interpréteur (PT_INTERP) dans l'exécutable.
if LC_ALL=C grep -qa "ld-musl\|/lib/ld-linux" "$BIN"; then
    echo "$BIN réclame un chargeur dynamique : il doit être statique" >&2
    exit 1
fi

mkdir -p target/guest
cp "$BIN" target/guest/fv-agent-linux
echo "Agent Linux prêt : $ROOT/target/guest/fv-agent-linux ($(wc -c < target/guest/fv-agent-linux | tr -d ' ') octets)"
echo "SHA-256 : $(shasum -a 256 target/guest/fv-agent-linux | cut -d' ' -f1)"
