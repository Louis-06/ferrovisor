# Plan « Rust maximum » (étapes 19a à 19k)

Date : 2026-12-19. Document d'analyse, **aucun code modifié**. Objectif de l'utilisateur : le plus de Rust possible ;
Swift seulement pour l'interface macOS ; aucune dépense ; aucun binaire tiers précompilé.

Convention : **[obs]** = observé dans le dépôt (référence `fichier:ligne`), **[supposé]** = connaissance générale non
vérifiée ici (rien n'a été téléchargé ni cherché sur le réseau). Les chemins personnels sont écrits `~/…`.

---

## 1. Mesure : la part de Rust aujourd'hui

`tokei` et `cloc` ne sont pas installés. Mesure par `wc -l` (lignes brutes : code + commentaires + lignes vides),
hors `target/`, `build/`, `app/.build/`, hors code tiers.

| Langage | Fichiers | Lignes | Remarque |
|---|---:|---:|---|
| **Rust** (`crates/` + `guest/`) | 228 | **126 444** | dont tests intégrés ; `fv-vmm` 24 752, `fv-net` 21 978, `fv-core` 15 449, agent Windows 13 723, agent Linux 8 846, `fv-backend` 8 690, `fvctl` 7 181, `fv-image` 6 420, `fv-ffi` 4 813 |
| **Swift** écrit à la main (`app/Sources` + `app/Tests`) | 105 | **21 356** | interface 9 522 + `FerrovisorKit` 6 429 + `ProxyKit` 672 + relais du Dock 210 + tests 4 523 |
| Swift **généré** par UniFFI (`FerrovisorKit/Generated/fv_ffi.swift`) | 1 | 13 479 | non compté (régénéré à chaque construction) |
| C / en-têtes C écrits à la main | 7 + 3 | ≈ 650 | `fv-net-helper/csrc/shim.c` 220, `guest/3d-probes/*` 340 (+53 d'en-têtes), `scripts/lib/*.c` 91 ; `fv_display.h` (41) existe en 2 copies |
| Shell | 14 | 1 100 | `scripts/*.sh` + `scripts/lib/verify-3d-stack.sh` |
| Python | 2 | 223 | `scripts/lib/angle-stage.py` (209), `find_sdk_clt.py` (14) |
| PowerShell | 2 | 122 | `scripts/lib/guest-*.ps1` (exécutés **dans** Windows) |
| Patch C (virglrenderer) | 1 | 93 | `scripts/lib/virgl-venus-hvf.patch` |
| Généré en-tête C UniFFI | 1 | 2 671 | non compté |

Total écrit à la main hors Rust ≈ **23 500** lignes (dont 91 % de Swift). **Part de Rust aujourd'hui : ≈ 84 %**
(126,4 k / 149,9 k). En ne comptant que le code livré (hors tests, hors scripts), Swift pèse 16,8 k contre ≈ 110 k de
Rust, soit environ 87 % de Rust.

Part estimée après le plan : voir §6 (≈ 86 % si on se limite aux chantiers qui retirent des dépendances ; ≈ 91 % si
on descend aussi la logique Swift).

---

## 2. Inventaire de ce qui n'est pas du Rust

Légende « livré » : **L** = livré à l'utilisateur (dans l'app ou installé à côté) ; **C** = seulement à la construction ;
**E** = requis par l'utilisateur à l'exécution (installé par lui, non livré).

### 2.1 Swift (`app/`)

| Élément | Lignes | Rôle | Qui l'utilise | Livré |
|---|---:|---|---|---|
| `Sources/Ferrovisor/*` (30 fichiers : `ContentView`, `DetailView`, `NewVMSheet`, `Topology*`, `Coherence*`, `VMDisplayView`, modèles `*Model.swift`…) | 9 522 | Interface SwiftUI/AppKit, fenêtres, modèles d'état | l'app | L |
| `Sources/FerrovisorKit/` logique **pure** (sans AppKit : `CoherenceLogic` 849, `TopologyLogic` 525, `TopologyLayout` 230, `TopologyActions` 161, `ResizePlanner` 321, `AgentClient` 301, `CaptureLogic` 298, `FileTransferFlow` 287, `NetworkLogic`/`15b`/`15d`/`15e` 692, `AppGroups` 214, `TunnelLogic` 208, `LinuxDesktop` 179, `LinuxCreation` 177, `ImageCatalogLogic` 153, `SnapshotLogic` 94, `EngineSummary` 106, `Gpu3dFlow` 103, `DisplayGeometry` 81, `ActivationGate` 79, `InstallProgress` 50, `DropFlow` 45, `MissingToolsHint` 36, `UnexpectedStop` 28) | ≈ 5 200 | Règles, textes, calculs, machines à états ; chaque fichier se dit « logique pure, testée » (`CoherenceLogic.swift:3-4` par ex.) | l'app + tests Swift (4 096 lignes) | L |
| `FerrovisorKit` collé à Apple : `KeyComposer` (Carbon, `UCKeyTranslate`), `KeyTranslation`, `ModifierSync`, `MenuTarget`, `CommandShortcuts` | ≈ 420 | Clavier et menus macOS | l'app | L |
| `FerrovisorKit/VmService.swift` (598) + `VMDisplay.swift` (149) | 747 | Enveloppe de l'ABI UniFFI + accès pixels | l'app | L |
| `Sources/ProxyKit` (`ProxyBundle` 278, `ProxyIPC` 161, `UnixSocket` 233) | 672 | Génère les `.app` relais du Dock (CryptoKit, ImageIO, **appelle `/usr/bin/codesign`**, `ProxyBundle.swift:193-194`) ; IPC par socket Unix | l'app + relais | L |
| `Sources/FerrovisorAppProxy/main.swift` | 210 | Relais du Dock (un processus AppKit par application Windows) | copié dans chaque `.app` relais | L |
| `Tests/*` | 4 523 | Tests de la logique ci-dessus | développement | C |
| `Sources/FerrovisorFFI` (`stub.c` 1 ligne + en-têtes générés) | – | Cible C pour le module Swift | construction | C |

### 2.2 Scripts de construction et d'installation

| Fichier | Lignes | Rôle | Livré |
|---|---:|---|---|
| `scripts/build-app.sh` | 98 | Assemble `Ferrovisor.app` : `cargo`, `uniffi-bindgen`, `swift build`, `cp`, `codesign` | C |
| `scripts/build-vmm.sh` | 30 | `cargo build` + `codesign --entitlements` de `fv-vmm`, copie dans `~/.ferrovisor/bin`. **`fv-vmm` n'est pas embarqué dans l'app** [obs] (`build-app.sh` ne le copie pas) | C |
| `scripts/build-guest.sh` | 46 | Agent Windows via `llvm-mingw` lu dans `../toolchains/llvm-mingw` (`build-guest.sh:11`) ; vérifie les DLL importées avec `objdump` | C |
| `scripts/build-guest-linux.sh` | 42 | Agent Linux musl, `rust-lld` seul, contrôle d'en-tête ELF par `od` | C |
| `scripts/build-net-helper.sh` | 30 | Compile l'assistant réseau | C |
| `scripts/install-net-helper.sh`, `uninstall-net-helper.sh` | 138 | **Livrés dans l'app** (`Resources/net-helper/`), exécutés en root par `osascript` (`NetworkModel.swift:158-159`) | **L** |
| `scripts/build-firmware.sh` | 193 | EDK2 (git figé, `aarch64-elf-gcc`, `iasl`) → `~/.ferrovisor/firmware` | C (le `.fd` est un artefact utilisé à l'exécution) |
| `scripts/build-3d-stack.sh` | 149 | LLVM 15.0.7, gn, ANGLE, libepoxy, DXMT, virglrenderer (`brew install meson ninja cmake pkgconf molten-vk vulkan-loader vulkan-headers spice-protocol epoll-shim rapidjson`, `build-3d-stack.sh:68`) | C |
| `scripts/package-3d-stack.sh` | 170 | `install_name_tool`, `codesign`, `otool` pour rendre la pile relocalisable | C (produit un préfixe **L** facultatif) |
| `scripts/build-viogpu3d.sh` + `lib/guest-*.ps1` | 94 + 122 | Construit le pilote Windows 3D **dans une VM** avec Visual Studio, WDK, winget | C |
| `scripts/build-3d-probes.sh`, `net-probe.sh` | 29 | Sondes (llvm-mingw / Swift) | C |
| `scripts/lib/verify-3d-stack.sh`, `angle-stage.py`, `find_sdk_clt.py` | 304 | Vérifications et préparation de l'arbre ANGLE | C |
| `scripts/lib/dxmt-smoke.c`, `virgl-neptune-probe.c`, `virgl-venus-hvf.patch` | 184 | Essais et correctif de virglrenderer | C |
| `guest/3d-probes/*.c` | 340 | Sondes Vulkan/D3D11 pour Windows ARM64 | C |

### 2.3 C dans le dépôt

- `crates/fv-net-helper/csrc/shim.c` (220) : callbacks par **blocs Objective-C** de `vmnet`, compilé par `build.rs` avec
  `cc` + `ar` (`crates/fv-net-helper/build.rs:12,28`). Livré (l'assistant réseau root). [obs]
- `crates/fv-ffi/include/fv_display.h` (41) : ABI C manuelle, copiée vers `app/Sources/FerrovisorFFI/include/`
  (`build-app.sh:30`). Livré (en-tête, pas du code).

### 2.4 Outils externes appelés par le code Rust (`Command::new`, relevé exhaustif)

| Outil | Où [obs] | Pourquoi | Remplaçable | Livré |
|---|---|---|---|---|
| `swtpm` | `fv-backend/src/native.rs:578`, `tools.rs:28-31` | TPM 2.0 de Windows 11, protocole contrôle/données relayé par `fv-vmm/src/dev/tpm_crb.rs` | voir §3.1 | E (Homebrew) |
| `smbd`, `pdbedit` | `sharing.rs:40-41` (chemins Homebrew figés), `sharing.rs:522`, `fv-net/src/nat.rs:356` (`/bin/sh -c exec <smbd>`) | Dossiers partagés + glisser-déposer + boîte d'envoi | voir §3.2 | E (Homebrew) |
| `hdiutil` | `tools_media.rs:652,675,854`, `unattend.rs:300` | Monter l'ISO virtio-win ; fabriquer les ISO « Outils » et « unattend » | **oui** | système macOS |
| `plutil` | `tools_media.rs:693` | Convertir la sortie plist de `hdiutil attach` en JSON | **oui** (disparaît avec `hdiutil`) | système |
| `curl` | `tools_media.rs:371` (ISO virtio-win 877 Mo), `fv-secureboot/src/ms.rs:140` (certificats Microsoft) | Téléchargements | **oui** : `ureq` + `rustls` existent déjà dans `fv-catalog` | système |
| `openssl` | `fv-secureboot/src/keys.rs:64-74,139-170` (genpkey, req, x509) | Clés RSA et certificats X.509 du Secure Boot | **oui** | Homebrew `openssl@3` sinon `/usr/bin/openssl` |
| `codesign` | `fv-backend/src/native.rs:107` (lire l'entitlement de `fv-vmm`) | Choisir le `fv-vmm` signé | **oui** (lecture) | système |
| `sandbox-exec` | `fv-helper-common/src/sandbox.rs:144` | Cloisonnement de l'assistant réseau | non (c'est l'API Seatbelt, aucune alternative publique) | système |
| `/usr/bin/defaults` | `fv-core/src/regional.rs:12` | Lire locale/clavier du Mac | **oui** (CoreFoundation préférences par FFI, ou lecture du plist) | système |
| `networksetup`, `route` | `fv-net/src/egress.rs:188,215` | Noms matériels des interfaces, route par défaut | **oui** (`getifaddrs`, `sysctl NET_RT_DUMP`/socket PF_ROUTE ; SystemConfiguration par FFI) | système |
| `/bin/ps` | `fv-net/src/tunnel.rs:1597` | Détecter un processus | **oui** (`libproc`/`sysctl`) | système |
| `pbcopy` | `fvctl/src/main.rs:2826` | Presse-papiers de la CLI | oui (NSPasteboard par FFI) ou on garde | système |
| `cloudflared`, `tailscale` | `fv-net/src/tunnel.rs:439,1273`, noms aux lignes 24-25 | Tunnels publics, **jamais téléchargés ni embarqués** (`tunnel.rs:2`) | non (clients Go, protocoles propriétaires/complexes) | E (facultatif) |
| `iasl` | `fv-vmm/src/acpi.rs:1130-1168` | **Test seulement** : valide les tables ACPI, ignoré s'il est absent | inutile (déjà facultatif) | C |
| `cc`, `ar` | `fv-net-helper/build.rs:12,28` | Compile `shim.c` | oui si le shim passe en Rust | C |
| `sh -n` | `fv-image/src/linuxinstall/answers.rs:470` | **Test** : syntaxe des scripts de première installation | non nécessaire | C |
| Invité Windows : `powercfg.exe`, `cmd.exe`, `pnputil`, `bcdedit` (via `gpudriver.rs`) | `guest/fv-agent/src/power.rs:28`, `exec.rs:40`, `gpudriver.rs:188` | Dans Windows | partiellement (API Win32) | L (dans l'invité) |
| Invité Linux : `sh`, `gnome-extensions`, `systemctl`/service, `modprobe` | `guest/fv-agent-linux/src/exec.rs:41`, `assistant/gnome.rs:389`, `service.rs:260`, `desktop.rs:329-391` | Dans Linux | non (commande utilisateur / service systemd) | L (dans l'invité) |

Appels Swift : `/usr/bin/codesign` (`ProxyBundle.swift:194`), `/usr/bin/osascript` (`NetworkModel.swift:159`, demande de mot de passe de macOS pour l'installation de l'assistant). Aucun `citool`, `ssh-keygen`, `bcdedit` ou `pdbedit` en dehors de ce qui est listé [obs : recherche `Command::new` dans `crates/` et `guest/`] ; `bcdedit` n'apparaît que comme commande **dans Windows** (`gpudriver.rs`).

### 2.5 Programmes tiers livrés ou requis

| Programme | Langage | Rôle | Provenance [obs] | Livré |
|---|---|---|---|---|
| **EDK2** (`ferrovisor-aarch64-code.fd`, vars) | C | Firmware UEFI Secure Boot, TPM2, AHCI | compilé par nous (`build-firmware.sh`, tag `edk2-stable202611` + un correctif amont) ; la chaîne `aarch64-elf-gcc`, `acpica` vient de Homebrew | E (artefact dans `~/.ferrovisor/firmware`) |
| **swtpm + libtpms** | C | TPM | **bouteille Homebrew précompilée** | E |
| **Samba** (`smbd`, `pdbedit`) | C (+ Python à la construction) | Partage de fichiers | **bouteille Homebrew précompilée** | E |
| **virglrenderer** (+ patch) + `virgl_render_server` | C | Décodage Venus/Neptune | compilé par nous | L facultatif (préfixe 3D ≈ 58 Mio) |
| **DXMT** + **LLVM 15.0.7** | C++ | Direct3D 11 → Metal | compilés par nous | L facultatif (DXMT) ; LLVM : C seulement |
| **ANGLE**, **libepoxy** | C++/C | Requis pour compiler/charger virglrenderer | compilés par nous | ANGLE non livré par défaut ; libepoxy livré |
| **MoltenVK**, `vulkan-loader`, `vulkan-headers` | C++ | Vulkan → Metal (Venus) | **Homebrew précompilé** (`build-3d-stack.sh:68`) ; non livré par défaut | C |
| **virtio-win 0.1.302** (NetKVM, viostor, vioinput, viogpudo, vioserial, viofs…) | C | Pilotes Windows ARM64 | ISO Fedora, SHA-256 vérifié (`tools_media.rs:18-27`) ; **binaires signés Red Hat/Microsoft** | L (copiés dans l'ISO « Outils ») |
| **viogpu3d** (KMD + Mesa/Neptune) | C/C++ | Pilote 3D Windows | construit dans une VM, signé avec un certificat de test (`build-viogpu3d.sh`) ; paquet 3,5 Mo | L |
| **llvm-mingw** | C/C++ | Éditeur de liens et bibliothèques pour l'agent Windows et les sondes | dossier `../toolchains/llvm-mingw`, **provenance non établie dans le dépôt, probablement précompilé [supposé]** | C |
| **Visual Studio / WDK / winget / Git / Python (dans l'invité)** | – | Construire viogpu3d | Microsoft, dans une VM jetable | C |
| `cloudflared`, `tailscale` | Go | Tunnels | Homebrew ou app, choisi par l'utilisateur | E (facultatif) |
| Python 3.15 Homebrew + `mako pyyaml packaging`, `meson`, `ninja`, `cmake`, `gn`, `pkgconf` | – | Construction de la pile 3D | Homebrew / pip | C |
| Xcode, Metal Toolchain, SDK | – | `swift build`, `codesign`, `xcrun metal` | Apple | C |

### 2.6 Dépendances Rust qui contiennent du C

`cargo metadata --locked --offline` : 261 paquets, 20 dans l'espace de travail.

| Crate | Nature | Qui la tire [obs] | Remarque |
|---|---|---|---|
| **`ring` 0.17.14** (`links = ring_core_0_17_14_`) | **C + assembleur** compilé par `cc` | `rustls` → `ureq` + `rustls` dans `fv-catalog` (`fv-catalog/Cargo.toml:15-16`), donc `fv-core`, `fv-ffi`, `fvctl` | seul vrai morceau de C/asm tiers dans les crates ; `fv-vmm`, `fv-net`, `fv-backend`, `fv-image` n'en dépendent pas |
| `cc` 1.13 | outil de construction (de `ring`) | – | – |
| `core-foundation-sys`, `windows-sys` (3 versions), `linux-raw-sys`, `js-sys`, `wasm-bindgen-shared` | déclarations d'ABI, **pas de C compilé** | `uniffi`/`chrono`/`rustix`/agent Windows | à ne pas compter comme du C |
| `uniffi` 0.33 | génération de bindings Swift (macros + `uniffi-bindgen`) | `fv-ffi` | aucune bibliothèque C ; produit 13 479 lignes de Swift et 2 671 d'en-tête |
| `flate2`, `miniz_oxide`, `lzma-rust2`, `png`, `sha2`, `vm-fdt`, `acpi_tables` | Rust pur | – | `fv-vmm` ne dépend d'**aucune** crate `-sys` |

Aucune crate `-sys` « enveloppe de bibliothèque C » au sens strict (pas de `openssl-sys`, `libz-sys`, `libgit2-sys`…).
`fv-vmm` lie Hypervisor.framework à la main (`#[link(name = "Hypervisor", kind = "framework")]`, `hvf.rs:49`) et charge
virglrenderer par `dlopen` (`virgl.rs:196-199`).

---

## 3. Évaluation élément par élément

Échelle d'effort : S ≤ 2 jours, M ≈ 1 semaine, L ≈ 2 à 4 semaines, XL > 1 mois.

### 3.1 TPM : `swtpm` + `libtpms`

- **Faisable en Rust ?** **Non à court terme.** Je ne connais pas de simulateur TPM 2.0 complet en Rust mûr [supposé] : les crates
  `tss-esapi`, `tpm2-protocol` et similaires sont des **clients** ; le TPM de Microsoft OpenVMM/OpenHCL est écrit en
  Rust mais **enveloppe la référence C `ms-tpm-20-ref`** [supposé]. Écrire le nôtre revient à implémenter la spécification TPM 2.0
  (RSA/ECC, séances, NV, politiques, PCR, hiérarchies, sauvegarde d'état) avec RustCrypto : **XL**, risqué (BitLocker et
  l'attestation de Windows 11 sont intolérants aux écarts), et l'état existant des VM (`<vm>/tpm/`, format swtpm) devrait être migré.
  Le jeu minimal utile à Windows 11 est plus petit mais le risque de sécurité est réel.
- **Ce que ça remplacerait** : un processus C et sa dépendance Homebrew.
- **Option réaliste (M)** : construire `libtpms` + `swtpm` **depuis les sources** (script épinglé, comme EDK2) au lieu de la
  bouteille précompilée, pour respecter « pas de binaire tiers précompilé ». `libtpms` dépend d'OpenSSL (libcrypto) [supposé : à
  vérifier, LibreSSL de macOS ne suffit probablement pas].
- **Option intermédiaire (L)** : lier `libtpms` statiquement dans `fv-vmm` par `build.rs` (`cc`), ce qui supprime le processus,
  le socket et `native.rs:564-600`. Le C reste, mais livré dans notre binaire et compilé par nous. Il faut OpenSSL compilé aussi.
- **Doit rester non Rust** pour l'instant. Décision D2.

### 3.2 Samba → virtio-fs en Rust dans `fv-vmm`

- **État observé** : aucun périphérique virtio-fs dans `fv-vmm` ; les documents l'envisagent (`docs/conception-linux.md:270` :
  « faisable… 4 à 6 semaines », libkrun le fait sur macOS ; `docs/phase-16e.md:156`). `fv-vmm` possède déjà tout le support virtio
  (`dev/virtio.rs` 1 303 lignes, périphériques blk, net, input, console, gpu, rng) et l'accès mémoire de l'invité (`hostmem.rs`).
- **Linux : oui, bon rapport.** Le noyau des quatre distributions gère `mount -t virtiofs` [obs : `phase-16e.md:156`, à vérifier
  sur chaque noyau]. L'agent Linux monte aujourd'hui CIFS par l'appel système `mount` (`guest/fv-agent-linux/src/share.rs:3,217`) : il suffirait de
  changer le type (`virtiofs`), plus de réseau `10.0.2.4`, plus de mot de passe dans `/etc/ferrovisor/share.conf`.
  Il faut : le périphérique (id 26, file de priorité + files de requêtes, tag), un serveur FUSE minimal (INIT, LOOKUP, FORGET, GETATTR,
  SETATTR, OPEN/RELEASE, READ, WRITE, READDIR/READDIRPLUS, CREATE, MKDIR, UNLINK, RMDIR, RENAME, STATFS, FLUSH, FSYNC, xattr facultatif)
  et un « passthrough » macOS (descripteur de dossier racine + `openat` relatif, pas de `O_PATH`, inodes macOS).
  Sécurité : cloisonnement strict sous la racine partagée (`openat` relatif, refus de `..`/liens sortants ; libkrun a eu des évasions
  [obs : `conception-linux.md:270`]), tests contre les chemins hostiles. **Effort L** (3-4 semaines en l'absence de crate prête ;
  `virtiofsd` ne tourne que sur Linux [obs : `conception-linux.md:269`]). Pas de DAX nécessaire.
- **Windows : non sans pièces tierces.** Le pilote `viofs` est **déjà dans l'ISO virtio-win** (`docs/phase-0d.md:14`, arborescence
  `viofs/w11/ARM64`, copié par `select_driver_dirs`, `tools_media.rs:400`) mais il exige **WinFsp** (système de fichiers FUSE pour
  Windows, GPL avec exception [supposé], livré en MSI précompilé, build ARM64 supposé disponible) + le service `virtiofs.exe`.
  C'est un binaire tiers de plus, contraire à la règle de l'utilisateur sauf à le compiler depuis les sources (C, WDK/MSVC dans une VM
  comme `build-viogpu3d.sh`). Autres pistes : serveur **SMB en Rust** (XL : Windows 11 24H2 impose signature SMB et refuse l'invité,
  `sharing.rs:5-9`) ; **WebDAV en Rust** (crate `dav-server` [supposé]), lent et fragile côté client Windows (WebClient, authentification
  de base désactivée par défaut [supposé]), à évaluer par un essai de 2 jours seulement.
- **Gain** : élimine Samba (immense, bouteille précompilée, serveur réseau exposé à l'invité avec compte Unix réel et mot de passe,
  `pdbedit`) **pour les VM Linux** ; réduit la surface (`fv-net` perd le `guestfwd` par commande `sh -c exec`, `nat.rs:356`) si Windows suit.
- **Décision D1** : accepter WinFsp (compilé par nous) pour Windows, ou garder Samba pour Windows seulement.

### 3.3 Média « Outils » et « unattend » sans `hdiutil`/`plutil`

- **Faisable : oui.** `fv-image` contient déjà `isoread.rs` (554 lignes, ISO 9660 + Joliet + Rock Ridge, lecture bornée, `list_dir`/
  `read_file`) et `iso9660.rs` (681 lignes, **écrivain avec sous-dossiers et Joliet**, `build`, `build_at`, `build_bootable` ; l'en-tête dit
  « racine plate » mais le code gère les chemins `a/b/c`, `iso9660.rs:316-329`).
- **Remplace** : `MountGuard` (`hdiutil attach/detach`, `plutil`) → lecture directe de l'ISO virtio-win ; `hdiutil makehybrid` (`tools_media.rs:854`,
  `unattend.rs:300`) → `iso9660::build`. Un seul chemin d'ISO déjà éprouvé par cloud-init Linux.
- **Réserve** : `build` prend des `&[u8]` en mémoire ; le média « Outils » fait quelques dizaines de Mio (pilotes ARM64 + agent 2,1 Mo
  + viogpu3d) : acceptable ; sinon ajouter une variante qui lit depuis des fichiers (S). Il faut vérifier que l'ISO virtio-win se lit
  entièrement (Joliet) [supposé : à tester].
- **Effort S à M. Gain** : trois outils macOS en moins, plus de montage (donc plus de fuite de volume ni de course), démarrage plus
  rapide. **Risque** faible (tests : comparer l'arborescence et les SHA-256 avec la version `hdiutil`).

### 3.4 Secure Boot : `openssl` et `curl`

- **openssl** (`keys.rs:139-170`) : génération RSA-2048 et X.509 auto-signés. **Faisable en Rust pur (S à M)** avec des crates
  RustCrypto (`rsa`, `x509-cert`, `der`, `pkcs8`) [supposé : à ajouter, compilées depuis les sources, pas de C]. Le dépôt a déjà
  `sha2` et son propre écrivain ESL (`esl.rs`). Gain : plus de dépendance au binaire `openssl@3` Homebrew. Risque : génération RSA lente en
  mode débogage (déjà traité pour `sha2`/`miniz_oxide` dans `Cargo.toml`).
- **curl** (`ms.rs:140`, `tools_media.rs:371`) : remplacer par `ureq` qui est **déjà** une dépendance de `fv-catalog` (S). La reprise
  `--retry 3` est à recoder (boucle simple), le téléchargement de 877 Mo doit rester en flux vers un fichier `.part`.

### 3.5 Petits appels système macOS

- `codesign -d --entitlements` (`native.rs:107`) : lire la signature de code Mach-O et chercher la clé `com.apple.security.hypervisor`
  dans le blob d'entitlements (`LC_CODE_SIGNATURE`, magie `0xfade7171`) : **S**, sans dépendance.
- `defaults`, `networksetup`, `route`, `ps` : remplacer par `getifaddrs`, socket `PF_ROUTE`, `libproc` ; **S** chacun, via `libc`.
  `networksetup -listallhardwareports` donne les noms conviviaux (« Wi-Fi ») : en Rust il faut `SCNetworkInterface` (FFI SystemConfiguration, déjà
  liée côté Swift) : **S-M**.
- `sandbox-exec` : reste (pas d'API publique de remplacement). `osascript` : reste (mot de passe administrateur de macOS ;
  alternative `AuthorizationExecuteWithPrivileges`, obsolète).
- **Gain** global : moins de processus lancés, mais gain de sécurité faible (ces outils sont du système). Priorité basse.

### 3.6 Scripts → `xtask` Rust

- **Faisable : oui pour les petits scripts**, `build-app.sh` (98), `build-vmm.sh` (30), `build-guest.sh` (46), `build-guest-linux.sh` (42), `build-net-helper.sh`
  (30), `net-probe.sh`, `install/uninstall-net-helper.sh` (138, mais **ces deux-là sont livrés et exécutés en root** : une commande Rust
  serait plus sûre à auditer qu'un script shell). Un crate `xtask` (`cargo xtask app|vmm|guest|…`) remplace l'orchestration
  (`cargo`, `swift build`, `cp`, `codesign` par commande externe, vérification ELF/PE par la crate `object` [supposé]). **Effort M. Gain** :
  un seul langage, tests unitaires des vérifications (au lieu de `od`/`grep -qa`), moins de portabilité douteuse (`sed -i ''`, `shasum`).
- **Les gros scripts C/C++ resteraient** (`build-3d-stack.sh`, `build-firmware.sh`, `package-3d-stack.sh`) : ils pilotent
  `git`/`meson`/`ninja`/`cmake`/`gn`/`make` ; les réécrire en Rust n'enlève ni le C ni les outils, seulement la colle (**L, gain faible**).
  Compromis : un `xtask` qui appelle ces scripts, plus un « manifeste » de révisions en Rust.
- `angle-stage.py` (209) : remplaçable en Rust (lecture de `DEPS`, clones git) mais seulement utile si on garde ANGLE : **M, gain faible**.
- **Signature de code** : `codesign` est utilisé dans `build-app.sh`, `build-vmm.sh`, `package-3d-stack.sh` et à l'exécution par `ProxyBundle`.
  Crate `apple-codesign` [supposé, existe en Rust pur, lourde] pourrait signer ad hoc avec entitlements ; **M, gain faible, à repousser**.

### 3.7 Le shim `vmnet` (C → Rust)

- `shim.c` (220 lignes) existe parce que `vmnet` exige des **blocs Objective-C** comme callbacks. **Faisable en Rust (M)** avec une
  crate de blocs (`block2`) [supposé] ou en fabriquant la structure de bloc à la main (ABI documentée, mais `unsafe` délicat).
  Gain : supprime `build.rs` (`cc`, `ar`), donc la dépendance à la chaîne C Xcode pour cette crate, et le dernier C livré. Risque :
  l'assistant tourne **en root** ; une erreur d'ABI = plantage de l'assistant, pas d'élévation en soi, mais le code est sensible.
  À faire seulement si l'on veut « zéro C livré », sinon le shim reste raisonnable et petit.

### 3.8 `ring` (C + assembleur) dans `rustls`

- Utilisé uniquement par `fv-catalog` (téléchargement HTTPS des images, `fv-catalog/Cargo.toml:14-16`). Aucune crate TLS 100 % Rust
  mûre à ma connaissance [supposé] ; `rustls-rustcrypto` existe mais est expérimentale [supposé]. Alternatives : (a) garder `ring`
  (compilé depuis ses sources, pas un binaire tiers) ; (b) supprimer la dépendance en passant le TLS à l'API système
  (`NSURLSession`/`SecureTransport` par FFI, ou `curl` système) : cela réintroduit un outil externe. **Recommandation : garder `ring`**.
  Il est de plus audité et son C/asm est du code cryptographique, pas une enveloppe `-sys`.

### 3.9 Logique Swift → `fv-core`/`fv-ffi`

- **Constat** : ≈ 5 200 lignes de `FerrovisorKit` sont de la logique pure sans API Apple, plus ≈ 4 100 lignes de tests Swift associés.
  `FerrovisorKit/VmService.swift` n'est qu'une enveloppe. Ce qui est tributaire d'Apple (clavier Carbon, menus, `os`, `NSPasteboard`,
  AppKit) ou d'interface reste en Swift (≈ 1 200 lignes + 9 522 de vues).
- **Faisable : oui, mécaniquement** (types simples, calculs, chaînes). **Mais** : (1) il faut exposer chaque type en UniFFI (`Record`,
  `Enum`, `Object`), ce qui **gonfle le Swift généré** (déjà 13 479 lignes) ; (2) les appels à chaque rafraîchissement d'interface
  (`TopologyLayout`, `CoherenceLogic`) traversent la frontière FFI : acceptable mais à mesurer ; (3) la réécriture doit conserver les tests
  (portés en Rust : `#[test]`) ; (4) les vues SwiftUI dépendent des types actuels (réécriture des appelants).
- **Intérêt réel** : un seul langage pour la logique, testable sans Xcode, **réutilisable par `fvctl`** (aujourd'hui la CLI ne
  partage pas les règles de `LinuxCreation`, `TunnelLogic`, `NetworkLogic*` [supposé : vérifier les doublons dans `fv-core`]).
  **Aucun gain de dépendance ni de surface d'attaque** : c'est le chantier qui fait le plus monter le pourcentage de Rust et celui qui
  rapporte le moins en sécurité. **Effort L-XL** si tout, **M par lot** (par fonctionnalité).
- **À prioriser** : ce qui est partagé avec la CLI ou déjà dupliqué (`LinuxCreation`, `TunnelLogic`, `NetworkLogic*`, `ImageCatalogLogic`,
  `SnapshotLogic`, `EngineSummary`, `MissingToolsHint`) puis `Topology*` (graphe : calcul de disposition) et `CoherenceLogic`.
- **Doit rester Swift** : `KeyComposer`, `KeyTranslation`, `ModifierSync`, `MenuTarget`, `CommandShortcuts`, `VMDisplay`, `VmService`, toutes les
  vues et modèles `Ferrovisor/*`.

### 3.10 Relais du Dock et `ProxyKit`

- `FerrovisorAppProxy/main.swift` (AppKit : `NSApplication`, menus du Dock) et `ProxyBundle` (CryptoKit, ImageIO, UTType) sont de
  l'AppKit pur. **Réécrire en Rust** demanderait des liaisons Objective-C (`objc2`) [supposé] : **L, gain nul** pour l'utilisateur.
  `ProxyIPC` (161) et `UnixSocket` (233) sont de la logique pure : candidats au même titre que §3.9, avec un intérêt faible
  (le relais Swift doit les parler). **Rester en Swift**.

### 3.11 Ce qui doit rester non Rust

| Élément | Pourquoi |
|---|---|
| **Hypervisor.framework, Metal, vmnet, SystemConfiguration** | API Apple (système) |
| **EDK2** (firmware UEFI aarch64) | Aucun firmware UEFI Secure Boot/TPM2/AHCI mûr en Rust [supposé] ; écrire un UEFI est XL et dangereux ; déjà **compilé par nous depuis sources figées** |
| **virglrenderer, DXMT, LLVM, ANGLE, libepoxy, MoltenVK** | C/C++ ; aucune alternative Rust mûre (`phase-16g.md` §6, cité dans `plan-retrait-qemu.md:439`) ; la 3D est **facultative et expérimentale** (D1 du plan de retrait). Seule la colle autour (chargement par `dlopen`, `virgl.rs`) est en Rust |
| **Pilotes virtio-win** (binaires signés) et **viogpu3d** | Pilotes noyau Windows en C, signés ; Windows ARM64 exige un pilote signé (Microsoft/Red Hat, ou mode test) ; **impossible à remplacer**, mais on peut les compiler nous-mêmes |
| **Interface SwiftUI/AppKit** | Demandé par l'utilisateur ; API Apple |
| **sandbox-exec, osascript** | Mécanismes macOS sans équivalent |
| **cloudflared, tailscale** | Clients Go de services tiers, jamais livrés |
| **PowerShell `guest-*.ps1`** | Exécutés dans Windows, un seul usage (construction du pilote 3D dans une VM jetable) ; à porter dans `fv-agent` (Rust, avec `windows-sys`) seulement si on retire la dépendance au PowerShell de l'invité (S-M, gain minime) |
| **Sondes `guest/3d-probes/*.c`** | Tests de diagnostic Direct3D/Vulkan en C ; le Rust y est possible (crates `windows`, `ash`) mais ce n'est pas livré : repousser |
| **Noyau, Mesa, systemd de l'invité** | Hors de notre code |

---

## 4. Plan ordonné (du meilleur rapport gain/effort au moins bon)

Rapport estimé = (retrait de dépendance ou de surface d'attaque) / effort. Chaque étape se termine par `cargo build`, `cargo test` et
`cargo clippy` verts et un essai réel indiqué.

### 19a. Médias ISO en Rust (retire `hdiutil`, `plutil`) — S/M

- Remplacer `MountGuard` et `plist_mount_point` par `IsoReader` (lecture de l'ISO virtio-win) ; remplacer `hdiutil makehybrid`
  (`tools_media.rs:854`, `unattend.rs:300`) par `iso9660::build`.
- **Critères** : (1) `grep -rn "hdiutil\|plutil" crates app scripts` ne renvoie plus rien dans le code livré ; (2) test : l'arborescence
  de l'ISO « Outils » produite contient les mêmes chemins et les mêmes SHA-256 que celle de `hdiutil` (comparaison avec l'ancienne ISO
  conservée avant la modification) ; (3) la VM de test Windows installe les pilotes depuis la nouvelle ISO ; (4) l'ISO unattend se monte
  dans Windows et `autounattend.xml` est lu ; (5) un fichier hostile (ISO tronquée) ne provoque aucune panique (tests déjà présents pour `isoread`).

**Fait (2026-12-19)** : voir `docs/phase-19a.md`. `hdiutil` et `plutil` ne sont plus appelés dans `crates/` ; arbre et SHA-256 de l'ISO « Outils » identiques à l'ancienne (hors `version.txt`), relus dans Windows (`t19a-win`) ; ISO unattend relue par `IsoReader` et `hdiutil` (pas d'installation Windows complète : pas d'ISO Windows).

### 19b. `curl` et `openssl` → Rust — S/M

- `ms.rs` et `tools_media.rs:371` utilisent `fv-catalog::fetch` (ou `ureq`) avec reprise ; `keys.rs` utilise RustCrypto.
- **Critères** : (1) `grep -rn 'Command::new("/usr/bin/curl")\|openssl' crates` ne trouve plus que des commentaires ; (2) les clés générées sont
  chargées par l'inscription Secure Boot existante (`enroll.rs`) et par EDK2 dans une VM de test (démarrage avec Secure Boot, `PCR 7`
  identique à une inscription faite avec l'ancien code, **supposé** à vérifier) ; (3) le certificat X.509 relu par `openssl x509 -text`
  (test local seulement) a les mêmes extensions (`basicConstraints`, `keyUsage`, `subjectKeyIdentifier`) ; (4) le téléchargement de
  l'ISO virtio-win (877 373 440 octets, SHA-256 `303f7ae4…`) réussit, reprend après coupure, et refuse un fichier corrompu.

**Fait (2026-12-19)** : voir `docs/phase-19a.md`. `fv-catalog::fetch_file` pour virtio-win et les objets Microsoft, RustCrypto (`rsa`, `x509-cert`) pour les clés ; extensions identiques à celles d'`openssl` ; Secure Boot actif dans une VM Linux avec les nouvelles clés. Reste à vérifier : PCR 7 et Windows.

### 19c. Appels système macOS → API directes — S

- `codesign -d` → lecture du blob d'entitlements ; `defaults` → préférences ; `networksetup`/`route`/`ps` → `getifaddrs`, `PF_ROUTE`,
  `libproc`/SystemConfiguration.
- **Critères** : (1) les tests actuels de `parse_hardware_ports` et de `regional` restent verts ; (2) sur cette machine, les valeurs obtenues
  sont **identiques** à celles des outils (comparaison manuelle documentée) ; (3) `fv-vmm` signé sans entitlement est refusé, signé avec est accepté.

**Fait (2026-12-19)** : voir `docs/phase-19a.md`. Nouvelle crate `fv-macos` (entitlements Mach-O, `CFPreferences`, SystemConfiguration, `NET_RT_DUMP`, `KERN_PROCARGS2`) ; valeurs identiques aux outils sur cette machine ; `pbcopy` et `sandbox-exec` conservés (justifiés dans le document).

### 19d. `xtask` Rust pour les scripts de construction courts — M

- `cargo xtask app|vmm|guest-win|guest-linux|net-helper|verify`, avec vérification ELF/PE par la crate `object` [supposé] et plus de `sed -i ''`,
  `od`, `shasum`.
- **Critères** : (1) `cargo xtask app` produit une `Ferrovisor.app` dont la liste de fichiers et les signatures sont identiques à celles
  de `build-app.sh` (`codesign --verify --deep --strict`, comparaison des SHA-256 hors signature) ; (2) les vérifications (DLL non système,
  ELF statique AArch64) échouent sur des binaires de test volontairement faux (tests unitaires) ; (3) les anciens scripts passent à de simples
  appels de `cargo xtask` puis sont supprimés après une période de recouvrement ; (4) `install-net-helper.sh`/`uninstall-net-helper.sh` (root,
  livrés) sont remplacés par un sous-programme Rust de `fv-net-helper` (sans shell) et l'app utilise ce programme.

**19d fait (2026-12-21)** : voir `docs/phase-19d.md`. `cargo xtask` (app, vmm, guest-win, guest-linux, net-helper, verify, manifest), scripts réduits à `exec cargo xtask …` ; app identique à celle de `build-app.sh` (mêmes fichiers, droits et SHA-256 hors signature, plus `fv-net-helper-setup`) ; contrôles ELF/PE/Mach-O par `object`, testés sur de faux binaires. `install/uninstall-net-helper.sh` remplacés par `fv-net-helper-setup` (Rust, sans shell, `--dry-run`), scripts gardés en repli ; installation réelle en root **à essayer par l'utilisateur** (section 4 du document). Corrige aussi la fuite de `samba-dcerpcd`/`rpcd_*` à l'arrêt d'une VM.

### 19e. virtio-fs natif pour Linux — L

- Périphérique virtio-fs + serveur FUSE en Rust dans `fv-vmm` (module `dev/virtio_fs.rs`, racine ouverte une fois, `openat` relatif), option
  `--share tag=dossier`, cloisonnement strict ; l'agent Linux monte `virtiofs` ; `fv-core` expose l'option ; Samba reste pour Windows (D1).
- **Critères** : (1) invité Ubuntu/Debian/Fedora/Kali : `mount -t virtiofs`, lecture/écriture/renommage/suppression/liens/`chmod`,
  fichiers de plusieurs Gio, sans erreur ; (2) tests unitaires du serveur FUSE sur des requêtes forgées ; (3) **tests d'évasion** :
  `..`, liens symboliques absolus et relatifs, `openat` sur descripteur, noms contenant `/` ou NUL, TOCTOU — aucun accès hors du dossier ;
  (4) la VM Linux démarre et fonctionne **sans Samba installé** ; (5) débit mesuré supérieur à CIFS pour un gros fichier ; (6) un `inotify` de l'invité voit les
  écritures de l'invité (limite connue : pas les écritures du Mac [supposé]).

**19e fait (2026-12-22)** : voir `docs/phase-19e.md`. Périphérique virtio-fs (`dev/virtio_fs.rs`) et serveur FUSE en Rust (`dev/fuse_server.rs`, racine ouverte une fois, résolution pas à pas en `openat` + `O_NOFOLLOW`, identité `(dev, ino)` recontrôlée, noms et tailles bornés), option `--share tag=dossier[,ro][,uid=N][,gid=N]`. Les VM Linux natives n'utilisent plus Samba : `fvshare`, `fvtransfer` (lecture seule) et `fvoutbox`, montés par l'agent Linux (`mount -t virtiofs`) au même point qu'avant. Réglage `fvctl share <vm> backend auto|virtiofs|cifs` : `auto` (VM existantes) ne bascule en virtio-fs qu'après mise à jour de l'agent (le `Hello` annonce `virtiofs` si le noyau le gère), sinon CIFS comme avant ; VM Linux neuves en `virtiofs` ; Windows inchangé. Tests : 37 (serveur FUSE : requêtes forgées, évasions, course renommage/lien, fuzz) + 10 (périphérique, descripteurs hostiles). Essais réels sur Ubuntu, Kali, Debian et Fedora : montage, opérations, fichiers de 2 à 4 Gio au SHA-256 identique, aucune évasion, aucun `smbd`, repli CIFS vérifié. **Écart au critère 5** : lecture et petits fichiers bien plus rapides que CIFS, mais écriture d'un gros fichier avec `fsync` plus lente (219-289 Mo/s contre ~400 Mo/s) à cause du serveur synchrone dans le fil du vCPU ; **critère 6** (`inotify`) non vérifié, `inotifywait` absent des invités. Voir section 5 du document pour la suite.

### 19f. Remplacer le `guestfwd` par commande (`sh -c exec`) — S

- Si Samba reste pour Windows : lancer `smbd` directement (argv), sans `/bin/sh`, avec le même cloisonnement de groupe de processus
  (`nat.rs:356`). **Critère** : le test `fv-net/tests/netd.rs` et le test réel `fv-backend/tests/samba_reel.rs` passent ; aucun `/bin/sh` dans l'arbre de processus.
  À faire avec 19e ou à part.

**Fait (2026-12-19)** : voir `docs/phase-19a.md`. `split_command` + lancement direct de `smbd` ; `netd.rs` et `samba_reel.rs` verts ; `smbd` est enfant direct de `fv-vmm` dans une VM en marche (sans `/bin/sh`).

### 19g. Construire `swtpm`/`libtpms` depuis les sources — M

- Script épinglé (ou sous-commande `xtask`) qui compile `libtpms` + `swtpm` aux révisions figées ; installation dans `~/.ferrovisor/bin` ;
  `tools.rs` ne cherche plus dans `/opt/homebrew`.
- **Critères** : (1) `swtpm --version` provient de `~/.ferrovisor/bin` ; (2) une VM Windows 11 existante redémarre et **BitLocker/Windows Hello** restent valides (même état
  `tpm/`) ; (3) la version et l'empreinte de chaque source figée sont vérifiées par le script ; (4) `fvctl doctor` n'indique plus Homebrew.
- Ne retire pas le C, mais respecte « aucun binaire tiers précompilé ». Décision D2.

**19g fait (2026-12-22)** : voir `docs/phase-19g.md`. `cargo xtask tpm [--install]` (ou `scripts/build-tpm.sh`) compile `libtpms` v0.10.3 (commit `e09759c5…`), `swtpm` v0.10.2 (commit `32b5a057…`) et OpenSSL 3.5.10 (SHA-256 `809c7302…ca03`) dans `~/.ferrovisor/build-tpm`, sans `automake` (listes de sources lues dans les `Makefile.am`), `libtpms` et OpenSSL en statique, TPM 2.0 et mode `socket` seuls (ni gnutls, ni libtasn1, ni seccomp). Installé dans `~/.ferrovisor/bin/swtpm`, signé ad hoc ; `otool -L` : seules `glib`, `json-glib` et `gettext` restent liées à Homebrew (`swtpm` les utilise partout, y compris pour ses profils JSON). `tools.rs` : `FV_SWTPM`, `~/.ferrovisor/bin`, `Resources`, `$PATH`, sans repli sur `/opt/homebrew` ; `fvctl doctor` avertit pour un `swtpm` de Homebrew et ne conseille plus `brew install swtpm`. Mêmes versions que Homebrew, donc même état `tpm/` : essai sur un clone Windows (BitLocker avec protecteur TPM, clé RSA liée au TPM, EK identique) redémarré avec l'ancien puis le nouveau binaire, instantané à chaud et restauration, retour vers l'ancien binaire : aucune perte. Reste à vérifier par l'utilisateur sur `win11*` (BitLocker, Windows Hello).

### 19h. Logique Swift partagée avec la CLI → `fv-core`/`fv-ffi` — M par lot (L au total)

- Lot 1 : `LinuxCreation`, `TunnelLogic`, `NetworkLogic*`, `ImageCatalogLogic`, `SnapshotLogic`, `EngineSummary`, `MissingToolsHint` (≈ 1 400 lignes + tests).
- Lot 2 : `TopologyLogic`, `TopologyLayout`, `TopologyActions` (≈ 920). **Fait** (2026-12-22) : voir `docs/phase-19h.md`, partie « Lot 2 ».
- Lot 3 : `CoherenceLogic`, `ResizePlanner`, `AgentClient`, `FileTransferFlow`, `CaptureLogic`, `AppGroups` (≈ 2 300). **Fait** (2026-12-22) : voir `docs/phase-19h.md`, partie « Lot 3 » et bilan (`AgentClient` était déjà une enveloppe du protocole Rust).
- **Critères par lot** : (1) les tests Swift du lot sont portés en `#[test]` avec **les mêmes valeurs attendues** ; (2) l'app compile sans l'ancien
  fichier Swift et l'interface se comporte à l'identique (captures comparées pour `Topology`, essai manuel du mode Cohérence) ; (3) mesure : le
  temps d'un rafraîchissement de la topologie (nombre de nœuds de test) ne dépasse pas l'ancien ; (4) la taille de `Generated/fv_ffi.swift` est notée (elle
  augmentera) ; (5) `fvctl` utilise la même règle quand c'est pertinent (une seule source de vérité).

### 19i. Shim `vmnet` en Rust — M

- Remplacer `csrc/shim.c` par du Rust (blocs Objective-C), supprimer `build.rs`. **Critères** : (1) l'assistant réseau passe ses essais réels (`docs/phase-15e.md`)
  avec `sudo` fait par l'utilisateur ; (2) `nm`/`otool` : plus de code C compilé ; (3) la sandbox (`sandbox-exec`) accepte toujours le binaire.
  À faire seulement si « zéro C livré » est un objectif ferme.

#### 19i fait (essais réels à faire)

Shim C remplacé par `src/blocks.rs` et `src/vmnet.rs` ; `build.rs` et `csrc/` supprimés. Critères 2 et 3 vérifiés sans
root ; le critère 1 (essais réels avec `sudo`) reste à faire par l'utilisateur. Voir `docs/phase-19i.md`.

### 19j. PowerShell et sondes C → Rust (agent / `xtask`) — S/M, gain minime

- Porter `guest-patch-viogpu3d-hostpage.ps1` et `guest-build-viogpu3d.ps1` en commandes de l'agent Rust ; porter les sondes 3D en Rust (`windows`, `ash`).
  À repousser tant que la 3D reste expérimentale.

#### 19j fait

Correctif et outil de construction de viogpu3d en Rust (`guest/fv-3d-tools`), sondes D3D11 et Vulkan en Rust (`windows`, `ash`),
essais DXMT du Mac en Rust (`tools/fv-3d-hostprobes`), `build-3d-probes.sh` et les deux `.ps1` supprimés. Sorties des sondes
identiques dans Windows 11 ARM. Reste en C : `scripts/lib/virgl-neptune-probe.c` (en-tête tiers). Détails : `docs/phase-19j.md`.

### 19k. Fichiers partagés pour Windows sans Samba — XL / dépend de la décision D1

- Trois voies : (a) **WinFsp + viofs** (les pilotes virtio-win sont déjà là, WinFsp à compiler nous-mêmes) ; (b) serveur SMB en Rust ; (c) WebDAV en Rust.
  Faire d'abord un **essai de 2 jours** pour (a) et (c) avant de s'engager. **Critères** : un dossier partagé s'affiche dans l'Explorateur de Windows 11 ARM64,
  copie de 5 Gio sans erreur, glisser-déposer et boîte d'envoi fonctionnels, Samba désinstallable.

#### 19k fait

Voie (b) retenue : serveur SMB 3 en Rust (`fv-smbd`, avec `fv-fspass` commun à virtio-fs). Windows 11 ARM : Z: dans l'Explorateur,
copies de 5 Gio sans erreur (SHA-256 identiques), glisser-déposer/boîte d'envoi, aucun Samba. Défaut `windows_backend = rust`,
Samba en repli. Détails, limites et débits : `docs/phase-19k.md`.

### Étapes hors Rust à ne pas faire

- TPM en Rust (§3.1), firmware UEFI en Rust, pile 3D en Rust, TLS sans `ring`, relais du Dock en Rust : coût élevé pour un gain nul ou négatif.

---

## 5. Décisions à prendre par l'utilisateur

| # | Question | Options | Recommandation |
|---|---|---|---|
| **D1** | Fichiers partagés de Windows après la fin de Samba | (a) garder Samba pour Windows seulement ; (b) WinFsp compilé par nous + `viofs` ; (c) SMB ou WebDAV en Rust | Faire **19e (Linux)** maintenant ; décider Windows après l'essai de 2 jours de 19k. Tant que ce n'est pas tranché, Samba reste (en bouteille Homebrew, donc contraire à la règle : voir D2) |
| **D2** | Les **bouteilles Homebrew** (swtpm, samba, openssl, MoltenVK, python) sont des binaires précompilés par un tiers. Accepter, ou tout compiler depuis les sources ? | tolérer Homebrew core pour l'outillage de **construction** ; compiler depuis les sources tout ce qui est **livré ou chargé à l'exécution** | Compiler swtpm/libtpms (19g) ; Samba disparaît pour Linux (19e) ; MoltenVK reste hors de l'app par défaut ; `llvm-mingw` : documenter sa provenance et sa vérification (§2.5), ou le compiler depuis les sources |
| **D3** | Objectif « zéro C livré » ? | oui : 19i (shim) et libtpms statique ; non : seulement retirer les dépendances externes | Non pour l'instant ; 19i après les autres |
| **D4** | Descente de la logique Swift (19h) | tout, ou seulement ce que la CLI partage | **Seulement ce qui est partagé avec la CLI** d'abord (lot 1) ; le reste, plus tard, par plaisir de cohérence plutôt que pour la sécurité |
| **D5** | Pile 3D : garder (expérimental) ou mettre en pause (déjà **D1 du plan de retrait**) | garder / pause | Sans effet sur ce plan ; la 3D reste le plus gros bloc de C/C++ non remplaçable |
| **D6** | Signature de code en Rust (`apple-codesign`) | oui/non | Non (gain minime) |

---

## 6. Part de Rust attendue

Estimation sur la même base (`wc -l`, lignes brutes). Chiffres **supposés** (la taille d'une réécriture n'est pas connue à l'avance ; le Rust est
souvent 1,0 à 1,3 fois plus long que le Swift correspondant, les tests étant portés).

| Scénario | Rust | Hors Rust à la main | Part de Rust |
|---|---:|---:|---:|
| **Aujourd'hui** | 126 444 | ≈ 23 500 (Swift 21 356, sh 1 100, py 223, C ≈ 650, ps1 122) | **≈ 84 %** |
| Après 19a-19g (retraits de dépendances) : + ≈ 1,5 k (xtask) + ≈ 3,5 k (virtio-fs) + ≈ 1 k (ISO, crypto, appels système) ; − sh/py courts | ≈ 132 400 | ≈ 22 300 (Swift 21 356 + C 650 + ps1 122 + sh/py de la pile C ≈ 200) | **≈ 86 %** |
| + 19h (descente de ≈ 5 200 lignes de logique Swift et ≈ 4 100 de tests) | ≈ 142 000 | ≈ 13 000 (Swift ≈ 12 000) | **≈ 91 %** |
| + 19i, 19j (shim C, PowerShell, sondes) | ≈ 143 000 | ≈ 12 000 | **≈ 92 %** |

Lecture : **les chantiers qui retirent des dépendances (19a-19g) ne font monter la part de Rust que de ≈ 2 points**, car le gros de
ce qui reste hors Rust est de l'interface Swift (9,5 k) et de la logique Swift (5,2 k + ses tests). Si l'objectif est la
**sécurité et la simplicité d'installation**, 19a-19g suffisent ; si l'objectif est le **pourcentage**, 19h est le seul levier important, avec un gain
de sécurité nul. Environ 8 % de lignes à la main resteront non Rust (interface SwiftUI, relais du Dock, clavier/menus, sondes) ; la pile 3D, EDK2 et
les pilotes ne sont pas dans nos lignes (sources tierces compilées à la demande).

## 7. Points non vérifiés (à contrôler avant de s'engager)

- Que l'ISO virtio-win se lit entièrement avec `IsoReader` (extensions Joliet/Rock Ridge présentes) : essai à faire en 19a.
- Dépendance de `libtpms` à OpenSSL et solution de compilation sur macOS : à vérifier avant 19g.
- Existence et état de WinFsp ARM64 et de `viofs` + `virtiofs.exe` pour Windows 11 ARM64 : à vérifier dans l'ISO (le dossier `viofs/w11/ARM64` y est [obs : `phase-0d.md:14`]).
- Provenance de `llvm-mingw` (`../toolchains/llvm-mingw`) : non documentée dans le dépôt.
- Doublons réels entre la logique Swift et `fv-core` : relevé non fait ligne par ligne.
- Aucun outil de mesure de couverture de lignes (`tokei`) : les pourcentages incluent commentaires et lignes vides, ce qui avantage le Rust (plus de commentaires français).
