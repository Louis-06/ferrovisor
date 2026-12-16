# Phase 15a : réseau avancé, premier lot (`fv-net` + `fv-netd`)

Étape 15a de `docs/conception-reseau.md`. Résultat : plusieurs réseaux virtuels nommés (Partagé, Interne, Isolé), plusieurs
cartes par VM, DHCP avec réservations, DNS local, Samba conservé, sous les deux moteurs, sans aucun privilège.

## 1. Ce qui est livré

- **`crates/fv-net`** (bibliothèque pure, testée sans VM) : commutateur L2 (apprentissage des MAC, inondation), passerelle
  (ARP, ICMP, DHCP, DNS), serveur DHCP (pool, baux persistés, réservations par MAC, option 12 → DNS), DNS
  (`<nom-de-vm>.ferrovisor`, noms DHCP, PTR, le reste relayé au résolveur du Mac), NAT (extrait de l'ancien `slirp.rs`) avec
  `guestfwd` par carte (Samba en 10.0.2.4:445).
- **`fv-netd`** (binaire de `fv-net`, sans privilège, un par `FV_HOME`) : lancé à la demande par le cœur
  (`fv_net::client::ensure_daemon`), verrou `run/netd.lock`, socket de contrôle `run/netd.sock` (0600, dossier 0700),
  JSON versionné (`{"v":1,"cmd":…}`), un fil de données par réseau, sort 5 s après la dernière carte. Une carte
  disparaît toute seule quand le fichier pid du moteur disparaît (60 s de grâce). Cartes restaurées au redémarrage du démon
  (`run/netd-cards.json`). Réseaux dans `FV_HOME/networks.json`, baux dans `FV_HOME/leases.json`.
- **Moteurs** : QEMU `-netdev dgram,id=netN,local.type=fd,local.str=200+N` + `-device virtio-net-pci,netdev=netN,mac=…`
  (le socket est créé par Ferrovisor, voir §3) ; fv-vmm `--net socket=<démon>,mac=<mac>[,local=<chemin>]`, répétable
  (un périphérique PCI virtio-net par carte).
- **Configuration** : `network.adapters: [{network, mac}]` (MAC stable `52:54:00:xx:xx:xx` générée à la création, régénérée
  au clonage). Les nouvelles VM naissent sur « partage ». `mode: user` reste accepté et **inchangé** : une VM sans
  `adapters` garde exactement l'ancien réseau (10.0.2.15, ancien NAT, ancienne redirection Samba).
- **`fvctl`** : `network list|create|delete|show|leases|reserve|unreserve|use|legacy|daemon status|start|stop`,
  `vm-nic <vm> list|add|remove|set`, `status` affiche les cartes et l'adresse IP.
- **App** : section « Réseau » de la fiche (cartes, menu du réseau par carte, ajout/retrait VM arrêtée, passage d'une VM
  historique sur « partage »), fenêtre « Réseaux » (menu Machine) : liste, création, baux, réservations, cartes connectées.
  Exposé par `fv-ffi` (`list_networks`, `show_network`, `create_network`, `delete_network`, `reserve_network_address`,
  `list_vm_nics`, `add_vm_nic`, `remove_vm_nic`, `set_vm_nic_network`). Logique pure dans `NetworkLogic.swift` (tests).
- **Empaquetage** : `scripts/build-app.sh` compile, copie (`Contents/MacOS/fv-netd`) et signe `fv-netd` ; le cœur le trouve à
  côté de l'exécutable (ou `FV_NETD`, ou `~/.ferrovisor/bin`).

## 2. Réseaux

| Type | Internet | DHCP | DNS | Remarque |
|---|---|---|---|---|
| Partagé (NAT) | oui (par le Mac) | oui | oui, relais vers le Mac | « partage » : 10.0.2.0/24, passerelle .2, DNS .3, .4 réservé au Samba de chaque VM, pool .100 à .199 |
| Interne | non | oui | local seulement (hors réseau : REFUSED) | |
| Isolé | non | au choix | local seulement | |

Adressage fixe en /24 (passerelle .2, DNS .3, Samba .4, pool .100-.199). « partage » existe toujours et ne se supprime pas ;
un réseau utilisé par une VM ne se supprime pas. Les cartes ne se modifient que VM arrêtée.

## 3. Choix techniques et pièges rencontrés

- **Sockets `SOCK_DGRAM` Unix** : une trame par datagramme. macOS limite `net.local.dgram.maxdgram` à 2048 et le tampon de
  réception par défaut à 4096 octets (`recvspace`), modifiables seulement en root. Côté démon et côté fv-vmm, on règle
  `SO_SNDBUF`/`SO_RCVBUF` à 4 Mio (plafond `kern.ipc.maxsockbuf` 8 Mio).
- **QEMU ne règle pas le tampon de son socket** : avec `local.type=unix`, QEMU reçoit au plus ~2 trames en attente, le
  démon reçoit `ENOBUFS` et perd ou retarde presque tout (mesuré : 0,1 Gbit/s dans un sens). Solution : Ferrovisor crée le
  socket (lié, tampons de 4 Mio, connecté au démon) et le passe à QEMU par `local.type=fd,local.str=200+N` (descripteur
  hérité). Le démon se connecte paresseusement au chemin `.c` à la première trame. En plus, les trames que le destinataire
  ne peut pas encore prendre (`EAGAIN` ou `ENOBUFS`) sont mises en file (4096 trames par carte) au lieu d'être perdues.
- **Chemins** : limite de 104 octets pour un chemin Unix, donc noms courts `run/n<8 premiers caractères de l'UUID>-<carte>.d`
  (démon) et `.c` (moteur).
- **NAT en mode débit** (réservé à `fv-netd` ; le mode `user` historique est inchangé, mêmes valeurs qu'avant) : échelle de
  fenêtre TCP (fenêtre de 1 Mio, négociée seulement si l'invité la propose), écriture immédiate vers le Mac, lectures en
  rafale (32 segments) avec contre-pression selon l'arriéré des cartes. Le débit VM → Mac est passé de 0,6 à 3,9 Gbit/s.
- **Anti-usurpation** : MAC statique par carte (le commutateur n'apprend pas l'adresse de la passerelle) ; l'IP source des
  invités n'est pas imposée par le démon (le mode `user` historique, lui, l'impose toujours).
- **Noms** : une VM se résout sous son nom de VM (`n1.ferrovisor`) et sous le nom d'hôte Windows annoncé en DHCP. Des clones
  de la même VM ont le même nom d'hôte Windows : ils se distinguent par leur nom de VM, comme prévu.

## 4. Mesures réelles (Mac M-series, 16 Go, VM jetables de 2 Go, `TcpClient` .NET dans les invités, 1 à 2 Go par essai)

| Trajet | Moteur | Débit |
|---|---|---|
| VM → VM (partage) | natif ↔ natif | 4,6 à 5,4 Gbit/s |
| VM → Mac (NAT) | natif | 3,9 Gbit/s (avant optimisation du NAT : 0,6) |
| Mac → VM (NAT) | natif | 6,3 Gbit/s (avant : 0,13) |
| VM → VM | QEMU ↔ natif | 1,3 à 1,7 Gbit/s |
| VM → Mac | QEMU | 2,0 Gbit/s |
| Mac → VM | QEMU | 2,7 Gbit/s |

Objectif (≥ 1 Gbit/s) atteint dans tous les cas mesurés. Les chiffres QEMU sont plus bas (QEMU lit un datagramme à la fois)
et varient d'un essai à l'autre.

## 5. Validations réelles (clones jetables de `app3d`, `FV_HOME` de test)

Natif et QEMU (VM convertie par `fvctl convert-backend`, QEMU 11.1.4) :

- bail DHCP dans le pool (10.0.2.100 à .199), suffixe DNS `ferrovisor`, passerelle 10.0.2.2, DNS 10.0.2.3 ;
- Internet : `Test-NetConnection example.com -Port 443` vrai ; `nslookup example.com` répond par 10.0.2.3 ;
- Samba : le port 445 de 10.0.2.4 répond et le dossier partagé se lit (`\\10.0.2.4\Mac\test.txt`) sous les deux moteurs ;
- deux VM sur « partage » : `ping n2` et `ping n1.ferrovisor` répondent (pare-feu Windows : règle ICMP entrante à ajouter,
  Windows bloque le ping entrant par défaut), `nslookup n2.ferrovisor` donne son adresse, natif ↔ natif et natif ↔ QEMU ;
- réservation : `fvctl network reserve partage 52:54:00:8c:46:cc 10.0.2.150`, la VM reçoit 10.0.2.150 au démarrage suivant ;
- réseau isolé (`network create lab --kind isolated --dhcp`) : une VM seule sur « lab » reçoit 10.0.3.x, aucune passerelle
  par défaut, `example.com:443` et `1.1.1.1:443` échouent ; deux VM sur « lab » se joignent par adresse et par nom ;
- VM à deux cartes (partage + lab) : deux adresses (10.0.2.101 et 10.0.3.100) ;
- VM `app3d` en `mode: user` (non migrée) : 10.0.2.15, Internet, `nslookup` (10.0.2.3) et Samba comme avant.

## 6. Limites connues

- Sous-réseaux /24 fixes ; pas de redirection de ports du Mac vers une VM (15b), pas de pare-feu, de statistiques de flux, de
  capture, de liens dégradés (15b à 15d), pas de pont/vmnet (15e).
- Une VM migrée (`fvctl network use`, ou « Passer sur le réseau… » de l'app) change d'adresse IP ; la migration est toujours
  explicite et on peut revenir (`fvctl network legacy <vm>`).
- Le DNS local ne sert pas TCP (les requêtes TCP passent par le relais vers le Mac sur le réseau Partagé seulement).
- Les noms DHCP identiques (clones Windows) : le dernier arrivé prend le nom d'hôte ; le nom de VM reste unique.
- Un moteur qui meurt sans fichier pid propre est détaché après 60 s ; le démon quitte 5 s après la dernière carte.
- Tests Rust : le test `le_media_des_outils_est_branche_au_demarrage_de_l_installation` de fv-core télécharge 877 Mo de
  pilotes virtio-win (dépendant du réseau) : pas lié à cette étape, à ignorer hors ligne.
