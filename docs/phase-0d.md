# Phase 0d — Réseau et pilotes invité : média « Outils Ferrovisor »

Objectif : Windows 11 ARM obtient le réseau (et les autres pilotes virtio) grâce à un média
« Outils Ferrovisor » que l'on attache à la VM, même en cours d'exécution, et qu'un script
installe en un clic — sur le modèle du CD d'outils des logiciels de virtualisation commerciaux.
C'est aussi le support où viendront plus tard nos propres outils invité (agent Rust, disposition
clavier « Français (Mac) », etc.).

## Constats (vérifiés)

- L'ISO officielle **virtio-win 0.1.302** (Fedora, https://fedorapeople.org/groups/virt/virtio-win/
  direct-downloads/archive-virtio/virtio-win-0.1.302-1/virtio-win-0.1.302.iso, 877 373 440 octets,
  SHA-256 `303f7ae40dad495d6ae474fdc571df58958a4dbc5c37a522d80f9a203867949d`) contient des pilotes
  **`<pilote>/w11/ARM64/`** pour : Balloon, NetKVM, pvpanic, viofs, viogpudo, vioinput, viomem,
  viorng, vioscsi, vioserial, viosock, viostor.
- Les catalogues sont signés **Microsoft Windows Hardware Compatibility Publisher** : installation
  possible sans mode test.
- Une copie est déjà présente : `/Users/louis/Downloads/virtio-win-0.1.302.iso`.

## Rust

### Cache et construction du média (`fv-backend`, nouveau module `tools_media.rs`)
- Constantes : version `0.1.302`, URL et SHA-256 ci-dessus.
- `virtio_win_iso(cache_dir) -> PathBuf` : `<FV_HOME>/cache/virtio-win-0.1.302.iso`.
- `fetch_virtio_win(from: Option<&Path>)` :
  - `from` fourni → copie (ou lien dur si même volume) après vérification du SHA-256 ;
  - sinon téléchargement via `curl -fL --retry 3` (pas de crate HTTP) vers un fichier `.part`,
    vérification SHA-256 (crate `sha2`), puis renommage. Refuser toute empreinte différente.
- `build_tools_iso()` → `<FV_HOME>/tools/ferrovisor-tools-0.1.302.iso` (régénéré seulement si absent
  ou si la version du générateur change : écrire un `version.txt` dedans) :
  1. `hdiutil attach -readonly -nobrowse -mountrandom <tmp> <virtio-win.iso>` (lire le point de
     montage dans la sortie `-plist` plutôt que de parser du texte), toujours détacher (garde RAII).
  2. Copier chaque `<pilote>/w11/ARM64/` vers `drivers/<pilote>/` (sans les `.pdb`), plus les
     fichiers de licence/notice présents à la racine de l'ISO virtio-win.
  3. Écrire `Installer.cmd` (CRLF, encodage OEM/ASCII uniquement, pas d'accents) :
     auto-élévation (`net session` sinon relance via `powershell Start-Process -Verb RunAs`),
     puis `pnputil /add-driver "%~dp0drivers\*.inf" /subdirs /install`, journal dans
     `%TEMP%\ferrovisor-tools.log`, message final et `pause`.
  4. Écrire `LISEZMOI.txt` (CRLF) : ce que contient le média, comment lancer `Installer.cmd`,
     d'où viennent les pilotes (virtio-win, licence), et qu'il faut redémarrer Windows ensuite.
  5. `hdiutil makehybrid -iso -joliet -default-volume-name FV_TOOLS -o <iso> <dossier>`.
- Tests : génération du script (CRLF, ASCII pur, contient pnputil et l'auto-élévation),
  vérification SHA-256 (fichier factice et empreinte attendue), sélection des dossiers
  `w11/ARM64` sur une arborescence factice (sans hdiutil).

### Configuration et QEMU
- `VmConfig` : `tools_media: bool` (serde default false).
- Nouveaux périphériques **permanents** pour `GuestOs::Windows11Arm` (pris en compte au prochain
  démarrage) :
  - `-device virtio-serial-pci,id=vser0`
    `-chardev socket,id=fvagent,path=<run>/agent.sock,server=on,wait=off`
    `-device virtserialport,bus=vser0.0,chardev=fvagent,name=io.github.ferrovisor.agent.0`
    (canal du futur agent invité ; vérifier la longueur du chemin comme pour les autres sockets)
  - `-device virtio-balloon-pci` et `-device virtio-rng-pci`.
  - Le réseau reste `-nic user,model=virtio-net-pci` (NAT intégré à QEMU).
- Si `tools_media` : `-drive if=none,id=fvtools,media=cdrom,file=<tools.iso>,readonly=on`
  `-device usb-storage,drive=fvtools,id=fvtools-dev,removable=true`.
- **Branchement à chaud** (VM en cours) via QMP :
  `blockdev-add` (`driver: raw`, `node-name: fvtools`, `read-only: true`,
  `file: {driver: file, filename: <iso>, read-only: true}`) puis
  `device_add` (`driver: usb-storage`, `id: fvtools-dev`, `drive: fvtools`, `removable: true`).
  Débranchement : `device_del fvtools-dev`, attendre l'événement `DEVICE_DELETED` (5 s max),
  puis `blockdev-del fvtools`. Conserver `tools_media` dans la config dans les deux cas.
  Le client QMP doit ignorer/collecter les événements asynchrones intercalés dans les réponses.

### `fv-core`, `fvctl`, `fv-ffi`
- `Manager::attach_tools(name, virtio_from: Option<PathBuf>)` : fetch si besoin, build, puis
  à chaud si la VM tourne, sinon simple config. `Manager::detach_tools(name)`.
- `fvctl tools fetch [--from <iso>]`, `fvctl tools attach <vm> [--from <iso>]`,
  `fvctl tools detach <vm>`, `fvctl tools status`.
- FFI : `attach_tools(name)`, `detach_tools(name)`, `VmInfo.tools_attached: bool`.

## App
- `DetailView` : bouton « Installer les outils Ferrovisor » (attache le média, avec indicateur de
  progression car le premier téléchargement fait ~880 Mo) et « Retirer le média des outils ».
  Après attache, message : « Dans Windows, ouvrez le lecteur FV_TOOLS et lancez Installer.cmd ».
- Correctif : une fenêtre « Écran » restaurée pour une VM qui n'existe pas (ou plus) affiche
  « Machine virtuelle introuvable » et arrête de boucler.

## Critères de fin
- fmt, clippy `-D warnings`, `cargo test`, `scripts/build-app.sh` (sans avertissement Swift).
- Test réel **sur une VM de test** (FV_HOME du scratchpad, 1 vCPU, 1 Gio, sans OS) :
  `tools attach --from /Users/louis/Downloads/virtio-win-0.1.302.iso` à froid puis à chaud
  (vérifier via QMP `query-block` / `info usb` que le média est présent), puis `detach` à chaud.
  Monter l'ISO générée côté Mac et vérifier son contenu (drivers/*/…, Installer.cmd, LISEZMOI.txt).
- Ne jamais toucher à la VM `win11` réelle (utilisée par l'utilisateur).
