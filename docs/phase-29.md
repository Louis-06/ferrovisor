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
