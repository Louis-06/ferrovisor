# Phase 10 — Hyperviseur maison (`fv-vmm`)

Cette phase remplace à terme QEMU par un VMM écrit en Rust au-dessus de Hypervisor.framework (HVF).
Ce document contient la conception complète (sections 1 à 6) et l'état du jalon **10a** (section 7),
le seul réalisé pour l'instant. Aucune VM Windows n'utilise `fv-vmm` : `vm.backend = qemu` reste le
défaut et rien n'a été modifié pour les VM existantes.

## 1. Pourquoi, et pourquoi pas les alternatives

| Option | Verdict |
|---|---|
| **Virtualization.framework** (Apple) | Rejeté : pas d'invité Windows, pas de firmware UEFI personnalisable (EFI limité à Linux/macOS), TPM, GPU et périphériques non maîtrisables. |
| **QEMU + HVF** (actuel) | Fonctionne, mais binaire C monolithique de plusieurs centaines de milliers de lignes, GPL, démarrage et chemins d'E/S non optimisés pour Apple Silicon, intégration (affichage, agent, snapshots) par QMP/VNC. Reste le backend de production jusqu'au jalon 10n. |
| **libkrun** (Apache-2.0) | Possède un backend HVF et virtio, mais conçu pour des conteneurs/micro-VM Linux (noyau `libkrunfw`, pas d'UEFI, pas d'ACPI, pas de PCI, pas de Windows). Source d'inspiration pour l'usage de HVF, pas une base. |
| **Cloud Hypervisor** (Apache-2.0/BSD-3), **crosvm** (BSD-3) | Excellente architecture (virtio, ACPI, PCI), mais KVM/MSHV seulement, aucun backend HVF ; crosvm dépend de Linux. Les briques rust-vmm qu'ils partagent sont réutilisables seules (voir 2). |
| **VMM maison sur HVF** | Retenu : contrôle total de la machine (ACPI, TPM, affichage direct, agent par vsock, snapshots), un seul langage avec le reste de Ferrovisor, surface de code petite. Coût : tout écrire et déboguer (GPU 3D en particulier, voir 10h). |

Contraintes de sûreté : `fv-vmm` est un **processus utilisateur** séparé (pas de kext, pas de root),
signé ad hoc avec l'entitlement `com.apple.security.hypervisor`. Un plantage de HVF ou d'un
périphérique ne tue que ce processus, le backend le constate (pid mort) comme pour QEMU.

## 2. Ce qui est réutilisable depuis l'écosystème Rust

Licences vérifiées avec `cargo info` ; l'objectif est de n'intégrer que du code source compatible
Apache-2.0 compilé depuis crates.io (jamais de binaire tiers).

| Crate | Licence | Utilité | Décision |
|---|---|---|---|
| `vm-fdt` 0.3 | Apache-2.0 OR BSD-3 | Écriture du device tree | **Utilisée** (10a). |
| `vm-memory` 0.18 | Apache-2.0 OR BSD-3 | Abstraction de mémoire invité | À adopter dès que les files virtio multiples arrivent (10c) ; `GuestMemory` maison suffit pour 10a/b. |
| `virtio-queue` 0.18, `virtio-bindings` 0.2 | Apache-2.0 AND BSD-3 | Anneaux split/packed, structures virtio | À adopter à partir de 10c pour net/gpu/vsock ; le disque 10b utilise une file split minimale (200 lignes, testée) pour valider le transport avec EDK2. |
| `vm-superio` 0.8 | Apache-2.0 OR BSD-3 | Série 16550, RTC, i8042 | 16550 utile pour 10e (console invité) ; **pas de PL011** : PL011 et PL031 sont écrits (≈200 lignes chacun). |
| `acpi_tables` 0.2 | Apache-2.0 | Construction FADT/MADT/GTDT/DSDT/IORT/MCFG/SPCR… | À adopter en 10c (ACPI pour Windows). |
| `linux-loader` 0.14 | Apache-2.0 AND BSD-3 | Chargement noyau Linux Image | Utile seulement si on démarre Linux sans UEFI (hors parcours Windows). |
| `vmm-sys-util`, `event-manager` | BSD-3 / Apache-2.0 | epoll/eventfd (Linux surtout) | Non : macOS utilise kqueue/GCD ; threads + `Mutex` pour l'instant. |
| `vhost`, `vhost-user-backend`, `vfio-ioctls` | — | Linux uniquement | Non. |
| `applevisor` 1.0 | MIT OR Apache-2.0 | Liaison Rust de Hypervisor.framework | **Non retenue** : elle ne couvre pas `hv_gic_*` (macOS 15+) que nous utilisons ; notre FFI fait 300 lignes. |

À écrire de toute façon : liaison HVF, contrôleur de boucle vCPU, PL011/PL031/pflash/fw_cfg,
pont hôte PCI, virtio-pci moderne (le transport), vmnet, affichage, TPM CRB, xHCI, NVMe, intégration
backend. Rien ne remplace la connaissance du firmware (EDK2 ArmVirtQemu) : une partie du jalon 10a a
consisté à découvrir ce qu'il exige réellement (section 7.3).

## 3. Architecture cible

```
fvctl / app Ferrovisor ──► backend (QemuBackend | NativeBackend)
                                   │ lance, surveille (pid, socket série), arrête (SIGTERM)
                                   ▼
                              processus fv-vmm  (signé, entitlement hypervisor)
  ┌───────────────────────────────────────────────────────────────────────────────┐
  │ main : CLI, signaux, boucle « recrée la VM sur reset », console série         │
  │ vm   : HvVm (hv_vm_create, IPA 40 bits) + GuestMemory + GICv3 (hv_gic_*)       │
  │ N threads vCPU : hv_vcpu_run → sorties : data abort (MMIO), HVC/SMC (PSCI),    │
  │                  WFx, sysreg                                                  │
  │ bus MMIO : flash CODE (ROM) · flash VARS (CFI) · PL011 · PL031 · fw_cfg ·       │
  │            ECAM + fenêtres BAR → pont hôte PCI → périphériques virtio-pci      │
  │ fdt (10a) puis ACPI via fw_cfg « table-loader » (10c) : tables pour Windows     │
  └───────────────────────────────────────────────────────────────────────────────┘
```

Principes :

- **Un seul processus, un thread par vCPU**, `hv_vcpu_create` dans le thread qui exécute le vCPU.
- **GICv3 fourni par HVF** (`hv_gic_create`) : le framework gère le distributeur, les
  redistributeurs, le timer virtuel (PPI 27) et WFI. Il n'y a **pas d'ITS** : les MSI passent par
  la trame de type GICv2m (`hv_gic_send_msi`, intid 928..991 chez nous) ; PCI utilise MSI/MSI-X
  avec cette trame, ou INTx (SPI 3..6) en repli.
- **Périphériques derrière `trait MmioDevice`** (lecture/écriture d'un offset, taille 1/2/4/8) et
  `trait IrqLine` : testables sans HVF (c'est la majorité des tests, voir 7.4).
- **Tout en userland, sans état global** : une `Vm` possède sa mémoire, son bus et ses threads ;
  un reset PSCI détruit et recrée la `Vm` (la console reste).
- **E/S disque et réseau dans des threads dédiés** à partir de 10c (aujourd'hui synchrone dans le
  thread du vCPU qui notifie, suffisant pour EDK2).

### Carte mémoire (identique à celle d'EDK2 ArmVirtQemu, modulo le GIC)

| Région | Adresse | Taille |
|---|---|---|
| Flash CODE (firmware, lecture seule) | `0x0000_0000` | 64 Mio |
| Flash VARS (variables UEFI, CFI) | `0x0400_0000` | 64 Mio |
| GICv3 distributeur / trame MSI | `0x0800_0000` / `0x0801_0000` | 64 Kio / 64 Kio |
| PL011 / PL031 / fw_cfg | `0x0900_0000` / `0x0901_0000` / `0x0902_0000` | 4 Kio chacun |
| **GICv3 redistributeurs** | `0x0c00_0000` | 32 Mio (128 Kio par vCPU, imposé par HVF) |
| PCI MMIO 32 bits / ports E/S | `0x1000_0000` / `0x3eff_0000` | `0x2eff_0000` / 64 Kio |
| RAM | `0x4000_0000` | jusqu'à la RAM invité |
| ECAM PCIe | `0x40_1000_0000` | 256 Mio |
| PCI MMIO 64 bits | `0x80_0000_0000` | 256 Gio |

Le redistributeur ne peut pas être à `0x080A_0000` comme dans QEMU : la région imposée par HVF
(32 Mio) recouvrirait l'UART. Il est déplacé en `0x0c00_0000`, ce que le device tree annonce.
L'espace d'adresses physiques de la VM est de 40 bits (maximum de la machine ; 36 par défaut).

## 4. Périphériques : plan et état

| Périphérique | Rôle | Jalon | État |
|---|---|---|---|
| HVF VM, RAM, GICv3, N vCPU, PSCI 1.1 (CPU_ON/OFF, AFFINITY_INFO, SYSTEM_OFF/RESET, FEATURES), timer virtuel (par le framework) | base | 10a | **Fait** |
| PL011 (console), PL031 (RTC), pflash CFI (CODE ro + VARS), fw_cfg (signature, répertoire de fichiers, DMA) | EDK2 | 10a | **Fait** |
| Device tree (CPU, mémoire, GIC, timer, PSCI, PL011, PL031, flash, fw_cfg, PCI) | EDK2 | 10a | **Fait** |
| Pont hôte PCI (ECAM, BAR 32/64 bits, capacités), virtio-pci moderne, **virtio-blk** | disque | 10b | **Fait** (boucle de requêtes synchrone, INTx, sans MSI-X) |
| ACPI (RSDP/XSDT/FADT/MADT/GTDT/DSDT/MCFG/SPCR/DBG2/PPTT) via fw_cfg table-loader ; IORT volontairement absente (pas d'ITS ni de SMMU) | Windows | 10c | **Fait** (installées par EDK2, validées par iasl ; non éprouvées avec Windows) |
| MSI-X (cadre GICv2m + `hv_gic_send_msi`) + files multiples + thread d'E/S | performances | 10c | **Fait** pour NVMe ; virtio-blk reste en INTx synchrone ; `virtio-queue`/`vm-memory` non adoptées |
| virtio-net sur **vmnet.framework** (mode partagé NAT ; l'entitlement `com.apple.vm.networking` est restreint : à tester en ad hoc, repli sur utilisateur « slirp » minimal ou vmnet en hôte uniquement) | réseau | 10d | **Fait** en repli : vmnet impossible (voir §11.5), NAT utilisateur « slirp » maison |
| virtio-input (clavier/tablette), virtio-gpu 2D, serveur VNC (RFB 3.8), contrôle QMP, bouton d'alimentation ACPI (GED) | usage depuis l'app | 10e | **Fait** (voir §10) ; virtio-rng, virtio-console, 16550 à faire |
| TPM 2.0 : interface CRB MMIO vers un socket swtpm (comme aujourd'hui) | Windows 11 | 10f | **Fait** (voir §11.4) |
| NVMe (Windows installe sans pilote virtio), ISO en NVMe lecture seule, framebuffer `ramfb` + export PNG | installation | 10g | **Fait** (stockage + écran) ; xHCI (clavier, souris) **à faire** |
| virtio-gpu 2D (fait en 10e) puis 3D (pilote viogpu3d, Venus/virgl via ANGLE/Metal) et affichage direct dans l'app (surface partagée au lieu de VNC) | Windows 11 | 10h | 2D fait ; 3D à faire |
| Canal agent : virtio-console multiport (même pilote `vioserial` et même socket que QEMU) ; vsock écarté | outils invité | 10i | **Fait** (voir §11.3) |
| Snapshots à chaud (état vCPU, GIC `hv_gic_state_*`, RAM, périphériques) | snapshots | 10j | Livré en 2D (§13.2) ; 3D refusé |
| Mode Cohérence, dossiers partagés (virtiofs ou vsock), presse-papiers | fonctions Ferrovisor | 10k | À faire |
| Secure Boot / variables : déjà couvert par le firmware EDK2 maison (phase 8) | | 10l | Hérité |
| Installation complète de Windows 11 ARM sous `native`, parité fonctionnelle, bascule du défaut | | 10m | **Fait** (phase 12, `docs/phase-12.md`) |
| Retrait de QEMU du chemin par défaut (conservé en option) | | 10n | À faire |

Critère de passage de chaque jalon : test d'intégration automatisé (comme `boot_shell.rs`) et mesure
de durée, sans toucher aux VM Windows de l'utilisateur.

Points délicats connus pour la suite :

- **ACPI** : Windows 11 ARM exige ACPI (pas de device tree). EDK2 peut fournir les tables via
  `QemuFwCfgLib` + table-loader (notre `fw_cfg` expose déjà les fichiers) : on génère les tables avec
  `acpi_tables` dans `fv-vmm`. Alternative : plateforme EDK2 dédiée (ArmVirtKvmTool / CloudHv existent
  dans l'arbre) — plus de maintenance firmware, donc seulement en repli.
- **GIC sans ITS** : Windows ARM64 accepte GICv3 avec MSI par SPI/GICv2m mais l'IORT doit décrire
  correctement la racine PCI ; à valider en 10c avant d'écrire d'autres périphériques.
- **IPA 40 bits** : suffisante (RAM jusqu'à ~1 To) ; l'ECAM haute et la fenêtre 64 bits en dépendent.
- **vmnet** : demande normalement un entitlement restreint ; la vérification se fait en 10d, avant tout
  développement de virtio-net.

## 5. Intégration au reste de Ferrovisor

- `config.json` : champ **`backend`** (`"qemu"` par défaut, `"native"`). Une configuration ancienne
  sans ce champ reste QEMU (`#[serde(default)]`, testé). `display.engine` n'existe pas encore : il
  sera ajouté avec 10h (aujourd'hui `display.frontend` seul décrit l'affichage).
- `fv-backend` : `NativeBackend` (lancement détaché de `fv-vmm`, pid et socket série dans `run/`,
  journaux dans `logs/`) et `AutoBackend` qui aiguille **par VM** selon `config.backend`
  (`Manager::new()` l'utilise ; QEMU si la configuration est illisible). Les opérations non encore
  supportées par le moteur natif (touches, capture, snapshots, USB, outils invité) renvoient
  `Unsupported` via les méthodes par défaut du trait.
- `fvctl create --backend qemu|native`, `fvctl native-smoke` (VM jetable, voir 7.5).
- `scripts/build-vmm.sh` : construit et signe `fv-vmm` (`target/signed/fv-vmm`, option `--install` pour
  `~/.ferrovisor/bin`). Résolution du binaire : `FV_VMM`, puis à côté de l'exécutable courant, puis
  `~/.ferrovisor/bin` (en préférant un binaire portant l'entitlement).
- Firmware : `FV_VMM_FIRMWARE_DIR`, sinon `~/.ferrovisor/firmware-shell`, sinon `~/.ferrovisor/firmware`.

## 6. Entitlements et signature

`hv_vm_create` exige `com.apple.security.hypervisor`. Vérifié sur cette machine (Mac17,2, macOS 27) :
**une signature ad hoc (`codesign -s -`) avec cet entitlement suffit** ; sans lui, `hv_vm_create`
répond `HV_DENIED` (message explicite dans `fv-vmm`). Aucune notarisation ni profil de provisionnement
n'a été nécessaire. Pour la distribution il faudra signer `fv-vmm` avec le certificat développeur et le
« hardened runtime » dans le même bundle que l'app. `com.apple.vm.networking` (vmnet) est à vérifier
en 10d.

## 7. Jalon 10a — ce qui est livré

### 7.1 Contenu

`crates/fv-vmm` (bibliothèque `fv_vmm` + binaire `fv-vmm`, aucune dépendance hors `libc` et `vm-fdt`) :

- `hvf.rs` : FFI Hypervisor.framework (VM, vCPU, `hv_gic_*`), enveloppes sûres.
- `vm.rs` : machine, threads vCPU, gestion des sorties (MMIO via ESR, PSCI par HVC, WFx, sysreg), reset.
- `mem.rs`, `bus.rs`, `esr.rs`, `psci.rs`, `machine.rs`, `fdt.rs`, `serial.rs`, `pci.rs`.
- `dev/` : `pl011`, `pl031`, `pflash`, `fwcfg`, `virtio_blk`.
- Options : `--code --vars --memory --cpus --serial stdio|unix:PATH|none --serial-log --pid-file
  --disk --disk-ro --bootargs --trace --timeout`.

### 7.2 Résultat

EDK2 (notre firmware, `edk2-stable202611` ArmVirtQemu) démarre, détecte la RAM, exécute BDS, atteint
le **shell UEFI** sur le PL011 (depuis un client sur la socket série), lit/écrit ses variables UEFI
dans le fichier VARS, gère `reset` (PSCI SYSTEM_RESET : la VM est recréée) et `reset -s`
(SYSTEM_OFF : le processus sort en code 0). Avec `--disk`, le disque virtio-blk apparaît comme `FS0:`
(FAT16 de test) : lecture et écriture vérifiées bout en bout, y compris sur l'image hôte.

Mesures (M5, build de test non optimisé, `fvctl native-smoke`) :

| Étape | Durée depuis le lancement |
|---|---|
| Invite BDS « Press any key to enter the Boot Manager Menu » | 0,1 à 0,3 s |
| `Shell>` (inclut ≈ 0,6 s de délais de frappe du pilote de test et le rendu du menu) | 3,8 à 4,0 s |
| Idem avec 4 vCPU / 2 Gio | 3,8 s |
| Nouvelle invite BDS après `reset` | ≈ 4,0 s |

CPU inactif ≈ 0,3 % (le timer et WFI sont gérés par le framework).

### 7.3 Découvertes importantes

1. **Le firmware de production (Secure Boot) ne contient pas le shell UEFI** : avec
   `SECURE_BOOT_ENABLE=TRUE`, `OvmfPkg/ShellDxe.fdf.inc` l'exclut. Pour le jalon, `scripts/build-firmware.sh`
   accepte `FV_FW_FLAVOR=shell` (Secure Boot coupé, `BUILD_SHELL=TRUE`) ; le firmware obtenu est dans
   `~/.ferrovisor/firmware-shell` (cache de build `~/Library/Caches/Ferrovisor/fw-shell`). Le firmware de
   production `~/.ferrovisor/firmware` n'est pas touché. `Shell.efi` existe aussi seul dans la sortie du
   build Secure Boot (utilisable plus tard comme `BOOTAA64.EFI`).
2. **Le shell ne démarre pas seul** : sans média amorçable, BDS affiche « Press any key… » ; le test
   envoie une touche, sélectionne « EFI Internal Shell » dans le menu (flèche bas, deux fois si un disque
   non amorçable ajoute « UEFI Non-Block Boot Device »), puis ESC pour passer `startup.nsh`.
3. **fw_cfg est obligatoire** (nœud `fw-cfg` du device tree, `QemuVirtMemInfoLib`), avec la commande
   DMA ; un élément absent doit se lire comme des zéros **sans** erreur, sinon EDK2 boucle.
4. **Flash** : le module « CODE » à l'adresse 0 chevauche le volume du firmware et n'est pas utilisé
   comme stockage ; seul VARS (commandes Intel/Sharp CFI répliquées sur deux demi-mots de 16 bits, blocs de
   256 Kio) l'est. La zone en mode « tableau » est mappée en lecture/exécution dans HVF et démappée
   quand le firmware quitte ce mode, pour que les lectures d'état/ID/CFI soient interceptées.
5. **Virtio moderne sous EDK2** : `Virtio10Dxe` exige la révision PCI ≥ 1, `SubsystemID ≥ 0x40`, la liste
   de capacités et les quatre capacités vendeur (commune, notification, ISR, périphérique).
6. HVF : `hv_gic_*` après la création de la VM et avant les vCPU ; MPIDR à régler avant usage ; PSCI par HVC
   (PC non avancé), par SMC (PC avancé).

### 7.4 Tests

- `cargo test -p fv-vmm` : 52 tests unitaires (périphériques MMIO, CFI, fw_cfg + DMA, PSCI, FDT, ESR,
  mémoire, bus, pont PCI/BAR, virtio-blk : négociation, lecture, écriture, vidage, erreurs, lecture seule).
- `tests/boot_shell.rs` (intégration, nécessite HVF et le firmware « shell » ; ignorés avec un message
  sinon, obligatoires avec `FV_VMM_REQUIRE=1`) : démarrage jusqu'à `Shell>`, `memmap`, `date`, variables
  UEFI persistées, `reset -s` ; redémarrage PSCI ; 4 vCPU ; disque virtio-blk FAT16 (`FS0:`, lecture, écriture).
  Le test copie le binaire dans un dossier temporaire et le signe ad hoc.
- `fv-config`, `fv-backend` : sérialisation du champ `backend` (ancienne configuration = QEMU), arguments
  du VMM, aiguillage `AutoBackend`, nettoyage VT100.

### 7.5 Utilisation

```
scripts/build-firmware.sh   # production (inchangé)
FV_FW_FLAVOR=shell FV_FW_PREFIX=$HOME/.ferrovisor/firmware-shell FV_FW_WORK=$HOME/Library/Caches/Ferrovisor/fw-shell scripts/build-firmware.sh
scripts/build-vmm.sh --install
fvctl native-smoke                      # VM jetable /tmp/fv-native-<pid>, mesure, suppression
fvctl create demo --backend native      # VM native (pas de disque, pas Windows)
```

### 7.6 Limites connues (honnêtes)

- Pas encore de réseau, de TPM, de GPU, d'USB/clavier/souris : **aucun Windows utilisable sous `native`** (voir la section 8 pour l'ACPI, le NVMe et ramfb, ajoutés ensuite).
- Les vCPU secondaires ne sont jamais démarrés par EDK2 : PSCI `CPU_ON` n'est vérifié qu'en test
  unitaire (le noyau Linux ou Windows l'exercera).
- Le menu de démarrage est piloté par des touches simulées (pas d'amorçage direct du shell).
- virtio-blk traite les requêtes dans le thread du vCPU, file unique, INTx.
- La flash CODE est mappée depuis une copie privée inscriptible du fichier (le fichier n'est jamais
  modifié).
- `stop` natif : SIGTERM = extinction immédiate (pas d'ACPI, donc pas de bouton d'alimentation virtuel).
- `fvctl native-smoke` et `create --backend native` ne modifient aucune VM existante.

## 8. Jalons 10c (ACPI, MSI) et 10g (NVMe, ISO, ramfb) — ce qui est livré

Objectif : que le support d'installation de Windows 11 ARM démarre sous `fv-vmm`. **Résultat honnête :
le démarrage de Windows n'a pas pu être essayé**, car aucune ISO Windows 11 ARM n'existe sur cette machine
et le télécharger exige l'accord explicite de l'utilisateur. Tout ce qui précède le chargeur Windows
est en revanche en place et testé avec le vrai EDK2 (section 8.5).

### 8.1 ACPI (`crates/fv-vmm/src/acpi.rs`)

Tables construites à l'exécution et fournies au firmware par les fichiers fw_cfg `etc/acpi/rsdp`,
`etc/acpi/tables` et `etc/table-loader`, comme QEMU. La présence du chargeur fait que
`PlatformHasAcpiDtDxe` n'expose plus que l'ACPI (plus de device tree) à l'OS.

- RSDP 2.0, XSDT, FADT rév. 6 « matériel réduit » (PSCI par HVC, pas de FACS, pas de PM timer),
  MADT rév. 5 (GICC par CPU avec MPIDR, distributeur v3, redistributeurs, cadre MSI GICv2m), GTDT rév. 3
  (PPI 29/30/27/26/28), MCFG (ECAM 256 Mio en `0x40_1000_0000`), SPCR rév. 4 (PL011, SPI 1), DBG2, PPTT.
- DSDT (AML avec la crate `acpi_tables`, licence Apache-2.0) : `COM0` (ARMH0011), racine PCIe `PCI0`
  (PNP0A08, `_SEG/_BBN/_CCA`, `_CRS` avec bus, E/S, MMIO 32 et 64 bits, `_PRT` pour 32 emplacements × 4
  broches routées vers les SPI 3 à 6, `_OSC`, `_DSM` fonction 5 = conserver la configuration du firmware).
- Le chargeur n'utilise que des commandes ALLOCATE, ADD_POINTER et ADD_CHECKSUM.
- Option `--no-acpi` pour retrouver le comportement 10a (device tree seul). `--dump-acpi DIR` écrit les tables
  telles qu'**installées par EDK2** (relues dans la RAM de l'invité), exploitables avec `iasl -d`.

Découvertes (à garder) :

1. **Les sommes de contrôle doivent valoir 0 dans le fichier fw_cfg** : EDK2 exécute ADD_CHECKSUM en
   sommant toute la plage, octet de résultat compris. Pré-calculer la somme la fausse et EDK2 rejette
   *silencieusement* toutes les tables (« installed 0 tables »). Il a fallu un firmware DEBUG
   (`PcdDebugPrintErrorLevel=0x80400047`) pour le voir.
2. Les alignements d'ALLOCATE ne doivent pas dépasser 4096.
3. EDK2 place le RSDP à un décalage multiple de 8 seulement : la relecture mémoire balaie par pas de 8.
4. Un `Buffer` AML de ressources se code `0x11, longueur, 0x0a, taille, ...` : une longueur fausse ne
   se voit pas dans un test de somme de contrôle (les tests recompilent donc le DSDT avec `iasl`).
5. SPCR rév. 4 exige 90 octets (fréquence d'horloge, débit, espace de noms) ; sinon `iasl` signale une
   table tronquée.

### 8.2 MSI / MSI-X (`msi.rs`)

Table et PBA MSI-X, masquage global et par vecteur, vecteurs masqués mis en attente puis délivrés au
démasquage. L'envoi passe par `hv_gic_send_msi` vers le cadre GICv2m `0x0801_0000` (SPI 928 à 991).
Windows ARM sait utiliser le MSI de type GICv3-ITS ou GICv2m décrit dans la MADT ; si son pilote
refusait ce cadre, le repli INTx (SPI 3 à 6, `_PRT`) reste actif : NVMe et virtio-blk gardent les deux.

### 8.3 NVMe (`dev/nvme.rs`)

NVMe 1.3 : registres et doorbells (BAR0), file d'administration, jusqu'à 64 files d'E/S, Identify
(contrôleur, espace de noms, liste), Get/Set Features, Get Log Page, Read/Write/Flush, listes PRP avec
chaînage, MDTS 128 Kio, MSI-X (16 vecteurs) et INTx. Les requêtes sont traitées par un **thread d'E/S**
(`nvme-io`) réveillé par les doorbells. Disque brut : `--nvme FICHIER` (512 octets/bloc) ;
`--nvme-ro FICHIER` pour la lecture seule ; ISO : `--iso FICHIER`.

**Pourquoi l'ISO en NVMe lecture seule plutôt qu'en usb-storage sur xHCI** : Windows PE embarque le
pilote NVMe (`stornvme`) mais l'USB mass-storage exige un xHCI complet (anneaux de commande,
d'événements, de transferts, hubs, énumération) soit plusieurs milliers de lignes et un risque de bugs
sur le chemin critique ; EDK2 sait déjà lire un CD El Torito derrière NVMe (`NvmExpressDxe` +
`PartitionDxe`). L'espace de noms de l'ISO annonce des blocs de **2048 octets** (LBADS = 11) : c'est ce que
`PartitionDxe` et le pilote UDF attendent d'un CD ; en blocs de 512 octets l'entrée El Torito serait
mal dimensionnée. Écrire est refusé (statut 0x82). L'xHCI reste nécessaire pour le clavier et la souris
(10g, suite).

### 8.4 ramfb et capture d'écran (`dev/ramfb.rs`)

Fichier fw_cfg inscriptible `etc/ramfb` (écriture DMA, 28 octets big-endian : adresse, fourcc, largeur,
hauteur, pas). `QemuRamfbDxe` d'EDK2 s'y branche seul. `--screenshot FICHIER.png` écrit une capture à
l'arrêt de la VM ; `--screenshot-every S` périodiquement ; `kill -USR1 <pid>` à la demande. Formats XR24,
AR24, XB24, AB24, RG24, BG24.

### 8.5 Vérifications effectuées

- `cargo test -p fv-vmm --lib` : tests d'ACPI (sommes de contrôle, interpréteur de chargeur, FADT/MADT/GTDT/
  MCFG/SPCR/DBG2/PPTT/DSDT, `_PRT`, relecture mémoire, validation `iasl` avec recompilation du DSDT),
  de NVMe (registres, Identify, Read/Write/Flush, PRP chaînés, lecture seule, INTx, MSI-X, file pleine et
  phase, thread réel), de MSI-X, de ramfb, de fw_cfg inscriptible et du pont PCI.
- `tests/boot_shell.rs` : nouveaux tests `disque_nvme_lecture_ecriture_et_tables_acpi` (disque FAT16 en
  NVMe lu et écrit depuis le shell UEFI, huit tables ACPI présentes et de somme nulle dans la RAM de
  l'invité, capture PNG non noire) et `iso_el_torito_en_nvme_lecture_seule` (ISO El Torito synthétique
  vue comme `CDROM`, fichier lu, ISO inchangée). Les six tests d'intégration passent.
- Essai manuel avec le firmware de production (`~/.ferrovisor/firmware`, 4 Gio, 4 CPU, ISO synthétique) :
  10 tables ACPI installées, NVMe + CDROM reconnus. Captures :
  `/private/tmp/claude-501/s/328538923121/scratchpad/t1/shot-prod.png` (production),
  `/private/tmp/claude-501/s/328538923121/scratchpad/t1/shot2.png` (firmware DEBUG, deux NVMe dont l'ISO).
- Aucune VM existante (`win11`, `win11-test`), ni l'app, ni QEMU n'ont été touchées.

### 8.6 Limites et suite

*Mise à jour : un Windows 11 ARM déjà installé démarre depuis, jusqu'au bureau (section 9).*

- **Windows non essayé** : pas d'ISO Windows 11 ARM disponible localement ; aucun code d'arrêt (BSOD) à
  diagnostiquer. À faire dès qu'une ISO est fournie : `--iso WIN11.iso` avec le firmware de production
  (variables avec les clés Microsoft inscrites par `fv-secureboot`), `--screenshot-every 5`.
- Pas de clavier ni de souris : Windows Setup (WinPE) ne peut pas être piloté. Pour l'écran « Press any
  key to boot from CD », l'entrée série suffit au niveau UEFI ; xHCI + HID ou virtio-input reste à écrire.
- Windows peut exiger davantage dans le DSDT (périphériques `_HID` pour la RTC, le flash, fw_cfg) ou des
  tables absentes (IORT pour les SMMU, ITS) : à ajuster d'après le premier arrêt réel.
- `ramfb` est un framebuffer sans accélération ni changement de mode ; le pilote d'affichage de base de
  Windows convient pour l'installation, pas pour l'usage courant (10h).
- Le backend `fv-backend` ne transmet pas encore `--nvme`/`--iso` (non modifié).

## 9. Jalon 10h — Windows 11 ARM déjà installé démarré sous `fv-vmm`

Pas d'ISO Windows sur la machine (et aucun téléchargement) : on démarre à la place un Windows 11 ARM
**déjà installé**, la VM jetable `win11-sb` (installée sous QEMU virt avec les pilotes virtio-win, disque
NVMe, écran viogpudo, connexion automatique). Aucun fichier de cette VM n'a été modifié : travail sur une copie.

### 9.1 Mise en place

```
# Copie de travail (qemu-img de Homebrew en lecture seule, -U = sans verrou ; ~33 s, fichier creux ~37 Gio)
qemu-img convert -U -O raw "~/Library/Application Support/Ferrovisor/VMs/win11-sb.fvm/disk.qcow2" \
    ~/Library/Caches/Ferrovisor/native-win/disk.raw
cp ".../win11-sb.fvm/efi-vars.fd" ~/Library/Caches/Ferrovisor/native-win/efi-vars.fd
# Démarrage (firmware de production, sans Secure Boot comme win11-sb)
fv-vmm --code ~/.ferrovisor/firmware/ferrovisor-aarch64-code.fd --vars VARS_COPIE.fd \
    --cpus 4 --memory 4096 --nvme disk.raw --serial none --screenshot ecran.png --screenshot-every 5 --trace
```

Astuce : garder un maître `disk-fresh.raw` et faire `cp -c` (clone APFS, instantané) avant chaque essai.
**Un essai raté modifie le disque** : après un BSOD, Windows écrit dans le BCD et la fois suivante démarre
dans WinRE (« Votre appareil a rencontré un problème et n'a pas pu être réparé », capture
`winre-apres-bsod.png`). Toujours repartir d'une copie neuve.

### 9.2 Journal des obstacles

| # | Symptôme | Diagnostic | Correction |
|---|---|---|---|
| 1 | `bootmgfw.efi` démarre puis `Synchronous Exception at 0x…DD4` (EDK2, ESR EC=0x00 : instruction indéfinie) ; en production, seule cette ligne s'affiche | Firmware DEBUG (`fw-shell-debug`) : l'exception est dans `bootmgfw` à l'octet 0x3EDD4 du module. Extraction du fichier depuis la copie du disque (ESP montée en lecture seule) : l'instruction `d53b9d09` est `MRS x9, PMCCNTR_EL0` (compteur de cycles PMUv3). `ID_AA64DFR0_EL1` de l'hôte annonce PMUVer = 0 ; sans PMU annoncée, l'accès est indéfini au niveau EL1 (aucune sortie vers le VMM). QEMU/HVF fait de même : « Windows wants at least the PMU's cycles counter », il annonce PMUVer = 1 quand le GIC du framework est utilisé (le framework émule alors le compteur de cycles) | `ID_AA64DFR0_EL1.PMUVer` forcé à 1 sur chaque vCPU à sa création (`with_pmuv3`, test unitaire). Le noyau Windows démarre alors, avec ses 4 processeurs (PSCI `CPU_ON` exercé pour la première fois) |
| 2 | Avec le disque en **virtio-blk** : écran bleu `INACCESSIBLE_BOOT_DEVICE (0x7B)` après ≈ 9 s (`bsod-7b-virtio-blk.png`) | Windows a été installé avec le disque en NVMe : son registre ne connaît pas l'identifiant PCI du virtio-blk comme périphérique de démarrage (`viostor` n'est pas chargé au démarrage pour ce matériel). Pas une erreur du VMM : le virtio-blk fonctionne (voir ci-dessous) | Démarrer en **NVMe** (`--nvme`), comme la configuration d'origine sous QEMU |
| 3 | Avec NVMe : bureau Windows | — | — |

Résultat avec `--nvme` : **le bureau Windows 11 s'affiche en ≈ 10 s** (firmware ≈ 5 s, noyau à 5,7 s,
vCPU secondaires à 6,1 s ; la connexion automatique de win11-sb ouvre la session), 800×600 sur le GOP
ramfb, horloge juste (RTC PL031, UTC), stable au moins 5 minutes (captures `bureau-nvme-100s.png` et
`bureau-nvme-300s.png`). Le seul accès intercepté est la lecture de `OSLSR_EL1` (op0=2, CRn=1, CRm=1,
op2=4), lue comme zéro : sans conséquence ; PSCI : VERSION 1.1, FEATURES (-1 pour les fonctions non
fournies), `CPU_ON`. Aucun accès MMIO sans périphérique, aucune écriture ignorée, aucun SMC/HVC inconnu,
aucune erreur d'exécution. Aucune table ACPI supplémentaire (IORT, ITS) n'a été nécessaire ; le MSI-X par
GICv2m et le repli INTx n'ont pas posé de problème visible.

virtio-blk en disque secondaire (`--nvme disk.raw --disk extra.raw`) : le bureau démarre toujours et le pilote
`viostor` de Windows négocie jusqu'à `DRIVER_OK` (`FV_VMM_TRACE_VIRTIO=1` journalise les changements d'état
du périphérique) : les deux modes sont donc validés, seul le démarrage *depuis* virtio-blk est exclu pour
cette installation.

### 9.3 Nouveautés dans le code

- `vm.rs` : `with_pmuv3` (PMUVer = 1), trace des registres d'identification (`--trace`) ; `hvf.rs` : constantes
  `SYS_ID_AA64*_EL1`. `dev/virtio_blk.rs` : trace d'état par `FV_VMM_TRACE_VIRTIO`.
- `tests/boot_windows.rs` : test **facultatif** (`FV_VMM_WINDOWS_DISK`, `FV_VMM_WINDOWS_VARS`, éventuellement
  `FV_VMM_WINDOWS_CODE`) : clone APFS du disque, démarrage en NVMe, attend une capture « de bureau »
  (luminance moyenne > 25 et plus de 2000 couleurs). Ignoré sans variables (même avec `FV_VMM_REQUIRE=1`).
  Mesuré : bureau en 20 s même en build de test.

### 9.4 Diagnostic : méthode réutilisable

1. Firmware DEBUG (`~/Library/Caches/Ferrovisor/fw-shell-debug/.../DEBUG_GCC/FV/QEMU_EFI.fd`, `--serial-log`) :
   l'exception EDK2 donne PC, module (`bootmgfw.pdb`) et décalage.
2. `hdiutil attach -imagekey diskimage-class=CRawDiskImage -readonly -nomount disk.raw` puis
   `diskutil mount readOnly disk6s1` : extraire `EFI/Microsoft/Boot/bootmgfw.efi` de la **copie**, lire
   l'instruction à (RVA = PC − base de chargement du module).
3. `--trace` : sorties inattendues (registres système, MMIO sans périphérique, PSCI).

### 9.5 Limites et suite

- Écran fixe 800×600 (ramfb) ; pas de clavier/souris (xHCI HID ou virtio-input à écrire), pas de réseau
  (« pas d'Internet » dans la barre des tâches), pas de TPM : Windows 11 démarre néanmoins (installation
  existante). Pas de pilote d'affichage accéléré.
- Le disque de `win11-sb` est lu en NVMe : pas d'arrêt ACPI propre testé (le bouton d'alimentation n'existe pas) ;
  `SYSTEM_OFF`/`SYSTEM_RESET` par PSCI restent disponibles.
- Démarrage depuis virtio-blk exigerait un Windows installé avec ce contrôleur.

## 10. Jalon 10e — une VM native utilisable depuis l'app comme une VM QEMU

Objectif : `fvctl start/status/screenshot/stop` et la fenêtre de l'app fonctionnent avec une VM
`backend=native`, **sans changer l'app** : `fv-vmm` parle les mêmes protocoles que QEMU sur les mêmes
sockets du bundle (`run/vnc.sock`, `run/qmp.sock`).

### 10.1 Ce qui est livré (`crates/fv-vmm/src/`)

| Module | Rôle |
|---|---|
| `vnc.rs` | Serveur RFB 3.8 sur socket Unix (sécurité None) : pixels BGRX 32 bits (ou 16 bits si demandé), rectangles Raw issus d'une différence par bandes avec l'image envoyée à chaque client, extensions utilisées par le client de l'app : ExtendedDesktopSize / `SetDesktopSize`, QEMU Extended Key Event, voyants (LED state), pointeur absolu. Une mise à jour n'est envoyée que sur demande du client. Les touches et boutons enfoncés sont relâchés à la déconnexion. |
| `dev/virtio_gpu.rs` | virtio-gpu 2D (type 16, classe PCI **0x0380** comme `virtio-gpu-pci` : en 0x0300 le firmware en fait la console et Windows reste noir). `GET_DISPLAY_INFO`, `GET_EDID` (EDID 1.4 à 100 dpi, comme QEMU), ressources 2D, `SET_SCANOUT`, `TRANSFER_TO_HOST_2D`, `FLUSH`, événement d'affichage + interruption de configuration pour le redimensionnement. Taille de départ annoncée 3840×2400 (comme le `xres/yres` de QEMU : fixe le segment mémoire de viogpudo) ; Windows ouvre alors 1920×1200 selon l'EDID. |
| `dev/virtio_input.rs` | Clavier et tablette virtio (type 18, évdev) ; voyants renvoyés par la file d'état. |
| `dev/virtio.rs` | Transport virtio-pci moderne générique (virtio-blk garde le sien) : files, caractéristiques, ISR/INTx, génération de configuration. Sous-système PCI `1af4:1100` comme QEMU (les INF de virtio-win l'exigent). |
| `dev/ged.rs` + `acpi.rs` | Périphérique d'événements ACPI générique (`ACPI0013`, SPI niveau haut) et bouton `PNP0C0C` : `_EVT` lit le registre puis `Notify(PWRB, 0x80)`. Drapeaux FADT « boutons à méthode de contrôle ». |
| `ctl.rs` | Socket de contrôle au protocole QMP : `qmp_capabilities`, `query-status`, `system_powerdown` (bouton ACPI), `system_reset`, `quit`, `screendump` (PNG), `send-key` (qcodes), erreurs `CommandNotFound`. |
| `console.rs`, `vmconsole.rs`, `keymap.rs` | Interface écran/entrées de la machine (ramfb ou virtio-gpu, clavier/tablette, voyants), table keysym/XT/qcode → évdev, pointeur ramené à 0..32767. Sans écran virtio actif, on retombe sur ramfb (écran du firmware). |

Options de `fv-vmm` : `--gpu ramfb|virtio`, `--gpu-size LxH`, `--input`, `--vnc unix:CHEMIN`,
`--qmp CHEMIN`, `--name`. Avec `--gpu virtio`, `etc/ramfb` n'est pas publié.

Backend (`crates/fv-backend/src/native.rs`) : `--nvme <bundle>/disk.raw` si présent (nouveau
`VmBundle::raw_disk_path`), `--iso` pour `install_iso`, firmware de production pour les VM avec
disque/ISO, `--gpu virtio` pour Windows 11 avec disque, `--vnc`/`--qmp`/`--input` toujours.
`start` attend pid + sockets série, VNC et QMP ; `stop` passe par QMP (`system_powerdown`, ou `quit`
avec `--force`, SIGTERM/SIGKILL en dernier recours) ; `send_keys`, `screendump`, `vm_run_state` par QMP.

### 10.2 Vérifications (copie jetable du disque de `win11-sb`, `cp -c`)

- Pilotes de la copie : `vioinput` et `viogpudo` présents ; Windows lie les deux entrées virtio et
  le virtio-gpu (1920×1200, `Écran` des Paramètres sans choix de résolution : comme sous QEMU).
- Clic par VNC (`vnc_click`) sur le bouton Démarrer : le menu s'ouvre ; frappe par VNC (`vnc_type`,
  disposition Windows français) dans la recherche : « calculatrice » trouve la Calculatrice ;
  `send-key` QMP (échap, entrée) fonctionnent. Captures dans le dossier de travail (voir rapport).
- `fvctl start/status/screenshot/stop win11-native` : OK (VM `win11-native`, `FV_HOME` court).
- `system_powerdown` : Windows affiche « Arrêt en cours » et l'invité s'éteint par PSCI `SYSTEM_OFF`
  (≈ 10 s) ; `fv-vmm` supprime ses sockets et son pid.

### 10.3 Limites connues

Cette liste est celle de la fin du jalon 10e ; l'arrêt intermittent, le réseau, le TPM, le canal
agent et les messages de `fvctl` ont été traités ensuite (§11). Restent : pas de curseur matériel (le
client de l'app dessine celui du Mac), pas de presse-papiers ni de partage de dossiers testés sous
le moteur natif.


## 11. Jalons 10i, 10f, 10d et correction de l'arrêt ACPI

### 11.1 Arrêt ACPI intermittent : cause et correction

Symptôme : avec virtio-gpu, Windows restait sur « Arrêt en cours » dans environ un tiers des essais
(un vCPU à 100 %, les autres en WFI). Le `sample` macOS d'un processus bloqué montre le vCPU 0 dans
l'invité (sorties fréquentes sur `PMCCNTR_EL0`, donc une boucle d'attente), la séquence de
commandes GPU étant identique à celle d'un arrêt réussi (`DETACH_BACKING`, `UNREF`,
`SET_SCANOUT(0)`) ; dans l'essai bloqué la dernière interruption n'est jamais acquittée.

Le problème disparaît presque dès que l'on trace (bug sensible au temps). Essais **sans effet
suffisant** : bit « INTx Disable » de la commande PCI (implémenté, conservé) ; réémission de la
ligne INTx après 5 ms par un chien de garde (conservé comme garde-fou). **Correction retenue :
MSI-X sur tous les périphériques virtio** (table en BAR4 + 0x4000, PBA en 0x5000, un vecteur par
file via le cadre MSI GICv2m, repli sur l'ISR/INTx si le pilote n'active pas MSI-X). Windows active
MSI-X pour le GPU et les interruptions partagées (une ligne INTx pour plusieurs périphériques)
disparaissent du chemin d'arrêt.

Mesure : 12 arrêts sur 12 réussis (≈ 10 à 12 s) sur des clones frais, puis 10 cycles
`fvctl start` + agent + `fvctl stop` sur la VM complète (agent, TPM, réseau) : 10 sur 10 réussis.

### 11.2 Nouveautés dans `fv-vmm`

`dev/virtio.rs` (MSI-X), `dev/virtio_console.rs`, `dev/tpm_crb.rs`, `dev/virtio_net.rs`,
`slirp.rs`, table ACPI `TPM2`, nœud device tree `tcg,tpm-tis-mmio`, options `--agent-socket`,
`--agent-port`, `--tpm`, `--net user|none`. Le backend `native` lance swtpm (état `tpm/`, comme
QEMU) et `fv-agent-relay <bundle> --native` avant le VMM, puis les arrête avec lui.

### 11.3 Canal agent (10i)

virtio-console (PCI 0x0780) multiport : 6 files (2 inutilisées pour le port 0, 2 de contrôle, 2 pour
le port 1). Le port 1 est nommé `io.github.ferrovisor.agent.0` (événements `PORT_NAME`, `PORT_OPEN`).
`fv-vmm` est **client** du socket Unix `run/agent-qemu.sock` servi par `fv-agent-relay` (reconnexion
chaque seconde ; l'état de connexion hôte est annoncé à l'invité par `PORT_OPEN`). Résultat :
`fvctl agent win11-native status` répond (agent 0.1.0), `exec`, `diag`, `resolution`, `scale`,
`launch` fonctionnent comme sous QEMU. Redimensionnement : `fvctl agent … resolution 1600 900`
change la résolution Windows et la taille du bureau VNC (vérifié par `vnc_resize`) ; un
`SetDesktopSize` VNC seul n'est pas appliqué par viogpudo (même comportement que QEMU : c'est
l'app qui relaie la demande à l'agent). Échelle 200 % appliquée à 1920×1200 ; à 1600×900 Windows
n'accepte que 150 % (limite de Windows, journalisée par l'agent).

### 11.4 TPM 2.0 (10f)

Interface CRB à 0x0904_0000 (registres LOC_STATE/CTRL/STS, INTF_ID, CTRL_REQ/STS/START, tampon
0x80..0x1000). Relais vers swtpm : socket de contrôle `run/tpm.sock`, `CMD_SET_DATAFD` (socketpair
transmis par SCM_RIGHTS), `CMD_SET_BUFFERSIZE`, `CMD_INIT` ; les commandes TPM passent sur le canal
de données. Le lien est créé une fois (swtpm `--terminate` s'arrête à la fermeture du contrôle) et
survit aux redémarrages de la VM. EDK2 (Tpm2DeviceLibDTpm) trouve le TPM par le nœud
`tcg,tpm-tis-mmio` ; il ne publie **pas** la table ACPI TPM2, que `acpi.rs` génère donc (rév. 3,
méthode de démarrage 7 = CRB, zone de contrôle en 0x0904_0040) avec le périphérique DSDT `MSFT0101`.
Trace : `FV_VMM_TRACE_TPM=1`. Résultat dans Windows : `tpmtool getdeviceinformation` → TPM 2.0
présent, initialisé, prêt pour le stockage ; `Win32_Tpm` : activé, activé, propriétaire. Limite :
`Get-Tpm` lancé par `fvctl agent exec` (LocalSystem, session 0) renvoie 0x80284001 ; non analysé.

### 11.5 Réseau (10d)

vmnet testé avec un petit programme C : sans entitlement `vmnet_start_interface` échoue (1001) ; signé
ad hoc avec `com.apple.vm.networking`, le processus est tué par AMFI (code 137). Conclusion : vmnet
est inutilisable sans profil d'approvisionnement Apple. Repli : NAT utilisateur maison
(`slirp.rs`, `dev/virtio_net.rs`, virtio-net MAC|STATUS, 2 files, sans file de contrôle). Réseau
10.0.2.0/24 : invité 10.0.2.15, passerelle 10.0.2.2, DNS 10.0.2.3 (relayé vers le premier
serveur de `/etc/resolv.conf`). ARP et DHCP répondus localement ; UDP relayé par un socket hôte par
flux ; TCP terminé dans le NAT (SYN-ACK après la fin de la connexion hôte non bloquante, retransmission
300 ms) ; ICMP par socket `SOCK_DGRAM` hôte. Un fil `poll(2)`. Résultat : IP DHCP 10.0.2.15,
`Test-NetConnection example.com -Port 443` réussi, `nslookup` et `ping 1.1.1.1` réussis, Edge affiche
https://example.com. Limites : pas de redirection de ports entrante, pas d'IPv6 (adresses
lien-local seulement), pas de fragmentation IP.

### 11.6 Messages de `fvctl`

« Moteur : natif (fv-vmm, Hypervisor.framework) » dans `status`, « fv-vmm pid » au démarrage et
« Ferrovisor (moteur natif fv-vmm) » pour la ligne firmware, selon le moteur de la VM.

### 11.7 Captures et reproduction

Captures dans le dossier de travail de la session (`…/scratchpad/w/` : `scale200b.png`,
`edge3.png`). Reproduire : cloner `disk-fresh.raw`, `fvctl start win11-native`, `fvctl agent
win11-native status`, `exec`, `resolution`, `scale`, `launch https://example.com`, `fvctl screenshot`.

## 12. Corrections après l'essai réel dans l'app (14/12) et jalon 10k

### 12.1 Résolution à l'ouverture de la fenêtre Écran (1920×1200 jusqu'au premier redimensionnement)

Symptôme reproduit hors de l'app (`fvctl agent … resolution`) : `SetDisplayConfig` échoue (code 8,
`STATUS_NO_MEMORY`) pour toute taille de plus de 4 194 304 pixels (2600×1600 passe, 2760×1688 non), même avec
`--gpu-size 5120x2880`.

**Cause réelle (sources de viogpudo, `VioGpuAdapter::StartDevice`)** : le segment mémoire de l'écran vaut
`max(16 Mio, pitch × hauteur du mode de démarrage, 4 × plus grand mode connu, taille du BAR0)`. Le « plus grand
mode connu » comprend la taille personnalisée, mais `BuildModeList` la **remplace par la valeur du registre
`PersistentDispMode0Width/Height`** (classe d'affichage `{4d36e968-…}\0000`) quand elle existe. Cette valeur
est écrite par chaque changement de résolution du pilote ; l'image maître avait gardé 1280×800 (installation),
donc la taille annoncée par l'hôte (`--gpu-size`) était ignorée et le segment restait à 16 Mio. Ce n'est pas
une limite propre à viogpudo ni à fv-vmm : sous QEMU, la même règle donne un segment large dès que la valeur
persistée ou le BAR0 est grande (la VM de l'utilisateur à 3024×1964 a une valeur persistée de cet ordre ;
`virtio-gpu-pci` n'a pas de BAR0). Mesuré ici : en mettant `PersistentDispMode0*` à 3840×2400 puis en
redémarrant, 3024×1964 et 3840×2400 passent.

**Correctif côté fv-vmm** : un **BAR0 de 64 Mio** (64 bits, sans contenu) sur le virtio-gpu (`FB_SEGMENT_BYTES`).
Avec `UsePhysicalMemory = 0` le pilote n'utilise que sa taille et alloue de la mémoire ordinaire ; le segment
devient `max(…, 64 Mio)` indépendamment du registre. Vérifié sur `win11-native` avec la valeur persistée à
1280×800 (état de l'image maître) : 3024×1964, 3840×2400, 5120×2880 et 5120×3200 sont appliqués (capture 3024×1964).
Coût : 64 Mio de mémoire invité non paginée pour le segment (au lieu de 16 Mio).

**Garde-fou conservé côté app** (`ResizePlanner.swift`, `DisplayResizeController.swift`) : si une taille de plus
de 4 194 304 pixels est refusée partout (ancien binaire fv-vmm, registre inattendu), un essai unique à la même forme
sous la limite, retenu par VM ; inactif en Cohérence et en mode virtio seul ; taille refusée redemandée à la
connexion de l'agent. Il ne se déclenche plus normalement avec le nouveau fv-vmm (la VM doit redémarrer avec lui :
le BAR est lu au démarrage du pilote). Tests : `ResizePlannerTests`.

### 12.2 Fiche VM

`VmInfo.engine_native` (fv-ffi) ; `EngineSummary` (FerrovisorKit, testé) : ligne « Moteur : Natif (fv-vmm,
Hypervisor.framework) », « Écran : Fenêtre fv-vmm » et « Firmware : Ferrovisor (version) · Secure Boot … » pour
une VM native (le moteur natif ne démarre que le firmware Ferrovisor), inchangé pour QEMU.

### 12.3 Journal vmm.log

La trace par commande TPM était déjà derrière `FV_VMM_TRACE_TPM` dans le code commité (cd052e8) ; le journal de
l'essai venait d'un binaire antérieur. Ajouts : rotation au démarrage (`vmm.log` > 1 Mio → `vmm.log.1`,
backend) et **borne en cours d'exécution** : un veilleur de `fv-vmm` tronque son propre journal (descripteur
`O_APPEND`) au-delà de 8 Mio (`logguard.rs`, testé).

### 12.4 Cohérence sur `win11-native` (par l'agent, sans l'app)

`fvctl agent win11-native windows` liste les fenêtres (Calculatrice, Bloc-notes : id, pid, rectangle, ordre Z,
application, `app_id`), `window … minimize|restore|close` agissent, `coherence on --work-area … --hold`
masque la barre des tâches et règle la zone de travail, `coherence off` les restaure (captures avant/pendant/après).
Rien ne manque côté natif : le flux (agent, VNC, résolution) est celui de QEMU. Le menu lui-même (⌃⌘C) n'a pas
été piloté (l'outil d'essai ne le peut pas) ; sa condition (`unavailableReason`) ne dépend que de l'état de la
VM, de l'agent et de l'écran, pas du moteur.

### 12.5 Arrêt ACPI : appui répété

Une fois (sur ~15 arrêts de l'essai), `system_powerdown` n'a rien fait sur un Windows resté ~12 min inactif
(écran de l'invité en veille : le premier appui est absorbé pour le réveil, comme sous QEMU, docs/phase-5a.md).
Le backend natif répète désormais l'appui toutes les 15 s (touche Maj d'abord pour réveiller l'écran), dans
la limite des 60 s.

## 13. Jalon 10j — instantanés

### 13.1 À froid (livré)

Même UX que sous QEMU (`fvctl snapshot take|list|restore|delete`, fenêtre Instantanés, clonage, `--shutdown`) :
`fv-core` capture déjà ensemble UEFI + TPM + `config.json` ; le backend natif remplace l'instantané interne
qcow2 par un **clone APFS du disque brut** : `snapshots/<id>.disk.raw` (`clonefile(2)`, instantané, aucune place
au départ, repli sur copie). Restauration transactionnelle : le clone est refait à côté (`disk.raw.restore`)
puis renommé sur `disk.raw` (atomique). Suppression possible VM en marche (simple fichier). Jamais de clone ni de
restauration sur un disque ouvert (`AlreadyRunning`). `native_snapshot.rs` (tests de cycle complet).
Vérifié sur `win11-native` : instantané `S1` VM arrêtée, démarrage, création de `C:\snaptest.txt`, arrêt,
`restore S1`, redémarrage : fichier absent ; `delete` nettoie le clone.

### 13.2 À chaud (livré en 2D, 14/12)

`fvctl snapshot <vm> take|restore|list|delete` fonctionne à chaud sur une VM native **en 2D** (`display.gpu =
virtio`), avec les mêmes métadonnées et la même UX que sous QEMU (`fv-core` inchangé dans son déroulement : pause,
copie UEFI/TPM/config, sauvegarde de la mémoire, reprise). **En 3D (`virgl`) l'instantané à chaud est refusé** avec
un message explicite (`live_snapshot_support` : « … pas pris en charge avec l'accélération 3D (l'état du moteur de
rendu de l'hôte ne peut pas être sauvegardé) : repassez l'affichage en 2D … ou faites un instantané à froid ») ;
l'app propose alors l'arrêt de Windows puis l'instantané à froid. Même refus pour un disque virtio-blk (non utilisé
par le backend, qui n'emploie que NVMe).

#### Conception retenue (et écarts avec le plan initial)

- **Pause** (`vmsnap.rs`) : QMP `stop` met `want = true`, envoie `hv_vcpus_exit` jusqu'à ce que chaque vCPU se soit
  garé **entre deux sorties** (point de garage en haut de la boucle `vcpu_main` : une sortie en cours, PSCI ou accès
  MMIO, est terminée avant ; l'état copié est donc toujours cohérent et rien n'est à rejouer). Les vCPU hors tension
  ou en attente de `CPU_ON` comptent comme garés. Le **portail global** (`snap::Gate`, fermé ensuite) arrête les
  acteurs asynchrones : thread NVMe (`process_pending`), NAT `slirp` et entrées VNC (`VirtioHandle::poll`), console
  agent, TPM (une commande en vol se termine, aucune nouvelle ne démarre). Écart avec le plan : pas de `RwLock`
  (équité non garantie) mais un portail maison (Mutex + Condvar, réentrant par thread, `pause(timeout)` qui rouvre en
  cas de dépassement) ; les vCPU n'y entrent jamais (ils se garent eux-mêmes). `cont` rouvre le portail.
- **Sauvegarde** (`fv-save-state {state, ram, disk-clone}`, VM en pause) : fichier d'état versionné
  `snapshots/<id>.vmstate`, RAM dans `snapshots/<id>.ram` (fichier creux : les blocs de 16 Kio nuls ne sont pas
  écrits), disque cloné par `clonefile` dans `snapshots/<id>.disk.raw` **au même instant** (VM figée, donc
  cohérent avec la mémoire : c'est le disque que `restore` remet via `apply_disk_snapshot`, comme à froid). Les
  fichiers sont écrits sous `.partial` puis renommés ; l'état est publié en dernier (sa présence atteste que
  le reste est complet) ; un échec ne laisse rien. Le backend natif renvoie la taille (état + RAM allouée).
- **Format** (`snap.rs`, magie `FVSNAP`) : en-tête (format, version du VMM, taille de RAM, nombre de vCPU, empreinte
  lisible de la configuration matérielle : `cpus, ram, acpi, gpu:WxH, input, net, agent, tpm, guestfwd, NVMe
  [taille de bloc + w/r]`), puis une section par élément (`vm`, `vcpuN`, `gic`, `bus:<nom>`, `pci:<emplacement>:<type>`,
  chacune avec sa version) et une somme de contrôle FNV-1a. Au chargement, **avant toute modification**, refus net
  (en français) si : magie ou format inconnu, somme invalide, RAM / vCPU / matériel différents, section absente,
  section de version inconnue, section en trop. Le message remonte dans `fvctl` ; le rollback du cœur remet disque,
  UEFI, TPM et config d'origine (vérifié avec une erreur TPM provoquée pendant la mise au point).
- **vCPU** (`hvf.rs`, `VcpuState`) : X0-X30, PC, CPSR, FPCR/FPSR, Q0-Q31 (`hv_vcpu_get/set_simd_fp_reg` ; le setter
  prend un vecteur par valeur : appel par `asm!` AAPCS64, le type SIMD n'étant pas autorisé en FFI stable), ~40
  registres système EL1 (dont clés de pointeurs authentifiés, TPIDR*, CNTV_CTL/CVAL, SCXTNUM, MDSCR), masque du
  minuteur virtuel, décalage du minuteur et **registres ICC** du GIC (PMR, BPR0/1, AP0R0, AP1R0, CTLR, IGRPEN0/1).
  Lus par le fil propriétaire en se garant ; écrits par le fil propriétaire à la restauration (statut de
  alimentation `Power::Resume`). Ordre : registres système, X/PC/CPSR, SIMD, décalage du minuteur, CNTV_CVAL puis
  CNTV_CTL, masque, ICC.
- **Temps** : à la restauration le décalage du minuteur virtuel est recalculé pour que `CNTVCT = valeur sauvegardée +
  temps réel écoulé depuis la sauvegarde` : l'invité voit donc l'heure avancer comme si la VM était restée en pause
  (pas de saut en arrière, pas de saut parasite du minuteur). Le RTC PL031 mémorise son décalage par rapport à l'heure
  de l'hôte. **Vérifié** : après chaque restauration, l'heure de Windows suit celle du Mac à la seconde près
  (`FV_VMM_RESTORE_CLOCK_FROZEN=1` désactive le rattrapage, diagnostic). Remarque sans lien avec le jalon : l'horloge
  Windows de `win11-native` affiche l'heure UTC comme heure locale (1 h de moins que le Mac) avant comme après.
- **GIC** : `hv_gic_state_create/get_size/get_data` à la sauvegarde ; `hv_gic_set_state` à la restauration, une fois
  les vCPU créés et **avant** leur première exécution ; les registres ICC sont écrits ensuite par chaque vCPU ; puis
  `restore_irq()` de chaque périphérique ré-affirme ses lignes (INTx, SPI) d'après l'état restauré.
- **Restauration dans un `fv-vmm` neuf démarré en pause** (`--paused` : vCPU non démarrés, portail fermé). Le cœur
  fait `restore_stopped` (disque, UEFI, TPM, config) puis `start(paused)` (swtpm et relais d'agent démarrent comme
  d'habitude) puis QMP `fv-load-state`, puis `cont`. Aucune sortie de VM en cours n'est modifiée : l'ancienne
  machine est arrêtée avant.
- **Périphériques sérialisés** (chacun avec test aller-retour) : PL011, PL031, GED, flash VARS (mode, cycle, état,
  verrous + empreinte du contenu : le fichier `efi-vars.fd` est rétabli par le cœur ; refus si l'empreinte diffère),
  fw_cfg (sélecteur, décalage, DMA, fichiers inscriptibles dont ramfb : l'écrivain est rejoué), configuration PCI +
  BAR, MSI-X (table, PBA, masque), transport virtio (files : adresses, `last_avail`, vecteurs ; statut, fonctions,
  ISR, génération), virtio-input (sélecteurs, voyants, événements en attente), virtio-console (messages de contrôle,
  état des ports ; l'agent se reconnecte tout seul, le nouveau processus ré-annonce l'ouverture du port),
  virtio-net (aucun état : file de réception vidée), virtio-gpu 2D (ressources avec pixels creux, support, scanout,
  taille demandée, image présentée), NVMe (registres, files admin et E/S, phase, guichets, coalescence, MSI-X),
  TPM CRB (registres + blobs swtpm permanent et volatil par `CMD_GET_STATEBLOB` ; à la restauration `CMD_STOP`,
  `CMD_SET_STATEBLOB`, `CMD_SET_BUFFERSIZE`, `CMD_INIT`, et relance d'une commande en cours). Le `slirp` n'est pas
  sauvegardé : le nouveau processus repart avec l'adresse DHCP fixe (10.0.2.15), les connexions TCP en cours sont
  perdues (remise à zéro côté invité), les nouvelles fonctionnent.
- **Découverte swtpm** : `CMD_GET_STATEBLOB` renvoie le blob entier d'un coup (longueur > 3072) et
  `CMD_SET_STATEBLOB` en veut un seul message (longueur totale + données) : pas de découpage en morceaux.
- **Corrigé dans `fv-core`** : la restauration « avec mémoire » sauvegarde le disque d'origine
  (`keep_backup`) ; elle visait `disk.qcow2` même pour une VM native (`No such file or directory`). Elle utilise
  maintenant le disque que la VM emploie réellement (`disk.raw` pour le natif).

#### Vérifications sur `win11-native` (2D, clone neuf du disque maître, `FV_HOME` court)

Scénario : l'agent crée `C:\fvtest\note.txt`, `launch` ouvre Bloc-notes dessus (sans frappe), instantané à chaud,
l'agent ferme Bloc-notes et modifie le fichier, `restore`.
- Bloc-notes réapparaît (même fenêtre, même pid) avec le texte d'origine ; fichier d'origine relu par l'agent ;
  bureau réactif (clic sur Démarrer par un client VNC écrit pour l'essai : le menu s'ouvre) ; heure de Windows =
  heure du Mac (à 1 s près, au décalage UTC près) ; agent reconnecté en 0,2 s ; `Test-NetConnection` vers la
  passerelle (10.0.2.2) et vers example.com:80 : réussis.
- **Cinq cycles** prise / modification / restauration de suite : tous identiques. `chkdsk C:` en lecture seule à
  la fin : « Windows a analysé le système de fichiers sans trouver de problème ».
- Mesures (RAM 4 Gio, APFS) : **prise 3,5 à 8,8 s** (dont ~1 s de pause, le reste écriture de la RAM creuse),
  **restauration 3,4 à 4,1 s** (démarrage du processus + lecture de la RAM + reprise), taille 3,9 Gio (état de 18 Mio
  + 3,9 Gio de RAM non nulle) ; le disque cloné ne coûte rien au départ.
- **Régression à froid** : `take` VM arrêtée, démarrage, écriture d'un fichier, arrêt, `restore` : fichier absent ;
  la liste distingue « à froid » de « avec mémoire » ; `delete` supprime clone, état et RAM.
- Tests : aller-retour pour chaque appareil (PL011, PL031, GED, flash, fw_cfg, PCI/MSI-X, virtio générique, GPU 2D,
  input, NVMe, TPM avec faux swtpm), conteneur (somme, version, refus de compatibilité), portail, RAM creuse,
  `VcpuState`, refus 3D du backend.

#### Limites connues et suite

- Pas de test d'intégration automatisé qui démarre Windows (il faut un disque de 64 Gio) ; la vérification a été faite
  à la main, protocole ci-dessus.
- 3D : refusée (état de `virglrenderer` non sérialisable). virtio-blk : refusé (le backend n'utilise que NVMe).
- Connexions TCP de l'invité ouvertes au moment de la prise : perdues (le NAT repart à neuf).
- Un fichier d'état d'une autre version du format (`FORMAT_VERSION`) est refusé net ; le disque cloné reste
  utilisable (restauration « disque seul »).
- Un instantané pris avec un `fv-vmm` d'une autre version du VMM (`VMM_VERSION`) est refusé de même.
- Observé une fois : après un arrêt forcé (`stop --force`) suivi d'un redémarrage immédiat, le démarrage de Windows
  est resté inactif (vCPU en WFI) plus de 5 minutes ; un nouvel arrêt forcé puis démarrage a été normal. Non
  reproduit, probablement lié à l'arrêt sale du disque ; à surveiller.

## 14. Jalon 10k — dossiers partagés, presse-papiers, glisser-déposer

Mécanisme sous QEMU (vérifié dans `sharing.rs` / `qemu.rs`) : **Samba de Homebrew (`smbd`)** lancé *par
connexion* (mode inetd) par le `guestfwd` du réseau « user » de QEMU vers `10.0.2.4:445` ; l'agent monte
`\\10.0.2.4\<partage>` sur la lettre configurée (`MountShare`), un partage `FerrovisorTransfer` (Mac → Windows,
lecture seule) et `FerrovisorOutbox` (Windows → Mac) servent le glisser-déposer. Ni virtiofs ni vsock.

Porté au moteur natif :
- `fv-vmm --guestfwd 10.0.2.4:445=<commande>` (répétable) : le NAT maison (`slirp.rs`) lance la commande par
  connexion (`/bin/sh -c exec …`, propre groupe de processus, entrée/sortie = socket TCP de la boucle locale ;
  une `AF_UNIX` fait échouer `get_remote_hostname` de smbd, mesuré) ;
- le backend native prépare le partage comme QEMU (`sharing::prepare_for_vm`, partagé : smb.conf, mot de passe,
  compte Samba), passe `--guestfwd` et écrit le marqueur `run/share.active` (que les liens d'agent exigent pour
  `MountShare`/`MountTransfer`) ;
- correction du NAT trouvée par cet essai : la **fenêtre TCP de l'invité** vers l'hôte restait fermée quand
  l'hôte (smbd, signature SMB) consommait lentement et aucun ACK de réouverture n'était envoyé : un export de
  3 Mio s'arrêtait à 1 Mio (code Windows 59 après 60 s). Un ACK de mise à jour de fenêtre est maintenant émis.

Vérifié sur `win11-native` (dossier partagé réglé par `fvctl share set`) : `MountResult ok` (Z:), `TransferResult
ok`, `agent export` de 0,5 / 3 / 20 Mio livrés avec SHA-256 identique, `clipboard-put` (Mac → Windows par le
partage de transfert) ; tests unitaires `slirp` (analyse, écho, envoi de 3 Mio par `guestfwd`).
**Presse-papiers** (texte, fichiers) : passe par l'agent (virtio-console), sans dépendance au moteur ;
`clipboard-set` et `clipboard-put` répondent. **Glisser-déposer** Mac → Windows : mêmes partages, donc porté ;
Windows → Mac : `export` ci-dessus. Le geste de glisser lui-même (souris) n'a pas été exécuté (pas de frappes
à l'aveugle) : même chemin de code que QEMU.
Point d'attention : `smbd` en mode inetd se termine par une alerte interne (`scavenger.c` assert, journal
`shares/logs/log.samba-dot-org-smbd`) à la déconnexion d'une session ; sans effet sur le partage (une
instance par connexion), identique sous QEMU.

### Observation à suivre

Deux démarrages sur environ dix ont vu `fv-vmm` mourir sans message à ≈ 30 s (cause trouvée : la commande
guestfwd pouvait recevoir/émettre un signal de groupe, corrigé par `process_group(0)`, non reproduit ensuite)
et deux autres rester sur « Start boot option » (CPU ≈ 2 %, firmware 3840×2400) juste après un `stop --force` ;
non reproduits après la correction ni sur 8 démarrages suivants. À surveiller (attente d'interruption perdue ?).

## 15. Jalon 10h — la 3D (virtio-gpu 3D : Venus et Neptune/D3D11) dans `fv-vmm`

### 15.1 Comment QEMU branche virglrenderer (lu dans `hw/display/virtio-gpu-virgl.c`, QEMU 11.1.4)

- **Initialisation** : `virgl_renderer_init(cookie, flags, callbacks)` une fois par processus. Drapeaux utilisés par le
  lanceur 3D : `VENUS`, `NEPTUNE`, `RENDER_SERVER` (le rendu tourne dans le processus `virgl_render_server`, un
  processus fils par contexte), `ASYNC_FENCE_CB`, plus `USE_EGL`/GL (ANGLE) quand `virgl=on`. Les rappels (`version 3`)
  donnent `write_context_fence(cookie, ctx_id, ring_idx, fence_id)`. Environnement (posé par le script
  `qemu-system-aarch64-d3d`) : `NPT_BACKEND=dxmt`, `NPT_D3D11_LIBRARY_PATH` / `NPT_DXGI_LIBRARY_PATH` →
  `libdxmt-native.dylib`, `RENDER_SERVER_EXEC_PATH`, `DYLD_FALLBACK_LIBRARY_PATH` (MoltenVK).
- **Capsets** : `VIRGL`=1, `VIRGL2`=2, `VENUS`=4, `DRM`=6, `NEPTUNE`=7, annoncés par `GET_CAPSET_INFO` (0x108) et lus par
  `GET_CAPSET` (0x109, `virgl_renderer_fill_caps`). La configuration PCI (20 octets) porte `num_capsets` et
  `blob_alignment` (16 Kio, bit `BLOB_ALIGNMENT`). Bits de fonction : `VIRGL`, `EDID`, `RESOURCE_BLOB`, `CONTEXT_INIT`.
- **Contextes** : `CTX_CREATE` (0x200, avec `context_init` = capset dans l'octet bas, nom du processus invité) →
  `virgl_renderer_context_create_with_flags` ; `CTX_DESTROY`, `CTX_ATTACH/DETACH_RESOURCE` (0x201-0x203).
- **Commandes** : `SUBMIT_3D` (0x207) → `virgl_renderer_submit_cmd` ; blobs : `RESOURCE_CREATE_BLOB` (0x10c) →
  `virgl_renderer_resource_create_blob`, `RESOURCE_MAP_BLOB` (0x208) → `virgl_renderer_resource_map` puis
  `memory_region_init_ram_ptr` dans la région de mémoire partagée de l'hôte (**BAR4**, capacité PCI de type 8 « shared
  memory », `id` 1), `RESOURCE_UNMAP_BLOB` (0x209), `SET_SCANOUT_BLOB` (0x10d). Réponses : `OK_MAP_INFO` (0x1106, mode de
  cache). Les codes 0x20a/0x20b sont **faux** : ne pas les confondre avec 0x10c/0x10d.
- **Fences** : une commande portant `FLAG_FENCE` n'est pas terminée tout de suite : avec un `ring_idx`
  (`FLAG_INFO_RING_IDX`) QEMU appelle `virgl_renderer_context_create_fence(ctx, MERGEABLE, ring, fence_id)` ; la réponse
  part quand le rappel `write_context_fence` signale la fin. `virgl_renderer_poll()` est appelé périodiquement (fd
  `poll`/`eventfd` côté QEMU). Contexte 0 ou inconnu : réponse immédiate.
- **Cookies** : un pointeur opaque passé à `virgl_renderer_init`, rendu à chaque rappel (chez nous : jeton statique).

### 15.2 Portage dans `fv-vmm`

- **`crates/fv-vmm/src/virgl.rs`** : liaison par `dlopen`/`dlsym` de `libvirglrenderer.1.dylib` (jamais liée : sans
  elle `fv-vmm` se construit et tourne en 2D, seul `--gpu virgl` échoue avec un message clair). Préfixe cherché dans
  `--3d-prefix`, `FV_VMM_3D_PREFIX`, `~/.ferrovisor/qemu-3d-next`, `~/Library/Application Support/Ferrovisor/qemu-3d-next`.
  Le contenu du préfixe n'est jamais modifié (lecture seule). Initialisation sans GL :
  `NO_VIRGL | VENUS | NEPTUNE | RENDER_SERVER | ASYNC_FENCE_CB` (sans `THREAD_SYNC`, avec le correctif
  `scripts/lib/virgl-venus-hvf.patch` déjà dans la bibliothèque : `virgl_renderer_poll` libère les fences).
  Capsets proposés : Venus (4) et Neptune (7). Aucune copie dédiée de virglrenderer n'a été nécessaire.
- **`crates/fv-vmm/src/dev/virtio_gpu3d.rs`** : périphérique virtio-gpu 3D (même identifiant PCI `1af4:1050`). Le
  transport (fil vCPU) ne fait que dépiler la file 0 et envoyer la commande à **un fil unique `virtio-gpu3d`** qui possède
  tous les appels virglrenderer, la table de ressources et l'état 2D (`VirtioGpu`, réutilisé tel quel pour GOP/UEFI,
  `GET_DISPLAY_INFO`, EDID, ressources 2D). Les réponses repassent par `VirtioBackend::poll`. Les fences viennent du
  rappel `write_context_fence` (global, relayé au fil) ; avec des fences en attente, le fil appelle `poll()` toutes les 2 ms.
  Les ressources `RESOURCE_CREATE_3D` simples (texture 2D, une couche, un niveau : les surfaces primaires créées par le
  noyau du pilote `viogpu3d`) sont servies par le chemin 2D, faute de moteur GL ; tout autre `CREATE_3D`/`TRANSFER_*_3D`
  répond `ERR_UNSPEC` (sans GL, `virgl_renderer_create_fence` échoue de toute façon).
- **Fenêtre de blobs (`hostmem.rs`, `virtio.rs`)** : BAR2 64 bits préfetchable de 4 Gio (le BAR4 est pris chez nous par
  les registres virtio) avec la capacité « shared memory » (type 8, `id` 1). Fond de RAM anonyme mappé par `hv_vm_map`
  (une erreur de données ISV=0 est fatale dans `vm.rs`) ; un blob remplace la plage par un `hv_vm_unmap` partiel du fond
  puis un `hv_vm_map` du pointeur rendu par `virgl_renderer_resource_map` (hôte, décalage et taille alignés sur 16 Kio ;
  sinon refus propre, l'invité retombe sur les transferts) ; la libération remet le fond. Un déplacement du BAR par
  le micrologiciel/Windows remappe le tout (rappel `BarHook`). Vérifié : le `hv_vm_unmap` partiel d'un mapping plus
  grand est accepté par Hypervisor.framework (aucun refus journalisé sur les blobs de Venus et de Neptune).
- **Affichage** : le pilote ne présente que par `SET_SCANOUT_BLOB`. Le blob Neptune/DXMT est un segment de mémoire partagée
  (`virgl_renderer_resource_get_info().fd`, propriété de virglrenderer) : on le `mmap` en lecture seule et on copie le
  rectangle dans l'image VNC toutes les 16 ms, seulement s'il a changé (équivalent du correctif `qemu-fv-scanout.patch`,
  à 33 ms). `SET_SCANOUT` 2D reprend la main.
- **Options** : `fv-vmm --gpu virgl [--hostmem MIB] [--3d-prefix DIR]` ; `display.gpu=virgl` (déjà dans la configuration,
  `fvctl gpu <vm> virgl`) sélectionne ce périphérique pour une VM native (`crates/fv-backend/src/native.rs` :
  `--gpu virgl --hostmem <taille QEMU>` et `--3d-prefix` déduit du lanceur 3D). Trace : `FV_VMM_TRACE_GPU3D=1`.
- **Arrêt et redémarrage** : le moteur de rendu est unique par processus : le fil précédent est arrêté (contextes,
  ressources, mappings libérés) avant d'en lancer un autre.

### 15.3 Essai sur `win11-native` (clone neuf de `disk-fresh.raw`, `FV_HOME` court, `FV_VMM` = `target/signed/fv-vmm`)

1. Démarrage 2D, agent connecté, `fvctl gpu win11-native virgl`, redémarrage en 3D (le pilote 2D `viogpudo` répond encore,
   écran GOP).
2. `fvctl agent win11-native gpu-driver install --testsigning --reboot` : certificat, mode test, `pnputil` ; le pilote est
   publié (`oem14.inf`). **Blocage rencontré dans l'image** : une politique Code Integrity signée de l'image invitée
   (« Ferrovisor drivers (signée) », `a0e4ef86…`, appliquée, hors mode test) refuse le chargement de `viogpu3d.sys`
   (événements 3077/3004, erreur 39). Retirée sur cette VM jetable avec `citool --remove-policy` ; à traiter côté
   installateur (retrait ou politique supplémentaire) avant d'exposer la 3D dans l'app. Secure Boot est bien inactif.
3. Avec le pilote chargé : `Red Hat VirtIO GPU 3D controller | OK`. Premiers défauts trouvés et corrigés :
   - `RESOURCE_CREATE_3D` refusé → le noyau du pilote abandonnait la 3D : surfaces primaires servies en 2D (voir ci-dessus) ;
   - mes constantes `CREATE_BLOB`/`SET_SCANOUT_BLOB` (0x20a/0x20b) étaient fausses (0x10c/0x10d) et `OK_MAP_INFO` valait
     0x1105 au lieu de 0x1106.
4. Résultats après correction :
   - bureau Windows affiché par le chemin 3D (blobs Neptune → copie dans l'image VNC, 1024×768) :
     `~/Library/Caches/Ferrovisor/native-win/captures/10h-bureau-3d.png` ;
   - journal hôte : « Neptune renderer initialized », contextes Neptune créés pour `dwm.exe`, `LogonUI.exe`, etc. ;
     `RESOURCE_CREATE_BLOB`/`MAP_BLOB`/`SUBMIT_3D` avec fences, sans erreur de mapping ;
   - `d3d11_probe.exe` : `D3D11CreateDevice` = 0, niveau 11_0, texture de rendu et relecture OK ;
   - `dxdiag /t` : carte « Red Hat VirtIO GPU 3D controller », pilote 100.6.101.58000, DDI 11.1, **niveaux 11_1 … 9_1**,
     WDDM 2.2, 4096 Mo dédiés (comme sous QEMU) ;
   - `vk_probe.exe` : `Virtio-GPU Venus (Apple M5)`, Vulkan 1.1, `vkCreateDevice` OK, triangle rendu par le GPU hôte et relu
     conformément (blobs Venus mappés dans la fenêtre de 4 Gio) ;
   - Edge s'affiche (composition par Neptune) : `10h-edge-3d.png` ; **`edge://gpu` (WebGL/WebGPU) n'a pas pu être lu** : y
     aller demande de la saisie au clavier dans Windows (interdite ici), et un `launch` d'un schéma `edge://` ou d'un
     fichier `.html` n'a pas ouvert de page. À refaire à la main.
5. **Performance** (`vnc_perf`, 10 s, pas de 16 ms, 1024×768) : **59,9 images/s** (plafond de la mesure), latence moyenne
   **11 ms** (max 15 ms) ; `fv-vmm` à ≈ 175 % de CPU pendant la mesure (≈ 316 % au pic de démarrage), RSS ≈ 3,5 à 4,8 Gio
   (invité 4 Gio ; la fenêtre de 4 Gio de blobs n'est pas résidente tant qu'elle n'est pas touchée). Repères 7a sous
   QEMU : ≈ 33 images/s, latence 4 ms, ≈ 34 % de CPU, 1,1 Gio de RSS (autre VM, 1440×900) : les chiffres ne sont pas
   comparables strictement (résolution, QEMU de l'utilisateur actif en parallèle sur le même GPU, intervalle de copie 16 ms
   contre 33 ms).

### 15.4 Limites et suites

- **Pas de GL/virgl** (`VIRGL`/`VIRGL2` non proposés, bit `F_VIRGL` seulement annoncé pour le pilote) : pas d'OpenGL
  hôte ; D3D12 absent (comme sous QEMU, § 7a) ; D3D9/OpenGL inchangés.
- **Redémarrage interne de l'invité** : corrigé (§ 15.5.2). Politique Code Integrity : détectée et signalée par
  `gpu-driver install` (§ 15.5.3).
- Le préfixe 3D de l'app embarquée (`Resources/qemu-3d`) n'est pas encore un candidat de `virgl::find_prefix`.
- Tests : `hostmem` (alignement, fond → blob → fond, déplacement du BAR) et `native::gpu_3d_selon_le_mode`.

### 15.5 Finitions 3D (14/12)

#### 15.5.1 Résolution en 3D (suit la fenêtre)
Diagnostic sur `win11-native` : le `SetDesktopSize` VNC arrivait bien jusqu'au pilote (événement de configuration,
puis `GET_DISPLAY_INFO` ; `VIOGPU_GET_CUSTOM_RESOLUTION` renvoyait la nouvelle taille, visible dans
`fvctl agent … diag`) mais Windows restait à l'ancien mode : `viogpuap.exe`, censé appliquer cette taille
(`SetDisplayConfig`) sur l'événement `Global\VioGpuResolutionEvent0`, ne change rien sous Ferrovisor, et le pilote 3D
refuse l'escape `SET_CUSTOM_RESOLUTION` (`0xC0000206`), donc la voie « agent » du 2D ne s'applique pas. Aucun
`GET_EDID` n'est redemandé par le pilote après un redimensionnement : l'EDID n'est pas en cause.
Correctif (côté invité, `guest/fv-agent/src/viogpu.rs::follow_driver_size`, lancé par l'assistant de session) : une
boucle à 1 s compare la taille personnalisée du pilote 3D au mode courant et applique l'écart par
`SetDisplayConfig` (ce que ferait viogpuap), avec une temporisation de 15 s sur une même cible en échec. Inactive sans
pilote 3D (2D inchangé). Mesures : 1280×800, 2766×1688 (le VNC arrondit à 2760), 3024×1964, 3840×2400 suivent la
fenêtre en 1 à 12 s ; échelle 200 % applicable (`fvctl agent … scale 200`, recommandé 100 %, maximal 400 % à cette
taille) ; retour à 1024×768 vérifié. Capture : `captures/10j-3d-3840x2400-200pct.png`. Latence de l'ordre de la seconde
(sondage), à remplacer par l'attente de l'événement si on l'ouvre en élevé.

#### 15.5.2 Redémarrage depuis Windows (PSCI SYSTEM_RESET)
Cause : `SwtpmLink::power_cycle` envoyait `CMD_SHUTDOWN` (3) à swtpm, qui **termine le processus** (`swtpm_ioctl -s`) ;
l'écriture suivante (`SET_BUFFERSIZE`) échouait en `Broken pipe` et `fv-vmm` s'arrêtait. Correctif : `CMD_STOP` (14),
qui arrête le TPM sans terminer swtpm et le laisse relançable par `INIT`. Vérifié sur `win11-native` en 3D, deux fois
(`Restart-Computer -Force` par l'agent) : « redémarrage de la machine », contexte virgl recréé, agent revenu et bureau
affiché en ~30 s (`captures/10j-reboot-3d-bureau.png`, `captures/10j-reboot-3d-2.png`). Le contexte virgl unique par
processus est bien détruit/recréé (`npt: destroying Neptune context`). Le test en 2D n'a pas été refait (le chemin
TPM/GIC/PCI est commun) ; à confirmer sur un clone neuf du disque maître.

#### 15.5.3 `gpu-driver install` et politique Code Integrity
`GpuDriverStatus` expose `ci_policies` (`citool.exe --list-policies --json` : politiques appliquées, non système, hors
mode audit). `install` s'arrête à l'étape `politique-ci` avec un message actionnable si une telle politique existe
(rien n'est modifié) ; l'option explicite `--remove-ci-policy` (`fvctl agent <vm> gpu-driver install --testsigning
--remove-ci-policy`) la retire par `citool --remove-policy` (suivi d'un redémarrage). Jamais de retrait silencieux ;
l'app (fv-ffi) n'a pas l'option. Tests unitaires du filtrage (`parse_ci_policies`). Le chemin « politique présente »
n'a pas été joué dans une VM (la VM n'a plus de politique non système).

#### 15.5.4 `edge://gpu` (lu sans frappe)
Edge lancé dans la session par un raccourci `.lnk` (`--remote-debugging-port`), contenu de la page lu par le protocole
DevTools (texte des shadow DOM) ; `--headless --dump-dom/--screenshot` échoue (code 1002) depuis le service SYSTEM.
Résultat sous viogpu3d : **WebGL : Hardware accelerated, WebGPU : Hardware accelerated**, Canvas et Compositing
accélérés, OpenGL activé, GPU0 « Red Hat VirtIO GPU 3D controller » (pilote 100.6.101.58000) actif,
`GL_RENDERER = ANGLE (VirtIO … Direct3D11 vs_5_0 ps_5_0)`, ANGLE/D3D11, Direct3D D3D12/Vulkan « Not supported »,
Rasterization « Unavailable ». Edg/158.0.4370.61.
Observation : après avoir tué Edge (`taskkill`) l'écran est resté noir dans les captures jusqu'au redémarrage de
Windows (l'invité tournait et continuait à envoyer des `TRANSFER`/`FLUSH`) : un scanout 3D perdu à investiguer.

## 16. Corrections après le second essai réel dans l'app (14/12)

Essai : app de test (`FV_HOME` jetable), `win11-native` en 2D. Cohérence, redimensionnement par la fenêtre et affichage
fonctionnent ; cinq défauts corrigés ci-dessous. **Rien n'a pu être piloté à l'écran dans l'app pendant cette session**
(le pilotage de l'interface a été interrompu par l'utilisateur) : voir « Reste à valider à l'écran » en fin de section.

### 16.1 Taille initiale non appliquée (agent déjà connecté avant l'ouverture de la fenêtre)

**Cause établie par des mesures sans l'app** (`vnc_resize`, `fvctl agent … resolution`) : l'écran de Windows s'éteint
au bout de **5 minutes sans entrée** (plan « Utilisation normale » : `VIDEOIDLE` = 300 s sur secteur, 180 s sur
batterie ; image noire observée 5 min après le démarrage, capture réduite de 1,25 Mo à 60 Ko). Écran éteint, le
pilote d'affichage ignore tout changement : `SetDesktopSize` reste sans effet, et `fvctl agent … resolution`
répond **« appliquée »** sans que le framebuffer change (2460×1566 demandé, 2000×1300 appliqué seulement après un
appui sur Maj par VNC). Sur cette image Windows, le chemin virtio ne fait de toute façon rien (`viogpuap` absent) :
tout passe par le repli agent, 3 s après la demande virtio. Dans le scénario de l'essai (VM démarrée, agent connecté,
la fenêtre n'est ouverte que plus tard), la demande partait donc vers un écran éteint et le planificateur déclarait
la taille « refusée » **définitivement** (jusqu'à un changement de taille voulue : le redimensionnement manuel). Le
correctif précédent (« redemander à la connexion de l'agent ») ne servait que si l'agent se connectait après
l'ouverture.

Corrections (`ResizePlanner`, nouveau `ResizeDriver`, `DisplayResizeController`) :
- `ResizePlanner.windowOpened` (appelé par `DisplayResizeController.attach`) : à l'ouverture de la fenêtre, toute
  taille restée sans effet est redemandée, que l'agent soit déjà connecté ou non (sans couper une demande en vol) ;
- **nouvelles tentatives automatiques** d'une taille restée sans effet sur tous les chemins : après 5 s, 15 s, 30 s
  puis toutes les 60 s tant que l'écran est affiché (`ResizePlanner.retryDelays`) ; elles remplacent l'abandon définitif.
  Une nouvelle taille voulue, un changement de taille venu de l'invité, la connexion de l'agent et l'ouverture de la
  fenêtre les relancent aussitôt. Mode « virtio seul » (3D) inchangé (toutes les 10 s) ;
- avant chaque demande, le contrôleur envoie le réveil d'écran (Maj RFB, au plus une fois toutes les 10 s) ;
- la logique du contrôleur (agent connecté/déconnecté, refus de l'agent, ouverture) est extraite dans
  `FerrovisorKit/ResizeDriver.swift`, **testée sans AppKit** (`ResizeDriverTests` : agent déjà connecté à l'ouverture,
  écran éteint puis réveil, fenêtre ouverte avant l'agent, reconnexion de l'agent, taille déjà bonne, chemin agent
  mémorisé) ; `ResizePlannerTests` couvre la cadence des tentatives, `windowOpened`, la limite de surface.
  QEMU 2D/3D et Cohérence : mêmes chemins qu'avant (la Cohérence garde `allowsReduction = false`, le mode 3D son
  attente de 8 s et le sondage toutes les 10 s).

**Journal** (`os.Logger`, sous-système `io.github.ferrovisor.app`, catégorie `resize`, niveau `notice`) : taille voulue,
vue (points, échelle), agent connecté/déconnecté, chaque envoi (`SetDesktopSize`, `SetResolution`), réussite (chemin,
durée), échec, refus de l'agent, nouvelle tentative (numéro d'échec), raison d'attente (une ligne par changement).
Lecture :

    log show --last 10m --predicate 'subsystem == "io.github.ferrovisor.app" AND category == "resize"' --style compact

(Les chaînes sont `privacy: .public` : lisibles sans réglage particulier.)

### 16.2 Écran noir après inactivité

- Réveil d'écran **en natif** : existe, c'est le même code que sous QEMU (`VMDisplay.wakeGuest` : Maj RFB, à
  l'ouverture de la vue, au survol, avant chaque demande de taille, en Cohérence) ; le serveur VNC de `fv-vmm`
  annonce l'événement de touche QEMU étendu comme QEMU. Vérifié : écran noir (VM inactive 5 min) rallumé par une
  frappe VNC, la résolution demandée entre-temps est alors appliquée.
- **Choix : l'extinction d'écran est désactivée dans l'invité, en permanence** (comme Parallels pour une VM), pas
  seulement fenêtre visible : un écran éteint casse aussi le redimensionnement hors fenêtre, l'instantané, le
  premier appui ACPI. Au démarrage du service, l'agent (`guest/fv-agent/src/power.rs`, commandes dans
  `logic::power_commands`, testées) lance `powercfg` : `monitor-timeout-ac/dc 0`, `standby-timeout-ac/dc 0`,
  `hibernate-timeout-ac/dc 0` et `VIDEOCONLOCK 0` (écran de verrouillage), puis `/setactive`. Idempotent, rejoué à
  chaque démarrage du service, identique sous QEMU et sous le VMM natif. L'agent se met à jour tout seul à la
  connexion (`checkAgentUpdate`). Pour revenir au comportement de Windows : `powercfg /change monitor-timeout-ac 5`.

### 16.3 Cohérence : ⌘A/⌘C arrivaient comme Win+A / Win+C

Mapping avant correction (`KeyboardForwarder`, mode `translate`, `guest_layout` Windows français) : ⌘ et Ctrl étaient
**toujours positionnels** et ⌘ était transmise comme la touche Windows (`docs/phase-2a.md`) : ⌘C = Win+C (Copilot),
⌘A = Win+A (réglages rapides). Deuxième défaut sur clavier **AZERTY** : `CoherenceShortcuts.reservedByMac` testait le
*code* de la touche : la touche « A » a le code 0x0C (position du Q), donc ⌘A était prise pour ⌘Q (« réservée au Mac »)
et retombait dans `keyDown` (Win+A).

Correction (`FerrovisorKit/CommandShortcuts.swift`, utilisée par `KeyboardForwarder`, donc par la fenêtre et la
Cohérence) :
- ⌘ + une **lettre** (avec ou sans Maj) est envoyée comme **Ctrl + la même lettre**. La lettre est celle que produit
  la touche sur le Mac (`charactersIgnoringModifiers`) : en mode « Traduire » elle est retapée sous la disposition de
  l'invité (`send_char`, Ctrl maintenu), donc ⌘A reste Ctrl+A sur AZERTY ; en mode « Positions physiques », Ctrl +
  position de la touche ; repli sur la position ANSI pour les dispositions non latines ;
- lettres traduites : toutes sauf **H, M et Q** (⌘Q, ⌘H, ⌘M restent au Mac : quitter, masquer, réduire ; ⌘Espace,
  ⌘Tab, ⌘` aussi en Cohérence) ; ⌘ avec Ctrl ou Option (⌃⌘C, ⌥⌘S…), chiffres, flèches, Espace, Tab : inchangés
  (touche Windows + la touche). ⌘N, ⌘W et les autres raccourcis des menus de l'app passent à Windows quand l'invité a
  le focus (avant : le menu les prenait) ; hors focus (fenêtre non capturée), le Mac garde tout ;
- **⌘ seule** garde son rôle (menu Démarrer) : l'appui n'est transmis que si une autre touche non traduite suit
  (⌘E = Win+E) ; un appui-relâchement de ⌘ sans autre touche envoie un appui bref de la touche Windows ; après un
  ⌘C, relâcher ⌘ n'ouvre rien ;
- la touche Windows déjà enfoncée côté invité est relâchée avant Ctrl+lettre (sinon Win+Ctrl+C) ;
- réglage : menu **Clavier > « ⌘ = Ctrl pour les raccourcis »** (préférence de l'app `commandShortcutsToControl`,
  activée par défaut, valable pour toutes les VM) ; désactivé, l'ancien comportement (Win) revient.
- `CoherenceShortcuts.reservedByMac(keyCode:characters:flags:)` : décision par caractère (AZERTY correct).

Tests (`CommandShortcutsTests`) : lettres, H/M/Q, combinaisons non traduites, AZERTY (codes 0x0C et 0x00), dispositions
non latines, séquences (Ctrl, Maj, relâchement de Win, positions physiques), ⌘ seule, ⌘ consommée, réservés.

### 16.4 Presse-papiers Windows ↔ Mac en natif

Essai avec l'app de test ouverte (VM `win11-native`, sans toucher à l'interface), effet vérifié par capture :
- Windows → Mac : Bloc-notes, texte tapé par VNC (`vnc_type`), Ctrl+A puis Ctrl+C par VNC (`vnc_key d59 ca u59 …`) →
  `pbpaste` contient exactement le texte du Bloc-notes (fins de ligne converties en LF) ;
- Mac → Windows : `pbcopy`, puis Ctrl+A, Ctrl+V par VNC dans le Bloc-notes → le texte du Mac remplace le contenu
  (capture : « MAC-VERS-WIN-2026 », 17 caractères) ;
- `fvctl agent … clipboard-set` ne remonte pas au Mac : attendu (anti-boucle : la modification est notre propre écriture).
Rien à corriger : le presse-papiers passe par l'agent (virtio-console), indépendant du moteur. Le presse-papiers du Mac
a été remis à son état d'avant (vide) après l'essai. Nouvel outil de test : `crates/fv-display/examples/vnc_key.rs`
(gestes `d<code>` `u<code>` `t<code>` `c<caractère>` `w<ms>`).

### 16.5 `fvctl stop` au-delà de 60 s

Mesures sur `win11-native` (2D), `fvctl stop` chronométré, Cohérence active (`coherence on --hold`, bail renouvelé,
Bloc-notes ouvert avec des onglets non enregistrés) :
- écran allumé : arrêt en **3,3 s** ;
- écran de l'invité éteint par Windows (5 min d'inactivité) : arrêt en **18 s** : le premier appui ACPI est absorbé
  pour le réveil, la répétition du backend (15 s) arrête Windows. Le cas « > 60 s » de l'essai n'a **pas été
  reproduit** (une seule fois sur 3 arrêts chronométrés, sans cause visible dans `vmm.log`).

Corrections :
1. le **premier appui n'est plus absorbé** : le backend natif envoie Maj (QMP `send-key`) 0,8 s avant le premier
   `system_powerdown` (il ne le faisait qu'à la répétition) ;
2. avec l'écran toujours allumé (§ 16.2), le cas « écran éteint » disparaît pour une VM utilisée avec l'agent à jour ;
3. **message de délai exact** : après les 60 s, le backend (natif **et** QEMU) accorde encore une marge de 10 s
   (`process::STOP_GRACE`, `wait_gone_with_grace`) avant de dire que l'invité n'a pas éteint la VM : un Windows qui
   s'éteint juste après (applications ouvertes à fermer, Cohérence) n'est plus signalé en échec. Le message donne la
   durée réellement attendue et n'accuse plus à tort (`stop_timeout_message` : « après 70 s … Windows attend peut-être
   une application ouverte : réessayez dans un instant ou avec --force »). Tests : `process::tests`.
Piste restante si le cas se reproduit : un Windows qui attend la fermeture d'une application (boîte « cette
application empêche l'arrêt ») ; `fvctl stop --force` reste le recours, et l'app arrête Windows par l'agent
(`shutdownWindows`) quand il est connecté.

### 16.6 Reste à valider à l'écran (non fait : pilotage de l'interface interrompu)

À faire dans l'app de test, VM `win11-native`, avec le journal ouvert
(`log stream --predicate 'subsystem == "io.github.ferrovisor.app" AND category == "resize"'`) :
1. démarrer la VM depuis l'app, attendre « agent connecté », **attendre plus de 5 minutes** (écran de Windows éteint
   si l'agent n'est pas à jour), puis « Afficher l'écran » : la fenêtre doit passer à sa taille (journal :
   `fenêtre ouverte`, `envoi virtio`, éventuellement `nouvelle tentative`, `réussi par …`) ; refaire avec la fenêtre
   ouverte avant le démarrage ;
2. Bloc-notes en fenêtre et en Cohérence : ⌘A, ⌘C, ⌘V, ⌘X, ⌘Z, ⌘S, ⌘F : actions Ctrl (pas Win+…) ; ⌘ seule : menu
   Démarrer ; ⌘E : Explorateur ; clavier AZERTY ; menu Clavier > « ⌘ = Ctrl » décoché : ancien comportement ;
3. écran noir : plus d'extinction (vérifié sans l'app : capture inchangée au-delà de 5 min après la mise à jour de l'agent).
