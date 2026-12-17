# Phase 15b : redirections de ports, pare-feu, coupure du câble, statistiques

Deuxième lot de l'étape 15 (`docs/conception-reseau.md`). Tout vit dans `fv-netd` (donc identique sous les deux moteurs)
sauf la coupure du câble, qui se voit dans la carte virtio-net de chaque moteur. Les VM en `mode: user` historique ne sont
**pas** concernées (message explicite dans `fvctl` et dans l'app : « migrez-la d'abord : `fvctl network use <vm> partage` »).

## 1. Redirections de ports (réseaux Partagé et Interne)

- Un port du Mac vers une VM (par nom, résolu par le bail ; ou par adresse IP), TCP et/ou UDP.
  `fvctl network forward add <réseau> <port-mac> <vm|ip> <port-vm> [--proto tcp|udp|both] [--listen 127.0.0.1|0.0.0.0 --confirm-exposure]`,
  `forward list [réseau]`, `forward remove <port> [--proto]`.
- **Écoute sur 127.0.0.1 par défaut.** `0.0.0.0` exige `--confirm-exposure` (app : case « Je comprends ») et affiche un
  avertissement (fvctl, app, état de la redirection).
- **Persistance** : dans la définition du réseau (`networks.json`, champ `forwards`). Raisons : le démon la lit sans
  configuration de VM, l'unicité des ports du Mac se vérifie à un seul endroit, elle suit le nom ou l'IP de la VM quelle que
  soit la carte. Active tant que `fv-netd` tourne **et** que la VM visée est connectée au réseau ; le démon resynchronise toutes
  les 3 s (un port du Mac redevenu libre est repris tout seul).
- **Conflits** : doublon (même port/protocole, tous réseaux confondus), recouvrement 0.0.0.0/127.0.0.1, port déjà pris sur le
  Mac (test de liaison à l'ajout, puis à chaque synchronisation : l'état affiche « déjà utilisé sur le Mac »), VM absente du
  réseau, VM en mode `user`, IP hors du sous-réseau. VM sans adresse : « pas encore d'adresse », la connexion est refusée.
- **Mise en œuvre** (`fv-net/src/portfwd.rs`) : la passerelle joue le client TCP vers l'invité (IP de la passerelle, ports
  éphémères depuis 40000, ARP, SYN avec relances, fenêtre étendue, retransmission) ; UDP : un port éphémère par pair du Mac.
  Statistiques par redirection : connexions acceptées/en cours, octets.

## 2. Pare-feu par carte (`fv-net/src/firewall.rs`)

- Règles **ordonnées**, première correspondance gagnante : sens (sortant = de la VM, entrant = vers la VM), action
  (autoriser/bloquer), protocole (`any|tcp|udp|icmp`), réseau distant (CIDR), ports de destination (`80,443,1000-2000`),
  commentaire. Politique par défaut par sens, `block_other` (IPv6 et autres protocoles non ARP/IPv4 bloqués ; ARP passe toujours).
- Appliqué dans le commutateur : sortie sur les trames venant d'une carte, entrée dans `deliver()` pour toute trame livrée à
  une carte (autre carte, passerelle, NAT) : **VM ↔ VM aussi**.
- **Modèles** : « Tout autoriser » (défaut), « Internet seulement » (DNS/DHCP/ping de la passerelle et Samba autorisés ; le Mac
  via la passerelle, les réseaux privés/lien-local/multicast, les autres VM bloqués), « Réseau local bloqué » (comme le
  précédent, mais le Mac via la passerelle reste joignable), « Coupé » (tout bloqué). L'édition d'une règle bascule en « Personnalisé ».
- **Compteurs** par règle, par politique par défaut et « autres protocoles » ; compteur global de paquets bloqués.
- Stocké dans la configuration de l'adaptateur (`network.adapters[].firewall`), appliqué à chaud (`SetFirewall`) si la VM tourne.
- `fvctl firewall <vm> [--nic N] show|templates|template <nom>|add …|remove <n>|default …`.

## 3. Coupure du réseau en un clic

- `fvctl network cut <vm> [--nic N]` / `reconnect`. Windows voit « câble réseau débranché » (`Get-NetAdapter` : Disconnected),
  puis le bail est retrouvé au rebranchement. Persistant (`adapters[].link_down`) : une VM coupée redémarre débranchée.
- **QEMU** : QMP `set_link {name:"netN"}` à chaud ; pas d'option de démarrage « débranché » : appliqué aussitôt après le
  lancement (courte fenêtre branchée). **fv-vmm** : même commande dans `ctl.rs` ; bit `LINK_UP` du champ `status` +
  interruption de configuration ; `--net …,id=netN[,link=down]` ; l'état survit à la recréation de la VM (reset).
- **Découverte importante** : le pilote Windows (NetKVM) ne programme un vecteur de configuration MSI-X, donc ne voit jamais un
  changement de câble à chaud, que si le périphérique offre la file de contrôle. fv-vmm annonce maintenant `VIRTIO_NET_F_CTRL_VQ`
  (3e file, commandes acquittées sans effet : le commutateur livre déjà toutes les trames). Avant ce correctif, seul l'état
  au démarrage était vu.
- Le démon abandonne aussi les trames d'une carte débranchée (compteur « câble débranché »).

## 4. Statistiques en direct

- Par carte : octets/paquets entrants et sortants (sortant = VM → réseau), pertes (file pleine, câble, pare-feu), débits
  instantanés (échantillon ≥ 1 s) avec historique de 60 points, connexions NAT actives, principaux flux (protocole, destination,
  octets, âge), état du pare-feu. Interrogation (pas d'abonnement).
- `fvctl network stats <vm|réseau> [--watch] [--json]`, `fv-ffi` (`nic_stats`, `network_stats`), app : section « Réseau » de la
  fiche (débit avec courbes, compteurs, pertes, flux), rafraîchie chaque seconde tant que la VM tourne.

## 5. App

Fiche de la VM, section « Réseau » : par carte, câble (bouton Couper/Rebrancher), pare-feu (modèles, règles ordonnées avec
compteurs, ajout/retrait), statistiques. Fenêtre « Réseaux » : redirections (état coloré, formulaire, avertissement 0.0.0.0, avis
pour le mode historique). Logique pure testée dans `NetworkLogic15b.swift` (`NetworkLogic15bTests`).

## 6. Validation réelle (clones jetables d'`app3d` sur « partage », natif et QEMU)

- TCP Mac → VM (serveur PowerShell) : poignée de main, 300 Mio envoyés et reçus intégralement (« RECEIVED 314572800 »), UDP
  écho ; conflit de doublon, de port pris sur le Mac et `0.0.0.0` sans confirmation refusés ; `0.0.0.0` confirmé joignable par
  l'adresse du LAN, puis retiré (port libéré).
- « Internet seulement » : Internet, DNS, ping, Samba OK ; autre VM, LAN du Mac et passerelle bloqués. « Réseau local bloqué » :
  idem mais Mac via la passerelle OK. Règle personnalisée (tcp 443 sortant bloqué) : HTTPS KO, DNS OK, 3 paquets comptés. « Coupé » : tout KO.
- Câble : natif et QEMU, `Disconnected` à chaud, `Connected` + bail + HTTP 200 au rebranchement, coupure conservée au redémarrage.
- Statistiques : 300 Mio Mac → VM mesurés à 352,6 Mo entrants (avec le trafic de fond), pic 2,07 Gbit/s ; 200 Mio VM → Mac mesurés
  à 218,2 Mo sortants, pic 1,08 Gbit/s.
- Non-régression : `app3d` (`mode: user`) inchangée, refus explicite des redirections, du pare-feu et de la coupure.

## 7. Limites connues

- Pare-feu **sans état** : les réponses doivent être autorisées par une règle (ex. « Internet seulement » bloque les réponses
  TCP vers le Mac : une redirection de port ne marche alors pas ; utiliser « Réseau local bloqué »).
- Fragments IP non initiaux : pas de port, donc les règles de ports ne les voient pas.
- Redirection sur réseau Interne : le pare-feu Windows de l'invité doit accepter les connexions entrantes depuis 10.x.x.2.
- QEMU : la coupure au démarrage s'applique juste après le lancement.
- fv-vmm : la file de contrôle change le nombre de files de la carte ; les instantanés à chaud pris avant cette version ne
  se restaurent pas sur une carte virtio-net (à reprendre).
