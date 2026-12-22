# Phase 15g : éditeur de topologie, finitions, guide

## 1. Éditeur de topologie

Ouverture : menu **Machine > Topologie du réseau…** (⌥⌘T) ou bouton « Topologie… » de la fenêtre « Réseaux ».

Logique pure et testée (depuis l'étape 19h, lot 2, elle est en Rust dans `fv-core` : `logic::topology`, `topology_layout`, `topology_actions`, exposée par `fv-ffi` ; `fvctl network topology` la décrit en texte ; seul `TopologyStore` reste en Swift dans `FerrovisorKit` ; vues minces dans `app/Sources/Ferrovisor/Topology*.swift`). Les trois blocs ci-dessous gardent leurs anciens noms Swift :
- `TopologyLogic` : graphe (nœuds Internet, Mac, interfaces, proxys, réseaux, VM, tunnels ; liens carte, NAT, pont, hôte, redirections, sortie imposée, tunnels), niveaux de débit (épaisseur et animation du trait).
- `TopologyLayout` : disposition automatique en colonnes (Internet/Mac, réseaux, VM, tunnels) par barycentre, positions déplacées conservées, zoom 0,4 à 2 ; `TopologyStore` mémorise positions et zoom dans `topology-layout.json` (dossier de données de Ferrovisor, ou `FV_HOME`).
- `TopologyActions` : règles d'actions permises (déplacer, ajouter, retirer une carte, couper, supprimer un réseau) avec refus en clair, par exemple VM en marche : « arrêtez-la pour déplacer sa carte ».
- Rafraîchissement 1 s, sans reconstruire la disposition quand rien ne change. Mode sombre, étiquettes VoiceOver.

## 2. Finitions

- Compteur « retardés » (liens dégradés) : ne compte plus que les trames réellement livrées en retard (`shaping.rs`, test dédié).
- Reprise après redémarrage de `fv-netd` : le démon ne lit jamais le Trousseau (`SecKeychainSetUserInteractionAllowed(0)` à son démarrage ; essai concluant : un accès par un autre binaire ouvre « Accès au trousseau » et bloque). Il expose `PendingSecrets` (cartes avec proxy à mot de passe, tunnels nommés sans jeton) ; `fv_net::client::resume_secrets` (appelé par les statistiques et la liste des tunnels de `fv-core`, donc par l'app et `fvctl`) relit les secrets avec `secret::get_timeout` (4 s) et les renvoie. Au plus une requête toutes les 3 s, nouvel essai d'un secret introuvable après 60 s. Tant que le secret manque, la sortie reste coupée (aucune fuite).
- Choix du chemin de `cloudflared` / `tailscale` dans l'app (fenêtre des tunnels : source du chemin, « Choisir… », « Détection automatique »).
- Libellés : « Couper le câble » / « Rebrancher le câble » partout. Aide `fvctl` entièrement en français (modèle, titres, `help`) avec un test qui refuse tout reste d'anglais ou argument sans description ; `fvctl network --help` renvoie vers `vm-nic`, `firewall`, `capture`, `net-helper`, `tunnel`.

## 3. Essais

- Swift : tests du graphe, de la disposition, des actions, des aides d'outils de tunnel ; test réel opt-in `RealMoveTests` (variables `FV_REAL_MOVE_*`).
- Réel (clone de `base-sb`, FV_HOME de test) : carte déplacée par la même API que l'éditeur (`VmService.setNicNetwork`) partage -> hôte seul -> pont `pontwifi`, adresse obtenue à chaque fois (10.0.2.100, 10.0.3.4, 192.168.x.z) ; déplacement VM en marche refusé sans rien changer.
- Réel : tunnel nommé avec faux `cloudflared`, `kill -9` de `fv-netd`, redémarrage : `pending_secrets` liste le tunnel, le client le relance.
- Rust : test `proxy_avec_mot_de_passe_renvoye_par_le_client_apres_redemarrage_du_demon`, aide `fvctl`.

## 4. Points douteux

- Aucune vérification visuelle de l'éditeur (pas d'app lancée) : à regarder à la main (lisibilité, glisser-déposer, animations).
- Dans le processus de `swift test`, l'assistant apparaît « non prêt » (il refuse les appelants inconnus) : sans conséquence dans l'app.
- Les messages d'erreur d'analyse de clap (« a value is required… ») restent en anglais.
- Pont USB avec câble et vrais outils de tunnel : à valider par l'utilisateur.
