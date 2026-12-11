# Phase 8 — Secure Boot maison

## 1. Spécification

Objectif : un firmware EDK2 (ArmVirtQemu AArch64) construit par Ferrovisor avec Secure Boot, des clés
gérées par Ferrovisor, enrôlées automatiquement dans les variables UEFI (`efi-vars.fd`) de chaque
nouvelle VM, et une migration explicite pour les VM existantes.

- **Firmware** : `scripts/build-firmware.sh` (étapes `deps fetch basetools build install verify`),
  préfixe `~/.ferrovisor/firmware` (`ferrovisor-aarch64-code.fd`, `ferrovisor-aarch64-vars.fd`,
  `manifest.json`). Sources officielles `tianocore/edk2`, tag `edk2-stable202611`
  (commit `556dcfb466e9f05affeaff881d738807f8156d3c`), sous-modules inclus.
  Options : `SECURE_BOOT_ENABLE=TRUE TPM2_ENABLE=TRUE TPM2_CONFIG_ENABLE=TRUE`, réseau TLS/HTTP boot coupé.
  Toolchain `-t GCC` avec `aarch64-elf-gcc` (Homebrew) ; GCC5 n'existe plus dans cet EDK2.
- **Choix du firmware** : par VM (`config.json` : `firmware = { ferrovisor, secure_boot }`).
  Le backend prend le firmware Ferrovisor si la VM le demande, sinon celui de Homebrew (comportement
  d'avant). Si le firmware Ferrovisor est absent, erreur claire (`scripts/build-firmware.sh` ou
  `fvctl firmware <vm> secure-boot off`).
- **Clés** (`~/Library/Application Support/Ferrovisor/keys`, dossier 0700, clés privées 0600, jamais
  dans le dépôt) : `pk`, `kek`, `driver-signing` (RSA 2048, SHA-256, 10 ans), générées localement
  par installation (`fvctl keys init`), jamais écrasées.
- **Enrôlement** : PK = PK Ferrovisor ; KEK = KEK Ferrovisor + Microsoft KEK CA 2011 + KEK 2K CA 2023 ;
  db = Windows Production PCA 2011, Windows UEFI CA 2023, Microsoft UEFI CA 2011 et 2023, Option ROM
  CA 2023, et « Ferrovisor Driver Signing » ; dbx = liste de révocation Microsoft (voir 3.3).
- **Nouvelles VM** : `fvctl create` (option `--secure-boot auto|on|off`, défaut `auto` : actif si le
  firmware est construit) ; l'app crée avec `auto`. **VM existantes** : jamais modifiées toutes seules ;
  commande explicite `fvctl firmware <vm> secure-boot on|off|status` (VM arrêtée, sauvegarde
  `efi-vars.fd.avant-secure-boot`, entrées de boot conservées).
- **Visibilité** : `fvctl status` (ligne Firmware / Secure Boot, champ JSON `secure_boot`),
  `fvctl doctor` (firmware Ferrovisor optionnel), fiche VM de l'app (ligne Firmware, section Secure Boot
  avec la liste des certificats enrôlés).
- **Critère clé** : le pilote 3D viogpu3d (phase 7a) doit se charger Secure Boot actif, sans mode test.
  Verdict : voir section 5.

## 2. Construction du firmware

`scripts/build-firmware.sh` (variables `FV_FW_WORK`, `FV_FW_PREFIX`, `FV_FW_TARGET`). Durée du build
EDK2 : environ 50 s. Dépendances Homebrew : `aarch64-elf-gcc`, `acpica` (iasl), `nasm`, python3.

### Bogue amont corrigé (TPM)
Le tag 202611 contient le commit `158c1b614b` (refonte de la carte mémoire de la VM) qui ne mappe plus la
fenêtre MMIO du TPM. Avec `TPM2_ENABLE` et un TPM attaché, `Tcg2ConfigPei` prend une faute de traduction
en `0xc000000` (reproduit aussi sous TCG) : écran « Display output is not active ». Correctif amont
`18200168f3a8ae07c5cbc446e2353073551698b5` (« ArmVirtPkg/PlatformPeiLib: Map the TPM MMIO region »,
postérieur au tag), appliqué par le script avec `git cherry-pick -x` (tableau `EDK2_FIXES`, enregistré
dans `manifest.json`). 202608 est aussi touché ; le tag 202605 précède la refonte.

### Reproductibilité
Entrées épinglées (tag, commit, correctifs, `SOURCE_DATE_EPOCH`), mais **le binaire du code n'est pas
identique bit à bit d'un build à l'autre** : EDK2 tire des « stack cookies » aléatoires par build
(`secrets.randbelow` dans `build.py`). Les variables initiales (`vars.fd`) sont, elles, identiques.
Nous gardons les cookies aléatoires (les figer affaiblirait la protection de la pile). Le `manifest.json`
donne les empreintes du build installé.

## 3. Clés et variables UEFI

### 3.1 Crate `fv-secureboot`
`guid`, `esl` (EFI_SIGNATURE_LIST X.509), `varstore` (lecture/écriture du magasin de variables
authentifié EDK2), `keys`, `ms` (objets Microsoft), `enroll`, `firmware`. 20 tests unitaires.

### 3.2 Magasin de variables (format EDK2)
En-tête FV `_FVH` (offset 40), `VARIABLE_STORE_HEADER` de 28 octets (GUID `aaf32c78-947b-439a-a180-2e144ec37792`,
format authentifié), variables à en-tête de 60 octets. PK, KEK, db, dbx : attributs `NV|BS|RT|TIME_AUTH`
(0x27), horodatage fixé au 2010-01-01 (les mises à jour signées ultérieures seront toujours plus récentes).
`SecureBootEnable` = 1. Validé par un analyseur indépendant (`virt-fw-vars` de virt-firmware) : PK, KEK,
db, dbx et `SecureBootEnable` relus correctement.

### 3.3 Certificats Microsoft (empreintes SHA-256 du DER, vérifiées au téléchargement, dans `ms.rs`)
| Objet | SHA-256 (début…fin) |
|---|---|
| Microsoft Corporation KEK CA 2011 | a1117f51…a503 |
| Microsoft Corporation KEK 2K CA 2023 | 3cd3f030…6f9d |
| Microsoft Windows Production PCA 2011 | e8e95f07…1961 |
| Windows UEFI CA 2023 | 076f1fea…e330 |
| Microsoft UEFI CA 2011 (tiers) | 48e99b99…8507 |
| Microsoft UEFI CA 2023 (tiers) | f6124e34…d901 |
| Microsoft Option ROM CA 2023 | e5be3e64…d8f1 |

Les certificats 2011 sont expirés : UEFI ne contrôle pas la date, et ce sont ceux qui signent encore le
gestionnaire de démarrage de beaucoup de Windows.

**Écart : source du dbx.** `uefi.org/revocationlistfile` est derrière un défi anti-robot (HTTP 403) :
non contourné. Substitut officiel Microsoft : dépôt `microsoft/secureboot_objects`, tag `v1.7.2`,
`PostSignedObjects/DBX/arm64/DBXUpdate.bin` (SHA-256 `ec685222…9214`), dont l'en-tête d'authentification
est retiré pour obtenir la liste ESL (1276 octets, 26 entrées).

## 4. Intégration

- `fv-config` : `FirmwareConfig { ferrovisor, secure_boot }` (défaut : Homebrew, comme avant).
- `fv-backend` : `ResolvedTools::firmware_for`, repli sur Homebrew, contrôle `doctor`.
- `fv-core` : `Manager::set_secure_boot`, `secure_boot_report`, préparation à la création ;
  `SecureBoot` et 3D s'excluent (refus avec message dans les deux sens).
  Les instantanés ramènent aussi la section firmware (les variables UEFI en font partie).
- `fv-ffi` + app : `VmInfo.firmwareFerrovisor/secureBoot`, `secureBootInfo`, `setSecureBoot`,
  case à cocher et liste des certificats dans la fiche VM, `secureBoot: true` (auto) à la création.
- `fvctl` : `create --secure-boot`, `firmware <vm> secure-boot on|off|status`, `keys init|status`.
- `win11` n'est jamais migrée automatiquement.

## 5. Résultats sur `win11-sb` (clone de `win11-test`)

Windows 11 Pro build 26300, firmware Ferrovisor, TPM swtpm.

- Démarrage Windows OK, agent connecté.
- `Confirm-SecureBootUEFI` = **True** ; `SetupMode` = 0, `SecureBoot` = 1.
- msinfo32 : Mode BIOS **UEFI**, État du démarrage sécurisé **Activé**,
  Configuration de PCR 7 « **Liaison possible** ».
- Secure Boot coupé (`fvctl firmware win11-sb secure-boot off`, redémarrage) : `Confirm-SecureBootUEFI` = False.

### TPM / PCR 7 / BitLocker
PCR 7 lu dans l'invité (TBS, `TPM2_PCR_Read`), Secure Boot actif : `f1a3149a…dd92`, **identique avant et
après un redémarrage** de l'invité. Secure Boot coupé : `65caf8dd…3068` (valeur différente, normal : PCR 7
mesure l'état et les clés de Secure Boot). Risque documenté : BitLocker n'est pas activé sur nos VM, mais
avec BitLocker, scellé sur PCR 7, **tout changement de PK/KEK/db/dbx ou l'activation/désactivation de
Secure Boot change PCR 7 et déclenche la demande de la clé de récupération**. Conséquence : migrer une VM
(`secure-boot on|off`) avant d'activer BitLocker, ou suspendre BitLocker avant la migration. Régénérer les
clés (`keys`) et ré-enrôler a le même effet. Un instantané ramène efi-vars avec la configuration.

### Pilote 3D (viogpu3d) avec Secure Boot actif et sans mode test : **impossible**

Essais, du plus simple au plus poussé :

1. Pilote signé « Ferrovisor Test Signing (phase 7a) » : `bcdedit testsigning` est sans effet sous Secure
   Boot (l'agent affiche « Mode test : inactif ; Secure Boot : actif ») ; le périphérique est en
   **erreur 52** (Windows ne peut pas vérifier la signature).
2. Pilote re-signé (`.sys` et `.cat`) avec le **vrai certificat « Ferrovisor Driver Signing » présent dans
   la db**, certificat aussi placé dans Root et TrustedPublisher de la machine : `pnputil /add-driver`
   refuse : « chaîne de certificats traitée mais terminée par une racine non approuvée par le fournisseur
   d'approbation ».
3. Politique WDAC (base `DefaultWindows_Enforced`, règle de signataire noyau + utilisateur pour le
   certificat Ferrovisor, politique non signée) activée par `CiTool` (événement 3099, statut 0x0) :
   chargement du `.sys` par `sc start` en **erreur 577** (« impossible de vérifier la signature »).
   Événement CodeIntegrity 3004 : fichier signé par « Ferrovisor Driver Signing », `VerificationError`
   15, `KnownRoot` 2, `SecureRequired` 1.
4. Même politique **signée** par le certificat Ferrovisor (`UpdatePolicySigner`, `signtool /p7`),
   activée (3099, signée, statut 0x0) : toujours **erreur 577**.

Conclusion : la **db UEFI ne sert pas à valider les pilotes noyau** : elle ne contrôle que le chargeur
de démarrage et les binaires UEFI. Le chargement du pilote noyau est contrôlé par Code Integrity, qui
exige une chaîne vers une racine Microsoft (programme développeur / attestation WHQL) quand Secure Boot
est actif ; le certificat Ferrovisor en db n'y change rien, et une politique WDAC (non signée ou signée) n'a
pas suffi dans nos essais sur ce build (d'autres formes de politique, ex. supplémentaire d'une base
Microsoft, ou un pilote signé par attestation Microsoft, n'ont pas été testées).

Alternatives réalistes :
1. **Garder le mode test pour la 3D** (état actuel) : VM 3D sans Secure Boot, ce que l'app impose
   désormais (la case Secure Boot est désactivée si la 3D est active ; l'activation de la 3D est refusée
   avec Secure Boot, message avec la commande `fvctl firmware <vm> secure-boot off`).
2. **Secure Boot pour les VM non 3D** (défaut des nouvelles VM) : bénéfice complet.
3. **Signature par attestation Microsoft** (compte Partner Center, EV) : seule voie pour un pilote
   chargé avec Secure Boot sans mode test ; hors périmètre ici.
4. Politique WDAC/SiPolicy avec signataire supplémentaire : non concluante dans nos essais, à approfondir
   (variantes non testées : base signée Microsoft + supplémentaire).

## 6. Journal

- Construction EDK2 : échec GCC5 (retiré) puis `-t GCC` ; dossier de sortie `RELEASE_GCC`, casse
  `ArmVirtQemu-AArch64`. Plantage du firmware avec TPM (faute en `0xc000000`) : cause amont, correctif
  épinglé (section 2).
- Brew : accès concurrents à acpica, réinstallé.
- Tests de VM uniquement sur `win11-test` et son clone `win11-sb` ; `win11` jamais touchée.
- Artefacts d'essai (certificat PFX, serveur HTTP local) supprimés ; politique WDAC et service `fvtest`
  restent seulement dans l'invité jetable `win11-sb`.
- Points non vérifiés : build-app complet et tests Swift (voir le rapport final).
