# Ferrovisor

Alternative open source de virtualisation pour Mac Apple Silicon, centrée sur
Windows 11 ARM en invité. Voir [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## État : phase 0c

Socle Rust, backend QEMU (HVF) avec TPM 2.0 émulé (swtpm) et CLI `fvctl`.
Détails : [docs/phase-0a.md](docs/phase-0a.md).

## Prérequis

```sh
brew install qemu swtpm rustup
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
```

## Utilisation

```sh
cargo run -p fvctl -- doctor                     # vérifie les outils
cargo run -p fvctl -- create win11 --iso ~/Downloads/Win11_ARM64.iso
cargo run -p fvctl -- start win11 --dry-run      # affiche les commandes sans les lancer
cargo run -p fvctl -- start win11                # écran affiché dans l'app Ferrovisor (VNC local)
cargo run -p fvctl -- start win11 --qemu-window  # force la fenêtre QEMU pour ce lancement
cargo run -p fvctl -- status win11
cargo run -p fvctl -- screenshot win11 /tmp/ecran.png    # capture PNG (VM en cours)
cargo run -p fvctl -- send-key win11 shift f10           # combinaison de touches (qcodes QEMU)
cargo run -p fvctl -- eject win11                        # retire l'ISO et le média unattend
cargo run -p fvctl -- stop win11                 # extinction ACPI (--force pour couper)
cargo run -p fvctl -- delete win11 --yes
```

Les VM sont stockées dans `~/Library/Application Support/Ferrovisor/VMs/<nom>.fvm`
(surcharge avec `FV_HOME`). Les outils sont résolus via `$PATH` puis `/opt/homebrew`
(surcharge : `FV_QEMU`, `FV_QEMU_IMG`, `FV_SWTPM`, `FV_FIRMWARE_DIR`).
Débogage : `FV_QEMU_EXTRA_ARGS` ajoute des arguments (séparés par des espaces) à la ligne de
commande QEMU.
Installation de Windows 11 : si la VM a un ISO, `prepare`/`start` génèrent un second média
`unattend.iso` (volume `FVUNATTEND`, via `hdiutil`) contenant un `autounattend.xml` qui contourne
la vérification Secure Boot et l'obligation de compte réseau à l'OOBE (rien d'autre). Au `start`,
si l'ISO est attaché et le disque quasi vierge (< 1 Gio), `fvctl` appuie sur espace toutes les
500 ms pendant 12 s pour passer « Press any key to boot from CD » (désactivable : `--no-autokey`).
Après l'installation, `fvctl eject <nom>` retire l'ISO et le média unattend.

Ajouter `--json` pour une sortie exploitable par des scripts.

Les sockets Unix sont limités à 103 octets : gardez des noms de VM courts et un `FV_HOME` peu profond.

## Application macOS (phase 0b)

```sh
scripts/build-app.sh      # produit build/Ferrovisor.app (SwiftPM, signature ad-hoc, sans Xcode)
open build/Ferrovisor.app
```

Le script compile `fv-ffi`, génère les bindings Swift avec `uniffi-bindgen` (fichiers non versionnés),
compile `app/` avec SwiftPM puis assemble et signe l'application. Pour tester sans toucher à vos VM :
`FV_HOME=/chemin/temporaire build/Ferrovisor.app/Contents/MacOS/Ferrovisor`.
Les Command Line Tools n'embarquent pas le plugin de macros SwiftUI : l'app n'utilise donc pas `@State`
(l'état local passe par des classes `@Observable`).

## Écran de la VM dans l'app (phase 0c)

Par défaut (`display.frontend = "app"` dans `config.json`), QEMU tourne en `-display none -vnc
unix:<bundle>/run/vnc.sock` et l'app affiche l'écran dans sa propre fenêtre (client RFB écrit en
Rust, crate `fv-display`). Le clavier part en scancodes physiques (extension QEMU Extended Key
Event) : la disposition est celle de l'invité. **Ctrl + Option** rend clavier et souris au Mac.
`display.frontend = "qemu_window"` (ou `fvctl start --qemu-window`) ouvre la fenêtre QEMU.
Dump de l'écran sans l'app : `cargo run -p fv-display --example vnc_dump -- <vnc.sock> out.ppm`.
Détails : [docs/phase-0c.md](docs/phase-0c.md).

## Réseau et pilotes invité : média « Outils Ferrovisor » (phase 0d)

Windows 11 ARM n'a pas de pilote réseau virtio d'origine. Ferrovisor construit un média
`FV_TOOLS` (ISO) à partir de l'ISO officielle virtio-win 0.1.302 (pilotes `w11/ARM64`, catalogues
signés Microsoft : pas de mode test) et d'un script `Installer.cmd` (auto-élévation, `pnputil`).

```sh
cargo run -p fvctl -- tools attach win11            # télécharge virtio-win (~880 Mo, SHA-256 vérifié) la 1re fois
cargo run -p fvctl -- tools attach win11 --from ~/Downloads/virtio-win-0.1.302.iso   # sans réseau
cargo run -p fvctl -- tools detach win11            # à chaud si la VM tourne
cargo run -p fvctl -- tools status                  # cache et média
```

Dans Windows : ouvrir le lecteur `FV_TOOLS`, lancer `Installer.cmd`, puis redémarrer. Le média
s'attache à chaud (QMP) ou, VM arrêtée, au prochain démarrage (`tools_media` dans `config.json`).
Les fichiers vivent dans `<FV_HOME>/cache` (ISO virtio-win) et `<FV_HOME>/tools` (média généré).
Les VM Windows reçoivent aussi en permanence un port virtio-série (canal du futur agent invité,
`run/agent.sock`), un ballon mémoire et un générateur aléatoire. Détails : [docs/phase-0d.md](docs/phase-0d.md).

## Développement

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

## Licence

Apache-2.0.
