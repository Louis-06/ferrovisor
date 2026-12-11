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
