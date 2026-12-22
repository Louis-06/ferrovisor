# Étape 19h, lots 1 et 2 : la logique de l'app descend dans `fv-core` (exposée par `fv-ffi`)

Date : 2026-12-22. Voir `docs/plan-rust-max.md` (étape 19h, décision D4 : on commence par ce qui est partagé avec la CLI).
Le lot 1 est décrit dans les sections 1 à 6 ; le lot 2 (topologie) dans la partie « Lot 2 » plus bas. Le lot 3 n'est pas commencé.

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
  `CaptureLogic`, etc. : lot 3, pas commencé ; leurs appels à la logique déplacée passent par `fv-ffi`.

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

