#!/usr/bin/env bash
# Construit build/Ferrovisor.app (Rust + UniFFI + SwiftPM, signature ad-hoc).
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

GEN="$(mktemp -d)"
trap 'rm -rf "$GEN"' EXIT

echo "==> Agent invité Windows"
"$ROOT/scripts/build-guest.sh"

echo "==> Agent invité Linux (aarch64-unknown-linux-musl)"
"$ROOT/scripts/build-guest-linux.sh"

echo "==> Compilation du cœur Rust"
cargo build --release -p fv-ffi -p uniffi-bindgen -p fv-agent-relay -p fv-net -p fv-net-helper

echo "==> Génération des bindings Swift"
target/release/uniffi-bindgen generate \
    --library target/release/libfv_ffi.a --language swift --out-dir "$GEN"

INCLUDE="app/Sources/FerrovisorFFI/include"
KIT_GEN="app/Sources/FerrovisorKit/Generated"
rm -rf "$INCLUDE" "$KIT_GEN"
mkdir -p "$INCLUDE" "$KIT_GEN"
cp "$GEN"/*.h "$INCLUDE/"
cp "$GEN"/*.modulemap "$INCLUDE/module.modulemap"
# ABI C manuelle (accès aux pixels de l'écran), versionnée à côté du code Rust.
cp crates/fv-ffi/include/fv_display.h "$INCLUDE/"
sed -i '' 's|^\([[:space:]]*\)header "fv_ffiFFI.h"|&\n\1header "fv_display.h"|' "$INCLUDE/module.modulemap"
grep -q fv_display.h "$INCLUDE/module.modulemap" || { echo "modulemap : fv_display.h non ajouté" >&2; exit 1; }
cp "$GEN"/*.swift "$KIT_GEN/"

echo "==> Compilation Swift"
swift build -c release --package-path app

echo "==> Assemblage de l'application"
# FV_APP_OUT : autre emplacement de sortie (ne touche pas à une app en cours d'exécution).
APP="${FV_APP_OUT:-build/Ferrovisor.app}"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Helpers"
cp "$(swift build -c release --package-path app --show-bin-path)/Ferrovisor" "$APP/Contents/MacOS/Ferrovisor"
# Relais du canal de l'agent (lancé détaché avec chaque VM Windows ; trouvé à côté de l'exécutable).
cp target/release/fv-agent-relay "$APP/Contents/MacOS/fv-agent-relay"
# Démon réseau (étape 15a) : lancé à la demande par le cœur, trouvé à côté de l'exécutable.
cp target/release/fv-netd "$APP/Contents/MacOS/fv-netd"
# Relais du Dock de la Cohérence (phase 6b) : exécutable commun copié dans chaque bundle relais
# généré à l'exécution (~/Library/Application Support/Ferrovisor/AppProxies).
cp "$(swift build -c release --package-path app --show-bin-path)/FerrovisorAppProxy" "$APP/Contents/Helpers/FerrovisorAppProxy"
cp target/guest/fv-agent.exe "$APP/Contents/Resources/fv-agent.exe"
# Agent Linux (étape 16c) : installé dans les VM Linux par cloud-init et par le média FVTOOLS-LINUX.
cp target/guest/fv-agent-linux "$APP/Contents/Resources/fv-agent-linux"
# Paquet du pilote 3D (phase 7a, sans les .pdb) : installé dans Windows par l'agent.
if [ -d target/guest/viogpu3d-arm64 ]; then
  mkdir -p "$APP/Contents/Resources/viogpu3d-arm64"
  for f in target/guest/viogpu3d-arm64/*; do
    case "$f" in *.pdb) ;; *) cp "$f" "$APP/Contents/Resources/viogpu3d-arm64/" ;; esac
  done
else
  echo "avertissement : target/guest/viogpu3d-arm64 absent, l'app n'embarquera pas le pilote 3D" >&2
fi
# Assistant USB privilégié (phase 9b) : binaire (scripts/build-usb-helper.sh) et scripts d'installation,
# embarqués pour le bouton « Installer l'assistant USB… ». Facultatif : sans binaire, l'app s'en passe.
if [ -x target/release/fv-usb-helper ] && nm target/release/fv-usb-helper 2>/dev/null | grep -q usbredirhost_open_full; then
  mkdir -p "$APP/Contents/Resources/usb-helper"
  cp target/release/fv-usb-helper "$APP/Contents/Resources/usb-helper/fv-usb-helper"
  cp scripts/install-usb-helper.sh scripts/uninstall-usb-helper.sh "$APP/Contents/Resources/usb-helper/"
else
  echo "avertissement : assistant USB non construit (scripts/build-usb-helper.sh), l'app ne pourra pas l'installer" >&2
fi
# Assistant réseau privilégié (étape 15e) : binaire (signé ad hoc) et scripts d'installation,
# embarqués pour le bouton « Installer l'assistant réseau… » (demande de mot de passe de macOS).
if [ -x target/release/fv-net-helper ] && nm target/release/fv-net-helper 2>/dev/null | grep -q fvv_open; then
  mkdir -p "$APP/Contents/Resources/net-helper"
  cp target/release/fv-net-helper "$APP/Contents/Resources/net-helper/fv-net-helper"
  cp scripts/install-net-helper.sh scripts/uninstall-net-helper.sh "$APP/Contents/Resources/net-helper/"
  codesign --force -s - "$APP/Contents/Resources/net-helper/fv-net-helper"
else
  echo "avertissement : assistant réseau non construit (scripts/build-net-helper.sh), l'app ne pourra pas l'installer" >&2
fi
cp app/Resources/Info.plist "$APP/Contents/Info.plist"

echo "==> Signature ad-hoc"
codesign --force --options runtime -s - "$APP/Contents/MacOS/fv-agent-relay"
codesign --force --options runtime -s - "$APP/Contents/MacOS/fv-netd"
codesign --force --options runtime -s - "$APP/Contents/Helpers/FerrovisorAppProxy"
codesign --force --options runtime --entitlements app/Ferrovisor.entitlements -s - "$APP"

codesign --verify --deep --strict "$APP"
[ -x "$APP/Contents/MacOS/fv-netd" ] || { echo "fv-netd absent de l'application" >&2; exit 1; }
[ -x "$APP/Contents/Helpers/FerrovisorAppProxy" ] || { echo "relais du Dock absent de l'application" >&2; exit 1; }
echo "Application prête : $(cd "$(dirname "$APP")" && pwd)/$(basename "$APP")"
