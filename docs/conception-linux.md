English version: [linux-design.md](en/linux-design.md)

# Conception des VM Linux (étape 4 de la feuille de route)

Rédigée le 2026-12-17. À valider avant tout code. Rien n'a été téléchargé ni construit pour cette étude : les pages
web ont été lues, les fichiers locaux inspectés. Les points marqués **[à vérifier]** sont des hypothèses qu'un essai
réel doit confirmer (voir le découpage, section 5).

## 1. Objectif et périmètre de la v1

### 1.1 Ce que l'utilisateur doit pouvoir faire « comme sous Parallels »

1. Créer une VM Linux en quelques clics, de deux façons :
   - **à partir d'une image cloud** (création en une minute : disque prêt, compte créé, bureau installé en tâche de fond) ;
   - **à partir d'une ISO** (installateur de la distribution, assisté ou automatique).
2. Voir l'écran dans l'app, avec **résolution dynamique** (suit la fenêtre, plein écran, Retina) sans réglage.
3. **Presse-papiers** texte dans les deux sens, **dossier partagé** du Mac monté dans l'invité, **glisser-déposer** de
   fichiers Mac → Linux (et Linux → Mac si possible).
4. **Réseau** : tout 15a à 15g tel quel (réseaux nommés, DNS `nom.ferrovisor`, ports, pare-feu, capture, tunnels).
5. **3D** (Vulkan par Venus, OpenGL si une voie existe), **instantanés**, **clones**, **arrêt propre** depuis l'app.
6. **Outils invité** installés sans geste (ou en une commande copiable), mis à jour depuis l'hôte, comme l'agent Windows.

### 1.2 Distributions visées (ARM64 uniquement ; Linux x86 n'est pas émulé)

| Priorité | Distribution | Pourquoi | Formes |
|---|---|---|---|
| 1 | **Ubuntu** 26.04.1 LTS (GNOME 50) | la plus répandue, images cloud fiables | ISO bureau 3,9 Go, ISO serveur 2,9 Go, image cloud 886 Mo |
| 1 | **Fedora** Workstation 45 (44 encore publiée) | noyau et Mesa récents, Wayland pur | ISO Live 2,8 Go, image Cloud Base 0,5 Go |
| 1 | **Debian** 13 « trixie » (13.8.0) | base de beaucoup de dérivés | netinst 703 Mo, image genericcloud 324 Mo |
| 2 | **Alpine** 3.25 (virt, 102 Mo) | image minuscule, idéale pour les tests automatiques | ISO |
| 2 | Kali, openSUSE Tumbleweed/Leap, Arch (archboot), NixOS, Linux Mint (pas d'ARM64 officiel) | « au mieux » : même matériel virtuel, pas de recette automatique en v1 | ISO |

Hors périmètre v1 : Linux x86/x86_64 (émulation logicielle, trop lent ; voir Rosetta §4.9), BSD, ChromeOS, Android.

### 1.3 Bureaux

- **GNOME Wayland** d'abord : GNOME 50 a **supprimé la session X11** (mars 2026), donc Ubuntu 26.04 et Fedora 45 sont
  Wayland seulement ; plus de repli Xorg pour le presse-papiers ni pour la résolution.
- KDE Plasma, Sway/wlroots, XFCE/MATE (Xorg) : pris en charge « au mieux » par les mêmes outils (le presse-papiers est
  plus facile sur ces bureaux, voir §4.5).
- Sans bureau (serveur) : agent sans partie « session », console série et SSH via `nom.ferrovisor`.

![Bureau Kali Linux (XFCE) avec un terminal, dans une machine virtuelle](images/kali-desktop.png)

### 1.4 Hors v1

Mode Cohérence (fenêtres Linux dans le Mac), virtio-fs natif, son, démarrage direct du noyau, USB (déjà abandonné),
virtualisation imbriquée. Voir §6 et §8.

## 2. Inventaire de l'existant

`GuestOs::Linux` **existe déjà** dans `crates/fv-config/src/config.rs`, mais ne sert qu'à dire « pas Windows » : le
code teste partout `config.os == GuestOs::Windows11Arm` pour activer des fonctions. L'inventaire ci-dessous sépare
trois catégories. Chaque test `== Windows11Arm` est un point de généralisation ; une recherche donne 25 occurrences
dans `fv-backend`, `fv-core`, `fv-ffi`.

### 2.1 Réutilisable tel quel (indépendant de l'invité)

| Brique | Fichiers |
|---|---|
| Bundle `.fvm`, config, disque, snapshots de bundle, clones APFS | `fv-config` (`bundle.rs`, `config.rs`), `fv-core/src/snapshot.rs`, `fv-backend/src/snapshot.rs` |
| Réseau complet 15a à 15g : `fv-netd`, DHCP, DNS, pare-feu, capture, tunnels, topologie, `network.adapters` (créé par `Manager::create` pour toute VM) | `fv-net`, `fv-net-proto`, `fv-net-helper`, `fv-core/src/network.rs`, `fv-backend/src/netcards.rs` |
| Affichage par VNC sur socket Unix (QEMU) ou serveur RFB maison (natif), client RFB, framebuffer partagé, redimensionnement `SetDesktopSize` | `fv-display`, `fv-vmm/src/vnc.rs`, `fv-vmm/src/dev/virtio_gpu.rs` (`GET_DISPLAY_INFO`, EDID, événement `DISPLAY`) |
| Clavier : le VMM envoie des codes `KEY_*` Linux (virtio-input), la table XT → Linux existe déjà | `fv-vmm/src/keymap.rs`, `fv-display/src/keymap.rs` |
| Firmware UEFI Ferrovisor (EDK2 202611, Secure Boot compilé, TPM2), enrôlement de clés | `scripts/build-firmware.sh`, `fv-secureboot` |
| Secure Boot : `db` contient déjà **Microsoft UEFI CA 2011 et 2023** (donc shim Ubuntu/Fedora/Debian), KEK 2011 et 2023, dbx | `fv-secureboot/src/ms.rs` (8 objets, sommes SHA-256 inscrites), `enroll.rs` |
| ISO via lecteur CD AHCI/ATAPI (natif), `usb-storage` (QEMU), `--cdrom` répétable | `fv-vmm/src/dev/ahci.rs`, `fv-backend/src/native.rs` (`cdrom_images`), `qemu.rs` |
| Construction d'ISO 9660/Joliet par `hdiutil makehybrid` (aucun xorriso requis), sommes SHA-256, téléchargement `curl` vérifié | `fv-backend/src/tools_media.rs` (`sha256_file`, `verify_sha256`, `fetch_iso`, génération) |
| Disque brut creux (natif) ou qcow2 (QEMU), conversion par `qemu-img` | `fv-core/src/lib.rs` (`create_sparse_raw_disk`), `fv-core/src/convert.rs` |
| Canal d'agent : port virtio-série nommé, relais `fv-agent-relay` (multi-clients), protocole JSON, `AgentLink` | `fv-agent-proto`, `fv-backend/src/relay.rs`, `fv-core/src/agent.rs` |
| Arrêt ACPI : `system_powerdown` (QMP) et GED (natif) | `qemu.rs` l. 587, `fv-vmm/src/dev/ged.rs` |
| Instantanés à chaud natifs (2D) et QEMU internes | `fv-vmm/src/vmsnap.rs`, `fv-core/src/snapshot.rs` |
| Samba hôte en mode inetd derrière `guestfwd` 10.0.2.4:445 (deux moteurs, sans privilège) | `fv-backend/src/sharing.rs`, `fv-net` (NAT) |

### 2.2 À généraliser

| Point | État aujourd'hui | Généralisation |
|---|---|---|
| `GuestOs` | `Windows11Arm`, `Linux` | garder `Linux` et ajouter `VmConfig.linux: Option<LinuxConfig>` (distribution, bureau, utilisateur, disposition clavier, mode d'installation) ; **ne pas** multiplier les variantes d'enum (la désérialisation d'anciens `config.json` doit rester valable) |
| Création | `Manager::create`, ISO seule, `unattended` = Windows ; refus de l'option sans ISO | `CreateRequest` gagne `image` (cloud) et `linux` ; l'app et `fvctl create` un assistant par famille |
| Secure Boot à la création | `prepare_new_vm_secure_boot` (clés Ferrovisor + Microsoft), ok pour Linux | rien à changer ; **Linux sans Secure Boot** reste possible (défaut proposé : actif si la distribution a un shim signé) |
| TPM | `swtpm` lancé si Windows (natif : `missing_for_native`, QEMU : `tpm-tis`) | optionnel pour Linux (défaut : désactivé ; utile pour LUKS+TPM de Fedora et Ubuntu, option) ; le CRB natif et le TIS QEMU sont déjà fonctionnels |
| Affichage QEMU | `gpu_device_arg` : `ramfb` pour tout sauf Windows | **virtio-gpu-pci** pour Linux (noyau DRM natif) ; ramfb seulement pour le micrologiciel (voir §4.3) |
| Affichage natif | `--gpu virtio` seulement si Windows, disque présent, sans ISO ; ramfb sinon | autoriser `virtio` + ISO pour Linux (le noyau a `virtio_gpu`) |
| Horloge | QEMU `-rtc base=localtime` ; PL031 natif = heure locale du Mac (`host_local_clock`) | Linux attend de l'**UTC** : paramétrer les deux (§4.10) |
| Canal agent | créé seulement si Windows (`qemu.rs` l. 237, `native.rs` l. 266) | créer pour Linux ; le nom de port `io.github.ferrovisor.agent.0` devient `/dev/virtio-ports/io.github.ferrovisor.agent.0` (udev) |
| Protocole d'agent | `fv-agent-proto` v1 ; `Hello.os_version`, `MountShare{letter, unc}`, `SetDisplayScale`, `DropFiles(UNC)` | ajouter un champ `os: "windows"|"linux"` au `Hello` (défaut `windows`, rétrocompatible), `MountShare` avec `mount_point` facultatif, chemins POSIX ; version du protocole inchangée si les champs sont facultatifs |
| Logique de l'agent | `guest/fv-agent/src/logic.rs` (4 087 lignes) : routeur de messages, anti-écho presse-papiers, `to_lf`, `run_sections`, mise à jour | extraire la partie portable dans une crate `guest/fv-agent-core` partagée par l'agent Windows et l'agent Linux (les constantes `PIPE_NAME`, `PIPE_SDDL`, DPI Windows, `powercfg` restent côté Windows) |
| Média des outils | ISO « Outils Ferrovisor » (pilotes virtio-win + agent .exe), attaché USB | une seconde forme **FVTOOLS-LINUX** : petite ISO (agent statique, unités systemd, `install.sh`, paquets .deb/.rpm), même mécanisme `tools_media`, même caches |
| Mise à jour de l'agent | `UpdateAgentChunk/Commit` (empreinte SHA-256) | identique ; l'agent Linux remplace son exécutable et redémarre l'unité |
| Instantanés / clones | MAC, mot de passe Samba, TPM neuf, `run/` vidés | ajouter pour Linux : nouvel identifiant d'instance cloud-init, nouvelle `machine-id`, nouvelles clés d'hôte SSH, nom d'hôte (§4.11) |
| Disposition clavier | `GuestLayout::WindowsFrench` unique | ajouter les dispositions XKB (fr, us, fr-mac…) : le mode « Traduire » convertit des caractères en touches **de la disposition de l'invité** |
| Moteur natif | `native_blockers_for_config` refuse tout invité Linux (« pas d'agent, pas de pilote d'écran ») | lever ce refus quand les prérequis de §4.8 sont remplis ; **QEMU d'abord**, natif ensuite |

### 2.3 Propre à Windows (rien à porter, ou à refaire autrement)

| Élément | Fichiers | Équivalent Linux |
|---|---|---|
| `autounattend.xml`, média d'installation, pilotes virtio-win, `Installer.cmd`, partitionnement | `fv-backend/src/unattend.rs`, `tools_media.rs`, `fv-core/src/install.rs` (phases `Pending/Running/Finalizing`) | cloud-init NoCloud (`user-data`, `meta-data`, `network-config`) ou kickstart/preseed/autoinstall ; la machine d'états d'installation (éjection de l'ISO, redémarrage) est **réutilisable** : Linux s'éteint ou redémarre aussi à la fin |
| Contournements Secure Boot/réseau de Windows 11 (`LabConfig`, `BypassNRO`) | `unattend.rs` | sans objet |
| Pilotes `viogpudo`, `viogpu3d` signés en mode test, `bcdedit`, `pnputil`, Secure Boot coupé pour la 3D | `fv-core/src/gpu3d.rs`, `guest/fv-agent/src/gpudriver.rs`, `viogpu.rs`, `phase-14.md` | **aucun** : le noyau Linux a `virtio_gpu` et Mesa a Venus ; la 3D Linux n'exige ni mode test ni arrêt de Secure Boot |
| Service Windows + assistant de session + tube nommé, ACL SDDL, `WTS_*` | `guest/fv-agent/src/service.rs`, `win.rs`, `logic.rs` | service systemd root + assistant `systemd --user` + socket Unix `/run/ferrovisor/agent.sock` (§4.5) |
| Résolution par `ChangeDisplaySettingsExW`, échelle DPI `DisplayConfigSetDeviceInfo` (type -4) | `win.rs`, `viogpu.rs` | résolution par le pilote virtio-gpu (§4.3), échelle par Mutter/KScreen ou EDID |
| Presse-papiers Win32 (`WM_CLIPBOARDUPDATE`, CF_HDROP), Ole `DoDragDrop`, ADS `Zone.Identifier` | `win.rs`, `dragdrop.rs`, `dragtarget.rs`, `export.rs` | §4.5 et §4.6 |
| Cohérence (fenêtres Windows dans le Mac) | `guest/fv-agent/src/coherence.rs` (1 732 l.), `apps.rs`, `app/Sources/Ferrovisor/Coherence*.swift`, `fv-agent-proto` (`Coherence`, `WindowInfo`, `LaunchApp`, `ListWindows`) | **hors v1** : Wayland n'offre aucune énumération générique de fenêtres (§8) |
| Montage SMB par lettre de lecteur (`Z:`), `drive_letter` | `SharingConfig`, `share.rs` | `mount -t cifs` (§4.6) |
| 3D D3D11 (Neptune/DXMT) | `virtio_gpu3d.rs`, `build-qemu-3d-d3d.sh` | Venus (Vulkan) et, si possible, virgl (OpenGL) : §4.4 |
| Ballon mémoire `virtio-balloon-pci` (QEMU) | `qemu.rs` | existe pour Linux aussi (module `virtio_balloon`) ; **absent du natif** pour tous les invités |

## 3. Constats sur le matériel virtuel et les moteurs (vérifiés dans ce dépôt)

- Les deux QEMU locaux (Homebrew 11.1.4 et `~/.ferrovisor/qemu-3d`) offrent : `-fsdev`/`-virtfs` et `virtio-9p-pci`,
  `virtio-rng-pci`, `virtio-balloon-pci`, `virtio-sound-pci` (+ audiodev `coreaudio`), `intel-hda`, `usb-audio`,
  `virtio-gpu-pci`, et `virtio-gpu-gl-pci` pour le QEMU 3D (afficheur `egl-headless`). **Pas de SPICE** (ni option
  `-spice`, ni chardev `spicevmc`), **pas de `vhost-user-fs`** ni de `vsock`.
- `fv-vmm` offre : NVMe, AHCI/ATAPI (CD), virtio-blk, virtio-net (socket vers `fv-netd`), virtio-input, virtio-gpu 2D et 3D
  (**Venus et Neptune seulement : `FLAG_NO_VIRGL`**, donc pas de capset OpenGL virgl), virtio-console multiport, PL011,
  PL031, pflash, fw_cfg, ramfb, TPM CRB, GED, ACPI (sans IORT), device tree avec **trame GICv2m** (`arm,gic-v2m-frame`,
  `msi-parent`), PSCI 1.1. **Absents** : virtio-rng, virtio-balloon, virtio-fs/9p, vsock, audio, USB.
- Redimensionnement : l'hôte demande une taille (VNC `SetDesktopSize`), `fv-vmm` change `GET_DISPLAY_INFO` et l'EDID
  puis lève l'événement `DISPLAY` du virtio-gpu (`GpuHandle::request_resize`). C'est exactement le mécanisme que
  Linux consomme (§4.3) : aucune adaptation du VMM n'est attendue.

## 4. Options étudiées et recommandations

### 4.1 Démarrage : UEFI + GRUB, ou noyau direct ?

| Option | Pour | Contre |
|---|---|---|
| **UEFI (EDK2 existant) + chargeur de la distribution** (shim + GRUB, systemd-boot) | seul chemin que les ISO et images cloud officielles supportent ; mises à jour de noyau gérées par la distribution ; Secure Boot ; mêmes variables UEFI/instantanés que Windows ; déjà testé deux moteurs | quelques centaines de ms de plus au démarrage |
| Noyau direct (`Image` + initrd chargés par le VMM, `bootargs` du device tree ; crate `linux-loader`) | démarrage de l'ordre de la seconde, pas de firmware | le noyau et l'initrd sont hors de l'invité : mises à jour, modules, Secure Boot, ISO d'installation impossibles ; chaque distribution à part |

**Recommandation : UEFI, uniquement.** Le plomberie de `bootargs` existe dans `fdt.rs` mais l'option « micro-VM à noyau
direct » est reportée (§8).

Secure Boot : le `db` enrôlé par `fv-secureboot` contient déjà `Microsoft Corporation UEFI CA 2011` **et**
`Microsoft UEFI CA 2023`. C'est le point sensible de 2026 : la CA 2011 a expiré le 27 juin 2026 ; Microsoft signe
désormais les `shim` avec la CA 2023 seulement (AlmaLinux annonce son `shim` aarch64 signé 2023 uniquement). Les
machines dont le `db` n'a que la 2011 refuseront les `shim` neufs ; **le nôtre accepte les deux**, donc aucune action
(source : Red Hat, Debian wiki, LWN). À conserver tel quel et à tester avec un `shim` 2023-seul (Fedora 45 ou Ubuntu
26.04.1, à vérifier). Les noyaux non signés ou DKMS (pilotes NVIDIA sans objet ici, modules VirtualBox…) exigent MOK :
documenter « Secure Boot : désactivable par VM » (déjà possible).

Variables UEFI : `efi-vars.fd` doit être conservé (Debian/Ubuntu/Fedora y écrivent leur entrée `Boot####`) ; les
instantanés et clones le copient déjà. Vérifier que le chemin de repli `\EFI\BOOT\BOOTAA64.EFI` existe après
l'installation (sinon la VM ne redémarre pas après perte des variables) **[à vérifier par distribution]**.

### 4.2 Installation automatique

| Famille | Mécanisme | Médium de configuration | Remarque |
|---|---|---|---|
| **Image cloud** (Ubuntu `.img` qcow2, Fedora Cloud Base qcow2, Debian genericcloud qcow2) | **cloud-init NoCloud** : ISO 9660 d'étiquette `cidata` avec `user-data`, `meta-data`, `network-config` | seconde ISO (même construction `hdiutil makehybrid` que l'autounattend) | création en une minute : on convertit l'image (qemu-img convert -O raw pour le natif, qcow2 gardé pour QEMU), on l'agrandit à `disk_gib`, on attache `cidata`. Pas d'installateur, pas d'ISO de 3 Go |
| Ubuntu ISO (Subiquity serveur ; bureau = installateur Flutter `ubuntu-desktop-bootstrap`) | `autoinstall` YAML (`user-data`) sur média `cidata` + paramètre noyau `autoinstall` pour éviter la question de confirmation | modifier la ligne de commande dans GRUB (touches `e`, saisie, F10, envoyées par l'hôte : même astuce que « Press any key to boot from CD » de `fvctl start`) | support complet côté serveur ; **côté bureau 26.04 les fonctions d'autoinstall ont des manques connus** (fil Discourse) **[à vérifier avec l'ISO 3,9 Go]** |
| Fedora Workstation Live | Kickstart, `inst.ks=hd:LABEL=OEMDRV:/ks.cfg` (un média d'étiquette `OEMDRV` est détecté seul par Anaconda) | seconde ISO | **[à vérifier]** que l'installateur web de Fedora 45 accepte le kickstart en Live |
| Debian netinst | Preseed (`auto=true priority=critical url=…` ou `preseed/file`) | paramètres GRUB/ISOLINUX saisis, ou fichier sur un second média | fiable, mais télécharge les paquets : 5 à 15 min |
| Autres | assistant manuel | — | « au mieux » |

**Recommandation** : l'image cloud est le chemin **par défaut** pour Ubuntu, Fedora et Debian (rapide, reproductible, la
même couche cloud-init pour les trois, une seule recette à tester). Le bureau s'installe en tâche de fond par cloud-init
(`packages: [ubuntu-desktop-minimal]`, `task-gnome-desktop`, `@workstation-product-environment` ; 5 à 15 min avec
réseau) ou, au choix de l'utilisateur, on laisse une image **serveur** (SSH + console). L'ISO d'installateur reste
proposée en mode **assisté** (l'utilisateur conduit la distribution : travail minimal, déjà couvert par l'ISO attachée) ;
l'installation **automatique depuis ISO** est une étape séparée (16f) car elle dépend de chaque installateur.

Détails cloud-init à écrire une fois et tester trois fois :
- compte local (nom de l'utilisateur du Mac par défaut, mot de passe choisi dans l'assistant ou aléatoire affiché ;
  jamais dans les journaux), `sudo` sans mot de passe, clé SSH de l'utilisateur si choisie, `ssh_pwauth`
  désactivable ;
- `hostname` = nom de la VM assaini (minuscules, `_` et espaces → `-`) : DHCP/DNS de `fv-netd` publie `nom.ferrovisor` ;
- `network-config` v2 avec `match: {name: "en*"}`, **pas de `macaddress`** : sinon un clone, qui reçoit une nouvelle MAC
  (déjà le cas de `Manager::clone`), perd son réseau parce que la configuration générée est liée à l'ancienne carte ;
- `keyboard`/`locale`/`timezone` repris du Mac ;
- `runcmd` : monter le média FVTOOLS-LINUX (`/dev/disk/by-label/FVTOOLS`) et lancer `install.sh` (agent, paquets
  `cifs-utils`, `spice-vdagent` non), puis `poweroff` si l'on veut reprendre la logique « installation terminée =
  extinction » de `install.rs`, ou simplement laisser tourner (préférable : l'agent annonce `Hello`, c'est le signal) ;
- instance-id dérivé de l'UUID de la VM ; régénéré au clonage.

Téléchargement : même fonction que `fetch_virtio_win` (curl vers `.part`, taille, SHA-256, renommage), avec un
**catalogue épinglé dans le dépôt** (URL officielle, taille, SHA-256 attendu), mis à jour par un script manuel et
vérifié par signature GPG hors de l'app (les `SHA256SUMS.gpg` d'Ubuntu, `SHA256SUMS.sign` de Debian, `CHECKSUM` signé de
Fedora). Les sommes épinglées évitent d'embarquer GPG dans l'app. Détail : les images cloud « courantes » changent chaque
semaine ; épingler un instantané daté (répertoire `release-AAAAMMJJ` d'Ubuntu, `current` de Debian refusé) ou offrir
« dernière version » avec vérification contre le `SHA256SUMS` signé téléchargé en même temps (**décision utilisateur**,
§7).

L'assistant tel qu'il existe aujourd'hui, avec une image officielle téléchargée :

![Assistant de nouvelle machine virtuelle, réglé sur Linux avec une image Ubuntu Server](images/fr/new-linux-vm.png)

### 4.3 Affichage, résolution dynamique, Retina

- **virtio-gpu** : le pilote DRM `virtio_gpu` est dans tous les noyaux ARM64 des trois distributions. Sur
  `GET_DISPLAY_INFO` modifié + événement `DISPLAY`, le noyau relit l'EDID et envoie un hotplug ; GNOME/Mutter choisit le
  mode préféré du nouvel EDID. C'est le même chemin que `fv-vmm` sert déjà à Windows. **Aucun agent n'est donc attendu
  pour la résolution sous GNOME** **[à vérifier : première chose à tester en 16a]**. Les forums montrent que `spice-vdagent`
  est l'outil habituel, mais c'est parce que SPICE passe par l'agent ; sans SPICE, c'est l'EDID qui compte.
- Repli (si Mutter garde sa configuration mémorisée) : l'agent de session appelle
  `org.gnome.Mutter.DisplayConfig.ApplyMonitorsConfig` (GNOME), `kscreen-doctor` (KDE), `wlr-randr` (wlroots), `xrandr`
  (Xorg). Message d'agent `SetResolution` existant.
- **Retina / HiDPI** : Windows reçoit `SetDisplayScale`. Linux : (a) mettre dans l'**EDID** annoncé une taille physique
  à 200 ppp (le nôtre est « à 100 ppp comme `qemu_edid_generate` ») : Mutter choisit alors 200 % tout seul ;
  (b) sinon l'agent règle l'échelle par `ApplyMonitorsConfig` (échelle entière ou fractionnaire 125/150/175 %, GNOME
  l'exige en option expérimentale). Recommandation : (a) d'abord, c'est zéro code invité ; (b) en repli.
- **Écran du micrologiciel** (menu GRUB) : un `virtio-gpu` seul n'a pas de GOP dans le micrologiciel actuel : sous le
  natif `ramfb` est aujourd'hui utilisé quand une ISO est présente. Un Linux avec `ramfb` + `virtio-gpu` voit **deux
  écrans** (simpledrm + virtio_gpu). À trancher par essai en 16a : (i) `ramfb` + `virtio-gpu` avec
  `FV_VMM_RAMFB_ALSO` déjà prévu dans `vm.rs` et suppression du framebuffer par le pilote DRM, (ii) ajout de
  `OvmfPkg/VirtioGpuDxe` au micrologiciel (`build-firmware.sh`, comme on a ajouté AHCI en phase 12) pour un GOP sur
  virtio-gpu. Je recommande (ii) : une seule carte, résolution cohérente de GRUB au bureau.

### 4.4 3D

- Côté **QEMU 3D** (`~/.ferrovisor/qemu-3d`) : `virtio-gpu-gl-pci,blob=on,hostmem=4G,venus=on` + `-display egl-headless,gl=es`
  fonctionnent pour Windows ; l'invité Linux a besoin du noyau ≥ 5.16 (Ubuntu 26.04 et Fedora 45 : 6.x, donc sûr) et de
  Mesa ≥ 24.3 (`mesa-vulkan-drivers` : pilote `virtio`, paquetés partout) : **Vulkan par Venus → MoltenVK → Metal**, sans
  aucun pilote à installer. Le travail Neptune/DXMT n'est pas utilisé.
- **OpenGL** : deux voies. (1) **virgl** (le virglrenderer du QEMU 3D est construit avec EGL, ANGLE et `libepoxy` ; le
  capset virgl devrait donc exister) : le pilote Mesa `virgl` de l'invité parle OpenGL ES/GL à l'hôte, qui traduit par ANGLE
  vers Metal. **[à vérifier avec le QEMU 3D existant : `glxinfo -B` dans l'invité]**. (2) **Zink sur Venus** (OpenGL traduit
  en Vulkan, pas de capset de plus) ; la limite est MoltenVK (pas de geometry shader, extensions manquantes). Sous le
  **natif**, seuls Venus et Neptune existent (`FLAG_NO_VIRGL`) : donc Vulkan + Zink, ou construire le capset virgl.
- La 3D Windows impose Secure Boot coupé et un mode test ; **la 3D Linux ne l'impose pas**. C'est le meilleur contraste
  avec Windows et un argument produit.
- Risque : granularité de mappage (hôte à pages de 16 Kio, invité 4 Kio : un correctif `fv-vmm` a déjà été nécessaire en
  phase 14 pour la fenêtre de blobs ; un patch QEMU de 2026 « HVF map granule exceeds the guest page size » traite le même
  problème). Instantanés à chaud refusés en 3D (déjà le cas).

### 4.5 Presse-papiers, résolution, agent invité

| Option | Évaluation |
|---|---|
| **A. `spice-vdagent`** (paquet de la distribution) en implémentant côté hôte le protocole **VDAgent** (en-tête `vd_agent.h`, BSD) sur le port `com.redhat.spice.0` | zéro code invité, outil déjà installé sur bien des images ; mais il ne parle que **X11/Xwayland** : le presse-papiers Wayland natif n'est pas lu par `spice-vdagent` (tickets freedesktop/KDE, utilisateurs Debian) ; pas d'agent à nous (pas d'arrêt, de montage, de glisser-déposer) : il en faudrait un quand même |
| **B. Agent Ferrovisor pour Linux, en Rust** (même protocole, mêmes messages, même relais) | recommandé : contrôle complet, **une seule logique** (`fv-agent-core`), mises à jour par l'hôte, tests identiques |
| C. `qemu-guest-agent` | donne arrêt, gel du système de fichiers, mais pas de presse-papiers ni de résolution ; absent du natif (protocole QMP-GA sur un autre port) ; ne remplace pas B |

**Architecture de l'agent Linux** (reprend `docs/phase-3b.md` : le port est réservé à root) :

```
Linux                                                          Mac
┌─────────────────────────────────────┐   /dev/virtio-ports/    ┌──────────────┐
│ fv-agentd (root, unité systemd)     │   io.github.ferrovisor. │ fv-agent-    │
│  - possède le port virtio-série     │◄──────────────────────► │ relay (inchangé)
│  - arrêt (systemctl poweroff),      │   agent.0               └──────┬───────┘
│    diag, mise à jour, mount cifs    │                          app / fvctl
│       ▲ socket Unix /run/ferrovisor │
│       ▼ (SO_PEERCRED, mode 0660)    │
│ fv-agent-session (par utilisateur,  │
│   systemd --user / autostart XDG)   │
│  - presse-papiers, échelle, dépôt   │
└─────────────────────────────────────┘
```

Livraison : binaire **statique** `aarch64-unknown-linux-musl` (pas de dépendance de glibc, un seul fichier ; `cargo build`
en compilation croisée depuis le Mac : cible Rust Tier 2, éditeur de liens `rust-lld`, comme la cible Windows existante
`scripts/build-guest.sh`), plus unités systemd, règle udev, `install.sh` idempotent. Paquets `.deb` et `.rpm` générés
(`cargo-deb`, `cargo-generate-rpm`, ou archives construites à la main) pour les installations hors de la voie cloud-init :
l'utilisateur copie une commande (`sudo sh /mnt/fvtools/install.sh`). **Aucun dépôt apt/dnf** hébergé en v1.

**Presse-papiers Wayland** (la vraie difficulté, **hors de portée d'un script simple**) :

| Bureau | Voie | Remarques |
|---|---|---|
| GNOME (Mutter) | (1) portail `org.freedesktop.portal.Clipboard` avec une session `RemoteDesktop` (crate `ashpd`, MIT) : la première fois GNOME demande l'autorisation, jeton de restauration ensuite ; (2) **extension GNOME Shell** (JS, `St.Clipboard`, installée dans `/usr/share/gnome-shell/extensions`, activée par dconf) qui parle à l'agent par D-Bus : seul moyen sans fenêtre ni invite, mais à adapter à chaque version majeure de GNOME (les API changent) ; (3) `ext-data-control-v1` : **non pris en charge par Mutter** à notre connaissance **[à vérifier sur GNOME 50]** | recommandation de départ : spike de 2 jours pour choisir entre (1) et (2) ; ne pas partir sur `wl-paste`, qui exige une fenêtre au premier plan |
| KDE Plasma, Sway, Hyprland | `ext-data-control-v1` / `wlr-data-control` (crate `wl-clipboard-rs`) | fonctionne en arrière-plan |
| Xorg, Xwayland | sélection X11 `CLIPBOARD` (crate `x11rb`) | sert aussi de repli GNOME pour les applications Xwayland |
| Sans bureau | rien | message « pas de session graphique » |

Limite à afficher dans l'app : « Wayland ne permet pas toujours le presse-papiers entre applications ; sous GNOME il
passe par l'extension Ferrovisor ».

### 4.6 Dossiers partagés et glisser-déposer

| Option | Faisabilité sur macOS |
|---|---|
| **Samba existant (SMB 2/3, `guestfwd` 10.0.2.4:445)** | fonctionne tel quel, deux moteurs, sans privilège ; côté invité : `cifs-utils` + `mount -t cifs //10.0.2.4/Mac /mnt/mac -o credentials=…,uid=…,gid=…,vers=3.1.1,nounix,serverino` par l'agent root, puis lien/« bind » dans `~/Mac` ; pas d'`inotify` à travers CIFS ; performances modestes |
| **virtio-9p** (`-fsdev local` + `virtio-9p-pci`) | **disponible dans les deux QEMU locaux** ; QEMU gère l'hôte Darwin depuis 2022 (`mknodat`, xattr). Sécurité : `mapped-xattr` (le proxy `virtfs-proxy-helper` est désactivé sous Darwin, et `passthrough` exige root) : les fichiers créés par l'invité ont des modes 600/700 et leurs UID dans des xattr : **peu adapté au partage avec le Mac**. Absent du natif |
| `virtiofsd` (Rust, Red Hat) | **Linux seulement** (seccomp, espaces de noms, `openat2`) et QEMU sous macOS n'a pas `vhost-user` : impossible avec QEMU |
| **virtio-fs écrit dans `fv-vmm`** (serveur FUSE en Rust à l'intérieur du VMM) | faisable : le périphérique virtio-fs (types de requêtes FUSE `LOOKUP/GETATTR/READ/WRITE/READDIRPLUS…` sur des files virtio) + un « passthrough » sur le système de fichiers de macOS. **libkrun (Apache-2.0) le fait déjà sur macOS** (`src/devices/src/virtio/fs/macos/passthrough.rs`, à relire : « sémantique pas 100 % compatible, assez bien pour les cas courants » ; il faut réécrire une partie du passthrough, les inodes macOS, `getattrlist`, pas de `O_PATH`). **Estimation : 4 à 6 semaines**, avec cloisonnement obligatoire du dossier (un `openat` relatif seulement : le ticket libkrun #329 montre des évasions possibles) |
| Virtualization.framework (`VZVirtioFileSystemDevice`) | autre moteur : non retenu (§4.9) |

**Recommandation** : v1 = **Samba** (réutilise 100 % de `sharing.rs` et de la logique de montage de l'agent, deux
moteurs), avec `~/Mac` créé par l'agent ; virtio-9p en option « avancée » QEMU **non proposée par défaut** (xattr, modes 600) ;
**virtio-fs natif = étape ultérieure** (16i), seule voie vers de bonnes performances et de l'`inotify`.

Glisser-déposer Mac → Linux : sous Wayland, **aucune application ne peut simuler un « drop » dans une autre**
(contrairement à `DoDragDrop` de Windows). Réalisation : l'hôte garde le partage de transfert (`FerrovisorTransfer`),
l'agent copie les fichiers dans `~/Bureau/Ferrovisor/` (ou `~/Téléchargements/`, au choix) et **place leurs URI dans le
presse-papiers** (`text/uri-list` + `x-special/gnome-copied-files`) pour pouvoir les coller dans Fichiers. Glisser
Linux → Mac : seulement par copier (URI du presse-papiers → `ExportFiles` vers `FerrovisorOutbox`). **Pas de vrai
glisser-déposer au pointeur en v1**, à annoncer clairement.

### 4.7 Réseau (15a à 15g)

Entièrement réutilisé : une carte `virtio-net` sur un socket de `fv-netd`, DHCP (hostname appris : `nom.ferrovisor`), DNS
local, IP apprise des trames (15f), redirections, pare-feu, capture, liens dégradés, tunnels, pont, topologie. À faire :
(a) assainir le nom d'hôte DNS ; (b) le client DHCP des images cloud demande `dhcp-client-identifier` par défaut
(`systemd-networkd` : ClientIdentifier=mac pour obtenir une réservation par MAC) ; (c) le bit « câble débranché » de
`virtio-net` est géré par NetworkManager/networkd sans rien de plus ; (d) avec Samba, le partage reste sur 10.0.2.4
(garder l'adresse en pont/hôte seul n'est pas assuré : texte d'avertissement déjà existant). Rien d'autre.

### 4.8 Moteur natif (`fv-vmm`) pour Linux, comparé à QEMU

| Besoin Linux | QEMU + HVF | `fv-vmm` aujourd'hui | Manque natif |
|---|---|---|---|
| GICv3, PSCI, timer, SMP | oui | oui (PSCI 1.1, `hv_gic_*`) | rien |
| MSI | GICv3 + ITS absent : MSI par GICv2m | trame GICv2m + `msi-parent` dans le DT | **ACPI sans IORT** : Linux en mode ACPI n'a pas de domaine MSI pour PCI → INTx seulement **[à vérifier]** ; en mode DT (`--no-acpi`) le MSI marche ; décider (DT pour Linux, ou IORT avec GICv2m) |
| Disque | NVMe | NVMe, virtio-blk | rien (NVMe démarre Linux) |
| CD d'installation | usb-storage | AHCI/ATAPI (firmware reconstruit en phase 12) | rien ; vérifier que GRUB lit El Torito sur AHCI |
| Réseau | virtio-net | virtio-net (socket `fv-netd`) | rien |
| Écran | virtio-gpu, `ramfb` | virtio-gpu 2D/3D, ramfb | GOP virtio-gpu au démarrage (§4.3) |
| Entrées | virtio/usb | virtio-input | rien |
| RTC | PL031 | PL031 en **heure locale** | passer en UTC pour Linux (§4.10) |
| Arrêt ACPI | `system_powerdown` | GED (ACPI) ; en DT : **aucun** | agent seul en mode DT, ou ajouter PL061 + `gpio-keys`/`gpio-poweroff` |
| Entropie | virtio-rng | **absent** | ajouter virtio-rng (≈150 lignes) : sans lui, `getrandom` bloque plus longtemps au premier démarrage (RNDR du M5 aide) |
| Mémoire | balloon | **absent** | facultatif |
| Agent | virtserialport | virtio-console multiport (déjà) | rien ; vérifier que `/dev/virtio-ports/<nom>` est créé (udev) |
| Dossier partagé | Samba | Samba | virtio-fs (16i) |
| Instantanés | qcow2 interne | clone APFS + état (2D seulement) | rien pour Linux sans 3D |
| 3D | Venus (+ virgl ?) | Venus + Neptune | virgl (OpenGL) non offert |

**Recommandation** : étape 16 livrée d'abord sur **QEMU**, qui sait déjà démarrer n'importe quel Linux ARM64 (matériel
standard « virt »). Le natif suit (16h) une fois les points ACPI/MSI, RTC UTC, virtio-rng tranchés ; il hérite d'un
avantage : les mêmes instantanés à chaud que Windows.

### 4.9 Rosetta pour Linux et émulation x86

- **Rosetta pour Linux n'est offert que par Virtualization.framework** (`VZLinuxRosettaDirectoryShare`, monté par
  virtio-fs puis enregistré dans `binfmt_misc`). Hypervisor.framework n'a aucun équivalent officiel et le binaire Rosetta
  vérifierait qu'il tourne sous Virtualization.framework (analyse tierce, **non officiel**). Notre moteur est
  Hypervisor.framework (QEMU ou `fv-vmm`) : **Rosetta n'est donc pas disponible** pour les VM Ferrovisor Linux. Apple
  précise aussi que Virtualization.framework ne démarre pas de Linux Intel, seulement des binaires Intel dans un Linux ARM.
- Possible à la place : `qemu-user` + `binfmt_misc` dans l'invité (paquets `qemu-user-static`/`binfmt-support`, 5 à 10 fois
  plus lent que Rosetta), ou **FEX-Emu** (open source, émulateur x86/x86-64 pour ARM64, paquets Ubuntu/Fedora). L'agent
  peut proposer « Installer l'émulation x86 » (une commande), sans l'intégrer à l'app.
- Choisir Virtualization.framework **comme troisième moteur** pour les seules VM Linux (Rosetta + virtio-fs natifs +
  affichage `VZVirtioGraphicsDevice`) est une décision de produit, pas une étape de cette conception ; coût : une API
  Swift de plus, pas de Secure Boot UEFI personnalisable, pas de réseau `fv-netd` (VZ n'accepte qu'un socket via
  `VZFileHandleNetworkDeviceAttachment`, utilisable), pas d'instantanés de la machine. À reposer à l'utilisateur plus tard.

### 4.10 Arrêt ACPI, horloge

- Arrêt : l'agent reçoit `Shutdown { reboot }` et appelle `systemctl poweroff|reboot` (fiable, sans boîte de dialogue). Le
  bouton ACPI reste le repli : sous GNOME, l'action par défaut du bouton peut être « boîte de dialogue » ou « veille » ; l'agent
  de session règle `org.gnome.settings-daemon.plugins.power power-button-action` à `nothing` pour laisser `logind`
  éteindre **[à vérifier]**. En QEMU `system_powerdown` fonctionne par ACPI (GED) ; en DT natif il faut du GPIO.
- Horloge : Linux lit le RTC en **UTC**. QEMU : `-rtc base=utc` pour Linux (aujourd'hui `localtime` pour tous). Natif :
  `pl031::host_utc_clock()` à côté de `host_local_clock`. Sans cela, l'heure de l'invité est décalée du fuseau jusqu'à la
  première synchronisation NTP (visible dans les journaux et les `mtime`). Après une veille du Mac, le compteur
  virtuel de l'invité accuse du retard : `systemd-timesyncd`/`chrony` rattrapent ; l'agent peut envoyer `SyncTime`
  (message facultatif) au réveil.

### 4.11 Instantanés, clones

- À froid : qcow2 interne (QEMU) ou clone APFS (natif) : rien à changer ; `efi-vars.fd` est copié (indispensable pour
  que `Boot####` pointe encore le bon chargeur). TPM facultatif.
- À chaud : QEMU `snapshot-save` : **à confirmer avec virtio-gpu et un Linux** (comme phase 5a) ; natif : oui en 2D.
- Clone : nouvelle MAC (existant) **et** nouvelle identité Linux : l'agent exécute au premier démarrage d'un clone
  `systemd-machine-id-setup`, régénération des clés SSH, `hostnamectl`, `cloud-init clean` (nouvelle `instance-id`
  fournie dans une nouvelle `cidata`). Un instantané restauré ne change rien (même instance).
- Disque cloud agrandi : `growpart`/`resize2fs` sont lancés par cloud-init au premier boot ; si `disk_gib` est agrandi plus
  tard, l'agent offre « Étendre le système de fichiers ».

## 5. Découpage en étapes (chacune livrable et testable)

Tailles relatives : S ≈ 2-3 jours, M ≈ 1 semaine, L ≈ 2 semaines, XL ≈ 4 semaines et plus. Les essais réels se font sur des
VM jetables dans `FV_HOME=~/Library/Caches/Ferrovisor/fvh` (jamais les VM de l'utilisateur, jamais `win11`/`win11-test`).

| Étape | Contenu | Taille | Tests réels |
|---|---|---|---|
| **16a Fondations** | `VmConfig.linux`, généralisation des tests `== Windows11Arm` (liste en §2.2), création Linux depuis ISO, QEMU : `virtio-gpu-pci`, `virtio-rng-pci`, `-rtc base=utc`, réseau 15a sans agent, console série ; Debian netinst installé à la main puis redémarré, arrêt ACPI ; mesure : redimensionnement par EDID **sans agent**, MSI, GOP ; décision sur le GOP (§4.3) | M | Alpine virt 102 Mo (boot, réseau, `nom.ferrovisor`), Debian netinst 703 Mo (installation complète) ; deux moteurs si faisable, sinon QEMU seul |
| **16b Images cloud** | catalogue épinglé (Ubuntu, Fedora, Debian), téléchargement vérifié, conversion/agrandissement du disque, ISO `cidata` (user-data, meta-data, network-config), assistant « Créer depuis une image », `fvctl create --image` ; première connexion en console, SSH par `nom.ferrovisor` | M | image Debian genericcloud 324 Mo, Ubuntu `.img` 886 Mo, Fedora Cloud Base 0,5 Go : créées, démarrées, `ssh` réussi, bureau installé par cloud-init (option) |
| **16c Agent Linux** | crate `fv-agent-core` (extraction de `logic.rs`), `fv-agentd` + `fv-agent-session`, `Hello`, `Ping`, `Shutdown`, `Diagnose`, mise à jour par l'hôte, média FVTOOLS-LINUX, `install.sh`, compilation musl dans `scripts/build-guest.sh`, `fvctl agent` fonctionne | L | une image par distribution : agent connecté à la première connexion, mise à jour de l'agent, arrêt propre, relais multi-clients |
| **16d Écran et presse-papiers** | spike Wayland (portail vs extension GNOME), presse-papiers texte deux sens, échelle Retina (EDID 200 ppp puis repli Mutter), repli de résolution par agent | M à L, **risque** | Ubuntu 26.04 et Fedora 45 en GNOME Wayland ; KDE/Sway en « au mieux » ; test de non-régression 200 caractères, accents, 1 Mo |
| **16e Partage et fichiers** | Samba monté par l'agent (`~/Mac`), partage de transfert, dépôt par copie + URI dans le presse-papiers, export Linux → Mac | M | SHA-256 d'un fichier de 100 000 octets et de 2 Go dans les deux sens, comme `docs/phase-4a.md`/`4b` |
| **16f Installation automatique depuis ISO** | Ubuntu (autoinstall, saisie GRUB par l'hôte), Fedora (kickstart `OEMDRV`), Debian (preseed) ; machine d'états de `install.rs` généralisée ; indicateur de progression | L | ISO Ubuntu serveur 2,9 Go, Fedora Live 2,8 Go, Debian netinst ; l'ISO bureau Ubuntu 3,9 Go en dernier (support autoinstall incertain) |
| **16g 3D** | `display.gpu = virgl/venus` pour Linux avec le QEMU 3D, test Vulkan (`vulkaninfo`, `vkcube`), OpenGL (virgl puis Zink), mesures ; décision sur virgl dans `fv-vmm` | M, **risque** | Fedora 45 Workstation Live (Mesa récent), Ubuntu 26.04 ; `glmark2`, `vkmark` ; image 3D sans Secure Boot coupé |
| **16h Instantanés, clones, moteur natif** | clones (machine-id, SSH, instance-id), instantanés à chaud sur Linux (QEMU, natif), levée du blocage natif : DT ou IORT, RTC UTC, virtio-rng, GED/GPIO ; conversion de moteur d'une VM Linux | L | cycle complet instantané/restauration/clone sur chaque distribution ; démarrage natif Alpine et Ubuntu |
| **16i Plus tard** | virtio-fs natif (4 à 6 semaines), extension GNOME Shell pour la liste des fenêtres (Cohérence « légère »), noyau direct (micro-VM), audio (`virtio-sound`/HDA), ballon mémoire natif, troisième moteur Virtualization.framework (Rosetta) | XL | — |

Ordre conseillé : 16a, 16b, 16c, puis 16d et 16e en parallèle, 16f, 16g, 16h. L'étape 16a produit à elle seule des VM
Linux utilisables (sans outils) ; 16b les rend faciles à créer ; 16c+16d+16e donnent « comme Parallels ».

Chaque étape : tests unitaires (construction de la ligne QEMU/`fv-vmm`, `cidata`, protocole), essais réels listés,
documentation `docs/phase-16x.md`, guide utilisateur à la fin (comme `guide-reseau.md`).

## 6. Questions à trancher par l'utilisateur

1. **Distributions prioritaires** : Ubuntu 26.04.1, Fedora 45 et Debian 13 comme proposé ? Alpine seulement comme image de
   test ? D'autres indispensables (Kali, openSUSE, Arch, NixOS) ?
2. **Image cloud ou ISO** : l'image cloud (création rapide, bureau installé par cloud-init) comme **défaut**, et
   l'installation depuis ISO en mode assisté seulement (16f ensuite) ? Ou l'inverse ?
3. **Versions** : épingler un instantané daté de chaque image (reproductible, mis à jour par nous) ou télécharger « la
   dernière » avec vérification de la somme signée du jour ?
4. **Compte par défaut** : nom de l'utilisateur du Mac ; mot de passe demandé dans l'assistant, aléatoire affiché une fois,
   ou vide avec ouverture de session automatique (comme Windows, ce qui est plus simple mais moins sûr) ? Clé SSH
   (`~/.ssh/id_ed25519.pub`) injectée par défaut ?
5. **Bureau** : Ubuntu Desktop et Fedora Workstation complets, ou version minimale ? Prévoir « Serveur » comme choix ?
6. **Presse-papiers GNOME** : accepter l'**extension GNOME Shell** livrée par l'agent (plus fiable, à maintenir à chaque GNOME)
   ou le portail avec invite d'autorisation à la première utilisation ?
7. **Moteur** : QEMU d'abord (recommandé), natif en 16h ; ou natif dès le départ (plus lent à livrer, ACPI/MSI à reprendre) ?
8. **Dossiers partagés** : Samba en v1 suffit-il (pas d'`inotify`, performances moyennes), ou virtio-fs natif est-il
   prioritaire (impose le moteur natif) ?
9. **Glisser-déposer** : une copie dans `~/Bureau/Ferrovisor` + URI dans le presse-papiers suffit-elle (pas de dépôt à la souris) ?
10. **Cohérence Linux** : à écarter définitivement de la v1 ?
11. **Virtualization.framework** comme troisième moteur pour Rosetta : à écarter ?
12. **Secure Boot par défaut pour Linux** : actif (shim Microsoft déjà accepté) ou inactif (moins de surprises avec les noyaux
    tiers) ?
13. **Son** : à prévoir (un invité de bureau sans son surprend) ?

## 7. Ressources à télécharger (liste seulement ; rien n'a été téléchargé)

Les URL ci-dessous sont celles que j'ai lues le 2026-12-17. Les noms exacts de la livraison actuelle sont à reconfirmer au moment du
téléchargement. Vérification : somme SHA-256 contre le fichier de sommes signé du même répertoire, signature GPG
vérifiée **hors de l'app** (une fois, à la main) ; on épingle ensuite la somme dans le catalogue.

| Image | URL officielle | Taille | Vérification |
|---|---|---|---|
| Alpine 3.25.1 virt aarch64 (test minimal) | `https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/aarch64/alpine-virt-3.25.1-aarch64.iso` | 102 Mo | `.sha256` et `.asc` du même répertoire |
| Debian 13.8.0 netinst arm64 | `https://cdimage.debian.org/debian-cd/current/arm64/iso-cd/debian-13.8.0-arm64-netinst.iso` | 703 Mo | `SHA256SUMS` + `SHA256SUMS.sign` du répertoire |
| Debian 13 genericcloud arm64 | `https://cdimage.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2` | 324 Mo | `SHA512SUMS` du répertoire (**pas de signature listée** ; vérifier la somme sur une seconde source ou le `.json` d'index) |
| Ubuntu 26.04 serveur cloud arm64 | `https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-arm64.img` (qcow2 malgré l'extension) | 886 Mo | `SHA256SUMS` + `SHA256SUMS.gpg` |
| Ubuntu 26.04.1 serveur live arm64 | `https://cdimage.ubuntu.com/releases/26.04.1/release/ubuntu-26.04.1-live-server-arm64.iso` | 2,9 Go | idem |
| Ubuntu 26.04.1 bureau arm64 | `https://cdimage.ubuntu.com/releases/26.04.1/release/ubuntu-26.04.1-desktop-arm64.iso` | 3,9 Go | idem |
| Fedora 45 Workstation Live aarch64 | `https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Workstation/aarch64/iso/Fedora-Workstation-Live-45-1.4.aarch64.iso` (le site principal est protégé par Anubis : l'utiliser par un miroir officiel, ex. `mirror.in2p3.fr`) | 2,8 Go | `Fedora-Workstation-45-1.4-aarch64-CHECKSUM` (signé GPG) |
| Fedora 44 Workstation Live aarch64 (repli) | `…/releases/44/Workstation/aarch64/iso/Fedora-Workstation-Live-44-1.7.aarch64.iso` | 2,5 Go | `Fedora-Workstation-44-1.7-aarch64-CHECKSUM` |
| Fedora Cloud Base Generic aarch64 | `…/releases/44/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-44-1.7.aarch64.qcow2` (**la 45 est à confirmer dans son répertoire**) | 504 Mo | `Fedora-Cloud-44-1.7-aarch64-CHECKSUM` |

Volume total pour un jeu de tests complet : environ 12 Go (ISO de bureau comprises), dont 3 Go si l'on se limite aux images
cloud et à Alpine. Aucun outil supplémentaire à installer : `qemu-img`, `hdiutil` et `curl` suffisent. Pour construire le
binaire musl : `rustup target add aarch64-unknown-linux-musl` (installation de cible, à demander à l'utilisateur) et
`rust-lld` fourni avec Rust.

## 8. Risques et inconnues

| Risque | Gravité | Atténuation |
|---|---|---|
| **Presse-papiers Wayland sous GNOME** : aucune voie standard ni sans invite ; l'extension GNOME Shell se casse à chaque version | élevée | spike de 2 jours en 16d ; plan B : presse-papiers X11 des applications Xwayland, ou « pas de presse-papiers » documenté |
| Résolution dynamique sans agent **non confirmée** sous GNOME 50 | moyenne | premier essai de 16a ; repli par `DisplayConfig` en 16d |
| GOP du micrologiciel avec virtio-gpu seul ; double écran avec ramfb + virtio-gpu | moyenne | ajout de `VirtioGpuDxe` au firmware (reconstruction ~ 20 min) |
| ACPI sans IORT : pas de MSI pour Linux ; ou DT sans bouton d'alimentation | moyenne (natif seulement) | QEMU d'abord ; décider DT/IORT en 16h |
| Autoinstall Ubuntu bureau 26.04 incomplet ; Fedora kickstart en Live ; Debian preseed lent | moyenne | image cloud par défaut ; ISO assistée en repli |
| OpenGL en 3D : capset virgl absent du natif ; Zink limité par MoltenVK | moyenne | Vulkan d'abord, annoncer « OpenGL : expérimental » |
| Pages de 16 Kio (hôte) et 4 Kio (invité) dans les blobs 3D | moyenne | correctifs de phase 14 déjà posés ; tester Linux |
| Images cloud : signatures disparates (Debian sans `.sign` listé) | faible à moyenne | sommes épinglées, vérification manuelle initiale, instantanés datés |
| Renouvellement de CA Secure Boot 2026 : un `shim` signé 2023 seulement | faible | notre `db` contient déjà 2011 et 2023 |
| Clone : réseau cassé par une MAC liée dans `netplan` | moyenne | `match: name: en*` dans `network-config` |
| Entropie au premier démarrage sous le natif (pas de virtio-rng) | faible | ajouter virtio-rng en 16h |
| Nom DNS : noms de VM avec espaces/majuscules | faible | assainissement du nom d'hôte, test de collision |
| Horloge locale/UTC | faible | RTC UTC pour Linux dès 16a |
| virtio-fs natif : sécurité du cloisonnement (évasion de dossier) et sémantique macOS | élevée (16i) | `openat` relatif, liste blanche, tests d'évasion ; étape séparée |
| Cohérence Linux : Wayland n'énumère pas les fenêtres, aucune capture par fenêtre sans portail | élevée | hors v1 ; piste GNOME Shell ensuite |
| Mises à jour de GNOME qui changent l'API D-Bus de Mutter | moyenne | tests sur deux versions, repli dégradé |
| Rosetta : indisponible hors Virtualization.framework | information | FEX-Emu / qemu-user |

## 9. Sources

- Ubuntu : <https://cdimage.ubuntu.com/releases/26.04.1/release/>, <https://cloud-images.ubuntu.com/releases/26.04/release/>,
  guide autoinstall <https://ubuntu.com/server/docs/install/autoinstall-quickstart>, fil « Autoinstall.yaml for Ubuntu 26.04 »
  <https://discourse.ubuntu.com/t/autoinstall-yaml-for-ubuntu-26-04/73083>, <https://github.com/canonical/ubuntu-desktop-provision>
- Fedora : <https://fedoraproject.org/workstation/download/>, miroir <https://mirror.in2p3.fr/pub/fedora/linux/releases/45/>
- Debian : <https://cdimage.debian.org/debian-cd/current/arm64/iso-cd/>, <https://cdimage.debian.org/images/cloud/trixie/latest/>
- Alpine : <https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/aarch64/>
- Secure Boot 2026 : <https://www.redhat.com/en/blog/expiration-secure-boot-signing-certificates-2026>,
  <https://wiki.debian.org/SecureBoot/CAChanges>, <https://lwn.net/Articles/1079808/>,
  <https://wiki.almalinux.org/documentation/secure-boot-2023-certificates>
- GNOME 50 sans X11 : <https://www.theregister.com/2026/03/19/gnome_50/>, <https://blogs.gnome.org/alatiera/2025/06/23/x11-session-removal-faq/>
- Presse-papiers Wayland : <https://gitlab.freedesktop.org/spice/linux/vd_agent/-/issues/26>,
  <https://gitlab.gnome.org/GNOME/mutter/-/issues/524>, <https://wayland.app/protocols/ext-data-control-v1>,
  <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Clipboard.html>,
  <https://chromium.googlesource.com/chromium/src.git/+/main/remoting/host/linux/clipboard_gnome.cc>
- 9p sur macOS : <https://lore.kernel.org/all/20220227223522.91937-12-wwcohen@gmail.com/> ; virtio-fs sur macOS (libkrun) :
  <https://github.com/containers/libkrun>, <https://github.com/containers/libkrun/issues/329>,
  <https://listman.redhat.com/archives/virtio-fs/2021-April/003021.html>
- Venus : <https://docs.mesa3d.org/drivers/venus.html>, <https://www.qemu.org/docs/master/system/devices/virtio/virtio-gpu.html>,
  patch « Venus sans OpenGL » <https://patchew.org/QEMU/20260311022752.64192-1-lucaaamaral@gmail.com>
- Rosetta : <https://developer.apple.com/documentation/virtualization/running-intel-binaries-in-linux-vms>,
  analyse tierce <https://tnk4on.github.io/libkrun-rosetta/>
- Dans ce dépôt : `docs/phase-3b.md` (service + assistant), `phase-4a.md`/`4b.md` (transfert), `phase-10.md` (VMM),
  `phase-12.md` (AHCI/CD), `phase-14.md` (3D, étude OpenGL), `conception-reseau.md`.


## Décisions de l'utilisateur (2026-12-17)

- **Moteur natif d'abord** : la version finale n'aura plus QEMU. Les étapes Linux visent donc `fv-vmm`
  dès 16a (IORT/MSI, virtio-rng, PL031 en UTC, etc.) ; QEMU ne sert qu'à comparer quand un comportement
  est douteux. L'ordre du §4 est revu en conséquence (l'ancienne 16h « moteur natif » est absorbée).
- **Kali Linux** fait partie des distributions prises en charge (images arm64 officielles : installeur
  ISO et images prêtes à l'emploi de kali.org ; bureau Xfce par défaut, donc X11 : presse-papiers plus
  simple que sous GNOME Wayland).
- **Le maximum en Rust** : agent invité Rust (musl statique), outils de création (cloud-init NoCloud,
  ISO `cidata`) en Rust plutôt qu'en scripts.
- Choix par défaut retenus : Ubuntu 26.04, Fedora 45, Debian 13, Kali ; création depuis une image cloud
  par défaut, ISO en mode avancé ; mot de passe choisi à la création ; Samba en v1 ; glisser-déposer par
  copie dans un dossier de l'invité ; Secure Boot actif ; pas de son, de Cohérence Linux ni de Rosetta en v1.
- Images de test téléchargées et vérifiées (SHA-256 + signature GPG des clés officielles) dans
  `~/Library/Application Support/Ferrovisor-tests/images/` : `alpine-virt-3.25.1-aarch64.iso`,
  `ubuntu-26.04-server-cloudimg-arm64.img`.

## Révision après l'étape 16a (natif d'abord, Kali placé)

Résultats de `docs/phase-16a.md` qui corrigent ce document :

- **MSI** : pas d'IORT nécessaire ; les MSI-X passent par la trame GICv2m de la MADT (preuve : `/proc/interrupts`
  d'Alpine et d'Ubuntu). Le §4.8 (« ACPI sans IORT : INTx seulement ») est levé.
- **Écran du firmware** : virtio-gpu seul donne le GOP (le firmware actuel suffit, pas de `VirtioGpuDxe` à
  ajouter, pas de ramfb pour Linux) : le §4.3 est tranché en faveur d'une seule carte.
- **RTC** : UTC par défaut sous le natif ; **arrêt ACPI** : le GED suffit sous systemd ; **virtio-rng** ajouté.
- **Image cloud et cloud-init** : la conversion qcow2 -> brut et l'ISO `cidata` sont en Rust (`crates/fv-image`),
  l'écrivain ISO 9660 + Joliet remplace `hdiutil makehybrid` pour Linux. Le §4.2 (« `qemu-img`, `hdiutil` ») ne
  vaut plus pour Linux.
- La résolution dynamique sans agent n'a pas encore été essayée sous un bureau (console texte seulement) : reste
  le premier essai de 16d.

Ordre des étapes revu (le moteur natif est l'unique moteur visé, QEMU ne sert plus qu'à comparer) :

| Étape | Contenu | État |
|---|---|---|
| **16a** | fondations natives : configuration, création ISO et image cloud, virtio-rng, cloud-init en Rust, essais Alpine et Ubuntu | **faite** |
| **16b** | catalogue épinglé et téléchargement vérifié (Ubuntu, Debian, Fedora, **Kali**), essais Debian/Fedora/Kali en image cloud | **faite** (`docs/phase-16b.md`) ; l'ISO Kali (installateur) passe à 16f |
| **16c** | agent Linux en Rust (musl), média FVTOOLS-LINUX, arrêt/diagnostic, mise à jour | **faite** (`docs/phase-16c.md`) |
| **16d** | bureau : résolution dynamique par EDID, Retina, presse-papiers (X11 d'abord : **Kali Xfce**, puis GNOME Wayland), dispositions clavier XKB | **faite** (`docs/phase-16d.md`) ; dispositions clavier XKB : non faites |
| **16e** | dossier partagé Samba, glisser-déposer par copie | fait (depuis : `fv-smbd` remplace Samba) |
| **16f** | installation automatique depuis ISO (Ubuntu autoinstall, Fedora kickstart, Debian preseed, **Kali preseed**) | **faite** (`docs/phase-16f.md`) : média d'amorçage `answers.iso` (El Torito + GRUB signé extrait de l'ISO), sans modifier l'ISO ni casser Secure Boot ; essais réels sur les 4 ISO |
| **16g** | 3D (Venus ; virgl dans `fv-vmm` ou Zink), mesures | fait (`docs/phase-20c.md`) |
| **16h** | clones et instantanés Linux (nom d'hôte du clone, instantanés à chaud sous le natif) ; plus de conversion de moteur : la suppression de QEMU migre `convert-backend` vers `fv-image` | en partie faite en 16b (nouvel `instance-id` et régénération du machine-id des clones d'images cloud) |
| **16i** | virtio-fs natif, audio, ballon mémoire, noyau direct | plus tard |

**Kali Linux** : mêmes chemins que Debian (arm64, UEFI, shim signé) ; images « prêtes à l'emploi » ou installateur
ISO. Xfce par défaut, donc X11 : le presse-papiers et la résolution (xrandr) y seront plus simples que sous GNOME
Wayland ; Kali sert donc de premier bureau pour 16d. `fvctl create --os linux --distro kali` est déjà disponible.

## Révision après l'étape 16b (catalogue d'images cloud)

Résultats de `docs/phase-16b.md` qui complètent ou corrigent ce document :

- **Catalogue épinglé en Rust** (`crates/fv-catalog`) : sommes SHA-256/512 dans le catalogue, téléchargement HTTPS
  `ureq` + `rustls` avec reprise, progression, annulation et vérification avant usage ; plus de `curl` pour les images.
  Pas de vérification GPG à l'exécution (la somme épinglée est la racine de confiance) : voir §3 de `phase-16b.md`.
- **Image Kali** : archive `tar.xz` contenant `disk.raw`, **image brute de 25 Gio en tar creux GNU** (et non un qcow2) ;
  l'extraction (xz et tar creux en Rust) se fait directement dans le bundle en moins de 9 s, sans conversion.
- **Kali et Secure Boot** : le chargeur de l'image n'est pas accepté par notre `db` (« Access Denied ») ; Kali démarre sans
  Secure Boot. Sa console série ouvre un shell root sans mot de passe. Sa carte s'appelle `eth0` : le `network-config`
  cloud-init de 16a (`en*`) devient `e*`.
- **Clones** : le clone d'une VM cloud reçoit un nouvel `instance-id` (média `cidata` réécrit sur place) et un
  `runcmd` par instance régénère `/etc/machine-id` ; les clés SSH de l'hôte sont régénérées par cloud-init. Mesuré sur
  Debian (machine-id, instance-id, clé SSH, MAC tous différents). Reste : nom d'hôte du clone, VM créées avant 16b.
- **Mesures** (création / invite de connexion / arrêt ACPI) : Debian 2,3 / 5,5 / 3,9 s ; Fedora 2,6 / 11,3 / 3,5 s ;
  Ubuntu 6,4 / 8,8 / 5,0 s ; Kali 8,5 / 9,9 / 4,0 s.
- Le §4.2 (« images cloud : `qemu-img`, `hdiutil` ») ne vaut plus ; le §7 (« ressources à télécharger ») est remplacé par
  le catalogue (`fvctl images list`).

## Révision après l'étape 16c (agent invité Linux)

Résultats de `docs/phase-16c.md` qui complètent ou corrigent ce document :

- **Un seul agent Rust, deux invités.** La logique indépendante du système (assemblage de la mise à jour, exécution
  de commande avec délai et limite de sortie, réponses « session absente ») est dans `guest/fv-agent-core` ; l'agent
  Linux (`guest/fv-agent-linux`) est un binaire statique `aarch64-unknown-linux-musl` d'environ 0,9 Mo (rust-lld,
  `+crt-static`), sans dépendance système. Il n'y a ni `fv-agentd` ni script `install.sh` : l'installation est
  intégrée au binaire (`fv-agent install|uninstall|status|secure-console`).
- **Protocole** : `HostMessage::Info` et `GuestMessage::Info` (distribution, noyau, nom d'hôte, cartes avec IP),
  champ `os` du `Hello` (vide = Windows, ancien agent). Pas de synchronisation d'horloge (le protocole n'en a pas ;
  l'horloge reste celle du RTC du moteur) ni de transfert de fichiers (étape 16e). L'emplacement de l'assistant de
  session (16d) est réservé : `/run/ferrovisor/agent.sock`, les messages de session reçoivent la réponse « absent ».
- **Installation sans Internet** : l'agent voyage dans le média `cidata` (une seule unité de plus à attacher, il suit
  les clones) et une commande `runcmd` le monte et lance `fv-agent install` ; le média FVTOOLS-LINUX (ISO écrite par
  `fv-image`) sert aux VM existantes ou installées depuis une ISO.
- **SELinux (Fedora)** : binaire dans `/usr/local/sbin` (type `bin_t` hérité), unité dans `/etc/systemd/system`,
  `restorecon` ; le service tourne en `unconfined_service_t`, `getenforce` reste `Enforcing`, aucun refus AVC.
- **Arrêt** : `fvctl stop` et l'app passent par l'agent s'il répond (repli ACPI), pour Linux comme pour Windows.
- **Kali** : l'image ouvre un shell root sans mot de passe sur la console série et tty1 par deux surcharges systemd
  (`agetty --autologin root`). `fv-agent secure-console` les renomme en `.ferrovisor-off` au premier démarrage ; la
  console demande ensuite le compte créé.
- **À faire plus tard** : transfert de fichiers et partage (16e), assistant de session (16d), synchronisation
  d'horloge si le besoin se confirme, signature des mises à jour (aujourd'hui SHA-256 et architecture, canal hôte-invité de confiance).

## Révision après l'étape 16d (écran et presse-papiers)

- **Résolution** : l'EDID de `virtio-gpu` suffit (aucun agent) sous GNOME Wayland et Xfce X11, comme prévu. L'assistant de
  session (`fv-agent session`, même binaire, lancé par `/etc/xdg/autostart`) ne règle que l'échelle 200 % et sert de repli.
- **Presse-papiers GNOME Wayland** : extension GNOME Shell livrée avec l'agent (le portail `RemoteDesktop` impose une
  autorisation et un indicateur permanent). Elle est réduite au strict minimum (abonnement réservé à l'agent installé, signal
  envoyé en direct, jamais diffusé) ; limites dans `docs/phase-16d.md` §4. Xfce/X11 : x11rb direct.
- **Socket de l'assistant** : `/run/ferrovisor/agent.sock`, contrôlée par `SO_PEERCRED` (utilisateur de la session active
  de `seat0`) puis par le programme du pair (`/proc/<pid>/exe` = agent installé) ; l'assistant ne peut émettre que des
  messages de session ; réglage « presse-papiers désactivé » appliqué aussi côté service.
- **Protocole** : `ClipboardSharing`, `Session`/`SessionInfo`, `GuestInfo.session`. L'agent Windows les ignore (il ne
  compilait plus sans ce cas : corrigé en 16d).

## Révision après l'étape 16e

Voir `docs/phase-16e.md` pour les mesures. Décisions qui complètent ou corrigent ce qui précède :

- **Dossier partagé Linux** : Samba (Homebrew) sur le Mac, joint par la redirection `10.0.2.4:445`
  du NAT de `fv-vmm`, monté par l'agent avec l'appel système `mount(2)` (CIFS, sans
  `cifs-utils`), sous `/media/ferrovisor-<nom>`. Un seul niveau sous `/media` : GLib ne montre en
  volume que `/media/<x>` (vérifié avec `gio mount -l` et par capture), donc `/media/ferrovisor/Mac`
  a été écarté. Propriétaire = utilisateur principal, `0700/0600` (`0500/0400` en lecture seule),
  `nosuid,nodev`. Le mot de passe SMB (aléatoire, par VM) n'est jamais en argument ; il est
  mémorisé dans `/etc/ferrovisor/share.conf` (root, 0600) pour un remontage au démarrage sans
  attendre l'hôte, en tâche de fond (démarrage et arrêt jamais bloqués).
- **Pour se passer de Samba** : serveur SMB en Rust sur la même redirection, ou virtio-fs (démon
  FUSE en Rust côté hôte, `mount -t virtiofs`, sans réseau ni secret). Non implémenté.
- **Transfert** : dossiers `FerrovisorTransfer` (lecture seule, Mac vers invité) et
  `FerrovisorOutbox` (invité vers Mac), montés le temps d'un transfert ; la copie se fait avec les
  droits de l'utilisateur (`setfsuid`), sans écrasement ni lien symbolique, avec annulation et
  retour arrière. Côté hôte, un dossier exporté contenant un lien symbolique est refusé.
- **Sockets Samba** : `sun_path` de macOS limité à 103 octets ; au-delà d'un chemin de bundle de 62
  octets, les répertoires de travail de Samba vont dans `~/.ferrovisor/sock/<hash>/`.
- **Langue, fuseau, clavier** : valeurs du Mac validées strictement (`fv_agent_proto::regional`).
  Avec l'agent, cloud-init ne pose que le fuseau (ses modules `locale` et `keyboard` échouent sur
  Debian 13) ; l'agent installe les paquets de langue quand le réseau est là et règle le reste.
- **Média `cidata`** : conservé tant que la première configuration n'est pas finie ; l'agent
  publie `provision` (`none`, `running`, `done`, `failed`) dans l'état de session, le relais pose un
  marqueur, le gestionnaire détache (écrase puis supprime) le média à l'arrêt ou au démarrage
  suivant. Un clone d'une VM déjà détachée reçoit un média neuf sans mot de passe (nouvel
  `instance-id`, nom d'hôte du clone).
