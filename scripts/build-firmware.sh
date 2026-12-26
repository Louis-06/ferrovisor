#!/usr/bin/env bash
# Phase 8 : firmware UEFI Ferrovisor (EDK2 ArmVirtQemu AArch64, Secure Boot compilé).
#
#   scripts/build-firmware.sh [étape...]
#       étapes : deps fetch basetools build install verify    (défaut : toutes)
#
# Construit depuis les SOURCES officielles (tianocore/edk2, tag stable figé + sous-modules) :
#   <préfixe>/ferrovisor-aarch64-code.fd   firmware (64 Mio, lecture seule, Secure Boot + TPM2)
#   <préfixe>/ferrovisor-aarch64-vars.fd   modèle de variables UEFI vierges (64 Mio, mode « setup »)
#   <préfixe>/manifest.json                versions, options, empreintes SHA-256
#
# Variables : FV_FW_WORK    sources et compilation (défaut /tmp/ferrovisor-fw ; SANS espace, et sans
#                           dossier personnel : EDK2 inscrit ce chemin dans le firmware)
#             FV_FW_PREFIX  préfixe d'installation (défaut ~/.ferrovisor/firmware)
#             FV_FW_TARGET  RELEASE (défaut) ou DEBUG
#             FV_FW_FLAVOR  secure (défaut) ou shell : variante de test du VMM natif (phase 10),
#                           SANS Secure Boot, avec le shell UEFI dans le firmware (EDK2 l'exclut
#                           quand SECURE_BOOT_ENABLE=TRUE). Utiliser alors un FV_FW_PREFIX et un
#                           FV_FW_WORK distincts (ex. copie `cp -cR` de edk2) : ne jamais écraser
#                           le firmware des VM.
#
# Reproductibilité : tag et commit EDK2 figés ci-dessous (le commit du tag est vérifié), sous-modules
# aux révisions du tag, chaîne GCC avec aarch64-elf-gcc (Homebrew core), SOURCE_DATE_EPOCH = date du
# commit, options de construction listées dans le manifeste. Aucun binaire précompilé tiers n'est
# utilisé (les compilateurs viennent de Homebrew core).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${FV_FW_WORK:-/tmp/ferrovisor-fw}"
PREFIX="${FV_FW_PREFIX:-$HOME/.ferrovisor/firmware}"
TARGET="${FV_FW_TARGET:-RELEASE}"
BREW="${HOMEBREW_PREFIX:-/opt/homebrew}"
JOBS="$(sysctl -n hw.ncpu)"

EDK2_URL="https://github.com/tianocore/edk2.git"
EDK2_TAG="edk2-stable202611"
EDK2_REV="556dcfb466e9f05affeaff881d738807f8156d3c"   # commit du tag (vérifié)
# Correctifs amont postérieurs au tag (commits officiels tianocore/edk2, récupérés par leur hash :
# le contenu est donc vérifié par git). 18200168f3 : « ArmVirtPkg/PlatformPeiLib: Map the TPM MMIO
# region » (27 nov. 2026) : sans lui, edk2-stable202611 (et 202608) plante au premier accès au
# TPM avec TPM2_ENABLE (défaut de traduction à 0xc000000 : le refactoring 158c1b614b a cessé de
# mapper la fenêtre des périphériques de la carte « virt »). À retirer à la prochaine étiquette.
EDK2_FIXES=(18200168f3a8ae07c5cbc446e2353073551698b5)
# Options de construction (ArmVirtQemu = machine « virt » de QEMU) :
#   SECURE_BOOT_ENABLE : variables authentifiées (PK/KEK/db/dbx), vérification des images
#   TPM2_ENABLE/TPM2_CONFIG_ENABLE : mesures TPM 2.0 (tpm-tis-device), PCR 7 = état du Secure Boot
BUILD_FLAGS=(-D SECURE_BOOT_ENABLE=TRUE -D TPM2_ENABLE=TRUE -D TPM2_CONFIG_ENABLE=TRUE
             -D NETWORK_TLS_ENABLE=FALSE -D NETWORK_HTTP_BOOT_ENABLE=FALSE)
FLAVOR="${FV_FW_FLAVOR:-secure}"
case "$FLAVOR" in
    secure) ;;
    shell) BUILD_FLAGS=(-D SECURE_BOOT_ENABLE=FALSE -D BUILD_SHELL=TRUE -D TPM2_ENABLE=TRUE -D TPM2_CONFIG_ENABLE=TRUE
                        -D NETWORK_TLS_ENABLE=FALSE -D NETWORK_HTTP_BOOT_ENABLE=FALSE) ;;
    *) echo "FV_FW_FLAVOR : secure ou shell" >&2; exit 1 ;;
esac
SB_JSON=true; [ "$FLAVOR" = shell ] && SB_JSON=false
DSC="ArmVirtPkg/ArmVirtQemu.dsc"

case "$WORK$PREFIX" in *" "*) echo "FV_FW_WORK et FV_FW_PREFIX ne doivent pas contenir d'espace (EDK2)" >&2; exit 1;; esac
mkdir -p "$WORK" "$PREFIX"
# Le dossier de travail par défaut est dans /tmp, commun à tous les comptes du Mac : un autre compte
# pourrait l'avoir créé d'avance pour y glisser ses propres sources.
[ ! -L "$WORK" ] && [ -O "$WORK" ] || { echo "$WORK est un lien ou appartient à un autre compte : refusé (choisir un autre FV_FW_WORK)" >&2; exit 1; }
chmod 700 "$WORK"
cd "$WORK"

STAGES=("$@"); [ ${#STAGES[@]} -gt 0 ] || STAGES=(deps fetch basetools build install verify)
want() { local s; for s in "${STAGES[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
say() { echo; echo "==> $*"; }

export PATH="$BREW/bin:$PATH"
export PYTHON_COMMAND="${FV_FW_PYTHON:-$BREW/bin/python3}"
export GCC_AARCH64_PREFIX="aarch64-elf-"
SRC="$WORK/edk2"

if want deps; then
    say "Prérequis"
    for t in git make "${GCC_AARCH64_PREFIX}gcc" "${GCC_AARCH64_PREFIX}objcopy" "${GCC_AARCH64_PREFIX}ld" iasl clang python3; do
        command -v "$t" >/dev/null || { echo "outil manquant : $t (brew install aarch64-elf-gcc acpica)" >&2; exit 1; }
    done
fi

if want fetch; then
    say "Sources EDK2 $EDK2_TAG"
    if [ ! -d "$SRC/.git" ]; then
        git clone -q --depth 1 --branch "$EDK2_TAG" --recurse-submodules --shallow-submodules -j8 "$EDK2_URL" "$SRC"
    fi
    [ "$(git -C "$SRC" rev-parse "$EDK2_TAG^{commit}")" = "$EDK2_REV" ] || { echo "le commit de $EDK2_TAG ne correspond pas à $EDK2_REV" >&2; exit 1; }
    git -C "$SRC" submodule update -q --init --recursive --depth 1 -j8
    for fix in "${EDK2_FIXES[@]}"; do
        # Déjà présent : ancêtre direct, ou picoré lors d'une construction précédente (`-x` laisse
        # « cherry picked from commit <hash> » dans le message ; le hash du picorage diffère).
        if ! git -C "$SRC" merge-base --is-ancestor "$fix" HEAD 2>/dev/null &&
           ! git -C "$SRC" log -n 20 --format=%B HEAD | grep -q "cherry picked from commit $fix"; then
            git -C "$SRC" fetch -q --depth 2 origin "$fix"
            git -C "$SRC" -c user.name=ferrovisor -c user.email=ferrovisor@localhost -c commit.gpgsign=false cherry-pick -x "$fix" >/dev/null
            echo "correctif amont appliqué : $fix"
        fi
    done
fi

edk2_env() {
    export WORKSPACE="$SRC" PACKAGES_PATH="$SRC" EDK_TOOLS_PATH="$SRC/BaseTools"
    export SOURCE_DATE_EPOCH="$(git -C "$SRC" log -1 --format=%ct)"
    # edksetup.sh n'aime pas `set -u`
    set +u; cd "$SRC"; # shellcheck disable=SC1091
    . ./edksetup.sh >/dev/null; set -u
}

if want basetools; then
    say "BaseTools (outils hôte de EDK2)"
    edk2_env
    # clang Apple récent : certains avertissements de BaseTools deviennent des erreurs
    # En parallèle, VfrCompile échoue de temps en temps sans raison : on termine alors tâche par tâche.
    make -C BaseTools -j"$JOBS" CC=clang CXX=clang++ BUILD_OPTFLAGS="-Wno-error" 2>&1 | tail -5 ||
        make -C BaseTools CC=clang CXX=clang++ BUILD_OPTFLAGS="-Wno-error" 2>&1 | tail -40
fi

# Pile AHCI/ATAPI (phase 12) : l'invité Windows PE ne monte l'image ISO d'installation (UDF) que
# sur un vrai lecteur de CD-ROM ; le moteur natif en émule un en AHCI (`dev/ahci.rs`), que le
# firmware doit savoir lire (El Torito, « Press any key to boot from CD »). Pilote EDK2 d'origine,
# ajouté aux composants de la plateforme (ScsiBusDxe et ScsiDiskDxe y sont déjà). Idempotent.
apply_local_edk2_changes() {
    local dsc="$SRC/ArmVirtPkg/ArmVirtQemu.dsc" fdf="$SRC/ArmVirtPkg/ArmVirtQemuFvMain.fdf.inc"
    local nvme_dsc="  MdeModulePkg/Bus/Pci/NvmExpressDxe/NvmExpressDxe.inf"
    local nvme_fdf="  INF MdeModulePkg/Bus/Pci/NvmExpressDxe/NvmExpressDxe.inf"
    if ! grep -q "AtaAtapiPassThru" "$dsc"; then
        python3 - "$dsc" "$nvme_dsc" "  MdeModulePkg/Bus/Pci/SataControllerDxe/SataControllerDxe.inf\n  MdeModulePkg/Bus/Ata/AtaAtapiPassThru/AtaAtapiPassThru.inf" <<'PY'
import sys
p, anchor, add = sys.argv[1:4]
s = open(p, newline="").read()
nl = "\r\n" if "\r\n" in s else "\n"
assert s.count(anchor) == 1, p
open(p, "w", newline="").write(s.replace(anchor, anchor + nl + add.replace("\\n", nl)))
PY
        python3 - "$fdf" "$nvme_fdf" "  INF MdeModulePkg/Bus/Pci/SataControllerDxe/SataControllerDxe.inf\n  INF MdeModulePkg/Bus/Ata/AtaAtapiPassThru/AtaAtapiPassThru.inf" <<'PY'
import sys
p, anchor, add = sys.argv[1:4]
s = open(p, newline="").read()
nl = "\r\n" if "\r\n" in s else "\n"
assert s.count(anchor) == 1, p
open(p, "w", newline="").write(s.replace(anchor, anchor + nl + add.replace("\\n", nl)))
PY
        echo "pile AHCI/ATAPI ajoutée au DSC et au FDF"
    fi
}

if want build; then
    apply_local_edk2_changes
    say "Firmware ArmVirtQemu AARCH64 ($TARGET, GCC, ${BUILD_FLAGS[*]})"
    edk2_env
    build -a AARCH64 -t GCC -b "$TARGET" -p "$DSC" -n "$JOBS" "${BUILD_FLAGS[@]}" 2>&1 | tail -40
fi

OUT="$SRC/Build/ArmVirtQemu-AArch64/${TARGET}_GCC/FV"

if want install; then
    say "Installation dans $PREFIX"
    [ -f "$OUT/QEMU_EFI.fd" ] && [ -f "$OUT/QEMU_VARS.fd" ] || { echo "sortie de compilation absente : $OUT" >&2; exit 1; }
    # QEMU « virt » : deux banques pflash de 64 Mio, les images doivent faire cette taille
    cp "$OUT/QEMU_EFI.fd"  "$PREFIX/ferrovisor-aarch64-code.fd"
    cp "$OUT/QEMU_VARS.fd" "$PREFIX/ferrovisor-aarch64-vars.fd"
    truncate -s 64M "$PREFIX/ferrovisor-aarch64-code.fd" "$PREFIX/ferrovisor-aarch64-vars.fd"
    chmod 0644 "$PREFIX"/ferrovisor-aarch64-*.fd
    code_sha="$(shasum -a 256 "$PREFIX/ferrovisor-aarch64-code.fd" | cut -d' ' -f1)"
    vars_sha="$(shasum -a 256 "$PREFIX/ferrovisor-aarch64-vars.fd" | cut -d' ' -f1)"
    cat > "$PREFIX/manifest.json" <<EOF
{
  "edk2_tag": "$EDK2_TAG",
  "edk2_commit": "$EDK2_REV",
  "upstream_fixes": "${EDK2_FIXES[*]}",
  "platform": "$DSC",
  "target": "$TARGET",
  "toolchain": "GCC ($(${GCC_AARCH64_PREFIX}gcc -dumpfullversion))",
  "flags": "${BUILD_FLAGS[*]}",
  "secure_boot": $SB_JSON,
  "cdrom_ahci": true,
  "flavor": "$FLAVOR",
  "code_sha256": "$code_sha",
  "vars_sha256": "$vars_sha"
}
EOF
    echo "code : $code_sha"; echo "vars : $vars_sha"
fi

if want verify; then
    say "Vérification"
    [ "$(stat -f %z "$PREFIX/ferrovisor-aarch64-code.fd")" = 67108864 ] || { echo "code.fd : taille inattendue" >&2; exit 1; }
    [ "$(stat -f %z "$PREFIX/ferrovisor-aarch64-vars.fd")" = 67108864 ] || { echo "vars.fd : taille inattendue" >&2; exit 1; }
    # Secure Boot compilé <=> magasin de variables au format « authentifié » (EFI_AUTHENTICATED_VARIABLE_GUID)
    if head -c 4096 "$PREFIX/ferrovisor-aarch64-vars.fd" | xxd -p | tr -d '\n' | grep -q "782cf3aa7b949a43a1802e144ec37792"; then
        # Le format du magasin est authentifié même sans SECURE_BOOT_ENABLE : seule la variante
        # `secure` en tire la preuve que Secure Boot est compilé.
        echo "magasin de variables authentifié (format par défaut d'EDK2)"
    else
        [ "$FLAVOR" = shell ] || { echo "Secure Boot absent du firmware (magasin de variables non authentifié)" >&2; exit 1; }
        echo "variante shell : sans Secure Boot (magasin de variables non authentifié)"
    fi
    echo "OK : $(cat "$PREFIX/manifest.json" | tr -d '\n ')" | cut -c1-200
fi
