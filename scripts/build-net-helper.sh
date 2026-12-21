#!/usr/bin/env bash
# Construit l'assistant réseau privilégié et son installateur.
# Depuis l'étape 19d, la logique est en Rust : ce script appelle simplement `cargo xtask net-helper`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask net-helper "$@"
