# Phase 19i : l'assistant réseau sans code C

Dernier morceau de C livré dans l'assistant réseau privilégié (`fv-net-helper`, voir `docs/phase-15e.md`) : le shim
`csrc/shim.c` (220 lignes, compilé par `build.rs`) qui appelait vmnet.framework avec des blocs Objective-C.
Il est remplacé par du Rust pur. **Construit et testé sans privilège ; l'installation avec `sudo` et les essais réels
avec des VM restent à faire par l'utilisateur** (section 5). Rien n'a été installé, aucun réglage réseau n'a été touché,
l'ancien assistant installé n'est pas modifié.

## 1. Ce qui a changé

| Avant | Après |
|---|---|
| `csrc/shim.c` + `build.rs` (compilation avec `cc`) | supprimés |
| `sys.rs` : 8 fonctions C `fvv_*` | `src/blocks.rs` (blocs + libdispatch) et `src/vmnet.rs` (vmnet, XPC) en Rust ; `sys.rs` garde la politique de liaison |
| classe et adresse MAC d'une interface en C | `getifaddrs` + `SIOCGIFMEDIA` en Rust (`sys.rs`) |

- **Blocs Objective-C écrits à la main**, sans crate (`block2` n'est pas dans `Cargo.lock`, et un bloc tient en une
  petite structure à l'ABI documentée par Clang). Le bloc vit sur la pile le temps de l'appel ; vmnet le copie s'il le
  garde. Les fonctions « copie » et « libération » du bloc comptent les références d'un `Arc` : l'état reste valide
  tant qu'une copie existe (important si vmnet répond après le délai de 10 s).
- **libdispatch** (files séries, sémaphores, délais) et **XPC** (dictionnaires) : FFI `extern "C"` directe, ce sont des
  fonctions de libSystem. Seule bibliothèque supplémentaire liée : `vmnet.framework` (déjà le cas avant).
- **Comportement identique** : mêmes clés vmnet (mode, interface, plage `.1`–`.254` et masque), mêmes codes d'erreur
  (`-1` ressources, `-2` délai, `-3` démarrage refusé tout de suite, sinon le code vmnet), même tube de réveil pour
  `VMNET_INTERFACE_PACKETS_AVAILABLE`, même arrêt (`vmnet_stop_interface`, 5 s d'attente), mêmes textes tronqués à
  63 octets, même repli prudent sur la taille de paquet et le MTU.
- **Deux petites améliorations sans effet visible** : le dictionnaire de description et la file libdispatch sont
  libérés (l'ancien shim les laissait fuir), et le tube de réveil n'est plus écrit après l'arrêt de l'interface
  (verrou + fermeture du côté écriture avant celle du côté lecture).
- **Installateur et contrôles** : le marqueur « le binaire contient le shim » (`_fvv_open`) devient « le binaire appelle
  vmnet » (`_vmnet_start_interface` importé), dans `fv-net-helper-setup`, `cargo xtask net-helper` / `verify` et
  `scripts/install-net-helper.sh`. `cargo xtask net-helper` refuse en plus un binaire qui contiendrait encore un symbole
  `_fvv_*`.

## 2. Code `unsafe` ajouté

Tout est dans `blocks.rs` et `vmnet.rs` (l'ancien `unsafe` de `sys.rs` autour des `fvv_*` disparaît ; celui de
`getifaddrs` reste).

- `blocks.rs` : construction d'un bloc (adresse de `_NSConcreteStackBlock`, `Arc::into_raw` / `from_raw` /
  `increment_strong_count` dans les fonctions copie et libération), `state_of` (relit l'état depuis le pointeur du
  bloc), enveloppes `Semaphore` et `Queue` qui libèrent à la destruction. Justification : l'ABI des blocs n'a pas
  d'équivalent sûr sans crate ; chaque fonction `unsafe` dit ce qu'elle suppose.
- `vmnet.rs` : appels C (vmnet, XPC, `pipe`, `read`, `write`), lecture des clés exportées par vmnet, `Send` de `Session`
  (un seul fil l'utilise : le fil de relais). Les appels vmnet passent par le trait `Api`, ce qui borne l'`unsafe` à
  quelques lignes de `RealApi`.
- `sys.rs` : `getifaddrs`, `ioctl(SIOCGIFMEDIA)`, lecture de l'adresse MAC dans `sockaddr_dl`.

## 3. Tests (sans root)

38 tests dans la crate (dont 22 nouveaux pour cette étape) :

- **Blocs** : comptage des références à la copie / libération par le vrai runtime (`Block_copy`, `Block_release`) ; bloc
  exécuté par le vrai libdispatch sur un autre fil (`dispatch_async`) puis libéré ; bloc jamais copié ; sémaphore.
- **Dictionnaires XPC** : description d'un pont, d'un hôte seul avec et sans plage, refus d'une chaîne contenant un zéro,
  lecture des paramètres rendus par vmnet (adresse MAC, plage, masque, MTU, taille de paquet), troncature à 63 octets,
  valeurs des clés exportées par vmnet.
- **Chemin complet avec un faux vmnet** (`vmnet::tests`) : le faux rappelle les blocs depuis un autre fil comme le fait
  vmnet. Couvre : ouverture réussie, codes d'échec (1001, 1005, 1010) sans appel d'arrêt, démarrage refusé tout de suite,
  délai dépassé puis réponse tardive sans dégât, événement qui réveille le tube et vidage du tube, plus rien après
  l'arrêt, lecture et écriture de trames, codes d'erreur de lecture, hôte seul, arrêt appelé à la fermeture.
- **Interfaces** : `lo0` n'est pas Ethernet, interface absente, nom avec un zéro, adresse MAC, valeur de `SIOCGIFMEDIA`
  (relevée dans les en-têtes du SDK).
- Les tests de `fv-net-helper-setup` et de `xtask` suivent le nouveau marqueur.

## 4. Preuves (relevées le 2026-12-22, `target/release/fv-net-helper`)

- `otool -L` : seulement `vmnet.framework`, `libiconv` et `libSystem` (rien hors du système).
- `nm | grep -ci fvv_` : **0**. Symboles importés : `_vmnet_*`, `_dispatch_*`, `__NSConcreteStackBlock`.
- Plus de `build.rs` ni de `csrc/` dans la crate ; `cargo xtask net-helper` réussit et vérifie l'absence de `_fvv_*`.
  (Des vieux `shim.o` peuvent rester dans `target/` d'avant l'étape : ils ne sont plus liés.)
- **Bac à sable** : le binaire a été lancé **en utilisateur** (pas root) dans un dossier de socket de test, avec le vrai
  bac à sable Seatbelt du démon (« bac à sable actif (ni exec, ni fork, écritures limitées) »). `hello` répond ; une
  demande d'hôte seul et une demande de pont sur `en0` appellent vraiment vmnet (blocs, file libdispatch, XPC) et
  reçoivent l'échec attendu sans root : « VMNET_FAILURE … (code 1001) », avec la mention du bac à sable pour le pont ;
  `lo0` et un sous-réseau mal écrit sont refusés par la politique comme avant. Le démon de test a ensuite été arrêté.
- `fv-net-helper-setup install --dry-run` accepte le nouveau binaire (contrôles Mach-O et marqueur vmnet passés).

## 5. À faire par l'utilisateur (sudo) : essais réels

Cette étape ne peut pas être validée sans root : vmnet exige les droits d'administrateur. Les essais sont ceux de
`docs/phase-15e.md` section 7, à refaire avec le nouveau binaire.

1. Construire : `cargo xtask net-helper` (ou l'app complète), puis lire la commande avec `fvctl net-helper install-command`.
2. Installer (mise à jour) : la commande affichée (`sudo` fait par vous). Vérifier : `fvctl net-helper status` (version
   `0.1.0`, « bac à sable actif »).
3. **vmnet sous le bac à sable** (le point le plus important, non testable sans root) : demander un réseau en pont ou
   en hôte seul. Si `open` échoue avec le bac à sable actif, réinstaller avec `--no-sandbox` pour comparer et regarder
   le journal `/Library/Logs/Ferrovisor/net-helper.log` : le code 1001 avec le bac à sable seul est le signe d'un
   problème de profil, pas de blocs.
4. **Pont** sur un adaptateur Ethernet USB (`en7` dans les exemples) : une VM démarre et reçoit une adresse du réseau
   réel ; pare-feu, capture et statistiques de la carte fonctionnent ; `network show` donne l'adresse MAC et le MTU.
5. **Hôte seul** : le Mac prend `.1`, la VM reçoit une adresse, le Mac la joint ; la plage affichée par `network show`
   est celle de vmnet.
6. **Trafic** : `ping` dans les deux sens, un téléchargement ; plusieurs VM sur le même pont.
7. **Arrêt propre** : éteindre la VM puis la fenêtre Réseaux : le journal montre la fermeture ; relancer plusieurs fois
   (pas de fuite de descripteurs : `lsof -p <pid de l'assistant>` stable).
8. **Redémarrage de l'assistant** avec une VM en marche : l'interface se rouvre seule (≤ 3 s).
9. Facultatif : `nm /Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper | grep -c fvv_` doit afficher 0.

## 6. Retour en arrière

Rien n'est remplacé tant que vous ne réinstallez pas : l'assistant installé reste l'ancien binaire (avec le shim C).
Après une installation du nouveau, pour revenir en arrière :

- soit reconstruire l'ancienne version (`git checkout` du commit précédent l'étape 19i, puis `cargo xtask net-helper`)
  et réinstaller avec la même commande `sudo` ;
- soit désinstaller avec `fvctl net-helper uninstall-command` (commande à lancer vous-même) : les réseaux pont et hôte
  seul seront alors indisponibles, les réseaux Partagé, Interne et Isolé ne dépendent pas de l'assistant.

Garder une copie de l'ancien binaire avant la mise à jour permet de revenir sans reconstruire :
`cp /Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper ~/ancien-net-helper` (lecture seule, sans sudo).

## 7. Limites

- Une fuite volontaire reste en cas de délai dépassé au démarrage (la file et le dictionnaire sont abandonnés, car vmnet
  peut encore s'en servir) : bornée à un essai, comme avant.
- Les symboles `_dispatch_*` et XPC viennent de libSystem ; ce sont des API publiques et stables.
