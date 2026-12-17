# Phase 15d : liens dégradés et sortie imposée

Quatrième lot de l'étape 15 (`docs/conception-reseau.md`). Deux fonctions, toutes deux dans `fv-netd`, par carte et à chaud :

1. **Lien dégradé** : latence, gigue, perte, débit maximal (par sens), duplication et réordonnancement, pour tester une
   application sous 3G, Wi-Fi médiocre ou satellite.
2. **Sortie imposée** (réseaux Partagés seulement) : le trafic NAT d'une carte sort par une interface précise du Mac (Wi-Fi,
   Ethernet, VPN, Tailscale, Cloudflare WARP) ou par un proxy SOCKS5 / HTTP CONNECT, avec une **coupure de sécurité** : jamais de repli
   silencieux sur la sortie normale.

## 1. Liens dégradés (`fv-net/src/shaping.rs`)

- **Où** : au port de commutateur de la carte, donc aussi pour le trafic VM vers VM. Deux voies par carte : « sortant »
  (VM vers réseau, après le verdict câble et pare-feu) et « entrant » (réseau vers VM, à la livraison).
- **Non bloquant** : file d'attente temporisée (tas par échéance) lue par le fil de données, dont le délai du `poll` est
  ramené à la prochaine échéance ; débit par seau à jetons à horloge virtuelle (durée d'émission = octets × 8 / débit).
  Une trame qui devrait attendre plus d'une seconde, ou une file de plus de 16384 trames, est perdue (compteur « file du
  débit pleine », distinct de la perte simulée).
- **Gigue** : ± ms autour de la latence ; l'ordre FIFO est conservé (sauf trames « réordonnées » volontairement, qui
  exigent une latence). Aléa : xorshift, graine par carte.
- **Zéro coût désactivé** : `Option<Box<Shaper>>` par carte ; `None` (profil « Aucun ») = un test de pointeur.
- **Profils** : Aucun (défaut), 3G, 4G, Wi-Fi médiocre, Satellite, Ligne perdue à 10 %, Personnalisé. « Ligne perdue à 10 % »
  applique 5,13 % par sens (soit environ 10 % sur un aller-retour).
- **Rétroaction** : la file entrante pèse dans le `backlog` donné au NAT, pour que les connexions TCP du NAT ralentissent au
  lieu de remplir la file.
- **Statistiques** : par sens, paquets retardés, perdus volontairement, perdus (file pleine), dupliqués, réordonnés, en file
  (`fvctl network stats`, app).
- **Capture** : un paquet perdu est copié dans la capture avec le verdict `loss` (« perte simulée » ; commentaire pcapng
  « PERDU : perte simulée du lien dégradé (sens) ») ; filtres `lost` / `loss`. Le filtre `blocked` ne couvre plus que pare-feu et
  câble. Un paquet retardé est enregistré à son arrivée (limite connue : l'horodatage est celui de l'arrivée, pas de la
  livraison).
- **Persistance** : `NetAdapter.shaping` dans la configuration de la VM (omis s'il est à « Aucun »), réappliqué à chaque
  attache de la carte.

## 2. Sortie imposée (`fv-net/src/egress.rs`)

- **Interface** : sockets du NAT liés par `IP_BOUND_IF` (`if_nametoindex`), quelle que soit la table de routage. La liste des
  interfaces vient de `getifaddrs`, de `networksetup -listallhardwareports` et de `route -n get default` (lecture seule) :
  Wi-Fi, Ethernet, Thunderbolt, VPN (`utun`), Tailscale, Cloudflare WARP, pont (distinction Tailscale / WARP corrigée en 15f : voir `phase-15f.md`).
- **Proxy SOCKS5** (utilisateur et mot de passe facultatifs, RFC 1929) : TCP par CONNECT ; UDP par `UDP ASSOCIATE` ; si le proxy
  refuse l'UDP, l'UDP est bloqué (sauf le DNS, voir plus bas). **HTTP CONNECT** (authentification Basic) : TCP seulement, UDP
  bloqué. Chaque flux passe par un fil auxiliaire relié au NAT par une paire de sockets locale.
- **DNS** : les requêtes de la VM vers le résolveur de la passerelle sont toujours envoyées par la même sortie : en TCP par
  le proxy, ou en UDP lié à l'interface, vers un résolveur public (1.1.1.1 par défaut, réglable avec `--dns`). Le résolveur
  du Mac n'est jamais interrogé. Le nom d'hôte du proxy lui-même est résolu par le Mac (donner une adresse pour l'éviter).
- **Coupure de sécurité** : un fil de surveillance (1 s) vérifie que l'interface existe, a un lien (`UP|RUNNING`) et une
  adresse IPv4, ou que le proxy répond (connexion et négociation). Sinon : plus aucun nouveau flux (compteur `refusés`), les
  flux en cours sont coupés toutes les 250 ms (compteur `coupés`), l'état et la raison sont visibles. Au retour de
  l'interface ou du proxy le trafic reprend seul. Un refus de destination par le proxy (SOCKS rep ≠ 0, HTTP non 200) ne
  déclenche pas la coupure ; une panne de connexion ou de négociation oui.
- **Le Mac lui-même** : la passerelle (10.0.2.2, hors DNS : dossier partagé, redirections inverses) reste directe ; c'est le
  Mac, pas Internet. Le pare-feu de carte reste le moyen de la couper.
- **IPv6** : le NAT ne relaie pas l'IPv6, donc aucune fuite IPv6 possible.
- **Mots de passe** (`fv-net/src/secret.rs`) : Trousseau macOS (service `io.github.ferrovisor.proxy`, compte `proxy:<MAC>`,
  `FV_SECRET_SERVICE` pour un autre service, `FV_SECRET_BACKEND=memory` pour les tests), lu à l'attache puis transmis en
  mémoire au démon (`Secret` masque `Debug`). Jamais dans la configuration de la VM, jamais dans `netd-cards.json`, jamais
  dans un journal. Supprimé avec la carte ou la VM. `fvctl` lit le mot de passe sur l'entrée standard ou `FV_PROXY_PASSWORD`,
  jamais sur la ligne de commande.
- **Persistance** : `NetAdapter.egress` (sans mot de passe). Une carte qui passe sur un réseau sans NAT revient à la sortie
  normale.

## 3. Exposition

- Protocole du démon : `SetShaping`, `SetEgress` ; `AttachReq` et `CardStats` étendus.
- `fvctl` :
  - `fvctl network shape <vm> [--nic N] [--profile P | --latency ms --jitter ms --loss % --rate kbit --duplicate % --reorder %] [--in|--out]`
    (`--profiles` liste les profils ; sans option, affiche le réglage) ;
  - `fvctl network egress <vm> [--nic N] default|interface <nom>|socks5 <hôte:port>|http <hôte:port> [--user u] [--password-stdin] [--dns ip]` ;
  - `fvctl network interfaces`.
- `fv-ffi` : `list_shape_profiles`, `nic_shaping`, `set_nic_shaping_profile`, `set_nic_shaping`, `list_network_interfaces`,
  `nic_egress`, `set_nic_egress` ; `VmNic` et `NicStats` étendus.
- App (section Réseau de la carte) : menu « Qualité du lien » (profils, « Personnalisé… » par sens), menu « Sortie » (sortie
  normale, interfaces détectées, proxy SOCKS5, proxy HTTP CONNECT), indicateur d'état avec coupure de sécurité en rouge,
  compteurs en direct. Logique pure dans `FerrovisorKit/NetworkLogic15d.swift` (tests `NetworkLogic15dTests`).

## 4. Essais réels (clone jetable de `app3d`, réseau Partagé, supprimé ensuite)

Pilotage par `fvctl agent … exec`.

| Essai | Résultat |
|---|---|
| Latence +100 ms par sens, ping passerelle | 0 ms avant, 202 ms après |
| Idem, ping 1.1.1.1 | 57 ms avant, 230 ms après |
| Profil « Ligne perdue à 10 % », 100 ping | 9 % de perte ; compteurs du démon : 543 sortants et 656 entrants perdus (trafic de fond compris) |
| Capture sur la VM pendant ce test | paquets marqués « PERTE SIMULÉE » |
| Débit 5 Mbit/s entrant, 5 Mo | 601 ko/s soit 4,8 Mbit/s (20 Mo sans limite : 0,03 s) ; avec limite dans les deux sens, 3,1 Mbit/s (trafic de fond de Windows sur la même voie) |
| Retour à « Aucun » | débit normal |
| Sortie `interface en0` | rien ne passe, comme `curl --interface en0` sur le Mac lui-même : sur ce Mac la route vers Internet passe par `utun6`, qui est **Cloudflare WARP** (100.96.0.1, plage 100.96.0.0/12), et non Tailscale (correction du 2026-12-17) |
| Sortie `interface utun6` (Cloudflare WARP, lecture seule) | HTTPS, DNS et ping OK (ping 20 ms) |
| Interface inexistante (`en9`) / sans adresse (`en1`) | COUPÉE : curl, DNS et ping échouent, 71 flux refusés, 0 ouvert ; aucune fuite en capture |
| Retour à `utun6` puis à la normale | reprise automatique |
| Proxy SOCKS5 de test sur 127.0.0.1 (`fv-testproxy`) | HTTPS OK ; journal du proxy : les connexions de la VM et le DNS (`CONNECT 1.1.1.1:53`) |
| SOCKS5 avec authentification, mauvais mot de passe | COUPÉE (« authentification refusée par le proxy ») ; bon mot de passe : OK |
| Proxy arrêté | COUPÉE (« injoignable »), curl et ping échouent ; proxy relancé : reprise sans intervention |
| HTTP CONNECT avec authentification | HTTPS et DNS OK, ping bloqué (TCP seulement) |
| Trousseau | entrée de test `io.github.ferrovisor.test15d` créée puis supprimée ; aucun mot de passe dans les fichiers de la VM ni du démon |
| Non-régression | redirection de port, pare-feu (Internet seulement / coupé / tout autoriser), capture : inchangés ; app3d (`mode: user`) non touchée |

## 5. Limites et points à connaître

- Après un redémarrage de `fv-netd`, un proxy avec mot de passe reste coupé jusqu'à ce que la sortie soit réappliquée
  (le mot de passe n'est lu qu'à l'attache de la VM et n'est pas relu).
- Un clone reçoit une nouvelle adresse MAC : il faut ressaisir le mot de passe du proxy.
- Un binaire reconstruit peut provoquer une demande d'accès au Trousseau ; la lecture échoue alors sans fenêtre (le proxy
  reste coupé), il faut réappliquer la sortie.
- Réordonnancement : exige une latence ; les trames retardées sont enregistrées en capture à leur arrivée.
- NAT IPv4 seulement : pas d'IPv6 dans la VM sur un réseau Partagé.
- Fils de relais proxy : ils peuvent subsister un court moment après la fermeture côté VM jusqu'à la fermeture côté serveur.
- Seul VPN testé : Cloudflare WARP (`utun6`). Tailscale n'est pas installé sur ce Mac : la sortie par une interface Tailscale reste à valider (voir `phase-15f.md`, section « À valider »).
