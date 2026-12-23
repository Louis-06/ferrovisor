English version: [networking-guide.md](en/networking-guide.md)

# Guide du réseau de Ferrovisor

Ce guide explique, sans jargon, comment brancher vos machines virtuelles (VM). Il suppose seulement que vous savez
lancer une VM. Chaque réglage existe dans l'app (fenêtre « Réseaux », fiche d'une VM, fenêtre « Topologie du réseau »)
et en ligne de commande (`fvctl`, dont l'aide est en français : `fvctl network --help`).

## 1. L'idée en une minute

Une VM a une ou plusieurs **cartes réseau**. Chaque carte est branchée par un **câble** sur un **réseau virtuel**, un peu
comme une prise sur un commutateur. Le réseau décide qui voit qui et par où l'on sort vers Internet.

Pour tout voir d'un coup : menu **Machine > Topologie du réseau…** (⌥⌘T), ou le bouton « Topologie… » de la fenêtre « Réseaux ». En ligne de commande : `fvctl network topology` (ou `--json`) décrit les mêmes nœuds et liens, avec le même calcul (sans les débits en direct).

## 2. Les types de réseau et quand les choisir

| Type | Ce que c'est | À choisir quand |
|---|---|---|
| **Partagé** | La VM sort sur Internet par le Mac (comme une box). Elle reçoit une adresse automatique. | Cas courant : naviguer, installer des mises à jour. C'est le réseau « partage » créé d'office. |
| **Interne** | Les VM d'un même réseau se parlent, avec adressage automatique. Pas de sortie vers Internet. | Un petit laboratoire de plusieurs VM (serveur + client). |
| **Isolé** | Comme Interne, mais sans adressage automatique sauf si vous l'activez. | Une VM suspecte, ou un test où vous réglez tout à la main. |
| **Pont** | La VM apparaît sur votre réseau local (ou sur un adaptateur Ethernet USB) comme un vrai appareil. | Elle doit être joignable par les autres appareils de la maison ; ou un adaptateur USB dédié. Demande l'assistant (section 10). |
| **Hôte seul** | La VM et le Mac se voient, personne d'autre. | Développer sur la VM et la joindre depuis le Mac, sans Internet. Demande l'assistant. |

## 3. Plusieurs cartes

Une VM arrêtée peut avoir plusieurs cartes (fiche de la VM > Réseau, ou `fvctl vm-nic <vm> add <réseau>`). Exemple : une
carte sur « partage » pour Internet, une seconde sur un réseau Interne pour parler à d'autres VM. Les cartes sont numérotées
à partir de 1. Changer le réseau d'une carte se fait VM arrêtée (`fvctl vm-nic <vm> set 1 <réseau>`) ; dans la topologie,
on glisse la carte d'un réseau à l'autre.

![Onglet Réseau d'une VM Ubuntu : une carte sur « partage », une seconde sur le réseau isolé « Lab »](images/fr/network-tab.png)

## 4. Adresses : DHCP, réservations, noms

- Le **DHCP** donne une adresse à chaque carte au démarrage. `fvctl network leases <réseau>` liste les adresses données.
- Une **réservation** donne toujours la même adresse à une carte : `fvctl network reserve partage 52:54:00:… 10.0.2.50`
  (retrait : `unreserve`). Utile quand une redirection ou un autre appareil vise cette adresse.
- Le **DNS local** : une VM s'atteint par `nom-de-la-vm.ferrovisor` depuis les autres VM du même réseau.

## 5. Redirections de ports (joindre un service de la VM depuis le Mac)

Exemple : un site de test écoute sur le port 80 de la VM « web ». Pour l'ouvrir depuis le Mac sur
`http://127.0.0.1:8080` : `fvctl network forward add partage 8080 web 80`. Seul le Mac y accède (127.0.0.1). La liste et
l'état : `forward list`. Retrait : `forward remove 8080`.

![Fenêtre Réseaux : le port 8080 du Mac est redirigé vers le port 80 de la VM Ubuntu](images/fr/networks.png)

## 6. Pare-feu

Chaque carte a son pare-feu, applicable à chaud. Quatre modèles : « Tout autoriser », « Internet seulement », « Réseau
local bloqué », « Coupé ». Vous pouvez ajouter des règles (la première qui correspond l'emporte) et voir le nombre de
paquets bloqués. `fvctl firewall <vm> template internet_only`, `fvctl firewall <vm> show`.

![Pare-feu d'une carte : les ports 80 et 443 sont autorisés en entrée, tout le reste est bloqué](images/fr/firewall.png)

## 7. Le câble : couper et rebrancher

« Couper le câble » débranche virtuellement la carte : Windows voit « câble débranché ». Cela marche à chaud et sert à
simuler une panne ou à isoler une VM en urgence. `fvctl network cut <vm>` puis `reconnect`. Dans la topologie : menu
contextuel de la carte.

## 8. Statistiques, capture, liens dégradés

- **Statistiques** : débits en direct, compteurs, pertes, connexions (`fvctl network stats <vm>`). Dans la topologie, le trait
  entre une VM et son réseau s'épaissit et s'anime avec le débit.
- **Capture** (façon Wireshark) : `fvctl capture start <vm>` puis `capture show <id>` ; fenêtre « Capture » dans l'app.
  Un filtre simple suffit (`port 443`, `host 10.0.2.15 and tcp`). Le trafic bloqué par le pare-feu est marqué.
- **Liens dégradés** : latence, gigue, perte, débit limité, à chaud, avec des profils prêts (3G, 4G, Wi-Fi médiocre,
  Satellite…) : `fvctl network shape <vm> --profile 4g`. Le compteur « retardés » ne compte que les trames réellement
  retenues avant livraison.

## 9. Sortie par un VPN ou un proxy

Sur un réseau Partagé, une carte peut sortir par une interface précise du Mac (Wi-Fi, Ethernet, VPN, Tailscale, WARP) ou par
un proxy SOCKS5 / HTTP : `fvctl network egress <vm> interface utun4` ou `... socks5 hôte:port --user nom`. Le mot de passe
du proxy va dans le Trousseau, jamais sur disque. **Coupure de sécurité** : si l'interface ou le proxy disparaît, le trafic est
bloqué et non envoyé par une autre voie. Après un redémarrage du démon réseau, la sortie reste coupée jusqu'à ce que l'app
(ou `fvctl`) rende le mot de passe depuis le Trousseau, sans fenêtre : cela arrive tout seul en quelques secondes.

## 10. Pont, Ethernet USB, Hôte seul et l'assistant

Ces modes ont besoin de droits que Ferrovisor n'a pas : un petit **assistant** privilégié. Il n'est jamais installé sans votre
accord. `fvctl net-helper status` dit s'il est prêt ; `net-helper install-command` affiche la commande à lancer vous-même
(avec `sudo`) ; `net-helper uninstall-command` affiche celle qui le retire. Dans l'app : fenêtre « Réseaux » > Assistant.
`fvctl net-helper interfaces` liste les interfaces utilisables (adaptateurs USB repérés).
Pont sur Wi-Fi : certains routeurs refusent plusieurs adresses sur une même connexion Wi-Fi ; l'Ethernet filaire est plus sûr.

## 11. Tunnels Cloudflare et Tailscale

Un tunnel rend un service de la VM joignable de l'extérieur sans ouvrir votre box. Ferrovisor pilote les outils **que vous
avez installés vous-même** (`cloudflared`, `tailscale`) ; il ne télécharge rien. Si l'outil est ailleurs que d'habitude,
choisissez son chemin dans la fenêtre des tunnels (« Choisir… ») ou `fvctl tunnel tools --set`.

- **Cloudflare rapide** : une adresse `https://….trycloudflare.com` temporaire, sans compte (nouvelle à chaque lancement).
- **Cloudflare nommé** : votre nom de domaine, avec le jeton du tableau de bord Cloudflare (stocké dans le Trousseau).
- **Tailscale** : accessible de vos appareils Tailscale ; « Funnel » l'ouvre à tout Internet (confirmation explicite).

Un tunnel exposé à tout Internet demande toujours une confirmation. Après un redémarrage du démon, un tunnel nommé reprend
seul : l'app lit le jeton dans le Trousseau et le lui rend.

## 12. La topologie

Fenêtre « Topologie du réseau » : à gauche Internet et le Mac (avec ses interfaces), au milieu les réseaux (icône et couleur
selon le type), à droite les VM, puis les tunnels. Les traits montrent câble (coupé en rouge), pare-feu, lien dégradé,
sortie imposée et débit.

- **Glisser une carte de VM d'un réseau à l'autre** la déplace. VM en marche : refus clair, arrêtez-la d'abord.
- **Tirer un lien d'une VM vers un réseau** ajoute une carte.
- **Menu contextuel** : couper/rebrancher, ouvrir capture, statistiques, pare-feu, retirer une carte, supprimer un réseau
  (avec confirmation). Bouton « + » : créer un réseau.
- Les cartes se déplacent à la souris ; positions et zoom sont mémorisés (`topology-layout.json`). « Réorganiser » remet la
  disposition automatique. Zoom et défilement ; VoiceOver lit chaque élément.

![Topologie : Internet et le Mac à gauche, les réseaux au milieu, les VM à droite](images/fr/network-topology.png)

## 13. Recettes

**Exposer un site de test de ma VM à mon téléphone**
1. VM sur « partage ». Redirection : `fvctl network forward add partage 8080 web 80`.
2. Tunnel Tailscale (téléphone sur le même tailnet) : `fvctl tunnel add web tailscale-serve --port 8080 --mode https`, puis
   `fvctl tunnel start <id>` ; l'adresse s'affiche. Ou Cloudflare rapide si le téléphone n'a pas Tailscale.
3. Arrêtez le tunnel (`tunnel stop <id>`) quand vous avez fini.

**Tester mon appli en 3G**
`fvctl network shape <vm> --profile 3g` (à chaud). Pour revenir à la normale : `fvctl network shape <vm> --profile none`
(voir `fvctl network shape --help`). Dans l'app : fiche de la VM > Réseau > « Qualité du lien ».

**Isoler une VM suspecte**
Arrêtez-la, mettez sa carte sur un réseau **Isolé** (ou appliquez le modèle « Coupé » du pare-feu, ou coupez le câble à chaud).
Lancez une capture pour voir ce qu'elle tente de joindre.

**Mettre une VM sur mon réseau local**
1. Installez l'assistant (section 10). 2. Créez un réseau Pont : `fvctl network create maison --type bridge --interface en0`.
3. VM arrêtée, carte sur « maison » ; elle reçoit une adresse de votre box. Un adaptateur Ethernet USB dédié est plus fiable que le Wi-Fi.

## 14. En cas de problème

- « VM en marche » lors d'un déplacement de carte : arrêtez la VM d'abord.
- Pas d'adresse dans la VM : vérifiez le câble (non coupé) et le modèle de pare-feu.
- Pont sans effet : `fvctl net-helper status` ; l'assistant doit être « prêt ».
- Sortie bloquée après un VPN/proxy perdu : c'est voulu (coupure de sécurité) ; rétablissez-le ou `network egress <vm> default`.
