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

## Diagnostic

Constat de départ (VM `win11`, QEMU 11.1, virtio-win 0.1.302) : `SetDesktopSize` VNC accepté
(statut 4) pour 1024×768, 1600×1000, 2560×1600 et 3008×1880, mais Windows reste en 1280×800 et
l'échelle 200 % ne semble pas appliquée. Cette section est le résultat d'une lecture du code
(virtio-win/kvm-guest-drivers-windows, dossier `viogpu`, état d'octobre 2026 ; QEMU v11.1.0 :
`ui/vnc.c`, `ui/console.c`, `hw/display/virtio-gpu-base.c`, `hw/display/virtio-gpu.c`,
`hw/display/edid-generate.c`) et de l'inspection des binaires de l'ISO 0.1.302. **Rien n'a été
exécuté dans un vrai Windows** : les causes ci-dessous sont des hypothèses classées, que les
nouvelles commandes `fvctl agent` permettent de départager.

### 1. Comment la taille de l'hôte parvient à Windows

Chaîne complète, avec la source de chaque maillon :

1. **VNC → QEMU.** `SetDesktopSize` (type 251) est traité dans `ui/vnc.c` (`protocol_client_msg`,
   `VNC_MSG_CLIENT_SET_DESKTOP_SIZE`). QEMU ne regarde que la largeur et la hauteur (pas de
   borne, pas de validation de la disposition des écrans), appelle
   `qemu_console_set_ui_info(con, {width,height}, delay=false)` si la console a un callback
   `ui_info`, puis répond **toujours** par un rectangle ExtendedDesktopSize avec raison 1
   (« demandé par ce client ») et statut 4 (« Request forwarded »), **sans attendre l'invité**.
   Le statut 4 prouve seulement que la console est un virtio-gpu (un ramfb n'a pas de `ui_info` :
   statut 3) ; il ne dit rien du sort de la demande. Le framebuffer ne change que si l'invité
   finit par changer de mode (QEMU renvoie alors un ExtendedDesktopSize raison 0).
   `qemu_console_set_ui_info` ignore une demande identique à la précédente (`memcmp`), sinon
   déclenche un timer à 0 ms (`delay=false`) → `virtio_gpu_ui_info`.
2. **QEMU → pilote : événement virtio-gpu.** `virtio_gpu_ui_info` (`virtio-gpu-base.c`) range la
   taille dans `req_state[0]`, active le bit de sortie et appelle `virtio_gpu_notify_event(
   VIRTIO_GPU_EVENT_DISPLAY)` : `events_read |= DISPLAY` + interruption de configuration. La
   taille n'est donc transmise que par **`VIRTIO_GPU_CMD_GET_DISPLAY_INFO`** (`pmodes[0].r`), que
   l'invité relit sur cet événement. **L'EDID n'est pas régénéré** : `virtio_gpu_base_generate_edid`
   n'est appelé que sur `VIRTIO_GPU_CMD_GET_EDID`, et viogpudo ne le lit qu'une fois, au démarrage
   du pilote (`BuildModeList` → `ProcessEdid` ; l'appel de relecture est commenté dans
   `ConfigChanged`). `edid=on` (défaut) et `xres/yres` n'influent donc que sur l'état initial.
3. **Pilote viogpudo.** Le fil `ThreadWorkRoutine` → `ConfigChanged` lit `events_read`, appelle
   `GetDisplayInfo()` (→ `SetCustomDisplay(w, h)` : réécrit le **mode personnalisé**, dernier
   élément de `m_ModeInfo`, accepté tel quel car `FlexResolution = 1` dans l'INF), acquitte
   l'événement, appelle `DxgkCbIndicateChildStatus(connecté)` (simule un rebranchement du
   moniteur) puis `NotifyResolutionEvent()` : l'événement noyau nommé
   `\BaseNamedObjects\VioGpuResolutionEvent<id>` est signalé.
4. **Windows ne change pas de mode tout seul.** Pilote d'affichage seul (DOD) : le choix de
   résolution des Paramètres est grisé et le simple « rebranchement » ne fait pas basculer le
   bureau. C'est le rôle de la paire de virtio-win ≥ 0.1.28x (commits `RHEL-126210` de février
   2026) :
   - `vgpusrv.exe` (projet `viogpusc`) est un **service** `SERVICE_AUTO_START` ; il lance
     `viogpuap.exe <id de session>` dans la session de la console via `WTSQueryUserToken` +
     `CreateProcessAsUser` (jeton **élevé** lié, `winsta0\default`, dossier courant = profil de
     l'utilisateur), à son démarrage et à chaque évènement de session (ouverture de session,
     déverrouillage, connexion console…). Sans utilisateur connecté, il ne peut rien lancer.
   - `viogpuap.exe` (projet `viogpuap`) cherche les adaptateurs dont le `DeviceID` commence par
     `PCI\VEN_1AF4&DEV_1050` et qui sont `DISPLAY_DEVICE_ACTIVE`, ouvre l'adaptateur par
     `CreateDC` + `D3DKMTOpenAdapterFromHdc`, envoie l'escape `VIOGPU_GET_DEVICE_ID` (qui **crée**
     l'événement nommé côté pilote), ouvre `Global\VioGpuResolutionEvent<id>`
     (`EVENT_ALL_ACCESS`), puis boucle : à chaque signal, `VIOGPU_GET_CUSTOM_RESOLUTION`
     (taille du mode personnalisé) et `SetDisplayConfig(SDC_APPLY | USE_SUPPLIED_DISPLAY_CONFIG |
     ALLOW_CHANGES | SAVE_TO_DATABASE)` avec cette taille dans la source du chemin d'affichage.
     Le code de retour de `SetDisplayConfig` **n'est pas vérifié** : un échec est silencieux.
   - Il n'existe donc ni clé de registre ni IOCTL à écrire côté hôte : le mécanisme est
     « événement virtio-gpu display info → mode personnalisé du pilote → événement nommé →
     viogpuap → `SetDisplayConfig` ».
5. **Journaux.** `viogpuap.exe` écrit `viogpuap.log` dans son dossier courant, c'est-à-dire
   `%USERPROFILE%\viogpuap.log`, et `vgpusrv.exe` écrit `viogpusc.log` dans
   `%SystemRoot%\System32\` (écriture inconditionnelle, même en version « release »). Ce sont les
   meilleures preuves de ce qui se passe côté invité ; `fvctl agent <vm> diag` les inclut.

### 2. Limites

- **Taille maximale du framebuffer (cause n° 1 pour les grandes tailles).** Le segment mémoire de
  l'écran est dimensionné **une seule fois**, au démarrage du pilote (`StartDevice`) :
  `max(16 Mio, pitch×hauteur du mode de démarrage, 4 × (plus grand mode connu))` (le « plus grand
  mode » incluant le mode personnalisé tel que l'hôte l'annonçait à ce moment-là ; l'EDID de QEMU
  ne liste que des modes ≤ 1920×1440). Avec `UsePhysicalMemory = 0` (valeur de l'INF) le segment est
  de la mémoire ordinaire de 16 Mio. Depuis les commits de décembre 2025 – février 2026,
  `IsSupportedVidPn` **rejette** (`STATUS_NO_MEMORY`) tout mode dont `largeur × hauteur × 4`
  dépasse ce segment. Conséquences : **au plus 4 194 304 pixels** par défaut. 1024×768,
  1600×1000 (6,4 Mio) et 2560×1600 (16,4 Mio : juste en dessous de 16 Mio = 16 777 216 octets)
  passent ; **3008×1880 (22,6 Mio), 2880×1800 (20,7 Mio) et 3024×1964 ne passent pas**. Le plein
  écran Retina d'un MacBook dépasse donc la limite, sauf si le pilote a démarré alors que l'hôte
  annonçait déjà une taille plus grande. **Correction (phase 10, §12.1 de docs/phase-10.md) :** le
  segment vaut aussi au moins la taille du BAR0 du périphérique ; le moteur natif `fv-vmm` expose un
  BAR0 vide de 64 Mio, ce qui lève la limite (3840×2400 et 5120×3200 mesurés). Sous QEMU,
  `virtio-gpu-pci` n'a pas de BAR0 : la limite y dépend toujours des valeurs persistées
  `PersistentDispMode0Width/Height`. Aucun réglage QEMU ne change cela (`max_hostmem`, 256 Mio
  par défaut, concerne les ressources 2D côté QEMU : `virtio_gpu_resource_create_2d` ; il couvre
  largement un 5120×2880 = 59 Mio mais pas deux à la fois avec d'autres ressources, à surveiller
  si l'on monte très haut).
- **Taille minimale** : 640×480 (`MIN_WIDTH_SIZE/HEIGHT_SIZE`) ; mode nominal 1024×768. Les
  escapes sont en `USHORT` (≤ 65535) ; `viogpures.exe` limite à 32767.
- **Modes autorisés** : la liste énumérée par Windows = modes standard de l'EDID (établis, standard
  timings, CTA-861) + 640×480 + 1024×768 + **un seul mode « libre »** (le mode personnalisé, mis à
  jour par l'hôte). Le DTD préféré de l'EDID n'est pas lu comme un mode. Un changement de taille
  par `ChangeDisplaySettingsEx` vers une taille qui n'est ni dans la liste ni le mode
  personnalisé courant échoue (`DISP_CHANGE_BADMODE`) : c'est ce qui rendait le repli de
  l'agent inopérant.
- **Un seul écran** (`MAX_VIEWS = MAX_CHILDREN = 1`).
- Hôte : `qemu_console_set_ui_info` écarte les demandes identiques ; l'EDID/DPI physique n'est pas
  mis à jour (VNC n'envoie pas de dimensions en mm), donc la densité vue par Windows (EDID de
  1280×800 à 100 dpi) ne suit pas.

### 3. Causes probables de l'échec observé (par ordre de vraisemblance)

Les tailles ≤ 4,19 Mpixels (1024×768, 1600×1000) devraient passer la limite mémoire ; leur échec
indique donc un maillon cassé **avant** (ou une erreur de `SetDisplayConfig`). Candidats :

1. **`viogpuap.exe` ne tourne pas** (service absent/arrêté, lancement refusé : pas d'utilisateur
   connecté au moment du démarrage du service, `WTSGetActiveConsoleSessionId` différent de la
   session ouverte, `CreateProcessAsUser` en échec). Visible dans `diag` (processus « ABSENT »
   ou session différente) et dans `viogpusc.log`.
2. **`viogpuap` ne trouve pas l'adaptateur ou l'événement** : `OpenEvent` en `ERROR_ACCESS_DENIED`
   (jeton non élevé), `D3DKMTEscape` refusé. Visible dans `viogpuap.log` (« Cannot open event… »,
   « D3DKMTEscape failed… »). Si `diag` montre l'événement `VioGpuResolutionEvent0` introuvable
   alors que l'escape `GET_DEVICE_ID` de l'agent réussit, viogpuap n'est pas arrivé jusqu'à son
   `OpenEvent`.
3. **Le pilote ne reçoit pas la taille** : `diag` affiche « taille personnalisée du pilote » ;
   elle doit valoir la taille demandée juste après un `SetDesktopSize`. Si elle reste 1280×800,
   l'événement de configuration n'atteint pas le pilote (peu probable : mécanisme standard de QEMU).
4. **`SetDisplayConfig` échoue silencieusement dans viogpuap** (taille refusée par
   `IsSupportedVidPn`, chemin de configuration, `modeInfoIdx` interprété à tort, etc.). Seul
   `viogpuap.log` ou la nouvelle voie de l'agent (message d'erreur avec le code) le révèle.
5. Pour 3008×1880 : limite mémoire (§2). Pour l'échelle : voir §4.

Rien dans QEMU 11.1 ne l'empêche : `xres`/`yres`/`edid` ne servent qu'à l'état initial,
`SetDesktopSize` aboutit bien à `GET_DISPLAY_INFO` mis à jour.

### 4. Échelle DPI (`SetDisplayScale`) : revue

Le code de l'agent (types -3/-4 de `DisplayConfigGet/SetDeviceInfo`) est conforme à la méthode
des outils open source « SetDpi » : `minScaleRel` = −(indice de l'échelle recommandée) ;
`curScaleRel` et `maxScaleRel` sont relatifs à cette recommandée ; la valeur à envoyer au type -4
est `indice(cible) − indice(recommandée)` ; la table est 100, 125, 150, 175, 200, 225, 250, 300,
350, 400, 450, 500. Corrections apportées :

- **Relecture après application** : l'échelle réellement en vigueur est relue (type -3) ; elle
  fait foi. Windows **borne le maximum selon la résolution** (`maxScaleRel`) : à 1280×800, 200 %
  est probablement refusé, et l'ancien code répondait `ok = true` avec la valeur *demandée*. Le
  nouveau code répond `ok = false` avec `percent` = valeur réellement obtenue, et journalise.
- **Contrôle de cohérence** (recommandée hors table → erreur explicite) ; **pas de réécriture** si
  la valeur est déjà la bonne.
- **Écran principal** : l'écran visé est celui du chemin actif dont le nom GDI est le périphérique
  principal (et non plus « le premier chemin »).
- **Réapplication quand la résolution change** : Windows mémorise l'échelle *relativement* à la
  recommandée, qui dépend de la résolution (et de la taille physique EDID). L'agent mémorise
  l'échelle voulue et la réapplique (minuterie de 2 s sur la fenêtre de message) quand la
  résolution passe à une autre taille. Sans cela, 200 % envoyé à 1280×800 ne survit pas au passage
  à 2560×1600.
- L'agent se déclare « per-monitor v2 » (processus sans fenêtre) pour que `GetDpiForSystem` du
  diagnostic soit significatif (valeur fixée à l'ouverture de session).

Le fait que « l'échelle 200 % ne semble pas appliquée » s'explique au moins en partie par la
limite ci-dessus tant que la résolution n'a pas changé : l'échelle n'est autorisée qu'à partir du
moment où la résolution est assez grande.

### 5. Correctif implémenté : l'agent pilote viogpudo directement

Le repli de la phase 2c (`ChangeDisplaySettingsEx` seul) ne pouvait pas marcher avec ce pilote (§2).
`SetResolution` essaie maintenant, dans l'ordre (`guest/fv-agent/src/viogpu.rs`,
`apply_resolution` dans `win.rs`) :

1. **Escape viogpudo** : `VIOGPU_SET_CUSTOM_RESOLUTION` (mode personnalisé du pilote, mémorisé
   dans son registre), relecture `GET_CUSTOM_RESOLUTION`, puis `SetDisplayConfig` sur la source de
   l'adaptateur virtio-gpu — la même séquence que `viogpures.exe` (outil en ligne de commande du
   même dépôt, fourni dans l'ISO sous `viogpudo\w11\ARM64\viogpures.exe`), mais avec le code
   d'erreur vérifié et rétablissement de l'ancienne taille du pilote si l'application échoue ;
2. `ChangeDisplaySettingsEx` en taille libre ; 3. mode listé.
`ResolutionResult.message` indique la voie qui a marché (« via viogpudo ») ou, sinon, la raison de
l'échec de chacune. Cette voie est **indépendante de vgpusrv/viogpuap** : elle fonctionne même si le
service n'est pas lancé, tant que le pilote viogpudo est actif et possède l'escape (présent dans `viogpudo.sys`
0.1.302 : chaînes `VioGpuAdapter::Escape` et `CreateResolutionEvent`). Elle reste soumise à la limite de segment mémoire (§2).
Aucun changement QEMU n'a été retenu : aucune option ne contourne la limite de segment ni ne
transmet la taille autrement que par `GET_DISPLAY_INFO`.

Piste non implémentée (à décider après diagnostic) : l'hôte pourrait plafonner la surface
demandée à 4 194 304 pixels (en conservant le rapport d'aspect) pour que le Retina dégradé reste
fonctionnel au lieu d'échouer ; ou démarrer la VM avec `xres`/`yres` plus grands (le segment est
alors dimensionné pour eux), au prix d'un démarrage de Windows dans cette grande taille.

### 6. Outils de diagnostic

- Protocole : `HostMessage::Diagnose` → `GuestMessage::Diagnostics { text }` (rapport texte).
- `fvctl agent <vm> diag` : mode courant, modes énumérés (dédupliqués), adaptateurs et moniteurs,
  pilote viogpudo (taille personnalisée reçue de l'hôte, identifiant d'adaptateur, accès à
  l'événement de résolution), service `vgpusrv` (état, démarrage, chemin), processus
  `viogpuap.exe` / `vgpusrv.exe` / `fv-agent.exe` avec leur session, échelle DPI (recommandée /
  courante / maximale, `GetDpiForSystem`), puis les 80 dernières lignes de `agent.log` et les 40
  dernières de `viogpuap.log` et `viogpusc.log`.
- `fvctl agent <vm> resolution <l> <h>` et `fvctl agent <vm> scale <pourcent>` : envoient
  `SetResolution` / `SetDisplayScale` et affichent `ResolutionResult` / `ScaleResult` (attente
  jusqu'à 20 s ; avec `--json`, sortie JSON).
- **Le lien de l'agent est exclusif** : QEMU n'accepte qu'un client sur `run/agent.sock`. Si
  l'app Ferrovisor est ouverte (elle tient le lien), les commandes `fvctl agent` n'obtiennent
  aucune réponse : `fvctl` l'indique (« L'agent ne répond pas… fermez l'app Ferrovisor »).
  Il faut donc fermer l'app Ferrovisor (ou la fenêtre Écran de la VM) avant de lancer les
  commandes, puis la rouvrir ensuite.

### 7. Procédure sur la vraie VM

1. `scripts/build-guest.sh && scripts/build-app.sh`, puis `fvctl tools attach win11` (le média est
   regénéré : l'agent a changé) et, dans Windows, relancer `Installer.cmd` du lecteur FV_TOOLS
   (met à jour l'agent ; se déconnecter/reconnecter ou redémarrer pour relancer fv-agent).
2. Fermer l'app Ferrovisor, puis : `fvctl agent win11 diag` (le garder), `fvctl agent win11
   resolution 1600 1000`, `fvctl agent win11 diag`, `fvctl agent win11 scale 150`.
3. Dans Windows (invite de commandes **administrateur**), comparer avec l'outil officiel :
   `viogpures.exe 1600 1000` (depuis l'ISO virtio-win) et lire `type %USERPROFILE%\viogpuap.log`,
   `type %SystemRoot%\System32\viogpusc.log`.

Lecture du rapport : processus `viogpuap.exe` absent → service/session (cause 1) ; événement
introuvable ou `viogpuap.log` en erreur → cause 2 ; « taille personnalisée du pilote » égale à la
taille demandée mais bureau inchangé → échec de `SetDisplayConfig` (cause 4) ou limite mémoire ;
taille personnalisée restée à 1280×800 → l'événement n'arrive pas au pilote (cause 3). Si
`resolution` réussit via viogpudo alors que viogpuap ne réagit pas, la phase 2c fonctionne par le
repli de l'agent (l'app l'utilise automatiquement après 3 s, puis mémorise le chemin).
