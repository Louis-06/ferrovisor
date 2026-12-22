# Étape 19j : PowerShell et sondes C portés en Rust

Rien n'est commité. Essais faits avec `FV_HOME="$HOME/Library/Application Support/Ferrovisor-tests"`, un `fv-vmm` signé
dans `target/signed` (`FV_VMM`), sur le clone `t19j-win` de `base-sb` (converti au moteur natif, `fvctl gpu t19j-win virgl
--auto-driver`, puis `gpu-driver install --testsigning --remove-ci-policy --reboot`, comme en 20b). Rien n'a été téléchargé
hors crates.io (`ash` est la seule nouvelle crate). La VM de test est supprimée.

## 1. Les deux scripts PowerShell

Ils servent encore : `scripts/build-viogpu3d.sh` les envoyait dans l'invité pour **fabriquer** le paquet du pilote 3D
(`target/guest/viogpu3d-arm64`). Ils ne servent pas à l'installation, qui est faite par `gpu-driver install` ; ce n'étaient
donc pas des scripts morts, ils sont portés (et les deux `.ps1` sont supprimés).

| Ancien | Nouveau |
|---|---|
| `guest-patch-viogpu3d-hostpage.ps1` (correctif page hôte de 16 Kio) | `guest/fv-3d-tools/src/hostpage.rs` : logique pure, **testée sur le Mac** (6 tests) |
| `guest-build-viogpu3d.ps1` (certificat de test, config, git, correctif, `build.ps1`) | `fv_build_viogpu3d.exe` (`guest/fv-3d-tools/src/bin/fv_build_viogpu3d.rs`) |

Le correctif garde les mêmes trois remplacements dans `viogpu_adapter.cpp` et le même dans `viogpu_allocation.cpp`, le même
marqueur `FV_HOSTPAGE` (déjà corrigé : on ne touche à rien), les mêmes erreurs (`old1`, `old2`, `old3`, `oldb`) et les fins de
ligne (CRLF ou LF) du fichier.

`fv_build_viogpu3d.exe` fait en Rust : l'architecture (`FV_ARCH`, `arm64` par défaut), `C:\fvbuild`, `config.psd1`, le chemin des
outils, `git config`, le correctif, le journal `build-<arch>.log` (sortie standard et d'erreur mélangées, comme `Tee-Object`),
la ligne finale `EXIT=<code>`. **Ce qui reste un appel d'outil Microsoft** : la création du certificat de test autosigné
(`New-SelfSignedCertificate`, `Export-PfxCertificate`, par `powershell.exe`, certificat toujours généré dans l'invité, jamais
celui d'un dépôt tiers) et la recette `build.ps1` du dépôt `utmapp/build-viogpu3d` (MSVC, WDK, signtool) : c'est de
l'outillage de construction tiers, pas de la logique à nous.

Différences voulues : (1) en cas d'échec du correctif, l'outil affiche l'erreur et `EXIT=1` (l'ancien script poursuivait la
construction avec des sources non corrigées) ; (2) les accents ajoutés dans les commentaires C++ sont en UTF-8 correct (le
`.ps1`, sans BOM, donnait « hÃ´te » sous PowerShell 5) ; (3) le code ne passe plus par un `.ps1` donc plus de politique
d'exécution PowerShell à contourner pour le correctif.

`scripts/build-viogpu3d.sh` envoie maintenant `target/guest/3d/fv_build_viogpu3d.exe` (produit par `cargo xtask guest-win`) et
le lance à la place des deux scripts. Le reste du script (installation de Visual Studio, WDK, Git, Python, clonage des sources,
rapatriement) est inchangé : c'est de l'orchestration d'outils officiels, et il n'a pas été rejoué (ce serait des
téléchargements Microsoft et GitHub de plusieurs Gio).

## 2. Les sondes 3D

Inventaire des sondes en C et sort de chacune :

| Sonde C | Rôle | Maintenant |
|---|---|---|
| `guest/3d-probes/d3d11_probe.c` | D3D11 matériel/WARP, rouge, relecture du pixel | **`d3d11_probe.exe` (Rust, crate `windows`)** |
| `guest/3d-probes/d3d11_mapstress.c` | écriture SIMD dans une texture mappée | **`d3d11_mapstress.exe` (Rust, `asm!` AArch64)** |
| `guest/3d-probes/vk_probe.c` + `tri_vert.h`, `tri_frag.h` | ICD Vulkan, triangle hors écran | **`vk_probe.exe` (Rust, crate `ash` par l'interface ICD)** ; shaders dans `shaders.rs` |
| `scripts/lib/dxmt-smoke.c` | `dlopen` de DXMT, D3D11/D3D12 sur Metal (Mac) | **`dxmt_smoke` (Rust, `libc`)** |
| `dl.c` écrit à la volée par `verify-3d-stack.sh` | `dlopen` de virglrenderer | **`dlopen_probe` (Rust)** |
| `scripts/lib/virgl-neptune-probe.c` | initialise virglrenderer + Neptune (capset 7) | **reste en C** (voir § 4) |

Aucune sonde Vulkan n'existe pour Linux (`vk_probe` charge une DLL Windows) : il n'y avait donc rien à porter avec `ash` côté
Linux et l'essai « clone `t19j-kali` + `fvctl gpu … virgl` » n'a pas lieu d'être.

Nouvelles crates : `guest/fv-3d-tools` (sondes Windows, outil de construction, correctif ; sans dépendance hors Windows) et
`tools/fv-3d-hostprobes` (sondes du Mac). Sur un autre système que celui visé, chaque programme affiche une phrase et sort avec
le code 1 (comme `fv-agent` hors Windows).

`cargo xtask guest-win` construit maintenant aussi `fv-3d-tools` (même éditeur de liens llvm-mingw que l'agent), vérifie les DLL
importées (les sondes Direct3D ont le droit d'ajouter `d3d11.dll` et `dxgi.dll`, rien d'autre) et publie dans
`target/guest/3d/` : `d3d11_probe.exe`, `d3d11_mapstress.exe`, `vk_probe.exe`, `fv_build_viogpu3d.exe`. `scripts/build-3d-probes.sh`
(et son besoin des en-têtes Vulkan de Homebrew) est supprimé. `scripts/lib/verify-3d-stack.sh` construit `fv-3d-hostprobes` avec
cargo au lieu d'appeler `cc` pour les essais [3] et [4].

## 3. Résultats des essais réels (Windows 11 ARM, pilote viogpu3d en mode test)

Les anciennes sondes C ont été recompilées depuis l'historique avec llvm-mingw et lancées dans la même VM, avec la même
commande, sortie dirigée dans un fichier puis comparée par `fc` (sortie standard et d'erreur mélangées).

| Essai | Ancienne (C) | Nouvelle (Rust) |
|---|---|---|
| `d3d11_probe.exe` (matériel) | `D3D11CreateDevice` = 0x00000000, niveau 0xb000, adaptateur « Red Hat VirtIO GPU 3D controller », pixel (0,0) = 255 0 0 255 -> OK, code 0 | **identique octet pour octet** (`fc` : aucune différence), code 0 |
| `d3d11_probe.exe warp` | WARP, « Microsoft Basic Render Driver », pixel OK | identique, code 0 |
| `vk_probe.exe <vulkan_virtio.dll>` | instance 0, 1 GPU « Virtio-GPU Venus », périphérique 0, triangle : centre (0,255,0,255), coin (0,0,0,255), 1352 verts, 2744 noirs, OK | **identique octet pour octet**, code 0 |
| `d3d11_mapstress.exe 5` | (pas de version C recompilée) | `D3D11CreateDevice` = 0, `Map` = 0, RowPitch 4096, 5 s de boucle SIMD sans arrêt de la VM, code 0 |
| `dxmt_smoke` (Mac, DXMT du préfixe 3D en lecture seule) | sortie C | identique sauf deux adresses mémoire ; code 0 |
| `dlopen_probe` | `dl.c` | « dlopen OK, virgl_renderer_init : présent », code 0 |
| `scripts/lib/verify-3d-stack.sh` sur le préfixe 3D | | `VERIFICATIONS OK` (l'essai [5], sonde C de Neptune, est sauté faute de `virglrenderer.h`, comme avant) |

Outil de construction, dans la VM de test avec un faux arbre de sources (faux `build.ps1` qui affiche ses arguments, faux
`git.exe`, car la vraie construction n'a pas été rejouée) :

| Essai | Résultat |
|---|---|
| Correctif Rust contre l'ancien `.ps1`, sur des sources factices fabriquées à partir des extraits du `.ps1` : adaptateur CRLF + allocation LF, puis adaptateur LF + allocation CRLF | **octets identiques** pour les deux fichiers, aux accents des commentaires près (mojibake de l'ancien script, voir § 1) |
| Même sources corrigées deux fois | la seconde fois : rien changé (marqueur) |
| `build.ps1` appelé avec `-Target all -Arch arm64 -Sign test -CertFile C:\fvbuild\fv-test-signing.pfx`, dossier `C:\fvsrc\build-viogpu3d`, mot de passe de test transmis par l'environnement, erreur de la recette (stderr) reprise dans la sortie et le journal | oui ; `EXIT=3` renvoyé quand la recette sort en 3 |
| Certificat absent | recréé (`.pfx` + `.cer`), magasin de certificats de la VM laissé propre (0 certificat restant) |
| Fichier source manquant | `ERREUR : correctif page hôte : … introuvable`, `EXIT=1` (la boucle d'attente de `build-viogpu3d.sh` se termine) |

## 4. Ce qui reste hors Rust, et pourquoi

- `scripts/lib/virgl-neptune-probe.c` (38 lignes) : elle s'appuie sur `virglrenderer.h` du dépôt tiers (drapeaux
  `VIRGL_RENDERER_NEPTUNE`, structure de rappels). Cet en-tête n'est pas disponible ici et je ne peux pas deviner ses valeurs
  sans risquer une sonde fausse ; le script la saute déjà quand l'en-tête manque. À porter quand on aura l'en-tête de la pile
  3D sous la main (dlopen + structure `repr(C)`).
- Dans l'invité : `powershell.exe` pour le certificat de test, la recette `build.ps1` (MSVC, WDK), `winget`, Git, Python et
  Visual Studio (installation faite par `build-viogpu3d.sh`) restent des outils Microsoft ou tiers.
- `scripts/build-viogpu3d.sh` lui-même reste un script shell d'orchestration.

## 5. Décision pour l'utilisateur (privilèges SYSTEM)

Aucune pièce nouvelle ne tourne avec les privilèges SYSTEM : l'agent Windows n'est pas modifié (même empreinte), aucune
commande ni message de protocole ajouté. `fv_build_viogpu3d.exe` est un programme ordinaire lancé à la demande, une fois, par
`fvctl agent … exec` (qui s'exécute déjà en LocalSystem), et qui n'est ni installé ni enregistré comme service. Il tourne donc
avec les droits de ce `exec` déjà existant et ne crée aucun nouveau point d'entrée. Les sondes tournent dans la session où on
les lance.

## 6. Contrôles

`cargo fmt --all --check`, `cargo clippy` de l'espace de travail (hors `fv-display`), de `fv-agent-linux` pour la cible musl et
de `fv-3d-tools` pour `aarch64-pc-windows-gnullvm`, `FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display`,
`cargo xtask guest-win`, `cargo xtask verify` : tous passent (nouveaux tests : 6 pour le correctif, 1 pour la vérification des
DLL de `xtask`).
