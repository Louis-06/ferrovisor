#!/usr/bin/env bash
# Compile l'agent invité Windows ARM64 (FV_LLVM_MINGW : racine de llvm-mingw).
# Depuis l'étape 19d, la logique est en Rust : ce script appelle simplement `cargo xtask guest-win`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask guest-win "$@"
