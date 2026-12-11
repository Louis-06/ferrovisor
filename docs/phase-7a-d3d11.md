# Phase 7a (suite) — Pile hôte Direct3D 11 : Neptune + DXMT sur Metal

Complète `docs/phase-7a.md` (qui n'est pas modifié). Le § 1 de ce document y notait que le D3D11 hôte
(Neptune → DXMT → Metal) n'était pas constructible faute de compilateur Metal. Xcode 27.2 et le Metal
Toolchain sont maintenant installés : la pile hôte est construite **depuis les sources** et vérifiée **sans VM**.

Côté hôte uniquement. Rien n'a été touché : VM `win11` / `win11-test`, `build/Ferrovisor.app`, QEMU Homebrew,
`~/.ferrovisor/qemu-3d` (le script refuse même de l'utiliser comme préfixe).

## 1. Ce qui est construit

Script : `scripts/build-qemu-3d-d3d.sh` (reproductible, étapes `deps llvm gn angle epoxy dxmt virgl qemu launcher verify`).
Préfixe : `~/.ferrovisor/qemu-3d-next` (429 Mo) ; sources et compilation : `~/Library/Caches/Ferrovisor/3d-next` (5 Go,
dont LLVM 193 Mo installé et ANGLE 611 Mo). Variables : `FV_3D_WORK`, `FV_3D_PREFIX`, `FV_DXMT_D3D12` (voir § 5).

| Composant | Source (révision figée) | Remarque |
| --- | --- | --- |
| LLVM 15.0.7 (bibliothèques arm64 seulement) | `llvm/llvm-project`, tag `llvmorg-15.0.7` | DXMT exige LLVM 15 exact ; options de `docs/DEVELOPMENT.md` de DXMT + `-DCMAKE_POLICY_VERSION_MINIMUM=3.5` (CMake 4) ; compile sans patch avec Apple clang 21 |
| DXMT natif `libdxmt-native.dylib` | `utmapp/dxmt` `1fe2e752` (main, 2026-11-10) + sous-module `misyltoad/mingw-directx-headers` `9df86f23` | `meson` natif, `xcrun metal`/`metallib` pour les shaders AIR ; `directx-native` (wrap meson, osy) téléchargé par git |
| virglrenderer Venus + Neptune | `utmapp/virglrenderer` branche `macos-next` `dd0652b` | Port macOS officiel de Neptune : worker lancé par `posix_spawn`, backend D3D chargé par `dlopen`. **Remplace** « amont + correctif milesbuckton » de `build-qemu-3d.sh`. Options meson : `-Dplatforms=egl -Dvenus=true -Dneptune=true` |
| QEMU 11.1.4 | archive qemu.org + commit QEMU `ea5c43aba7` de la référence milesbuckton (extrait, déjà lu pour `build-qemu-3d.sh`) | Seul correctif repris de la référence : propriété `neptune` de `virtio-gpu-gl`, GL ANGLE dans cocoa, `blob-alignment`, correctifs HVF. Aucun correctif virglrenderer de la référence n'est repris (voir § 6) |
| ANGLE (Metal) + libepoxy | idem `build-qemu-3d.sh` (`scripts/lib/angle-stage.py`) | reconstruits dans le nouveau préfixe, pour qu'il soit autonome |

Choix de provenance : la branche `utm-edition-neptune` de QEMU citée par le blog UTM n'existe toujours pas dans `utmapp/qemu` ;
le blog (Linux/DXVK) ne parle pas de macOS ni de DXMT. La voie macOS est dans le code : `virglrenderer/src/neptune/npt_library.c`
(`dlopen("libdxmt-native.dylib")` sur arm64, symboles `dxmt_*` et contrôle de version d'ABI) et `server/render_worker.c`
(`NPT_BACKEND`). Aucun binaire précompilé n'est utilisé (outils : Homebrew core, Xcode).

Fichiers ajoutés : `scripts/build-qemu-3d-d3d.sh`, `scripts/lib/verify-3d-next.sh` (étape `verify`),
`scripts/lib/dxmt-smoke.c`, `scripts/lib/virgl-neptune-probe.c`. `scripts/build-qemu-3d.sh` n'est pas modifié.

## 2. Vérifications faites (sans VM) — toutes OK

`scripts/lib/verify-3d-next.sh ~/.ferrovisor/qemu-3d-next ~/Library/Caches/Ferrovisor/3d-next` :

1. `otool -L` : QEMU, `libdxmt-native`, `libvirglrenderer`, `libepoxy`, `libEGL`, `libGLESv2`, `virgl_render_server` ; aucune
   dépendance cassée, aucune vers le dépôt de travail ni vers `~/.ferrovisor/qemu-3d`. `libdxmt-native` ne dépend que de
   frameworks système (Metal, MetalFX, CoreGraphics, AppKit…) ; LLVM y est lié statiquement.
2. Shaders Metal de DXMT : 7 `.air` produits par `xcrun metal` (`air_msad`, `air_tessellation`, `air_samplepos`, shaders
   internes de DXMT), assemblés par `metallib` et incorporés (xxd) au dylib.
3. `dxmt-smoke` : `dlopen` comme virglrenderer, `dxmt_native_abi_version` = 1, `D3D11CreateDevice` sur le GPU Metal réel →
   `S_OK`, **feature level 11_1**, contexte immédiat créé. Symboles : D3D11, DXGI, D3D10Core, `dxmt_event_*` présents ;
   **`D3D12CreateDevice` absent**.
4. QEMU : `-device virtio-gpu-gl-pci,help` expose `blob`, `hostmem`, `venus`, `neptune`.
5. QEMU démarre (`-machine virt -accel tcg -S -display egl-headless`, sans disque) avec
   `-device virtio-gpu-gl-pci,blob=true,hostmem=1G,venus=true,neptune=true` ; le périphérique `1af4:1050` est présent
   (`egl-headless` fonctionne sous macOS et n'ouvre pas de fenêtre ; `-display none` est refusé : GL requis).
6. `virgl-neptune-probe` (utilise `libvirglrenderer` comme QEMU) : `virgl_renderer_init(NEPTUNE|RENDER_SERVER)` OK, capset 7
   (taille 60, wire v2, `caps_flags=0xb6` = bits DXMT : TBDR, MSAA, buffers par défaut mappables, cache de shaders, buffers
   externes D3D11 ; ni D3D12 ni DXIL), **contexte Neptune créé** : le worker charge `libdxmt-native` pour D3D11 et DXGI,
   contrôle l'ABI (« directx-native ABI 1 ») et journalise « Neptune renderer initialized ».

Non vérifié sans VM : rendu réel d'une application D3D11 (il faut `neptune_umd.dll` dans l'invité), affichage du scanout,
performances, stabilité.

## 3. Options QEMU à utiliser

Toujours passer par le lanceur `~/.ferrovisor/qemu-3d-next/bin/qemu-system-aarch64-d3d` (même ligne de commande que
`qemu-system-aarch64`). Il exporte, avant d'exécuter le vrai QEMU :

```
NPT_BACKEND=dxmt                                   # tranche arm64 du serveur de rendu + bits de capset DXMT
NPT_D3D11_LIBRARY_PATH=$P/lib/libdxmt-native.dylib # sans cela virglrenderer fait dlopen("libdxmt-native.dylib") par nom
NPT_DXGI_LIBRARY_PATH=$P/lib/libdxmt-native.dylib  #   et ne le trouve pas (pas de rpath pour un dlopen par nom)
NPT_D3D12_LIBRARY_PATH=$P/lib/libdxmt-native.dylib # absent de DXMT : D3D12 désactivé proprement (§ 5)
RENDER_SERVER_EXEC_PATH=$P/libexec/virgl_render_server
```

Périphérique (Neptune exige blob et hostmem, sinon QEMU refuse de démarrer) :

```
-accel hvf -machine virt,... -display cocoa,gl=es \
-device virtio-gpu-gl-pci,blob=true,hostmem=4G,venus=true,neptune=true,xres=1920,yres=1080
```

- `hostmem` : fenêtre de mémoire partagée hôte/invité (BAR4) ; 1G suffit pour démarrer, 4G est plus réaliste pour des jeux.
- `venus=true` est optionnel ; sans lui il ne reste que D3D11 (Neptune). `neptune=true` seul est valable.
- Le scanout GL impose `-display cocoa,gl=es` (VNC incompatible, voir `docs/phase-7a.md` § 4).
- Débogage : `VIRGL_LOG_LEVEL=debug` (+ `VIRGL_LOG_FILE=…`), `DXMT_LOG_LEVEL=info|debug`, `MTL_DEBUG_LAYER=1`,
  `DXMT_SHADER_CACHE=0`, `NPT_WA_FLAGS` (voir `npt_library.c`). Le journal Neptune affiche « created Neptune context ».

## 4. L'essayer ensuite avec win11-test et viogpu3d

À faire par l'agent/personne qui possède `win11-test` (rien n'a été fait ici) :

1. Copier la ligne de commande QEMU actuelle de `win11-test` (mode virgl, `display.gpu = "virgl"`), remplacer le binaire par
   `qemu-system-aarch64-d3d`, et remplacer/ajouter `neptune=true,blob=true,hostmem=…` sur le `virtio-gpu-gl-pci`.
   Ne pas lancer deux QEMU avec la même VM ; `~/.ferrovisor/qemu-3d` reste l'ancien préfixe (Venus seul).
2. Invité : `viogpu3d.sys` (KMD) doit exposer le capset 7 ; le Gestionnaire de périphériques/`dxdiag` doit montrer le GPU
   WDDM. `neptune_umd.dll` est le UMD D3D11/DXGI (`utmapp/mesa@neptune`, `src/virtio/neptune/triton`), enregistré par l'INF du
   pilote (`build-viogpu3d`). Secure Boot désactivé + `testsigning` (voir `docs/phase-7a.md` § 5).
3. Tests, dans l'ordre : `dxdiag` (D3D11 activé, niveau 11_1 attendu) ; une application D3D11 minimale (`guest/3d-probes`
   en cours chez l'autre agent) ; puis un jeu D3D11. Côté hôte, surveiller `VIRGL_LOG_LEVEL=debug` : un échec de capset,
   de contexte ou de shader apparaît dans le journal du serveur de rendu (`npt:` et `dxmt`).
4. Cas d'échec utiles à distinguer : capset 7 absent côté invité (QEMU sans `neptune=true` ou sans blob/hostmem) ;
   contexte Neptune refusé (DXMT introuvable : variables `NPT_*_LIBRARY_PATH` manquantes → ne pas lancer `qemu-system-aarch64` nu) ;
   « ABI mismatch » (DXMT et virglrenderer reconstruits à des révisions incompatibles : rebuild des deux).

## 5. Limites

- **D3D12** : absent côté hôte. `DXMT` contient un D3D12 expérimental (`-Denable_d3d12=true`, `FV_DXMT_D3D12=1`) mais il
  **ne compile pas** à la révision figée (en-têtes `ID3D12Fence1`, `kWKPDID_D3DDebugObjectNameW`, classes abstraites
  `ID3D12*` non implémentées, `ReleaseSemaphore`) : WIP amont, non pris. Le capset annonce donc « pas de D3D12 » et les jeux
  D3D12 échouent. D3D9 (via `D3D9On12`) est donc aussi inutilisable.
- **D3D10** : `D3D10CoreCreateDevice` est dans le dylib (DXMT émule D3D10 par D3D11), mais Neptune n'a pas de chemin UMD D3D10
  (le UMD est D3D11/DXGI). Les applications D3D10 passent par `d3d10core` Windows → D3D11 de l'invité seulement si le
  runtime Windows le permet : à tester, non garanti.
- **Jeux x64 émulés** (Windows ARM, Prism) : un processus x64/ARM64EC charge le UMD x64 du pilote ; le paquet doit donc
  fournir un UMD **ARM64X** (`build-viogpu3d -Arch arm64x`) pour que `neptune_umd.dll` serve à la fois les applications
  ARM64 et x64 émulées. Un UMD ARM64 seul ne servirait que les applications natives ARM64. Non vérifié ici (côté invité).
- **Capacités DXMT** : pas de `EXTENDED_RESOURCE_SHARING` (textures partagées NT-handle refusées), pas de DXIL (SM5 DXBC
  uniquement) ; pas de D3D11 Video, nvapi/nvngx désactivés. Certaines fonctionnalités avancées de D3D11 (geometry/tessellation
  sont gérées par DXMT, mais surtout les très gros jeux) peuvent échouer.
- **Venus/OpenGL** : cette pile ne contient pas les correctifs virglrenderer de la référence milesbuckton pour Venus sous HVF
  (bit IDLE initial de `vkr_ring`, repli en polling quand ANGLE n'a pas de thread de sync, retrait de l'info mémoire externe
  pour MoltenVK) : vérifié absent dans `macos-next`. `~/.ferrovisor/qemu-3d` les a ; **utiliser l'ancien préfixe pour Venus**
  et `qemu-3d-next` pour D3D11. Non testé : Venus dans `qemu-3d-next` (le code est compilé, `venus=true` accepté).
- Shaders internes d'ANGLE toujours compilés à l'exécution (comme `qemu-3d`) : avec Xcode on pourrait les précompiler ;
  non fait (hors sujet D3D11).
- `Failed to open D3DKMT adapter` / `… not implemented` dans les journaux de DXMT : bénin (couches Wine absentes en natif).
- Reconstruction complète : environ une heure sur M5 (LLVM 15 ≈ 20 min, ANGLE ≈ 20 min, DXMT/virgl/QEMU quelques minutes
  chacun) ; chaque étape se relance seule (`scripts/build-qemu-3d-d3d.sh dxmt virgl launcher verify`).
