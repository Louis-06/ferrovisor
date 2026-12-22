# Étape 19h, lots 1, 2 et 3 : la logique de l'app descend dans `fv-core` (exposée par `fv-ffi`)

Date : 2026-12-22. Voir `docs/plan-rust-max.md` (étape 19h, décision D4 : on commence par ce qui est partagé avec la CLI).
Le lot 1 est décrit dans les sections 1 à 6 ; le lot 2 (topologie) dans la partie « Lot 2 » plus bas ; le lot 3 (Cohérence,
redimensionnement, groupes d'applications, transferts de fichiers, capture) dans la partie « Lot 3 », suivie du bilan de l'étape.

## 1. Ce qui a été déplacé

Dix fichiers Swift de logique pure (aucune vue SwiftUI) ont été supprimés de `app/Sources/FerrovisorKit/` :
`LinuxCreation`, `TunnelLogic`, `NetworkLogic`, `NetworkLogic15b`, `NetworkLogic15d`, `NetworkLogic15e` (aide réseau),
`ImageCatalogLogic`, `SnapshotLogic`, `EngineSummary`, `MissingToolsHint` (1 476 lignes), avec leurs dix fichiers de tests
(1 030 lignes). La logique de `LinuxDesktopLogic` (bureau par défaut, offre, minimums, requête) est passée en Rust avec eux.

Où elle est maintenant :

| Rust | Contenu |
|---|---|
| `crates/fv-core/src/logic/text.rs` | tailles, durées, débits, pluriels (mêmes textes que Swift) |
| `logic/catalog.rs` | catalogue d'images : état, choix de disque, notes, progression de téléchargement |
| `logic/snapshot.rs` | textes et confirmations des instantanés, nom de clone |
| `logic/engine.rs` | résumé du moteur, conversion, retour arrière |
| `logic/linux_creation.rs` | sources, distributions, identifiants, bureau, plan de création Linux |
| `logic/tunnel.rs` | formulaire de tunnel, textes d'état, outils, rechargement |
| `logic/network.rs` | réseaux, pare-feu, redirections, formes de trafic, sortie, ponts, aide réseau (commandes, AppleScript) |
| `crates/fv-ffi/src/logic.rs` | enveloppes UniFFI (fonctions, enregistrements, énumérations) vers Swift |
| `crates/fv-backend/src/tools.rs` | `missing_tools_command` (commande `brew install` des outils manquants) |
| `crates/fv-backend/src/common.rs` | `shell_quote_always` (guillemets de coquille, commun à l'app et à la CLI) |

Une seule source de vérité : les nouvelles fonctions appellent les règles existantes au lieu de les recopier :
`fv_image::cloudinit::{validate_username, validate_password}`, `fv_config::validate_name`, `fv_config::LinuxDistro`/`LinuxDesktop`
(minimums du bureau), `fv_net::tunnel::valid_hostname`, `fv_net::firewall::{TEMPLATES, parse_cidr, parse_ports}`,
`fv_net::shaping::{PROFILES, DirShape}`, `fv_net::def::validate_net_name`, `fv_backend::tools::HINT_BUILD_SWTPM`.

`fvctl` : `fvctl doctor` affiche maintenant « Commande suggérée : … » avec la même fonction `missing_tools_command` que le
bandeau de l'app.

## 2. Ce qui reste en Swift, et pourquoi

- `DownloadProgress.swift` (nouveau, petit) : porteur d'état du téléchargement ; ses calculs et son texte appellent Rust.
- `LinuxDesktopLogic` : `hint` et `lines` (texte du conseil du bureau selon la mémoire) restent, ils dépendent de types
  Swift de l'app ; test conservé.
- La recherche des statistiques d'une carte (`first { $0.nic == index }`) : une ligne triviale, faite sur place.
- Toutes les vues SwiftUI : interface pure, rien à descendre.
- Les autres fichiers de logique : `TopologyLogic`, `TopologyLayout`, `TopologyActions` sont passés en Rust au lot 2 (voir plus bas) ;
  `CaptureLogic`, etc. : passés en Rust au lot 3 (voir plus bas) ; leurs appels à la logique déplacée passent par `fv-ffi`.

## 3. Tests portés

- Swift supprimé : 74 `@Test` des dix fichiers + 3 de `LinuxDesktopTests` (bureau par défaut, bureau seul, requête).
- Rust ajoutés, mêmes valeurs attendues : 79 tests dans `fv_core::logic` (`cargo test -p fv-core logic`) + 1 dans
  `fv-backend` (`commande_des_outils_manquants`). Un test Swift de rafraîchissement/adresse/bail reste découpé en trois tests Rust.
- Swift gardés : `CaptureLogicTests` (+ `captureDesPertesSimulees`, qui teste du code Swift restant), `InstallProgressTests`
  (adaptés aux nouveaux noms), nouveau `DownloadProgressTests` (le branchement vers Rust).
- `docs/qemu-exceptions.txt` : les deux exceptions « tests Swift » deviennent une exception sur `logic/engine.rs`.

Vérifications : 1326 tests Rust passent (`FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display`), `swift test` :
227 tests passent, `cargo fmt` et les deux `clippy -D warnings` sont propres.

## 4. Mesures

| | Avant | Après |
|---|---|---|
| `Generated/fv_ffi.swift` | 13 794 lignes, 465 046 octets | 16 706 lignes, 564 256 octets |
| `fv_ffiFFI.h` | 126 699 octets | 204 647 octets |
| Lignes Rust (tous les `.rs`) | 151 055 | 156 391 |
| Lignes Swift (hors `Generated`) | 21 995 | 19 369 |

Le fichier généré grossit d'environ 99 Ko (21 %) : chaque fonction exposée ajoute un morceau de code de liaison. Il est ignoré
par git (`Generated/`), régénéré par `cargo xtask app`.

## 5. Différences de comportement (voulues, mineures)

- Mot de passe Linux : la règle de `fv-image` refuse aussi les caractères de contrôle U+0080 à U+009F (Swift ne refusait que les
  contrôles ASCII).
- Règles de pare-feu : les adresses CIDR et les ports passent par les analyseurs de `fv-net` (les mêmes qu'à l'application de
  la règle) ; ils refusent quelques écritures bizarres (zéros en tête) que l'ancien contrôle Swift laissait passer pour que le
  démon les refuse plus tard.
- Nom d'utilisateur suggéré : suppression des accents par `unicode-normalization` au lieu de Foundation (mêmes résultats testés).
- Nom de réseau : la règle de `fv-net` (32 caractères au plus) est appliquée dès la saisie.
- Dossier « à l'intérieur de » (`is_inside`) : comparaison lexicale, sans traitement du préfixe `/private`.
- Tous les textes affichés sont identiques : un script a comparé chaque littéral des anciens fichiers Swift aux sources Rust ;
  les 72 fragments « absents » sont des morceaux d'interpolation ou de format (`%.1f`, `\(...)`), recontrôlés à la main
  par les tests portés.

## 6. Essai réel

`FV_APP_OUT=… cargo xtask app` construit l'app ; elle démarre avec l'environnement de test et reste stable (aucun plantage,
fenêtre « Ferrovisor » ouverte). La capture de la fenêtre n'a pas été possible (autorisation d'enregistrement d'écran absente) ;
la liste des VM de l'environnement de test (`fvctl list` : base-sb, bureau-kali, bureau-ubuntu) a été vérifiée par la CLI.
Aucune VM démarrée.

---

# Lot 2 : la topologie du réseau (graphe, disposition, règles d'action)

Date : 2026-12-22. Même méthode que le lot 1 (critères du plan : tests portés, app sans les anciens fichiers, mesure de temps,
taille du binding, `fvctl` sur la même règle).

## L2.1 Ce qui a été déplacé

Trois fichiers Swift de `app/Sources/FerrovisorKit/` supprimés (916 lignes) : `TopologyLogic` (graphe), `TopologyLayout`
(disposition), `TopologyActions` (règles d'action), avec leurs trois fichiers de tests (492 lignes, 31 tests).

| Rust | Contenu |
|---|---|
| `crates/fv-core/src/logic/topology.rs` | le graphe : nœuds (Internet, Mac, interfaces, proxys, réseaux, VM, tunnels), liens et pastilles (câble, pare-feu, qualité, sortie), débits par paliers, textes lus par VoiceOver ; adaptateurs depuis les types du cœur (`Net::from_info`, `Nic::from_info`…) |
| `logic/topology_layout.rs` | disposition en colonnes, positions déplacées, étendue du canevas, nœud sous le pointeur, rangs et bouts des liens, zoom |
| `logic/topology_actions.rs` | règles : déplacer, ajouter, retirer une carte, couper le câble, supprimer un réseau, lâcher d'un lien ; textes de confirmation |
| `logic/topology_reference.rs` + `logic/topology_reference/*.txt` | références figées (voir L2.3) |
| `crates/fv-ffi/src/topology.rs` | enveloppes UniFFI : enregistrements `TopoNode`, `TopoEdge`, `TopologyGraph`, `TopologyInput`, `TopoVerdict`…, et fonctions `topologyBuild`, `topologyAutomatic`, `topologyEdgeEnds`, `topologyNodeAt`, `topologyMoveNic`, `topologyDropAction`… |

Une seule source de vérité : les textes et règles déjà descendus au lot 1 sont réutilisés (`logic::network::{egress_title, firewall_title,
needs_helper, template_title, delete_block, can_add_nic}`, `logic::tunnel::{title, state_title}`, `logic::text::rate_text`), et
`EgressInfo` (binding) reprend `Egress::from_config` de la topologie.

Les vues SwiftUI (`TopologyWindow`, `TopologyInspector`, `TopologyModel`) n'appellent plus que ces fonctions. Une fonction de
plus que l'ancien code : `topologyEdgeEnds` donne d'un coup les deux bouts et le milieu de chaque lien (l'ancien code recalculait les
rangs à chaque lien et à chaque dessin) ; `topologyClampNodeCenter` et `topologyAddHandlePoint` portent deux petites règles de
position qui étaient écrites dans les vues.

`fvctl` : nouvelle commande `fvctl network topology` (`--json` possible) qui décrit la topologie en texte avec **la même fonction
`topology::build`** que la fenêtre de l'app (colonnes, état de chaque nœud, liens en phrases). Elle ne lit aucun débit en direct et
ne démarre rien.

## L2.2 Ce qui reste en Swift, et pourquoi

- `TopologyStore.swift` (80 lignes) : le fichier `topology-layout.json` des positions déplacées (lecture, écriture, dossier de
  données, `FV_HOME`) : entrées-sorties et JSON de l'app. Il appelle `topologyClampZoom` (Rust). Le format du fichier ne change pas
  (`{"x":…,"y":…}`).
- Quatre accesseurs sans règle : `Identifiable` sur `TopoNode`/`TopoEdge`, `isNic`, `nicRef`, `graph.node(id)`.
- `TopoTone.color` (traduction en couleurs SwiftUI), `TopologyUI` (état de la fenêtre, sélection, gestes), `TopologyModel` (appels au
  service, rafraîchissement), toutes les vues : interface pure.
- Le `TopologyInput` reçoit seulement les débits des cartes (`TopoStat`), pas les `NicStats` complets (historiques, flux) : l'app les
  convertit en une ligne, pour ne pas faire passer ces tableaux à chaque rafraîchissement.

## L2.3 Tests portés et références figées

- Swift supprimé : 31 `@Test` (12 de la logique, 9 de la disposition, 10 des actions).
- Rust, mêmes valeurs attendues : 12 + 7 + 10 = 29 portés, plus 4 nouveaux (`ponts_vmnet`, `bouts_des_liens`,
  `deplacement_et_poignee`, `graphe_presque_vide` de la disposition), soit 33 tests de règles ; plus les 8 références, 1 test d'ordre
  stable des proxys et 1 mesure ignorée par défaut (`cargo test -p fv-core topology` : 42 tests exécutés).
- Swift gardés (`TopologyStoreTests`) : les 2 tests du fichier de positions et du dossier de données, plus 1 test du format du fichier
  et 2 tests de branchement (`TopologyBindingTests` : graphe, disposition, clic, règles, textes passent bien par Rust).
- **Références obtenues avec l'ancien code Swift** : avant de le retirer, un test Swift temporaire (supprimé depuis) a écrit, pour 8
  topologies, tout le graphe (chaque champ de chaque nœud, lien et pastille), les positions de tous les nœuds, l'étendue du canevas
  et les rangs des liens : l'échantillon (VM en marche et arrêtée), la topologie de disposition, une topologie complexe (6 VM dans
  tous les états, 3 ponts dont une interface absente et une sans lien, un proxy, sortie par interface, tunnels de tous les états,
  redirections, assistant absent, nom accentué, carte sur un réseau supprimé), une topologie vide et trois topologies générées
  (4, 30 et 125 VM, soit 12, 49 et 187 nœuds). Elles sont dans `crates/fv-core/src/logic/topology_reference/` ;
  `topology_reference.rs` refait le même calcul en Rust et compare ligne à ligne : 8 tests, tous identiques.
- Le même test Swift, relancé **via la liaison** (`topologyBuild` puis `topologyAutomatic`, avec les vrais enregistrements UniFFI), a
  donné un résultat identique octet pour octet pour les 8 topologies (aux lignes de rangs près, qui ne sont plus exposées).

Vérifications : `FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display` : 1 397 tests passent (dont les 42 de la
topologie) ; `swift test` : 201 tests passent (227 − 31 + 5) ; `cargo fmt` et les deux `clippy -D warnings` propres.

## L2.4 Mesures

Calcul d'une mise en page (graphe + positions + liens), en microsecondes par appel, moyenne de 300 appels après échauffement,
topologies générées (VM de 1 à 3 cartes, tunnels, redirections ; mêmes entrées des deux côtés), Mac M-series, compilation « release » :

| Nœuds (liens) | Swift avant (graphe + positions + rangs) | Rust seul (graphe + positions + bouts) | Swift via la liaison (graphe + positions + bouts) |
|---|---|---|---|
| 12 (12) | 24 µs | 30 µs | 125 µs |
| 49 (54) | 106 µs | 108 µs | 533 µs |
| 187 (218) | 522 µs | 324 µs | 2 187 µs |

Détail pour 187 nœuds : graphe 267 µs → 1 289 µs ; positions 160 µs → 386 µs ; rangs/bouts des liens 95 µs → 512 µs. En
« debug », l'ancien Swift prenait 4,7 ms à 187 nœuds (le build « debug » n'est pas celui que l'on livre).

Lecture : le calcul en Rust est aussi rapide ou plus rapide que l'ancien Swift ; le surcoût vient de la traversée de la liaison
(copie des textes vers et depuis Rust : chaque nœud et lien passe avec une dizaine de chaînes). Au total la mise en page est environ
4 à 5 fois plus longue qu'avant, **mais** elle reste à 0,1 ms (12 nœuds), 0,5 ms (49) et 2,2 ms (187) : sous une image (16,7 ms).
Elle est refaite au plus une fois par seconde (rafraîchissement) et à chaque déplacement de nœud pour les bouts des liens. Aucune
lenteur perceptible, mais le critère du plan « ne dépasse pas l'ancien temps » n'est pas tenu à la lettre : à noter. Pistes si besoin
un jour : ne faire passer que les champs utiles à la disposition, ou garder le graphe côté Rust (objet UniFFI).

| Taille | Avant | Après (lot 2) |
|---|---|---|
| `Generated/fv_ffi.swift` | 16 706 lignes, 564 256 octets | 18 887 lignes, 629 470 octets (+13 %, +65 Ko) |
| `fv_ffiFFI.h` | 204 647 octets | 218 709 octets (+14 Ko) |
| Lignes Rust (tous les `.rs`) | 159 118 | 163 314 |
| Lignes Swift (app, hors `Generated`) | 19 422 (sources 15 821, tests 3 548) | 18 173 (sources 14 973, tests 3 147) |

## L2.5 Différences de comportement (mineures)

- Les proxys (nœuds et liens vers Internet) sortent maintenant dans un ordre stable (par nom de VM) ; l'ancien Swift parcourait un
  dictionnaire dans un ordre quelconque (la disposition triait déjà les proxys par titre : aucune position ne change).
- Un débit de carte qui dépasserait la capacité d'un entier de 64 bits est plafonné au lieu de faire planter l'app.
- Les tris de noms comparent les octets UTF-8 (Swift : l'ordre canonique Unicode) : identique pour les textes normalisés.
- Toutes les positions, textes, états et liens des 8 topologies de référence sont identiques à l'ancien code.
- Renommages côté Swift : `TopoVM` devient `TopoVm`, `verdict.isAllowed` devient `verdict.allowed`, `deleteNetwork` prend le nom du
  réseau, `TopologyGraph` porte `needsAnimation` comme champ.

## L2.6 Essai réel

`FV_APP_OUT=… cargo xtask app` construit l'app sans erreur ; elle démarre avec `FV_HOME` de test (« Ferrovisor-tests ») et reste
stable (33 secondes observées, aucun message d'erreur, processus ensuite arrêté par son numéro). **La capture de sa fenêtre n'a pas
été faite** : la commande de capture d'écran a été refusée par le mode automatique de l'outil, et il n'y a pas eu de contournement.
Les valeurs affichées sont couvertes par les références ci-dessus (même calcul, via la liaison). `fvctl network topology` a été essayée
sur l'environnement de test : elle décrit ses réseaux, ses trois VM et leurs liens. Aucune VM démarrée.

# Lot 3 : Cohérence, redimensionnement, groupes d'applications, transferts de fichiers, capture

## L3.1 Classement de chaque fichier

| Fichier Swift (lignes) | Décision | Où c'est maintenant |
|---|---|---|
| `CoherenceLogic.swift` (849) | **Logique pure, descendu** : correspondance Windows/Mac des coordonnées, zone de travail, fenêtres à montrer et différences de listes, déroulement de l'entrée dans le mode, raccourcis réservés au Mac, séquence des évènements souris, relais de glisser, filtre des listes périmées, limiteur de réveil, masquage des fenêtres de l'app, zones des poignées de redimensionnement | `fv_core::logic::coherence` (1 941 lignes avec tests) |
| `ResizePlanner.swift` (324) + `ResizeDriver.swift` (47) | **Logique pure, descendu** : anti-rebond, chemin virtio puis agent, réduction sous la limite du pilote, mémorisation, reprises ; le pilote (connexion de l'agent, refus) suit le planificateur | `fv_core::logic::resize` (1 006) |
| `AppGroups.swift` (214) | **Logique pure, descendu** : clé d'application, groupes de fenêtres, fenêtre à activer, ordre de fermeture, nom affiché, planificateur de vie des relais du Dock | `fv_core::logic::app_groups` (573) |
| `FileTransferFlow.swift` (287) | **En partie descendu** : seuil de copie anticipée, textes de taille et de progression, alerte d'échec, titre ; détection du glisser sortant (`DragOutState`) ; état de synchro du presse-papiers (`ClipboardSyncState`, qui était dans `AgentClient.swift`) | `fv_core::logic::file_transfer` (408) |
| `CaptureLogic.swift` (298) | **En partie descendu** : teintes, textes, ligne d'état, arbre de décodage, vidage hexadécimal, blocs de flux, nom d'export, filtre, blocage au démarrage | `fv_core::logic::capture` (625) |
| `AgentClient.swift` (301) | **Déjà une enveloppe** : le protocole est implémenté une seule fois, en Rust (`fv-agent-proto`, `fv_ffi::AgentSession`) ; le client Swift ne fait que passer les appels et convertir les rappels UniFFI en fermetures. Rien à dédoubler. Seule la logique pure qui s'y trouvait (`ClipboardSyncState`, 44 lignes) est descendue | reste (254 lignes) |

## L3.2 Ce qui reste en Swift, et pourquoi

- `ExportJob`, `ExportRegistry`, `ExportOutcome` (`FileTransferFlow.swift`, 150 lignes) : l'attente d'un export par un autre fil
  (`NSCondition`, boucle d'évènements du thread principal) : de la concurrence Foundation, pas des règles. Tests gardés.
- `FileTransferFlow.fileType` : le type de fichier passe par `UTType` (UniformTypeIdentifiers), qui n'existe pas en Rust. Test gardé.
- `CoherenceLayout.desktopSize` : dépend de `DisplayGeometry` (Swift) et du plafond `clampedDisplaySize`. L'enveloppe `CoherenceLayout`
  (`CoherenceBridge.swift`, 111 lignes) garde les `CGRect`/`CGPoint`/`PixelSize` de l'app et ne fait que convertir : aucune règle.
- `CaptureLogic.merge` : la liste d'affichage peut compter 50 000 lignes ; la recopier à travers la frontière toutes les 250 ms
  coûterait bien plus que le calcul (quelques comparaisons). `wiresharkPath` (FileManager) et `CaptureWindowTarget` (identifiant
  de fenêtre `Codable`) restent aussi. `CaptureLogic` n'est plus qu'une enveloppe de 91 lignes qui garde les noms utilisés par la vue.
- `AppGroupInfo.proxyCommand()` : construit les messages de `ProxyKit` (types Swift du relais) à partir du groupe : 8 lignes de glue.
- Les évènements AppKit : `Coherence.swift` (fenêtres, vues, moniteurs d'évènements, Dock), `VMDisplayView`, `CaptureWindow`,
  `DisplayResizeController` (tâche de 150 ms, journal `os.Logger`, appels vers l'écran et l'agent) : interface et système. Ils
  appellent maintenant Rust pour toute décision.
- `AgentClient` / `Forwarder` / `AgentFileEvents` : voir ci-dessus (rappels UniFFI vers fermetures).

## L3.3 Liaison (fv-ffi)

Nouveau fichier `crates/fv-ffi/src/coherence.rs` (1 430 lignes). Pas de copie des gros états à chaque appel :

- Les états qui évoluent sont des **objets UniFFI** gardés côté Rust (un `Mutex` chacun) : `CoherenceFlow`, `PointerSequencer`,
  `DragRelay`, `WindowsSeqGate`, `WakeThrottle`, `AppWindowHider`, `ResizeDriver` (planificateur compris, avec `take_notes()` :
  les phrases du journal, que l'app préfixe du nom de la VM), `ProxyPlanner`, `ClipboardSyncState`, `DragOutState`.
- Les calculs sans état sont des **fonctions** qui prennent des enregistrements petits (`LayoutInfo`, `MacRect`, `PixelRect`…) :
  `layout_windows_point`, `layout_mac_frame`, `coherence_specs`, `coherence_plan`, `app_groups`, `capture_tone`, `capture_hex_lines`…
- Les types déjà exposés sont réutilisés (`WinInfo`, `PixelRect`, `DisplaySize`, `FrameSize`) ; `WinRect` (Swift) a disparu.
- L'arbre de décodage est un enregistrement récursif (`children: Option<Vec<…>>`), accepté par UniFFI.
- `app_key` (Rust, déjà utilisé côté agent) remplace `AppKey` (Swift) : une seule règle de clé d'application.

## L3.4 Tests portés et références figées

- **113 tests Swift portés en `#[test]` avec les mêmes valeurs** : `AppGroupsTests` 14, `ResizePlannerTests` 21 + `ResizeDriverTests` 6
  (27 en Rust), `CoherenceLogicTests` 43 (sauf `desktopSize`, qui reste Swift), `FileTransferFlowTests` + `ClipboardSyncTests` +
  `DragOutStateTests` (15), `CaptureLogicTests` (14, sauf fusion, Wireshark et cible de fenêtre qui restent Swift). Un chemin
  personnel de l'ancien test du presse-papiers est devenu `/tmp/a.txt`.
- **Références figées produites par l'ancien Swift** (comme au lot 2) : avant de supprimer le code, un test Swift temporaire a
  écrit, pour des scénarios pseudo-aléatoires (générateur congruentiel fixé, 11 fichiers, 2,4 Mo en tout), chaque décision, chaque
  texte et chaque nombre de `ResizePlanner` (24 graines × 300 pas, avec les phrases du journal), `ResizeDriver`, `CoherenceLayout`
  (cadres, points, zones de travail, zone utile), `specs`/`plan`/fantômes, `CoherenceFlow` (30 graines), souris (séquenceur, relais,
  barrière, limiteur, masquage), raccourcis (128 codes × 6 combinaisons × 13 caractères) et zones de curseur, groupes et relais,
  transferts (tailles, progression, glisser, presse-papiers) et capture (teintes, textes, arbre, hexadécimal, flux).
  `crates/fv-core/src/logic/app_reference.rs` refait les mêmes scénarios en Rust et compare **ligne à ligne** (11 tests).
  Dans le dépôt, on garde les débuts de chaque fichier (332 Ko dans `app_reference/`, séries réduites : le test les compare
  entièrement) ; avec `FV_REF_FULL=<dossier>` il compare les séries complètes (2,4 Mo, conservées hors dépôt) : **identiques**.
- La comparaison a trouvé deux écarts de reproduction, corrigés dans le Rust : un rectangle de largeur ou hauteur négative
  (`CGRect` « standardise » ses bords pour `contains` et pour la largeur d'une zone de curseur).
- 10 tests Swift de liaison (`CoherenceBindingTests`) vérifient la traversée de la frontière et les enveloppes `CGRect`/`PixelSize`
  avec les valeurs de l'ancien code ; les tests restés en Swift sont gardés (fusion de la capture, Wireshark, cible de fenêtre,
  type de fichier, `ExportJob`/`ExportRegistry`, raccourcis de Cohérence par caractère via `shortcut_reserved_by_mac`).
- Le test Swift temporaire (références + mesures) a été supprimé après usage. Les tests du lot sont comptés dans le bilan.

## L3.5 Mesures

Temps par appel, moyenne après échauffement, build « release », Mac M-series. « Avant » : ancien code Swift ; « Après » : même
appel depuis Swift via la liaison (traduction `CGRect` ↔ enregistrements comprise).

| Appel | Avant (Swift) | Après (via la liaison) | Fréquence réelle |
|---|---:|---:|---|
| `windowsPoint` (un évènement souris) | 0,006 µs | 0,59 µs | ≤ 1 000/s |
| `macFrame` | 0,005 µs | 0,89 µs | par fenêtre et par liste |
| zone de travail | 0,03 µs | 0,99 µs | au battement (2 s) |
| fenêtres + plan, 5 / 20 / 60 fenêtres | 1,3 / 3,5 / 9,2 µs | 18 / 64 / 183 µs | à chaque liste de l'agent |
| groupes d'applications, 5 / 20 / 60 fenêtres | 2,0 / 5,0 / 12 µs | 24 / 62 / 164 µs | à chaque liste |
| `PointerSequencer.move` | 0,02 µs | 0,62 µs | par évènement souris |
| `CoherenceFlow.poll` | 0,003 µs | 0,33 µs | tous les 150 ms |
| `ResizePlanner.poll` / `ResizeDriver.tick` | 0,09 µs | 0,32 µs | tous les 150 ms |
| teinte d'une ligne de capture | 0,008 µs | 0,30 µs | par ligne affichée |
| vidage hexadécimal (1 500 octets) | 770 µs | 157 µs | à la sélection d'un paquet |
| arbre de décodage (100 lignes) | 5,8 µs | 104 µs | à la sélection d'un paquet |
| texte de taille / temps relatif | 0,73 / 0,51 µs | 0,09 / 0,06 µs | rare |
| ligne d'état de la capture | 1,2 µs | 0,97 µs | tous les 250 ms |

Lecture : le calcul en Rust est aussi rapide, ou plus rapide, que l'ancien Swift (le vidage hexadécimal est 5 fois plus rapide, les
textes aussi) ; le surcoût vient, comme au lot 2, de la traversée de la liaison (copie des enregistrements et des chaînes, ≈ 0,3 à
0,6 µs par appel et ≈ 3 µs par fenêtre pour une liste). **Aucun coût perceptible** : le pire cas courant, 60 fenêtres, prend 0,18 ms
par liste de l'agent, soit 1 % d'une image (16,7 ms) ; les évènements souris coûtent moins de 1 µs. Le critère du plan « ne dépasse
pas l'ancien temps » n'est donc pas tenu à la lettre (de 0,3 à 25 µs de plus par appel) ; comme au lot 2, c'est noté. Pour éviter de
copier les gros états à chaque appel, les états qui évoluent restent côté Rust (objets), et `merge` de la capture reste en Swift.
Piste si un jour 183 µs gênait : garder la liste précédente des fenêtres côté Rust (un objet « fenêtres ») pour ne plus la renvoyer.

| Taille | Avant (lot 2) | Après (lot 3) |
|---|---|---|
| `Generated/fv_ffi.swift` | 18 887 lignes, 629 470 octets | 24 054 lignes, 783 272 octets (+27 %, +154 Ko) |
| `fv_ffiFFI.h` | 218 709 octets | 274 244 octets (+55 Ko) |
| Lignes Rust (tous les `.rs`) | 163 314 | 170 792 (+7 478) |
| Lignes Swift (app, hors `Generated`) | 18 173 (sources 14 973, tests 3 147) | 15 313 (sources 13 306, tests 2 007) |

## L3.6 Différences de comportement (mineures)

- Une mise en page invalide (écran ou framebuffer vide) : l'ancien Swift plantait sur `Int(NaN)` dans `displayScalePercent` ; le
  Rust renvoie 100 %. Ce cas n'est jamais atteint (l'app vérifie `isValid` avant).
- L'ordre d'arrêt des relais du Dock quand plusieurs expirent en même temps : l'ancien code suivait l'ordre d'un dictionnaire (donc
  aléatoire) ; le Rust trie par clé (déterministe, testable). Même ensemble d'arrêts.
- Les fichiers du presse-papiers passent de `URL` à chemins (texte) à travers la frontière et sont reconvertis en `URL` ensuite :
  mêmes fichiers. La variante de `localChange` sans fichiers (inutilisée) a disparu.
- Le journal du redimensionnement : mêmes phrases, mêmes préfixes `[nom de la VM]`, écrites juste après chaque appel au lieu d'être
  émises dans l'appel.
- `fvctl capture show --packet` affiche maintenant, pour un paquet coupé, la même explication que la fenêtre Capture
  (`logic::capture::verdict_explanation`), et la clé de verdict est partagée (`logic::capture::verdict_key`, utilisée par la liaison).

## L3.7 Essai réel

- `FV_APP_OUT=… cargo xtask app` : l'app se construit sans erreur (les bindings régénérés sont identiques aux miens) ; elle démarre
  avec `FV_HOME` de test et reste stable 20 secondes sans message d'erreur ; processus arrêté par son numéro.
- Clone de `bureau-ubuntu` en `t19h3-ubu` (`fvctl clone`), démarrage, agent connecté en 45 s ; **redimensionnement** par
  `fvctl agent … resolution` (1280×800 puis retour à 1920×1080, appliqués) ; **transfert de fichiers** Linux vers Mac par
  `fvctl agent … fetch` (2 fichiers, livrés en 0,2 s). Puis arrêt et suppression du clone (`fvctl delete`). Aucun Windows, aucune
  VM de l'utilisateur touchée, presse-papiers du Mac non utilisé.
- **Non essayé réellement** : le mode Cohérence lui-même et le glisser-déposer (ils exigent Windows et la souris) ; ils sont
  couverts par les références figées (mêmes décisions que l'ancien code) et à vérifier à la main avec une VM Windows de test.
  La capture d'écran de la fenêtre n'a pas été faite.

# Bilan de l'étape 19h (lots 1 à 3)

| | Avant 19h | Après le lot 3 |
|---|---:|---:|
| Lignes Rust (tous les `.rs`) | 151 055 | 170 792 |
| Lignes Swift (hors `Generated`) | 21 995 | 15 313 (sources 13 306 : interface 9 823, noyau 2 601, relais et autres 882 ; tests 2 007) |
| Autres langages écrits à la main (sh 884, py 223, C 39) | ≈ 1 150 | ≈ 1 150 |
| **Part de Rust** (Rust / tout ce qui est écrit à la main) | **≈ 87 %** (151 055 / 174 200) | **≈ 91 %** (170 792 / 187 250) |
| `Generated/fv_ffi.swift` | 13 794 lignes, 465 046 octets | 24 054 lignes, 783 272 octets |

- La part de Rust passe d'environ 87 % à 91 % ; elle atteint à peu près la prévision du
  plan (≈ 91 %). Le Swift restant (15 313 lignes) est surtout de l'interface : les vues SwiftUI et AppKit (9 823 lignes), des
  enveloppes de liaison et de l'AppKit (noyau 2 601), les relais du Dock (ProxyKit) et les tests.
- Ce qui reste de logique en Swift, et qui pourrait descendre un jour, par plaisir de cohérence : `KeyComposer`, `KeyTranslation`,
  `ModifierSync`, `CommandShortcuts` (clavier), `DisplaySettingsLogic`, `DisplayGeometry`, `Gpu3dFlow`, `ActivationGate`,
  `DropFlow`, `MenuTarget`, `InstallProgress`, `UnexpectedStop` (environ 900 lignes, hors plan 19h). Pas de gain de sécurité attendu.
- Coût de la descente : la liaison grossit (+74 % de lignes générées depuis le début de l'étape) et chaque appel coûte de 0,3 à 25 µs de plus qu'en Swift
  pur ; aucun effet visible (voir les mesures des lots 2 et 3). Le gain : une seule source de vérité partagée avec `fvctl`, des règles
  testées sans l'app, et les références figées qui détectent toute dérive.
