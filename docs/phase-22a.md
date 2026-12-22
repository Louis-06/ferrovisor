# Étape 22a : empaquetage v1 (app autonome et image disque)

Objectif : une `Ferrovisor.app` qui marche **sans le dépôt et sans rien dans `~/.ferrovisor`**, livrée dans une image
disque `Ferrovisor-<version>-arm64.dmg`. Version de cette préversion : `1.0.0-alpha.1` (`[workspace.package]` de
`Cargo.toml`) ; le numéro « 1.0.0 » final reste à décider.

## Construire

```sh
cargo xtask dmg        # construit l'app complète dans dist/dmg/Ferrovisor.app, puis dist/Ferrovisor-<version>-arm64.dmg
cargo xtask verify     # contrôle aussi dist/dmg/Ferrovisor.app (ou : cargo xtask verify CHEMIN/Ferrovisor.app)
cargo xtask app        # seulement l'app (build/Ferrovisor.app, ou FV_APP_OUT) ; les composants absents sont signalés
```

`dist/` est ignoré par git. `cargo xtask dmg` refuse de produire l'image si un composant manque (firmware, pile 3D,
pilote 3D, assistant réseau) ou si `verify` échoue. Il écrit aussi `dist/Ferrovisor-<version>-arm64.dmg.sha256` et
affiche la taille et le SHA-256. `cargo xtask dmg --no-build` refait seulement l'image à partir de l'app déjà présente.

Entrées de la construction (rien n'est téléchargé, les composants sont ceux déjà construits par nos scripts) :

| Composant | Source de la construction |
|---|---|
| `fv-vmm` | `cargo xtask vmm` (compilé puis signé), recopié et re-signé dans l'app |
| `fv-tpmd` | `cargo build -p fv-tpmd` sur les bibliothèques statiques déjà construites (`cargo xtask tpm` ; dossier de travail seulement lu) |
| `fv-smbd`, `fv-netd`, `fv-agent-relay`, `fvctl` | `cargo build --release` |
| agents invités, pilote 3D de Windows | `cargo xtask guest-win`, `guest-linux`, `target/guest/viogpu3d-arm64` (sans les `.pdb`) |
| firmware de production | `FV_APP_FIRMWARE`, sinon `~/.ferrovisor/firmware` (`scripts/build-firmware.sh`), lu seulement ; les empreintes de `manifest.json` sont vérifiées |
| pile 3D | `FV_APP_3D`, sinon `~/.ferrovisor/3d` (`scripts/build-3d-stack.sh`) ; refus si un fichier contient « qemu » |
| assistant réseau | `cargo xtask net-helper` (binaire, installateur, scripts de repli) |

## Contenu de l'app

```
Ferrovisor.app/Contents/
  Info.plist                      version = celle de Cargo.toml
  MacOS/Ferrovisor                l'interface
  MacOS/fvctl                     la ligne de commande
  MacOS/fv-vmm                    le moteur (seul binaire avec l'entitlement hyperviseur)
  MacOS/fv-tpmd                   le TPM 2.0 de Windows 11
  MacOS/fv-smbd                   le serveur de dossiers partagés (Windows)
  MacOS/fv-netd                   le démon réseau
  MacOS/fv-agent-relay            le relais du canal de l'agent
  Helpers/FerrovisorAppProxy      relais du Dock (mode Cohérence)
  Resources/fv-agent.exe          agent invité Windows
  Resources/fv-agent-linux        agent invité Linux
  Resources/viogpu3d-arm64/       paquet du pilote graphique 3D de Windows
  Resources/firmware/             code.fd, vars.fd (modèle), manifest.json (lecture seule)
  Resources/3d/                   pile 3D (libvirglrenderer, libepoxy, DXMT, serveur de rendu)
  Resources/net-helper/           assistant réseau privilégié + installateur (installé seulement sur demande)
```

## Ordre de découverte des composants

Les variables `FV_*` gardent la priorité absolue (développement). Ensuite l'app, puis seulement le repli de développement
`~/.ferrovisor`. La variable `FV_DEV_DIR` remplace `~/.ferrovisor` (un dossier vide la masque : essai « app seule »).

| Composant | Ordre |
|---|---|
| `fv-vmm` | `FV_VMM` ; à côté de l'exécutable (`Contents/MacOS`) ou un cran au-dessus ; `<dev>/bin` |
| `fv-tpmd` | `FV_SWTPM`, `FV_TPMD` ; à côté de l'exécutable ; `<dev>/bin/fv-tpmd` ; ensuite l'ancien `swtpm` |
| `fv-smbd`, `fv-netd` | `FV_SMBD`, `FV_NETD` ; à côté de l'exécutable ; `<dev>/bin` |
| relais d'agent | `FV_AGENT_RELAY` ; à côté de l'exécutable |
| firmware | `FV_VMM_FIRMWARE_DIR` ; `Contents/Resources/firmware` ; `<dev>/firmware` ; `<dev>/firmware-shell` (la variante de test passe en premier hors production). La découverte du Secure Boot (`FerrovisorFirmware::discover`) suit le même ordre, avec `FV_FIRMWARE_DIR` en tête |
| pile 3D | `FV_VMM_3D_PREFIX`, `FV_3D_PREFIX` ; `Contents/Resources/3d` ; `<dev>/3d` |
| agents, pilote 3D | `FV_AGENT_EXE`, `FV_AGENT_LINUX`, `FV_GPU_DRIVER_DIR` ; `Contents/Resources` ; `target/guest` (dépôt) |

Compatibilité des VM existantes : les données restent dans `~/Library/Application Support/Ferrovisor` (ou `FV_HOME`).
Le firmware ne fournit que le code (lecture seule) et le **modèle** de variables : le `efi-vars.fd` d'une VM déjà créée
n'est jamais réécrit (copié seulement si absent). Le firmware de l'app est celui de `~/.ferrovisor/firmware`
(mêmes empreintes) : les VM créées avant continuent de démarrer.

## Premier lancement

L'app lance le même diagnostic que `fvctl doctor` et affiche le bandeau jaune « Outils manquants » ; dans une app
installée, il renvoie vers `fvctl doctor` et la réinstallation (les commandes de construction du dépôt n'ont pas de sens
chez l'utilisateur). `fvctl doctor` liste maintenant : `fv-vmm`, firmware, `fv-tpmd`, `fv-smbd`, `fv-netd`, relais
d'agent, agents Windows et Linux (exigés), pile 3D et pilote 3D de Windows (exigés seulement si une VM utilise la 3D).
Les téléchargements (ISO virtio-win, images Linux) restent annoncés et confirmés. L'assistant réseau privilégié ne
s'installe que sur demande : la commande `sudo` s'affiche (`fvctl net-helper install-command`), elle n'est jamais lancée.

## Signature et ouverture

Signature **ad hoc** (pas de compte développeur), pas de notarisation. `fv-vmm` porte `com.apple.security.hypervisor`
(sans « hardened runtime », il charge la pile 3D par `dlopen`) ; les autres binaires et l'app sont signés avec le
« hardened runtime », sans entitlement. `codesign --verify --deep --strict` passe, et `cargo xtask verify` contrôle chaque
Mach-O : signé, aucune dépendance hors `/usr/lib`, `/System/Library` et l'app (rien de `/opt/homebrew` ni `/usr/local`),
aucun fichier qemu, firmware conforme à son manifeste, aucun chemin personnel dans les fichiers texte.

Première ouverture : clic droit sur l'app > Ouvrir > Ouvrir, ou Réglages Système > Confidentialité et sécurité > « Ouvrir
quand même ». Une app copiée localement depuis l'image disque n'a pas de quarantaine ; si l'image vient d'un navigateur :
`xattr -dr com.apple.quarantine /Applications/Ferrovisor.app`.

## Installation, `fvctl`, désinstallation

Le `LISEZ-MOI.txt` de l'image disque reprend ces points. Installation : glisser l'app dans Applications. `fvctl` :
`sudo ln -sf /Applications/Ferrovisor.app/Contents/MacOS/fvctl /usr/local/bin/fvctl` (ou un lien dans `~/.local/bin`
sans sudo). Désinstallation : quitter l'app, retirer l'assistant réseau si installé (`fvctl net-helper uninstall-command`),
supprimer l'app et le lien ; les VM (`~/Library/Application Support/Ferrovisor`) restent tant qu'on ne les supprime pas.

## Limites

- Pas de notarisation : avertissement de Gatekeeper au premier lancement (voir plus haut).
- L'assistant réseau (pont, hôte seul) exige l'installation d'un démon root avec `sudo`, faite par l'utilisateur.
- Les exécutables contiennent les chemins de construction de Rust (messages de panique) : ils ne sont pas contrôlés par
  `verify` (seulement les fichiers texte).
- Une seule machine d'essai (M5, macOS 27). L'image disque n'a pas été essayée sur un Mac vierge.
- Lien `fvctl` : lancé par un lien symbolique, `fvctl` se relance une fois avec son vrai chemin (sinon macOS donne le chemin du lien et les composants de l'app ne sont pas trouvés).
- Les agents invités passent de `0.1.0` à `1.0.0-alpha.1` : les VM existantes gardent leur ancien agent jusqu'à `fvctl agent NOM update` (essayé sur un clone Linux : l'agent de l'app est trouvé et installé).

## Essais faits (étape 22a)

Sur une copie de l'app hors du dépôt, avec `FV_DEV_DIR` vers un dossier vide (donc sans `~/.ferrovisor`) et `FV_HOME`
vers le dossier d'essai : `fvctl doctor` trouve tous les composants dans l'app ; un clone Linux (`t22-ubu`) démarre avec le
`fv-vmm` de l'app, son agent répond (ping 54 ms), `fvctl agent t22-ubu update` installe l'agent de l'app (`1.0.0-alpha.1`),
arrêt par l'agent, clone supprimé. Image disque : `hdiutil verify` valide, montage en lecture seule, `codesign --verify --deep
--strict` valide sur l'app montée.

## Reproductibilité : aucun chemin personnel (étape 22b)

Avant cette étape, `strings` sur les exécutables de l'app montrait le dossier personnel de la machine qui construit (messages
de panique, `file!()`, chemins de débogage Swift, `~/.cargo/registry/...`, chemin d'installation d'OpenSSL dans `fv-tpmd`).
Maintenant :

- **Rust** : `cargo()` de xtask ajoute `--config "target.'cfg(all())'.rustflags=[...]"` avec des `--remap-path-prefix` calculés à
  l'exécution : `$HOME` devient `~`, `$CARGO_HOME` devient `cargo`, la toolchain (`rustc --print sysroot`) devient `rustc` et
  la racine du dépôt devient `ferrovisor` (du plus général au plus précis : rustc retient le dernier qui correspond). Rien de
  personnel n'est écrit dans le dépôt. On n'utilise pas `RUSTFLAGS` : il remplacerait les drapeaux de `.cargo/config.toml`. Les
  tableaux de `--config` s'ajoutent à ceux du fichier, donc `--cfg aes_armv8` (macOS aarch64, signature SMB rapide) et les
  drapeaux de la cible musl restent actifs. Cela couvre aussi les agents invités, `fv-vmm`, `fv-tpmd` et le cœur lié dans l'app Swift.
- **Swift** : `swift build` reçoit `-Xswiftc -file-prefix-map` pour `$HOME` et la racine du dépôt, et `-Xlinker -S` (pas de
  symboles de débogage dans l'exécutable).
- **OpenSSL de `fv-tpmd`** : configuré avec `--prefix=/usr/local --openssldir=/etc/ssl` puis installé par `DESTDIR` dans un dossier
  d'étape copié dans `openssl-root` (OPENSSLDIR et MODULESDIR sont gravés dans libcrypto). Le marqueur `.fv-ok` contient
  `chemins-neutres-22b` : un OpenSSL construit avant est reconstruit au prochain `cargo xtask tpm` (et `cargo xtask dmg` le
  déclenche, sans téléchargement : les sources sont déjà là).
- **Contrôles** : `cargo xtask verify` échoue si un fichier de l'app contient la valeur de `$HOME` (lue à l'exécution) ; la pile 3D
  (`Resources/3d`) et le firmware (`Resources/firmware`, construits à part et figé par empreintes) ne donnent qu'un
  avertissement explicite. Il vérifie aussi que `fv-smbd` contient bien des instructions `aese` (donc que `aes_armv8` a survécu).

Reste à faire pour ces deux composants : reconstruire la pile 3D (libdxmt/LLVM, virglrenderer) et le firmware EDK2 avec
`-ffile-prefix-map` (ou depuis un dossier neutre). Le changement du firmware modifie ses empreintes : à faire avec une étape de
migration des VM déjà créées.
