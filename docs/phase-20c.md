# Étape 20c : 3D Linux par virgl (OpenGL) en plus de Venus (Vulkan)

Reprise de l'essai 16g. Tous les essais ont été faits avec `FV_HOME="$HOME/Library/Application Support/Ferrovisor-tests"`,
un `fv-vmm` signé dans `target/signed` (`FV_VMM`), sur des clones arrêtés de `bureau-kali` et `bureau-ubuntu`
(`t20c-kali`, `t20c-ubuntu`), supprimés à la fin. Rien n'a été commité ni poussé. La pile 3D installée
(`~/.ferrovisor/3d`) n'a été que lue : aucune reconstruction, aucun téléchargement.

## 1. Ce qui marche (mesuré)

> Depuis l'étape 28n, `vrend` ne tourne plus dans `fv-vmm` mais dans son propre processus, confiné : voir `phase-28.md`, § 28n.
> Le § 4 décrit la situation d'origine.

Le bureau Linux est accéléré par **virgl** : le moteur `vrend` de `libvirglrenderer` est maintenant intégré à `fv-vmm`
(capsets 1 et 2, contextes 3D, ressources, `SUBMIT_3D`, transferts, supports, clôtures, scanout d'une ressource 3D vers
l'écran de Ferrovisor). Venus (capset 4, Vulkan) fonctionne à côté.

| VM | `glxinfo -B` | Vulkan | Bureau (`fvctl screenshot`) |
|---|---|---|---|
| Kali (Xfce, X11, noyau 7.2.15) | `virgl (Apple M5)`, **Accelerated: yes**, OpenGL 4.1 cœur/compatibilité, GLES 3.0, GLSL 4.10 | `Virtio-GPU Venus (Apple M5)` (Venus 1.4.343) à côté de llvmpipe | correct |
| Ubuntu 26.04 (GNOME 50, Wayland, noyau 7.0.0-48, Secure Boot) | `eglinfo` (GBM et Wayland) et `glxinfo -B` (XWayland) : `virgl (Apple M5)`, **Accelerated: yes** | indisponible : ce noyau n'a pas `blob_alignment` (Venus exige 7.2) | correct |

- 6 démarrages d'Ubuntu de suite (5 redémarrages par `systemctl reboot` via l'agent) : virgl accéléré à chaque fois,
  capture correcte, arrêt propre par l'agent en 4 s, aucun processus de l'hôte laissé (`fv-vmm`, `virgl_render_server`,
  `fv-netd`, `fv-smbd`, `swtpm`).
- Mesures `glmark2` (hors écran, 1280x720) :

| Banc | virgl | llvmpipe (logiciel) |
|---|---|---|
| Kali, jeu léger (build, texture, shading, bump, effect2d) | **4375** | 1524 |
| Kali, jeu lourd (jellyfish, terrain, shadow, refract, conditionals, desktop) | **2107** | 318 |
| dont terrain (shader lourd) | 418 images/s | 15 images/s |
| `glxgears` | 4984 images/s | 3473 images/s |
| Ubuntu, virgl seul (build 4488, jellyfish 2672, terrain 443) | score 2533 | non mesuré |

  Soit environ 6,6 fois plus vite que llvmpipe en moyenne (28 fois sur le terrain), avec environ 31 % d'un cœur côté hôte.
- Venus (`vkb`, banc Vulkan maison dans l'invité) : calcul 1360 à 1390 GFLOP/s, graphique 580 à 600 images/s 1920x1080
  (283 images/s à l'étape 16g : le gain vient de l'interrogation des clôtures, § 2).

## 2. Conception

- **Moteur GL hôte : CGL.** La pile installée contient `libvirglrenderer.1`, `libepoxy` et `libdxmt-native` ; MoltenVK et
  ANGLE n'y sont pas (ANGLE n'existe que sous `~/.ferrovisor/qemu-3d*`, MoltenVK que dans Homebrew). Une sonde C a montré que
  `virgl_renderer_init` réussit avec des contextes **CGL** (OpenGL 4.1 cœur d'Apple, sur Metal) : c'est le choix retenu, sans
  ANGLE, donc sans nouvelle dépendance. L'invité voit OpenGL 4.1 et GLES 3.0 (mieux que le plafond GLES 3.0 supposé en 16g).
  `crates/fv-vmm/src/glctx.rs` charge `OpenGL.framework` par `dlopen` (rien n'est lié) et fournit les rappels
  `create_gl_context`, `destroy_gl_context` et `make_current` ; au-delà de 4.1 il refuse, et `vrend` se replie.
- **Fil unique.** Comme pour Venus, un seul fil `virtio-gpu3d` possède l'état 2D, la table des ressources et tous les appels de
  bibliothèque. La logique pure (décodage des commandes, bornes, table des ressources, journal) est dans
  `crates/fv-vmm/src/dev/virtio_gpu_gl.rs`, testée sans GPU.
- **Clôtures.** `vrend` utilise des clôtures **globales** (32 bits, retirées dans l'ordre), Venus des clôtures par contexte
  et par anneau. Les deux coexistent ; une clôture globale est codée `ctx 0`, anneau `u32::MAX`.
- **Scanout.** Une ressource `vrend` n'est pas partageable avec l'écran : le fil lit la texture par
  `virgl_renderer_transfer_read_iov`, la convertit en BGRX et la pousse dans l'image commune (affichage et VNC), au plus une
  fois par 16 ms et seulement si la ressource a changé. L'orientation est correcte sans retournement.
- **Défaut trouvé : 3,13 ms constantes par image.** La période d'interrogation des clôtures (2 ms) plafonnait chaque
  rendu à 320 images/s (glmark2 317, contre 1524 en logiciel). Interrogation adaptative : 100 µs tant que la dernière
  clôture a moins de 20 ms, puis 2 ms (pas d'attente active sur un travail long). glmark2 passe à environ 4400 ;
  `FV_VMM_3D_FENCE_POLL_US` impose une période fixe. Cela touche aussi Windows (même chemin) : voir § 6.
- **Mode.** Le moteur GL (`--gl-engine`) est réservé aux VM Linux dont le GPU est `virgl` ; Windows garde `NO_VIRGL`
  (capsets 4 et 7 seulement), comme avant.
- **Réglage.** `fvctl gpu VM virgl` active tout (virgl et Venus), `fvctl gpu VM virtio` le coupe ; l'app a une section
  « Accélération 3D (expérimental) » pour les VM Linux (interrupteur VM arrêtée, texte honnête : expérimental, aucun pilote à
  installer, pas d'instantané avec la mémoire, désactivé par défaut). Secure Boot n'est plus refusé pour Linux (seul Windows
  l'exigeait à cause du mode test de Windows). `FV_EXPERIMENTAL_LINUX_3D` reste accepté.

## 3. Blocage intermittent de Venus (§ 16g)

Journal de commandes en mémoire (borné) : `FV_VMM_3D_CMDLOG=N` (N entrées, 4096 si non numérique, 1 048 576 au plus) ;
`FV_VMM_3D_CMDLOG_FILE=chemin` écrit tout l'anneau dans un fichier (le journal de la VM est tronqué à 8 Mio) ; sinon les
`FV_VMM_3D_CMDLOG_DUMP=N` dernières lignes (300) vont sur la sortie d'erreur. Il est vidé à la première clôture en attente
depuis plus de 3 s, à la libération du moteur et maintenant à l'arrêt du processus (`shutdown_worker`). Le mode
`FV_VMM_3D_THREAD_SYNC=1` de virglrenderer reste disponible.

**Résultat : le blocage ne s'est pas reproduit.** Trois exécutions consécutives de `vkb venus 330` (330 s de calcul puis
330 s de graphique, 11 min chacune, 33 min en tout, VM Kali en virgl + Venus) : toutes terminées (code 0), 13 000 soumissions
de calcul et environ 197 000 images chacune, 1360 à 1365 GFLOP/s et 594 à 597 images/s, maximum 5,9 à 9,3 ms par image,
**aucune clôture en attente depuis plus de 3 s**, aucun message du noyau. Une 4e exécution à 600 s s'est arrêtée sur le
délai prévu (700 s pour 1200 s de travail) : ce n'était pas un blocage, vérifié ensuite. En cherchant, deux fausses alertes :
(1) un banc de 60 s dure 120 s (calcul puis graphique), et son journal ne s'écrit qu'à la fin ; (2) les premiers journaux de
commandes sortaient tronqués à l'arrêt, d'où l'ajout de `shutdown_worker` (le journal est maintenant écrit à l'arrêt de
`fv-vmm`, vérifié : 74 Mio pour ce banc).

Cause probable de l'ancien blocage : la **latence de retrait des clôtures**. L'ancien comportement (une image toutes les
3,13 ms exactement) montre que le fil attendait la période de 2 ms ; un invité qui enchaîne des milliers d'attentes
courtes (`vkWaitForFences`) était à la merci de ce retard. L'interrogation adaptative l'a supprimé (0,2 ms mesurées dans le
journal) et 33 min de charge ne montrent plus rien. Je ne peux pas prouver que c'était la cause du blocage de 16g (jamais
observé de nouveau) : si cela revient, activer `FV_VMM_3D_CMDLOG=1000000 FV_VMM_3D_CMDLOG_FILE=/chemin/anneau.txt`, puis
arrêter la VM ; le journal dira si la dernière clôture a été créée (`fence+`) sans être retirée (`retire`), c'est-à-dire
côté bibliothèque ou serveur de rendu, ou si elle l'a été (côté invité ou interruption). `FV_VMM_3D_THREAD_SYNC=1` n'a pas
changé les mesures.

## 4. Sécurité

Surface d'attaque ajoutée par le moteur GL (un invité Linux hostile peut :) :

- envoyer des commandes `SUBMIT_3D` que **`vrend` décode en C dans le processus `fv-vmm`** (même processus que le moteur de
  VM : une faille mémoire de la bibliothèque donne l'exécution de code dans `fv-vmm`) ; c'est la même surface que Venus (dont
  le serveur de rendu, lui, est un processus séparé mais non confiné), avec en plus le compilateur de shaders GLSL de
  l'hôte et le pilote OpenGL d'Apple (`OpenGL.framework`, noyau compris) ;
- créer des ressources et des supports dont la taille est annoncée par l'invité ;
- projeter de la mémoire GPU de l'hôte dans son espace (blobs Venus, fenêtre `hostmem`).

Bornes appliquées par notre code avant la bibliothèque (toutes testées) : contextes (`MAX_CTX` 64, identifiant < 65 536,
doublons refusés) ; ressources (16 384 au plus, 1 Gio chacune, 3 Gio au total, dimension 16 384, profondeur 2 048, niveaux
de mip 15 au plus, échantillons 16 au plus, formats et cibles connus) ; supports (1 048 576 entrées, 4 Gio) ; blobs (4 Gio,
16 384) ; boîtes de transfert vérifiées contre les dimensions du niveau et le support attaché ; identifiants inconnus et
corps tronqués refusés avec une réponse d'erreur (jamais de panique : un test envoie 40 000 commandes aléatoires et
extrêmes). Le contenu des commandes `SUBMIT_3D` n'est pas relu par nous (c'est le décodeur de la bibliothèque).

**Désactivé par défaut** : sans `fvctl gpu VM virgl` (ou `FV_EXPERIMENTAL_LINUX_3D`), une VM Linux n'a ni virgl ni Venus.
Le moteur GL est isolé depuis l'étape 28n.

## 5. Limites connues

- Instantané avec la mémoire refusé en 3D (l'état du moteur de rendu de l'hôte ne se sauvegarde pas) : instantané à froid.
- Venus exige un noyau invité 7.2 ou plus récent (`blob_alignment`) : Kali oui, Ubuntu 26.04 (noyau 7.0) non ; GL y marche.
- Le scanout d'une ressource 3D passe par une copie CPU (lecture de texture, conversion) : suffisant pour un bureau, pas
  pour du plein écran à 60 images/s en 4K.
- OpenGL d'Apple est plafonné à 4.1 et est déprécié ; un moteur ANGLE/Metal serait la suite si Apple le retire.
- Résolution : le scanout suit la taille de la ressource ; `fvctl display --mode fixed --resolution` à chaud sur Ubuntu en 3D
  (1280x800, 1920x1080, 1024x768) : capture à la bonne taille à chaque fois, virgl toujours accéléré.

## 6. Essais et vérifications

- **Essais réels** (VM `t20c-kali`, `t20c-ubuntu`, `t20c-win`, clones jetables supprimés ensuite) : voir § 1 et § 3. Six
  démarrages de Kali (5 redémarrages) et six d'Ubuntu : `glxinfo -B` « Accelerated: yes » à chaque fois ; Venus listé par
  `vulkaninfo --summary` sur Kali ; arrêt propre en 2 à 4 s, plus aucun processus de l'hôte ensuite.
- **Défaut corrigé pendant les essais** : au démarrage, le noyau associait un tampon 2D à un contexte 3D et recevait
  `0x1203` (ressource inconnue) ; la commande est maintenant acceptée pour une ressource 2D (plus d'erreur dans `dmesg`).
- **Windows, non-régression** (le chemin d'interrogation des clôtures est commun) : clone de `base-sb`, conversion au moteur
  natif, pilote 3D installé (mode test, `--auto-driver`), bureau 3D correct, `d3d11_probe` : `D3D11CreateDevice` = 0, rendu et
  relecture du pixel OK, 16 exécutions de suite ; Windows n'utilise pas le moteur GL (`--gl-engine` absent de sa ligne de
  commande).
- **Tests unitaires** (`cargo test -p fv-vmm`, `virtio_gpu_gl`, `glctx`, `fv-backend`) : décodage des commandes (corps hostiles,
  débordements), bornes (contextes, ressources, mémoire, supports), cycle de vie des ressources, boîtes de transfert,
  clôtures modulo 2^32, journal borné, 40 000 commandes aléatoires sans panique, réglage de la 3D Linux désactivé par défaut.
- **Vérifications** : `cargo fmt --all --check`, `cargo clippy --workspace --exclude fv-display --all-targets -- -D warnings`,
  clippy de `fv-agent-linux` (cible `aarch64-unknown-linux-musl`), `FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display`,
  `swift test`, `cargo xtask app` (hors dépôt, `FV_APP_OUT`), `cargo xtask vmm` (sans `--install`) : tous passés.
- **Reste à valider par l'utilisateur** : un usage quotidien réel (bureau, navigateur, vidéo) d'une VM Linux en virgl,
  et la section de l'app (non essayée à l'écran : l'interface n'a pas été pilotée).
