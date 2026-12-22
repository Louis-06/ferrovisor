#!/usr/bin/env bash
# Construit fv-tpmd (TPM en Rust, libtpms + OpenSSL statiques, sources épinglées) ; options --install, --with-swtpm.
# Depuis l'étape 19g (et 19l pour fv-tpmd), la logique est en Rust : ce script appelle simplement `cargo xtask tpm`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask tpm "$@"
