# Phase 7a — Accélération 3D (étape d'essai de faisabilité)

Objectif : savoir si une VM Windows 11 ARM de Ferrovisor peut obtenir un GPU paravirtualisé
(Direct3D / Vulkan / OpenGL) sur Mac Apple Silicon, avec des composants **construits depuis leurs
sources**, et ce qu'il faudrait pour l'intégrer proprement. Essai sur la VM jetable `win11-test`
uniquement ; `win11`, l'app, le QEMU Homebrew et leurs fichiers ne sont pas touchés.

Ce document est écrit d'abord, puis enrichi au fil de l'essai (section « Journal » en bas).

## 1. Ce que la recherche des sources a établi (avant toute construction)

La pile visée dans la demande (« UMD Mesa gallium virgl : D3D10/OpenGL ») **n'existe pas telle quelle**
pour Windows. L'état réel des dépôts (fin 2026) :

| Pièce | Dépôt / branche | Rôle |
| --- | --- | --- |
| KMD WDDM `viogpu3d.sys` (+ `vgpusrv.exe`, `viogpuap.exe`) | `osy/kvm-guest-drivers-windows@neptune` (identique, au commit près, à `utmapp/viogpu-wddm@neptune`) | Pilote noyau générique : transport virtio-gpu, capsets/contextes. **Ne parle ni virgl ni OpenGL** ; il expose les capsets Venus (4) et Neptune (7) |
| UMD Direct3D « Neptune » (`neptune_umd.dll`, D3D11 + D3D12 + DXGI) | `utmapp/mesa@neptune` (`src/virtio/neptune/triton`) | Sérialise les appels COM dans un anneau partagé ; **nécessite MSVC (cl.exe) et les en-têtes WDK** (`d3d10umddi.h`, `/guard:cf`, `/FORCE:MULTIPLE`) |
| UMD Vulkan « Venus » (`vulkan_virtio.dll` + `virtio_icd.json`) | `utmapp/mesa@neptune` (`-Dvulkan-drivers=virtio`) | Vulkan sur virtio-gpu, rendu par l'hôte |
| Recette de build côté invité | `utmapp/build-viogpu3d` (scripts PowerShell, VS 2022 + WDK + Python + Git, hôte x64 **ou ARM64**, `-Arch arm64x`) | Construit KMD + UMD, paquet signé en mode test |
| Hôte : rendu | `utmapp/virglrenderer@neptune` (`-Dneptune=true -Dvenus=true`) | Neptune → bibliothèque dlopen `libdxmt-native.dylib` (D3D11→Metal, arm64) ; D3D12 : pas de point d'entrée DXMT (échec propre) ; Venus → Vulkan (MoltenVK) |
| Hôte : D3D11→Metal | `utmapp/dxmt` (fork de `3Shain/dxmt`, `-Dnative_llvm_path=…`, LLVM 15 exact) | Nécessite **le compilateur Metal de Xcode** (`xcrun metal`) |
| Hôte : QEMU | la branche `utm-edition-neptune` citée par le blog UTM **n'est pas publique** (aucune branche `neptune` dans `utmapp/qemu`) | Il faut un correctif QEMU (capset 7 + drapeau `VIRGL_RENDERER_NEPTUNE`) à écrire nous-mêmes |

Conséquences :

- **Direct3D (D3D11)** = Neptune : guest `neptune_umd.dll` → virglrenderer → DXMT (Metal). D3D12 hôte absent
  (DXMT n'a pas de D3D12 ; vkd3d-proton non disponible sur Mac). D3D9 : servi par `D3D9On12`, donc
  inutilisable sans D3D12. D3D10 : pas de UMD (DXMT l'a, pas le chemin Neptune).
- **OpenGL** : aucun ICD OpenGL pour Windows dans cette pile (pas de gallium virgl côté invité). Le seul
  OpenGL possible serait `opengl32` de Microsoft (« OpenGL Compatibility Pack » = GL→D3D12 : donc inutile ici)
  ou Mesa `zink`/`llvmpipe` logiciel dans l'invité. À noter comme **limite**, pas comme objectif.
- **Vulkan (Venus)** : guest `vulkan_virtio.dll` → virglrenderer Venus → MoltenVK → Metal.

## 2. Architecture visée

```
Windows 11 ARM (win11-test)                       Mac (QEMU 3D dédié, préfixe séparé)
┌───────────────────────────────┐   virtio-gpu    ┌──────────────────────────────────────────┐
│ app D3D11 → neptune_umd.dll   │  (capset 7)     │ QEMU virtio-gpu-gl-pci                    │
│ app Vulkan → vulkan_virtio.dll│  (capset 4)     │  └ virglrenderer (neptune, venus)         │
│ viogpu3d.sys (KMD WDDM)       │ ───────────────▶│      ├ Neptune → libdxmt-native → Metal   │
└───────────────────────────────┘                 │      └ Venus   → MoltenVK → Metal         │
                                                  │ scanout → affichage (voir § 4)            │
                                                  └──────────────────────────────────────────┘
```

Provenance : tout vient de sources (QEMU depuis l'archive officielle qemu.org, virglrenderer/Mesa/DXMT/viogpu
depuis Git, outils depuis Homebrew core et les sources officielles Microsoft pour MSVC/WDK utilisés **dans l'invité** via winget).
Aucun .exe/.dll/.sys/.dylib précompilé de dépôt tiers n'est exécuté ni installé. Signature : certificat de
test généré par nos soins (`openssl` + `osslsigncode`, ou `New-SelfSignedCertificate` dans l'invité).

## 3. Choix de construction

- **Hôte (macOS)** : QEMU 11.1.4 (archive qemu.org) dans `~/Library/Application Support/Ferrovisor/qemu-3d`
  (préfixe dédié, hors dépôt), via `scripts/build-qemu-3d.sh` ; virglrenderer et dépendances dans le même préfixe.
- **Invité (Windows)** : KMD WDDM et UMD exigent MSVC + WDK. Pas de voie propre depuis macOS (mingw-w64 n'a pas
  les en-têtes WDK DDI ; `clang-cl` + SDK Microsoft = binaires/en-têtes Microsoft non libres). **Option retenue :
  construire dans `win11-test`** avec Visual Studio Build Tools 2022 + WDK + Python + Git installés par winget
  (outils officiels Microsoft), en exécutant la recette `utmapp/build-viogpu3d` sur les sources que nous lui
  fournissons (dossier partagé). `scripts/build-viogpu3d.sh` orchestre l'ensemble depuis le Mac (fvctl agent).
- **Affichage** : voir § 4.

## 4. Affichage de l'image rendue en 3D (implication pour l'app)

L'app lit aujourd'hui un framebuffer par VNC (socket Unix). Avec `virtio-gpu-gl`, le scanout passe par la
voie GL du display QEMU : `-display cocoa,gl=es` (fenêtre QEMU), `-display egl-headless` (+ VNC : non supporté
sous macOS), ou D-Bus (non supporté sous macOS). Étude détaillée et décision dans le journal.

## 5. Risques

1. **Xcode absent** (seul `Command Line Tools`) : pas de compilateur Metal → DXMT (donc D3D11) non constructible ici ;
   MoltenVK idem à partir des sources.
2. QEMU : support Venus/Neptune sous macOS partiel en amont ; correctifs à écrire.
3. Signature en mode test : Secure Boot à désactiver sur `win11-test`.
4. D3D12/OpenGL absents (voir § 1).
5. Stabilité TDR / performances : à mesurer.

## 6. Plan

1. Cette spécification.
2. `scripts/build-qemu-3d.sh` : QEMU 3D + virglrenderer + dépendances, préfixe dédié.
3. `scripts/build-viogpu3d.sh` : construction du pilote dans `win11-test`.
4. Backend : `display.gpu = "virgl"` (config), `fvctl` pour l'activer, choix du QEMU 3D ; mode 2D par défaut inchangé.
5. Essai sur `win11-test` : Secure Boot/testsigning, certificat, pnputil, redémarrage, vérifications.
6. Mesures et recommandations d'intégration.

## Journal

(voir sections suivantes, ajoutées au fil de l'essai)

## Journal d'avancement (arrêt intermédiaire)

- Hôte : QEMU 3D 11.1.4 (virglrenderer + Venus + ANGLE/Metal) construit depuis les sources dans `~/.ferrovisor/qemu-3d` (`scripts/build-qemu-3d.sh`). `display.gpu = "virgl"` et `fvctl gpu <vm> [virtio|virgl]` ajoutés ; en mode virgl l'affichage est `-display cocoa,gl=es` (VNC incompatible avec GL, `screendump` : « no surface »).
- Neptune/D3D11 côté hôte (DXMT) : impossible sans compilateur Metal d'Xcode (seuls les Command Line Tools sont installés). Seul Venus (Vulkan via MoltenVK) est donc testable. Aucun UMD OpenGL Windows n'existe dans cette pile.
- Agent invité : commande `exec` ajoutée (`fvctl agent <vm> exec '<cmd>'`).
- Invité win11-test : `neptune_umd.dll` et `vulkan_virtio.dll` (ARM64) compilés avec MSVC. Le KMD échoue : les toolsets `WindowsKernelModeDriver10.0` sont introuvables. Le WDK 26100 (winget) s'installe sans son VSIX pour les Build Tools ; l'ajout du composant `Component.Microsoft.Windows.DriverKit.BuildTools` n'a pas suffi ; la réinstallation du WDK (`--force`) échoue (code 2008). Piste : installer le VSIX WDK à la main depuis le WDK ou utiliser Visual Studio Community complet.
- Non fait : installation du pilote, désactivation de Secure Boot, tests, mesures.

## Journal — essai sur win11-test (suite et résultats)

### Pilote : le KMD se construit, signé en mode test

- **Cause du blocage MSB8020** : les toolsets `WindowsKernelModeDriver10.0` etc. viennent du composant individuel
  « Windows Driver Kit » de **Visual Studio** ; les Build Tools ne l'ont pas (le WDK `wdksetup.exe` journalise
  `WDKVsixComponentRequired=1`). Solution retenue : **Visual Studio 2022 Community** (installeur officiel Microsoft,
  SHA-256 identique à celui du manifeste winget), `C:\VS2022`, composants `Workload.NativeDesktop`,
  `VC.Tools.ARM64/ARM64EC`, `Windows11SDK.26100`, **`Component.Microsoft.Windows.DriverKit`** et les bibliothèques
  **Spectre ARM64/ARM64EC** (MSB8040 sinon). Les Build Tools ont été désinstallés (`vswhere -latest` hésitait entre les deux).
  `scripts/build-viogpu3d.sh` installe désormais cet ensemble. Il vérifie aussi Python (`Python312-arm64\Lib\encodings` :
  une installation interrompue avait laissé un Python sans bibliothèque standard, d'où une erreur `encodings` dans git_sha1_gen).
  Pièges rencontrés : MSBuild/vctip résiduels bloquent `vs_Community modify` (code 8006) ; `winget` Python code 1601/1603 tant que
  l'installateur MSI est occupé.
- **Résultat** : `target/guest/viogpu3d-arm64/` : `viogpu3d.sys` + `.inf` + `.cat` (signés par `CN=Ferrovisor Test Signing (phase 7a)`,
  certificat généré dans l'invité), `neptune_umd.dll`, `vulkan_virtio.dll`, `virtio_icd.json`, `vgpusrv.exe`, `viogpuap.exe`, `.cer`.
- **Installation** : certificat dans `Root` et `TrustedPublisher` (`certutil -addstore`), `pnputil /add-driver viogpu3d.inf /install`.
  Le périphérique est le même `PCI\VEN_1AF4&DEV_1050` : le pilote s'installe aussi en mode `virtio` mais **échoue (code 43)** sans
  `virtio-gpu-gl` (attendu). En mode `virgl` : « Red Hat VirtIO GPU 3D controller », état démarré.

### Trois obstacles côté hôte/pilote, dans l'ordre

1. **Binaire `fvctl` périmé** (sans `-display cocoa,gl=es`) : `The display backend does not have OpenGL support enabled`. Reconstruit.
2. **`libMoltenVK.dylib` introuvable** par le serveur de rendu virglrenderer (`vkr: failed to open libvulkan`, chargement par nom nu) →
   `vkCreateInstance = -1`. Correction dans le backend (`qemu.rs`) : en mode `virgl`, `DYLD_FALLBACK_LIBRARY_PATH=/opt/homebrew/lib:/usr/local/lib`
   (MoltenVK vient de Homebrew core). Attention : un lanceur `/bin/sh` (cas de `qemu-system-aarch64-d3d`) perd les variables `DYLD_*` (SIP).
3. **Alignement des blobs sur la page hôte (16 Kio)** : QEMU refuse (`virtio_gpu_virgl_map_resource_blob: blob N size 0x21000 offset … not
   host-page aligned`, réponse `0x1200`) tout blob dont taille ou offset n'est pas multiple de 16 Kio sous HVF. Le KMD `viogpu3d` découpe la fenêtre
   hostmem par pages de 4 Kio et ne tient pas compte de `VIRTIO_GPU_F_BLOB_ALIGNMENT` : toute carte Venus **et** Neptune échoue
   (`RES_INFO escape failed 0xc00000a3`, `failed to create ring`). **Correctif** (`scripts/lib/guest-patch-viogpu3d-hostpage.ps1`, appliqué
   automatiquement par la construction) : `ShmemAlloc`/`ShmemFree` en blocs de 4 pages alignés sur 4 pages, et taille des blobs arrondie à 16 Kio
   dans le constructeur d'allocation blob. Ce correctif est local à nos sources construites (non remonté en amont).

### Vulkan (Venus → MoltenVK → Metal), QEMU `~/.ferrovisor/qemu-3d` : **OK**

`vk_probe.exe` (étendu : rendu d'un triangle hors écran 64×64 RGBA8 avec shaders SPIR-V, `guest/3d-probes/tri_*.h`, relecture des pixels) :

```
vkCreateInstance = 0 ; 1 GPU
GPU 0 : Virtio-GPU Venus (Apple M5) | type 1 (intégré) | API 1.1.357 | vendeur 0x106b
  maxImageDimension2D=32768, 4 familles de files (graphics|compute|transfer), tas de 16384 Mio
  vkCreateDevice = 0
  rendu triangle 64x64 : pixel centre (0,255,0,255), coin (0,0,0,255) ; verts 1352, noirs 2744, autres 0
  RESULTAT TRIANGLE : OK
```

Le GPU Metal de l'hôte est donc bien utilisé depuis Windows ARM, par le chemin ICD Vulkan Venus (le chargeur Vulkan Windows n'a pas été
testé : la sonde charge l'ICD directement).

### Direct3D 11 (Neptune → DXMT → Metal), QEMU `~/.ferrovisor/qemu-3d-next` : **OK**

Lancement sans modification du code : `FV_QEMU_3D=~/.ferrovisor/qemu-3d-next/bin/qemu-system-aarch64-d3d FV_3D_NEPTUNE=1 FV_3D_HOSTMEM=4G fvctl start win11-test`
(`virtio-gpu-gl-pci,blob=on,hostmem=4G,venus=on,neptune=on` + `-display cocoa,gl=es`). Journal hôte : « Neptune renderer initialized », contexte Neptune
créé pour `dwm.exe` (le bureau Windows lui-même passe par `neptune_umd.dll`).

`d3d11_probe.exe` :

```
neptune: Neptune device created successfully
D3D11CreateDevice(matériel) = 0x00000000, niveau 0xb000      (11_0 ; dxdiag : 11_1,11_0,10_1,10_0,9_3,9_2,9_1)
Adaptateur : Red Hat VirtIO GPU 3D controller | vendeur 0x1af4 | périph 0x1050 | mémoire dédiée 4096 Mio
CreateTexture2D / CreateRenderTargetView / Map = 0x0 ; pixel (0,0) = 255 0 0 255 -> OK
```

`dxdiag /t` : carte « Red Hat VirtIO GPU 3D controller », pilote `neptune_umd.dll` 100.6.101.58000, DDI 11.1, **WDDM 2.2**, mémoire dédiée 4096 Mio ;
« DirectX Version: DirectX 12 » est celle du système Windows, pas une prise en charge D3D12 par le pilote (D3D12 absent côté hôte).
Sans le correctif d'alignement, le même test échouait (`D3D11CreateDevice = 0x80004005`, § ci-dessus). `edge://gpu` n'a pas été exploité :
Edge se lance mais la fenêtre QEMU reste noire (voir plus bas), donc rien à lire.

### Affichage : encore noir

La fenêtre `QEMU win11-test` (`-display cocoa,gl=es`) reste **noire** avec le pilote 3D (pas de bureau), alors que le rendu hors écran et les
lectures sont corrects. Avec le premier démarrage (KMD non corrigé), l'image était corrompue (bandes noires/grises). Le chemin scanout
(guest → ressource scanout → texture ANGLE/Metal → `cocoa`) n'est pas fonctionnel dans cette configuration ; pistes : `VIRGL_LOG_LEVEL=debug`
sur `set_scanout`/`resource_flush`, tester `xres/yres` réduits (le défaut 3840×2400 dépasse peut-être une limite), vérifier `-display cocoa`
avec `gl=on`, ou capture de la texture. Captures dans le scratchpad : `qemu1.png` (démarrage corrompu), `qemu-d3d-desktop.png` / `qemu-d3d-edge.png` (noir).
Observation : `screencapture -l` n'a plus pu capturer la fenêtre lors du dernier démarrage (« could not create image from window »).

### Limites et pistes

- **D3D12/D3D9/OpenGL** : inchangé (§ 1). `d3d11_probe` tourne en natif ARM64 ; les jeux x64 émulés exigent un UMD **ARM64X** (`build-viogpu3d.sh vm arm64x`, non essayé).
- **Piles séparées** : Venus fonctionne avec `qemu-3d` (correctifs HVF/MoltenVK de la référence), D3D11 avec `qemu-3d-next` ; non testé : Venus dans `qemu-3d-next`.
  Un seul mode à la fois par VM tant que les deux QEMU ne sont pas fusionnés.
- **Agent invité** : après chaque démarrage de win11-test, `fvctl agent … exec` répondait « agent trop ancien » jusqu'à un `agent update` (le service
  démarré reste l'ancien `fv-agent.exe` ; l'`update` le remplace pour la session). À investiguer (l'empreinte remontée est celle du nouvel exécutable).
- **D3D11 via DXMT (hôte)** : voir `docs/phase-7a-d3d11.md` (Xcode + Metal Toolchain, LLVM 15 exact) ; il suffit de ne pas oublier `libdxmt-native.dylib` dans le préfixe.
- **Intégration à l'app (affichage sans VNC)** : le VNC QEMU n'accepte pas le GL ; pistes concrètes, de la plus simple à la plus lourde :
  1. garder la fenêtre QEMU `cocoa,gl=es` pour le mode 3D (aujourd'hui) et l'afficher par l'app comme fenêtre séparée ;
  2. `-display dbus` n'est pas disponible sous macOS (la liste `-display help` du QEMU 3D : `none, egl-headless, curses, cocoa, dbus`, mais dbus exige libdbus/gio et un
     chemin dma-buf/texture Linux) ; `egl-headless` fonctionne sans fenêtre mais n'expose l'image qu'à travers D-Bus/SPICE (absents) ;
  3. patch QEMU : un `DisplayChangeListener` qui, au `gl_scanout_texture`/`gl_update`, lit la texture ANGLE (ou son `IOSurface` via
     `EGL_ANGLE_iosurface_client_buffer`) et la publie en mémoire partagée (`IOSurface` global) ; l'app l'affiche dans un `CALayer` ou lit l'`IOSurface`
     sans copie. C'est la voie propre pour l'app, à coût de développement moyen (≈ 300 lignes côté QEMU) ;
  4. mode « copie » : `gl_scanout_get_image`/`dpy_gl_update` → copie CPU vers le framebuffer VNC existant (simple mais ruine une partie du gain).
- **Backend Ferrovisor** : `display.gpu = "d3d11"` non ajouté : les variables `FV_QEMU_3D`, `FV_3D_NEPTUNE`, `FV_3D_HOSTMEM` suffisent aujourd'hui ;
  la seule modification du code est `DYLD_FALLBACK_LIBRARY_PATH` pour MoltenVK en mode `virgl`.
- **État de la VM** : `win11-test` est arrêtée (arrêt propre), mode GPU `virgl` (elle démarre normalement dans ce mode ; en mode `virtio` le pilote
  viogpu3d est en erreur 43 — repasser par `fvctl gpu win11-test virtio` et désinstaller `oem14.inf` pour retrouver le 2D). VS 2022 Community (~15 Go) est
  installé dans l'invité ; le serveur HTTP temporaire est arrêté.

## Journal — affichage 3D (écran noir résolu)

### Diagnostic du scanout (trace QEMU `-trace virtio_gpu_cmd_*`)

Séquence vue au démarrage de `win11-test` en mode `virgl` + Neptune : UEFI en `RESOURCE_CREATE_2D` + `SET_SCANOUT` + `RESOURCE_FLUSH`
(visible), puis le pilote `viogpu3d` crée trois blobs de 3 Mio (1024×768 B8G8R8A8, `RESOURCE_CREATE_BLOB`) et présente **uniquement par
`SET_SCANOUT_BLOB`** en tournant sur les trois (aucun `RESOURCE_FLUSH`). Cause de l'image noire :

1. `virgl_cmd_set_scanout_blob` (QEMU) exige un **dma-buf** (`virtio_gpu_update_dmabuf` → `gl_scanout_dmabuf`). Sous macOS il n'y a pas de dma-buf :
   le blob d'un contexte Neptune/DXMT est un **segment de mémoire partagée** (`VIRGL_RESOURCE_FD_SHM`, `info.fd`) que le GPU Metal remplit
   (mémoire unifiée). Ni `cocoa,gl=es` ni `egl-headless` n'implémentent le chemin dma-buf sur ce QEMU : la commande est « réussie » mais aucun
   afficheur n'est prévenu (noir). (Le virglrenderer `macos-next` offre en plus `virgl_renderer_create_handle_for_scanout` → `MTLTexture` ; non
   nécessaire ici.)
2. Le premier démarrage corrompu venait de l'ancien KMD non aligné (corrigé depuis, `guest-patch-viogpu3d-hostpage.ps1`).

Comparaison UTM : UTM n'utilise pas l'afficheur de QEMU, mais CocoaSpice (vue Metal) qui reçoit la `MTLTexture` produite par
`virgl_renderer_create_handle_for_scanout` ; le correctif QEMU d'UTM pour Neptune n'est pas public (voir § 1).

### Correctif QEMU (`scripts/lib/qemu-fv-scanout.patch`, appliqué par `build-qemu-3d.sh` et `build-qemu-3d-d3d.sh`)

- `hw/display/virtio-gpu-virgl.c` (Darwin) : `SET_SCANOUT_BLOB` projette le segment partagé (`mmap` du descripteur), **copie le rectangle**
  (pixman, toute conversion de format) dans une surface 2D classique de la console et prévient les afficheurs (`qemu_console_update`).
  Les afficheurs n'ont donc besoin d'aucun support dma-buf/GL pour ce chemin : VNC, `egl-headless` et `cocoa` fonctionnent.
- `ui/egl-headless.c` + `ui/egl-helpers.c` + `ui/egl-context.c` : `egl-headless` plantait sous macOS (SIGSEGV dans `glGenTextures` d'ANGLE).
  L'ANGLE construit ici utilise le **backend OpenGL/CGL** (valeur par défaut quand `angle_enable_gl=true` ; pas Metal, contrairement à ce
  que disait la première rédaction) : EGL doit être initialisé **sur le fil de la boucle principale** (le thread de `qemu_init` est le fil
  Cocoa) et le contexte rendu courant avec une **surface pbuffer 1×1** (jamais « sans surface »). `egl-headless` fait donc son `egl_init` dans une
  bottom-half de la boucle principale, comme `ui/cocoa.m`.

### Résultat

`-display egl-headless,gl=es -vnc unix:…` + virtio-gpu-gl (Neptune) : **le VNC fonctionne avec le GPU 3D**, `fvctl screenshot` montre le
bureau Windows rendu par DWM via Neptune/DXMT (`docs/phase-7a-bureau-3d.png`, 1024×768 ; la résolution suit le mode choisi par Windows).
**Le chemin d'affichage de l'app est donc inchangé** : même lecture VNC (`crates/fv-display`, `VMDisplay.swift`), mêmes entrées clavier/souris,
presse-papiers et curseur ; seul le backend QEMU change (`crates/fv-backend/src/qemu.rs` : `virgl` + frontend `app` → `egl-headless,gl=es` + `-vnc` ;
frontend `QemuWindow` → `cocoa,gl=es` comme avant). Le mode 2D (`virtio`) est inchangé (test unitaire).

### Options évaluées pour l'affichage (et pourquoi pas IOSurface pour l'instant)

| Option | Verdict |
| --- | --- |
| `egl-headless` + VNC (retenue) | ≈ 60 lignes de correctif, zéro changement dans l'app ; coût : une copie CPU du bloc (1080p ≈ 8 Mio) par présentation, puis encodage VNC (identique au mode 2D) |
| Afficheur QEMU « ferrovisor » exportant une `IOSurface` | zéro copie côté app mais exige : afficheur C neuf (~300 lignes), export Mach/XPC, canal de contrôle (taille, curseur), entrées par QMP `input-send-event` (VNC perdu), vue Metal dans l'app. À faire si le débit VNC devient limitant (4K, 60 i/s) ; le blob SHM étant déjà CPU-visible, on pourrait y copier directement vers une `IOSurface` partagée |
| `-display dbus` | non porté sous macOS (libdbus + dma-buf Linux) |
| spice-gl | pas de client macOS, GL spice exige dma-buf/texture partagée Linux |

### Anomalie « agent trop ancien » après chaque démarrage : **pas un bug de l'agent**

Le journal du service invité (`C:\ProgramData\Ferrovisor\service.log`, via `fvctl agent … diag`) montre, à chaque connexion,
`update_agent_commit` d'un exécutable de **2 036 736 octets (SHA-256 82d1eaab…)** juste après (ou avant) notre mise à jour (c9de96a2…, 2 080 256 octets).
82d1… est exactement le `fv-agent.exe` embarqué dans `build/Ferrovisor.app` (construite à 08:15, avant l'ajout de `exec`) : l'**app Ferrovisor
ouverte** se connecte au relais d'agent de la VM en cours (multi-clients) et applique `update_agent_if_needed` (empreinte **différente** de celle
embarquée → remplacement). Elle **rétrograde** donc l'agent récent à son agent embarqué, plus ancien, qui ne connaît pas `exec`
(« unknown variant `exec` » dans le journal). Ce n'est pas l'absence d'app mais sa présence avec un bundle périmé. Solutions : reconstruire
l'app (`scripts/build-app.sh`) avant de relancer, ou fermer l'app pendant les essais de développement. Le comportement « mise à jour si l'empreinte
diffère » est volontaire (pas de numéro de version ordonné : `agent_version` vaut toujours `0.1.0`) ; pas modifié.
Remarque : `fvctl agent … exec` sans réponse ne l'indique plus que par un délai ; le message « agent trop ancien » n'apparaît qu'à l'expiration.

### Reste à faire pour l'intégration complète

- **Empaquetage du QEMU 3D dans l'app** : `~/.ferrovisor/qemu-3d-next` (QEMU patché + `libvirglrenderer`, `libdxmt-native`, ANGLE, `virgl_render_server`,
  lanceur à variables `NPT_*`/`RENDER_SERVER_EXEC_PATH`) à copier dans `Contents/Resources` avec rpath relatifs ; MoltenVK (Homebrew) à embarquer ou
  documenter (`DYLD_FALLBACK_LIBRARY_PATH`) ; fusionner Venus et Neptune dans un seul QEMU (aujourd'hui `qemu-3d` = Venus avec correctifs HVF,
  `qemu-3d-next` = D3D11) ; `FV_3D_NEPTUNE`/`FV_3D_HOSTMEM` à remplacer par un réglage `display.gpu = "d3d11"`.
- **Installation du pilote** par l'installateur des outils : `viogpu3d` (certificat de test, `testsigning`, Secure Boot désactivé, correctif d'alignement
  hôte 16 Kio) à livrer sur le média FV_TOOLS ; repli 2D si le QEMU 3D est absent.
- **Interface** : choix du mode (2D / Vulkan / D3D11) par VM, avertissement « mode test » ; pas de bascule à chaud (au prochain démarrage).
- **Performances** : copie CPU + VNC à mesurer ; piste `IOSurface` (tableau ci-dessus) si insuffisant. Le correctif `qemu-fv-scanout.patch` n'a été
  construit et vérifié que dans `qemu-3d-next` (appliqué aussi à `build-qemu-3d.sh`, non reconstruit).
- **Non vérifié** : interaction souris/clavier dans la session 3D (`send-key meta_l` envoyé, menu Démarrer non vu : bureau en mode Cohérence/sans barre ?),
  fenêtre de l'app Ferrovisor elle-même (le protocole est le même VNC que le mode 2D, `FV.app` construite avec `FV_APP_OUT` mais non pilotée),
  arrêt ACPI de `win11-test` parfois > 60 s (`fvctl stop --force` nécessaire une fois).

## Intégration dans l'app

### QEMU 3D unique

- `scripts/build-qemu-3d-d3d.sh` est la **seule** référence (préfixe `~/.ferrovisor/qemu-3d-next`) ;
  `scripts/build-qemu-3d.sh` n'est plus qu'un alias. Tout est compilé depuis les sources : QEMU 11.1.4
  + commit Neptune, virglrenderer `macos-next` (Venus + Neptune) **+ `scripts/lib/virgl-venus-hvf.patch`**
  (correctifs Venus pour HVF : ring initialement inactif, fences non asynchrones), DXMT, et
  `scripts/lib/qemu-fv-scanout.patch` (scanout VNC).
- Le patch de scanout recopie désormais le blob toutes les 33 ms (`FV_REFRESH_MS`, comparaison
  `memcmp`, rien n'est envoyé si l'image est identique) : la copie faite au seul `SET_SCANOUT_BLOB`
  précédait la fin du rendu GPU. (Ce n'était **pas** la cause de la « barre des tâches absente » :
  voir « Barre des tâches absente » plus bas.)
- Le backend trouve le QEMU 3D seul : `~/.ferrovisor/qemu-3d-next/bin/qemu-system-aarch64-d3d`, puis
  `~/Library/Application Support/Ferrovisor/qemu-3d-next/…`, puis `Contents/Resources/qemu-3d/…` dans
  l'app. Plus de variable obligatoire : Neptune et Venus sont toujours activés, `hostmem` vaut la
  moitié de la RAM arrondie à la puissance de deux, entre 2 et 4 Gio (1 Gio ne suffit pas à 3840×2400 :
  `RESOURCE_MAP_BLOB` refusé, écran « Display output is not active »). Débogage seulement :
  `FV_QEMU_3D`, `FV_3D_HOSTMEM`, `FV_3D_NEPTUNE=0`. Message clair si le QEMU 3D est absent.
- Venus et D3D11 revalidés sur le QEMU unique (vk_probe : triangle Venus/Apple M5 OK ; d3d11_probe OK).

### Réglage et pilote dans l'app

- Réglages de la VM, section « Accélération 3D (expérimental) » : interrupteur (VM arrêtée), texte
  d'explication (pilote 3D + mode test de Windows, Secure Boot désactivé), état du pilote, boutons
  d'installation et de désinstallation (agent connecté). `fvctl gpu` reste.
- Installation (`fvctl agent <vm> gpu-driver install`, ou l'app après confirmation) : l'hôte envoie le
  paquet `viogpu3d-arm64` (embarqué dans `Contents/Resources/viogpu3d-arm64` par `build-app.sh`, ou
  `target/guest/viogpu3d-arm64`) par messages dédiés `GpuDriverFile` / `GpuDriver`, puis l'agent
  (service) vérifie les SHA-256, refuse si Secure Boot est actif, active `bcdedit testsigning`
  (seulement si l'utilisateur l'a accepté), ajoute le certificat à Root et TrustedPublisher, sauvegarde
  le service 2D, `pnputil /add-driver /install`, puis Windows redémarre.
- Désinstallation (`… uninstall`) : suppression du pilote du magasin, du certificat, restauration du
  service 2D, retrait du mode test si demandé. L'app enchaîne ensuite l'arrêt de Windows puis le
  retour à gpu virtio ; `set_display_gpu` refuse le retour au 2D tant que `gpu_driver_installed`
  (sinon erreur 43 / écran noir). Cycle complet validé sur win11-test : retour à « Red Hat VirtIO GPU
  DOD controller », puis réinstallation (3D controller, code 0).

### Résolution, Retina, Cohérence

- viogpu3d n'a pas d'escape `SET_CUSTOM_RESOLUTION` : la résolution suit l'EDID. Le chemin VNC
  `SetDesktopSize` (donc le redimensionnement de la fenêtre Écran et Retina) fonctionne : 1280×800,
  1920×1080, 2880×1800, 3840×2160 mesurés, Windows suit en 50 à 700 ms. Le repli de l'agent
  (`ChangeDisplaySettingsEx`, 23 modes) fonctionne aussi. Le scanout démarre à 1024×768 puis suit.
- L'escape `VioGpuEscape` de l'agent faisait 8 octets ; viogpu3d exige 108 octets
  (`STATUS_INVALID_BUFFER_SIZE`) : corrigé (diagnostic « pilote trop ancien » supprimé).
- Cohérence et mise à l'échelle (`scale`) en 3D : validées par `SetDesktopSize` (voir ci-dessous).

#### Résolution qui ne suivait pas la fenêtre (1440×900 figé) : cause et correctif

Constat sur win11-test (app ouverte) : Windows restait à 1440×900 alors que la fenêtre demandait
3024×1794 (Retina). Le chemin VNC `SetDesktopSize` n'était pas en cause : `egl-headless` annonce bien
ExtendedDesktopSize et, mesuré avec `vnc_resize`/`vnc_watch` (exemples `fv-display`) sur le QEMU 3D,
Windows suit en 1,5 à 3,5 s : 2760×1688, 3024×1794 (fenêtre), 3024×1964 (Cohérence), 3840×2160,
1920×1080. Au démarrage, l'app envoie la taille dès l'attache (QEMU publie l'EDID, Windows démarre
directement en 3024×1794 : 3840×2160 → 1024×768 à 11,5 s → 3024×1794 à 12,8 s, échelle 200 %, DPI 192).

Cause : `ResizePlanner` mémorise **par VM, en mémoire de l'app** le chemin qui a fonctionné. Une VM
d'abord utilisée en 2D laisse `agent` en mémoire (escape viogpudo) ; en 3D le planificateur
passait directement par l'agent, qui échoue forcément (viogpu3d n'a pas d'escape
`SET_CUSTOM_RESOLUTION` : 0xC0000206 ; `ChangeDisplaySettingsEx` ne connaît que les modes de
l'EDID, `DISP_CHANGE_BADMODE`/« mode non listé »). La taille était alors marquée refusée et jamais
redemandée tant que l'invité ne changeait pas de taille de lui-même. L'échelle 200 % tentée à 1440×900
n'était accordée qu'à 150 % (réappliquée ensuite par l'agent au changement de mode).

Correctif : mode **« virtio seul »** du planificateur (`virtioOnly`, déduit de `displayGpu3d` de la VM) :
mémoire « agent » ignorée, aucun repli par l'agent, attente de 8 s (au lieu de 3 s), et une taille sans
effet est **redemandée toutes les 10 s** au lieu d'être abandonnée. Tests unitaires ajoutés
(`ResizePlannerTests`). Mode 2D inchangé.

### Entrées et performances (win11-test, 1440×900, M5)

- Clic sur le bouton Démarrer par VNC : le menu s'ouvre ; Bloc-notes lancé par l'agent, nouvel onglet
  cliqué, « Bonjour Ferrovisor 3D » saisi par VNC et vérifié sur la capture (`fvctl screenshot`).
- `vnc_perf` (exemple de `fv-display`, pointeur en cercle) : ~33 images/s au plus, latence
  déplacement -> image 4 ms en moyenne (8 max) ; QEMU ~34 % CPU, 1,1 Gio RSS. Le goulot attendu est la
  copie CPU du blob (`memcpy` + `memcmp` à 33 ms) puis l'encodage VNC. **Piste** : partager la texture
  Metal par IOSurface avec la fenêtre Écran de l'app (zéro copie, 60 images/s), sans passer par VNC.

### Barre des tâches absente : masquage automatique laissé par la Cohérence

Diagnostic (VM win11-test en 3D, QEMU 3D inchangé) : une capture **faite dans Windows**
(`CopyFromScreen` lancé dans la session, composition de DWM) n'avait pas non plus la barre ; `Shell_TrayWnd`
était à `0,1792,3024,1888` (écran de 1794 px de haut) : la barre était en **masquage automatique**
(`SHAppBarMessage(ABM_GETSTATE) = 1`, `StuckRects3` octet 8 = 3), elle ne s'affiche qu'au survol du bord ou à l'ouverture du
menu Démarrer. Ce n'était donc ni des rectangles sales, ni un autre plan/blob (le scanout, MPO et
`OverlayTestMode` n'ont pas été touchés ; recopie toutes les 33 ms inchangée). Après `ABM_SETSTATE` = 0, la
barre est visible (`docs/phase-7a-3d-retina-barre.png`).

Origine : la Cohérence active le masquage automatique et l'Explorateur l'enregistre. Si la VM
s'arrête pendant la Cohérence (arrêt forcé, hôte perdu), la restauration « état laissé par une session
précédente » s'exécute au lancement de l'assistant, parfois **avant** que l'Explorateur ait créé la barre :
`ABM_SETSTATE` est sans effet, l'état reste « masquage automatique » (reproduit : Cohérence, arrêt forcé,
redémarrage → état 1). La Cohérence suivante enregistrait ensuite cet état pollué comme « état d'avant ».
Correctif (`guest/fv-agent/src/coherence.rs`, `restore_taskbar_state`) : attendre `Shell_TrayWnd` (30 s au
plus), poser l'état puis le vérifier par `ABM_GETSTATE`, réessayer. Vérifié : restauration avec le nouvel
agent (barre visible). Le chemin « attente de la barre » n'a pas été observé en conditions réelles
(l'Explorateur était déjà là). Une VM déjà polluée doit être corrigée une fois (Paramètres > Personnalisation >
Barre des tâches > Comportements > masquer automatiquement, décoché).

Piège de test : l'app ouverte **rétrograde** l'agent invité à son agent embarqué à chaque connexion
(empreinte différente) ; pour essayer un nouvel agent il faut reconstruire l'app ou agir juste après `agent update`.
Un démarrage après deux arrêts forcés a aussi laissé « Display output is not active » pendant 6 min
(invité sans scanout, agent absent) ; un nouvel arrêt forcé puis démarrage a résolu.

### Risques connus

- Un seul plantage `Assertion failed: (isv), hvf_handle_exception` observé au tout premier démarrage
  avec hostmem=1G (non reproduit ensuite avec 2G/4G).
- Une ancienne app (agent embarqué plus vieux) peut remplacer l'agent par une version sans
  `GpuDriver` : relancer l'app construite.
- Secure Boot actif : l'installation est refusée (message explicite).

### Points à valider dans l'app

1. Réglages > Accélération 3D : l'interrupteur est grisé VM démarrée ; message si QEMU 3D absent.
2. Installer le pilote : dialogue de confirmation (mode test), progression, redémarrage, bureau 3D
   avec filigrane « Mode test ».
3. Fenêtre Écran en 3D : redimensionnement, Retina, clavier/souris, barre des tâches visible sans
   ouvrir le menu Démarrer, fluidité.
4. Cohérence et échelle en 3D : SetDesktopSize 3024×1964 validé hors app ; à confirmer dans l'app (échelle 200 %, plein écran).
5. Désactivation : l'app désinstalle le pilote, arrête Windows, repasse en 2D ; le démarrage suivant
   affiche le bureau 2D sans erreur 43.
6. Vulkan/D3D11 depuis l'app (`C:\fvprobe\vk_probe.exe`, `d3d11_probe.exe` sur win11-test).

### Vérifications de l'intégration

`swift test --package-path app` passe tel quel avec Xcode 27.2 (sans `-plugin-path` : le
swift-testing de la chaîne Xcode est trouvé seul ; l'ancien chemin des Command Line Tools n'est plus
nécessaire). `cargo clippy --workspace --all-targets -D warnings`, clippy de `fv-agent` pour
`aarch64-pc-windows-gnullvm`, `cargo test --workspace --exclude fv-display`, `build-guest.sh` et
`build-app.sh` (dossier temporaire) passent.
