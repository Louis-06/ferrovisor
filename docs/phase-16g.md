# Étape 16g : 3D sous Linux (essai court, moteur natif `fv-vmm`)

Document tenu à jour au fil de l'essai. **Partie 1 = essai, pas le produit** : savoir ce qui marche vraiment en 3D pour un
invité Linux sous `fv-vmm`, avec des mesures, pour choisir la voie. Règle de lecture : « observé » = vu dans cette session ;
« supposé » = déduit, non vérifié.

## 0. Montage de l'essai

- Option expérimentale **désactivée par défaut** : variable d'environnement `FV_EXPERIMENTAL_LINUX_3D=1` lue par le backend natif
  (`crates/fv-backend/src/native.rs`, `build_vmm_args_with_media`) : une VM Linux reçoit `--gpu virgl --hostmem N` au lieu de
  `--gpu virtio`. Aucune interface dans l'app, aucune automatisation. Sans la variable : comportement inchangé.
- `fv-vmm` essayé : copie signée dans le scratchpad (`FV_VMM=…/scratchpad/bin/fv-vmm`) ; `~/.ferrovisor/bin/fv-vmm` non touché.
- Pile 3D : `~/.ferrovisor/qemu-3d-next` (lecture seule) : `libvirglrenderer` (utmapp `macos-next`, Venus + Neptune), serveur de
  rendu, ANGLE (`libEGL`/`libGLESv2`), `libepoxy` ; MoltenVK de Homebrew (`/opt/homebrew/lib/libMoltenVK.dylib`, chargé par le
  serveur de rendu).
- VM d'essai : clones `t16g-*` de `bureau-ubuntu` (Ubuntu 26.04, GNOME 50 Wayland, noyau 7.0.0-48, pages 4 Kio) et
  `bureau-kali` (Kali, Xfce X11, noyau 7.2.15, variantes 4 Kio et 16 Kio). Une seule VM à la fois.

## 1. Venus (Vulkan)

### 1.1 Premier constat : l'invité démarre et voit le GPU 3D, mais Venus échoue sur un noyau à pages de 4 Kio (Ubuntu 7.0)

Observé (Ubuntu 26.04, noyau 7.0.0-48, pages 4 Kio, 3D activée) :

- Démarrage et bureau normaux. `dmesg` : `virtio-gpu-pci detected`, `Host memory window: 0x8000000000 +0x100000000`,
  `features: +virgl +edid +resource_blob +host_visible +context_init`, `number of cap sets: 2` (id 4 = Venus, id 7 = Neptune),
  `/dev/dri/card0` et `renderD128`. **Pas de capset virgl** (id 1/2) et le pilote DRM et Mesa l'acceptent sans erreur.
- `vulkaninfo --summary` : `vkCreateInstance failed with ERROR_OUT_OF_HOST_MEMORY`. Journal `fv-vmm` : `blob N refusé dans
  hostmem (décalage 0x21000, taille 0x100000, …) : Unaligned`, et côté noyau `response 0x1200 (command 0x208)`
  (`RESOURCE_MAP_BLOB` refusé).
- **Cause établie** : Hypervisor.framework ne mappe que par pages hôte de 16 Kio (`hv_vm_map`). Le premier blob de Venus est
  l'anneau de commandes, `0x21000` octets (128 Kio + 4 Kio), posé au décalage 0 de la fenêtre hostmem ; le noyau place le blob
  suivant (1 Mio) à `0x21000`, qui n'est pas multiple de 16 Kio : ni lui ni aucun blob après lui ne peut être mappé (l'adresse
  hôte du blob étant alignée sur 16 Kio, le décalage invité doit l'être aussi). Le noyau 7.0 d'Ubuntu n'implémente pas
  `VIRTIO_GPU_F_BLOB_ALIGNMENT` (aucune chaîne « align » dans `virtio-gpu.ko`, pas de ligne `+blob_alignment` dans `dmesg`),
  alors que `fv-vmm` annonce déjà `blob_alignment = 16 Kio` dans la configuration du périphérique.
- Un noyau Ubuntu à pages de 64 Kio (`linux-image-7.0.0-14-generic-64k`) ne démarre pas : `This 64 KB granular kernel is not
  supported by your CPU` (le M5 sous Hypervisor.framework n'offre que 4 Kio et 16 Kio).

### 1.2 Correctif conservé : taille de blob arrondie à la page hôte (`hostmem.rs`)

`HostMem::map_blob` refusait toute taille non multiple de 16 Kio. L'adresse hôte et le décalage doivent rester alignés ; la
**taille** est désormais arrondie à la page hôte supérieure (la dernière page de l'objet mappé existe en entier côté hôte, et un
invité à pages ≥ 16 Kio, ou un noyau qui respecte `blob_alignment`, réserve déjà cette plage). Si un voisin occupe la queue :
`Overlap`, comme avant. Test `hostmem::tests::taille_arrondie_a_la_page_hote`. Ne touche pas aux blobs de Windows (leurs tailles
sont déjà des multiples de 16 Kio ; un chemin qui échouait en `Unaligned` réussit maintenant).

### 1.3 Noyau Kali 7.2.15 : `+blob_alignment` (observé)

Le noyau 7.2.15 de Kali (Debian) annonce `features: … +context_init +blob_alignment` : le pilote DRM respecte l'alignement
demandé par `fv-vmm`. Variante **16 Kio** (`linux-image-7.2.15+kali-arm64-16k`, `getconf PAGESIZE` = 16384) : démarre sous `fv-vmm`.

`vulkaninfo --summary` (Kali, noyau 16 Kio, 3D activée) : **`deviceName = Virtio-GPU Venus (Apple M5)`, `driverName = venus`,
`apiVersion = 1.4.343`**, à côté de `llvmpipe`. Venus fonctionne donc, GPU Apple via MoltenVK, sans `llvmpipe`.

### 1.4 Noyau 4 Kio avec `+blob_alignment` : suffisant (observé)

Le même Kali, noyau **4 Kio** 7.2.15 (`getconf PAGESIZE` = 4096), démarré par `grub-reboot` : `+blob_alignment`, `vulkaninfo` voit
`Virtio-GPU Venus (Apple M5)`. **Aucun noyau à pages de 16 Kio n'est donc nécessaire** : il suffit que le pilote DRM respecte
`blob_alignment` (version du noyau, pas de la distribution : Ubuntu 26.04 en 7.0.0-48 ne l'a pas, Kali en 7.2.15 l'a ;
la version exacte d'arrivée dans Linux n'a pas été recherchée, seulement 7.0 sans et 7.2 avec).

### 1.5 Ce que Venus ne fait pas ici : la présentation (observé)

*Corrigé en 28p : les programmes Vulkan s'affichent maintenant dans une fenêtre sous X11.*

- `vkmark` (paquet Debian `vkmark_2025.01-1+b1_arm64.deb`, sha256 `7ffc1e5a…311a`, installé dans le clone depuis `deb.debian.org` :
  Kali ne le propose pas) avec `--winsys headless` : `Aborted` à la création de la chaîne d'échange. Journal de l'hôte :
  `création du blob N (mem 2, flags 0x2, taille 0x4000) : -1` et, côté serveur de rendu, `vkr: host memory import is unsupported
  for memory type 0` : l'image de présentation exige une mémoire **partageable** (`BLOB_FLAG_USE_SHAREABLE`, dma-buf) que
  MoltenVK n'exporte pas. `vkcube`/`vkgears` passent par la même chaîne d'échange (et sous X11 Xorg n'offre pas DRI3 : « No DRI3
  support detected - required for presentation »). **Toute application Vulkan qui affiche une fenêtre échoue** ; le rendu hors
  écran, le calcul et les transferts fonctionnent.
- Conséquence : `vkmark`, `vkcube`, `glmark2` (sans GL accéléré, voir §2) ne peuvent pas mesurer l'accélération ; la mesure du §4 utilise un
  micro-banc Vulkan hors écran écrit pour l'essai (`vkb`, compilé dans le clone ; code dans le scratchpad, non gardé dans l'arbre).

## 2. OpenGL

### 2.1 Zink sur Venus : impossible avec MoltenVK 1.4.2 (observé)

`MESA_LOADER_DRIVER_OVERRIDE=zink eglinfo -p surfaceless` (Mesa 26.2.7) : **`Zink requires the nullDescriptor feature of KHR/EXT
robustness2.`**, puis repli silencieux sur `llvmpipe`. `vulkaninfo` du GPU Venus : `VK_EXT_robustness2`/`VK_KHR_robustness2`
exposées mais **`nullDescriptor = false`**, `robustBufferAccess2 = false` (Metal n'a pas de descripteurs nuls ; MoltenVK 1.4.2,
paquet Homebrew). Zink l'exige sans option de contournement. Autres limites relevées sur ce même GPU : `geometryShader = false`,
`logicOp = false`, pas de `transformFeedback` annoncé, `tessellationShader = true`. **Aucune version d'OpenGL n'est donc atteinte
par Zink** ; la voie est fermée tant que MoltenVK n'expose pas `nullDescriptor` (hors de notre portée : MoltenVK est une
bibliothèque tierce ; supposé : un correctif amont est possible mais non cherché).

### 2.2 Capset virgl (`vrend`) avec la bibliothèque existante : faisable côté bibliothèque, **non intégré à `fv-vmm`**

Sonde en C hors arbre (scratchpad, `dlopen` de `~/.ferrovisor/qemu-3d-next/lib`, ANGLE) :

- avec `VIRGL_RENDERER_USE_EGL | USE_GLES` seuls : `EGL is not supported on this platform` / `failed to initialize vrend winsys` (la
  bibliothèque ne sait pas ouvrir seule un affichage EGL sous macOS) ;
- avec `USE_GLES` **et des rappels de contexte fournis par l'appelant** (`create_gl_context`, `destroy_gl_context`, `make_current`,
  contextes EGL ANGLE créés dans le programme, surface pbuffer 1x1, partage avec un contexte racine, version 3.0) :
  **`virgl_renderer_init` réussit, capsets 1 (virgl, v1, 308 octets) et 2 (virgl2, v2, 1408 octets) disponibles**.
- GL de l'hôte : `OpenGL ES 3.0 (ANGLE 2.1.1 …)`, rendu `ANGLE (Apple, Apple M5, OpenGL 4.1 Metal - 91.7)` : **ANGLE est construit avec
  son backend OpenGL (CGL), pas Metal** (`angle_enable_gl=true`, `angle_enable_vulkan=false` dans `build-qemu-3d-d3d.sh`), au-dessus de
  l'OpenGL d'Apple (4.1, déprécié, lui-même implémenté sur Metal). Les contextes ES 3.1 et plus (`4.x`/`3.x` desktop) sont refusés
  (`EGL_BAD_MATCH`). Le capset annonce `glsl_level = 130`.
- **Version OpenGL pour l'invité : supposée GL 3.0 / ES 3.0** (déduite de `glsl_level = 130` et de l'ES 3.0 de l'hôte ; non mesurée
  dans un invité car le périphérique `fv-vmm` ne sert pas encore ce capset).
- Ce qu'il faudrait écrire dans `fv-vmm` (non fait) : fournir les contextes EGL/ANGLE (dlopen de `libEGL.dylib`), publier les capsets 1 et 2,
  et servir les commandes `RESOURCE_CREATE_3D`, `ATTACH_BACKING`, `TRANSFER_{TO,FROM}_HOST_3D`, `RESOURCE_FLUSH` et `SET_SCANOUT` sur des
  ressources `vrend` (aujourd'hui : refus ou traduction en 2D, voir `as_2d`), lecture du scanout par `virgl_renderer_transfer_read_iov`
  (pas de dma-buf sous macOS), clôtures globales (contexte 0). Voir l'estimation en §6.

## 3. Bureau accéléré (observé)

| Bureau | Moteur de rendu réellement utilisé en mode 3D | Preuve |
|---|---|---|
| GNOME 50 / Mutter Wayland (Ubuntu 26.04, noyau 7.0.0-48) | **logiciel** (`kms_swrast`, `llvmpipe`) | journal de `gnome-shell` : `No virgl contexts available on host … failed to create dri2 screen … falling back to kms_swrast`, `Created gbm renderer for '/dev/dri/card0'` ; le bureau s'affiche (capture `fvctl screenshot` : écran d'accueil d'Ubuntu) |
| Xfce / Xorg (Kali 7.2.15, noyau 4 Kio) | **logiciel** (`llvmpipe`) | `glxinfo -B` : `llvmpipe (LLVM 22.1.8)`, `Accelerated: no` ; `eglinfo` : `No virgl contexts available on host` ; Xorg sans DRI3 (« No DRI3 support detected ») |

Causes : le seul GL qui puisse utiliser un GPU virtio-gpu sous Mesa est `virgl` (capset absent, voir §2.2) ou Zink (impossible, §2.1) ;
Mutter et Xorg retombent donc sur le rendu logiciel. **Aucun bureau n'est accéléré par la 3D actuelle de `fv-vmm`, Venus ou pas.**
Le mode 3D n'abîme rien : le bureau s'affiche et le noyau trouve le périphérique sans erreur, même sans Venus fonctionnel (Ubuntu).

- Scanout : le bureau logiciel passe par des ressources 2D classiques (`RESOURCE_CREATE_3D` de texture simple traduit en 2D par `as_2d`,
  `TRANSFER_TO_HOST_*`, `RESOURCE_FLUSH`), donc **ni dmabuf ni modificateurs** ; le curseur est celui du Mac (file de curseur sans effet).
  Le scanout de blob (`SET_SCANOUT_BLOB`, copie du segment partagé) n'a pas été exercé par un bureau Linux (personne n'en crée sans GL
  accéléré).
- Changement de résolution (16d) en mode 3D : Kali/Xfce 1920x1080 -> 2560x1600 -> 1600x900 -> 1920x1080 par `SetDesktopSize`, suivi par
  `xrandr` à chaque fois en 110 à 157 ms ; Ubuntu/GNOME 1920x1080 -> 2560x1600 -> 1920x1080 en 105 et 90 ms (accusé du VNC ; la
  résolution du bureau GNOME n'a pas été relue côté invité).
- Presse-papiers hôte -> invité (16d) en mode 3D : `fvctl agent clipboard-set` « essai 16g é à ç — 😀 » relu à l'octet près par `xclip`
  sous Kali ; envoi accepté sous GNOME (relecture non refaite). Sens invité -> hôte non retesté.
- Fluidité du bureau : non mesurée (rendu logiciel identique au mode 2D).

## 4. Mesures (Kali, noyau 4 Kio 7.2.15, 4 vCPU, 4 Gio, 1920x1080 ; M5 ; `fv-vmm` sans trace)

Banc **hors écran** `vkb` écrit pour l'essai (scratchpad, non gardé) : A = calcul FMA (4 Mi flottants, 512 FMA par élément, 8 dispatches par
soumission, tampon visible de l'hôte) ; B = 8 passes plein écran 1920x1080 avec fragment lourd (64 sin/cos) par image. Même binaire, même VM,
GPU choisi par son nom. Trois exécutions de 10 s par ligne, `vkb` hors trace. CPU hôte = `ps` toutes les secondes sur `fv-vmm` et le serveur de rendu.

| | Venus (GPU Apple M5, MoltenVK) | `llvmpipe` (rendu logiciel, 4 vCPU) | rapport |
|---|---|---|---|
| A calcul, GFLOP/s (3 exécutions) | 1377 / 1375 / 1374 (dispersion < 0,3 %, meilleur 1482) | 4,6 / 4,7 / 4,7 (2 soumissions seulement) | ≈ 290x |
| B images/s | 283 / 256 / 250 (dispersion 12 % ; min 2,0 ms, max 10 ms par image) | 3,1 / 3,1 / 3,1 | ≈ 80x |
| CPU hôte `fv-vmm` pendant la charge | 5 à 6 % | **387 à 393 %** | |
| CPU hôte serveur de rendu | 4 à 6 % | 0 % | |
| écriture CPU dans un tampon visible (Mio/s) | 5308 / 4444 / 4634 | 3498 / 5897 / 4615 | (mémoire de l'hôte mappée dans l'invité : même ordre que la RAM) |

Repos (bureau inactif) : `fv-vmm` 2 % (Kali 28 s, Ubuntu 27 s, mode 3D, `llvmpipe`) ; serveur de rendu 0 % (1 Mio de mémoire résidente) ; un
processus supplémentaire du serveur de rendu (~24 Mio) par client Vulkan. Mémoire résidente de `fv-vmm` : 1,6 à 2,3 Gio pour 4 Gio d'invité
(selon ce que l'invité a touché ; non comparée à une VM 2D). `glmark2` (GL logiciel, seul GL disponible, hors écran 1280x720, sous-ensemble
build/texture/shading/bump/effect2d) : score 1514 / 1499 / 1496, `fv-vmm` à 329 % de CPU hôte ; **pas de comparaison 3D possible** (aucun GL accéléré).
`vkmark`, `vkcube`, `vkgears` : inutilisables (présentation impossible, §1.5).

Réserve : les premières exécutions de la série (avec `FV_VMM_TRACE_GPU3D=1` par erreur) donnaient 191 à 205 images/s : la trace coûte ~30 %,
elle est coupée pour les chiffres ci-dessus.

## 5. Stabilité et sécurité

Observé (Kali, noyau 4 Kio, mode 3D) :

- **Charge de 10 minutes** : `vkb venus 600` (calcul, ~25 000 soumissions) puis 3 minutes de graphique (~50 000 images) : aucune erreur, `dmesg` sans
  message du pilote DRM, `fv-vmm` à 5 à 10 % de CPU, pas de fuite visible (mémoire résidente stable). Réussi **sans trace** une fois, **avec trace** une fois.
- **Blocage intermittent d'un client Vulkan (non résolu)** : sur **plusieurs exécutions longues (150 à 600 s, sans trace)** (nombre exact non consigné ; 2 exécutions de 600 s ont réussi : une avec trace, une sans), le client `vkb` s'est figé avant 5 000 soumissions, bloqué dans le noyau (`drm_syncobj_array_wait_timeout`), CPU invité nul. Le
  diagnostic ajouté (`report_stuck_fences`, voir plus bas) **n'a rien journalisé** : aucune clôture n'était en attente côté `fv-vmm`. D'autres clients
  démarrés pendant le blocage fonctionnent ; `kill -9` du client bloqué suffit ; `fv-vmm` et le noyau ne souffrent pas. Aucune hypothèse prouvée (clôture
  jamais créée côté hôte, réponse perdue, ou course dans `virglrenderer`/MoltenVK ; la file de contrôle, elle, répond). Exécutions de 3 à 40 s : 0 blocage sur
  plus de 30 essais. Le mode de synchronisation par fil de `virglrenderer` n'a pas été essayé. À reprendre avec un journal de commandes borné (anneau en mémoire) avant toute livraison.
- **Cinq redémarrages invité** (`systemctl reboot`, même processus `fv-vmm`) : 5 fois Venus revenu (`vulkaninfo`), `vkb` correct au dernier ; pas d'erreur de
  pilote DRM. Les `WARNING`/`cpuinfo` du tout début du journal du noyau viennent du noyau, pas du GPU (non comparés au mode 2D).
- **Arrêt propre** : `fvctl stop` (méthode « agent ») en 2 s (Kali) et 4 s (Ubuntu), plus aucun processus `fv-vmm` ni `virgl_render_server`. Une ligne
  d'erreur apparaît à la fin du journal (`hostmem : mappage du fond … HV_NO_DEVICE`) : remise à zéro de la fenêtre après destruction de la VM, sans effet.
- **Instantané à chaud** : refus **clair**, côté `fv-vmm` (« instantanés à chaud indisponibles avec le GPU 3D … repassez l'écran en 2D »), la VM reprend ;
  mais le contrôle amont du backend (`live_snapshot_support`) ne le fait que pour Windows, il faudrait l'étendre à Linux en 3D (la configuration d'une VM Linux
  ne porte pas encore le réglage 3D).
- **Client qui plante** : `kill -9` d'un client en plein calcul (2 fois) et d'un client bloqué : contexte détruit, serveur de rendu de ce contexte disparu, le client suivant
  démarre normalement, `fv-vmm` indemne.
- Journaux : Mesa côté invité ne signale rien d'anormal hors des cas de présentation (§1.5) ; `dmesg` : `response 0x1200 (command 0x10c)` et `0x1203` uniquement
  pendant les essais de présentation / Ubuntu 7.0 (blobs refusés).

**Surface d'attaque ajoutée côté hôte** (par rapport à `--gpu virtio`) :

1. `libvirglrenderer` (C) **chargée dans le processus `fv-vmm`** (celui qui détient la VM Hypervisor.framework) : décodage des commandes Venus (protocole Vulkan
   sérialisé, généré), gestion des ressources et des `iovec` pointant dans la RAM de l'invité. Un défaut mémoire s'y exécute avec les droits de `fv-vmm`.
2. `virgl_render_server` (processus séparé, un par contexte client) : exécute les commandes Vulkan de l'invité sur **MoltenVK -> compilateurs de shaders
   (SPIR-V -> MSL -> compilateur Metal du système) -> pilote Metal**. Mêmes droits que l'utilisateur, **non confiné** (pas de profil de bac à sable : binaire signé
   ad hoc sans `com.apple.security.app-sandbox`).
3. Fenêtre `hostmem` : de la mémoire GPU de l'hôte est **mappée en lecture-écriture dans l'invité** (`hv_vm_map`) ; l'invité peut y écrire n'importe quoi. Un blob n'expose que
   sa propre allocation, mais la page est celle de l'hôte (granularité 16 Kio, arrondie, §1.2).
4. Si le capset virgl est un jour activé : `vrend` (traducteur GLSL/TGSI, historiquement la plus grosse source de CVE de `virglrenderer`) + ANGLE + l'OpenGL d'Apple.
5. Aucun autre accès : pas de système de fichiers ni de réseau ajouté ; les ressources restent dans le processus.

Les durcissements possibles (non faits) : exécuter le serveur de rendu sous `sandbox_init`/profil minimal (accès `IOKit`/Metal à garder), limiter la taille des blobs et
des contextes par VM, journaliser les clôtures longues (ci-dessous).

**Ajouts gardés dans `fv-vmm`** : `report_stuck_fences` (une ligne de journal par clôture en attente depuis plus de 3 s : « clôture N du contexte C (anneau R) en attente
depuis S s »). Utile au diagnostic du blocage ci-dessus ; coût nul (un `Instant` par clôture).

## 6. Dépendances et effort pour livrer la 3D sans dossier QEMU

Pile actuelle (`scripts/build-qemu-3d-d3d.sh`, préfixe `~/.ferrovisor/qemu-3d-next`) ; seule une partie sert à `fv-vmm` + Linux :

| Composant | Rôle | Licence | Langage | Provenance | Utile à Linux ? |
|---|---|---|---|---|---|
| `virglrenderer` (utmapp, branche `macos-next`, révision `dd0652b1…`, + `scripts/lib/virgl-venus-hvf.patch`) et `virgl_render_server` | décodage Venus (et `vrend` GL), serveur de rendu | MIT | C | **compilé par nous** (meson, sources git GitHub) | oui |
| MoltenVK 1.4.2 (`libMoltenVK.dylib`, chargé par `dlopen` depuis `/opt/homebrew/lib`) | Vulkan -> Metal | Apache-2.0 | C++ | **bouteille Homebrew précompilée** (`poured_from_bottle: true`), **non compilée par nous** | oui (Venus) |
| `vulkan-loader`, `vulkan-headers`, `spice-protocol`, `epoll-shim`, `rapidjson`, `meson`, `ninja`, `cmake` (Homebrew) | construction | divers permissifs | C/C++ | bouteilles Homebrew (outils de construction, non livrés) | construction |
| ANGLE (`libEGL`, `libGLESv2`, 5 Mio) | EGL/GLES pour `vrend` | BSD-3-Clause | C++ | **compilé par nous** (gn + ninja, sources `chromium.googlesource.com`) ; backend GL **et** Metal présents (`ANGLE_DEFAULT_PLATFORM=metal` donne `ANGLE Metal Renderer`, ES 3.0 dans les deux cas) | seulement pour virgl |
| `libepoxy` | chargement GL | MIT | C | **compilé par nous** | seulement pour virgl |
| OpenGL.framework (déprécié), Metal | pile système macOS, ANGLE-GL lie `OpenGL.framework` | Apple | | système | virgl (backend GL) |
| DXMT (`libdxmt-native`), LLVM 15.0.7, Neptune | D3D11 -> Metal | DXMT : à vérifier ; LLVM : Apache-2.0 avec exception | C++ | **compilés par nous** | **non** (Windows seulement) |
| Mesa 25+/26 (`mesa-vulkan-drivers`, pilote `venus`) et noyau DRM | côté invité | MIT / GPL-2.0 | C | paquets de la distribution invitée, **rien à livrer** | oui |

Pour livrer la 3D Linux dans l'app **sans aucun dossier QEMU** : `fv-vmm` charge déjà `libvirglrenderer` par `dlopen` depuis un préfixe configurable
(`--3d-prefix`) ; QEMU lui-même n'est pas utilisé. Il manque :

1. Un script de construction **sans QEMU** de `virglrenderer` + serveur de rendu (retirer les étapes QEMU/usbredir/DXMT/LLVM de `build-qemu-3d-d3d.sh`) et son
   empaquetage dans `Resources/3d` (signature, bibliothèque de bibliothèques `@rpath`). **Petit (1 à 2 jours)**, car l'essentiel existe.
2. **MoltenVK compilé par nous** (aujourd'hui une bouteille Homebrew, contraire à « aucun binaire tiers précompilé ») : `fetchDependencies` clone ~6 dépôts
   (SPIRV-Cross, SPIRV-Tools, glslang, Vulkan-Headers/Loader…), `make macos`, bibliothèque dynamique signée. **Moyen (2 à 4 jours)**, risque : épinglage des
   révisions compatibles et mise à jour de MoltenVK (`nullDescriptor`, voir ci-dessous).
3. Le chargement du `libMoltenVK.dylib` par son nom nu doit pointer vers la copie livrée (variable d'environnement / `DYLD_FALLBACK_LIBRARY_PATH` posée par `fv-vmm`
   vers `Resources/3d/lib` au lieu de `/opt/homebrew/lib`). **Petit.**
4. Pour OpenGL (virgl) : ANGLE + libepoxy compilés (déjà dans le script) **et** le code `vrend` dans `fv-vmm` (voir ci-dessous).

Alternatives en Rust : **aucune de mûre** (supposé, non cherché hors de la liste des paquets Debian vue pendant l'essai : `rutabaga-gfx` (BSD-3, crosvm) enveloppe `virglrenderer` ou
`gfxstream`, il ne remplace pas le moteur ; `wgpu`/`vulkano` ne décodent pas le protocole Venus). Un moteur Venus en Rust au-dessus de Metal serait un projet de plusieurs mois
(décodeur du protocole Vulkan sérialisé + traduction SPIR-V -> MSL, soit ce que MoltenVK et `vkr` font), à écarter pour cette version.

## 7. Estimation de l'OpenGL par virgl dans `fv-vmm`

À écrire (non fait, ~ 600 à 900 lignes de Rust + tests + 1 à 2 semaines de débogage invité, **risque élevé**) :

- contextes EGL/ANGLE fournis par `fv-vmm` (`dlopen` de `libEGL`, pbuffer 1x1, un contexte par contexte `vrend`, partage) ; choix `ANGLE_DEFAULT_PLATFORM=metal` ;
- capsets 1/2 dans la liste ; commandes `RESOURCE_CREATE_3D` (toutes cibles), `ATTACH_BACKING`/`DETACH_BACKING`, `TRANSFER_{TO,FROM}_HOST_3D`, `RESOURCE_FLUSH`,
  `SET_SCANOUT` sur ressource `vrend` avec relecture (`virgl_renderer_transfer_read_iov`) vers l'image du VNC ; clôtures globales (contexte 0, `virgl_renderer_create_fence`) ;
- **le fil unique actuel** (état 2D + clôtures + bibliothèque) devient un fil propriétaire du contexte GL (la bibliothèque exige le même fil que `make_current`) ;
- tout ce qui est créé par le pilote DRM comme « surface » (`RESOURCE_CREATE_3D`) doit passer à `vrend` (aujourd'hui traduit en 2D par `as_2d`) : le bureau logiciel et
  l'écran UEFI changent de chemin ;
- plafond : **OpenGL 3.0 / ES 3.0** (supposé, §2.2) : suffisant pour Mutter/GNOME 50 et xfwm4 (non vérifié), insuffisant pour les jeux et les applications GL 4.x.

## 8. Recommandation

1. **Livrer d'abord Venus seul, comme fonction expérimentale « Vulkan hors écran / calcul »**, **pas comme accélération du bureau** : il marche (1,37 TFLOP/s contre 4,7 GFLOP/s
   en logiciel, 5 % de CPU hôte contre 390 %), mais **ni le bureau ni aucune fenêtre Vulkan n'en profitent** (présentation impossible avec MoltenVK 1.4.2, Zink impossible), et il
   exige un **noyau ≥ 7.2 (`blob_alignment`)** : Kali l'a, Ubuntu 26.04 (7.0) non. Intérêt réel : outils d'apprentissage automatique/GPU dans une VM Linux (llama.cpp Vulkan, etc., **supposé**, non essayé).
2. **OpenGL à retenir : virgl (`vrend`) via ANGLE-Metal, pas Zink.** Zink est fermé par MoltenVK (`nullDescriptor`). virgl est la seule voie qui accélère Mutter et Xorg, avec un plafond de GL 3.0/ES 3.0.
   C'est le gros chantier du produit (§7) ; à ne lancer qu'avec le plan suivant.
3. **Étapes** : (a) résoudre le blocage intermittent des clôtures Venus (anneau de commandes borné en mémoire, essai du mode de synchronisation par fil de la bibliothèque, essai d'une version plus récente de `virglrenderer`) ;
   (b) prototype virgl hors écran (`glxinfo -B` dans l'invité, `glmark2` hors écran, version GL réelle) avant toute interface ; (c) bureau : scanout par relecture, mesure Mutter/xfwm4 ;
   (d) construction autonome (MoltenVK, ANGLE, virglrenderer sans QEMU), signature, empaquetage ; (e) refus d'instantané et réglage 3D dans la configuration d'une VM Linux ;
   (f) durcissement du serveur de rendu.
4. **Risques** : dépendance à un MoltenVK tiers (capacités Metal), au GL d'Apple si ANGLE-GL (utiliser le backend Metal), à la version du noyau invité (`blob_alignment` >= 7.2 ; sinon aucune 3D :
   seul repli : noyau à pages de 16 Kio, ex. `linux-image-*-arm64-16k` de Debian/Kali, qui a aussi démarré ici), surface d'attaque hors bac à sable (§5), blocage intermittent non expliqué (§5),
   et comparaison défavorable à l'effort : gain visible seulement pour GL 3.0 d'un bureau Linux (le rendu logiciel de 4 vCPU suffit déjà à `glmark2` ~1500 hors écran).
   **Alternative moins risquée pour le bureau** : améliorer le rendu logiciel (affinité des vCPU, résolution) plutôt que d'ajouter 1 000 lignes de GL.

## 9. Modifications gardées dans l'arbre

- `crates/fv-vmm/src/hostmem.rs` : `map_blob` arrondit la taille à la page hôte (corrige l'échec `Unaligned` des blobs de taille non multiple de 16 Kio, ex. l'anneau Venus de 0x21000
  octets) ; test `taille_arrondie_a_la_page_hote` (et l'ancien test d'alignement adapté). **Effet possible sur la 3D Windows** : le pilote `viogpu3d` alloue des blobs de tailles multiples de 16 Kio
  (aucun refus `Unaligned` n'avait été vu en phases 14/15) ; si un blob de taille non alignée était demandé, il est maintenant mappé (au lieu d'être refusé) ; seul risque : une queue arrondie
  qui chevauche un voisin donne `Overlap` (refus comme avant). Aucune VM Windows lancée ici.
- `crates/fv-vmm/src/dev/virtio_gpu3d.rs` : `report_stuck_fences` (journal seulement). **Effet 3D Windows** : une ligne de journal si un client attend une clôture plus de 3 s ; aucun changement de comportement.
- `crates/fv-backend/src/native.rs` : `linux_gpu_args` + variable `FV_EXPERIMENTAL_LINUX_3D=1` (option expérimentale, **désactivée par défaut** : sans la variable, arguments identiques à ceux d'avant) ;
  test `gpu_linux_2d_par_defaut_3d_seulement_en_essai`. Aucun effet sur Windows.
- **Correctif gardé hors arbre** (scratchpad) : `<dossier temporaire>/virtio_gpu3d-essai-16g.patch` (trace du capset Venus et tentative `FV_VMM_3D_NO_BLOB_ID0` qui met
  `supports_blob_id_0 = 0` dans le capset : **sans effet utile**, l'anneau reste un blob hôte), plus la sonde C `probe/g.c` (virglrenderer + ANGLE) et le banc `vkb` (`vkb/`).

## 10. Ce qui n'a pas été vérifié

- Venus sous GNOME/Mutter Wayland (le noyau 7.0 d'Ubuntu 26.04 n'a pas `blob_alignment` ; pas de noyau ≥ 7.2 disponible dans l'archive vue) ; Fedora, KDE, Sway.
- Version OpenGL réelle d'un invité avec virgl (capset non servi par `fv-vmm`) ; Zink avec une MoltenVK plus récente que 1.4.2.
- Cause du blocage intermittent des clôtures.
- Fluidité subjective, curseur matériel, dmabuf, modificateurs ; presse-papiers invité -> hôte et lecture sous GNOME en mode 3D ; résolution GNOME relue côté invité.
- Mesures de consommation d'énergie ; mémoire comparée à une VM 2D ; benchmarks Vulkan réels (`vkmark`) : impossibles (présentation).
- Instantané à froid d'une VM Linux 3D ; arrêt forcé pendant une charge GPU ; plusieurs clients Vulkan simultanés sous charge.
