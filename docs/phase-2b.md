# Phase 2b — Agent invité Rust (Windows ARM64) et presse-papiers partagé

Objectif : un agent Ferrovisor écrit en Rust tourne dans la session Windows de l'utilisateur et
dialogue avec le Mac par le port virtio-serial déjà présent (`io.github.ferrovisor.agent.0`).
Première fonctionnalité visible : **presse-papiers texte partagé dans les deux sens**.
Le protocole prévoit dès maintenant résolution, arrêt et informations système.

## Chaîne de compilation (vérifiée)

- Cible Rust `aarch64-pc-windows-gnullvm` (installée), éditeur de liens
  **llvm-mingw** : `/Users/louis/Projets/toolchains/llvm-mingw/bin/aarch64-w64-mingw32-clang`
  (surcharge : variable `FV_LLVM_MINGW`). Un « hello world » produit un PE32+ AArch64 qui ne dépend
  que de KERNEL32, ntdll et de l'UCRT (`api-ms-win-crt-*`, fournie avec Windows 11).
- Ne **pas** ajouter de `.cargo/config.toml` qui casserait la compilation hôte : passer le linker
  par variable d'environnement `CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER` dans le script.

## Crates

### `crates/fv-agent-proto` (hôte + invité, sans dépendance système)
- Messages **JSON, un par ligne** (`serde_json`), enveloppe `{"v":1,"type":"…",…}` :
  - Hôte → invité : `Hello { host_version }`, `Ping { id }`, `ClipboardSet { text }`,
    `SetResolution { width, height }` (réservé, voir 2c), `Shutdown { reboot: bool }`.
  - Invité → hôte : `Hello { agent_version, os_version, hostname, user }`, `Pong { id }`,
    `ClipboardChanged { text }`, `ResolutionResult { ok, width, height, message }`, `Log { level, text }`.
- Limite : 8 Mio par ligne (texte de presse-papiers tronqué au-delà, avec `Log`).
- Tests : aller-retour de chaque message, rejet propre d'une ligne invalide ou d'une version inconnue.

### `guest/fv-agent` (membre du workspace, binaire Windows)
- Tout le code Windows sous `#[cfg(windows)]` ; sur macOS, `main` affiche « fv-agent ne fonctionne
  que sous Windows » pour que `cargo clippy --all-targets` du workspace hôte passe.
- `#![windows_subsystem = "windows"]` (pas de console). Crate `windows-sys` (fonctionnalités
  minimales). Instance unique (mutex nommé `Local\FerrovisorAgent`).
- Journal : `%LOCALAPPDATA%\Ferrovisor\agent.log` (rotation simple à 1 Mio).
- Transport : `CreateFileW(r"\\.\Global\io.github.ferrovisor.agent.0", GENERIC_READ|GENERIC_WRITE,
  0, null, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, …)`. Si absent ou déconnecté : nouvelle tentative
  toutes les 2 s, sans jamais quitter. Thread lecteur (lignes JSON) + file d'écriture.
  Envoyer `Hello` à chaque (re)connexion.
- Presse-papiers : fenêtre message-only + `AddClipboardFormatListener` ; sur `WM_CLIPBOARDUPDATE`,
  lire `CF_UNICODETEXT` → `ClipboardChanged`. Sur `ClipboardSet`, écrire `CF_UNICODETEXT` et
  mémoriser `GetClipboardSequenceNumber()` pour ignorer la notification qui en découle (pas de boucle).
  Normaliser les fins de ligne : CRLF côté Windows, LF côté protocole.
- `Shutdown` : `ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF ou EWX_REBOOT, SHTDN_REASON_FLAG_PLANNED)`
  après avoir activé `SE_SHUTDOWN_NAME` dans le jeton.
- `SetResolution` : implémenter via `EnumDisplaySettingsW`/`ChangeDisplaySettingsExW` (mode exact
  si listé, sinon `ResolutionResult { ok: false }`). La décision d'utiliser ce chemin viendra en 2c.
- Tests unitaires (côté hôte) de la logique indépendante de Windows : normalisation des fins de
  ligne, anti-boucle (fonction pure prenant les numéros de séquence), découpage des lignes.

## Intégration au média des outils

- `scripts/build-guest.sh` : compile `fv-agent` en release pour `aarch64-pc-windows-gnullvm`,
  vérifie avec `llvm-objdump -p` que les seules DLL importées sont système (KERNEL32, USER32,
  ADVAPI32, ntdll, api-ms-win-*), et copie l'exe dans `target/guest/fv-agent.exe`.
- `scripts/build-app.sh` appelle `build-guest.sh` et copie l'exe dans
  `Ferrovisor.app/Contents/Resources/fv-agent.exe`.
- `tools_media` : `GENERATOR_VERSION = "2"` ; l'ISO contient `agent/fv-agent.exe` si l'exe est trouvé
  (ordre : `FV_AGENT_EXE`, `<dossier de l'exécutable>/../Resources/fv-agent.exe`,
  `<dossier de l'exécutable>/../guest/fv-agent.exe` (layout `target/release` → `target/guest`)) ;
  sinon ISO sans agent + avertissement.
- `Installer.cmd` (toujours ASCII/CRLF), après pnputil, si `agent\fv-agent.exe` existe :
  arrêter une instance existante (`taskkill /IM fv-agent.exe /F`), copier dans
  `%ProgramFiles%\Ferrovisor\`, `reg add HKLM\Software\Microsoft\Windows\CurrentVersion\Run
  /v FerrovisorAgent /t REG_SZ /d "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\"" /f`, puis le lancer
  **sans élévation** dans la session : `explorer.exe "%ProgramFiles%\Ferrovisor\fv-agent.exe"`.
  Ajouter un `Desinstaller-agent.cmd`.

## Hôte

- `fv-core::agent` : `AgentLink::connect(bundle)` sur `run/agent.sock` (client Unix), thread lecteur,
  reconnexion si la VM redémarre, envoi de messages, callback d'événements. Un seul lien par VM
  (QEMU n'accepte qu'un client sur le socket chardev).
- FFI : objet `AgentSession` (`open(vm_name)`, `set_clipboard(text)`, `shutdown(reboot)`,
  `request_resolution(w, h)`, `close()`), interface de rappel UniFFI `AgentListener`
  (`on_connected(info)`, `on_clipboard(text)`, `on_disconnected()`, `on_resolution_result(...)`).
- `fvctl agent <vm> status|ping|clipboard-set <texte>|watch` pour le débogage.
- Config : `VmConfig.sharing.clipboard: bool` (défaut true).

## App

- `ClipboardSync` (par VM en marche, si `sharing.clipboard`) :
  - Mac → Windows : surveiller `NSPasteboard.general.changeCount` (toutes les 500 ms), envoyer le
    texte (`.string`) quand il change et qu'il ne vient pas de Windows.
  - Windows → Mac : `on_clipboard` → écrire dans `NSPasteboard`, mémoriser le `changeCount` résultant.
- `DetailView` : ligne « Agent : connecté (version, Windows x.y) / non connecté » et case
  « Partager le presse-papiers ». Menu « Machine » de la fenêtre Écran : « Arrêter Windows »
  (via l'agent si connecté, sinon ACPI) et « Redémarrer Windows ».

## Critères de fin
- fmt, clippy `-D warnings`, `cargo test`, `swift test --package-path app`, `scripts/build-guest.sh`,
  `scripts/build-app.sh` (sans avertissement Swift).
- Test réel hôte sur une VM de test sans OS : `fvctl agent t status` gère proprement l'absence
  d'agent ; un faux agent (programme de test Rust côté Mac qui se connecte au port virtio-serial ?
  impossible sans invité) → à la place, test d'intégration de `AgentLink` avec un faux socket.
- La validation dans Windows (installation, presse-papiers) sera faite par Opus sur la VM `win11`.

## Affichage : virtio-gpu (résultat du test du 9/12 sur `win11`)

- Test réel : `-device virtio-gpu-pci` à la place de `-device ramfb` → Windows démarre, pilote
  viogpudo actif, **1280×800** par défaut (au lieu de 800×600), affichage VNC correct.
- Une demande VNC `SetDesktopSize` (ExtendedDesktopSize) est acceptée par QEMU (statut 4,
  « transmise à l'invité ») mais **viogpudo l'ignore** : le redimensionnement doit passer par
  l'agent (`SetResolution` → `ChangeDisplaySettingsExW`). Ce sera la phase 2c ; ici, seulement
  le message et son implémentation côté invité.
- À faire dans cette phase : pour `GuestOs::Windows11`, remplacer `ramfb` par `virtio-gpu-pci`
  (`xres=1280,yres=800` si l'option existe dans QEMU 11.1, sinon sans option). Garder `ramfb` pour
  les autres OS invités. Mettre à jour les tests de la ligne de commande.
