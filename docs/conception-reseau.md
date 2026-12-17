# Conception du réseau avancé (étape 3 de la feuille de route)

Rédigée le 2026-12-16. À valider avant tout code.

## 1. Point de départ

- QEMU : `-nic user` (SLIRP), dossier partagé par `guestfwd` vers 10.0.2.4:445.
- Natif : NAT maison `fv-vmm/src/slirp.rs` (10.0.2.0/24, DHCP fixe 10.0.2.15, pas de redirection entrante).
- Une seule carte par VM, aucun réseau entre VM.
- vmnet : refusé sans entitlement (1001), tué par AMFI avec un entitlement ad hoc (phase 10 §11.5).
  **Non testé en root** : c'est ce que font socket_vmnet et `sudo qemu … vmnet-bridged`. À vérifier en premier (étape 15e).

## 2. Architecture

```
VM (QEMU -netdev dgram unix)  ─┐                ┌─ NAT (sockets du Mac, par VPN/interface/proxy)
VM (fv-vmm, backend « socket ») ┼─► fv-netd ─────┼─ DHCP, DNS local, pare-feu, liens dégradés, capture, stats
                                │  (utilisateur) └─ fv-net-helper (root, optionnel) : pont, Ethernet USB, hôte seul
                                └─ supervise cloudflared / tailscale (tunnels, 15f)
fvctl / app  ── socket de contrôle (JSON) ──┘                       cloudflared / tailscale (installés par l'utilisateur)
```

- **Crate `fv-net`** (bibliothèque pure, testable sans VM) : commutateur L2, serveur DHCP (baux, réservations par MAC),
  DNS (`nom-de-vm.ferrovisor` + relais vers le résolveur du Mac), NAT (repris de `slirp.rs`, avec `guestfwd` pour Samba),
  pare-feu, mise en forme du trafic, capture pcapng, compteurs, analyseur de trames.
- **Démon `fv-netd`** : un par utilisateur, sans privilège, lancé à la demande par fv-core, quitte quand plus aucune VM ne
  l'utilise. Nécessaire pour que plusieurs VM partagent un même réseau et pour que l'app lise stats et capture en direct.
  Données : un socket Unix `SOCK_DGRAM` par carte (une trame par datagramme ; QEMU 11 le gère nativement). Contrôle : socket
  JSON versionné dans `FV_HOME/run/`, mode 0700. Réseaux dans `FV_HOME/networks.json`, baux persistés.
- **Moteurs** : QEMU `-netdev dgram,…` par carte ; fv-vmm reçoit `--net socket=<chemin>` (plusieurs cartes virtio-net).
  Coupure réseau = lien « câble débranché » (bit STATUS de virtio-net ; `set_link` sous QEMU).
- **Compatibilité** : les VM existantes gardent `mode: user` inchangé (dont `win11`, `win11-test`) ; passage au nouveau
  réseau seulement à la demande. Les nouvelles VM utilisent `fv-netd`. Config : `network.adapters: [{network, mac}]`.

## 3. Types de réseau

| Type | Ce que ça fait | Privilège |
|---|---|---|
| Partagé (NAT) | Internet par le Mac, DHCP, DNS ; défaut 10.0.2.0/24 (garde 10.0.2.4 pour Samba) | non |
| Interne | VM entre elles + accès du Mac par redirections de ports | non |
| Isolé | VM entre elles seulement, DHCP optionnel | non |
| Hôte seul | vraie interface sur le Mac (vmnet host), DHCP de vmnet | assistant |
| Pont | VM sur le réseau local (Wi-Fi à confirmer, Ethernet) ; ni DHCP ni NAT de Ferrovisor | assistant |
| Ethernet USB | un Pont sur un adaptateur USB, repéré comme « dédié » dans l'app et `fvctl net-helper interfaces` | assistant |

## 4. Fonctions

- **Ports** : port du Mac (127.0.0.1 par défaut ; 0.0.0.0 avec avertissement) → VM par nom ou IP, TCP/UDP, conflits détectés.
- **Pare-feu par carte** : règles ordonnées (sens, protocole, réseau, ports) ; modèles « Internet seulement »,
  « Réseau local bloqué », « Coupé ».
- **Statistiques** : octets, paquets et pertes par carte, débits, flux principaux (suivi du NAT).
- **Capture** : tampon circulaire par réseau ou carte, filtre simple (`host`, `port`, protocole, et/ou/non), export
  pcapng, vue en direct dans l'app avec décodage Ethernet, ARP, IPv4/IPv6, ICMP, TCP, UDP, DHCP, DNS, HTTP, SNI TLS,
  commandes SMB2 ; « Suivre le flux TCP » ; ouverture dans Wireshark s'il est installé.
- **Liens dégradés** : latence, gigue, perte, débit, par sens.
- **Sortie par VPN, interface ou proxy** : sockets du NAT liés à une interface (`IP_BOUND_IF`, ex. utun de Tailscale ou
  du VPN) ou via SOCKS5/HTTP CONNECT ; coupure de sécurité si l'interface tombe (aucune fuite).
- **Tunnels** (outils gratuits installés par l'utilisateur, Ferrovisor ne fait que les piloter) :
  - Cloudflare : tunnel rapide sans compte (URL aléatoire) ou tunnel nommé avec jeton (Trousseau, variable `TUNNEL_TOKEN`),
    vers un port de la VM, HTTP/HTTPS seulement, **public sur Internet** (confirmation explicite) ;
  - Tailscale : sortie par un nœud de sortie (via l'interface utun) et `tailscale serve` (tailnet) ou `funnel` (public,
    explicite) vers un port de la VM ;
  - supervision dans `fv-netd` (jamais dans l'assistant root) : lancés et arrêtés avec la VM (« toujours ») ou à la demande,
    relancés s'ils meurent (limite), journal dans `FV_HOME/logs/tunnels/` ; cible : redirection 127.0.0.1 créée automatiquement
    (Partagé, Interne) ou adresse de la VM (Pont, Hôte seul).
- **Éditeur de topologie** : canevas SwiftUI (Mac, Internet, réseaux, VM, ponts, tunnels), glisser une carte sur un
  réseau, états et débits en direct.
- **Assistant privilégié `fv-net-helper`** (étape 15e, `docs/phase-15e.md`) : même modèle que l'assistant USB (launchd root,
  installé et désinstallable par l'utilisateur avec sudo ou la demande de mot de passe de macOS, appelant vérifié,
  bac à sable, briques communes dans `fv-helper-common`). vmnet en mode pont ou hôte, trames relayées sur un socket
  `SOCK_DGRAM` donné à `fv-netd` ; repli BPF (option) pour l'Ethernet filaire seulement.

## 5. Étapes

| Étape | Contenu | Taille |
|---|---|---|
| 15a (fait, voir `phase-15a.md`) | `fv-net` + `fv-netd`, backend socket des deux moteurs, réseaux Partagé/Interne/Isolé, plusieurs cartes, DHCP avec réservations, DNS local, Samba conservé, `fvctl network`, choix du réseau dans l'app | grande |
| 15b (fait, voir `phase-15b.md`) | Redirections de ports, pare-feu par carte, coupure en un clic, statistiques en direct | moyenne |
| 15c (fait, voir `phase-15c.md`) | Capture et analyseur intégré : tampon borné et pcapng continu par `fv-netd`, langage de filtre, analyseur Rust (DNS, DHCP, TLS/SNI, HTTP, SMB2, QUIC…), trafic bloqué marqué, suivi de flux TCP, `fvctl capture`, fenêtre « Capture » | moyenne à grande |
| 15d (fait, voir `phase-15d.md`) | Liens dégradés par carte (latence, gigue, perte, débit, duplication, réordonnancement ; profils 3G, 4G, Wi-Fi médiocre, Satellite…), sortie imposée par interface (Wi-Fi, VPN, Tailscale) ou proxy SOCKS5 / HTTP CONNECT avec coupure de sécurité, mots de passe au Trousseau, DNS suivant la même sortie | moyenne |
| 15e (code fait, installation et essais réels à faire, voir `phase-15e.md`) | Assistant privilégié `fv-net-helper` (vmnet, repli BPF), réseaux Pont (dont Ethernet USB dédié) et Hôte seul, `fvctl net-helper`, installation depuis l'app ; faisabilité prouvée par la sonde du 2026-12-17 (vmnet en root sans entitlement ; pont Wi-Fi non concluant) | moyenne, risque macOS |
| 15f (fait, essais réels avec de faux outils, voir `phase-15f.md`) | Tunnels Cloudflare (rapide, nommé à jeton) et Tailscale (`serve`, Funnel explicite) pilotés par `fv-netd` à partir d'outils installés par l'utilisateur, redirection locale automatique ou adresse de la VM (pont, hôte seul), adresse IP des VM sans bail apprise des trames, détection Tailscale / Cloudflare WARP ; **à valider avec les vrais `cloudflared` et `tailscale`** | petite à moyenne |
| 15g (fait, voir `phase-15g.md`) | Éditeur graphique de la topologie (fenêtre « Topologie du réseau »), reprise des secrets (mot de passe de proxy, jeton de tunnel nommé) après un redémarrage du démon, choix du chemin des outils de tunnel dans l'app, compteur « retardés » exact, aide `fvctl` entièrement en français, guide utilisateur `guide-reseau.md` | moyenne |

Chaque étape : tests unitaires de `fv-net`, essais réels sur VM jetables (jamais `win11`/`win11-test`), deux moteurs.

## 6. Risques

- vmnet en root : **fonctionne** sans entitlement (sonde du 2026-12-17) ; repli BPF conservé en option (Ethernet filaire seulement). Le pont Wi-Fi reste à confirmer.
- Débit par un démon intermédiaire : viser ≥ 1 Gbit/s, mesuré dès 15a.
- Exposition publique (ports 0.0.0.0, tunnels) : désactivée par défaut, avertissements explicites.

## 7. Bilan de l'étape 3 (réseau avancé)

Étapes 15a à 15g faites : réseaux nommés (Partagé, Interne, Isolé, Pont, Hôte seul), plusieurs cartes, DHCP et réservations,
DNS local, redirections, pare-feu, câble, statistiques, capture et analyseur, liens dégradés, sortie par VPN/proxy, assistant
privilégié, tunnels Cloudflare/Tailscale, éditeur de topologie, guide (`guide-reseau.md`).
Reste à valider par l'utilisateur sur son matériel : pont sur un adaptateur Ethernet USB avec câble branché ; tunnels avec les
vrais `cloudflared` et `tailscale` (essais faits seulement avec de faux outils).
Règle apprise : le démon `fv-netd` ne lit jamais le Trousseau (une lecture par un autre binaire que le créateur ouvre une
fenêtre bloquante) ; un client (app, `fvctl`) qui a créé les secrets les lui rend (`PendingSecrets`, `client::resume_secrets`).
