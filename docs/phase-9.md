# Phase 9 — USB : brancher un appareil USB du Mac dans Windows

> **USB abandonné (17b), code retiré.** Cette phase est conservée comme historique : les crates `fv-usb-helper` et `fv-usb-proto`, les méthodes `usb_*`, `fvctl usb`, le menu USB de l'app et les scripts `*-usb-helper.sh` n'existent plus (voir `docs/plan-retrait-qemu.md`, « 17b fait »).

## 1. Spécification

Objectif : comme le menu « Périphériques » de Parallels. Lister les appareils USB du Mac, les
connecter à une VM Windows en marche et les lui reprendre **à chaud**, retenir la règle « toujours
connecter cet appareil à cette VM », rendre proprement les appareils à l'arrêt de la VM, et proposer
Mac ou Windows quand un appareil est branché pendant que Windows a le focus.

- **Mécanisme** : `usb-host` de QEMU (libusb) branché sur le xHCI existant (`qemu-xhci,id=xhci`) par
  QMP `device_add` / `device_del`. Aucun QEMU à reconstruire (section 2).
- **Commandes** (`fvctl`) :
  - `fvctl usb list [vm]` : appareils du Mac (`vvvv:pppp`, emplacement `bus-ports`, verdict de sécurité,
    volumes montés, règle, connecté à `vm`).
  - `fvctl usb <vm> attach <vvvv:pppp|bus-ports> [--unmount] [--allow-apple] [--force]`, `detach
    <vvvv:pppp|bus-ports|fvusb-…|all>`, `status`.
  - `fvctl usb <vm> auto add|remove <vvvv:pppp|bus-ports>` et `auto list` : règle « toujours connecter ».
  - `fvctl usb <vm> ports <4-15>` (VM arrêtée) : ports USB 2 du xHCI.
  - `fvctl usb <vm> attach-test-image <image>` : clé USB virtuelle (`usb-storage` sur une image jetable),
    même voie de branchement à chaud, pour tester sans appareil réel.
  - Toutes les commandes acceptent `--json`.
- **Désignation** : `vvvv:pppp` (hexadécimal) ou `bus-ports` (`20-1.2` : octet de poids fort du
  `locationID` IOKit en décimal, puis un quartet non nul par niveau de concentrateur). Deux appareils
  identiques se distinguent par l'emplacement ; `vvvv:pppp` ambigu est refusé avec la liste.
- **Règles persistantes** : `config.json` → `usb.rules` (`vendor_id`, `product_id`, `name`). À chaque
  démarrage, un `-device usb-host,id=fvusb-r-VVVV-PPPP,vendorid=…,productid=…` est ajouté : QEMU connecte
  l'appareil dès qu'il est présent et le rend au Mac au débranchement, **même app fermée**. Ajouter une
  règle sur une VM en marche l'applique tout de suite.
- **Identifiants QEMU** : `fvusb-VVVV-PPPP-BUS-PORTS` (connexion manuelle), `fvusb-r-VVVV-PPPP` (règle),
  `fvusb-img-HHHHHHHH` (clé virtuelle de test). `qom-list /machine/peripheral` filtré sur `fvusb-`.
- **Libération propre** : `stop` retire tous les `fvusb-*` (`device_del`, attente de `DEVICE_DELETED`)
  avant `system_powerdown`/`quit` : libusb referme les appareils et macOS reprend la main.
- **App** : menu **Périphériques → USB** (barre de menus, VM de l'écran actif sinon sélection) et menu
  **USB** dans la barre d'outils de la fenêtre Écran : une case par appareil (cochée si connecté à la VM),
  sous-menu « Toujours connecter à cette VM », entrées grisées avec la raison en infobulle. Notification
  IOKit (branchement/débranchement) → rafraîchissement ; si un appareil connectable est branché pendant que
  la fenêtre Écran d'une VM en marche a le focus, une feuille propose « Connecter à Windows » / « Garder sur
  le Mac » avec la case « Toujours connecter cet appareil à cette VM ».
- **Ports** : les nouvelles VM ont `p2=8,p3=4` (`usb.ports = 8`) ; les VM existantes gardent 4 ports (matériel
  inchangé : `usb.ports` absent de `config.json` = 4). Voir 4.3.

## 2. Options étudiées (macOS Apple Silicon)

### 2.1 QEMU Homebrew et QEMU 3D : `usb-host` est déjà là
`qemu-system-aarch64 -device help | grep usb-host` : présent dans QEMU 11.1.4 Homebrew **et** dans
`~/.ferrovisor/qemu-3d` / `qemu-3d-next` (liés à `/opt/homebrew/opt/libusb/lib/libusb-1.0.0.dylib`, libusb
1.0.30). **`usb-redir` est absent** (pas de usbredir). Aucune reconstruction n'a donc été faite ; le QEMU
Homebrew n'a pas été touché.

### 2.2 Capturer un appareil : ce qu'exige macOS
Lu dans libusb 1.0.30 (`libusb/os/darwin_usb.c`) et `hw/usb/host-libusb.c` de QEMU :
- `usb_host_detach_kernel` (QEMU) appelle `libusb_kernel_driver_active` puis `libusb_detach_kernel_driver`
  pour chaque interface.
- `darwin_detach_kernel_driver` : si le processus a l'entitlement `com.apple.vm.device-access`, il fait
  `IOServiceAuthorize` puis `USBDeviceReEnumerate(kUSBReEnumerateCaptureDeviceMask)` ; sinon, **si
  `geteuid() != 0`, il renvoie `LIBUSB_ERROR_ACCESS`** (« USB device capture requires either an
  entitlement (com.apple.vm.device-access) or root privilege »).
- `darwin_open` / `darwin_claim_interface` ne tentent aucune capture : un appareil **sans pilote exclusif**
  s'ouvre et se réserve sans privilège.

### 2.3 Que permet la signature ad hoc ? (mesuré)
Programme C de test signé `codesign -s - --entitlements` avec `com.apple.vm.device-access` : **tué au
lancement (code 137)** par AMFI (SIP actif). L'entitlement est restreint : il demande l'approbation
d'Apple et un profil d'approvisionnement, impossible en ad hoc. Le QEMU Homebrew n'a que
`com.apple.security.hypervisor`. Conséquence : **sans root ni entitlement, le pilote macOS ne peut pas être
détaché.** Pas de `sudo` ici : le chemin privilégié n'a pas été essayé.

### 2.4 usbredir
usbredir (serveur hôte libusb + `-chardev` + `usb-redir`) déplace seulement l'endroit où vit le privilège :
le serveur hôte appelle le même libusb et subit la même contrainte de capture. Il exigerait en plus un
QEMU reconstruit avec usbredir. Il ne devient utile qu'avec un **assistant root** (voir 6) ; écarté pour
cette phase. UTM suit cette logique (usbredir/libusb de SPICE) avec des builds signés disposant de
l'entitlement ; non revérifié ici.

### 2.5 Voie retenue
`usb-host` direct, sans privilège, avec :
1. un **classement de sécurité** avant toute connexion (section 3) ;
2. une **vérification de réussite** : après `device_add`, QEMU doit avoir réservé l'appareil (propriété
   `attached`) et le journal de la VM ne doit pas contenir `libusb_claim_interface:` ; sinon l'appareil est
   retiré et l'erreur est expliquée ;
3. `--force` / l'option du cœur `force` pour tenter un appareil classé « pilote macOS » (voir 4.2).

## 3. Sécurité des appareils

Verdicts (`fv-backend::usb::eligibility`) :
- **Refusé** (jamais connecté, `--force` sans effet) : concentrateur ; clavier ou souris (interface HID
  « boot », sous-classe 1, protocole 1 ou 2 : couvre aussi les récepteurs sans fil) ; interface réseau du
  Mac portée par l'appareil (`en7` d'une carte Ethernet USB : le Mac perdrait sa connexion) ; vendeur Apple
  `05ac` (caméra, Touch ID, Bluetooth, clavier internes) sauf `--allow-apple` pour un iPhone ou un iPad.
- **Indisponible** (« pilote macOS ») : au moins une interface a un pilote (nœuds enfants dans IORegistry,
  même critère que `libusb_kernel_driver_active`) et la capture n'est pas possible (pas d'entitlement ni root,
  détecté par `codesign -d --entitlements` sur le binaire QEMU de la VM). Tentable avec `--force`.
- **Connectable** sinon.
- **Stockage** : volumes montés repérés par `mount` ; `attach` refuse tant qu'ils sont montés ; `--unmount`
  (case de confirmation dans l'app) lance `diskutil unmountDisk` sur le disque entier ; un échec de démontage
  annule tout.
- Une règle suit les mêmes contrôles (refus à la création si l'appareil est branché ; accepte un
  `vvvv:pppp` absent, sauf Apple).

## 4. Constats

### 4.1 Énumération (IOKit)
`ioreg -a -r -c IOUSBHostDevice -l` (XML) lu par un petit analyseur de plist maison (`plist.rs`, sans
dépendance), essayé sur un export de 4,5 Mo de tout l'IORegistry. Pièges rencontrés sur les vraies données :
les **interfaces** et les nœuds de pilotes (DEXT, CDC, supports) recopient `idVendor`/`idProduct` ; un appareil
est donc un nœud portant `bDeviceClass`. `has_driver` = l'interface a des enfants. Le `locationID` donne bus et
ports (`0x03220000` → `3-2.2`).

### 4.2 Essais sur `win11-test` (QEMU 3D, sans privilège)
Machine d'essai : plusieurs appareils réels branchés (dock : concentrateurs, carte Ethernet ASIX, clé USB
montée, micro, clavier sans fil, casque, deux « Billboard Device » des ports USB-C).
- `fvctl usb list` : tous classés correctement (concentrateurs et clavier refusés, carte réseau refusée
  « en7 », clé USB, micro et casque « pilote macOS », Billboard « pilote macOS »). **Aucun appareil à
  données ni clavier/souris n'a été connecté.**
- Billboard (sans données) avec `--force` : `libusb_detach_kernel_driver: -3 [ACCESS]` dans le journal (le
  refus prédit en 2.2), **mais la connexion réussit** (Windows voit « Billboard Device », port 5 à 12 Mb/s)
  car aucun pilote ne le garde en exclusif. La règle `auto add --force` le connecte automatiquement par
  QEMU, `auto remove` le rend. Le micro USB (audio + HID) s'est aussi connecté avec `--force` (même schéma :
  détachement refusé, réservation acceptée) ; rendu au Mac aussitôt, non utilisé dans Windows. Donc le
  critère « pilote présent » est volontairement prudent, mais pas toujours bloquant : `--force` permet
  d'essayer, la vérification de 2.5 retire l'appareil en cas d'échec réel.
- Clé USB virtuelle (`usb-storage` sur image de 128 Mio) : Windows voit le disque USB (« QEMU QEMU HARDDISK »),
  l'initialise et y écrit un fichier ; après `detach`, le contenu est dans l'image côté Mac.
- Arrêt de la VM avec appareils connectés : retrait propre puis extinction ACPI (10 s), appareils réels
  revenus au Mac.

### 4.3 Nombre de ports du xHCI
Constat important sur Windows 11 : avec `p2=8,p3=8`, tout appareil branché à chaud sur un port **5 à 8**
reste en « Unknown USB Device (Invalid Device Descriptor) » (cause non élucidée : ports SuperSpeed hauts du xHCI de
QEMU ou pilote Windows) ; les ports 1 à 4 fonctionnent. Avec **`p2=8,p3=4`** les ports 5 à 8 sont des ports USB 2 (haute
vitesse, 480 Mb/s) et fonctionnent. C'est la configuration retenue (`usb.ports` règle `p2` ; `p3` reste à 4).
Le clavier, la tablette et le média des outils (port 3) occupent 3 ports ; QEMU attribue les suivants en
tournant (ports 5, 6, 7… plutôt que 4). Les `usb-host` des règles sont placés **après** `usb-bot,port=3` dans
la ligne de commande (un `usb-host` réserve un port dès sa création, même sans appareil, et prenait le port 3
des outils). Changer `usb.ports` change le matériel : les instantanés à chaud déjà pris ne se rechargent plus.

### 4.4 Instantanés à chaud
`usb-host` n'est pas migrable : avec une règle ou un appareil connecté, l'instantané à chaud est refusé et
l'app propose le repli « arrêter Windows puis instantané à froid » (mécanisme existant de la phase 5a). Non
exercé en réel ici.

## 5. Intégration

- `fv-config` : `UsbConfig { ports, rules }`, `UsbRule`.
- `fv-backend` : `plist.rs`, `usb.rs` (énumération, verdicts, sélecteurs, arguments QMP), méthodes `Backend`
  `usb_attach/usb_detach/usb_list/usb_capture_support` (+ `usb_host_devices`, `usb_mounted_volumes`,
  `usb_unmount` remplaçables en test), `qemu.rs` (xHCI, règles, libération à l'arrêt).
- `fv-core` : `Manager::usb_host_report/usb_status/usb_attach/usb_attach_test_image/usb_detach/usb_rule_add/
  usb_rule_remove/set_usb_ports`, `CoreError::Usb`.
- `fv-ffi` : `usb_host_devices`, `usb_attach`, `usb_detach`, `usb_status`, `usb_rule_add/remove`.
- `fvctl usb …`. App : `UsbModel` (IOKit : `IOServiceAddMatchingNotification` sur `IOUSBHostDevice`),
  `UsbLogic` (règles et textes testés), menu et barre d'outils.

## 6. Ce qu'il faudrait pour couvrir tous les appareils (fait en phase 9b : `docs/phase-9b.md`)
Pour détacher le pilote macOS d'une clé USB, d'un casque, d'un lecteur de cartes…, il faut l'un de :
1. l'entitlement `com.apple.vm.device-access` pour QEMU : compte développeur, demande à Apple, profil
   d'approvisionnement et signature Developer ID du binaire QEMU livré dans l'app (impossible en ad hoc) ;
2. un **assistant root** (démon launchd installé avec l'approbation de l'administrateur, par exemple
   `SMAppService.daemon`) qui ouvre l'appareil avec libusb et le sert au QEMU de l'utilisateur par usbredir
   (QEMU reconstruit avec usbredir, `scripts/` dédié) ; le reste de la phase (liste, verdicts, règles, menus)
   s'y brancherait sans changement.
Hors de ces voies, ne fonctionnent que les appareils sans pilote exclusif (périphériques de développement,
ADB/DFU, dongles propriétaires, Billboard…).

## 7. À essayer avec un vrai appareil
Brancher une **clé USB vide** (aucune donnée) puis : `fvctl usb list` (attendu : « pilote macOS », volumes montés
éventuels), `fvctl usb <vm> attach <vvvv:pppp> --unmount --force`. Résultat attendu sans privilège : message
« libusb n'a pas pu réserver l'appareil » et appareil rendu au Mac, donc pas de clé visible dans Windows ; avec
un QEMU signé avec l'entitlement ou un assistant root : la clé apparaît comme disque USB dans Windows.
À vérifier aussi avec un vrai appareil connectable : règle « toujours connecter » (débrancher/rebrancher),
notification « Mac ou Windows » (fenêtre Écran au premier plan), instantané à chaud avec appareil.

## 8. Tests
- Rust : `plist` (3), `usb` backend (sélecteurs, ports, verdicts, lecture d'IORegistry, volumes, ID, arguments,
  `ioreg` réel), arguments QEMU (xHCI, règles), cœur (attache/détache, refus de sécurité, démontage, appareil
  non pris, règles persistantes, image de test, ports).
- Swift : `UsbLogicTests` (identifiants, nouveaux appareils, titres, cases grisées, démontage, invite).
