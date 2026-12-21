#!/usr/bin/env bash
# Construit build/Ferrovisor.app (FV_APP_OUT : autre sortie, FV_APP_3D : pile 3D).
# Depuis l'étape 19d, la logique est en Rust : ce script appelle simplement `cargo xtask app`.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cd "$(dirname "$0")/.."
exec cargo xtask app "$@"
