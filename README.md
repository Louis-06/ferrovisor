# Ferrovisor

> [!WARNING]
> **Version alpha : projet non finalisé.** Des fonctions manquent, d'autres peuvent casser, et le format des VM
> peut changer sans conversion. N'y mettez rien d'important sans sauvegarde, et ne l'utilisez pas pour contenir
> du code hostile. Aucune application prête à l'emploi n'est publiée : il faut la compiler (ou en faire une image disque
> avec `cargo xtask dmg`, voir « Installer »).
>
> *Alpha software, not finished. Expect bugs and breaking changes. The documentation is in French.*

Ferrovisor est un logiciel de virtualisation open source pour **Mac Apple Silicon**. Il vise une expérience
proche de Parallels Desktop, avec Windows 11 ARM et Linux arm64 comme systèmes invités. Son moteur, `fv-vmm`,
est écrit en Rust sur l'Hypervisor.framework d'Apple ; l'interface est en SwiftUI.

Projet personnel, sans lien avec Parallels, Microsoft, Apple ni les distributions citées. Les marques
appartiennent à leurs propriétaires.

## Où en est le projet

| Domaine | État |
|---|---|
| Moteur natif en Rust (UEFI, Secure Boot, instantanés, clones) | fonctionne, peu éprouvé |
| Windows 11 ARM : installation automatique, agent, presse-papiers, fichiers, fenêtres dans macOS | fonctionne, peu éprouvé |
| Linux (Ubuntu, Debian, Fedora, Kali) : image cloud ou ISO, agent, dossier partagé, presse-papiers | récent, peu éprouvé |
| Réseau : réseaux virtuels, DHCP, DNS, redirections, pare-feu, capture, ponts, tunnels | récent, peu éprouvé |
| Accélération 3D | expérimentale ; désactivée par défaut |
| Son, virtualisation imbriquée, Mac Intel | absents |

Le moteur natif est le seul moteur : Ferrovisor ne démarre plus de VM de l'ancien moteur. Une ancienne VM est
affichée « à migrer » dans l'app et dans `fvctl list` ; `fvctl convert-backend NOM --to native` la convertit (l'ancien
disque est gardé, `--revert` annule).
La suite est dans la [feuille de route](docs/ROADMAP.md).

Tout est développé et essayé sur **une seule machine** : un Mac M5 sous macOS 27. Les autres puces et versions
n'ont pas été essayées.

## Installer (image disque)

`cargo xtask dmg` produit `dist/Ferrovisor-<version>-arm64.dmg` (app autonome : moteur, TPM, firmware, pile 3D, agents ;
signature ad hoc, pas de notarisation). Glissez `Ferrovisor.app` dans Applications ; au premier lancement, clic droit >
Ouvrir (ou Réglages Système > Confidentialité et sécurité > « Ouvrir quand même »). L'app vérifie son environnement
(`fvctl doctor`), ne télécharge jamais sans accord, et n'installe l'assistant réseau privilégié que sur demande.
`fvctl` est dans l'app (`Contents/MacOS/fvctl`) : lien `sudo ln -sf /Applications/Ferrovisor.app/Contents/MacOS/fvctl
/usr/local/bin/fvctl`. Détails, ordre de découverte des composants et limites : `docs/phase-22a.md`.

## Compiler

Il faut un Mac Apple Silicon, les Command Line Tools de Xcode et [Homebrew](https://brew.sh).

```sh
brew install rustup samba aarch64-elf-gcc acpica pkgconf glib json-glib
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
rustup default stable
rustup target add aarch64-unknown-linux-musl aarch64-pc-windows-gnullvm
```

L'agent Windows demande aussi [llvm-mingw](https://github.com/mstorsjo/llvm-mingw) : indiquez son dossier dans
`FV_LLVM_MINGW`.

```sh
scripts/build-firmware.sh         # firmware UEFI, compilé depuis les sources d'EDK2 (long)
cargo xtask vmm --install         # moteur natif, copié dans ~/.ferrovisor/bin
cargo xtask tpm --install         # fv-tpmd (TPM 2.0) : libtpms et OpenSSL compilés depuis les sources (long)
cargo xtask app                   # agents et application : build/Ferrovisor.app
open build/Ferrovisor.app
```

La construction est en Rust (`xtask/`, alias `cargo xtask`) : `app`, `vmm [--install]`, `tpm [--install] [--with-swtpm]`, `guest-win`, `guest-linux`,
`net-helper`, `dmg` (image disque), `verify [APP]` (contrôles ELF, PE, Mach-O et app empaquetée) et `manifest DOSSIER`. Les anciens `scripts/build-*.sh`
restent et appellent simplement `cargo xtask …`. Détails : `docs/phase-19d.md`. Le TPM n'est plus pris dans Homebrew :
`cargo xtask tpm --install` compile `libtpms` et OpenSSL (sources épinglées et vérifiées) dans `~/.ferrovisor/build-tpm`, les lie
en statique dans `fv-tpmd` (démon Rust, qui ne dépend que des bibliothèques du système) et l'installe dans
`~/.ferrovisor/bin/fv-tpmd` ; l'ancien `swtpm` (qui reste lié à `glib`) n'est construit que sur demande (`--with-swtpm`)
(`docs/phase-19g.md`, `docs/phase-19l.md`).

Cette procédure n'a pas encore été vérifiée sur un Mac vierge : signalez ce qui manque.

## En ligne de commande

```sh
cargo build --release -p fvctl -p fv-net --bin fvctl --bin fv-netd
target/release/fvctl doctor                                  # vérifie les outils
target/release/fvctl create win11 --iso Win11_ARM64.iso --unattended
target/release/fvctl create deb --os linux --distro debian --cloud --user moi --password-stdin
target/release/fvctl start deb
target/release/fvctl --help
```

Vous devez fournir l'ISO de Windows et disposer d'une licence. Les VM sont rangées dans
`~/Library/Application Support/Ferrovisor` ; la variable `FV_HOME` permet d'en utiliser un autre, par exemple
pour des essais.

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [Guide du réseau](docs/guide-reseau.md)
- [Conception de la prise en charge de Linux](docs/conception-linux.md)
- [Feuille de route](docs/ROADMAP.md)
- Les fichiers `docs/phase-*.md` sont le journal de développement : choix, mesures et limites de chaque étape. Les
  plus anciens peuvent ne plus correspondre au code.

## Contribuer

Les rapports de bogue sont bienvenus : indiquez le commit, la puce du Mac, la version de macOS et le système
invité, après avoir retiré vos données personnelles des journaux. Ouvrez une issue avant une modification
importante. Avant de proposer du code :

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Pour une **faille de sécurité**, n'ouvrez pas d'issue : suivez [SECURITY.md](SECURITY.md).

Le code est écrit en grande partie avec l'aide de Claude (Anthropic), sous la direction de l'auteur.

## Licence

[Apache-2.0](LICENSE), sauf mention contraire dans [NOTICE](NOTICE).
