# Étape 29 : jeux et 3D rapide

## 29a. Direct3D 11 : image d'avance et formats larges

Le pilote de Windows attend, à chaque image d'un programme en fenêtre, que la carte graphique ait fini : rien d'autre n'empêcherait
le bureau de lire une image inachevée. Le processeur et la carte graphique travaillaient donc à tour de rôle.

**Image d'avance** (`scripts/lib/dxmt-d3d12-native.patch`, `dxmt_shared_sync.hpp`). Une page placée après les pixels de chaque image
partagée compte les rendus commencés et finis. Avant d'envoyer son propre travail, un processus qui lit l'image attend la fin des
rendus qu'il voit commencés (100 ms au plus). Le programme peut alors être libéré dès que son image *précédente* est finie. Cela ne
vaut que pour les images ouvertes par un autre processus du moteur ; dans les autres cas l'attente exacte est gardée :

- images affichées directement (plein écran exclusif) ;
- présentations « blt » (programmes d'avant 2015, OpenGL par ANGLE) : c'est le noyau de Windows qui recopie l'image.

Une fenêtre sans bord de la taille de l'écran est affichée sans passer par le bureau : `scanout.rs` lit la même page et attend de même.
L'invité peut écrire dans cette page ; elle ne sert donc qu'à des attentes bornées. `DXMT_PRESENT_OVERLAP=0` rétablit l'ancien
comportement.

**Formats larges** (`pixels.rs`). Les images à dix bits par couleur et HDR (flottants de seize bits) sont maintenant recopiées et
affichées. Avant, la recopie était refusée et la fenêtre restait noire : c'était le cas de Godot en OpenGL.

**Essayé** dans Windows 11 : `d3d11_order` (nouvelle sonde : chaque image passe par du rouge puis finit en vert, l'écran est relu sans
arrêt) ne voit aucune image inachevée dans les quatre modes de présentation, en fenêtre et plein écran ; sans l'attente ajoutée, la
même sonde en voit 60 %. `d3d11_window` essaie aussi les formats à dix bits et HDR. Autres sondes inchangées.

## 29b. Écran sans copie

Chaque image 4K d'un jeu était recopiée sept fois par le processeur (image du moteur, copie par client, socket, app…), et un quart des
images n'arrivait pas à l'écran.

- `fv-vmm/src/direct.rs` ouvre `run/image.sock` : l'app y reçoit une page de contrôle (image affichée, compteur d'activité) et, une seule
  fois par image, la mémoire où la carte 3D la dessine.
- `DirectRenderer.swift` la fait lire par la carte graphique du Mac à chaque rafraîchissement, tant que l'invité est actif. Formats à
  huit et dix bits, HDR compris.
- Le client RFB demande alors à ne plus recevoir ces pixels (pseudo-encodage propre à Ferrovisor). Entrées, taille et curseur n'ont pas
  changé. Le moteur ne garde sa propre copie que pour les captures (dix par seconde au plus), aussi quand aucune fenêtre n'est ouverte.
- Le chemin ordinaire reste utilisé sans carte 3D, au démarrage, en Cohérence, et dès que la lecture directe échoue.

L'app vérifie tout ce que le moteur annonce (taille, bornes, segment qui ne peut pas rétrécir) et n'écrit jamais dans cette mémoire.

**Mesuré** (Windows 11, bureau 3840 × 2400, Godot en Direct3D 12 plein écran, 60 images/s produites) : 59 images/s montrées au lieu de
45, copie de 0,9 ms par la carte graphique, 2,2 s de processeur du moteur au lieu de 6,2 s sur la même durée.

## 29c. Plein écran des jeux et 120 images par seconde

**Le défaut.** Un jeu Direct3D 11 qui passait en plein écran à une autre taille que celle du bureau perdait la carte graphique au bout
d'une seconde au plus (`DXGI_ERROR_DEVICE_REMOVED`), ou se figeait sur un cadre noir (Unigine Valley). La trace du noyau graphique de
Windows (`Microsoft-Windows-DxgKrnl`) montre que le bureau reprenait l'écran au jeu. Notre agent en était la cause : il remettait
chaque seconde la taille demandée par le Mac.

- `logic::SizeFollow` : une taille déjà obtenue n'est plus imposée quand Windows en change de lui-même.
- L'agent ne touche ni à la taille ni à l'échelle pendant un plein écran ; la demande est appliquée à la sortie du jeu.
- Sonde `d3d11_modes` : deux modes de présentation, plusieurs tailles, retour au bureau.

**Fréquence de l'écran.** `fv-vmm/src/screen.rs` lit celle des écrans du Mac (60 à 120 Hz, `FV_VMM_REFRESH` l'impose) et l'EDID la
transmet, dans un bloc DisplayID quand l'horloge ne tient pas dans le bloc de base. L'app suit l'écran à 120 Hz quand la carte 3D
dessine, à 60 sinon. Tailles ajoutées : 1280 × 720, 1360 × 768, 2048 × 1152, 2240 × 1260 et 2240 × 1400.

**Mesuré** (Unigine Valley, x86 émulé, qualité haute, 1600 × 900) : 124 à 149 images/s en plein écran, où il se figeait avant. `d3d11_modes` :
122 images/s en 3840 × 2400, au lieu de 62. Le moteur ne consomme pas plus au repos.

## 29d. Jeux en fenêtre

**Le défaut.** Unigine Valley en fenêtre plafonnait à 58-69 images/s avec une carte graphique occupée à 45 %, contre 124 à 149 en plein
écran. Les jeux d'avant 2015 utilisent en fenêtre une présentation « blt » : ils redessinent toujours sur la même image, que notre moteur
copie vers le bureau. Le jeu et la carte graphique travaillaient chacun leur tour, pour deux raisons :

- la clôture de présentation attendait la fin du rendu, sans quoi la copie aurait lu une image inachevée ;
- le noyau graphique de Windows relit lui-même la fenêtre après chaque copie et retient le jeu jusque-là (trace `DxgKrnl` : `Lock`,
  `BlockThread`).

**La correction.**

- DXMT : dès que le moteur signale qu'il copie une surface, chaque image finie est mise de côté par la carte graphique dans une de trois
  zones, rangées dans le même segment partagé, et la clôture est rendue plus tôt (`finishSharedFrame`, `dxmt_shared_sync.hpp`).
- Moteur (`gpu_blt.rs`, `virtio_gpu3d.rs`) : une copie dont l'image n'est pas finie est différée (100 ms au plus), puis faite depuis la
  zone.
- Un programme qui dessine sans arrêt et plus vite que la carte graphique (`Pace`, 120 présentations rapprochées) reçoit l'image
  précédente, déjà finie. Cela coûte une image de décalage, soit 8 ms environ. Si un tel jeu cesse d'un coup de dessiner, la fenêtre garde
  l'avant-dernière image. Tous les autres programmes attendent la leur.

**Mesuré** : 111 à 113 images/s dans la même fenêtre, carte graphique occupée à 97 %. `d3d11_order` : aucune image inachevée vue à l'écran
dans les quatre modes.
