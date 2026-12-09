# Phase 0b — Application macOS (SwiftUI) + pont UniFFI

Objectif : une application `Ferrovisor.app` native qui liste les VM, en crée, les démarre et les arrête,
en s'appuyant sur le cœur Rust (`fv-core`) via UniFFI. L'affichage de la VM reste la fenêtre QEMU
(`-display cocoa`) dans cette phase ; notre propre fenêtre d'affichage viendra en phase 0c.

## Contraintes d'environnement

- Pas de Xcode : uniquement les Command Line Tools (Swift 6.4, SwiftPM, `codesign`, `hdiutil`).
  → Projet **Swift Package Manager**, `.app` assemblée par script. Pas de `.xcodeproj`.
- Rust : `export PATH="/opt/homebrew/opt/rustup/bin:$PATH"`.
- Cible : macOS 15+ (arm64 uniquement).
- Pas de compte Apple Developer : signature **ad-hoc** (`codesign --force --deep -s -`), pas de sandbox.
- L'app est lancée depuis le Finder : son `PATH` ne contient pas `/opt/homebrew/bin`. La résolution
  des outils de `fv-backend` (fallback `/opt/homebrew`) doit suffire ; le vérifier.

## Rust : `crates/fv-ffi`

- UniFFI en mode proc-macro (`uniffi::setup_scaffolding!()`), `crate-type = ["staticlib", "lib"]`.
- Binaire `uniffi-bindgen` dans le workspace (`crates/uniffi-bindgen`, pattern standard
  `uniffi::uniffi_bindgen_main()`), pour générer les bindings Swift en mode « library ».
- Objet exporté `FvManager` (`#[derive(uniffi::Object)]`, `Arc`), construit par `FvManager::new()` :
  - `list_vms() -> Vec<VmInfo>`
  - `create_vm(req: CreateVmRequest) -> VmInfo`
  - `start_vm(name: String)` — bloquant (peut durer ~12 s avec l'appui automatique) : côté Swift,
    toujours appelé hors du thread principal.
  - `stop_vm(name: String, force: bool)`
  - `eject_iso(name: String)`
  - `delete_vm(name: String)`
  - `vm_status(name: String) -> VmState`
  - `doctor() -> Vec<ToolCheck>` (nom, chemin éventuel, ok)
  - `host_limits() -> HostLimits` (cœurs, RAM totale en Mio, RAM max allouable)
- Types `uniffi::Record` / `uniffi::Enum` : `VmInfo { name, id, os, cpus, memory_mib, disk_gib,
  install_iso: Option<String>, state: VmState }`, `CreateVmRequest { name, iso_path: Option<String>,
  cpus, memory_mib, disk_gib }`, `VmState { Stopped, Starting, Running, Stopping, Error { message } }`.
- Erreur : `#[derive(uniffi::Error)] enum FvError { InvalidConfig { message }, NotFound { name },
  AlreadyExists { name }, AlreadyRunning, NotRunning, Backend { message }, Io { message } }`,
  messages en français (repris des erreurs de `fv-core`).
- Tests Rust : conversions de types et un aller-retour create/list/delete avec `FV_HOME` temporaire.

## Swift : `app/`

```
app/
  Package.swift
  Sources/FerrovisorFFI/          (cible C : en-tête généré + module.modulemap)
  Sources/FerrovisorKit/          (bindings Swift générés + couche modèle)
  Sources/Ferrovisor/             (application SwiftUI, @main)
  Resources/Info.plist
  Ferrovisor.entitlements
scripts/build-app.sh
```

- `Package.swift` : swift-tools-version 6.0, plateforme `.macOS(.v15)`. La cible `FerrovisorKit` lie la
  bibliothèque statique `libfv_ffi.a` (`linkerSettings: .unsafeFlags(["-L", "../target/release"])`,
  `.linkedLibrary("fv_ffi")`) plus les frameworks requis (`SystemConfiguration`, `Security` si
  nécessaires à l'édition de liens).
- Les fichiers générés par UniFFI ne sont **pas** versionnés (`.gitignore`) : ils sont produits par le script.
- Mode de concurrence Swift 6 strict : les appels FFI bloquants passent par un `actor VmService`
  ou `Task.detached`, l'état UI est `@MainActor @Observable`.

### Interface (en français, style natif macOS, identité visuelle propre à Ferrovisor)

- Fenêtre principale `NavigationSplitView` :
  - Barre latérale : liste des VM (nom, pastille d'état colorée, OS), bouton « + » (nouvelle VM).
  - Détail : nom, état, vCPU / mémoire / disque, ISO attachée, boutons « Démarrer », « Arrêter »,
    « Forcer l'arrêt », « Éjecter l'ISO », « Supprimer » (confirmation), « Afficher dans le Finder ».
  - Indicateur de progression pendant `start_vm` (« Démarrage… appui automatique sur la touche de boot »).
  - Les erreurs s'affichent dans une alerte avec le message Rust.
- Feuille « Nouvelle machine virtuelle » : nom (défaut « Windows 11 »), sélection de l'ISO
  (`fileImporter`, types `.iso`/`.diskImage`), vCPU (Stepper, bornes = `host_limits`), mémoire
  (Slider par pas de 1 Gio, borne max = RAM max allouable), disque (64/128/256 Gio).
  Validation identique au Rust (les erreurs Rust font foi).
- Rafraîchissement de l'état toutes les 2 s tant que la fenêtre est visible.
- Si `doctor()` signale un outil manquant au lancement : bannière avec la commande
  `brew install qemu swtpm` à copier.
- Menu : « Fichier > Nouvelle machine virtuelle… » (⌘N).

## `scripts/build-app.sh`

1. `cargo build --release -p fv-ffi`.
2. `cargo run --release -p uniffi-bindgen -- generate --library target/release/libfv_ffi.dylib
   --language swift --out-dir <tmp>` (activer aussi `cdylib` si nécessaire pour le mode library,
   ou utiliser la `.a` si supporté), puis répartir : `*.h` + modulemap → `app/Sources/FerrovisorFFI/`,
   `*.swift` → `app/Sources/FerrovisorKit/Generated/`.
3. `swift build -c release --package-path app`.
4. Assembler `build/Ferrovisor.app` (`Contents/MacOS/Ferrovisor`, `Contents/Info.plist` avec
   `CFBundleIdentifier = io.github.ferrovisor.app`, `LSMinimumSystemVersion = 15.0`,
   `CFBundleName = Ferrovisor`, version 0.1.0).
5. `codesign --force --options runtime --entitlements app/Ferrovisor.entitlements -s - build/Ferrovisor.app`
   (entitlements vides pour l'instant ; `com.apple.security.hypervisor` viendra avec le VMM natif).
6. Le script s'arrête à la première erreur (`set -euo pipefail`) et affiche le chemin de l'app.

## Critères de fin

- `scripts/build-app.sh` produit `build/Ferrovisor.app` sans erreur ni avertissement Swift.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` passent.
- L'app se lance (`open build/Ferrovisor.app`), liste les VM existantes de `FV_HOME` et peut créer /
  supprimer une VM de test (vérifiable sans démarrer de VM).
