# Phase 0a — Socle Rust + backend QEMU + CLI

Objectif : `fvctl create win11 --iso <chemin>` puis `fvctl start win11` ouvre une fenêtre QEMU
qui démarre l'installateur de Windows 11 ARM, avec UEFI et TPM 2.0.

## Environnement

- macOS 27, Apple M5, 16 Go RAM. Pas de Xcode (Command Line Tools seulement).
- Rust stable 1.100 : `export PATH="/opt/homebrew/opt/rustup/bin:$PATH"` avant toute commande cargo.
- QEMU : `/opt/homebrew/bin/qemu-system-aarch64` (11.1, déjà signé avec l'entitlement HVF).
- Firmware : `/opt/homebrew/share/qemu/edk2-aarch64-code.fd`, gabarit de variables `edk2-arm-vars.fd`.
- swtpm : `/opt/homebrew/bin/swtpm`.
- Ne jamais coder en dur `/opt/homebrew` : résoudre via `$PATH` puis fallback `/opt/homebrew`,
  et permettre une surcharge par variables d'environnement (`FV_QEMU`, `FV_SWTPM`, `FV_FIRMWARE_DIR`).

## Workspace

Racine `Cargo.toml` (workspace, edition 2021, resolver 2), licence `Apache-2.0`, membres :

### `crates/fv-config`
- `VmConfig { id: Uuid, name: String, os: GuestOs, cpus: u32, memory_mib: u64, disk_gib: u64,
  install_iso: Option<PathBuf>, display: DisplayConfig, network: NetworkConfig, created_at }`
  (serde, JSON). `GuestOs::Windows11Arm` (enum extensible : `Linux`).
- Valeurs par défaut adaptées à un hôte 16 Go / 10 cœurs : 4 vCPU, 6144 Mio, disque 64 Gio.
  Valider : cpus ∈ [1, nb cœurs hôte], mémoire ≤ 75 % de la RAM hôte, nom = `[A-Za-z0-9 _-]{1,64}`.
- `VmBundle` : chemins du bundle `<nom>.fvm` (voir docs/ARCHITECTURE.md), `create()`, `load()`, `save()`
  (écriture atomique : fichier temporaire + rename).
- `vms_root()` : `~/Library/Application Support/Ferrovisor/VMs`, surcharge via `FV_HOME`.

### `crates/fv-backend`
- Trait `Backend` : `prepare(&VmBundle)`, `start(&VmBundle) -> RunningVm`, `stop(graceful: bool)`,
  `status(&VmBundle) -> VmState` (`Stopped | Starting | Running | Stopping | Error(String)`).
- `QemuBackend` :
  - `prepare` : crée `disk.qcow2` via `qemu-img create -f qcow2` si absent, copie le gabarit
    `efi-vars.fd` si absent, crée `tpm/`, `run/`, `logs/`.
  - `start` : lance `swtpm socket --tpm2 --tpmstate dir=<tpm> --ctrl type=unixio,path=<run>/tpm.sock
    --log file=<logs>/swtpm.log --terminate`, attend que le socket existe (timeout 5 s), puis QEMU :
    ```
    -name <nom> -machine virt,highmem=on -accel hvf -cpu host -smp <cpus> -m <mem>
    -drive if=pflash,format=raw,unit=0,file=<edk2-aarch64-code.fd>,readonly=on
    -drive if=pflash,format=raw,unit=1,file=<bundle>/efi-vars.fd
    -chardev socket,id=chrtpm,path=<run>/tpm.sock -tpmdev emulator,id=tpm0,chardev=chrtpm
    -device tpm-tis-device,tpmdev=tpm0
    -device ramfb -device qemu-xhci,id=xhci -device usb-kbd -device usb-tablet
    -drive if=none,id=disk0,file=<disk.qcow2>,format=qcow2,discard=unmap
    -device nvme,drive=disk0,serial=ferrovisor0,bootindex=1
    [si install_iso] -drive if=none,id=cd0,media=cdrom,file=<iso>,readonly=on
                     -device usb-storage,drive=cd0,removable=true,bootindex=0
    -nic user,model=virtio-net-pci
    -rtc base=localtime -display cocoa
    -qmp unix:<run>/qmp.sock,server=on,wait=off
    -pidfile <run>/qemu.pid  (stdout/stderr → <logs>/qemu.log)
    ```
    La construction de la ligne de commande est une fonction pure (`build_qemu_args`) testée unitairement.
  - `stop(graceful)` : client QMP minimal (JSON sur socket Unix : `qmp_capabilities` puis
    `system_powerdown`, ou `quit` si non gracieux), attente de la fin du processus, puis arrêt de swtpm.
  - `status` : déterminé via `run/qemu.pid` + vérification que le processus vit (`kill(pid, 0)`),
    nettoyage des fichiers `run/` périmés.
  - Les processus QEMU/swtpm doivent survivre à la fin de `fvctl` (détachés, `setsid`).

### `crates/fv-core`
- `Manager` : `list()`, `create(CreateRequest)`, `get(name)`, `start(name)`, `stop(name, graceful)`,
  `delete(name)` (refuse si la VM tourne ; supprime le bundle). Utilise `QemuBackend` via le trait.
- Erreurs typées avec `thiserror`.

### `crates/fvctl`
- `clap` (derive). Commandes : `list`, `create <nom> [--iso] [--cpus] [--memory] [--disk]`,
  `start <nom>`, `stop <nom> [--force]`, `status <nom>`, `delete <nom> [--yes]`, `doctor`
  (vérifie qemu, qemu-img, swtpm, firmware, et affiche ce qui manque).
- Option globale `--json` pour une sortie machine.

### `crates/fv-ffi`
- Crée seulement le squelette (crate `staticlib` + `lib`, dépendance `uniffi`), avec une fonction
  exportée `version() -> String`. Le reste viendra en phase 0b.

## Qualité

- `cargo fmt`, `cargo clippy --all-targets -- -D warnings` et `cargo test` passent.
- Tests unitaires : validation de config, sérialisation, `build_qemu_args`, chemins de bundle.
- Pas de `unwrap()` hors tests. Journalisation via `tracing`.
- Commentaires et messages utilisateur en français ; identifiants en anglais.
- Fichiers à la racine : `README.md` (FR), `LICENSE` (texte Apache-2.0 complet), `.gitignore`
  (target/, .DS_Store, *.fvm, build/).

## Écarts / ajouts

- `Backend::stop` prend le bundle ; ajout de `Backend::dry_run`, `send_keys`, `screendump`,
  `disk_usage_bytes` (les trois derniers ont une implémentation par défaut « non pris en charge »).
- swtpm reçoit `--pid file=<run>/swtpm.pid`. Variable `FV_QEMU_IMG` en plus des autres.
- TPM : `tpm-tis-device,...,ppi=off` (zone PPI non alignée sur les pages 16 Kio sous HVF).
- `start` vérifie que la VM vit vraiment (QMP `query-status`, puis processus encore vivant 1 s plus
  tard) ; sinon erreur avec la fin de `logs/qemu.log`, arrêt de swtpm et nettoyage de `run/`.
- `status` : QEMU absent = `Stopped`. Un swtpm sans QEMU est tué (SIGTERM puis SIGKILL) s'il est
  orphelin, c'est-à-dire si `run/swtpm.pid` date de plus de 30 s ; sinon l'état est `Starting`.
- `FV_QEMU_EXTRA_ARGS` : arguments QEMU supplémentaires (débogage, ex. `-display none`).
- Média d'installation automatique (`unattend.rs`) : `<bundle>/unattend/autounattend.xml` et
  `<bundle>/unattend.iso` (hdiutil makehybrid, volume `FVUNATTEND`), générés par `prepare` pour un
  invité Windows11Arm avec `install_iso`, régénérés si le XML change. Attaché en second lecteur
  USB (`cd1`, sans bootindex). Le XML ne contient que `BypassSecureBootCheck` (windowsPE) et
  `BypassNRO` (specialize), aucune clé, licence, partition ni compte.
- `start` : appui automatique sur espace (qcode `spc`, toutes les 500 ms pendant 12 s) si un ISO est
  attaché et que le disque occupe moins de 1 Gio (`qemu-img info -U`) ; `--no-autokey` désactive.
- Nouvelles commandes : `fvctl eject <nom>`, `fvctl screenshot <nom> <fichier.png>`,
  `fvctl send-key <nom> <qcode>...`.
