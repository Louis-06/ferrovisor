# Étape 31 : la 3D de Windows, mesurée et complétée

## 31a. Banc de mesure

`cargo xtask bench-3d <vm> [--runs N] [--accept] [--keep]` clone la VM, y lance `bench_3d.exe`, garde la médiane des passages et la compare à la
référence enregistrée (`~/.ferrovisor/trial/bench3d-<vm>.txt`, seuil de 20 %). Le programme mesure, en Direct3D 11 et 12 : appels de dessin,
pixels mélangés, textures envoyées, aller-retour avec la carte, relecture, premier usage d'un shader et usage suivant (cache), images par seconde
libres et au rythme de l'écran.

Deux pièges : un triangle vu de dos n'est jamais dessiné et donnait 119 milliards de pixels par seconde ; les puces Apple ne calculent pas les
pixels cachés, d'où le mélange additif.

`fv_frames.exe [secondes] [programme]` (administrateur) compte les images de n'importe quel programme d'après les évènements de Windows : moyenne,
1 % les plus lentes, saccades, arrêts de plus de 100 ms avec l'heure. Côté Mac, `virtio_gpu3d` note dans `vmm.log` toute commande 3D de plus de
100 ms (50 au plus par machine).

## 31b. Jeux libres

Sur un M5 à 10 cœurs graphiques, menus et scènes de menu seulement (aucune partie jouée) :

| Jeu | API | Résultat |
|---|---|---|
| Veloren | Direct3D 12 | 60 images/s (limite du jeu), image juste |
| Thrive (Godot) | Direct3D 12 | 83 images/s en 1920 × 1200, 20 à 23 en 3840 × 2400 (carte graphique saturée) |
| Warzone 2100 | Direct3D 11 (ANGLE) | 120 images/s, régulier |
| osu!lazer | Direct3D 11 | 240 images/s, sans saccade |

Défaut trouvé avec Veloren : une entrée de pixel sans mode d'interpolation (`Undefined`) faisait refuser le shader. Elle suit maintenant la règle
de Direct3D : interpolée pour un nombre à virgule, constante pour un entier.

## 31c. Direct3D 12 : atomiques de 64 bits

Metal n'offre sur 64 bits que le minimum et le maximum non signés, sans l'ancienne valeur, sur tampon et sur texture. `EmitAtomicRMW64` les
emploie directement. `Add`, `And`, `Or` et `Xor` sur un tampon passent par deux opérations de 32 bits, la retenue reportée sur la moitié haute : la
valeur finale est exacte ; la valeur rendue peut mêler deux instants si d'autres fils écrivent la même case. Refusés avec une erreur claire : les
échanges, les minimum et maximum signés ou dont le shader lit le résultat, et la mémoire de groupe.

La capacité `AtomicInt64OnTypedResource` est annoncée à partir d'Apple9 (M3), bien que la prise en charge soit partielle : Unreal Engine 5 la
demande pour son rendu en modèle 6.6 et se sert surtout du maximum. Celle de la mémoire de groupe reste à faux.

Le format AIR 2.7 que nous produisons n'a pas les arguments ajoutés par la version suivante (décalage de texture, drapeaux). Un argument de trop
ne donne pas d'erreur : le compilateur de Metal s'arrête (« interrupted connection »).

Vérifié par `d3d12_models` (`atomiques64.6_6.hlsl`) : tampon brut, tampon typé, texture et tableau de textures.
