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
| ACPI (RSDP/XSDT/FADT/MADT/GTDT/DSDT/MCFG/SPCR/IORT) via fw_cfg table-loader | Windows | 10c | À faire |
| MSI-X + files multiples + thread d'E/S, `virtio-queue`/`vm-memory` | performances | 10c | À faire |
| virtio-net sur **vmnet.framework** (mode partagé NAT ; l'entitlement `com.apple.vm.networking` est restreint : à tester en ad hoc, repli sur utilisateur « slirp » minimal ou vmnet en hôte uniquement) | réseau | 10d | À faire |
| virtio-rng, virtio-console, virtio-input (clavier/souris/tablette), 16550 | confort | 10e | À faire |
| TPM 2.0 : interface CRB MMIO vers un socket swtpm (comme aujourd'hui) | Windows 11 | 10f | À faire |
| NVMe (Windows installe sans pilote virtio) et xHCI (clavier, souris, USB) | installation | 10g | À faire |
| virtio-gpu 2D puis 3D (pilote viogpu3d, Venus/virgl via ANGLE/Metal) et affichage direct dans l'app (surface partagée au lieu de VNC) | Windows 11 | 10h | À faire |
| virtio-vsock → agent invité (phase 2b) à la place de virtio-serial | outils invité | 10i | À faire |
| Snapshots à chaud (état vCPU, GIC `hv_gic_state_*`, RAM, périphériques) | snapshots | 10j | À faire |
| Mode Cohérence, dossiers partagés (virtiofs ou vsock), presse-papiers | fonctions Ferrovisor | 10k | À faire |
| Secure Boot / variables : déjà couvert par le firmware EDK2 maison (phase 8) | | 10l | Hérité |
| Installation complète de Windows 11 ARM sous `native`, parité fonctionnelle, bascule du défaut | | 10m | À faire |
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

- Pas encore d'ACPI, de MSI-X, de réseau, de TPM, de GPU, d'USB : **aucun Windows possible sous `native`**.
- Les vCPU secondaires ne sont jamais démarrés par EDK2 : PSCI `CPU_ON` n'est vérifié qu'en test
  unitaire (le noyau Linux ou Windows l'exercera).
- Le menu de démarrage est piloté par des touches simulées (pas d'amorçage direct du shell).
- virtio-blk traite les requêtes dans le thread du vCPU, file unique, INTx.
- La flash CODE est mappée depuis une copie privée inscriptible du fichier (le fichier n'est jamais
  modifié).
- `stop` natif : SIGTERM = extinction immédiate (pas d'ACPI, donc pas de bouton d'alimentation virtuel).
- `fvctl native-smoke` et `create --backend native` ne modifient aucune VM existante.
