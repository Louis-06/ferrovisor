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
