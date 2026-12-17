# Phase 15c : capture et analyse du trafic intégrées

Dernier lot de l'étape 15 (`docs/conception-reseau.md`). L'idée : voir, depuis Ferrovisor, ce qui circule sur les cartes
virtuelles (comme Wireshark), sans rien installer, sans droit particulier et **sans jamais capturer une interface du Mac** :
le démon réseau `fv-netd` voit déjà toutes les trames de tous les commutateurs, il suffit de les copier au bon endroit.

Cette phase corrige aussi cinq défauts vus dans l'app (section 8).

## 1. Capture dans `fv-netd` (`fv-net/src/capture.rs`)

- **Cibles** : une VM (toutes ses cartes, ou une seule) ou un réseau entier. Plusieurs captures en même temps (8 au plus).
- **Ce qui est vu** :
  - capture de VM : les trames **émises** par la VM et celles **livrées** à la VM ;
  - capture de réseau : les trames émises par les VM et par la passerelle (DHCP, DNS, NAT), plus les trames qui n'ont pas
    pu être livrées (pour ne pas les compter deux fois : une trame livrée est déjà vue à son émission).
- **Trafic coupé** : le démon calcule le verdict **avant** de jeter la trame et la copie quand même, marquée :
  `firewall` (« bloqué ») ou `cable` (« câble débranché »). Dans le tampon, le fichier pcapng (commentaire de paquet
  « BLOQUÉ par le pare-feu (sortant) », « PERDU : câble débranché ») et les listes. Filtres `blocked` et `cable`.
- **Zéro coût sans capture** : le fil de données lit un seul compteur atomique (`hub.is_active()`, accès relâché) ; tant
  qu'il vaut 0, aucune copie, aucun verrou.
- **Tampon circulaire borné** : `--buffer-mb` (32 Mio par défaut, de 64 Kio à 1 Gio). Surcoût compté : 64 octets par paquet.
  Quand il est plein les plus anciens sortent (compteur « écartés »). Les numéros de paquets (à partir de 1) ne se
  réutilisent jamais.
- **Horodatage** : horloge murale en nanosecondes, prise une fois par trame, avant tout traitement (même date pour toutes
  les captures qui la voient).
- **`snaplen`** : octets conservés par trame (262144 par défaut, 64 au minimum) ; la longueur d'origine est conservée.
- **Filtre de capture** (section 2) : appliqué avant la copie ; seules les trames retenues occupent le tampon.
- **Fichier pcapng continu** (`--file /chemin/absolu.pcapng`) : écrit par un **fil dédié** qui lit le tampon par lots, jamais
  par le fil de données (une première version écrivait depuis le fil de données : −22 % de débit ; avec le fil dédié, −11 %).
  Créé en mode 0600, refus d'écraser un fichier existant sans `--overwrite`. Si le disque ne suit pas, les paquets déjà sortis du
  tampon sont comptés (`file_dropped`) au lieu de bloquer le réseau.
- **Format pcapng** (`fv-net/src/pcapng.rs`, relu par un lecteur de contrôle dans les tests) : bloc d'en-tête de section, un
  bloc de description d'interface **par carte** (nom `vm/carteN` ou `passerelle/réseau`, `if_tsresol` = 9, soit des
  nanosecondes), un bloc de paquet amélioré par trame avec `epb_flags` (direction entrante/sortante) et commentaire de verdict.
  Lu sans erreur par `tcpdump -r` (macOS) ; le nombre de paquets correspond.

## 2. Langage de filtre (`fv-net/src/capfilter.rs`)

Le même langage sert à la capture et à l'affichage. Maison, proche de tcpdump, sans dépendance.

```
expr   := ou
ou     := et ( ("or" | "||") et )*
et     := non ( ("and" | "&&")? non )*     « and » peut être omis : tcp port 443
non    := ("not" | "!") non | "(" expr ")" | atome
atome  := [src|dst] host <IP>              IPv4 ou IPv6 (ARP : émetteur et cible)
        | [src|dst] net <IP/préfixe>
        | [src|dst] port <n | n-m>
        | [src|dst] mac <aa:bb:cc:dd:ee:ff>
        | tcp | udp | icmp | icmp6 | arp | ip | ip6
        | dns | dhcp | http | quic          par numéros de port usuels
        | broadcast | multicast            adresse Ethernet de destination
        | less <n> | greater <n>           longueur de la trame
        | blocked | cable                  trafic bloqué par le pare-feu / câble débranché
```

Mots-clés insensibles à la casse ; filtre vide = tout. Exemples : `host 10.0.2.15`, `net 10.0.0.0/8 and not port 53`,
`dns or dhcp`, `tcp and (port 80 or port 443)`, `src host 10.0.2.15 and blocked`.

Les erreurs disent où et quoi (trois lignes, comme `rustc`) :

```
fvctl : réseau : filtre invalide (colonne 6) : adresse IP invalide « 10.0.2 » après « host »
  host 10.0.2
       ^
```

## 3. Analyseur (`fv-net/src/analyze.rs`)

Ethernet (et VLAN), ARP, IPv4 (fragments), IPv6 (en-têtes d'extension), ICMP et ICMPv6, TCP (drapeaux, options MSS, échelle,
SACK, horodatage), UDP, DHCP (options, type de message), DNS (compression des noms, A/AAAA/CNAME/PTR/MX/TXT/SRV), HTTP/1.x
(méthode, chemin, `Host`, code), TLS (ClientHello : SNI, ALPN, version ; ServerHello ; enregistrements), SMB2 (commande) et
QUIC (en-tête long, version).

Pour chaque trame : un **résumé d'une ligne** (source, destination, protocole, longueur, texte), un **arbre de détails**
(chaque nœud porte son décalage et sa longueur dans la trame, pour la surbrillance hexadécimale) et un **vidage hexadécimal**.

- **Robustesse** : tous les accès sont bornés (`get`), jamais d'indexation directe ; une trame tronquée ou mal formée donne
  « [tronqué] » ou « mal formé » avec ce qui a pu être lu. Tests : toutes les troncatures de chaque trame d'exemple, mutations
  aléatoires, 3000 tampons aléatoires, compression DNS cyclique : aucun `panic`.
- **ClientHello fragmenté** : un ClientHello moderne (clés post-quantiques) dépasse un segment TCP. L'analyseur lit ce qui est
  là : le SNI vient tôt dans les extensions. La version n'est alors affichée que si elle est certaine (extension
  `supported_versions` vue) ; sinon « version incomplète, fragment » (le champ hérité dit « TLS 1.2 » même pour du TLS 1.3, ce
  qui serait faux). Constaté sur le vrai trafic de Windows 11 (validation, section 7).
- **Suivre un flux TCP** (`follow`) : reconstitue les deux sens d'une connexion à partir du paquet choisi. Segments
  réordonnés remis en ordre, retransmissions dédoublonnées, trous signalés (« n octets manquants »), limite de 4 Mio par flux.
  Ordre d'affichage des morceaux : date de capture (maximum courant) puis direction.

## 4. Protocole de contrôle (`fv-net/src/proto.rs`, version 1)

Nouvelles requêtes (une par ligne JSON, comme les autres) : `capture_start`, `capture_list`, `capture_stop`,
`capture_remove`, `capture_read {id, after, max, filter}` (lecture **paginée** : `next` à repasser pour suivre en direct),
`capture_packet {id, seq}` (détails), `capture_follow {id, seq}`, `capture_export {id, path, filter, overwrite}` (chemin
absolu exigé), `release_leases` (section 8). Un client qui ne les connaît pas reçoit l'erreur habituelle « requête
inconnue » : la version du protocole reste 1.

Le filtre d'affichage est appliqué à la lecture, pas au stockage : changer de filtre ne perd rien.

## 5. `fvctl capture`

```
fvctl capture start <vm|réseau> [--nic N] [--filter …] [--file /abs.pcapng [--overwrite]] [--snaplen N] [--buffer-mb N]
fvctl capture list
fvctl capture stop <id> [--remove]       # le tampon reste lisible après l'arrêt
fvctl capture remove <id>
fvctl capture show <id> [--count N --from SEQ --filter … | --packet SEQ [--hex] | --follow SEQ [--hex]]
fvctl capture export <id> <fichier.pcapng> [--filter …] [--overwrite]
fvctl capture live <vm|réseau> [--nic N] [--filter …] [--file …] [--count N] [--seconds N]    # affichage type tcpdump
```

La cible se résout par nom ; en cas d'ambiguïté (une VM et un réseau portant le même nom) on préfixe : `vm:nom` ou
`net:nom`. `live` s'arrête avec Ctrl-C et libère sa capture.

## 6. App : fenêtre « Capture »

- Ouverte depuis la fiche de la VM (section Réseau, bouton « Capture… ») et depuis la fenêtre « Réseaux » (« Capturer ce réseau… »
  et « Capturer » à côté de chaque carte connectée). Une fenêtre par cible.
- Barre : Démarrer/Arrêter, choix de la carte (VM à plusieurs cartes), filtre de capture **validé à la frappe** (message à trois
  lignes sous le champ, bouton désactivé tant qu'il est invalide), « Fichier… » pour l'écriture continue.
- Liste en direct : N°, temps relatif, source, destination, protocole, longueur, résumé ; teintes discrètes par protocole (DNS
  bleu, HTTP vert, TLS violet, ARP/DHCP jaune, ICMP rose, SMB turquoise) ; les paquets coupés sont **rouges (« BLOQUÉ »)** ou
  **orange (« CÂBLE DÉBRANCHÉ »)**.
- Fluidité : liste **paresseuse** (`LazyVStack`, lignes de hauteur fixe), lecture par pages de 1000 toutes les 250 ms (sans
  attendre tant qu'une page est pleine), 50 000 lignes au plus côté interface (les plus anciennes sortent de la vue, le tampon du
  démon est inchangé). Filtre d'affichage à part, relu depuis le début du tampon.
- Détails : arbre dépliable, vidage hexadécimal, avertissement pour un paquet coupé, « Suivre le flux TCP » (feuille avec
  les deux sens en couleurs, texte ou hexadécimal, copie), « Exporter en pcapng… », « Ouvrir dans Wireshark » (**caché** si
  Wireshark n'est pas installé).
- La capture est arrêtée et libérée à la fermeture de la fenêtre.
- Logique testable dans `FerrovisorKit/CaptureLogic.swift` (couleurs, fusion/limite des pages, arbre, hexadécimal, flux, textes
  d'état, validation du filtre, détection de Wireshark) ; 19 tests Swift.

## 7. Validation réelle

Sur un clone jetable d'`app3d` (`capt1`, réseau `partage`), commandes passées par `fvctl agent capt1 exec`. Capture de la VM :

| Action dans Windows | Vu dans l'analyseur |
|---|---|
| `nslookup example.com` | requête A + réponse DNS (`A example.com`, adresses) |
| `Test-NetConnection example.com -Port 443` | SYN/SYN-ACK/ACK ; `TcpTestSucceeded : True` |
| `Invoke-WebRequest https://example.com/` et `curl.exe https://…` | `Client Hello (SNI=example.com, TLS 1.3)`, Server Hello |
| `ping -n 3 example.com` | 3 × écho/réponse ICMP (`id=0x0001, seq=1..3, ttl=128/64`) |
| `ipconfig /renew` | `DHCP Request` puis `DHCP ACK … adresse 10.0.2.105` (le bail est renouvelé : REQUEST/ACK) |
| `curl.exe http://example.com/` | `GET / HTTP/1.1 (Host: example.com)` ; **Suivre le flux** : requête puis `HTTP/1.1 200 OK` et la page |

- **Fichier pcapng** relu par `/usr/sbin/tcpdump -nn -r` (lecteur indépendant) : sans erreur, 25 408 paquets lus = 25 408 vus par la
  capture ; DNS, DHCP (`BOOTP/DHCP, Request`), ICMP (`echo request/reply`), IPv6 lisibles ; filtres BPF de `tcpdump` appliqués au
  fichier. Un fichier de 2,1 Gio (1 400 769 paquets) est lu en entier, nombre identique.
- **Filtre de capture** `port 53` : 62 paquets vus, 14 retenus ; le fichier ne contient que du DNS (`tcpdump 'not port 53'` : 0).
- **Pare-feu** : règle `sortant bloquer tcp 443` ; `curl https://example.com` échoue (code 28, délai dépassé). La capture montre
  les SYN **marqués [BLOQUÉ]** (25 sur 48 paquets, compteur « bloqués ») ; le fichier porte le commentaire
  « BLOQUÉ par le pare-feu (sortant) » (25 occurrences). L'arbre de détails indique « BLOQUÉ ».
- **Débit** (téléchargement de 400 Mo depuis le Mac par `curl.exe`, 5 mesures par cas, VM `capt1`) :

  | Cas | Débit moyen | Écart |
  |---|---|---|
  | Sans capture (avant) | 947 Mo/s (7,58 Gbit/s) | référence |
  | Capture en mémoire, sans filtre (1,4 M paquets vus, tampon 32 Mio) | 907 Mo/s (7,25 Gbit/s) | −4 % |
  | Capture + fichier pcapng continu (2,1 Gio écrits) | 838 Mo/s (6,70 Gbit/s) | −11 % |
  | Sans capture (après) | 960 Mo/s (7,68 Gbit/s) | |

  Objectif : pas plus de −20 %. Atteint ; sans capture, aucun surcoût mesurable (un seul accès atomique).
- Mesure intermédiaire utile : avant le fil d'écriture dédié, la capture avec fichier coûtait −22 % (écriture disque depuis le fil
  de données, sous verrou). D'où le fil dédié.
- Après la suppression de `capt1` (`fvctl delete`) : son bail a disparu du réseau (`fvctl network leases partage --all` :
  « aucun bail »).

## 8. Corrections vues dans l'app

1. **Baux de VM supprimées** : à la suppression d'une VM, au retrait d'une carte ou au changement de réseau d'une carte, les baux
   de la paire (réseau, MAC) sont **libérés** (`release_leases`, fichier des baux compris). Les anciens baux restants (orphelins :
   aucune carte de VM ne correspond) sont **masqués par défaut** (liste et compteurs) ; `fvctl network leases <réseau> --all`
   les montre « (orphelin : la carte n'existe plus) » et `--purge` les libère. Le démon ne connaît pas les VM : c'est
   `fv-core` qui marque `LeaseInfo.orphan`. Sur la machine de test, 6 baux orphelins hérités des essais précédents ont été
   purgés ainsi.
2. **Colonne MAC** : police à chasse fixe, une seule ligne, largeur fixe (plus de retour à la ligne) ; panneau de détail élargi.
3. **Feuille « Pare-feu »** : taille fixe (720 × 620) quel que soit le modèle choisi, liste de règles de hauteur fixe qui défile,
   ligne d'erreur de hauteur réservée ; le bouton « Ajouter » n'est plus coupé (champ « Réseau » extensible).
4. **IP « — » après le démarrage** : « en attente d'adresse… » tant que la VM tourne sans bail (`fvctl status` aussi) ; l'app relit
   les cartes chaque seconde tant qu'une carte n'a pas d'adresse, toutes les 5 s ensuite.
5. **Numérotation des cartes** : **à partir de 1 partout** (app et `fvctl`). Choix : c'est ce qu'un utilisateur lit (« Carte 1 »),
   et l'app l'affichait déjà ainsi ; seul `fvctl` mélangeait. En interne, l'indice reste **à partir de 0** (fichiers de
   configuration, protocole, FFI `index`) : rien à migrer. Les arguments de `fvctl` (`--nic`, `vm-nic remove/set`) se comptent
   à partir de 1 ; `--nic 0` (ancien défaut documenté) reste accepté comme synonyme de 1, pour ne casser aucun script.
   Les sorties JSON gardent `index` (à partir de 0) et ajoutent `number` (à partir de 1).

## 9. Limites connues

- Pas de dissection de TLS chiffré, de QUIC au-delà de l'en-tête initial, ni de SMB2 au-delà de la commande.
- Le flux TCP s'arrête à 4 Mio ; les captures de réseau ne voient pas les trames livrées entre deux VM une seconde fois (par
  conception, pour ne pas les doubler).
- Les VM en `mode: user` historique n'ont pas de capture (pas de carte sur un commutateur) : message explicite.
- Capture avec fichier sur un disque lent : des paquets peuvent manquer au fichier (compteur `file_dropped`), jamais au prix d'un
  ralentissement du réseau.

## 10. Tests

- `fv-net` : analyseur (trames d'exemple, troncatures, mutations, tampons aléatoires, ClientHello fragmenté), filtre (atomes,
  combinaisons, erreurs, trames cassées), pcapng (écriture + relecture structurelle), tampon (bornes, pagination, filtre,
  détails, suivi TCP : réordonné, retransmission, trou), démon (capture réelle sur un commutateur : pare-feu, câble, coût nul
  sans capture ; libération des baux).
- `fv-core` : baux libérés (suppression, retrait de carte), orphelins masqués, résolution de cible de capture.
- `fvctl` : numérotation à partir de 1 (0 toléré), « en attente d'adresse… ».
- Swift (`CaptureLogicTests`, `NetworkLogic15cTests`) : couleurs, fusion et limite, arbre, hexadécimal, flux, état, Wireshark,
  filtre, IP en attente, cadence de relecture.
