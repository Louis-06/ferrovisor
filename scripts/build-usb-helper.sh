#!/usr/bin/env bash
# Phase 9b : construit l'assistant USB privilégié `fv-usb-helper` avec libusb et usbredir
# STATIQUES, compilées depuis les sources (aucun binaire précompilé tiers, aucune bibliothèque
# Homebrew chargée par le démon root : un dossier modifiable par l'utilisateur ne doit jamais
# fournir de code à un processus root).
#
#   scripts/build-usb-helper.sh            # construit target/release/fv-usb-helper
#
# Variables : FV_USBHELPER_WORK  sources et préfixe (défaut ~/Library/Caches/Ferrovisor/usb-helper)
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$PATH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${FV_USBHELPER_WORK:-$HOME/Library/Caches/Ferrovisor/usb-helper}"
PREFIX="$WORK/prefix"
LIBUSB_VERSION="1.0.30"
LIBUSB_SHA256="fea36f34f9156400209595e300840767ab1a385ede1dc7ee893015aea9c6dbaf"
USBREDIR_VERSION="0.15.0"
USBREDIR_SHA256="6dc2a380277688a068191245dac2ab7063a552999d8ac3ad8e841c10ff050961"

case "$WORK" in *" "*) echo "FV_USBHELPER_WORK ne doit pas contenir d'espace" >&2; exit 1;; esac
mkdir -p "$WORK" "$PREFIX"
cd "$WORK"
say() { echo; echo "==> $*"; }
fetch() { # fetch <url> <fichier> <sha256>
    [ -f "$2" ] || curl -fsSL -o "$2" "$1"
    [ "$(shasum -a 256 "$2" | cut -d' ' -f1)" = "$3" ] || { echo "empreinte inattendue pour $2" >&2; rm -f "$2"; exit 1; }
}

if [ ! -f "$PREFIX/lib/libusb-1.0.a" ]; then
    say "libusb $LIBUSB_VERSION (statique, depuis les sources)"
    fetch "https://github.com/libusb/libusb/releases/download/v$LIBUSB_VERSION/libusb-$LIBUSB_VERSION.tar.bz2" \
        "libusb-$LIBUSB_VERSION.tar.bz2" "$LIBUSB_SHA256"
    rm -rf "libusb-$LIBUSB_VERSION" && tar xf "libusb-$LIBUSB_VERSION.tar.bz2"
    (cd "libusb-$LIBUSB_VERSION" && ./configure --prefix="$PREFIX" --disable-shared --enable-static --disable-dependency-tracking >/dev/null \
        && make -j"$(sysctl -n hw.ncpu)" >/dev/null && make install >/dev/null)
fi

if [ ! -f "$PREFIX/lib/libusbredirhost.a" ]; then
    say "usbredir $USBREDIR_VERSION (SPICE, statique, depuis les sources)"
    fetch "https://www.spice-space.org/download/usbredir/usbredir-$USBREDIR_VERSION.tar.xz" \
        "usbredir-$USBREDIR_VERSION.tar.xz" "$USBREDIR_SHA256"
    rm -rf "usbredir-$USBREDIR_VERSION" && tar xf "usbredir-$USBREDIR_VERSION.tar.xz"
    (cd "usbredir-$USBREDIR_VERSION" \
        && PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig" meson setup build --prefix="$PREFIX" --buildtype=release \
            --default-library=static -Dtools=disabled -Dtests=disabled \
        && meson compile -C build && meson install -C build)
fi

say "fv-usb-helper (Rust)"
cd "$ROOT"
FV_USBHELPER_DEPS="$PREFIX" cargo build --release -p fv-usb-helper
BIN="$ROOT/target/release/fv-usb-helper"

say "Vérifications"
# Aucune bibliothèque hors du système : le démon root ne charge rien d'un dossier utilisateur.
bad="$(otool -L "$BIN" | tail -n +2 | awk '{print $1}' | grep -v '^/usr/lib/\|^/System/' || true)"
[ -z "$bad" ] || { echo "dépendances dynamiques inattendues :" >&2; echo "$bad" >&2; exit 1; }
"$BIN" --version
# Les bibliothèques sont bien liées (sinon `list` répondrait « construit sans libusb »).
nm "$BIN" 2>/dev/null | grep -q 'usbredirhost_open_full' || { echo "usbredir non lié" >&2; exit 1; }
echo "OK : $BIN"
