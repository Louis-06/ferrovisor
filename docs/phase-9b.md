# Phase 9b — USB complet par un assistant privilégié (usbredir)

> **USB abandonné (17b), code retiré.** Cette phase est conservée comme historique : les crates `fv-usb-helper` et `fv-usb-proto`, les méthodes `usb_*`, `fvctl usb`, le menu USB de l'app et les scripts `*-usb-helper.sh` n'existent plus (voir `docs/plan-retrait-qemu.md`, « 17b fait »).

Suite de la phase 9 (`docs/phase-9.md`). La phase 9 plafonne aux appareils **sans pilote macOS** : sans
privilège, libusb ne peut pas détacher le pilote noyau (`LIBUSB_ERROR_ACCESS`), et l'entitlement
`com.apple.vm.device-access` est tué par AMFI en signature ad hoc. La phase 9b déplace le privilège dans un
**démon root minimal**, `fv-usb-helper`, qui capture l'appareil et le sert à QEMU par le **protocole usbredir**.

**État : tout est construit et testé sans root ; l'installation (sudo) et l'essai réel avec une clé USB restent
à faire par l'utilisateur** (sections 8 et 9).

## 1. Architecture

```
 Ferrovisor (utilisateur)                  launchd                 QEMU (utilisateur)
 ┌──────────────────────┐   socket Unix   ┌──────────────────┐
 │ fvctl / app          │ ──────────────► │ fv-usb-helper    │   socketpair (usbredir)
 │  crée la socketpair  │  capture + 1 fd │ (root)           │ ◄══════════════════════► usb-redir
 │  garde le bout A     │                 │  libusb statique │   bout B reçu (SCM_RIGHTS)   (xHCI)
 │  donne A à QEMU      │ ── getfd ─────────────────────────────────────────────────────► bout A
 └──────────────────────┘   (QMP)         │  usbredirhost    │
                                          └──────────────────┘
```

1. `fvctl usb <vm> attach <appareil>` (ou l'app, ou une règle) : si l'appareil a un pilote macOS **et** que la VM est
   configurée en USB capturé (`usb.redir`) **et** que l'assistant est prêt, le cœur choisit `UsbAttachSpec::Redir` ;
   sinon, chemin `usb-host` de la phase 9 (appareils sans pilote : aucun privilège, aucun détour).
2. Le client crée une `socketpair` et envoie à l'assistant la **demande de capture** (JSON) avec le bout B joint
   (`SCM_RIGHTS`). L'assistant vérifie l'appelant, applique sa politique, ouvre l'appareil avec libusb (en root :
   détachement du pilote macOS par `USBDeviceReEnumerate(capture)`), et sert usbredir sur B avec la bibliothèque
   `usbredirhost`.
3. Le client donne le bout A à QEMU : QMP `getfd`, `chardev-add` (socket, adresse `fd`), `device_add usb-redir`
   sur le xHCI. L'identifiant du périphérique est `fvusb-x-VVVV-PPPP-BUS-PORTS` : `status`, `detach`, l'arrêt de
   la VM et l'app le gèrent comme les autres `fvusb-*`.
4. **La capture dure tant que QEMU garde son bout.** Si QEMU meurt, est tué, ou fait `device_del`, l'assistant lit
   EOF, referme `usbredirhost` (qui réattache le pilote macOS) et journalise. Aucune session ne survit à son
   QEMU, et `fvctl` n'a pas besoin de rester vivant (la capture n'est pas liée au processus client).

Ce choix (descripteur passé, pas de chemin de socket) supprime toute entrée « chemin fourni par le client » et
toute fenêtre où un autre processus pourrait se connecter au flux usbredir d'un appareil capturé.

## 2. usbredir : bibliothèque officielle ou réimplémentation Rust ?

**Choix : la bibliothèque officielle `usbredirhost`/`usbredirparser` (SPICE, 0.15.0), construite depuis les
sources et liée statiquement, appelée depuis Rust par une FFI de 12 fonctions** (`crates/fv-usb-helper/src/sys.rs`).

Pourquoi pas une réimplémentation Rust : le côté « hôte » du protocole n'est pas un simple relais d'octets ; il
gère transferts de contrôle/bulk/interruption/isochrones, flux bulk, annulations, reset, changement de
configuration/alternatives, filtres, découpage des paquets, contrôle de flux et reprise sur erreur libusb. C'est
`usbredirhost.c` (~2 500 lignes) qui s'accorde avec le côté invité de QEMU (`hw/usb/redirect.c`) depuis 2010 ; une
réécriture serait du code root neuf, non testable sans appareil ni privilège ici, avec un risque d'incompatibilité
subtile avec QEMU. Le code C reste exposé à des octets venus de l'invité Windows : c'est pourquoi (a) la version
est la plus récente (0.15.0, empreinte SHA-256 vérifiée par `build-usb-helper.sh`), (b) tout le reste du démon
(socket, authentification, politique, journal) est en Rust sans `unsafe` hors FFI, et (c) le démon s'enferme dans
un **bac à sable Seatbelt** (section 5).

Aucun binaire précompilé tiers : libusb 1.0.30 et usbredir 0.15.0 sont téléchargés en archives officielles (SHA-256
vérifiées), construites ici (`scripts/build-usb-helper.sh`). Le binaire final ne dépend que de `/usr/lib` et
`/System` (vérifié par `otool -L` dans le script de construction **et** dans l'installateur). **Aucune
bibliothèque Homebrew** n'est chargée par le démon : un dossier modifiable par l'utilisateur ne doit jamais fournir
de code à un processus root.

## 3. Le démon `fv-usb-helper`

- Crates : `fv-usb-proto` (protocole, politique, client ; pur Rust, sans privilège) et `fv-usb-helper` (démon :
  serveur, journal, bac à sable, IOKit, FFI libusb/usbredir). Sans les bibliothèques statiques, le démon se compile
  quand même (tests) mais refuse toute capture.
- Une requête JSON par connexion, **une ligne de 4 096 octets au plus**, `deny_unknown_fields`, entiers bornés par le
  typage (`u16`, `u8`). Opérations : `hello`, `list`, `capture {vid, pid, bus, ports[], vm}` (+1 fd),
  `release {id}`, `sessions`. Pas de `exec`, pas de chemin, pas de commande shell, pas de nom de fichier.
- Un appareil est désigné par `vid:pid` **et** son emplacement (`bus`, chemin de ports) ; le démon l'énumère
  lui-même avec libusb et exige exactement une correspondance (ni zéro, ni deux).
- Limites : 8 captures simultanées, une capture par appareil, 5 s pour recevoir une requête, une connexion traitée
  à la fois (le serveur ne bloque jamais plus de 5 s sur un client lent).
- launchd : `/Library/LaunchDaemons/io.github.ferrovisor.usb-helper.plist` (`root:wheel 644`, `RunAtLoad`,
  `KeepAlive`), binaire `/Library/PrivilegedHelperTools/io.github.ferrovisor.usb-helper` (`root:wheel 755`),
  arguments `--uid <installateur>`. Journal `/Library/Logs/Ferrovisor/usb-helper.log` (rotation à 1 Mio, ouvert
  `O_NOFOLLOW`, caractères de contrôle filtrés : un client ne peut pas fabriquer de fausses lignes).
- Version : `HELPER_VERSION` (version du workspace). `hello` la renvoie ; `fvctl doctor`, `fvctl usb helper` et
  l'app comparent : version différente → « mise à jour nécessaire », `install-usb-helper.sh` est idempotent et
  remplace le démon (il l'arrête d'abord, ce qui rend les appareils capturés à macOS).

## 4. Politique de refus (dans le démon, jamais déléguée au client)

`fv-usb-proto::policy::evaluate`, appliquée à `list` et à `capture`, avec des données lues par le démon (libusb pour
les descripteurs, **IOKit** pour le réseau et les supports, `getmntinfo` pour les montages ; aucun programme externe
lancé) :

| Refus | Critère |
|---|---|
| Appareils Apple | vendeur `05ac` (caméra, Touch ID, Bluetooth, clavier internes ; iPhone/iPad inclus : ils restent sur `usb-host --allow-apple`) |
| Concentrateurs | classe 9 (appareil ou interface) |
| Claviers / souris | interface HID *boot* (classe 3, sous-classe 1, protocole 1 ou 2), toutes alternatives comprises ; couvre les récepteurs sans fil |
| Cartes réseau | un nœud `IONetworkInterface` sous l'appareil dans IORegistry (`en7`…) |
| Stockage monté | un nœud `IOMedia` sous l'appareil (volumes APFS synthétisés compris) dont un disque a un volume monté (`getmntinfo`) ; le démontage est fait **côté utilisateur** (`diskutil unmountDisk`, `--unmount` / case de confirmation de l'app) avant la demande de capture |
| Inconnu | IOKit ne décrit pas l'appareil ou ses descripteurs sont illisibles : refusé (échec fermé) |

Essai réel de cette politique (assistant lancé en utilisateur, appareils de la machine) : concentrateurs, clavier
Keychron, carte AX88179B (`en7`) et clé Lexar montée (`/Volumes/NO NAME`) sont refusés avec leur raison ; micro et
casque audio (HID non *boot*) sont acceptés par la politique.

## 5. Sécurité et modèle de menace

### Ce que le démon protège
Le démon fait une seule chose privilégiée : détacher le pilote macOS d'un appareil USB **que l'utilisateur
installateur a demandé**, et le relayer. Il ne doit pas devenir : (1) une porte vers root pour un processus local,
(2) un moyen de couper le clavier, la souris, le réseau ou le disque du Mac, (3) un moyen de lire/écrire des
fichiers, (4) un relais exploitable depuis Windows.

### Défenses (dans l'ordre d'une connexion)
1. **Socket dans un dossier root** : `/var/run/ferrovisor-usb/` (`root`, `0755`, donc non modifiable par
   l'utilisateur), socket en `0600` appartenant à l'utilisateur autorisé. Pendant la création, le dossier est
   fermé (`0700`) : aucun instant où le socket aurait des droits incomplets. Un ancien socket n'est retiré que
   s'il **est** un socket (jamais un fichier ou un lien d'un autre type).
2. **Authentification côté démon** : `getpeereid` (uid de l'appelant == uid installateur, **root est refusé** comme
   client) + `LOCAL_PEERPID` → `proc_pidpath` → nom de l'exécutable ∈ {`fvctl`, `Ferrovisor`}. Les échecs sont
   journalisés (uid, pid, chemin).
3. **Authentification côté client** : le client refuse de parler si le dossier du socket n'appartient pas à root ou
   est modifiable par d'autres, si le socket est un lien, ou si `getpeereid` du serveur n'est pas root (un faux
   démon d'un processus utilisateur ne reçoit donc ni demande ni descripteur).
4. **Protocole borné** (section 3), politique de refus (section 4), descripteur joint contrôlé (`fstat` :
   socket, et un seul).
5. **Restitution automatique** : EOF sur le socket de QEMU (mort de QEMU, `device_del`, arrêt de la VM),
   débranchement physique (callback de hotplug libusb), arrêt du démon (SIGTERM : toutes les captures sont
   relâchées avant la sortie), désinstallation (le script arrête d'abord le démon).
6. **Bac à sable Seatbelt** (`sandbox_init`, après création du socket et ouverture du journal) : interdit
   `process-exec*`, `process-fork` et toute écriture hors du journal, du dossier du socket et de `/dev/null`.
   Même compromis par une faille dans usbredir/libusb (octets venus de l'invité), le démon ne peut ni lancer
   de programme ni modifier le système de fichiers. Vérifié par `sandbox-exec` avec le même profil (écriture
   hors des dossiers permis refusée, `exec` refusé) et en lançant le démon sandboxé (liste, journal, arrêt propre,
   suppression du socket). *Non vérifié en root avec un vrai appareil* (section 9).
7. **Rien de chargé depuis l'extérieur** : binaire statique (aucune dépendance hors du système, vérifié par
   l'installateur), installé `root:wheel`. L'installateur copie d'abord le binaire dans un dossier root et ne
   contrôle/installe que **la copie** (pas de course entre vérification et installation sur un fichier que
   l'utilisateur pourrait modifier).

### Attaquants et ce qui reste vrai
- **Autre processus local du même utilisateur (malveillant ou compromis).** Il a le même uid : le contrôle d'uid ne
  l'arrête pas, et le nom d'exécutable (`fvctl`/`Ferrovisor`) ne vaut que comme garde-fou contre l'accident (un
  processus peut s'appeler comme il veut ; la signature ad hoc ne donne pas d'identité vérifiable : pas d'équipe,
  pas de désignated requirement stable). **Ce qu'il peut faire** : demander la capture d'un appareil capturable
  (clé USB non montée, audio…) et lire/écrire ses données — ce qu'il peut déjà faire s'il peut lancer un programme
  qui ouvre l'appareil ; il ne peut **pas** capturer clavier, souris, concentrateurs, cartes réseau, disques
  montés ou appareils Apple, ni obtenir un shell root, ni écrire des fichiers via le démon. Aucune donnée n'est
  acceptée comme chemin ou commande. Il peut faire un déni de service local (saturer les 8 captures, capturer un
  appareil que l'utilisateur utilisait) : `fvctl usb helper` les liste, `sudo scripts/uninstall-usb-helper.sh`
  les coupe.
- **Autre utilisateur du Mac.** Refusé : le socket est `0600` au nom de l'installateur et l'uid est contrôlé.
- **Invité Windows malveillant** (il parle usbredir au démon à travers QEMU). Surface : l'analyseur de paquets
  usbredir (C, 0.15.0). Défenses : version à jour, bac à sable (pas d'exec, pas d'écriture), et l'invité n'atteint
  que l'appareil qu'on lui a donné. Un invité peut aussi « abîmer » son appareil (envoyer des commandes
  arbitraires) : c'est inhérent au passage USB.
- **Fichier remplacé avant l'installation** (app ou dépôt modifiés) : l'installateur est lancé par l'utilisateur avec
  sudo ou par l'app (autorisation administrateur : mot de passe saisi une fois) ; il fait confiance au binaire
  qu'on lui donne, comme tout programme lancé avec sudo depuis un dossier de l'utilisateur. Le bouton de l'app
  exécute le script et le binaire embarqués dans l'app ; qui peut modifier l'app peut déjà tout faire sous cet uid.
  Pour s'en prémunir : lancer soi-même `sudo scripts/install-usb-helper.sh` depuis un dépôt relu (section 8).
- **Fuite de données** : le démon ne journalise ni contenu USB ni noms de fichiers ; seulement vid:pid, emplacement,
  VM, identité de l'appelant.

### Pourquoi pas `SMAppService.daemon` (vérifié)
- Une installation par `SMAppService.daemon` lance le binaire **depuis le paquet de l'application**
  (`BundleProgram`), dossier modifiable par l'utilisateur : tout processus de l'utilisateur pourrait remplacer le
  démon root. C'est une élévation de privilèges par construction ; `/Library/PrivilegedHelperTools` (root) l'évite.
- L'enregistrement exige une app signée avec une identité et passe par l'approbation dans Réglages Système >
  Éléments de connexion ; l'app ad hoc (`codesign -dv` : `Signature=adhoc`, pas de `TeamIdentifier`) n'a pas
  d'identité sur laquelle l'approbation et la validation du démon puissent s'appuyer. Je ne l'ai pas
  enregistré (effet système), la raison de sécurité suffit.
- Retenu : **autorisation administrateur standard** (`osascript … do shell script … with administrator
  privileges`, boîte de dialogue macOS, mot de passe une fois) qui exécute `install-usb-helper.sh`.

## 5b. QEMU avec usbredir

`scripts/build-qemu-3d-d3d.sh` : nouvelle étape `usbredir` (usbredir 0.15.0 statique, SHA-256 vérifiée, installé
dans le préfixe), `--enable-usb-redir` à la configuration de QEMU, et variable `FV_3D_SEED` (copie d'un préfixe
existant dans un préfixe vide, sans modifier la source). Construit ici, **sans toucher à `~/.ferrovisor/qemu-3d-next`
ni au QEMU Homebrew** :

```
FV_3D_PREFIX=~/.ferrovisor/qemu-3d-usb FV_3D_SEED=~/.ferrovisor/qemu-3d-next \
    scripts/build-qemu-3d-d3d.sh usbredir qemu launcher
```

Résultat : `~/.ferrovisor/qemu-3d-usb/bin/qemu-system-aarch64-d3d` (QEMU 11.1.4 identique à celui de la 3D + le
périphérique `usb-redir`, même entitlement `com.apple.security.hypervisor`, 430 Mo). `-device help` liste
`usb-redir` ; `qemu-3d-next` n'a pas changé (même date de fichier).

**Choix du QEMU** (`ResolvedTools::qemu_for_vm`) : une VM dont `usb.redir` est vrai démarre avec ce QEMU (erreur
claire s'il n'est pas construit : `FV_QEMU_USB` ou `fvctl usb <vm> redir off`) ; toutes les autres gardent leur
QEMU actuel. Réglage : `fvctl usb <vm> redir on|off` (VM arrêtée) ou, dans l'app, case « Capturer les appareils avec
pilote macOS (assistant) » du menu USB (VM arrêtée). Défaut : **désactivé**, donc aucune VM existante ne change.
Pourquoi un réglage et non « dès que l'assistant est installé » : un `usb-redir` ne se branche qu'à chaud sur un
QEMU qui l'a, et on ne change pas le QEMU d'une VM sans que l'utilisateur le demande. Une VM en marche sur l'autre
QEMU reçoit : « cette VM tourne avec un QEMU sans usbredir : activez l'USB capturé … puis redémarrez ».

## 6. Intégration

- `fv-config` : `usb.redir`. `fv-backend` : `UsbAttachSpec::Redir`, `UsbAttachedKind::Redir`, `attach_redir`
  (qom-list-types → capture → `getfd` → `chardev-add` → `device_add`, annulation à chaque échec), `qmp::
  execute_with_fd`, `Tools::qemu_usb`, `CaptureSupport.via_helper`, `Backend::usb_helper_state`.
- `fv-core` : `usb_attach`/`usb_rule_add` choisissent Redir si `via_helper` et l'appareil a un pilote ;
  `usb_apply_rules` (capture les appareils de règle avec pilote ; appelé au démarrage de la VM et, par l'app, à
  chaque branchement) ; `set_usb_redir`.
- **Règles « toujours connecter »** : pour une VM `redir`, le `-device usb-host` d'une règle n'est plus émis si
  l'appareil est déjà branché **avec** pilote macOS (il échouerait) ; l'appareil est capturé après le démarrage
  par `usb_apply_rules`. Un appareil de règle **absent** garde le `usb-host` (connexion à chaud si sans pilote).
  Limite : un appareil avec pilote branché *plus tard* n'est capturé que par un client vivant (l'app, qui
  appelle `usb_apply_rules` à chaque notification IOKit, ou `fvctl usb <vm> auto apply`). Sans l'app ouverte,
  seuls le démarrage de la VM et ces commandes captent ces appareils.
- `fvctl` : `fvctl usb helper` (état, version, captures), `fvctl usb <vm> redir on|off`, `fvctl usb <vm> auto apply`,
  `status` (USB capturé, capture possible), `fvctl doctor` (QEMU usbredir et assistant, facultatifs).
- `fv-ffi`/app : `usb_helper_info`, `usb_set_redir`, `usb_apply_rules` ; `UsbModel` (état, installation, case
  de la VM) ; menu USB et menu de la fenêtre Écran inchangés, plus : ligne d'état de l'assistant, « Installer /
  Mettre à jour l'assistant USB… » (si non prêt), case « Capturer … ». `build-app.sh` embarque le binaire et les
  scripts dans `Contents/Resources/usb-helper/` si `scripts/build-usb-helper.sh` a été lancé.

## 7. Ce qui a été essayé sans root (résultats)

- Essai de bout en bout du relais avec un **vrai appareil** (Billboard 05e3:0f01, seul sans pilote exclusif),
  l'assistant lancé en utilisateur et le **vrai QEMU usbredir** (VM `virt` nue, sans OS) : `capture` accepté →
  `getfd` + `chardev-add` (adresse `fd`) + `device_add usb-redir` ; poignée de main usbredir complète
  (`Peer version: Ferrovisor fv-usb-helper`, `ep` info, « attaching full speed device 05e3:0f01 … class 11 »),
  `attached = true`, `info usb` ; puis **mort de QEMU** → « QEMU a fermé la connexion », « appareil rendu à macOS »,
  session retirée ; et `device_del` → session retirée. (Le chardev est libéré par QEMU avec le périphérique.)
- Même flux via le **vrai `fvctl`** sur `win11-test` démarrée avec le QEMU usbredir (`redir on`) : état, `list`,
  verdicts ; `attach` d'un micro (pilote macOS) → l'assistant (non root) répond « libusb n'a pas pu réserver
  l'appareil (… LIBUSB_ERROR_ACCESS) », rien ne reste branché, le micro n'a pas été touché ; avec un faux assistant
  Python : la demande reçue est correcte (`vid pid bus ports vm`), QEMU reçoit le descripteur, `usb-redir` est créé
  et listé (`fvusb-x-3142-0068-3-1_4_1`), puis retiré et le bout de QEMU fermé à l'échec de connexion. `win11-test`
  arrêtée (arrêt forcé : Windows n'avait pas fini de démarrer), `redir` remis à `off`.
- Constat : **écran verrouillé** → macOS retire les Billboard de libusb (`UsbUserClientEntitlementRequired =
  com.apple.developer.usb.billboard`, exception « unlocked ») ; les essais avec appareil réel doivent se faire
  session déverrouillée.
- Tests automatiques : `fv-usb-proto` (9 : protocole strict, politique, SCM_RIGHTS, identité du pair), `fv-usb-helper`
  (21 : serveur avec faux appareils — liste, capture, libération par fermeture côté QEMU, `release`, refus de
  politique, requêtes malformées/hostiles, ligne démesurée, descripteur non socket, limite de sessions,
  mauvais exécutable, client qui refuse un serveur non root / un dossier modifiable, arrêt qui relâche tout et
  supprime le socket, droits 0600/0755 ; journal : filtrage, lien refusé, rotation ; bac à sable avec
  `sandbox-exec` ; IOKit/getmntinfo), `fv-backend` (ids, JSON QMP, `getfd` avec descripteur, QEMU usbredir),
  `fv-core` (attache via l'assistant, règles, `usb_apply_rules`, `set_usb_redir`), Swift (`UsbLogicTests` :
  textes d'installation, citation shell, source AppleScript).

## 8. Installation, mise à jour, désinstallation

Construction (utilisateur, sans sudo) :

```
scripts/build-usb-helper.sh
FV_3D_PREFIX=~/.ferrovisor/qemu-3d-usb FV_3D_SEED=~/.ferrovisor/qemu-3d-next \
    scripts/build-qemu-3d-d3d.sh usbredir qemu launcher      # déjà fait ici
```

Installation (administrateur, une fois) :

```
sudo scripts/install-usb-helper.sh
```

(l'uid autorisé est celui de `sudo`, `SUDO_UID` ; `--uid N` pour un autre). Ou, dans l'app construite après
`build-usb-helper.sh` : menu USB > « Installer l'assistant USB… » (boîte macOS, mot de passe).
Mise à jour : relancer la même commande (version différente → « mis à jour : A -> B »).
Désinstallation : `sudo scripts/uninstall-usb-helper.sh` (`--purge-logs` pour le journal). Le script d'installation
vérifie sur une copie root : Mach-O arm64, aucune dépendance hors `/usr/lib` et `/System`, `--version`
lisible, usbredir lié ; puis installe, génère le plist, `launchctl bootstrap` + `kickstart`, attend le socket.

## 9. Plan d'essai réel (après installation, session déverrouillée)

1. `fvctl usb helper` → « installé et prêt (version 0.1.1) » ; `fvctl doctor` : lignes « QEMU usbredir » et
   « assistant USB root » ok ; `tail /Library/Logs/Ferrovisor/usb-helper.log` : « démarrage v0.1.1 (euid 0 …) »,
   « bac à sable actif ».
2. Brancher une **clé USB vide** (aucune donnée). `fvctl usb list` : `connectable` après activation de l'étape 3 ;
   sa carte `/Volumes/…` est listée comme montée.
3. `fvctl usb win11-test redir on` (VM arrêtée) puis `fvctl start win11-test` ; attendre le bureau Windows.
4. `fvctl usb win11-test attach <vvvv:pppp ou bus-ports> --unmount` : la clé est démontée du Mac puis capturée.
   Attendu dans Windows : un disque USB apparaît ; `usb-helper.log` : « capture cap-1 … pour la VM win11-test »,
   `fvctl usb win11-test status` : `fvusb-x-… connecté`, `fvctl usb helper` : la capture.
5. Vérifier la **restitution** : `fvctl usb win11-test detach <…>` (la clé revient sur le Mac, volume remonté par
   macOS), puis re-`attach`, puis `fvctl stop win11-test` → la clé revient ; puis re-`attach` et **tuer QEMU**
   (`kill` de son pid, VM `win11-test` seulement) → `usb-helper.log` : « QEMU a fermé la connexion … rendu à macOS ».
6. Refus à vérifier dans le journal et `fvctl usb list` : clavier, souris, hub, carte réseau, disque monté.
7. Règle « toujours connecter » : `fvctl usb win11-test auto add <clé>`, arrêt/démarrage de la VM, vérifier la
   capture au démarrage ; débrancher/rebrancher la clé VM en marche (avec l'app ouverte : capture à la notification ;
   sinon `fvctl usb win11-test auto apply`).
8. Menu de l'app (reconstruite) : état de l'assistant, case « Capturer… », cases d'appareils ; invite « Mac ou Windows ».
9. Mise à jour : après un nouveau `build-usb-helper.sh`, relancer l'installateur (« mis à jour »), `fvctl usb helper`.
10. Désinstaller : `sudo scripts/uninstall-usb-helper.sh` ; `fvctl usb helper` → « non installé ».

Points à confirmer sur matériel réel (impossibles à vérifier sans root) : le détachement du pilote de stockage
(`USBDeviceReEnumerate(capture)` par libusb, comportement connu sous root), la restitution du pilote après
`usbredirhost_close`, le comportement du bac à sable pendant une vraie capture (si une capture échoue avec
« Operation not permitted » dans le journal, relancer le démon avec `--no-sandbox` ajouté au plist pour
confirmer), et la détection de débranchement à chaud sous root.

## 9b. Premier essai réel (2026-12-13) : échec de capture, diagnostic (assistant 0.1.1)

**Constat** (clé Lexar `21c4:0809`, FAT32 démontée) : `usbredirhost: could not claim interface 0
(configuration 1): LIBUSB_ERROR_OTHER`, puis macOS remonte le volume. Le journal de l'assistant ne disait rien de
plus : les messages de libusb partaient sur stderr (`/dev/null`).

**Ce que montre le journal unifié du système** (`log show --start … --predicate 'process == "io.github.ferrovisor.usb-helper"
OR eventMessage CONTAINS "iokit-open-service"'`), à 13:40:08 :
1. `IOUSBHostUserClient::start: unlock exception granted` : root peut ouvrir l'**appareil** (hubs et clé) ;
2. `IOUSBMassStorageDriver … detected termination of interfaceNub` : **le détachement a réussi** (la clé est
   capturée, le pilote de stockage est parti) ;
3. dix millisecondes plus tard : `Sandbox: System Policy: io.github.ferrovisor.usb-helper(pid) deny(1)
   iokit-open-service IOUSBHostInterface` : **le système refuse au démon l'ouverture de l'interface**. Ce n'est
   pas notre profil Seatbelt (`(allow default)` ; l'étiquette est « System Policy », et un processus utilisateur
   soumis au même profil réserve sans problème une interface, vérifié sur un Billboard 05e3:0f01) ;
4. libusb traduit ce refus en `LIBUSB_ERROR_OTHER` (`darwin_to_libusb` : tout code inconnu), `usbredirhost`
   échoue, `usbredirhost_release` réattache (`terminateDevice: … reset API call`), macOS remonte la clé.

Lecture de `darwin_usb.c` : avec l'entitlement `com.apple.vm.device-access`, `darwin_detach_kernel_driver` appelle
`IOServiceAuthorize(service, kIOServiceInteractionAllowed)` (« déterminer si cette application est autorisée à
invoquer `IOServiceOpen` pour ce service ») puis recharge l'appareil ; **pour root sans entitlement il ne le fait
pas**. L'hypothèse de travail est donc : le noyau exige une autorisation (ou l'entitlement) pour ouvrir
`IOUSBHostInterface` d'un appareil capturé, et root seul ne suffit pas pour les interfaces. Non prouvée : elle
demande l'essai root ci-dessous. Le détachement explicite avant `claim` ne change rien au refus (`usbredirhost`
appelle déjà `libusb_detach_kernel_driver` via l'auto-détachement) ; il est fait explicitement pour en voir le code.

**Ce que fait l'assistant 0.1.1** :
- journal lisible (0644 ; le démon et l'installateur corrigent le 0600) ;
- journal libusb détaillé (niveau débogage, rappel de log du contexte, 300 lignes au plus par capture) et
  usbredir (informations de la phase de réservation, 60 lignes au plus) dans `usb-helper.log`, puis retour au
  niveau « avertissement » pour la session ;
- séquence de capture : état IOKit des interfaces → `IOServiceAuthorize` (sans interaction, puis avec
  interaction = invitation à l'utilisateur de la session si le système refuse) → `libusb_open` →
  `libusb_kernel_driver_active(0)` → `libusb_detach_kernel_driver(0)` explicite → `IOServiceOpen` d'essai sur chaque
  interface (code du système) → `usbredirhost_open_full` ;
- **la cause remonte au client** : l'erreur de `fvctl usb … attach` contient les derniers messages usbredir et
  libusb, le code d'`IOServiceOpen` par interface, et une mention « le système refuse l'ouverture de
  l'interface » si c'est le cas (900 octets au plus) ;
- **restitution garantie** : à la fin d'une session ou d'une capture échouée, l'assistant vérifie par IOKit que le
  pilote macOS est revenu (4 s) ; sinon il réénumère l'appareil dans un contexte libusb neuf
  (`libusb_reset_device` avec compteur de captures à zéro), vérifie encore, et journalise « ATTENTION … débranchez
  puis rebranchez » en dernier recours. (Le compteur `capture_count` de libusb ne repart de zéro qu'à la
  réénumération ; un détachement en trop le laisse positif.)

**Commande de diagnostic** (utilisateur autorisé, exécutable `fvctl`, mêmes refus que la capture : clavier, disque
monté, Apple…) :

```
fvctl usb <vm> detach …            # (si l'appareil est capturé)  ; démonter le volume avant : diskutil unmountDisk
fvctl usb helper diagnose 21c4:0809 [bus-ports]
```

Elle exécute, sans transfert de données ni écriture sur le support : 1. interfaces vues par IOKit ; 2.
`IOServiceOpen` avant capture ; 3. `IOServiceAuthorize` ; 4. `libusb_open` ; 5. `kernel_driver_active` ; 6.
`detach_kernel_driver` ; 7. interfaces et `IOServiceOpen` après capture ; 8. `claim_interface` de chaque interface
puis `release` (en cas d'échec : même demande avec l'identité de l'utilisateur pour ce seul fil,
`pthread_setugid_np`, pour savoir si le refus tient à l'uid 0) ; 9. `attach_kernel_driver` ; 10. restitution
vérifiée. Le rapport (3 Ko au plus) s'affiche dans `fvctl` ; le détail complet est dans le journal.

**Avec et sans bac à sable** : le bac à sable est irréversible une fois appliqué, un diagnostic « sans » exige donc
un démon lancé sans : `sudo scripts/install-usb-helper.sh --no-sandbox` (écrit `--no-sandbox` dans le plist ; le
journal dit « bac à sable désactivé » et le rapport « bac à sable inactif »). Relancer sans l'option le rétablit.

## 10. Limites connues

- Appareils Apple : jamais capturés par l'assistant (iPhone/iPad : `usb-host --allow-apple` s'ils s'y prêtent).
- Un seul client est servi à la fois (requêtes brèves) ; 8 captures maximum.
- Instantanés à chaud : `usb-redir` n'est pas migrable, comme `usb-host` (repli par arrêt de la VM, phase 5a).
- Le démontage des volumes reste `diskutil unmountDisk` côté utilisateur (l'API DiskArbitration n'a pas été
  nécessaire : la commande ne demande pas de privilège et la politique du démon revérifie les montages).
- Le nom d'exécutable de l'appelant n'est pas une identité cryptographique (signature ad hoc) : voir section 5.

## Conclusion de l'essai réel (2026-12-13)

Diagnostic `fvctl usb helper diagnose 21c4:0809` (clé Lexar, démon root v0.1.1), identique avec et sans
bac à sable : le détachement du pilote macOS réussit, mais macOS refuse ensuite toute ouverture de
l'interface (`IOServiceOpen` → `kIOReturnNotPermitted`, `IOCreatePlugInInterfaceForService` → « out of
resources », `IOServiceAuthorize` → `kIOReturnBadMessageID`), en root comme sous l'uid de l'utilisateur.
Cause : la politique système de macOS 27 réserve l'accès aux interfaces d'un appareil capturé aux
processus portant l'entitlement restreint `com.apple.vm.device-access` (délivré par Apple, incompatible
avec la signature ad hoc). **Un démon root ne contourne pas cette règle.** La restitution à macOS a
fonctionné à chaque fois.

Conséquence : les appareils pilotés par macOS (stockage, audio, HID, réseau) ne passent pas dans
l'invité sans un profil de provisionnement Apple. Les appareils sans pilote macOS passent par
`usb-host` (phase 9). Le démon est conservé dans le dépôt pour le jour où Ferrovisor serait signé avec
l'entitlement ; son installation n'est pas recommandée en l'état (aucun gain, surface root inutile).
