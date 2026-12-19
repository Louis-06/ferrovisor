# Plan de retrait de QEMU (étapes 17a à 17j)

Décision de l'utilisateur (ROADMAP, 2026-12-17) : la v1 n'utilise **que `fv-vmm`**, sans `qemu-system-*`, sans
`qemu-img`, sans aucun outil QEMU, et le plus possible en Rust.

Ce document est une analyse : aucun code n'a été modifié, aucune VM lancée, rien commité. Il a été écrit le
2026-12-19 sur le dépôt à l'état du commit `eca36a5`.

Conventions de lecture :

- **Observé** : vu dans le code, un fichier ou une commande en lecture seule, avec la référence. Les numéros de
  ligne sont ceux du dépôt à la date ci-dessus.
- **Supposé** : déduit, non vérifié. Toujours signalé.
- Natif = `fv-vmm` (crates/fv-vmm). « Équivalent natif » : **complet**, **partiel** ou **aucun**.
- Estimations : S = jusqu'à 1 jour, M = 2 à 4 jours, L = 1 à 2 semaines (travail d'un développeur, essais réels compris).
- Les chemins personnels sont écrits `~/…`. Les VM de l'utilisateur sont dans
  `~/Library/Application Support/Ferrovisor/vms/<nom>.fvm` (observé : le dossier s'appelle `vms` en minuscules ;
  `fv-config/src/bundle.rs:43-62` donne ce dossier, ou `$FV_HOME`).

## 0. Résumé

1. **Le noyau du problème n'est pas le moteur, c'est les données.** Le natif sait déjà tout ce que les VM
   Windows et Linux font au quotidien (UEFI, Secure Boot, TPM, réseau, agent, dossier partagé, instantanés
   à froid et à chaud en 2D, 3D Windows). Ce qui retient QEMU, ce sont : (a) les trois VM Windows de l'utilisateur,
   encore en `qcow2` sous QEMU ; (b) la **pile 3D**, construite par un script qui compile aussi QEMU et dont le
   préfixe porte encore le nom `qemu-3d-next` ; (c) `qemu-img`, utilisé pour la conversion de disque ;
   (d) du code historique (USB, fenêtre QEMU, instantanés internes qcow2).
2. **Le natif dépend déjà de la pile 3D du QEMU** (`fv-vmm` charge `libvirglrenderer` par `dlopen` dans
   `~/.ferrovisor/qemu-3d-next`), mais **n'utilise jamais le binaire QEMU** (observé : `fv-vmm/src/virgl.rs:1-12`,
   `fv-backend/src/native.rs:660-675`).
3. **Les trois VM de l'utilisateur sont sous QEMU** (observé : aucun champ `backend` dans leur `config.json`, donc
   QEMU par défaut, `fv-config/src/config.rs:149-160`). Leurs disques sont de simples qcow2 v3 lisibles par le
   convertisseur Rust existant (`fv-image/src/qcow2.rs`). Deux d'entre elles ont des instantanés internes
   (3 et 7), dont **9 à chaud** : leur état mémoire est au format QEMU et **ne sera pas récupérable**.
4. **L'USB est entièrement lié à QEMU** (usbredir + démon root). Il est abandonné (ROADMAP) : à supprimer.
   Observé : le démon `fv-usb-helper` n'est pas installé sur ce Mac (seul `io.github.ferrovisor.net-helper` l'est).
5. Plan : 10 étapes (17a à 17j), la dernière supprime le backend QEMU, les scripts et les dépendances Homebrew
   devenues inutiles. Huit décisions de l'utilisateur sont listées en section 5 ; D1 (3D), D2 (instantanés) et D3 (USB) conditionnent 17b, 17c, 17f et 17g.

## 1. Inventaire exhaustif

Légende de la colonne « Qui » : W = VM Windows, L = VM Linux, W+L = les deux, — = aucune VM (outil, test, doc).

### 1.1 Processus et outils QEMU

| # | Zone | Ce que ça fait | Équivalent natif | Qui |
|---|---|---|---|---|
| Q1 | `fv-backend/src/qemu.rs:954` (`Command::new(tools.qemu_for_vm(…))`), `build_qemu_args_with_share` `qemu.rs:148-366` | Lance `qemu-system-aarch64` (machine `virt`, `-accel hvf`, pflash, NVMe, virtio, xHCI, `-display none` + VNC sur socket Unix, `-qmp`). 2168 lignes dans `qemu.rs`, dont 26 tests | **complet** : `NativeBackend` (`native.rs`) + `fv-vmm` ; arguments dans `build_vmm_args_with_media` (`native.rs:251-368`) | W (les 3 VM de l'utilisateur), L (code présent, plus utilisé : `native` seul depuis 16a) |
| Q2 | `qemu.rs:877` (`qemu-img create`, dans `prepare`) | Crée `disk.qcow2` à la création d'une VM QEMU | **complet** : le natif crée un fichier brut creux (`fv-core/src/lib.rs:1115`, `:1801`) | W |
| Q3 | `qemu.rs:1170-1190` (`disk_usage_bytes`) : `qemu-img info` | Espace réellement occupé par le disque | **complet** : `native.rs:934` lit la taille allouée du fichier brut | W |
| Q4 | `fv-backend/src/snapshot.rs:57-110` : `qemu-img info -U`, `qemu-img snapshot -c/-a/-d` | Instantanés **internes** qcow2 (liste, création, retour, suppression) | **partiel** : le natif remplace par des clones APFS du disque brut (`native_snapshot.rs`, phase 10 §13.1) ; **aucune lecture** des instantanés internes d'un qcow2 existant | W |
| Q5 | `snapshot.rs:145-300` : jobs QMP `snapshot-save`, `snapshot-load`, `snapshot-delete` | Instantanés à chaud QEMU (mémoire + appareils dans le qcow2) | **partiel** : instantanés à chaud natifs en 2D seulement, format `FVSNAP` propre (`fv-vmm/src/snap.rs`, `vmsnap.rs`) ; refusés en 3D (`native.rs:432-447`) ; **format incompatible** avec celui de QEMU | W |
| Q6 | `fv-core/src/convert.rs` (1106 lignes) : `qemu_img_info` `:214`, `run_qemu_img_convert` `:251`, `qemu-img compare` `:554`, plan `:395-420`, exécution `:505-560` | `fvctl convert-backend <vm> --to native\|qemu` : disque qcow2 ↔ brut par `qemu-img`, sauvegarde, retour arrière | **partiel** : la sauvegarde atomique et le retour arrière existent ; la conversion qcow2 → brut existe en Rust (`fv-image/src/qcow2.rs`, 307 lignes) mais **n'est pas branchée** ici ; le sens brut → qcow2 n'existe pas (et n'est pas à écrire) | W |
| Q7 | `fv-core/src/convert.rs:535-545` | **Refuse** de convertir un disque qui a des instantanés internes (« conversion refusée ») | — | W (concerne `win11` et `win11-test`) |
| Q8 | `fv-backend/src/tools.rs` (435 lignes) : `Tools.qemu`, `.qemu_img`, `.qemu_3d`, `.qemu_usb`, `firmware_code/vars` (`:14-30`), `discover` (`:124-178`), `qemu_for`, `qemu_for_vm` (`:70-110`), `doctor_for` (`:267-320`) | Découverte des outils (`FV_QEMU`, `FV_QEMU_IMG`, `FV_QEMU_3D`, `FV_QEMU_USB`, Homebrew) et diagnostic `fvctl doctor` | **partiel** : `swtpm`, `ferrovisor_firmware` servent au natif ; le reste est QEMU | W+L |
| Q9 | `fv-backend/src/auto.rs` (243 lignes) | `AutoBackend` : aiguille chaque VM vers QEMU ou natif d'après `config.backend`. **Une config illisible ou sans champ `backend` va vers QEMU** (`:41-46`, tests `:200-243`) | **aucun besoin** une fois QEMU retiré | W+L |
| Q10 | `fv-backend/src/qmp.rs` (299 lignes) | Client QMP (JSON ligne à ligne) | **complet et conservé** : le natif l'utilise aussi, `fv-vmm/src/ctl.rs` parle ce protocole (`native.rs:495-525`) | W+L |
| Q11 | `qemu.rs:46,92-118,439` : `AGENT_PORT_NAME`, `relay_binary`, `build_relay_args`, `shell_quote`, `hostmem_mib` (`:388`) | Fonctions **communes** rangées dans `qemu.rs` mais appelées par `native.rs:164,238,324`, `sharing.rs:20` | à **déplacer** (17a) | W+L |
| Q12 | `fv-backend/src/crash.rs:68,85,118-125` | Détecte une ligne `qemu-system-aarch64: …` dans `logs/qemu.log` pour l'arrêt inattendu | **complet** côté `fv-vmm` (`vmm.log`, « erreur fatale ») ; la branche QEMU est à retirer | W+L |
| Q13 | `fv-backend/src/process.rs`, `relay.rs:44-70,399-451` | Le relais d'agent surveille le pid « QEMU » (en réalité celui du moteur : `fv-agent-relay/src/main.rs:24-25` passe le pid de `fv-vmm` au natif) | **complet**, noms à changer (17i) | W+L |
| Q14 | `fv-backend/src/netcards.rs:122-160` (`QEMU_FD_BASE = 200`) | Donne à QEMU les sockets des cartes `fv-netd` par descripteurs hérités (`-netdev dgram`) | **complet** : le natif reçoit `--net socket=…` (`native.rs:331-368`) | W (QEMU seulement) |
| Q15 | `fv-backend/src/sharing.rs:20` (importe `shell_quote` de `qemu.rs`), `:1-30` (doc : `guestfwd` de QEMU) | Dossier partagé : `smbd` lancé par `guestfwd` du réseau utilisateur | **complet** : `--guestfwd` de `fv-vmm` (`native.rs:350-360`) ; Samba reste (section 6) | W+L |

### 1.2 Firmware et TPM

| # | Zone | Ce que ça fait | Équivalent natif | Qui |
|---|---|---|---|---|
| F1 | `tools.rs:11-12,148-165` : `edk2-aarch64-code.fd`, `edk2-arm-vars.fd` cherchés dans `<qemu>/share/qemu`, `/opt/homebrew/share/qemu` | **Firmware EDK2 de Homebrew** (sans Secure Boot) : utilisé par toute VM QEMU dont `firmware.ferrovisor` est faux, donc **les 3 VM de l'utilisateur** | **complet** : le natif n'utilise que le firmware Ferrovisor (`ferrovisor-aarch64-code.fd`, `native.rs:28-29,120-140`), construit par `scripts/build-firmware.sh` | W |
| F2 | `tools.rs:52-70` (`firmware_for`), `fv-core/src/secureboot.rs:175,241` | Choix Homebrew ou Ferrovisor selon la VM ; messages « firmware de Homebrew » | à simplifier : un seul firmware | W |
| F3 | `fv-config/src/config.rs:478-485` (`FirmwareConfig.ferrovisor`) | Drapeau « firmware Ferrovisor au lieu de Homebrew » | sans objet après retrait (le natif ignore le drapeau et prend toujours Ferrovisor) | W |
| F4 | `scripts/build-firmware.sh` | Construit EDK2 **depuis les sources** (plateforme `ArmVirtPkg/ArmVirtQemu.dsc`, tag figé). Le mot « Qemu » est le nom de la plateforme EDK2 (machine `virt`), pas une dépendance au logiciel QEMU | à **conserver** | W+L |
| F5 | `fv-vmm/src/dev/fwcfg.rs`, `pflash.rs`, `ramfb.rs` | Le natif imite l'interface `fw_cfg` et le pflash de `virt` parce que le firmware les attend (`fw_cfg` signature « QEMU ») | n'est pas une dépendance : c'est un **protocole** | W+L |
| T1 | `qemu.rs:922` (`swtpm_cmd`), `build_swtpm_args` `:118-135`, `qemu.rs:186` (`-tpmdev emulator`, `tpm-tis-device`) | TPM 2.0 : `swtpm` + interface TIS de QEMU | **complet** : `fv-vmm/src/dev/tpm_crb.rs` (interface **CRB**, même `swtpm`, même dossier `tpm/`, phase 10 §11.4) | W |
| T2 | `native.rs:569-604` (`start_swtpm`) | Le **natif lance aussi `swtpm`** | — | W |

**`swtpm` n'est pas lié à QEMU** : il sert aux deux moteurs (observé : `native.rs:161,569-593`). C'est un programme C
(Homebrew, avec `libtpms`), il **reste** après le retrait (section 6).

### 1.3 Affichage, entrées, réseau, agent : protocoles empruntés à QEMU

| # | Zone | Ce que ça fait | Statut |
|---|---|---|---|
| P1 | `fv-vmm/src/ctl.rs:1-3,91,192-267` | Le natif **parle QMP** : `qmp_capabilities`, `query-status`, `query-version` (renvoie « qemu 0.0.0 »), `quit`, `stop`, `cont`, `screendump`, `send-key`, `system_powerdown`, `system_reset`, `fv-save-state`, `fv-load-state` | à **garder** (c'est un protocole, pas une dépendance) ; renommer dans la doc (17i) |
| P2 | `fv-vmm/src/vnc.rs:6-8,30-31` (extensions « QEMU Extended Key Event », « QEMU LED state »), `fv-display/src/rfb.rs`, `keymap.rs`, `leds.rs` | Le serveur VNC maison et le client de l'app utilisent les extensions de QEMU | à **garder** (protocole) |
| P3 | `fvctl/src/main.rs:53,321` : « qcodes QEMU » pour `fvctl keys` | Les noms de touches sont ceux de QEMU | à garder, texte à adapter |
| P4 | `fv-vmm/src/virgl.rs`, `dev/virtio_gpu3d.rs` | Reprennent la logique de `hw/display/virtio-gpu-virgl.c` de QEMU (phase 10 §15.1) | du **code Rust propre**, pas une dépendance |

### 1.4 3D : pile construite avec QEMU

| # | Zone | Ce que ça fait | Équivalent natif | Qui |
|---|---|---|---|---|
| G1 | `scripts/build-qemu-3d-d3d.sh` (193 lignes). Étapes : `deps llvm gn angle epoxy dxmt virgl usbredir qemu launcher verify` | Construit **dans un seul préfixe** `~/.ferrovisor/qemu-3d-next` : LLVM 15.0.7 (pour DXMT), gn, ANGLE, libepoxy, DXMT, virglrenderer, usbredir, **QEMU 11.1.4**, lanceur `qemu-system-aarch64-d3d` | le natif n'a besoin que de `virglrenderer` + `virgl_render_server` + DXMT (+ ANGLE/libepoxy pour que `libvirglrenderer` se charge, voir G6). **Les étapes `usbredir`, `qemu`, `launcher` ne servent qu'à QEMU** | W (3D) |
| G2 | `scripts/build-qemu-3d.sh` (4 lignes) | Délègue au précédent | à supprimer | — |
| G3 | `scripts/lib/qemu-fv-scanout.patch` (347 lignes, GPL-2.0-or-later, cité dans `NOTICE:7`) | Correctif **de QEMU** (copie du scanout Neptune pour VNC/egl-headless). Appliqué par `build-qemu-3d-d3d.sh:160` | le natif a son propre scanout (`virtio_gpu3d.rs`) | — |
| G4 | `scripts/lib/virgl-venus-hvf.patch` (93 lignes) | Correctif **de virglrenderer** (ring Venus sous HVF), appliqué `build-qemu-3d-d3d.sh:139` | **utile au natif : à conserver** | W (L en pause) |
| G5 | `scripts/lib/verify-3d-next.sh` (57 lignes, dont `:9,39-48` testent `bin/qemu-system-aarch64`), `lib/virgl-neptune-probe.c`, `lib/dxmt-smoke.c`, `lib/angle-stage.py`, `build-3d-probes.sh` | Vérifications et sondes de la pile | à adapter (sans QEMU) ; `virgl-neptune-probe.c` reprend « comme QEMU le fait » (commentaire) |  — |
| G6 | `fv-vmm/src/virgl.rs:163-260`, `fv-vmm/src/main.rs:41` (défaut `~/.ferrovisor/qemu-3d-next`) | `dlopen` de `lib/libvirglrenderer.1.dylib` ; variables DXMT/Neptune ; `libMoltenVK.dylib` cherché par son nom nu (Homebrew). **Observé** (`otool -L`) : `libvirglrenderer.1.dylib` est lié à `libepoxy.0.dylib` par un **chemin absolu dans `~/.ferrovisor/qemu-3d-next/lib`** | à relocaliser (`@rpath`, `Resources/3d`) | W (L en pause) |
| G7 | `native.rs:167,660-675`, `fvctl/src/main.rs:6720-6724`, `fv-core/src/gpu3d.rs:108-136` (`stack_problem(Tools::discover().qemu_3d)`) | Le natif **déduit le préfixe 3D du chemin du lanceur QEMU** (deux niveaux au-dessus de `…/bin/qemu-system-aarch64-d3d`) et refuse la 3D sans lui (message « scripts/build-qemu-3d-d3d.sh ») | à remplacer par un préfixe 3D direct (17a) | W |
| G8 | `qemu.rs:1004-1025` | Variables d'environnement pour le QEMU 3D (MoltenVK de Homebrew) | sans objet | W |
| G9 | `~/.ferrovisor/qemu-3d` (382 Mo), `qemu-3d-next` (429 Mo), `qemu-3d-usb` (430 Mo) | Observé (`du`, `ls`). Chaque préfixe contient `bin/qemu-system-aarch64`, `qemu-img`, `qemu-io`, `qemu-nbd`, `qemu-storage-daemon` (construits par nous, pas ceux de Homebrew). `qemu-3d-usb` = copie avec usbredir | `qemu-3d-next` : à **recopier sans QEMU** (17c) ; les deux autres : à supprimer par l'utilisateur à la fin (17j) | — |

### 1.5 USB (abandonné, tout est lié à QEMU)

| # | Zone | Taille | Équivalent natif | Qui |
|---|---|---|---|---|
| U1 | `crates/fv-usb-helper` (démon root : iokit.rs 460, server.rs 874, sys.rs 1630, main.rs 149), `crates/fv-usb-proto` (client, politique, 732 lignes) | ≈ 3 800 lignes Rust | **aucun** (pas de xHCI dans `fv-vmm` ; ROADMAP : « L'USB est abandonné ») | W |
| U2 | `fv-backend/src/usb.rs` (1031), `fv-core/src/usb.rs` (856), `fv-ffi/src/usb.rs` (204), `qemu.rs:394` (`xhci_device_arg`), `:588-675`, `:1239-1520` (`usb_attach/detach/list/capture_support`) | ≈ 2 100 lignes | aucun | W |
| U3 | `fv-config/src/config.rs:487-540` (`UsbConfig`, règles, `redir`, ports xHCI) | champ `usb` du `config.json` | aucun ; le champ peut rester lu et ignoré | W |
| U4 | `app/Sources/Ferrovisor/UsbModel.swift` (241), `FerrovisorKit/UsbLogic.swift` (95), menu USB dans `FerrovisorApp.swift:176-177` | ≈ 340 lignes Swift | aucun | W |
| U5 | `fvctl/src/main.rs:5335-5340` (`fvctl usb … redir`), `scripts/build-usb-helper.sh`, `install-usb-helper.sh`, `uninstall-usb-helper.sh`, `build-app.sh:66-72` | scripts | aucun | W |
| U6 | `docs/phase-9.md`, `phase-9b.md` | doc | historique, à marquer « abandonné » | — |

Le clavier et la tablette USB (`usb-kbd`, `usb-tablet`, `qemu.rs:203-204`) et le CD d'installation en `usb-storage`
(`qemu.rs:222,234`) sont du **matériel émulé par QEMU** : le natif a `virtio-input` et un lecteur AHCI.

### 1.6 Configuration, bundle, FFI

| # | Zone | Ce que ça fait | Statut |
|---|---|---|---|
| C1 | `fv-config/src/config.rs:149-190` (`BackendKind::{Qemu, Native}`, défaut `Qemu` pour les anciennes configs, `NEW_VM_DEFAULT = Native`), tests `:905-972` | Choix du moteur par VM | à transformer (17h) : `qemu` n'est plus lancé, il signifie « VM à migrer » |
| C2 | `config.rs:196-201` (`DisplayFrontend::QemuWindow`), `fvctl/src/main.rs:290-292,6469-6472` (`--qemu-window`), `fv-ffi/src/lib.rs:144-152`, `app/…/DisplayWindow.swift:15,78-104` | Fenêtre `-display cocoa` de QEMU | **aucun** équivalent (le natif n'a pas de fenêtre propre ; l'app affiche l'écran). Supprimer ; une config `qemu_window` doit rester **lisible** (sinon l'ancien `config.json` ne se charge plus) |
| C3 | `config.rs:203-215` (`GpuMode::Virgl`, doc « QEMU 3D »), `fv-core/src/lib.rs:1532` | Texte à corriger | W |
| C4 | `fv-config/src/bundle.rs:91` (`disk_path` = `disk.qcow2`), `:96` (`raw_disk_path` = `disk.raw`), `:166-168` (`agent_qemu_socket`), `:213` (`qemu_pid_file`), `:235` (`qemu_log`) | Noms de fichiers du bundle | à renommer sans casser les VM existantes (17i) |
| C5 | `fv-ffi/src/convert.rs:14-37`, `fv-ffi/src/lib.rs:239,356` (`EngineChoice::{Auto, Native, Qemu}`), `fv-ffi/src/agent.rs:892` | Sélecteur de moteur côté FFI | à retirer (17h) ; **régénérer** `app/Sources/FerrovisorKit/Generated/fv_ffi.swift` (24 occurrences « qemu ») |
| C6 | `fv-core/src/lib.rs:230-345` (`plan_backend`, `native_blockers`, note « Moteur QEMU choisi automatiquement »), `:896`, `fv-core/src/snapshot.rs:471-484` (`active_disk_path` : qcow2 ou brut ; `DISK_BACKUP = "disk.qcow2"`), `:939,998,1011,1043,1660,1721` (commentaires et gardes propres à QEMU : « QEMU ne sait charger la mémoire que dans un processus neuf ») | Logique de choix et de restauration à deux moteurs | à simplifier (17h/17j) |
| C7 | `fv-core/src/install.rs:198`, `fv-core/src/clone.rs:245-246` | Fichiers `qemu.log`, `qemu.pid`, disque qcow2 recréé par `prepare` | à nettoyer |
| C8 | `fv-core/src/lib.rs:701` (`Manager::new` → `AutoBackend::new()`) | Point d'entrée | `NativeBackend` seul |

### 1.7 CLI `fvctl`

| Zone | Contenu |
|---|---|
| `fvctl/src/main.rs:154-156` | `--backend native\|qemu` de `create` ; choix automatique de QEMU (ISO sans pile AHCI, etc.) |
| `:237-241`, `:5714-5719` | `convert-backend --to native\|qemu`, `--revert`, `--discard-backup`, `--verify` (= `qemu-img compare`) |
| `:290-292` | `start --qemu-window` |
| `:1198` | aide de `fvctl gpu` (« QEMU 3D ») |
| `:3548,3565,5488,6264,6394,6507` | libellés de moteur dans `list`, `status`, `start` |
| `:5335-5340` | `usb … redir` (QEMU usbredir) |
| `:6103,6509` | `RunningVm.qemu_pid` affiché comme « pid » |
| `:6720-6724` | avertissement « QEMU 3D introuvable » |
| `:6993` | `fvctl doctor` : liste `qemu-system-aarch64`, `qemu-img`, `swtpm`, firmware EDK2 de Homebrew, « QEMU usbredir », firmware Ferrovisor (`tools.rs:270-320`) |

### 1.8 App Swift

| Fichier | Contenu QEMU |
|---|---|
| `Ferrovisor/ContentView.swift:64` | **Bandeau « Outils manquants » : `brew install qemu swtpm`**, alimenté par `doctor()` (`fv-ffi/src/lib.rs:843`). Tant que le diagnostic exige `qemu`, il s'affiche chez un utilisateur qui n'a que le natif |
| `Ferrovisor/NewVMSheet.swift:122,291` | Sélecteur de moteur Automatique / Natif / QEMU |
| `Ferrovisor/ConvertSheet.swift:12`, `DetailView.swift:486` | Feuille et section « Moteur » : conversion QEMU ↔ natif |
| `FerrovisorKit/EngineSummary.swift` (9 occurrences), `Tests/…/EngineSummaryTests.swift` (8) | Textes dépendants du moteur, « EDK2 de Homebrew · Secure Boot inactif » |
| `AppModel.swift:264,282,546`, `VmService.swift:147` | « QEMU ne l'ajoute pas à chaud » (partage), « QEMU 3D absent », « automatique (natif sauf option QEMU) » |
| `DisplayWindow.swift:15,78-104`, `FerrovisorApp.swift:176-177`, `UsbModel.swift`, `UsbLogic.swift`, `VMDisplay.swift:75`, `ResizePlanner.swift:33`, `UnexpectedStop.swift:3` | Fenêtre QEMU, USB, commentaires |

### 1.9 Tests, scripts, documentation, dépendances

| Zone | Contenu |
|---|---|
| Tests Rust dépendant de QEMU | `fv-backend/src/qemu.rs` (26 tests), `snapshot.rs` (2), `usb.rs` (10), `tools.rs` (5), `auto.rs` (2), `crash.rs` (1), `relay.rs` (nommage « qemu » dans ≈ 12 tests), `fv-core/src/convert.rs` (11 tests, faux `qemu-img` `:811`), `fv-core/src/usb.rs` (11), `fv-core/src/testutil.rs:437-439` (**`FakeBackend` avec `backend: Some(Qemu)` par défaut** : beaucoup de tests de `fv-core` en dépendent), `linux_tests.rs:157-159`, `fv-config/src/config.rs:905-972` |
| Tests d'intégration | `fv-backend/tests/samba_reel.rs` (Samba, pas QEMU), `fv-vmm/tests/boot_windows.rs:1` (variables `FV_VMM_WINDOWS_*`, facultatif) |
| Scripts | `build-qemu-3d.sh`, `build-qemu-3d-d3d.sh`, `lib/qemu-fv-scanout.patch`, `lib/verify-3d-next.sh`, `build-usb-helper.sh`, `install-usb-helper.sh`, `uninstall-usb-helper.sh` ; à adapter : `build-app.sh:66-72` (USB), `build-firmware.sh:2,24,43` (commentaires) |
| README | `README.md:28` (« QEMU sert encore de moteur de transition »), **`:39` : `brew install rustup qemu swtpm samba aarch64-elf-gcc acpica`** |
| `SECURITY.md:109`, `NOTICE:7,12` | Mentions de QEMU (le correctif GPL de QEMU disparaît du dépôt avec G3) |
| Documentation | `docs/ARCHITECTURE.md:12,21,44-69,80` (« `QemuBackend` : échafaudage temporaire »), `ROADMAP.md`, `conception-linux.md`, `conception-reseau.md`, `phase-*.md` (journal historique : à ne pas réécrire, ajouter une note en tête de ceux qui décrivent QEMU) |
| `fv-agent` invité | `guest/fv-agent/src/power.rs:8`, `share.rs:2,29` : commentaires seulement |
| Dépendances Homebrew utilisées pour QEMU | `qemu` (qui fournit `qemu-system-aarch64`, `qemu-img` et le firmware EDK2). Observé dans `/opt/homebrew/Cellar` : `qemu`, `swtpm`, `libtpms`, `samba`, `molten-vk` installés |

## 2. Fonctions qui n'existent qu'avec QEMU aujourd'hui

Vérifié dans le code pour le natif (`native.rs`, `fv-vmm`) et dans les documents de phase.

| Fonction | Sous QEMU | Natif aujourd'hui | Verdict |
|---|---|---|---|
| **Disque qcow2** (compression, copy-on-write interne) | oui (`-drive format=qcow2`) | disque **brut creux** + clones APFS ; lecture qcow2 → brut en Rust (`fv-image/src/qcow2.rs`) ; **pas d'écriture qcow2** | à ne pas porter ; garder la lecture (images cloud Linux, migration) |
| **Instantanés internes qcow2 à froid** | `qemu-img snapshot` | clones APFS du disque brut | équivalent, mais les anciens ne sont pas lisibles : voir 17f |
| **Instantanés à chaud QEMU** | `snapshot-save` dans le qcow2 | instantanés à chaud natifs en **2D uniquement** (`native.rs:432-447` refuse la 3D) | fonction équivalente ; **les états existants sont perdus** |
| **Conversion de moteur** | `qemu-img convert` / `compare` | non | à réécrire sur `fv-image` (17e), sens unique vers le natif |
| **3D Windows (Neptune/DXMT) avec le binaire QEMU** | `virtio-gpu-gl-pci` + `egl-headless` (≈ 33 images/s, phase 7a) | `--gpu virgl` dans `fv-vmm` (≈ 60 images/s, phase 10 §15.3) | **natif complet** ; seule la **construction** de la pile dépend de QEMU |
| **3D Linux (Venus)** | QEMU 3D (non testé comme produit) | essai 16g sous `FV_EXPERIMENTAL_LINUX_3D=1`, **en pause** (aucun bureau accéléré, blocage intermittent non expliqué, `phase-16g.md` §3, §5, §8) | à ne pas porter (décision D1) |
| **USB** (xHCI, `usb-host`, usbredir, démon root) | oui | aucun | abandonné (D3) |
| **Fenêtre QEMU (`-display cocoa`)** | oui | aucun | à supprimer |
| **Ballon mémoire** (`virtio-balloon-pci`, `qemu.rs:251`) | oui (Windows) | **aucun** (`convert.rs:331` : « Absents du moteur natif : … ballon mémoire ») | à ignorer en v1 (D6) ; Linux 16i « plus tard » |
| **Branchement à chaud du média des outils** | `device_add`/`device_del` (`qemu.rs:1191-1237`) | non pris en charge ; le média est branché **au démarrage** comme lecteur AHCI (`native.rs:184-211`) ; `tools_media_attached` renvoie toujours `false` (`native.rs:943`) | à ignorer en v1 |
| **Firmware EDK2 de Homebrew** | oui (sans Secure Boot) | non ; firmware Ferrovisor uniquement | à retirer |
| **TPM 2.0** | `swtpm` + TIS | `swtpm` + **CRB** (complet, phase 10 §11.4) | natif complet ; `swtpm` reste |
| **Secure Boot** | oui | oui (phase 13) | complet |
| **Réseau** (NAT utilisateur, cartes `fv-netd`, redirections, DHCP, pare-feu) | `-nic user` + `-netdev dgram` | NAT intégré `slirp.rs` + `--net socket=…` ; toutes les fonctions de la phase 15 sont dans `fv-net`, indépendantes du moteur | complet. Limite observée : le NAT intégré historique n'a pas de redirection entrante (phase 10 §11.5), mais les 3 VM de l'utilisateur sont en `network.mode = "user"` sans cartes `fv-netd`, donc c'est ce NAT qu'elles auront |
| **Dossier partagé / transfert** | `guestfwd` vers `smbd` | `--guestfwd` identique | complet |
| **Agent invité, presse-papiers, résolution, arrêt ACPI** | virtio-serial, QMP `system_powerdown` | virtio-console, GED, QMP | complet (phase 10 §11, §14) |
| **Windows depuis ISO** | `usb-storage` | lecteur AHCI/ATAPI, firmware reconstruit avec la pile CD (phase 12) | complet si le firmware est celui de phase 12 (observé : `firmware.avant-ahci-20261215` présent, le firmware courant a donc la pile) |
| **Linux** | code présent mais plus utilisé | seul moteur depuis 16a (`conception-linux.md` : « Moteur natif d'abord ») | complet |

Conclusion (observé) : **aucune fonction utilisée au quotidien n'est exclusivement QEMU**, hormis l'USB (abandonné), le
ballon mémoire (jamais présent côté natif), la fenêtre QEMU, et les **données** (qcow2, instantanés QEMU).

## 3. Les VM existantes de l'utilisateur

Lecture seule de `config.json`, de la liste des fichiers, de l'en-tête et de la table des instantanés du qcow2
(`python3 -I`, aucune écriture) et de `ps` (aucun processus `qemu-system`, `fv-vmm`, `swtpm` ni `fv-agent-relay` en
cours à l'analyse). Rien n'a été lancé, arrêté ni modifié. Les fichiers `tpm/*`, `shares/*`, `keys/*` n'ont pas été lus.

Le dossier de données par défaut ne contient que ces trois VM (observé). Les VM Linux citées dans `phase-16g.md`
(`bureau-ubuntu`, `bureau-kali`) sont ailleurs ou ont été supprimées : **non vérifié**. Une VM Linux est de toute
façon déjà native (disque brut), donc sans migration.

### 3.1 Constat (détail par VM gardé hors du dépôt)

Résumé générique des VM Windows de l'auteur, toutes créées avant le moteur natif (**observé**, lecture seule des
`config.json`) :

- moteur **QEMU** (pas de champ `backend`), disque `disk.qcow2` v3 sans fichier de base ni chiffrement, firmware
  Homebrew, TPM `swtpm`, `display.gpu = virgl`, `tools_media = true` ;
- certaines ont des **instantanés internes qcow2**, presque tous **à chaud** : leur état mémoire est au format de
  QEMU, illisible par `fv-vmm` (**supposé**) ; seul le disque de chaque instantané est récupérable ;
- le convertisseur actuel (`convert.rs:535-545`) refuse un disque qui a des instantanés internes ;
- sous le natif, `gpu = virgl` exige la pile 3D (`native.rs:167,660-675`), sinon la VM refuse de démarrer ;
- le changement de firmware modifie les mesures TPM : un secret scellé (BitLocker, Windows Hello) peut demander la
  clé de récupération (`phase-11.md` §2) ; à vérifier dans chaque VM avant migration.

### 3.2 Migration sans perte, étape par étape

Tout se fait **VM arrêtée**, sur une copie d'abord. `cp -c -R` (clone APFS : instantané, sans place) fonctionne sur le
même volume ; il reste 500 Gio libres sur 926 (observé), largement assez : un disque brut creux occupe à peu près
l'espace réellement utilisé (≈ 34 à 42 Gio pour ces VM d'après les mesures des phases 10, 11 et 13 ; **à mesurer** sur
les vrais disques).

| Élément | Procédure | Risque |
|---|---|---|
| **Sauvegarde** | cloner le bundle entier (`cp -c -R <vm>.fvm <vm>.fvm.sauvegarde`) avant toute opération ; le convertisseur garde aussi l'ancien disque dans `conversion-backup/` (renommage, pas de copie) | nul |
| **Disque** | qcow2 → brut creux par `fv-image::qcow2` (lit l'**état courant** du disque : la table L1 active ; les instantanés ne sont pas copiés). Écriture dans `disk.raw.partial`, vérification, `fsync`, renommage atomique ; le qcow2 n'est jamais modifié. Valeur ajoutée à écrire : progression, annulation, **vérification** (relecture et comparaison par blocs, remplaçant `qemu-img compare`) | faible : le lecteur Rust existe, il lui manque la progression et la vérification (17d) ; on peut le valider **une fois** contre `qemu-img convert` (sortie octet par octet identique) tant que QEMU est installé |
| **Instantanés internes** | voir 17f. Aucune perte si l'on garde le qcow2 d'origine en archive | moyen (format) |
| **Variables UEFI** (`efi-vars.fd`) | conservées telles quelles (même format de 64 Mio, déjà observé fonctionnel). Positionner `firmware.ferrovisor = true` pour que l'app affiche le bon firmware | faible |
| **TPM** (`tpm/`) | conservé tel quel (même `swtpm`, même dossier). L'interface passe de TIS à CRB : Windows redétecte le TPM. Avant : vérifier BitLocker dans l'invité (`manage-bde -status`) et le suspendre si actif | moyen si BitLocker |
| **Configuration** | écriture atomique de `config.json` en dernier (`backend = native`) ; `display.gpu` selon D1 ; `tools_media` selon besoin | faible |
| **Premier démarrage** | Windows redétecte brièvement le matériel (xHCI → virtio-input, plus de ballon). Contrôler : agent connecté, dossier Z:, réseau, résolution, arrêt propre | faible |
| **Retour arrière** | `--revert` tant que `conversion-backup/` existe (disque, config, variables UEFI, TPM d'avant) | nul |
| **Validation** | `--discard-backup` supprime l'ancien qcow2 (libère 34, 73 et 40 Gio) | irréversible : demander confirmation |

Ordre suggéré : `win11-sb` d'abord (aucun instantané, le plus simple, déjà éprouvé sous le natif), puis `win11`, puis
`win11-test` (7 instantanés, pilote 3D installé).

## 4. Plan par étapes

Dépendances : 17a avant tout ; 17b, 17c et 17d indépendantes entre elles ; 17e après 17d ; 17f après 17e ; 17g après
17e (et 17c si la 3D est gardée) ; 17h après 17g ; 17i après 17h ; 17j en dernier.

Conformément à la consigne « gros tests à la fin », chaque étape se vérifie par des tests unitaires et des commandes
courtes ; les essais réels longs sont regroupés dans la liste de fin (section 4.1).

### 17a. Découpler le natif du code QEMU (refactor, aucun changement de comportement) : M

- **But** : faire de `native.rs` un backend qui ne dépend plus de `qemu.rs`, `tools.rs` (partie QEMU) ni du lanceur 3D.
- **Fichiers** : `fv-backend/src/qemu.rs` (sortir `AGENT_PORT_NAME`, `relay_binary`, `build_relay_args`, `build_swtpm_args`,
  `shell_quote`, `hostmem_mib` vers un module commun), `tools.rs` (séparer `HostTools {swtpm, samba, firmware, pile_3d}` de
  la partie QEMU ; la pile 3D devient un **préfixe** `FV_3D_PREFIX`, défaut `~/.ferrovisor/3d`, avec repli sur
  `qemu-3d-next` tant que 17c n'est pas faite), `native.rs:142-172,660-675`, `fv-core/src/gpu3d.rs:108-136`,
  `fvctl/src/main.rs:6720`, `crash.rs`, `sharing.rs:20`, `fv-vmm/src/main.rs:41`.
- **Réussite** : `cargo test --workspace` vert ; `rg "qemu" crates/fv-backend/src/native.rs` ne trouve plus que des
  commentaires ; `fvctl doctor` ne liste plus `qemu-system-aarch64` ni `qemu-img` comme **requis** pour une machine
  qui n'a que des VM natives ; la 3D ne cherche plus `qemu-system-aarch64-d3d`.
- **Risque** : faible (déplacements). Sert de base à tout le reste.

### 17b. Retirer l'USB : S à M

- **But** : supprimer ≈ 6 300 lignes mortes (U1 à U6). Décision D3.
- **Fichiers** : crates `fv-usb-helper`, `fv-usb-proto` (et du `Cargo.toml` du workspace) ; `fv-backend/src/usb.rs` et
  les méthodes `usb_*` du trait `Backend` (`lib.rs`) et de `auto.rs` ; `fv-core/src/usb.rs`, `fv-ffi/src/usb.rs`
  (regénérer `fv_ffi.swift`) ; Swift (`UsbModel`, `UsbLogic`, menu) ; `fvctl usb` ; scripts `*-usb-helper.sh`,
  `build-app.sh:66-72` ; `UsbConfig` laissé en lecture seule (champ ignoré, pour ne pas casser les `config.json`).
- **Réussite** : le workspace compile sans ces crates ; un `config.json` contenant `"usb":{…}` se charge toujours
  (test) ; `rg "usb" app/Sources` ne trouve plus rien d'actif ; les docs 9 et 9b portent la mention « abandonné ».
- **Risque** : faible. Rien d'installé côté Mac (observé : pas de `usb-helper` dans `/Library`).

### 17c. Pile 3D autonome, sans QEMU : M (si la 3D Windows est gardée, D1)

- **But** : construire seulement ce que `fv-vmm` charge : `virglrenderer` (avec `virgl-venus-hvf.patch`),
  `virgl_render_server`, DXMT (et LLVM 15.0.7, gn pour le construire), ANGLE et libepoxy (nécessaires au chargement de
  `libvirglrenderer`, **supposé** pour `libEGL` ; `libepoxy` est lié en dur, observé), dans un préfixe sans QEMU,
  relocalisable.
- **Fichiers** : nouveau `scripts/build-3d-stack.sh` extrait de `build-qemu-3d-d3d.sh` (étapes `deps llvm gn angle epoxy
  dxmt virgl verify`, sans `usbredir qemu launcher`) ; remplacement des chemins absolus par `@rpath`/`@loader_path`
  (`install_name_tool`) pour pouvoir livrer `Resources/3d` dans l'app ; `fv-vmm/src/virgl.rs:163-260` (chercher
  `Resources/3d` puis `~/.ferrovisor/3d`) ; `lib/verify-3d-next.sh` sans les étapes 4-5 (QEMU) ; `fv-core/src/gpu3d.rs`.
- **MoltenVK** : `fv-vmm` demande `libMoltenVK.dylib` par son nom nu (`virgl.rs:245`). **Supposé** que Windows
  (Neptune/DXMT, Direct3D 11 → Metal direct) n'en a pas besoin et que seul Venus (Linux, en pause) s'en sert : si c'est
  confirmé, MoltenVK sort du périmètre v1 (décision D1/D4).
- **Réussite** : le préfixe ne contient aucun binaire `qemu*` ; `brew uninstall --ignore-dependencies qemu` n'empêche
  pas la 3D ; une VM Windows de test démarre en `--gpu virgl` avec le nouveau préfixe, le contrôleur 3D est « OK » dans
  Windows et la sonde Direct3D 11 de `guest/3d-probes` passe ; `otool -L` ne renvoie aucun chemin vers `~/.ferrovisor`
  ni vers le dossier de travail.
- **Risque** : moyen (compilations longues, révisions épinglées, SDK Metal). **Si D1 = pause : étape sautée**, et 17j
  retire aussi `virgl.rs`, `virtio_gpu3d.rs` et le script (≈ 1 500 lignes Rust de moins, voir D1).

### 17d. qcow2 complet en Rust (`fv-image`) : M

- **But** : remplacer toutes les fonctions de `qemu-img` dont on a besoin : lire (déjà fait), **progresser**, **annuler**,
  **vérifier**, lire un **instantané interne** précis, dire s'il y en a.
- **Fichiers** : `fv-image/src/qcow2.rs` (+ `snapshots()` qui lit la table à l'offset de l'en-tête [nb d'instantanés à
  l'octet 60, offset de la table à l'octet 64], `convert_to_raw_with(options, progress, cancel)`, `convert_snapshot_to_raw(tag)`,
  `verify(src, raw)`, `info()` : taille virtuelle, nombre d'instantanés, drapeaux). Tests avec de petits qcow2
  **fabriqués en Rust** dans le test (écrivain minimal : en-tête, L1/L2, refcount ignorés par le lecteur) pour ne pas
  dépendre de `qemu-img` ; un test facultatif (variable d'environnement) compare à `qemu-img convert` sur un qcow2 fourni.
- **Réussite** : tests verts sans `qemu-img` dans le `PATH` ; lecture d'une copie clonée (APFS) du qcow2 de `win11-sb`
  identique octet pour octet à la sortie de `qemu-img convert -O raw` (comparaison unique, faite par l'utilisateur ou en
  essai guidé, tant que QEMU est présent) ; mesure du débit (objectif : ≥ 500 Mio/s sur le M5, **à mesurer**, contre ≈ 1,1 Gio/s
  observés pour `qemu-img`, phase 10 §9.1 : 37 Gio en 33 s) ; refus clair des cas non pris en charge (déjà fait).
- **Risque** : faible à moyen (le format est connu ; les trois disques de l'utilisateur n'utilisent aucune option rare, observé).

### 17e. Conversion de moteur sans `qemu-img` : M

- **But** : `fvctl convert-backend <vm> --to native` utilise `fv-image` ; plus de `--to qemu`, plus de `qemu-img` ; une
  VM `qemu` devient « à migrer ».
- **Fichiers** : `fv-core/src/convert.rs` (retirer `ConvertEnv.qemu_img`, `qemu_img_info`, `run_qemu_img_convert`,
  le `compare` ; garder le plan, la sauvegarde, le retour arrière ; positionner `firmware.ferrovisor = true` et proposer
  `tools_media`/`gpu` selon D1 ; remplacer la règle `src_info.internal_snapshots > 0 → refus` par le choix de 17f),
  `fvctl/src/main.rs:237-241,5714-5719`, `fv-ffi/src/convert.rs`.
- **Réussite** : tests (disque fabriqué, faux `qemu-img` supprimé) ; `convert-backend --dry-run` sur une copie d'une VM
  de l'utilisateur affiche le plan sans toucher au bundle ; conversion d'une VM jetable de bout en bout (qcow2 → brut,
  démarrage, agent, arrêt, `--revert`, `--discard-backup`) ; le retour vers QEMU est refusé avec un message clair.
- **Risque** : moyen (c'est le chemin qui touche aux données ; toutes les protections de la phase 11 sont conservées).

### 17f. Instantanés qcow2 existants : M (selon D2)

- **But** : ne pas perdre silencieusement les instantanés. Selon D2 :
  (a) **abandon contrôlé** : la conversion les ignore, avertit, garde le qcow2 d'origine dans `conversion-backup/` ;
  (b) **disque seul** : chaque instantané (à froid ou à chaud) devient un instantané à froid natif (clone `snapshots/<id>.disk.raw`) en
  réutilisant `efi-vars.fd`, `tpm/` et `config.json` déjà présents dans `snapshots/<id>/`. Pour limiter la place, écrire
  chaque instantané comme **clone APFS de son parent** (champ `parent` des `meta.json`) puis ne réécrire que les clusters
  dont l'entrée L2 diffère ; sinon 7 instantanés pleins de ≈ 37 Gio chacun (≈ 260 Gio) seraient écrits. L'état mémoire
  des instantanés à chaud est perdu : les marquer « à froid, converti depuis un instantané à chaud QEMU » (un disque
  figé en marche est cohérent comme après une coupure de courant : Windows rejoue son journal, **supposé** sans danger).
- **Fichiers** : `fv-image/src/qcow2.rs`, `fv-core/src/convert.rs`, `fv-core/src/snapshot.rs` (nouveau champ de
  provenance dans `meta.json`, absent = historique), `fv-backend/src/native_snapshot.rs`.
- **Réussite** : conversion d'une copie de `win11` (3 instantanés) : les 3 apparaissent dans `fvctl snapshot list`,
  le retour à l'un d'eux démarre Windows, l'espace ajouté est bien inférieur à 3 disques pleins ; avec (a), l'avertissement est
  affiché et le qcow2 reste intact.
- **Risque** : moyen. **C'est l'étape facultative** : si D2 = abandon, elle se réduit à l'avertissement (S).

### 17g. Migrer les trois VM de l'utilisateur : S (hors temps d'essai)

- **But** : passer `win11-sb`, `win11`, `win11-test` au natif sans perte, **avec l'utilisateur aux commandes**.
- **Procédure** : section 3.2. Avant : clone APFS du bundle (sauvegarde) ; vérification BitLocker ; décision D1 (pour
  `win11-test` : désinstaller `viogpu3d` ou garder la 3D) ; répétition sur un clone avec un `FV_HOME` temporaire court ;
  puis conversion réelle, un bundle à la fois, avec `--revert` disponible jusqu'à validation.
- **Réussite** (par VM) : démarrage jusqu'au bureau, agent connecté, dossier Z: monté, réseau, arrêt propre ;
  `chkdsk` en lecture seule sans erreur ; `fvctl list` indique « natif (fv-vmm) » ; `fvctl firmware <vm> secure-boot status`
  cohérent ; seulement alors `--discard-backup`.
- **Risque** : le seul où des données de l'utilisateur sont en jeu, d'où la sauvegarde clonée, la répétition sur copie et le
  `--revert`. **Aucune suppression de qcow2 avant validation écrite de l'utilisateur.**

### 17h. VM historiques, configuration et interface : M

- **But** : l'app et `fvctl` ne connaissent plus QEMU ; une VM `backend:"qemu"` restante est affichée « à migrer » (démarrage
  refusé avec le message et la commande, jamais de repli silencieux).
- **Fichiers** : `fv-config/src/config.rs` (`BackendKind::Qemu` conservé **en lecture** comme valeur héritée ;
  `DisplayFrontend::QemuWindow` lu comme `App` ; défaut inchangé pour ne pas basculer une ancienne config sur le natif par
  erreur), `fv-core/src/lib.rs:230-345` (plus de `plan_backend` ni de note « QEMU choisi »), `fv-ffi` (retirer `EngineChoice`,
  regénérer le Swift), `NewVMSheet.swift`, `ConvertSheet.swift`, `DetailView.swift`, `EngineSummary.swift` (+ tests),
  `ContentView.swift:64` (bandeau : `brew install swtpm samba`), `AppModel.swift`, `VmService.swift`, `DisplayWindow.swift`,
  `fvctl doctor` (vérifie `fv-vmm`, firmware Ferrovisor, `swtpm`, `smbd`, pile 3D si activée), `README.md:28,39`.
- **Réussite** : `swift test` et `cargo test` verts ; l'app sans QEMU installé n'affiche plus de bandeau « Outils manquants » ;
  les trois anciennes configs (copies) se chargent ; `rg -i qemu app/Sources` ne laisse que des mots légitimes (liste
  explicite) ; `fvctl create` n'a plus `--backend`.
- **Risque** : faible à moyen (beaucoup de fichiers, peu de logique).

### 17i. Renommages internes et protocole : S

- **But** : plus de « qemu » dans les noms de code, tout en gardant les VM existantes lisibles.
- **Fichiers** : `bundle.rs` (`agent_qemu_socket` → `agent_engine_socket` ; fichiers transitoires de `run/` : aucune
  compatibilité à garder ; `logs/qemu.log` : lire `vmm.log`, ignorer l'ancien), `RunningVm.qemu_pid` → `engine_pid`
  (FFI, Swift, `fvctl`), `relay.rs` (`Side::Qemu`, `qemu_gone`), `netcards.rs` (`QEMU_FD_BASE`), `crash.rs`, doc de `ctl.rs`
  (« protocole de contrôle compatible QMP »), `fvctl keys` (« noms de touches »).
- **Réussite** : `rg -i qemu crates app guest` ne trouve que : les protocoles empruntés (P1 à P4), `fw_cfg`, la plateforme
  EDK2 `ArmVirtQemu`, les messages d'historique de migration, `NOTICE` ; liste d'exceptions écrite dans le dépôt et
  vérifiée par un test.
- **Risque** : faible.

### 17j. Suppression finale : M

- **But** : supprimer le backend QEMU, les scripts et les dépendances Homebrew devenues inutiles.
- **Fichiers supprimés** : `fv-backend/src/qemu.rs`, `snapshot.rs`, `auto.rs`, les tests QEMU, l'ancienne branche de
  `tools.rs`, `fv-core` : code de conversion vers QEMU et de restauration « QEMU neuf » (`snapshot.rs:939,1011,1043,1660,1721`) ;
  `scripts/build-qemu-3d.sh`, `scripts/build-qemu-3d-d3d.sh` (remplacé par 17c), `scripts/lib/qemu-fv-scanout.patch`,
  `lib/verify-3d-next.sh` (version QEMU) ; `NOTICE:7` ; `SECURITY.md:109`, `README` : `brew install rustup swtpm samba
  aarch64-elf-gcc acpica` (plus `qemu`) ; `ARCHITECTURE.md`. `Backend` reste un trait (tests, `FakeBackend`), `NativeBackend` seul
  implémenteur de production ; `Manager::new` crée `NativeBackend`. `FakeBackend` ne porte plus `Qemu` par défaut.
- **À la charge de l'utilisateur** (je n'y touche pas) : `brew uninstall qemu` (QEMU n'est plus nécessaire : le firmware EDK2
  de Homebrew non plus) ; supprimer `~/.ferrovisor/qemu-3d` (382 Mo) et `qemu-3d-usb` (430 Mo), et `qemu-3d-next` (429 Mo)
  une fois la pile de 17c installée ailleurs ; supprimer `conversion-backup/` des VM migrées.
- **Réussite** : `which qemu-system-aarch64 qemu-img` vide, `PATH` sans Homebrew `qemu` : `cargo test --workspace`, `swift test`,
  `fvctl doctor` verts ; `rg -i "qemu-img|qemu-system|qemu_img|brew install qemu" .` : aucun résultat ; le dépôt ne contient plus de
  fichier GPL de QEMU ; liste d'essais réels de la section 4.1 jouée.
- **Risque** : faible une fois 17g validée (c'est l'étape « supprimer » : aucune suppression avant que les trois VM aient été validées
  sous le natif).

### 4.1 Essais réels à faire à la fin (à réunir pour 17j)

1. Création Windows depuis ISO, installation automatique, Secure Boot actif, TPM (`Confirm-SecureBootUEFI`).
2. Les trois VM migrées : bureau, agent, partage Z:, presse-papiers, arrêt, redémarrage.
3. Instantanés : à froid, à chaud en 2D, refus clair en 3D, retour, suppression, **convertis de QEMU** (17f).
4. 3D Windows sur le nouveau préfixe (si D1 = garder) : contrôleur 3D « OK », sonde Direct3D 11, instantané à chaud refusé.
5. Linux : image cloud et ISO, agent, partage, arrêt.
6. Réseau : cartes `fv-netd`, redirections, tunnels (déjà à valider par l'utilisateur, ROADMAP §3).
7. Machine sans QEMU : désinstaller, `fvctl doctor`, README appliqué sur un compte neuf (« procédure non vérifiée sur un Mac
   vierge », `README.md`).

## 5. Décisions à prendre par l'utilisateur

| # | Question | Options | Recommandation |
|---|---|---|---|
| **D1** | **3D Windows : garder ou mettre en pause** (comme la 3D Linux, 16g) ? | **Garder** (expérimental, désactivé par défaut) : coûte 17c (pile autonome : LLVM 15.0.7, DXMT, ANGLE, libepoxy, virglrenderer) et laisse MoltenVK/DXMT dans les dépendances ; la 3D Windows fonctionne déjà sous le natif (phase 10 §15.3, phase 14) mais exige le mode test de Windows et exclut Secure Boot. **Pause** : on retire la pile 3D, `virgl.rs` et `virtio_gpu3d.rs` (≈ 1 500 lignes Rust, plus le script de construction), on remet les 3 VM en `virtio` (et on désinstalle `viogpu3d` de `win11-test`) | Je recommande **garder en expérimental, mais sans bloquer le retrait de QEMU** : faire 17a, 17b, 17d à 17j d'abord ; 17c peut passer en dernier ou être reportée, car 17j peut garder `~/.ferrovisor/qemu-3d-next` comme pile **provisoire** (sans QEMU installé). C'est un choix de produit, pas technique |
| **D2** | **Instantanés qcow2 existants** (10 : 1 à froid, 9 à chaud) | (a) abandonner (le qcow2 d'origine reste archivé tant que l'utilisateur ne l'a pas supprimé) ; (b) convertir en instantanés à froid « disque seul » (17f complet) ; l'état mémoire est perdu dans les deux cas | **(a) pour `win11-test`** (7 essais du 10 décembre, ≈ 24 Gio d'états) et **(b) pour le seul instantané à froid de `win11`** si l'utilisateur y tient. À confirmer : ces instantanés semblent être des essais de la phase 5 (**supposé**) |
| **D3** | **USB** (déjà abandonné) | supprimer tout (code, démon, scripts, interface), ou garder le champ `usb` du `config.json` en lecture seule | **Supprimer le code, garder le champ en lecture seule** (compatibilité des configs) |
| **D4** | **MoltenVK** : bouteille Homebrew ou compilé par nous (`phase-16g.md` §6) | seulement utile à Venus (Linux, en pause) ; **supposé** inutile à la 3D Windows (DXMT passe par Metal direct) | Ne rien faire tant que la 3D Linux est en pause ; vérifier l'hypothèse pendant 17c |
| **D5** | **Compatibilité des anciens `config.json`** | tout garder lisible (`backend:"qemu"`, `display.frontend:"qemu_window"`, `usb`), ou casser (le README prévient que le format peut changer) | **Garder lisible** : coût nul, évite une panne à l'ouverture de l'app tant qu'une VM n'est pas migrée |
| **D6** | **Ballon mémoire, branchement à chaud du média des outils** (absents du natif) | ignorer, ou porter | **Ignorer en v1** (Linux 16i « plus tard ») |
| **D7** | **Outil de migration QEMU dans la v1 ?** | garder `convert-backend --to native` dans la v1, ou le retirer après migration des trois VM | Le garder jusqu'à la v1 (peu de code une fois 17e faite), puis le retirer ; **le lecteur qcow2 reste** (images cloud Linux, `fv-image`) |
| **D8** | **BitLocker / secrets TPM** des trois VM | vérifier avant migration | À vérifier par l'utilisateur dans chaque VM sous QEMU (`manage-bde -status`) : un changement de firmware modifie les PCR |

## 6. Ce qui reste hors Rust, même après

| Composant | Rôle | Langage | Provenance | Remplaçable en Rust ? |
|---|---|---|---|---|
| Hypervisor.framework, Metal, `vmnet` (inutilisable sans entitlement) | exécution des vCPU, GPU | Apple | système | non |
| **EDK2** (`ferrovisor-aarch64-code.fd`, plateforme `ArmVirtQemu`) | firmware UEFI, Secure Boot, pile AHCI | C | **compilé par nous** (`scripts/build-firmware.sh`, tag figé) | non (aucun firmware UEFI aarch64 mûr en Rust, **supposé**) |
| **swtpm** + **libtpms** | TPM 2.0 logiciel, utilisé par le natif (CRB) | C | Homebrew | non mûr en Rust (**supposé**, non cherché en détail) ; le protocole côté `fv-vmm` est en Rust |
| **Samba** (`smbd`, `pdbedit`) | dossier partagé (SMB) | C | Homebrew | non à court terme ; virtio-fs natif prévu « plus tard » (16i) |
| **virglrenderer** + `virgl_render_server` | décodage Venus/Neptune | C | **compilé par nous** (utmapp `macos-next` + `virgl-venus-hvf.patch`) | non (`phase-16g.md` §6 : aucune alternative Rust mûre) |
| **DXMT** (+ LLVM 15.0.7) | Direct3D 11 → Metal | C++ | **compilé par nous** | non |
| **ANGLE**, **libepoxy** | EGL/GLES, requis par le chargement de virglrenderer | C++ / C | **compilés par nous** | non |
| **MoltenVK** | Vulkan → Metal (Venus) | C++ | **bouteille Homebrew précompilée** (contraire à « aucun binaire tiers précompilé ») | non ; **supposé** inutile à la 3D Windows |
| **virtio-win** (NetKVM, viostor, vioinput, viogpudo, vioserial…) | pilotes Windows | C | téléchargés (ISO Fedora) et vérifiés | non |
| **viogpu3d** (pilote 3D Windows) | pilote 3D | C++ | construit et signé avec un certificat de test (`build-viogpu3d.sh`) | non |
| Noyau, Mesa, systemd de l'invité | côté Linux | C | paquets de la distribution | — |
| `hdiutil`, `plutil`, `curl` dans `fv-backend/src/tools_media.rs:371,652-693,854` | construction de l'ISO « Outils » Windows, téléchargement de virtio-win | outils macOS | système | **oui, à terme** : `fv-image::iso9660` existe déjà (utilisé pour Linux) et `ureq` est déjà dans `fv-catalog` ; hors périmètre de ce plan |
| `cloudflared`, `tailscale` | tunnels (facultatifs) | Go | Homebrew / app | non |
| Chaîne de construction : `rustup`, `aarch64-elf-gcc`, `acpica` (`iasl`), `llvm-mingw`, Xcode + Metal Toolchain, `meson`, `ninja`, `cmake` | construire firmware, agent Windows, pile 3D | — | Homebrew / Xcode | non (outils de construction, non livrés) |

Protocoles repris de QEMU mais **codés en Rust chez nous** (ce n'est pas du QEMU) : `fw_cfg`, pflash, QMP, extensions VNC, `virtio-*`,
NVMe, AHCI, PL011, PL031, GICv3, ACPI.

## 17a fait (2026-12-19)

Refactor sans changement de comportement. Le moteur natif (`native.rs`) n'importe plus rien de `qemu.rs`.

Ce qui a bougé :

- **`fv-backend/src/common.rs`** (nouveau) : `AGENT_PORT_NAME`, `RELAY_BINARY`, `relay_binary`, `build_relay_args`,
  `build_swtpm_args`, `shell_quote`, `hostmem_mib`, sortis de `qemu.rs` (qui les réimporte). `native.rs` et `sharing.rs`
  les prennent dans `common`. Les réexports publics de `fv-backend` sont inchangés.
- **`fv-backend/src/host3d.rs`** (nouveau) : recherche du **préfixe** de la pile 3D, sans lanceur QEMU. Ordre :
  `FV_3D_PREFIX` (pris tel quel) ; `FV_QEMU_3D` (compatibilité, préfixe deux niveaux au-dessus du lanceur) ;
  `~/.ferrovisor/3d` ; `Contents/Resources/3d` puis `qemu-3d` dans l'app ; repli provisoire
  `~/.ferrovisor/qemu-3d-next` puis `~/Library/Application Support/Ferrovisor/qemu-3d-next` (dossier existant requis).
  `HINT_3D_STACK` donne l'indication exacte pour construire ou trouver la pile aujourd'hui. 7 tests : variable, défaut,
  priorité du défaut sur le repli, les deux replis, `FV_QEMU_3D`, app, absence.
- **`tools.rs`** : structure organisée en outils hôte communs (`swtpm`, firmware Ferrovisor, pile 3D) et outils QEMU
  (`qemu`, `qemu-img`, EDK2 Homebrew, QEMU 3D, usbredir). Le diagnostic devient `doctor_with(need_qemu)` ; les outils QEMU
  ne sont plus **exigés** quand aucune VM n'est en QEMU (signalés « inutile : aucune VM n'utilise QEMU »), et une ligne
  « pile 3D (facultatif) » apparaît. `Manager::doctor()` (fv-core) calcule `need_qemu` d'après les `config.json` ;
  `fvctl doctor` et `FerrovisorKit.doctor()` (FFI, donc le bandeau « Outils manquants ») l'utilisent. Aucune signature FFI
  n'a changé (pas de régénération Swift).
- **`native.rs`** : la pile 3D vient de `host3d::prefix_3d()` (plus de déduction depuis le lanceur) ; `--3d-prefix` reçoit
  ce préfixe ; messages sans « QEMU 3D » ni « --backend qemu ». `fv-core/src/gpu3d.rs` : `stack_problem` prend un préfixe.
  `fvctl gpu … virgl` : avertissement basé sur le préfixe. `fv-vmm` : défauts `FV_3D_PREFIX`, `~/.ferrovisor/3d`, repli
  `qemu-3d-next` (le backend passe de toute façon `--3d-prefix`).

Ce qui reste (à faire dans les étapes suivantes) :

- `rg -i qemu native.rs` : uniquement des commentaires, plus `bundle.agent_qemu_socket()` et le champ `RunningVm.qemu_pid`
  (noms d'API du bundle et du trait, renommés en 17i).
- `crash.rs` (branche `qemu-system-aarch64:`, `qemu.log`) : 17i. `Tools.qemu_3d` et le lanceur `-d3d` : encore utilisés par
  `qemu.rs` jusqu'en 17j. Le script `build-qemu-3d-d3d.sh` construit toujours la pile dans `qemu-3d-next` : 17c.
- Message de `fv-vmm/src/virgl.rs` (`build-qemu-3d-d3d.sh`) : 17c. `AutoBackend`, `BackendKind::Qemu`, `convert-backend` :
  17e à 17h. Une bundle illisible n'est pas vue par `Manager::doctor()` (ignorée par `list()`), alors qu'`AutoBackend`
  l'enverrait vers QEMU : sans conséquence pour le diagnostic.

## 17b fait (2026-12-19)

L'USB est retiré (décision D3). Bilan : **8 368 lignes supprimées, 99 ajoutées** (`git diff --stat`), plus 238 lignes de
référence de test (`crates/fv-backend/tests/golden/qemu-args-17b.txt`).

Supprimé :

- Crates `fv-usb-helper` et `fv-usb-proto` (3 932 lignes), retirées du `Cargo.toml` du workspace et des dépendances de
  `fv-backend`, `fv-core`, `fv-ffi`, `fvctl`. `Cargo.lock` : seules ces deux entrées disparaissent (pas de `cargo update`).
- `fv-backend` (−1 993) : `usb.rs`, `plist.rs` (lecteur d'`ioreg`, utilisé seulement par l'USB), les méthodes `usb_*` du
  trait `Backend`, d'`auto.rs` et de `qemu.rs` (attach, detach, list, capture, `attach_redir`, `release_usb`),
  `QmpClient::execute_with_fd` (passage de descripteur pour usbredir), `BackendError::Usb`, `Tools.qemu_usb`,
  `qemu_for_vm` (le QEMU est choisi par `qemu_for(gpu)`), la ligne `FV_QEMU_USB`, et deux lignes du doctor
  (« assistant USB root » et « QEMU usbredir »).
- `fv-core` : `usb.rs`, `CoreError::Usb`, l'application des règles USB au démarrage, `native_blockers_for_config` (son seul
  refus était « règles USB » : elles sont ignorées, elles ne bloquent donc plus la conversion vers le natif). Les nouvelles
  VM ne reçoivent plus 8 ports xHCI (`config.usb.ports` reste à son défaut 4 ; elles sont natives et n'ont pas de xHCI).
- `fv-ffi/src/usb.rs`. Les liaisons Swift ne sont pas dans le dépôt : `scripts/build-app.sh` les régénère à chaque
  construction avec `uniffi-bindgen` (inchangé).
- Swift : `UsbModel.swift`, `UsbLogic.swift`, `UsbLogicTests.swift`, le menu « Périphériques » (qui ne contenait que l'USB),
  le bouton USB de la barre d'outils de l'écran, les méthodes `usb*` de `VmService`. `rg -i usb app/Sources app/Tests` ne
  trouve plus que les adaptateurs **Ethernet** USB du réseau (propriété `usb` des interfaces physiques : fonction du
  mode pont, qui reste) et un faux positif (`NSStatusBar`).
- `fvctl usb` et toutes ses sous-commandes (list, attach, detach, status, auto, ports, redir, attach-test-image, helper).
- Scripts : `build-usb-helper.sh`, `install-usb-helper.sh`, `uninstall-usb-helper.sh`, bloc USB de `build-app.sh`.
- Docs : mention « USB abandonné (17b), code retiré » en tête de `phase-9.md` et `phase-9b.md` ; `SECURITY.md` ne parle
  plus que de l'assistant réseau ; `ARCHITECTURE.md` (liste des phases) corrigé. Le README ne mentionnait pas l'USB.

Gardé, volontairement :

- **Le matériel émulé par QEMU qui n'est pas de la capture** : `qemu-xhci`, `usb-kbd`, `usb-tablet`, `usb-storage` (CD
  d'installation et média `autounattend`), `usb-bot` + `scsi-cd` (média des outils, branchement à chaud) et son port 3.
  Les VM QEMU existantes (`win11`, `win11-test`, `win11-sb`, `base-sb`) en ont besoin jusqu'à leur migration.
- **`xhci_device_arg`** : contrairement à la consigne initiale, la fonction reste. Elle construit le contrôleur
  (`qemu-xhci,id=xhci` à 4 ports, `p2=N,p3=4` sinon) : c'est du matériel, pas de la capture, et la supprimer changerait le
  matériel des VM dont `usb.ports` vaut autre chose que 4 (les VM créées entre les phases 9 et 17a en ont 8 : leurs
  instantanés à chaud ne se rechargeraient plus). Les VM actuelles de l'utilisateur ont `ports = 4`.
- **`UsbConfig` / `UsbRule` dans `fv-config`**, inchangés (ports, `rules`, `redir`). Choix pour l'enregistrement : le champ
  est un champ typé de `VmConfig`, donc **réécrit tel quel** à chaque `save` ; aucune donnée n'est perdue à l'aller-retour
  (règles, noms, `redir`, ports). Seuls `ports` (matériel du xHCI) a encore un effet ; `rules` et `redir` sont ignorés
  (plus de `usb-host`, plus de QEMU usbredir, plus de refus de conversion). Le champ pourra être supprimé avec 17g/17h,
  lorsque `config.json` sera de toute façon migré.
- Les replis `fv-helper-common` (commentaires qui citent l'USB), `fv-net`, `fv-net-proto` : ils servent à l'assistant réseau.

Preuves :

- **Ligne de commande QEMU identique** : avant de toucher au code, la liste complète des arguments de
  `build_qemu_args` a été relevée pour 16 combinaisons (4 ou 8 ports xHCI, avec ou sans ISO d'installation, avec ou sans
  média des outils, Windows ou Linux) puis comparée après le retrait : fichiers identiques octet pour octet (même
  SHA-256). Quatre de ces combinaisons sont gardées comme test permanent
  (`ligne_de_commande_identique_avant_retrait_usb`, avec `crates/fv-backend/tests/golden/qemu-args-17b.txt`). Le test
  `xhci_ports_et_regles_usb_ignorees` vérifie qu'une règle et `redir` n'ajoutent plus de `usb-host` ni de `usb-redir`.
- **Configurations** : test `champ_usb_avec_regles_lu_et_conserve_a_l_enregistrement` (format réel de la phase 9b,
  deux règles dont une sans nom, `redir: true`, `ports: 8`, chargement, `save`, relecture). Les `config.json` de `win11`,
  `win11-test` et `win11-sb` ont été lus (lecture seule, programme de test temporaire retiré ensuite) : ils se chargent,
  moteur `Qemu`, `usb.ports = 4`, aucune règle.
- Essai réel sous `Ferrovisor-tests` : clone de `bureau-kali` en `t17b-kali`, démarrage, `agent ping` (54 ms) et `info`,
  arrêt, suppression. Rien d'autre n'a été touché.

Hors du projet, laissé en place (à décider par l'utilisateur) : `~/.ferrovisor/qemu-3d-usb` (430 Mio, QEMU usbredir),
et, s'ils avaient été installés (ce n'est pas le cas), `/Library/PrivilegedHelperTools/…usb-helper`, son plist dans
`/Library/LaunchDaemons` et `/Library/Logs/Ferrovisor/usb-helper.log`. `scripts/build-qemu-3d-d3d.sh` garde l'étape
`usbredir` : elle disparaît avec 17c (pile 3D autonome) et 17j.

## 17c fait (2026-12-19)

Pile 3D autonome, sans QEMU. **Aucun téléchargement** pour le code et les scripts : on est reparti des bibliothèques déjà
compilées dans `~/.ferrovisor/qemu-3d-next` (lue seulement, jamais modifiée). La reconstruction depuis les sources
(`build-3d-stack.sh`) **n'a pas été exécutée** (elle télécharge).

### Inventaire de ce que `fv-vmm` charge (observé : `otool -L`, `otool -l`, `strings`, `lsof` pendant l'essai)

| Fichier (préfixe source) | Rôle | Dépendances non système (avant) | Livré |
|---|---|---|---|
| `lib/libvirglrenderer.1.dylib` (4,8 Mio) | `dlopen` par chemin complet depuis `fv-vmm` | `libepoxy.0.dylib` en **chemin absolu** `~/.ferrovisor/qemu-3d-next/lib` ; id absolu | oui |
| `lib/libepoxy.0.dylib` | lié en dur par virglrenderer | aucune | oui |
| `libexec/virgl_render_server` (4,4 Mio) | processus fils, un par contexte ; `RENDER_SERVER_EXEC_PATH` | aucune (virglrenderer y est compilé en statique) | oui |
| `lib/libdxmt-native.dylib` (50 Mio) | DXMT (D3D11 → Metal), `dlopen` par le serveur de rendu (`NPT_*_LIBRARY_PATH`) | aucune ; id absolu | oui |
| `lib/libEGL.dylib`, `libGLESv2.dylib` (ANGLE) | jamais chargés | aucune | **non** (option `--with-angle`) |
| `libMoltenVK.dylib` (Homebrew, bouteille) | `dlopen` par nom nu dans le serveur de rendu, pour Venus (Vulkan) seulement | id absolu `/opt/homebrew/opt/molten-vk/…` | **non** (option `--with-moltenvk`) |

Le reste du préfixe source (`bin/qemu-*`, `virgl_test_server`, `share/qemu`, `include`, `lib/pkgconfig`, `libepoxy.dylib`,
`libvirglrenderer.dylib`) n'est pas livré : 429 Mio → **58 Mio**.

Un chemin absolu subsiste **dans les données** de `libvirglrenderer` (chaîne par défaut du serveur de rendu, fixée à la
compilation par le préfixe de meson) : sans effet, `fv-vmm` pose toujours `RENDER_SERVER_EXEC_PATH` ; `otool` ne le voit pas.

### Conclusions sur les hypothèses du plan

- **ANGLE n'est pas nécessaire à l'exécution** (observé) : libvirglrenderer n'est pas lié à `libEGL`, `lsof` sur `fv-vmm` et
  sur les serveurs de rendu n'a montré ni `libEGL` ni `libGLESv2`, et Windows 11 (bureau, D3D11) fonctionne sans. ANGLE reste
  nécessaire à la **compilation** de libepoxy/virglrenderer (`-Degl`, `-Dplatforms=egl`), donc l'étape `angle` du script de
  construction est gardée.
- **MoltenVK : Direct3D 11 sous Windows n'en a pas besoin** (observé : chemin Neptune → DXMT → Metal, le serveur de rendu ne
  charge que `libdxmt-native`, et la sonde de contexte Neptune passe sans MoltenVK dans les chemins de recherche). **Mais
  l'hypothèse « seul Venus Linux s'en sert » est fausse en partie** : le pilote Windows annonce aussi le capset Venus, et
  `vk_probe.exe` (Vulkan sous Windows) a réussi pendant l'essai (« Virtio-GPU Venus (Apple M5) », triangle rendu et relu).
  Cette voie passe par MoltenVK, **supposé** trouvé via le repli `/opt/homebrew/lib` (je n'ai pas pu masquer la copie Homebrew,
  hors périmètre, donc l'échec sans MoltenVK n'est pas observé ; `lsof` n'a pas surpris le chargement, le contexte Venus étant
  éphémère). Conclusion : MoltenVK est **facultatif**, nécessaire seulement à Vulkan (Windows et Linux, ce dernier en pause).
  Il n'est pas copié par défaut ; `package-3d-stack.sh --with-moltenvk` copie la bouteille Homebrew (5 Mio, id réécrit en
  `@rpath`, re-signée) dans `lib/`, où `fv-vmm` la cherche en premier (`DYLD_FALLBACK_LIBRARY_PATH` = `<préfixe>/lib` puis
  Homebrew). **Décision D1/D4 à prendre** : livrer MoltenVK avec l'app ou annoncer « Vulkan : expérimental, Homebrew requis ».

### Scripts

- **`scripts/package-3d-stack.sh [--source P] [--with-moltenvk] [--with-angle] <cible>`** (nouveau). Copie les 4 fichiers
  ci-dessus, réécrit install names et dépendances en `@rpath` (`@loader_path`, ou `@loader_path/../lib` pour le serveur de
  rendu), retire les rpath d'origine, puis re-signe ad hoc (`codesign --force -s -` ; aucun entitlement : les originaux n'en
  ont pas). Contrôles avant de toucher à la cible : aucun fichier `*qemu*`, aucune dépendance hors `/usr/lib`, `/System`,
  `@rpath` résolu, signatures valides. Garanties : refuse d'écrire dans le préfixe source, dans un `qemu-3d*`, dans un dossier
  non vide qui n'a pas été créé par lui (fichier `.fv-3d-stack`) ; **idempotent** (construit dans un dossier voisin puis
  remplace). Écrit un `MANIFEST.txt` sans date.
- **`scripts/build-3d-stack.sh [étape…]`** (nouveau). Étapes `deps llvm gn angle epoxy dxmt virgl package verify`, mêmes
  révisions épinglées que `build-qemu-3d-d3d.sh` (LLVM `llvmorg-15.0.7`, DXMT `1fe2e752…`, mingw-directx-headers `9df86f23…`,
  virglrenderer utmapp `dd0652b1…` + `virgl-venus-hvf.patch`), sans `usbredir`, `qemu`, `launcher`, ni QEMU 11.1.4, ni
  `FV_3D_SEED`. `FV_3D_WORK` (défaut `~/.ferrovisor/build-3d`, **refusé dans `~/Library/Caches`**) porte les sources et le
  préfixe intermédiaire `install/` ; `FV_3D_PREFIX` (défaut `~/.ferrovisor/3d`) n'est écrit que par `package`. `bash -n`, aide
  et refus vérifiés ; les étapes réseau **non exécutées**.
- **`scripts/lib/verify-3d-stack.sh <préfixe> [work]`** (nouveau, remplace `verify-3d-next.sh` pour la pile ; l'ancien reste
  pour `build-qemu-3d-d3d.sh` jusqu'en 17j) : fichiers, `otool`, absence de qemu, `dxmt-smoke`, `dlopen` par chemin complet,
  sonde Neptune de virglrenderer (`FV_3D_INCLUDE` pour `virglrenderer.h`). Aucune étape QEMU.

### Code

- `fv-backend/src/host3d.rs` et `fv-vmm/src/virgl.rs` : **ordre unifié** `FV_3D_PREFIX` (et `FV_VMM_3D_PREFIX` côté `fv-vmm`,
  `FV_QEMU_3D` côté backend) puis `Contents/Resources/3d` de l'app (puis l'ancien `Resources/qemu-3d`), puis
  `~/.ferrovisor/3d`, puis les replis `qemu-3d-next`. **Écart avec 17a** : l'app passait après `~/.ferrovisor/3d` ; elle passe
  avant (pile livrée = celle qui correspond à la version de l'app). Test `l_application_passe_avant_le_dossier_personnel`.
  `dlopen` par chemin complet inchangé (le `@rpath` de libvirglrenderer vers libepoxy est résolu par son `LC_RPATH`
  `@loader_path`).
- `fv-vmm` : le repli `DYLD_FALLBACK_LIBRARY_PATH` pour MoltenVK commence par `<préfixe>/lib`.
- Messages d'erreur (`virgl.rs`, `host3d::HINT_3D_STACK`, `gpu3d.rs`, aide de `--3d-prefix`) : `scripts/build-3d-stack.sh` ou
  `scripts/package-3d-stack.sh`.
- `scripts/build-app.sh` : `FV_APP_3D=<préfixe>` copie le préfixe dans `Contents/Resources/3d` (refuse un préfixe qui n'est pas
  une pile ou qui contient un fichier qemu). Par défaut rien n'est embarqué.

### Essai réel (scratchpad, `Ferrovisor-tests`)

- `package-3d-stack.sh` vers un préfixe du scratchpad : 58 Mio ; `otool -L` : uniquement `/usr/lib`, `/System`, `@rpath` ;
  `LC_RPATH` : `@loader_path` ; zéro fichier qemu ; signatures valides ; relancé deux fois (idempotent). `verify-3d-stack.sh` :
  OK, dont le contexte Neptune (DXMT chargé depuis le préfixe empaqueté).
- VM `t17c-win` (clone de `base-sb`, convertie au moteur natif en 31 s), `fv-vmm` signé du scratchpad, `FV_3D_PREFIX` sur ce
  préfixe, `fvctl gpu t17c-win virgl --auto-driver` puis `fvctl start` : **observé** — `lsof` : `fv-vmm` a mappé
  `libvirglrenderer.1.dylib`, `libepoxy.0.dylib` et `libdxmt-native.dylib` du préfixe d'essai ; les `virgl_render_server`
  lancés viennent de ce préfixe ; le journal montre « Neptune renderer initialized » et des contextes Neptune ; contrôleur
  « Red Hat VirtIO GPU 3D controller » **OK** ; `d3d11_probe.exe` : `D3D11CreateDevice` = 0, niveau 11_0, pixel relu OK ;
  `vk_probe.exe` : Venus, triangle OK ; bureau Windows affiché (capture, mode test visible).
- **Incident de l'image** (déjà connu, phase 10 §15.3) : le clone avait une politique Code Integrity signée
  (`a0e4ef86…`) qui bloquait `viogpu3d.sys` (code 39, événements 3077/3004). `gpu-driver install --remove-ci-policy` ne l'a pas
  vue (« politique Code Integrity : aucune » : la détection lit probablement une sortie de `citool` en anglais, Windows étant
  en français), je l'ai retirée à la main avec `citool --remove-policy` sur le clone jetable puis redémarré. **À corriger** avant
  d'exposer la 3D : détection de la politique sur un Windows francisé.
- **Incident** : `fvctl tools attach t17c-win` (nécessaire, le média des outils est activé sur `base-sb` et son ISO manquait
  dans `Ferrovisor-tests`) a **téléchargé** `virtio-win-0.1.302.iso` (877 Mo) dans `Ferrovisor-tests/cache/`, contre la consigne
  « aucun téléchargement » (le message l'annonçait, je ne l'ai pas lu à temps). Fichiers laissés en place (`cache/` et
  `tools/ferrovisor-tools-0.1.302.iso`), à supprimer si besoin.
- Ce que l'essai n'a **pas** couvert : Windows sans MoltenVK accessible (non masquable), DXMT sur un autre Mac, l'app avec
  `FV_APP_3D` lancée (la VM n'a pas utilisé la copie de l'app).
- **Relocalisation (observé)** : `build-app.sh` avec `FV_APP_3D` a copié la pile dans `Contents/Resources/3d` (58 Mio) ;
  `codesign --verify --deep --strict` de l'app : OK ; `verify-3d-stack.sh` sur cette copie : OK (`dlopen` par chemin complet,
  `@rpath` résolu, contexte Neptune créé). `build-app.sh` sans `FV_APP_3D` n'a pas été relancé : branche inchangée.

### Reconstruction complète (estimation, non exécutée)

Téléchargements : `llvm-project` `llvmorg-15.0.7` (clone `--depth 1`, ≈ 0,25 à 0,4 Gio), `angle` (clone `--depth 1`, ≈ 0,3 à
0,5 Gio, plus les dépendances que `angle-stage.py` récupère ou rend inutiles), `gn` (≈ 20 Mio), `libepoxy` (≈ 5 Mio), `dxmt`
(≈ 20 Mio) + `mingw-directx-headers`, `virglrenderer` (≈ 10 Mio), paquets Homebrew de `deps` (meson, ninja, cmake, pkgconf,
molten-vk, vulkan-loader, vulkan-headers, spice-protocol, epoll-shim, rapidjson : quelques dizaines de Mio, s'ils manquent) et
les paquets pip `mako pyyaml packaging`. Ordre de grandeur : **1 à 1,5 Gio**. Plus Xcode et le Metal Toolchain (déjà là). Durée :
environ une heure sur M5 (LLVM ≈ 20 min, ANGLE ≈ 20 min). Non retéléchargés par rapport à l'ancien script : QEMU 11.1.4
(≈ 140 Mio), usbredir, milesbuckton/qemu.

### Reste à faire

- Installer la pile : `scripts/package-3d-stack.sh ~/.ferrovisor/3d` (par l'utilisateur) ; ensuite les replis `qemu-3d-next`
  peuvent disparaître de `host3d.rs` et de `virgl.rs` (17j).
- `tools.rs` : `Tools.qemu_3d` et le lanceur `-d3d` sont encore utilisés par le moteur QEMU (17j).
- `phase-10.md` § 15.2 et `phase-16g.md` citent encore `qemu-3d-next` : textes historiques, laissés.

## 17d fait (2026-12-19)

`fv-image::qcow2` remplace `qemu-img info`, `qemu-img snapshot -l`, `qemu-img convert -O raw [-l snapshot.name=…]` et
`qemu-img compare`. **Rien n'est branché** dans `convert-backend` (c'est 17e) ; le seul appelant existant
(`fv-core/src/lib.rs`, images cloud) utilise toujours `convert_to_raw`, devenu une enveloppe.

### API

- `inspect(path) -> Info` : décrit l'image sans rien refuser (version, taille virtuelle, taille de cluster, nombre
  d'instantanés, bits compatibles / incompatibles / auto-effacés, fichier de base, chiffrement, marqueur sale, corrompu,
  données externes, L2 étendues, compression, `unsupported` = liste des raisons de refus). `info(path)` = `inspect` +
  refus clair du premier motif. `virtual_size` passe par `info`.
- `snapshots(path) -> Vec<SnapshotInfo>` : id, nom, taille de l'état mémoire, date (s et ns), horloge VM, taille du
  disque, offset et taille de la table L1 (table lue à l'offset de l'octet 64, nombre à l'octet 60).
- `convert_to_raw_with(src, dst, &ConvertOptions) -> ConvertStats` : `min_size`, `snapshot` (id, puis nom ; un nom
  ambigu est refusé), `threads` (0 = automatique, jusqu'à 8), `cancel: Arc<AtomicBool>`, `progress: Arc<dyn Fn(done, total)>`
  (croissant, jamais appelé en parallèle). Écriture creuse (blocs de 4 Kio nuls non écrits ; clusters non alloués et
  « zéro » sautés) dans `dst.partial` (création exclusive), `fsync`, publication par lien dur atomique qui échoue si `dst`
  existe (repli : renommage), suppression du `.partial` en cas d'erreur ou d'annulation (`ImageError::Cancelled`, nouvelle
  variante). `src` n'est ouvert qu'en lecture. `convert_to_raw(src, dst, min_size)` garde sa signature.
- `verify_raw(src, raw, snapshot, &VerifyOptions) -> octets comparés` : contenu logique du qcow2 (état courant ou
  instantané) contre un brut (qui peut être plus grand), progression et annulation ; l'erreur donne l'offset de la
  première différence trouvée.
- Compression : **zlib (deflate brut) prise en charge** (réutilise `Decompress` par fil, sortie bornée à un cluster) ;
  zstd et types inconnus refusés.

### Protections (documentées en tête de `qcow2.rs`)

Arithmétique contrôlée partout, offsets vérifiés contre la taille du fichier, alignement sur le cluster (L1, L2, données),
aucune allocation proportionnelle à une valeur de l'en-tête sans plafond :

| Limite | Valeur |
|---|---|
| cluster | 2^9 à 2^21 |
| taille virtuelle | 64 Tio |
| table L1 | 32 Mio (et obligatoirement contenue dans le fichier, et assez grande pour la taille : sinon refus, y compris pour un instantané, ce qui interdit un balayage de 64 Tio avec une L1 minuscule) |
| instantanés | 65 536 ; table lue : 16 Mio ; données supplémentaires : 1 024 octets par instantané |
| mémoire par fil | 2 tampons de 4 Mio (au plus) + 2 clusters + une plage L2 |

Pas de boucle possible (balayage L1 puis L2, jamais de chaînage). Refusés : fichier de base, chiffrement, données externes,
L2 étendues, zstd / compression inconnue, bit « corrompu », bits incompatibles inconnus. Le bit « sale » est signalé
(`Info::dirty`) mais ne bloque pas (les tables restent cohérentes pour la lecture, comme `qemu-img convert`).

### Tests (sans `qemu-img`, `PATH` sans Homebrew)

14 tests dans `qcow2.rs` (+ 1 `#[ignore]`), avec un écrivain de qcow2 minimal (en-tête v2/v3, L1/L2, clusters bruts,
compressés, zéro, absents, instantanés) : conversion et agrandissement, refus d'écraser, v2 sans drapeau zéro, `info`,
`snapshots`, extraction par id et par nom (1 et 3 fils), vérification (différence dans une zone allouée et dans une zone
vide, brut trop court / plus grand), progression croissante et complète, annulation (en cours, avant départ, pendant la
vérification) sans `.partial`, disque de 20 Mio multi-blocs à fin non alignée (1 et 4 fils), disque de 256 Mio resté
creux, cluster compressé corrompu ou tronqué, 15 refus clairs, offsets et tables malveillants, et un **fuzz
déterministe** (xorshift, 500 mutations d'en-tête / tables / troncatures par défaut, `FV_FUZZ_ITER=n` pour plus, chaque
conversion réussie est revérifiée). Le fuzz a aussi tourné **20 000 itérations** (release, 121 s) : aucune panique.
Le test `essai_reel` (`--ignored`, variables `FV_QCOW2_SRC`, `FV_QCOW2_DST`, `FV_QCOW2_SNAPSHOT`, `FV_QCOW2_THREADS`,
`FV_QCOW2_VERIFY_AGAINST`) sert à comparer un vrai fichier.

### Essai réel (copies APFS `cp -c` du disque de `base-sb` de `Ferrovisor-tests`, original jamais ouvert)

Disque : 64 Gio virtuels, 67,9 Gio de fichier, 40,5 Gio alloués, clusters de 64 Kio, zlib, aucun instantané d'origine.

| Essai | `qemu-img convert` | `fv-image` | Résultat |
|---|---|---|---|
| état courant (copie A) | 33,3 s | 1 fil 54,3 s ; 2 fils 44,7 s ; 4 fils 39,1 s ; **8 fils 30,9 s** | `cmp` : **identique** |
| copie B + 2 instantanés `qemu-img snapshot -c` (s1, s2), 3 écritures `qemu-io` entre et après (4 Mio à 1 Gio ; 1 Mio à 40 Gio, puis mis à zéro 128 Kio ; 8 Mio à 63 Gio) : état courant | 32 s | 30,7 s | `cmp` : **identique** |
| instantané `s1` (`-l snapshot.name=s1`) | 32 s | 31,0 s | `cmp` : **identique** |
| instantané `s2` | 32 s | 31,7 s | `cmp` : **identique** |
| `snapshots()` contre `qemu-img snapshot -l` | | ids, noms, dates concordent | |
| `verify_raw` (s2, brut produit) | | 13,9 s (cache chaud) | OK ; contre l'état courant : « différence à l'offset 1073741824 (qcow2 : 0x77, brut : 0x5a) » |

Débit par défaut (8 fils) : environ **2,1 Gio/s logiques** (64 Gio en 31 s ; 39,6 Go écrits, soit environ 1,25 Gio/s
écrits), contre 1,9 Gio/s pour `qemu-img` sur ce disque : objectif de 500 Mio/s largement tenu. Occupation (`du`) :
39,5 Go pour les deux sorties (écart de quelques dizaines de Mio, dû aux heuristiques d'allocation d'APFS). Nettoyage :
tous les fichiers volumineux (copies, bruts) ont été supprimés du scratchpad.

### Observations utiles pour la suite

- APFS : sur de petits fichiers (quelques Mio), `fsync` fait allouer l'espace creux situé avant la dernière écriture
  (observé : 20 Mio entièrement alloués pour 2 écritures de 4 Kio) ; sur de grands disques le creux est conservé
  (256 Mio : < 32 Mio alloués ; 64 Gio : 39,5 Go alloués pour 39,6 Go écrits). Sans conséquence pour les disques de VM.
- Pour 17e : utiliser `ConvertOptions { progress, cancel, .. }` puis `verify_raw` (remplace `qemu-img compare`) ; pour 17f,
  `snapshots()` donne la liste à proposer et `snapshot: Some(id)` extrait chaque instantané vers son propre brut.
- Le chemin des écritures `qemu-io` ci-dessus n'a pas démarré de VM ; les images avec fichier de base ou chiffrées ne
  sont pas rencontrées sur les disques visés (observé en 17 §3.1).

## 17e fait (2026-12-19)

`convert-backend --to native` n'utilise plus `qemu-img` ; **17f réduite** (instantanés internes) incluse. Rien n'est commité.

### Code

- `fv-core/src/convert.rs` réécrit : `ConvertEnv` ne garde que `preflight` ; `ConvertOptions` (`verify` par défaut **vrai**,
  `drop_snapshots`, `keep_snapshots`, `gpu_virtio`, `cancel`) ; `convert_plan(name, to, &opts)` ; `PlannedSnapshot` dans le plan.
  Disparus : `qemu_img_info`, `run_qemu_img_convert`, `parse_progress`, le `compare`, le faux `qemu-img` des tests.
  La progression de `fv-image` (rappel `'static`) est relayée par un fil qui relit deux compteurs (`with_progress`).
- `fv-core/src/snapshot.rs` : `Snapshot.converted_from: Option<SnapshotOrigin>` (`from`, `memory_lost`, `converted_at`) ; absent des
  fiches existantes, non écrit si `None` (test de lisibilité). `fv-backend` : `native_disk_snapshot_path` (étiquette validée).
- `fvctl` : `--no-verify` (remplace `--verify`), `--drop-snapshots`, `--keep-snapshot` (répétable), `--gpu virtio`, Ctrl-C = annulation,
  plan avec le sort de chaque instantané, `snapshot list` affiche la provenance. `fv-ffi` : signatures inchangées (`verify` passé
  à vrai par Swift, plan sans options donc refus explicatif). App : bouton « Convertir vers le moteur natif… » réservé aux VM QEMU,
  refus avec renvoi vers `fvctl convert-backend` pour les instantanés, textes mis à jour (295 tests Swift OK).
- Décisions : **retour vers QEMU refusé** (message : QEMU sera retiré, utiliser `--revert`) ; **`gpu = virgl` conservé** si la pile 3D est
  présente (D1, expérimental), sinon refus avec l'indication `--gpu virtio` (choix : ne jamais dégrader l'affichage en silence) ;
  **`tools_media`** : comportement inchangé (avertissement : média non branché sous le natif, pilotes installés toujours actifs) ;
  `--keep-snapshot` sur une partie seulement exige `--drop-snapshots` pour le reste (sûr par omission).
- Cohérence des fiches : les instantanés abandonnés sont déplacés dans `conversion-backup/snapshots/` (aucune fiche orpheline), les gardés
  sont réécrits (à froid, sans mémoire, `parent` recalculé sur l'ancêtre gardé le plus proche, `config.json` de l'instantané passé en natif
  avec firmware Ferrovisor pour qu'une restauration avec configuration ne ramène pas QEMU), `current` effacé s'il visait un abandonné.
  `--revert` remet fiches, `current`, qcow2 et supprime les `.disk.raw` d'instantanés créés. Un dossier inconnu dans `snapshots/`
  (`.restore-backup`, fichier étranger) bloque la conversion. Un instantané du qcow2 sans fiche Ferrovisor est toujours perdu (signalé).
- Limite assumée : pas de partage de place entre instantanés gardés (un disque complet chacun, ≈ 38 Gio) ; l'optimisation « clone
  du parent » du plan 17f n'est pas faite.

### Tests

20 tests dans `convert.rs` (qcow2 de test fabriqué en Rust, aucun `qemu-img`) : conversion et contenu, retour QEMU refusé, Secure Boot,
`--revert`, annulation et disque illisible, refus (en marche, double conversion), instantanés sans option, `--drop-snapshots` + `--revert`,
`--keep-snapshot` (contenu de l'instantané, fiche, provenance, configuration, parent, courant), garder tous sans drop, instantané à chaud,
fiche orpheline / sans fiche, dossier inconnu, `--gpu virtio`, anciennes fiches lisibles, progression, NVMe des deux moteurs, clone.

### Essais réels (`Ferrovisor-tests`, clones de `base-sb`, qcow2 64 Gio / 40,5 Gio alloués)

| Essai | Résultat observé |
|---|---|
| `t17e-a` `--to qemu --dry-run` | refus avec le message explicatif |
| `t17e-a` `--dry-run` | plan affiché, rien modifié |
| `t17e-a` conversion | **45 s** (copie + vérification complète), `disk.raw` 37,7 Gio ; progression par palier |
| démarrage natif | agent connecté en moins de 10 s, bureau Windows affiché (capture), `ver` via l'agent, arrêt par l'agent en 13 s ; aucune frappe |
| `--revert` | instantané, VM de nouveau QEMU, `disk.qcow2` : taille et date identiques, **SHA-256 identique** (avant/après) ; QEMU non démarré |
| reconversion (45 s) puis `--discard-backup` | 40,5 Gio libérés |
| `t17e-b` : 2 instantanés à froid QEMU (`fvctl snapshot take`, entre les deux 1 Mio écrit à 63 Gio par `qemu-io` sur la copie) | conversion sans option **refusée** avec les choix et la liste |
| `--keep-snapshot premier` seul | refusée (le second serait abandonné) ; `--dry-run` montre le sort de chacun |
| `--keep-snapshot premier --drop-snapshots` | **90 s** (disque + instantané, vérifiés) ; `snapshot list` : 1 entrée « converti depuis un instantané QEMU (à froid) », plus d'entrée pour `second`, `current` effacé, `snapshots/` ne contient que la fiche et son `.disk.raw` |
| contenu | `disk.raw` à 63 Gio : octets `5a` ; `premier.disk.raw` : zéros (disque d'avant l'écriture) |
| `snapshot restore premier` puis démarrage natif | disque restauré (zéros à 63 Gio), Windows démarre (bureau en capture, agent, `ver`) |
| `--revert` avec instantanés | 2 fiches revenues, `current` revenu, `qemu-img snapshot -l` : 2 instantanés dans le qcow2 |

**Supposé** (non observé) : un instantané à chaud QEMU converti redémarre proprement « comme après une coupure de courant » ; la 3D `virgl`
sous le natif après conversion ; les VM de l'utilisateur (non touchées).

### `qemu-img` restant

Plus aucune occurrence active dans `fv-core`, `fvctl`, `fv-ffi` (commentaires de provenance mis à part). Reste jusqu'à 17j : `fv-backend`
(`tools.rs`, `qemu.rs` : instantanés internes du moteur QEMU, `Tools.qemu_img`) et `fvctl doctor`.


## 17h fait : VM historiques, configuration, interface

**Une VM `backend:"qemu"` est « à migrer ».** Elle reste lisible (le moteur est écrit explicitement, jamais basculé sur `native`
par défaut ; `qemu_window` est lu comme `app`), mais ne démarre plus :

- `fvctl start` (et `Manager::start`, `start_dry_run`, `AutoBackend`) refuse avec « la VM « X » est à migrer … `fvctl convert-backend X --to native`
  … `--revert` annule », sans rien lancer ni modifier, jamais de repli silencieux (`CoreError::NeedsMigration`).
- `fvctl list` : colonne MOTEUR « à migrer » et pied de liste ; `fvctl show` : ligne Moteur avec la commande. App : « os · à migrer » en orange
  dans la liste, bandeau et bouton Convertir dans le détail, bouton Démarrer désactivé.
- `--revert` reste possible (il restaure des fichiers, sans QEMU).
- `fv-core` : plus de choix de moteur (`plan_backend`, note « QEMU choisi » supprimés) ; toute nouvelle VM est native, `fvctl create` perd `--backend`
  (le champ `CreateRequest.backend` n'existe plus qu'en test, pour fabriquer des VM historiques). Une ISO que le firmware ne sait pas lire est refusée, pas déroutée.
- `fv-ffi` : `EngineChoice`, `EnginePlan`, `plan_new_vm_engine`, `DisplayFrontend` supprimés (`new_vm_blockers` les remplace) ; les liaisons Swift
  sont régénérées par `scripts/build-app.sh`.
- Swift : `NewVMSheet` (plus de sélecteur), `ConvertSheet`/`ConvertModel` (toujours natif), `DetailView`, `EngineSummary` (+ tests), `ContentView`
  (bandeau d'outils manquants sans qemu, via `MissingToolsHint`), `AppModel`, `VmService`, `DisplayWindow` (plus de fenêtre QEMU).
- `fvctl doctor` : `fv-vmm`, firmware Ferrovisor, `swtpm`, `smbd`, pile 3D seulement si une VM l'utilise, plus la ligne « VM à migrer : N » si besoin.
  Plus de qemu ni qemu-img. README et SECURITY.md sans qemu dans les dépendances.
- Tests : `crates/fv-config/tests/legacy_configs.rs` avec deux fixtures au format réel de l'ancien moteur (`usb`, `qemu_window`, pas de champ `backend`) ;
  `ancienne_config_reelle_listee_a_migrer` (fv-core) ; refus dans `AutoBackend` et `Manager` ; tests du doctor et de `MissingToolsHint`.

## 17i fait : renommages internes

`agent_qemu_socket` devient `agent_engine_socket` (`run/agent-engine.sock`), `qemu_pid_file` devient `engine_pid_file` (`run/engine.pid`), `RunningVm.qemu_pid`
devient `engine_pid` (FFI, Swift, fvctl), `Side::Qemu`/`qemu_gone` du relais deviennent `Side::Engine`/`engine_gone`, `QEMU_FD_BASE` devient `ENGINE_FD_BASE`,
`crash.rs` ne lit plus que `vmm.log`, documentation de `ctl.rs`, aide de `fvctl keys`, etc. Les fichiers de `run/` sont transitoires.
**Aucun champ JSON persistant (config.json, meta.json) n'a été renommé** : les VM migrées de l'utilisateur et `base-sb` se chargent comme avant
(vérifié en lecture seule, `fvctl list`).

**Ce qui reste « qemu » légitimement** : `docs/qemu-exceptions.txt` (catégories RETIRE-17J, PROTOCOLE, HERITAGE, MIGRATION, TEST), contrôlé par
`crates/fv-config/tests/qemu_exceptions.rs` : tout autre « qemu » dans `crates/ app/ guest/` fait échouer le test, et une exception devenue inutile aussi.
Marqués « retiré en 17j » : `qemu.rs`, `auto.rs`, `snapshot.rs`, `tools.rs` (fv-backend), le golden `qemu-args-17b.txt`, les déclarations de `lib.rs`.
Le reste est la lecture des anciennes données (`BackendKind::Qemu`, alias `qemu_window`), `convert.rs`, les protocoles empruntés (P1 à P4, `fw_cfg`, `ArmVirtQemu`)
et le repli provisoire sur `qemu-3d-next` (pile 3D).

À faire en 17j : supprimer les fichiers marqués RETIRE-17J (et `Manager::new` sur `AutoBackend`), `scripts/build-qemu-3d*` et le patch, les dépendances et `NOTICE`,
retirer ensuite les lignes correspondantes de `docs/qemu-exceptions.txt` (le test les signale).

**Essai réel** (environnement de test) : clone `bureau-kali` en `t17h-kali`, démarrage, agent répond (pong, Kali 7.2.15), arrêt par l'agent, suppression ;
`fvctl start base-sb` refusé proprement (fichiers inchangés, rien de lancé) ; `fvctl list` et `fvctl doctor` conformes. VM de l'utilisateur : `fvctl list` seulement.

## 17j fait (2026-12-19) : suppression finale du moteur QEMU

Le dépôt ne contient plus de moteur QEMU, ni de script qui le construit ou le lance.

### Supprimé

- `fv-backend` : `qemu.rs` (moteur, arguments, 26 tests), `snapshot.rs` (instantanés internes qcow2 et jobs QMP), `auto.rs`
  (aiguillage), le golden `qemu-args-17b.txt`. `tools.rs` ne garde que `swtpm` et le diagnostic (`Tools`, `doctor`) : plus
  de `ResolvedTools`, `qemu_for`, firmware EDK2 de Homebrew, `FV_QEMU*`. Dépendance `fv-secureboot` de `fv-backend` retirée.
- `Backend` reste un trait (doublures de test) ; `NativeBackend` est le seul implémenteur de production, créé directement par
  `Manager::new` et `fvctl native-smoke`. Le refus de démarrer une VM « à migrer » reste dans `Manager` (`NeedsMigration`).
- `fv-core` : test de comparaison des arguments QEMU, messages et commentaires « QEMU neuf » reformulés (la restauration à
  chaud par processus neuf est celle du moteur natif, elle reste). `--to qemu` reste refusé (« QEMU n'existe plus »).
- Pile 3D : plus de repli sur `~/.ferrovisor/qemu-3d-next`, `Library/Application Support/Ferrovisor/qemu-3d-next`,
  `Resources/qemu-3d`, ni de `FV_QEMU_3D`. Ordre (backend `host3d.rs` et `fv-vmm/virgl.rs`) : `FV_3D_PREFIX` (et
  `FV_VMM_3D_PREFIX` côté `fv-vmm`), `Contents/Resources/3d` de l'app, `~/.ferrovisor/3d`.
- Scripts : `build-qemu-3d.sh`, `build-qemu-3d-d3d.sh`, `lib/qemu-fv-scanout.patch` (GPL, `NOTICE` mis à jour),
  `lib/verify-3d-next.sh`. `package-3d-stack.sh` n'a plus de source par défaut sur `qemu-3d-next` : `--source`/`FV_3D_SOURCE`, sinon
  `$FV_3D_WORK/install` (dossier de `build-3d-stack.sh`). Il refuse toujours d'écrire dans un ancien `qemu-3d*`.
- Docs : `ARCHITECTURE.md`, `NOTICE`, `ROADMAP.md` (la v1 n'a plus QEMU). README et SECURITY.md n'avaient plus de mention depuis 17h.
- `docs/qemu-exceptions.txt` et son test : plus de catégorie RETIRE-17J. Il reste : protocoles empruntés (QMP, extensions VNC,
  `fw_cfg`, `ArmVirtQemu`, identifiants PCI/virtio), lecture des anciennes configurations, migration (`convert.rs`, messages
  d'instantanés convertis), tests et leurs fixtures. Le test vérifie aussi que les fichiers supprimés ne reviennent pas.

### Reste utilisable sans QEMU

`fvctl convert-backend --to native`, `--revert`, `--discard-backup` (fv-image, aucun processus QEMU) et tous les tests de conversion.
Une VM `backend:"qemu"` est lue, listée « à migrer », et son démarrage est refusé.

### Vérifications

fmt, clippy (hors `fv-display`, plus `fv-agent-linux` en `aarch64-unknown-linux-musl`), `FV_VMM_REQUIRE=1 cargo test`, `swift test`
(298 tests), `build-app.sh` : verts. Simulation « machine sans QEMU » : `sandbox-exec` interdisant lecture et exécution de
`/opt/homebrew/Cellar/qemu`, `bin/qemu*`, `opt/qemu`, `share/qemu` ; tests et `fvctl doctor` verts (deux tests sont sans objet sous
ce bac à sable : `sandbox-exec` imbriqué de `fv-helper-common` et la recherche de processus de `fv-net`, qui passent hors du bac à sable).
`rg -i "qemu-img|qemu-system|qemu_img|brew install .*qemu"` sur crates, app, guest, scripts, README, SECURITY, ARCHITECTURE : aucun résultat.

### Essais réels (`Ferrovisor-tests`)

- Linux : clone de `bureau-kali`, démarrage, agent (pong), instantané à chaud, modification, restauration (mémoire rechargée,
  contenu d'avant revenu), arrêt, suppression.
- Windows : clone de `base-sb` (QEMU) refusé au démarrage (« à migrer ») ; conversion native en 109 s (pas d'instantanés) ;
  démarrage, agent (Windows 10.0.26300), `fvctl screenshot` (bureau), arrêt ; `--revert` : VM de nouveau « à migrer », démarrage
  refusé ; suppression.
- 3D : `fvctl doctor` (VM réglée en `virgl`) trouve la pile dans `~/.ferrovisor/3d`. Pas de démarrage 3D (vérifié en 17c et 17g).

### À supprimer par l'utilisateur (rien n'a été touché)

- `brew uninstall qemu` ;
- `~/.ferrovisor/qemu-3d`, `~/.ferrovisor/qemu-3d-usb`, `~/.ferrovisor/qemu-3d-next` (la pile vit dans `~/.ferrovisor/3d`) ;
- les dossiers `conversion-backup/` des VM migrées, après ses essais (`fvctl convert-backend NOM --discard-backup`).
