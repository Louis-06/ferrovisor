#!/usr/bin/env bash
# Compile l'agent invité Linux (statique AArch64/musl).
# Depuis l'étape 19d, la logique est en Rust : ce script appelle simplement `cargo xtask guest-linux`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask guest-linux "$@"
