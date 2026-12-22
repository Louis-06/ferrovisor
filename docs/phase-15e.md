# Phase 15e : ponts, hôte seul et assistant réseau privilégié

Cinquième lot de l'étape 15 (`docs/conception-reseau.md`). Deux nouveaux types de réseau, qui exigent un privilège :

- **Pont** : les VM sont sur le réseau réel d'une interface du Mac (Wi-Fi, Ethernet, **Ethernet USB**) et en reçoivent
  leur adresse. `fv-netd` ne fait ni DHCP, ni DNS, ni NAT (passerelle inerte) ; pare-feu de carte, qualité du lien, câble
  débranché, statistiques et capture s'appliquent comme sur les autres réseaux.
- **Hôte seul** : une vraie interface côté Mac (vmnet, mode hôte). Le Mac joint les VM directement, sans Internet. DHCP de
  vmnet (adresses données par vmnet, pas par `fv-netd`).

**État : tout est construit et testé sans privilège. L'installation (sudo) et les essais réels restent à faire par
l'utilisateur** (sections 6 et 7). Rien n'a été installé, aucun réglage réseau du Mac n'a été modifié.

## 1. Pourquoi un assistant

La sonde de faisabilité (`tools/net-probe`, lancée en root le 2026-12-17 sur macOS 27.2.1) a montré : vmnet fonctionne en
root **sans entitlement** (partagé, hôte seul, pont) ; pont sur `en7` (Ethernet USB) : offre DHCP reçue ; pont sur `en0`
(Wi-Fi) : interface ouverte, trames reçues, mais pas d'offre DHCP en 6 s (non concluant). Sans root, vmnet répond 1001.
Le privilège est donc isolé dans un démon root minimal, `fv-net-helper`, sur le modèle de l'assistant USB (`docs/phase-9b.md`).

## 2. Architecture

```
 fv-netd (utilisateur)                       launchd (root)
 ┌──────────────────────┐  socket Unix     ┌───────────────────────┐
 │ réseau Pont / Hôte   │ ───────────────► │ fv-net-helper         │
 │ seul : un « uplink » │  open_bridge /   │  vérifie l'appelant   │      vmnet.framework
 │ = port du commutateur│  open_host_only  │  applique la politique│ ◄══► (ou /dev/bpfN)
 │ L2 + cartes des VM   │  + 1 fd          │  relais de trames     │      interface du Mac
 │ (pare-feu, lien, …)  │ ◄══ SOCK_DGRAM ══►  (un fil par interface)│
 └──────────────────────┘  (socketpair, 1 trame par datagramme)     
```

1. Quand la première carte d'une VM est attachée à un réseau Pont ou Hôte seul, `fv-netd` crée une `socketpair`
   `SOCK_DGRAM`, envoie un bout à l'assistant (`SCM_RIGHTS`) avec la demande (`open_bridge {interface, bpf_fallback,
   label}` ou `open_host_only {subnet, label}`) et garde l'autre bout comme port « uplink » (numéro 0) du commutateur du
   réseau. Les trames venues du réseau réel entrent dans le commutateur (capturées : sens « réseau réel »), celles des VM
   à destination inconnue ou de diffusion sortent par l'uplink.
2. **La durée de vie de l'interface est celle du bout de `fv-netd`.** Si `fv-netd` ferme (arrêt à vide, plantage), l'assistant
   voit `ECONNRESET`, referme vmnet (`vmnet_stop_interface`) ou le BPF et journalise. Aucune interface ne survit à son
   client. Un `close {id}` explicite existe aussi.
3. Si l'assistant disparaît (mise à jour, plantage), `fv-netd` marque l'interface « déconnectée » (visible dans
   `fvctl network show` et l'app) et la rouvre toutes les 3 s tant que des cartes sont connectées.
4. **Réseau utilisable seulement si l'assistant est installé et répond.** Sinon l'attache de la carte échoue (donc le
   démarrage de la VM) avec : « assistant réseau non installé (sudo scripts/install-net-helper.sh) : … Installation :
   « Installer l'assistant réseau… » (fenêtre Réseaux de l'app) ou `fvctl net-helper install-command` ». Les réseaux
   Partagé, Interne et Isolé n'appellent jamais l'assistant (test).

Code : `crates/fv-helper-common` (transport JSON + descripteur, journal, bac à sable, socket protégé, vérification de
l'appelant, **partagés avec l'assistant USB**, qui les réutilise désormais), `crates/fv-net-proto` (protocole, politique,
client), `crates/fv-net-helper` (démon : `server`, `relay`, `sys` + `csrc/shim.c`, `bpf`), `crates/fv-net/src/uplink.rs`
(fournisseur d'interface, état, liste des interfaces physiques) et `daemon.rs` (port uplink du commutateur).

### FFI vmnet : un shim C d'environ 200 lignes (remplacé par du Rust pur à l'étape 19i, voir `docs/phase-19i.md`)

L'API vmnet repose sur des blocs Objective-C. Les crates `block2`/`dispatch2` ne sont pas dans `Cargo.lock` : plutôt
que d'en ajouter, `crates/fv-net-helper/csrc/shim.c` (compilé par `build.rs` avec le `cc` de Xcode, aucun téléchargement)
expose huit fonctions C (`fvv_open`, `fvv_read`, `fvv_write`, `fvv_close`, `fvv_wake_fd`, `fvv_drain`,
`fvv_iface_class`, `fvv_iface_mac`). Le callback `VMNET_INTERFACE_PACKETS_AVAILABLE` écrit un octet dans un tube que le fil
de relais surveille avec `poll` (le tube est vidé à chaque tour ; une lecture est aussi tentée à chaque tour, au cas où
un événement serait manqué). Résultat de démarrage alloué sur le tas (le callback tardif n'écrit jamais dans une pile
morte), délai de 10 s. Tout le reste est en Rust.

## 3. Modèle de menace de l'assistant

**Ce que fait le démon, et rien d'autre** : ouvrir une interface vmnet (pont sur une interface physique, ou hôte seul)
ou BPF pour le compte de `fv-netd`, et relayer des trames sur un socket reçu. Il n'exécute aucune commande, ne lit ni
n'écrit de fichier choisi par un client, ne modifie aucun réglage du Mac (pas de `networksetup`, pas de route).
Il ne doit pas devenir : (1) une porte vers root, (2) un moyen de couper la connexion du Mac, (3) un espion du réseau,
(4) un relais exploitable depuis Windows.

### Défenses (dans l'ordre d'une connexion)

1. **Socket dans un dossier root** `/var/run/ferrovisor-net/` (`root`, `0755`), socket `0600` appartenant à l'utilisateur
   installateur ; dossier fermé (`0700`) pendant la création ; un ancien socket n'est retiré que s'il est un socket
   (`fv_helper_common::sock::bind_private_socket`, même code que l'assistant USB).
2. **Appelant** : `getpeereid` (uid == uid installateur ; **root refusé** : `--uid 0` est rejeté au démarrage) +
   `LOCAL_PEERPID` → `proc_pidpath` → nom de l'exécutable. Par opération : **seul `fv-netd` peut ouvrir ou fermer** une
   interface ; `fv-netd`, `fvctl`, `Ferrovisor` (et le binaire installé de l'assistant lui-même, pour `--selftest`)
   peuvent `hello`, `interfaces`, `links`. Les refus sont journalisés (uid, pid, chemin). Limite connue, identique à
   l'assistant USB : le nom d'exécutable est une défense en profondeur ; **un processus de l'utilisateur qui s'appellerait
   `fv-netd` passerait**. La barrière réelle est l'uid. Conséquence assumée : tout code tournant sous votre compte peut
   demander un pont, donc envoyer et recevoir des trames sur le réseau de l'interface choisie (comme le ferait vous-même
   avec `sudo`). Il n'obtient pas root et ne peut pas viser une interface non physique.
3. **Client** : `fv-netd` refuse de parler si le dossier du socket n'appartient pas à root ou est modifiable par d'autres,
   si le socket est un lien, ou si le serveur n'est pas root : un faux démon d'un processus utilisateur ne reçoit ni
   demande ni descripteur.
4. **Protocole borné** : une requête JSON par connexion, 4 096 octets au plus, `deny_unknown_fields`, types stricts.
   Opérations : `hello`, `interfaces`, `links`, `open_bridge`, `open_host_only`, `close`. Aucun chemin, aucune commande.
5. **Politique d'interface, lue par le démon** (jamais confiée au client) : le nom doit être `en` + 1 à 3 chiffres
   (refuse `lo0`, `utun*`, `bridge*`, `awdl0`, `llw0`, `gif0`, `vmenet*`, tout caractère inattendu), l'interface doit exister
   et être de type Ethernet (`IFT_ETHER`) ; le démon distingue Wi-Fi (`SIOCGIFMEDIA`) et filaire. Une interface ne peut être
   ouverte qu'une fois. **Hôte seul** : sous-réseau `/24` privé (10/8, 172.16/12, 192.168/16) qui **ne recouvre aucun
   réseau déjà présent sur le Mac** (lu par `getifaddrs`), un seul usage par sous-réseau.
6. **Limites** : 4 interfaces ouvertes au plus, 5 s pour envoyer la requête, une connexion traitée à la fois, trames de
   65 536 octets au plus en lecture, plus grandes que le `max_packet` de l'interface : perdues et comptées ; tampons
   pleins : perte comptée (jamais de mémoire qui croît).
7. **Descripteur joint contrôlé** : exactement un, `fstat` = socket, `SO_TYPE` = `SOCK_DGRAM`, famille `AF_UNIX` ;
   tout autre (fichier, socket de flux, plusieurs) est refusé, et les descripteurs joints à une autre requête sont fermés
   sans usage.
8. **Bac à sable Seatbelt** posé une fois le socket et le journal ouverts : ni `exec`, ni `fork`, écritures limitées au
   journal, au dossier du socket, à `/dev/null` et `/dev/bpf[0-9]+`. Si le bac à sable ne peut pas être posé, le démon
   **s'arrête** (contrairement à l'assistant USB, qui continue). `hello` rapporte `sandboxed` ; `fvctl net-helper status` et
   l'app l'affichent.
9. **Journal** `/Library/Logs/Ferrovisor/net-helper.log` (rotation 1 Mio, `O_NOFOLLOW`, caractères de contrôle filtrés).
10. **Binaire** : dépendances limitées à `/usr/lib` et `/System` (vérifié par `otool` à la construction **et** à
    l'installation, sur la copie faite par root), aucune bibliothèque Homebrew ; aucune crate nouvelle (les seules
    dépendances sont `libc`, `serde`, `serde_json` déjà dans le projet).

### Ce que l'assistant ne peut pas faire
Lancer un programme, écrire ailleurs que dans son journal et son socket, ouvrir autre chose qu'une interface `enN`
physique, servir un autre utilisateur ou root, garder une interface quand `fv-netd` a fermé, changer un réglage réseau du
Mac. Effets de bord inévitables **de vmnet lui-même**, pas de l'assistant : en pont, macOS crée une interface `bridge100`
dont l'interface physique devient membre ; en hôte seul, macOS crée une interface avec une adresse (début de plage) pour le
Mac ; elles disparaissent quand l'interface vmnet est refermée.

### Repli BPF (option, `bpf_fallback`)
`fvctl network create nom --type bridge --interface en7 --bpf-fallback` (ou la case de l'app). Utilisé **seulement** si vmnet
échoue, **seulement sur l'Ethernet filaire** (le Wi-Fi est refusé : la carte rejette les trames d'adresse étrangère).
Limites : le Mac ne voit pas les trames de ses VM (une trame écrite part sur le câble, elle n'est pas rendue à la pile du
Mac : le Mac ne joint pas ses VM en BPF) ; la carte est en mode promiscuité, mais **le démon ne transmet à `fv-netd` que la
diffusion, la multidiffusion et les trames adressées à une adresse MAC vue en source d'une trame envoyée par une VM**
(64 adresses au plus) : `fv-netd` ne voit jamais le reste du trafic du segment. Le message `Open` indique le moteur
employé (`vmnet` ou `BPF`).

## 4. Commandes

```
fvctl net-helper status                       # état (code 1 si pas prêt) ; --json
fvctl net-helper install-command [--no-sandbox]   # AFFICHE la commande sudo (ne lance jamais sudo)
fvctl net-helper uninstall-command [--purge-logs]
fvctl net-helper interfaces                   # interfaces physiques, « USB » repéré (lecture seule)
fvctl network create lab-usb --type bridge --interface en7 [--bpf-fallback]
fvctl network create h --type host-only [--subnet 10.77.0.0/24]
fvctl network show lab-usb                    # état de l'interface (moteur, MAC, MTU, plage, compteurs)
```
(`--kind` reste accepté comme synonyme de `--type`.)
**Adaptateur dédié** : un réseau Pont sur un adaptateur USB (détecté par IOKit : l'interface a un `IOUSBHostDevice` parmi
ses parents, sinon le nom matériel de `networksetup -listallhardwareports` contient « USB » ; lecture seule). Il est signalé
« Ethernet USB » dans `fvctl net-helper interfaces` et dans l'app, qui le propose en premier et ne propose jamais par défaut
l'interface qui porte la route par défaut du Mac. Conseil : adaptateur sans configuration réseau côté Mac.

Pare-feu : sur un Pont ou un Hôte seul il n'y a pas de passerelle Ferrovisor, donc seuls « tout autoriser » et « coupé »
existent ; les règles personnalisées restent possibles. Pas de redirections de ports, de réservations DHCP, de sortie par
VPN/proxy sur ces réseaux (refus explicite).

App (fenêtre Réseaux) : création de réseaux Pont (menu des interfaces avec nom lisible, « Ethernet USB »), Hôte seul, état
de l'assistant, **« Installer l'assistant réseau… »** (explique ce que fait l'assistant, puis lance le script embarqué par
`osascript … with administrator privileges` : macOS affiche sa demande de mot de passe, l'utilisateur le tape lui-même)
et « Désinstaller… ». Seuls le script et le binaire situés dans les Ressources de l'app sont lancés.

## 5. Fichiers

`crates/fv-helper-common`, `crates/fv-net-proto`, `crates/fv-net-helper` (+ `csrc/shim.c`, `build.rs`),
`crates/fv-net/src/{uplink,def,daemon,gateway,capture,proto}.rs`, `crates/fv-core/src/network.rs`, `crates/fvctl`,
`crates/fv-ffi/src/network.rs`, `app/Sources/FerrovisorKit/NetworkLogic15e.swift`, `app/Sources/Ferrovisor/{NetworkModel,
NetworksWindow}.swift`, `scripts/{build,install,uninstall}-net-helper.sh`, `scripts/build-app.sh` (embarque
`Contents/Resources/net-helper/`).

## 6. Installation (par l'utilisateur, après relecture)

```
scripts/build-net-helper.sh
sudo scripts/install-net-helper.sh --binary target/release/fv-net-helper
fvctl net-helper status
```
Le script : copie le binaire dans un dossier root, vérifie arm64 + dépendances + version + shim vmnet sur la copie, installe
`/Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper` et `/Library/LaunchDaemons/io.github.ferrovisor.net-helper.plist`
(`--uid <installateur>`), charge launchd, attend le socket, puis lance `--selftest` **sous l'utilisateur** (un `hello` de
bout en bout). Retrait : `sudo scripts/uninstall-net-helper.sh [--purge-logs]`. `--no-sandbox` : installation de
diagnostic si vmnet échoue sous le bac à sable.

## 7. Vérifié sans privilège, et à valider après installation

Vérifié : protocole strict (requêtes malformées, champs inconnus, trop long), politique d'interface et de sous-réseau,
appelant (uid, exécutable, par opération), descripteurs invalides, limites, relais de trames dans les deux sens avec un faux
vmnet (trame trop grande perdue, compteurs), fermeture par le client, `close`, arrêt propre, repli BPF (conditions),
filtrage BPF des trames, profil de bac à sable, `fv-netd` avec un faux assistant (pont : diffusion, unicast, trafic entre
VM non fuité, pare-feu, câble, capture, compteurs, perte de l'assistant et réouverture ; hôte seul ; assistant absent),
tests Swift. Le binaire lancé **en utilisateur** sous bac à sable répond au protocole, refuse `lo0`, le Wi-Fi en BPF et un
sous-réseau recouvrant le Wi-Fi, et échoue proprement sur vmnet (code 1001). L'installateur lancé sans root s'arrête
net. Rien de privilégié n'a été essayé (ni sudo, ni launchctl, ni osascript administrateur).

À valider après installation :
- vmnet **sous le bac à sable** (non testable sans root) : si `open` échoue avec le bac à sable actif alors que la sonde
  fonctionnait, réinstaller avec `--no-sandbox` pour comparer, et signaler l'écriture refusée (journal système).
- Pont sur `en7` (Ethernet USB) : une VM obtient une adresse du réseau 10.30.111.0/24 ; pare-feu, capture, statistiques.
- **Pont Wi-Fi (`en0`) : encore à confirmer.** La sonde n'a pas reçu d'offre DHCP en 6 s (point d'accès qui refuse les MAC
  étrangères, ou DHCP lent). Ne pas compter dessus ; un adaptateur Ethernet USB est la voie sûre.
- Hôte seul : la plage donnée à vmnet (`.1`–`.254`, masque 255.255.255.0) : confirmer que le Mac prend `.1`, que les VM
  reçoivent une adresse et que le Mac les joint ; l'adresse réellement attribuée est affichée dans `network show`.
- Plusieurs VM sur un même pont : vmnet en mode pont doit accepter plusieurs adresses MAC (non vérifié).
- Débit (`iperf`) : un fil de relais par interface, un datagramme par trame ; la limite `net.local.dgram.maxdgram` de macOS
  (2 048 par défaut) borne la taille des trames : pas de trames « jumbo » ni de gros segments (TSO) sur ces réseaux.
- Redémarrage de l'assistant avec une VM en marche : l'interface se rouvre seule (≤ 3 s).

## 8. Limites
- Une interface vmnet par réseau, partagée par toutes ses VM (une seule adresse MAC côté vmnet).
- Pas de VLAN, pas d'IPv6 géré par Ferrovisor (le réseau réel s'en occupe en pont).
- Le Mac joint ses VM en pont vmnet ; pas en BPF.
- Hôte seul : pas de DNS `nom.ferrovisor` (il vient de la passerelle Ferrovisor, absente ici).
- Le mode « partagé » de vmnet n'est pas utilisé : le NAT de `fv-netd` couvre ce besoin sans privilège.
