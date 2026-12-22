# Étape 19h, lot 1 : la logique de l'app descend dans `fv-core` (exposée par `fv-ffi`)

Date : 2026-12-22. Voir `docs/plan-rust-max.md` (étape 19h, décision D4 : on commence par ce qui est partagé avec la CLI).
Le lot 2 n'est pas commencé.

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
- Les autres fichiers de logique (`TopologyLogic`, `CaptureLogic`, etc.) : lot 2, pas commencé ; leurs appels à la logique
  déplacée passent par `fv-ffi`.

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
