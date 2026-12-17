# Phase 15f : tunnels Cloudflare et Tailscale, adresse IP des VM en pont

Sixième lot de l'étape 15 (`docs/conception-reseau.md`). Ferrovisor **pilote** des outils que l'utilisateur installe lui-même :
`cloudflared` et `tailscale`. Il ne les télécharge, ne les installe et ne les embarque jamais ; s'ils manquent, il le dit avec la
commande d'installation suggérée. Aucun essai de cette étape n'a contacté Cloudflare ni Tailscale (voir section 6).

## 1. Ce qui a été construit

| Fonction | Où |
|---|---|
| Tunnel rapide Cloudflare (sans compte) | `cloudflared tunnel --no-autoupdate --url http://127.0.0.1:<port>` ; l'URL `https://….trycloudflare.com` est lue dans la sortie |
| Tunnel nommé Cloudflare (jeton) | `cloudflared tunnel --no-autoupdate run` avec le jeton dans la variable `TUNNEL_TOKEN` |
| Tailscale serve (tailnet) | `tailscale serve --bg --tcp=<port> tcp://127.0.0.1:<redirection>` (ou `--https=` / `--http=` pour le web) ; retrait `tailscale serve --tcp=<port> off` |
| Tailscale Funnel (public, explicite) | `tailscale funnel --bg --https=443 http://127.0.0.1:<redirection>` ; retrait `tailscale funnel --https=443 off` |
| Détection fiable de l'interface Tailscale et de WARP | `fv-net/src/egress.rs` : `network interfaces` |
| Adresse IP d'une VM sur un pont ou en hôte seul | `fv-net/src/daemon.rs` + `pkt.rs::learn_source_ip` |

Code : `crates/fv-net/src/tunnel.rs` (définitions, détection des outils, commandes, supervision), `crates/fv-core/src/tunnel.rs`
(API de la façade), `crates/fv-ffi/src/tunnel.rs`, `crates/fvctl` (`fvctl tunnel …`), app : `TunnelViews.swift`, `TunnelModel.swift`,
`FerrovisorKit/TunnelLogic.swift`.

## 2. Où vivent les processus : `fv-netd`, jamais l'assistant root

Choix : la **supervision des processus est dans `fv-netd`** (processus utilisateur), les **définitions dans `FV_HOME/tunnels.json`**
et l'API dans `fv-core`.

- Un tunnel doit survivre à la commande `fvctl` qui le crée (éphémère) et vivre **exactement aussi longtemps que la carte réseau
  de la VM**. `fv-netd` est le seul processus qui a ces deux propriétés : il est lancé avec la première carte, il connaît les cartes
  (présence, adresse IP apprise) et il quitte quand la dernière disparaît. Un processus par app aurait disparu avec l'app et fait
  dépendre `fvctl` de l'app.
- L'assistant `fv-net-helper` (root) ne lance jamais rien et n'est pas concerné : aucun `cloudflared`/`tailscale` ne tourne en root.
- Les lancements se font par `fv-core` (`tunnels_vm_up` dans `fv-backend/netcards.rs`, juste après l'attache des cartes) : le démon
  démarre les tunnels « toujours » de la VM ; il les arrête à la déconnexion de la dernière carte de la VM, à l'arrêt du démon
  (SIGTERM) ou par `fvctl tunnel stop`.
- Protocole du démon (`proto.rs`) : `TunnelsVmUp {vm, tokens}`, `TunnelStart {id, token}`, `TunnelStop`, `TunnelStatuses`, `TunnelsSync`.
- Restes d'un démon mort sans prévenir (`kill -9`) : au démarrage suivant, `reap_stale` retire les `cloudflared` orphelins (fichier
  `run/tunnel-<id>.pid`, processus vérifié par sa ligne de commande) et les publications `tailscale serve` faites par Ferrovisor
  (marqueur `run/tunnel-<id>.ts`), puis relance les tunnels « toujours » des cartes restaurées.

### Chaîne réseau

- **Réseaux Partagé et Interne** : à l'ajout d'un tunnel, Ferrovisor crée une **redirection de port 127.0.0.1** vers la VM (port libre
  choisi, stocké dans le tunnel). Elle porte l'étiquette `tunnel:<id>` (champ `label` de `PortForward`), apparaît dans
  `fvctl forward list` (« créée pour tunnel:… ») et **ne se supprime qu'avec le tunnel**. L'outil vise `127.0.0.1:<redirection>`.
- **Pont et Hôte seul** : pas de redirection (l'interface n'est pas une passerelle Ferrovisor) ; l'outil vise **directement
  l'adresse IPv4 de la VM**, apprise par le démon (section 4). Tant qu'elle est inconnue, le tunnel est « en attente ».
- Seul le **TCP** est relayé. Cloudflare : **HTTP et HTTPS seulement** ; l'option `--https` indique que le service de la VM parle
  HTTPS (`--no-tls-verify`, la liaison étant locale).
- Une carte liée à un tunnel ne peut pas changer de réseau ni être retirée tant que le tunnel existe (message explicite).
  Supprimer la VM supprime ses tunnels, leurs redirections, leurs jetons et leurs journaux. Un clone ne copie aucun tunnel.

## 3. Sécurité

- **Public = confirmation explicite.** Créer un tunnel Cloudflare ou un Funnel Tailscale est refusé sans `--confirm-public`
  (`confirm_public` dans l'API, case dans l'app) ; le texte d'avertissement est : « le service … devient PUBLIC sur Internet, sans
  authentification de Ferrovisor ». Il reste affiché dans la liste de l'app. Un `tailscale serve` simple (tailnet) n'en exige pas.
- **Jeton du tunnel nommé** : Trousseau macOS (service `io.github.ferrovisor.proxy`, compte `tunnel:<id>`, `FV_SECRET_SERVICE` pour
  un autre service), lu par `fvctl`/l'app puis transmis **en mémoire** à `fv-netd` ; jamais dans `tunnels.json`, `netd-cards.json`,
  un argument de processus (`ps`), ni le journal (toute occurrence du jeton y est remplacée par `***`). Le processus `cloudflared`
  le reçoit **uniquement par `TUNNEL_TOKEN`**. `fvctl` lit le jeton sur l'entrée standard (`--token-stdin`) ou `FV_TUNNEL_TOKEN`.
  Limite inhérente : l'environnement d'un processus de votre compte reste lisible par vous (`ps eww`).
- **Trousseau et binaire reconstruit** : sur le Trousseau classique, un binaire différent déclenche la fenêtre « Accès au trousseau »
  qui bloque la lecture. Les affichages (`tunnel list`, app) n'utilisent donc que `secret::exists` (attributs seulement, aucune
  invite) ; les lectures du jeton (`tunnel start`, démarrage de la VM) ont un délai (15 s et 4 s) et expliquent quoi faire. Bug trouvé
  et corrigé pendant les essais : `tunnel list` se bloquait sur cette fenêtre.
- **Ports locaux sur 127.0.0.1 uniquement.** Aucune exposition sur 0.0.0.0.
- **Outils** : jamais téléchargés. Détection : chemin choisi (`fvctl tunnel tools --set cloudflared=/chemin`, stocké dans
  `tunnels.json`), sinon `FV_CLOUDFLARED` / `FV_TAILSCALE`, `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, et pour Tailscale
  `/Applications/Tailscale.app/Contents/MacOS/Tailscale`. Un chemin choisi ou imposé inutilisable est une erreur (pas de repli sur un
  autre binaire). Messages : `brew install cloudflared` ; Tailscale : app depuis https://tailscale.com/download (ou `brew install
  tailscale`). Rien n'est exécuté par Ferrovisor pour installer.

## 4. Adresse IP des VM sur un pont ou en hôte seul

Avant : « - » (pas de bail `fv-netd`). Maintenant `fv-netd` **apprend l'adresse source** des trames ARP (adresse de l'expéditeur) et
IPv4 émises par la carte (`pkt::learn_source_ip`, appelée sur chaque trame reçue d'une carte) :

- seules comptent les trames dont l'adresse MAC source est celle de la carte (pour ARP, aussi l'adresse MAC de l'expéditeur) ;
- ignorées : 0.0.0.0 (sondes ARP, DHCP), diffusion, multicast, loopback, classe E, lien-local 169.254/16 (adresse que Windows s'attribue
  sans DHCP) ;
- la dernière adresse vue l'emporte (bail renouvelé) ; le bail DHCP de `fv-netd` reste prioritaire sur les réseaux qui en ont.
- Sans agent. Affichée par `fvctl status`, `fvctl network show`, `fvctl network stats` et l'app (carte de la VM) ; l'app relit les
  cartes chaque seconde tant qu'une carte n'a pas d'adresse.

## 5. Interface Tailscale et Cloudflare WARP

`network interfaces` (et le menu « Sortie » de l'app) distinguaient mal les deux : la plage CGNAT 100.64.0.0/10 est partagée.
Règle (`egress::classify`) pour une interface `utun`/`ppp`/`ipsec` :

1. adresse confirmée par `tailscale ip -4` → **Tailscale** (la commande n'est lancée que si une interface `utun` porte une adresse du CGNAT) ;
2. adresse dans **100.96.0.0/12** → **Cloudflare WARP** (« Cloudflare WARP (utun6) », type `warp`, icône nuage) ;
3. autre adresse du CGNAT (100.64/10) → Tailscale ;
4. sinon VPN.

Correction factuelle : l'interface `utun6` (100.96.0.1) testée en 15d est **Cloudflare WARP**, pas Tailscale (non installé sur ce Mac).
`docs/phase-15d.md` est corrigé. La sortie par `interface utunN` (15d) fonctionne pour Tailscale comme pour tout `utun`.

## 6. Essais réels (clone jetable de `base-sb`, supprimé ensuite)

`FV_HOME="$HOME/Library/Application Support/Ferrovisor-tests"`. Faux outils dans le scratchpad (`fake/cloudflared`, `fake/tailscale`,
scripts shell qui notent leurs arguments et leur environnement, impriment une sortie réaliste de `cloudflared` — URL
`https://….trycloudflare.com` dans un cadre, « Registered tunnel connection » — et **relaient vraiment** : `curl` vers le port local
donné). Petit serveur HTTP dans Windows (`TcpListener` PowerShell lancé par `-EncodedCommand`, règle de pare-feu Windows du clone).

| Essai | Résultat |
|---|---|
| `fvctl tunnel tools` sans outil installé | `cloudflared : introuvable. … brew install cloudflared` ; Tailscale : app depuis tailscale.com |
| `tunnel add … cloudflare-quick` sans outil | refus avec la commande d'installation ; rien créé |
| `tunnel add … cloudflare-quick --port 8080` sans `--confirm-public` | refus avec l'avertissement « PUBLIC » |
| Ajout VM arrêtée, puis démarrage de la VM | redirection `127.0.0.1:51724 -> tun15f:8080` créée (« créée pour tunnel:e9128d ») ; tunnel lancé avec la VM, URL `https://fake-relay-demo.trycloudflare.com` lue, copiée avec `--copy` |
| Chaîne redirection -> VM | le faux `cloudflared` fait `curl http://127.0.0.1:51724` : « Bonjour depuis Windows 15f DESKTOP-… » ; compteurs de la redirection : 9 connexions acceptées |
| Faux `cloudflared` cassé (erreur de syntaxe, code 2) | relances avec attente croissante (« relance 4 dans 16 s »), cause dans le journal |
| Tunnel nommé, jeton sur l'entrée standard | Trousseau réel (service d'essai) ; `tunnels.json`, `networks.json` et tout `FV_HOME` sans le jeton ; le faux outil reçoit `args: tunnel --no-autoupdate run` et `TUNNEL_TOKEN` en environnement ; `ps` : aucun jeton dans les arguments ; journal : masqué |
| `tailscale-serve --port 8080 --listen-port 18080` | `serve --bg --tcp=18080 tcp://127.0.0.1:51857`, relais vers Windows OK ; `tunnel stop` : `serve --tcp=18080 off` |
| Funnel sans `--confirm-public` | refusé ; avec : `funnel --bg --https=443 http://127.0.0.1:…`, retrait `funnel --https=443 off` à l'arrêt de la VM |
| Arrêt de la VM | tous les tunnels arrêtés, aucun processus restant, retraits Tailscale faits |
| `kill -9` de `fv-netd` puis redémarrage | « processus cloudflared 11948 orphelin arrêté », tunnel « toujours » relancé |
| Changer la carte d'une VM qui a un tunnel | refusé : « supprimez-le d'abord (fvctl tunnel remove …) » |
| Suppression de la VM | ses tunnels, redirections, journaux et entrée du Trousseau supprimés |
| Hôte seul (`hote`) | IP **10.0.3.3** affichée (apprise des trames), identique à `ipconfig` de Windows ; tunnel rapide visant directement `10.0.3.3:8080` : relais OK, aucune redirection créée |
| Pont (`pontwifi`, en0) | IP **192.168.0.196** (DHCP du réseau réel), identique à `ipconfig` ; `curl` du Mac vers la VM OK ; tunnel rapide visant `192.168.0.196:8080` : relais OK |
| `fvctl tunnel list` après reconstruction du binaire | bug trouvé (fenêtre du Trousseau) puis corrigé (`secret::exists`) |

Non reproduit : WARP était déconnecté pendant les essais (`utun6` sans IPv4) ; la classification WARP / Tailscale est couverte par les
tests unitaires (`noms_lisibles_des_interfaces`, `plages_warp_et_cgnat`), pas par un essai sur l'interface réelle. L'interface de
l'app a été compilée et sa logique testée (`TunnelLogicTests`), pas pilotée à l'écran.
Un essai a remplacé le presse-papiers du Mac par l'URL factice (`tunnel start --copy`).

## 7. À valider quand l'utilisateur aura installé cloudflared / Tailscale

Aucun de ces essais n'a été fait (rien n'est installé ; règle : ne contacter ni Cloudflare ni Tailscale). Préparer une VM jetable
(`fvctl clone base-sb essai-tunnel`), un serveur web dans Windows (port 8080) et :

### Cloudflare (`brew install cloudflared`)

```sh
export FV_HOME="$HOME/Library/Application Support/Ferrovisor-tests"
fvctl tunnel tools                                   # doit afficher le chemin et la version de cloudflared
fvctl start essai-tunnel
fvctl tunnel add essai-tunnel cloudflare-quick --port 8080 --confirm-public
fvctl tunnel list                                    # attendu : [connecté] et une URL https://….trycloudflare.com
curl -i "$(fvctl tunnel url <id>)"                   # depuis un autre appareil/réseau : page de Windows
fvctl tunnel logs <id>                               # connexions « Registered tunnel connection »
fvctl tunnel stop <id>; fvctl tunnel start <id>      # nouvelle URL à chaque lancement
fvctl stop essai-tunnel && pgrep -fl cloudflared     # attendu : plus aucun processus
```

À vérifier : l'URL est bien lue sur la **vraie** sortie (format du cadre), l'état passe à « connecté » (message « Registered tunnel
connection » ; sinon repli après 20 s), la relance après `pkill cloudflared` (attendu : relance, puis abandon après 5 relances en 10 min),
et que `~/.cloudflared/config.yml` éventuel ne perturbe pas le tunnel rapide (connu : cloudflared l'ignore mal).

Tunnel nommé : créer le tunnel dans Cloudflare Zero Trust (Réseaux, Tunnels), copier le jeton, y déclarer un nom d'hôte public vers
le service que `fvctl tunnel add` indique (`http://127.0.0.1:<port>`) :

```sh
pbpaste | fvctl tunnel add essai-tunnel cloudflare-named --hostname app.exemple.fr --port 8080 --token-stdin --confirm-public
fvctl tunnel list                                    # attendu : [connecté] https://app.exemple.fr
ps -axo args | grep '[c]loudflared'                  # attendu : « tunnel --no-autoupdate run », aucun jeton
fvctl tunnel set-token <id> --token-stdin            # remplacement du jeton (jeton faux : « jeton refusé », pas de relance)
```

### Tailscale (app depuis https://tailscale.com/download, connectée à un tailnet)

```sh
fvctl tunnel tools                                   # attendu : chemin de l'app, état Running, nom DNS du Mac
fvctl network interfaces                             # l'interface de Tailscale doit être « Tailscale (utunN) », WARP « Cloudflare WARP »
fvctl tunnel add essai-tunnel tailscale-serve --port 8080 --mode https
fvctl tunnel start <id>; tailscale serve status      # attendu : https://<mac>.<tailnet>.ts.net -> http://127.0.0.1:<redirection>
curl https://<mac>.<tailnet>.ts.net/                 # depuis un autre appareil du tailnet
fvctl tunnel stop <id>; tailscale serve status       # attendu : plus de publication
fvctl tunnel add essai-tunnel tailscale-serve --port 8080 --funnel --confirm-public   # seulement si Funnel est activé sur le tailnet
fvctl network egress essai-tunnel interface utunN    # sortie de la VM par Tailscale (utunN : voir « network interfaces »)
```

À vérifier : la syntaxe `--tcp=N` / `--https=N` / `off` de la version installée de `tailscale` (les messages d'erreur de la commande
sont repris dans l'état du tunnel), le retrait propre à l'arrêt de la VM, le comportement quand Tailscale est déconnecté (état
« erreur », contrôle toutes les 20 s) et la distinction Tailscale / WARP quand les deux sont actifs.

## 8. Limites et points douteux

- Les noms des messages de `cloudflared` (cadre de l'URL, « Registered tunnel connection ») et la syntaxe de `tailscale serve` sont
  ceux des versions récentes, **non vérifiés contre les vrais outils** (voir section 7).
- Un tunnel rapide a une **nouvelle URL à chaque (re)lancement**, y compris après une relance automatique.
- Après un redémarrage de `fv-netd` (mort), un tunnel nommé ne reprend pas seul : le jeton n'est pas relu (comme le mot de passe du
  proxy en 15d) ; `fvctl tunnel start <id>` ou le redémarrage de la VM le relance. Les tunnels rapides et Tailscale reprennent.
- Tunnel nommé : le nom d'hôte est celui du tableau de bord Cloudflare ; Ferrovisor ne le crée pas (pas de compte, pas d'API).
- Pas de suivi permanent de `tailscale serve` côté Tailscale (une publication retirée à la main n'est pas détectée ; l'état « connecté »
  vérifie seulement que Tailscale est `Running`).
- Un tunnel sur un réseau Pont suppose que le Mac joint la VM par l'interface pontée (vérifié en Wi-Fi, `en0`).
- L'app ne propose pas encore de choisir le chemin d'un outil (réglable par `fvctl tunnel tools --set`).
- Le presse-papiers est écrasé par `fvctl tunnel start --copy` / `url --copy` (voulu).
