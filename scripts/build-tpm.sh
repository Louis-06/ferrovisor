#!/usr/bin/env bash
# Construit swtpm (libtpms + OpenSSL statiques, sources épinglées) ; option --install.
# Depuis l'étape 19g, la logique est en Rust : ce script appelle simplement `cargo xtask tpm`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask tpm "$@"
