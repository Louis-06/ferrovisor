# Étape 31 : la 3D de Windows, mesurée et complétée

## 31a. Banc de mesure

`cargo xtask bench-3d <vm> [--runs N] [--accept] [--keep]` clone la VM, y lance `bench_3d.exe`, garde la médiane des passages et la compare à la
référence enregistrée (`~/.ferrovisor/trial/bench3d-<vm>.txt`, seuil de 20 %). Le programme mesure, en Direct3D 11 et 12 : appels de dessin,
pixels mélangés, textures envoyées, aller-retour avec la carte, relecture, premier usage d'un shader et usage suivant (cache), images par seconde
libres et au rythme de l'écran.

Trois pièges : un pipeline refusé par le Mac ne rend pas d'erreur dans Windows et ses dessins sont abandonnés, ce qui donnait 8,8 millions de
dessins par seconde en Direct3D 12 au lieu de 1,9 (le banc compte maintenant les pixels produits) ; un triangle vu de dos n'est jamais dessiné et donnait 119 milliards de pixels par seconde ; les puces Apple ne calculent pas les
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

## 31d. Direct3D 12 : shaders de maillage

Les shaders de maillage (« mesh ») et d'amplification deviennent des fonctions *mesh* et *object* de Metal (`dxil_converter_ms.cpp`). Le pilote
signé et le protocole les transmettaient déjà : seul le moteur 3D du Mac a changé. Le niveau 1 (`MeshShaderTier`) est annoncé à partir d'Apple7 (M1).

- **Sorties.** DXIL écrit un attribut composante par composante, Metal le prend entier. Les écritures d'un même bloc sont regroupées ; quand elles
  sont dans des branches différentes, l'attribut est retenu jusqu'au sommet suivant ou à la fin du shader.
- **Charge.** `DispatchMesh` attend tout le groupe, puis chaque fil copie sa part de la mémoire de groupe vers la charge de Metal.
- **Dessins indirects.** `ExecuteIndirect` accepte `DISPATCH_MESH`, par les commandes indirectes de Metal ou, avant Apple9 (M3), un dessin à la fois.
- **Refusés avec une erreur claire :** un indice de ligne calculé à l'exécution dans une sortie. `SV_ShadingRate` est ignoré (l'ombrage à
  fréquence variable n'est pas annoncé).

Vérifié par `d3d12_mesh` (`shaders/mesh.hlsl`), image relue pixel par pixel : avec amplification, sans, et indirect avec compteur ; attributs de
sommet et de triangle, identifiant, triangle supprimé, plan de coupe, couche de rendu, tampon lu, groupe vide. 6720 pixels justes sur 6720 à chaque
essai, aussi avec le chemin des puces d'avant M3 (forcé sur un M5 ; aucun essai sur une vraie puce plus ancienne). Aucun jeu qui emploie ces
shaders n'a été essayé.

**Lancer de rayons :** impossible pour l'instant. Le pilote Windows signé répond toujours qu'il n'existe pas, et nous ne pouvons pas le modifier
sans perdre la signature de Microsoft.

## 31e. Des images qui arrivent au bon moment

Le banc donnait 120 images/s, mais 84 pour les 1 % les plus lentes. Deux outils pour comprendre : `cadence_3d.exe` (dans Windows : minuteries,
écart entre images, par nombre d'images en file) et `cargo run --release -p fv-display --example direct_rate -- <VM>/run` (sur le Mac : images
sautées et répétées, pour huit décalages d'horloge).

**Cause.** L'invité tient ses 120 images/s. Mais son horloge et celle de l'écran du Mac ne sont pas accordées, et l'app lisait l'image au moment
même du rafraîchissement. Quand les images arrivent à cet instant, une variation de 1 à 2 ms en fait sauter une puis répéter une autre.

**Correction** (`fv-display/src/cadence.rs`). Le moteur note l'instant d'arrivée de chaque image dans la page partagée. Si les arrivées tombent près
de la lecture, l'app lit un demi-rafraîchissement plus tard, avant l'affichage suivant.

| Mesure à 120 Hz (M5) | Avant | Après |
|---|---|---|
| Images sautées, pire décalage (mêmes 397 images rejouées) | 96 | 15 |
| App réelle, rafraîchissements sans image nouvelle | 14 % environ | 1 % environ |

**Écarté après mesure :**

- priorité haute des fils des processeurs et de la carte 3D, lecture des clôtures toutes les 50 µs : aucun effet mesurable ;
- objet d'attente de DXGI réglé sur une seule image : un programme presque vide manque une image sur six, mais plus aucune dès qu'il travaille
  3 ms par image. Un vrai jeu n'est pas concerné.

Non traité : la Cohérence, qui passe par un autre chemin, et le blocage à la première compilation d'un shader (6 à 7 ms dans le banc). Aucune
vraie partie de jeu n'a été mesurée.
