# Étape 16a : fondations Linux sur le moteur natif

Décision de l'utilisateur (2026-12-17) : la version finale n'aura plus QEMU ; Linux se fait donc **directement
sur `fv-vmm`**. QEMU n'a servi à rien dans cette étape (aucune comparaison n'a été nécessaire).

## 1. Constat : le moteur savait déjà presque tout

Un essai direct de `fv-vmm` avec l'ISO Alpine (UEFI, AHCI, virtio-gpu, ACPI) a démarré jusqu'au login sans
changement du moteur. Le travail a donc porté sur la configuration, la création, le matériel manquant
(virtio-rng) et la preuve de chaque point.

| Point | Constat (mesuré) | Décision |
|---|---|---|
| MSI sans IORT | En ACPI, `/proc/interrupts` montre `GICv2m-PCI-MSIX-0000:00:0x.0` pour NVMe, virtio-net, -gpu, -rng, -input (Alpine et Ubuntu). Le noyau lit la trame GICv2m dans la MADT (« GICv2m: ACPI overriding V2M MSI_TYPER ») et, sans IORT, rattache le pont PCI au domaine MSI par défaut. | **Pas d'IORT** : inutile pour un seul pont PCI et un seul domaine MSI. À reprendre seulement si l'on ajoute un IOMMU ou plusieurs ponts. Seul AHCI reste en INTx (le contrôleur n'a pas de MSI). |
| Écran du firmware | `virtio-gpu` seul : le scanout apparaît ~1,7 s après le lancement, avant la première ligne du noyau, donc le GOP vient du firmware (`VirtioGpuDxe` d'ArmVirtQemu). Console texte visible dans `fvctl screenshot` (1920x1080). | **virtio-gpu uniquement, pas de ramfb** pour Linux : une seule carte, résolution cohérente de GRUB au bureau, pas de double écran (simpledrm + virtio_gpu). Pas de reconstruction du firmware. Limite : `screendump` échoue tant que le firmware n'a pas initialisé le GOP (~1,6 s). |
| Horloge | `pl031` est en UTC par défaut ; seul `--rtc-localtime` (Windows) la passe en heure locale. Alpine : « hardware clock [UTC] » ; Ubuntu : `RTC time` = heure UTC, `timedatectl` correct. | Rien à changer côté natif (QEMU : `-rtc base=utc` pour Linux, ajouté). |
| Arrêt ACPI | Le GED existant suffit : Ubuntu (logind) s'éteint en **2,5 s** par `fvctl stop`. Alpine n'a pas `acpid` dans l'ISO live : le bouton n'a pas d'effet (le noyau voit `PWRB`). | Rien à ajouter au VMM. Les invités sans démon d'alimentation se coupent avec `--force`. |
| Entropie | `/dev/hwrng` absent. | **virtio-rng** ajouté (`crates/fv-vmm/src/dev/virtio_rng.rs`, source `getentropy`). |
| Disques / ISO | NVMe pour le disque brut, AHCI/ATAPI pour l'ISO (et `cidata`) : démarrent tels quels (GRUB, shim signé). | Inchangé. |

## 2. Ce qui a été fait

- **Configuration** (`fv-config`) : `VmConfig.linux: Option<LinuxConfig>` (distribution, source ISO ou image
  cloud, compte), absent du JSON pour Windows (`skip_serializing_if`) ; un ancien `config.json` (sans `linux`) se
  relit (test). Aucun secret dans `config.json`. Aides `is_windows()`, `is_linux()`, `VmConfig::new_linux`.
  `bundle.cidata_iso()`.
- **Généralisation des tests `== Windows11Arm`** : `fv-backend` (`native.rs` : agent, relais, TPM, outils, GPU,
  swtpm ; le réseau est maintenant pour tous les invités), `fv-core` (`attach_tools`, blocage de conversion vers
  le natif levé pour Linux, `needs_autokey` faux pour Linux : une touche arrêterait le compte à rebours de GRUB),
  `fv-ffi` (`is_linux`, `linux_distro`), app (fiche VM sans outils Windows, 3D ni partage pour Linux). Ce qui
  reste en `Windows11Arm` est réellement propre à Windows (unattend, Samba par lettre de lecteur, 3D D3D11).
- **Moteur natif pour Linux** (`native.rs`) : `--gpu virtio --gpu-size LxH --rng`, réseau `fv-netd` sur
  les réseaux 15a-15g, lecteur de CD pour l'ISO et pour `cidata`, ni TPM (facultatif plus tard) ni agent
  (16c), RTC UTC.
- **Création** (`fvctl create --os linux`, `Manager::create`) :
  - `--iso` : disque brut creux, installation par l'installateur de la distribution ;
  - `--image` (+ `--user`, `--password-stdin` ou `--password-file`, `--distro`) : l'image cloud est
    **convertie en brut en Rust** (`fv-image::qcow2`, qcow2 v2/v3, clusters compressés zlib, zéro/absents ;
    refus clairs : fichier de base, chiffrement, zstd, L2 étendus), agrandie à `--disk`, puis un média
    `cidata.iso` est écrit dans le bundle ;
  - Secure Boot `auto` : actif pour Ubuntu, Debian, Fedora, Kali (shim signé Microsoft, déjà dans notre `db`),
    inactif pour Alpine et « autre » (GRUB non signé) ;
  - refus sans effet de bord (compte `root`, mot de passe absent, `--image` avec `--iso`, QEMU, `--unattended`).
- **`fvctl serial <vm> [-n N] [--plain]`** : fin du journal série (`logs/serial.log`).
- **Crate `fv-image`** (Rust pur, aucune dépendance externe hors `flate2`/`sha2`) :
  - `qcow2` : conversion en brut creux, jamais d'écrasement, aucune sortie partielle en cas d'erreur ;
  - `iso9660` : écrivain ISO 9660 + Joliet (noms longs `user-data` sans Rock Ridge) ;
  - `cloudinit` : `user-data` (compte `sudo`, `lock_passwd: false`, `passwd` haché), `meta-data` (instance-id
    neuf, nom d'hôte assaini), `network-config` v2 avec `match: name: "en*"` (pas de MAC : un clone garde son
    réseau) ;
  - `crypt` : SHA-512 crypt (`$6$`), vérifié par le vecteur officiel de Drepper.
  Aucun `hdiutil`, `qemu-img` ni script n'est utilisé pour la création Linux. (La conversion de moteur
  `convert-backend` d'une VM existante utilise toujours `qemu-img`, inchangée : à migrer vers `fv-image`
  quand on supprimera QEMU.)
- **Mot de passe** : jamais en clair dans `config.json`, les journaux ni `Debug` (`Secret`, `LinuxCreateRequest`) ;
  haché avant toute écriture ; le hachage n'existe que dans `cidata.iso` du bundle (droits 0600).
- **App** : assistant « Nouvelle machine virtuelle » avec choix Windows / Linux ; Linux : source (image cloud ou
  ISO), distribution devinée d'après le nom du fichier, compte (proposé d'après la session du Mac), mot de passe
  (`SecureField`). Logique dans `FerrovisorKit/LinuxCreation.swift` (testée). La VM Linux s'affiche dans la
  fenêtre Écran comme Windows (VNC de `fv-vmm`).

## 3. Essais réels (`FV_HOME=~/Library/Application Support/Ferrovisor-tests`, moteur natif installé par `scripts/build-vmm.sh --install`)

| Essai | Résultat |
|---|---|
| Alpine 3.25 depuis l'ISO (`create --os linux --distro alpine --iso`, 2 vCPU, 1 Gio) | login série en **2,7 s** après `fvctl start` ; `ip link set eth0 up; udhcpc` : bail **10.0.2.100** sur le réseau `partage`, passerelle 10.0.2.2 pingable (0,3 ms), `wget http://example.com` OK, `/dev/hwrng` = `virtio_rng.0`, heure UTC |
| Ubuntu 26.04 cloud (`create --image`, SHA-256/GPG vérifiés au téléchargement, 2 vCPU, 2 Gio, 8 Gio) | création **10,2 s** (conversion de 3,5 Gio en build de débogage) ; disque **identique octet pour octet** à `qemu-img convert -O raw` sur toute la taille virtuelle |
| Premier démarrage (Secure Boot actif, shim Ubuntu) | invite `ubu login:` en **9,4 s** ; cloud-init `status: done` ; `louis` créé (groupes sudo, adm), connexion par la console série avec le mot de passe choisi (haché `$6$`) |
| Dans l'invité | `timedatectl` : UTC, `RTC time` = UTC ; `/dev/hwrng` + `rng_current = virtio_rng.0` ; MSI : `GICv2m-PCI-MSIX` pour nvme0q0-2, virtio1/2/3 ; IP **10.0.2.101** (`enp0s5`), passerelle 10.0.2.2 pingable, DNS 10.0.2.3 ; DRM `card0` (virtio-gpu) |
| `fvctl screenshot` | console texte 1920x1080 lisible (invite de login sur tty1) |
| `fvctl stop` (ACPI) | VM éteinte en **2,5 s**, `Power down` dans le journal série |
| Redémarrage | shell authentifié en **7,7 s** après `fvctl start` (cloud-init ne rejoue pas) |

Sommaire des durées (M5, build `release` de `fv-vmm`, `fvctl` de débogage) : Alpine ISO login 2,7 s ; Ubuntu cloud
premier démarrage 9,4 s ; Ubuntu redémarrage 7,7 s ; arrêt ACPI Ubuntu 2,5 s.

## 4. Non-régression Windows

`fvctl clone base-sb winnr` (copie APFS) ; `convert-backend winnr --to native --yes` (33 s, disque 37,7 Gio) ;
`tools detach winnr` (l'ISO des outils n'existe pas dans le dossier de test) ; `start` : agent connecté en
**13 s** (`agent ping` : 60 ms), `fvctl screenshot` : bureau Windows 11 affiché ; arrêt ACPI 9,9 s ; clone
supprimé. Le moteur natif installé contient donc virtio-rng et le reste sans régression visible pour Windows
(`--rng` n'est ajouté que pour Linux ; la description du matériel des instantanés à chaud ne change que si `rng`).

## 5. Tests ajoutés

- Rust : `fv-image` (11 : vecteur SHA-crypt, qcow2 brut/compressé/zéro/absent, refus des fichiers de base,
  ISO relue par Joliet, cloud-init sans mot de passe en clair, noms d'hôte/compte) ; `fv-vmm` virtio-rng (2) ;
  `fv-config` (ancien fichier sans `linux`, aller-retour sans secret) ; `fv-core` `linux_tests` (5 : natif géré,
  création ISO Alpine sans Secure Boot ni autokey, création image cloud sans secret, refus sans effet de bord,
  `Debug` sans secret) ; `fv-backend` (arguments Linux, `cidata` après l'ISO, QEMU virtio-gpu et RTC UTC) ;
  `fv-ffi` (requête Linux, `Debug` sans mot de passe).
- Swift : `LinuxCreationTests` (7).

## 6. Points douteux et suite

- **Clavier** : la fiche affiche encore « Windows Français » (seule disposition existante) ; les dispositions XKB
  viendront avec 16d.
- **Pas d'agent Linux** (16c) : pas d'arrêt par l'agent, de presse-papiers ni de partage ; l'arrêt dépend
  d'ACPI (invités sans `acpid` : arrêt forcé).
- `cidata.iso` reste attaché (inoffensif : cloud-init ne rejoue pas) ; un clone devra recevoir un nouvel
  `instance-id` (16h).
- Le firmware actuel suffit ; si `VirtioGpuDxe` disparaissait d'une future construction, il faudrait réactiver
  `ramfb` (`FV_VMM_RAMFB_ALSO` existe).
- Kali : même chemin que Debian (ISO ou image) ; non essayé faute d'image téléchargée.
- Debian et Fedora cloud : même recette que l'image Ubuntu (groupe `wheel` pour Fedora), non essayées.
- La compilation croisée de l'agent Linux (cible `aarch64-unknown-linux-musl`) demandera `rustup target add`
  (à autoriser plus tard).
