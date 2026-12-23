# Étape 27 : Vulkan livré, écran de connexion, Direct3D 12

## 27a. Vulkan livré dans l'app

`scripts/build-3d-stack.sh moltenvk` compile MoltenVK 1.4.2 (révision figée, arm64) et `package-3d-stack.sh` le place dans la
pile 3D. `fv-vmm` ne charge plus que cette copie : la recherche dans Homebrew est retirée. `cargo xtask dmg` et `verify`
refusent une app sans lui ; ses licences sont dans `licenses/moltenvk.txt`.

| Essai (VM Windows jetable, pilote signé) | Résultat |
|---|---|
| `vk_probe` (instance, périphérique, triangle 64x64 relu) | API 1.1, « Apple M5 », triangle exact |
| `d3d11_probe` avec la même pile | pixel exact |

Limite : le pilote signé fournit le pilote Vulkan, pas `vulkan-1.dll` (le chargeur, normalement installé par les pilotes
graphiques des PC). Un logiciel qui ne l'apporte pas demande le « Vulkan Runtime » de LunarG dans Windows.

De la construction disparaissent `gn` et la compilation d'ANGLE : libepoxy et virglrenderer n'ont besoin que de ses en-têtes.

## 27b. Taille de l'écran de connexion Windows en 3D

Défaut (voir `phase-20b.md`) : au premier démarrage à une taille neuve, l'écran de connexion restait dans une autre
résolution jusqu'à l'ouverture de session.

Le service de l'agent lance maintenant `fv-agent.exe --taille-connexion` sur le bureau Winlogon quand personne n'est connecté à
la console. Ce processus lit la taille voulue dans le pilote 3D, l'applique avec `SetDisplayConfig` et se termine. Le bureau
Winlogon n'est ouvert qu'à SYSTEM : le compte est gardé, mais tous ses privilèges sont retirés (`CreateRestrictedToken`). Il ne
reçoit aucune donnée. Décision de l'utilisateur du 2026-12-23, décrite dans `SECURITY.md`.

| Essai (compte avec mot de passe, taille neuve, VM démarrée à froid) | Avant | Après |
|---|---|---|
| 1366x768 demandé | 1280x800 | |
| 1440x900 demandé | | 1440x900 |

Au démarrage, le pilote n'est prêt qu'après une dizaine de secondes (code 12 aux premiers essais) : 20 essais au plus, à 2 s
d'intervalle.

## 27c. Direct3D 12

Le pilote signé contient déjà la partie Direct3D 12 ; il manquait un moteur côté Mac. Celui de DXMT est récent et inachevé. La
bibliothèque `libdxmt-native.dylib` est maintenant la fusion de deux révisions figées (`utmapp/dxmt` pour l'usage natif, `3Shain/dxmt`
pour Direct3D 12) et de `scripts/lib/dxmt-d3d12-native.patch`. Ce que le correctif ajoute :

- **Textures partagées** (`CreateSharedHandle`, `OpenSharedHandle`) : sans elles, les calculs sont bons mais aucune image n'arrive
  dans une fenêtre. Même format que Direct3D 11 : une surface linéaire en mémoire partagée.
- **Nombre de « wave lanes » non nul** : Windows refuse l'adaptateur sans cela (`D3D12CreateDevice` = `0x887a0020`).
- **Fonctions absentes de DXMT** (bundles, prédication, flux de sortie, ressources en tuiles…) : un avertissement dans le journal, au
  lieu d'un arrêt du moteur de rendu.
- Retour des structures par pointeur, comme sous Windows, et signal immédiat d'une clôture déjà atteinte.

| Essai (VM Windows jetable, pilote signé) | Résultat |
|---|---|
| `d3d12_probe` : triangle 64x64 et shader de calcul relus | exacts ; niveau 12_0, modèle de shaders 5.1 |
| `d3d12_window` : fenêtre, chaîne « flip », 600 puis 20 000 images, tampon laissé mappé et réécrit à chaque image, cinq couleurs relues à l'écran | exactes |
| `d3d11_probe`, `d3d11_mapstress`, `vk_probe` avec la nouvelle bibliothèque | inchangés |

Limites :

- **Modèle de shaders 5.1 seulement.** DXMT ne lit pas encore le DXIL (modèle 6), que demandent la plupart des jeux Direct3D 12
  récents : ils refuseront de démarrer, ou passeront en Direct3D 11 s'ils savent le faire.
- Aucun jeu ni logiciel réel essayé, seulement nos sondes.
- Un logiciel qui se rabattait sur Direct3D 11 faute de Direct3D 12 peut maintenant choisir Direct3D 12.

![Fenêtre de `d3d12_window` : quatre quarts de couleur et un carré central redessiné à chaque image](images/d3d12-window.png)

## 27d. Version de macOS

La pile 3D exigeait macOS 27.2, seulement parce qu'elle était compilée pour la version du Mac. Elle l'est maintenant pour macOS 15
(`FV_3D_MACOS_MIN`). La 3D des VM **Windows** demande macOS 26 : son pilote a besoin du granule de 4 Kio (`gpu3d.rs`,
`WINDOWS_MIN_MACOS`). Rien n'a été essayé sur un macOS plus ancien que 27.3, faute de machine.

## 27e. Textes qui disparaissaient dans Windows

Défaut présent dans 1.0.0-alpha.1 et 1.0.0-alpha.2, corrigé dans 1.0.0-alpha.3, 3D active : au hasard des démarrages, les noms de fichiers de l'Explorateur
disparaissaient après un redimensionnement.

**Cause.** Windows partage des surfaces entre programmes (un programme dessine, `dwm` assemble). À la création d'une telle surface,
DXMT mettait sa remise à zéro en file d'attente sans l'attendre. Si un autre périphérique dessinait avant, la remise à zéro passait
ensuite et effaçait le dessin. DXMT avait déjà corrigé ce cas (`7ef898c`), mais seulement dans le code propre à Windows/Wine, pas dans
le chemin natif du Mac. `scripts/lib/dxmt-d3d12-native.patch` y ajoute la même attente. Direct3D 12 n'utilise pas cette file.

| Essai | Avant | Après |
|---|---|---|
| `dxmt_partage` (sur le Mac, sans VM) : un périphérique crée la surface, un second la remplit, le premier la relit | effacée 20 fois sur 20 | conservée 20 fois sur 20 |
| Explorateur redimensionné deux fois après un redémarrage complet de Windows | textes absents 2 fois sur 6 | présents 9 fois sur 9 |
| `d3d11_probe`, `d3d12_probe`, `vk_probe`, `d3d11_mapstress` | exacts | exacts |

`scripts/lib/verify-3d-stack.sh` lance maintenant `dxmt_partage` : une pile qui a ce défaut est refusée.
