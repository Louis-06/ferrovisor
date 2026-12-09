# Phase 2c — Résolution dynamique et Retina

Objectif : la résolution de Windows suit la taille de la fenêtre Écran (et le plein écran), avec
un affichage net sur l'écran Retina du Mac.

## État constaté (VM `win11`, 9/12)

- Affichage `virtio-gpu-pci,xres=1280,yres=800`, pilote viogpudo (pilote « display only » :
  le choix de résolution des Paramètres Windows est grisé, c'est normal).
- Une demande VNC `SetDesktopSize` (ExtendedDesktopSize, message 251) est acceptée par QEMU
  (statut 4) mais ignorée par Windows : le service de redimensionnement de virtio-win n'est pas
  installé. virtio-win 0.1.302 fournit pour `viogpudo/w11/ARM64` : `vgpusrv.exe` (service) et
  `viogpuap.exe` (application de session lancée par le service), qui appliquent dans Windows
  la taille d'affichage envoyée par l'hôte (événement virtio-gpu « display info », que QEMU émet
  quand l'interface change de taille, y compris via VNC SetDesktopSize).

## Deux chemins, dans cet ordre

1. **Chemin principal : virtio-gpu.** L'hôte envoie la taille voulue par VNC `SetDesktopSize`
   (un seul écran, id 0) ; vgpusrv/viogpuap l'appliquent dans Windows ; QEMU renvoie alors un
   rectangle ExtendedDesktopSize/DesktopSize avec la nouvelle taille, que le client gère déjà.
2. **Repli : agent.** Si aucun changement de taille du framebuffer n'est observé dans les 3 s,
   envoyer `SetResolution` à l'agent (s'il est connecté). Côté agent, `do_set_resolution` doit
   accepter une taille arbitraire : essayer d'abord `ChangeDisplaySettingsExW` avec `DM_PELSWIDTH |
   DM_PELSHEIGHT` même si le mode n'est pas listé (`CDS_TEST` puis application) ; renvoyer
   `ResolutionResult` honnête.
   Mémoriser par VM quel chemin a fonctionné (en mémoire, pas en config) pour ne pas attendre
   3 s à chaque fois.

## Installation invité (`tools_media`, `GENERATOR_VERSION = "3"`)

- Copier `vgpusrv.exe` et `viogpuap.exe` (ARM64 w11) dans `agent/` du média (ou un dossier
  `viogpu/`), et dans `Installer.cmd` (élevé) : les copier dans `%ProgramFiles%\Ferrovisor\`,
  puis installer et démarrer le service. **Vérifier la syntaxe exacte** d'installation de
  vgpusrv (option `-i` d'après les sources virtio-win `viogpu/vgpusrv` ; contrôler avec
  `strings` sur l'exe ou la doc du dépôt virtio-win/kvm-guest-drivers-windows) ; si le service
  attend viogpuap.exe dans son propre dossier, respecter cette disposition.
  Désinstallation dans `Desinstaller-agent.cmd`.
- Idempotent : relancer Installer.cmd sur une VM déjà équipée ne doit pas échouer.

## Hôte

- `fv-display` : `VncSource::request_desktop_size(w, h) -> Result<()>` (message 251, un écran,
  flags 0) ; n'envoyer que si le serveur a annoncé ExtendedDesktopSize ; tailles arrondies à un
  multiple de 8 en largeur, bornées [640×480, 5120×2880]. Événement/compteur de « génération »
  du framebuffer pour savoir qu'un redimensionnement a eu lieu. Gérer la réponse d'erreur
  (statut ≠ 0) : la journaliser.
- FFI : `DisplaySession.request_size(width, height)`, `DisplaySession.frame_size()`.

## App

- Fenêtre Écran :
  - Réglage par VM `display.resize: Auto | Fixed` (défaut Auto) et `display.retina: bool`
    (défaut true). Config dans `VmConfig.display`, modifiable VM en marche, menu « Affichage » de
    la fenêtre Écran : « Ajuster à la fenêtre » (coché = Auto), « Haute résolution (Retina) ».
  - Auto : à chaque fin de redimensionnement (`viewDidEndLiveResize`, entrée/sortie du plein
    écran, changement d'écran ou de `backingScaleFactor`), avec anti-rebond de 300 ms, demander
    taille = taille de la vue en points × (retina ? backingScaleFactor : 1).
  - Pendant un redimensionnement en direct : garder l'image mise à l'échelle (aspect préservé),
    comme aujourd'hui.
  - Le rendu : quand framebuffer = taille vue en pixels, afficher 1:1 sans filtrage
    (`contentsScale` = backingScaleFactor, filtre `nearest` quand l'échelle vaut exactement 1:1,
    linéaire sinon). Vérifier que les coordonnées souris restent justes (conversion points →
    pixels framebuffer).
  - Au démarrage de la VM / connexion de l'écran, appliquer une première fois la taille de la
    fenêtre.
- Retina et mise à l'échelle Windows : en Retina, Windows reçoit 2× plus de pixels ; le texte
  serait minuscule à 100 %. Ajouter à l'agent `SetDisplayScale { percent }` (100, 125, 150, 175,
  200…) appliqué via `DisplayConfigSetDeviceInfo` (type non documenté
  `DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE` = -4, valeur relative à l'échelle recommandée,
  obtenue via le type -3 `GET_DPI_SCALE` ; c'est la méthode utilisée par les outils open source
  type « SetDpi »). L'hôte envoie 200 % en Retina (backingScaleFactor 2) et 100 % sinon, une fois
  après connexion de l'agent et à chaque bascule du réglage. `ScaleResult { ok, percent }`.
- `DetailView` : ligne « Affichage : 2560×1600 (Retina, ajusté à la fenêtre) ».

## Critères de fin
- fmt, clippy `-D warnings` (hôte et cible Windows), `cargo test`, `swift test --package-path app`,
  `scripts/build-guest.sh`, `scripts/build-app.sh` sans avertissement Swift.
- Tests unitaires : message 251 (octets exacts), bornes/arrondis, faux serveur qui accepte puis
  renvoie un ExtendedDesktopSize avec la nouvelle taille, logique anti-rebond et choix de chemin.
- La VM `win11` de l'utilisateur n'est pas touchée ; la validation réelle sera faite par Opus.

## Syntaxe d'installation de vgpusrv (vérifiée, virtio-win 0.1.302)

Sources : texte d'aide embarqué dans `vgpusrv.exe` (chaînes UTF-16 de
`viogpudo/w11/ARM64/vgpusrv.exe`) et dépôt `virtio-win/kvm-guest-drivers-windows`, dossier
`viogpu/viogpusc` (`viogpusc.cpp`, `utils.cpp`, `Session.cpp` ; l'exécutable s'appelle
`vgpusrv.exe`, son aide écrit « vgpusvr »).

| Commande | Effet |
|---|---|
| `vgpusrv.exe -i` | installe le service `vgpusrv` (« VioGpu Resolution Service », `SERVICE_WIN32_OWN_PROCESS`, **démarrage automatique**, chemin = l'exécutable lui-même) **et le démarre** |
| `vgpusrv.exe -u` | arrête puis supprime le service |
| `vgpusrv.exe -r` / `-s` | démarre / arrête le service |
| `vgpusrv.exe status` | affiche l'état |

- Le service lance `viogpuap.exe` dans la session de la console via `CreateProcessAsUser` avec la
  ligne de commande relative « viogpuap.exe » (sans chemin) : Windows la cherche d'abord dans le
  dossier de `vgpusrv.exe`. Les deux fichiers doivent donc rester **dans le même dossier**
  (`%ProgramFiles%\Ferrovisor\`). Ce point vient de la lecture du code, il n'a pas été vérifié
  sur une VM Windows.
- `viogpudo.inf` active déjà `FlexResolution = 1` pour le pilote d'affichage.
- `Installer.cmd` (génération « 3 ») : après l'agent, `sc stop vgpusrv`, arrêt de
  `viogpuap.exe`, copie des deux exécutables, puis `vgpusrv.exe -u` (ignoré si le service
  n'existe pas) et `vgpusrv.exe -i` : relançable sans échec. `Desinstaller-agent.cmd` retire aussi
  le service. Les exécutables sont dupliqués du dossier `drivers\viogpudo` vers `viogpu\` du média.

## Réalisation (écarts et précisions)

- **Statut 4** : QEMU répond à `SetDesktopSize` par un rectangle ExtendedDesktopSize avec
  raison 1 et statut 4 (« demande transmise à l'invité ») et la taille inchangée ; ce n'est pas
  un refus (journalisé en debug). Seuls les statuts 1 à 3 sont des refus (avertissement + compteur
  `resize_refusals`). Vérifié sur une VM de test (shell UEFI : aucune taille ne change, attendu).
- Arrondi de la largeur : vers le bas au multiple de 8 (la vue n'est jamais dépassée).
- `request_size` (FFI) renvoie la taille réellement envoyée ; `frame_size()` renvoie largeur,
  hauteur et `resize_count` (compteur propre aux changements de taille, distinct de la génération
  des pixels). `clamp_display_size` est exporté pour que Swift et Rust partagent la même règle.
- Décision et anti-rebond dans `ResizePlanner` (Swift pur, `FerrovisorKit`) : une taille refusée
  sur tous les chemins n'est pas redemandée tant que la taille voulue ne change pas ; un changement
  de taille venu de l'invité (démarrage de Windows) la fait réessayer. Le chemin mémorisé vit
  dans `AppModel.resizePaths` (en mémoire).
- Agent : `SetResolution` essaie d'abord une taille arbitraire (`CDS_TEST` puis
  `CDS_UPDATEREGISTRY`), puis un mode listé ; `ResolutionResult` donne la taille réellement en
  vigueur. `SetDisplayScale { percent }` / `ScaleResult { ok, percent }` : arrondi au cran de
  100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500 %, types -3 / -4 de
  `DisplayConfigGet/SetDeviceInfo` sur la source du premier chemin actif.
- Échelle Windows envoyée par l'hôte : facteur de la fenêtre × 100 en Retina + « Ajuster à la
  fenêtre », 100 % sinon ; à chaque (re)connexion de l'agent et à chaque changement.
- Hors périmètre vérifié : rien n'a pu être testé dans un vrai Windows (voir le rapport).
