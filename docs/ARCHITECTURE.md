# Ferrovisor — Architecture

Ferrovisor est un logiciel de virtualisation open source pour Mac Apple Silicon,
centré sur Windows 11 ARM en invité, avec l'objectif d'une expérience intégrée
(mode Cohérence, partage, 3D, snapshots).

## Principes

- **Rust partout où c'est possible** : hyperviseur, périphériques, stockage, outils invité.
- **Swift/SwiftUI uniquement pour l'interface macOS** (fenêtres, Metal, intégration système).
- **Backends interchangeables** : le trait `Backend` isole l'app du moteur d'exécution.
  - `QemuBackend` : échafaudage temporaire (QEMU + HVF) pour avancer sur l'UI et les outils invité.
  - `NativeBackend` (à venir) : notre propre VMM Rust sur Hypervisor.framework (briques rust-vmm).
- **Pont Rust ↔ Swift** via UniFFI.

## Carte des composants

| Crate / dossier          | Langage | Rôle |
|--------------------------|---------|------|
| `crates/fv-config`       | Rust    | Modèle de configuration d'une VM, bundle `.fvm` sur disque |
| `crates/fv-backend`      | Rust    | Trait `Backend`, implémentation QEMU (+ swtpm, QMP) |
| `crates/fv-display`      | Rust    | Client RFB (VNC), framebuffer partagé, table de touches macOS → XT |
| `crates/fv-core`         | Rust    | Façade haut niveau : créer/lister/démarrer/arrêter des VM |
| `crates/fv-ffi`          | Rust    | Bindings UniFFI exposés à Swift |
| `crates/fvctl`           | Rust    | CLI de pilotage (tests et scripts) |
| `app/`                   | Swift   | Application macOS SwiftUI |
| `guest/` (à venir)       | Rust/C++| Outils invité Windows (service + pilotes) |
| `crates/fv-vmm` (à venir)| Rust    | Hyperviseur maison sur Hypervisor.framework |

## Stockage d'une VM

`~/Library/Application Support/Ferrovisor/VMs/<nom>.fvm/`

```
config.json     configuration (fv-config)
disk.qcow2      disque système (qcow2 en phase 0, format maison plus tard)
efi-vars.fd     variables UEFI (copie du gabarit EDK2, 64 Mio)
tpm/            état du TPM 2.0 émulé (swtpm)
run/            sockets et PID à l'exécution (qmp.sock, tpm.sock, vnc.sock, agent.sock, *.pid)
logs/           journaux QEMU / swtpm
```

Hors des bundles, `~/Library/Application Support/Ferrovisor/` (ou `$FV_HOME`) contient aussi
`cache/` (ISO virtio-win téléchargée) et `tools/` (média « Outils Ferrovisor » généré).

## Roadmap

0. Socle : workspace Rust, backend QEMU, CLI, app SwiftUI, installation de Windows 11 ARM.
1. Hyperviseur Rust natif : boot Linux, puis Windows 11 (UEFI, TPM, NVMe/virtio, réseau).
2. Outils invité : presse-papiers, résolution dynamique/Retina, dossiers partagés, glisser-déposer.
3. Snapshots, clones, réseau avancé.
4. Mode Cohérence.
5. Passthrough USB.
6. Accélération 3D (pilote WDDM → Metal).
