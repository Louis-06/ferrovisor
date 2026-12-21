#!/usr/bin/env bash
# Construit et signe fv-vmm ; option --install (CARGO_PROFILE=debug|release).
# Depuis l'étape 19d, la logique est en Rust : ce script appelle simplement `cargo xtask vmm`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask vmm "$@"
