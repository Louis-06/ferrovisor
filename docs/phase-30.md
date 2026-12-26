# Étape 30 : préparer la version 1

## 30a. Modèles de VM et clonage

**Modèle.** Une VM arrêtée devient un modèle (`Manager::set_template`, champ `template` de `config.json`) : elle ne démarre plus et sert à
en créer d'autres. Rien n'est copié ni effacé, et l'opération se défait. Refusé pour une VM suspendue ou en cours d'installation. L'app
range les modèles à part dans la liste ; double-cliquer sur l'un d'eux propose une nouvelle VM. `fvctl template <vm> on|off`.

**Clonage** (`CloneOptions`) : depuis l'état actuel ou depuis un instantané (disque, TPM et réglages, sans la mémoire), vers une VM ou vers un
modèle. `fvctl clone <vm> <nom> --snapshot <instantané> --template`.

**Nom d'ordinateur.** Deux Windows du même nom se gênent sur un réseau. L'agent donne au clone un nom tiré de celui de la VM (15 caractères au
plus), en vigueur au redémarrage suivant (`fv-agent/src/identity.rs`). Un ordinateur membre d'un domaine garde le sien. Le SID n'est pas
changé : seul `sysprep` sait le faire, et il efface les comptes.

**Essayé** sur Windows 11 : modèle refusé au démarrage, deux clones (état actuel, instantané) au bon contenu et au bon nom.

## 30b. Instantanés automatiques

Désactivés par défaut. Toutes les heures, chaque jour ou chaque semaine ; les 5 derniers sont gardés (1 à 30), et ceux de l'utilisateur ne sont
jamais effacés (`auto_snapshot.rs`, champ `auto` de `meta.json`).

- Avant un démarrage, VM arrêtée : pris par `Manager::start_with`, y compris avec `fvctl`. Rien si le disque n'a pas changé.
- VM en marche : pris par l'app si elle est ouverte (contrôle toutes les 5 minutes), disque seul.
- Un échec n'empêche jamais un démarrage. Rien en dessous de 10 Gio libres sur le Mac.
- Revenir à un ancien instantané garde le réglage actuel.

`fvctl snapshot <vm> auto off|hourly|daily|weekly --keep N`. **Essayé** sur Windows 11 avec la 3D : pris avant le démarrage ; en marche, 0,4 s
en tout pour un disque de 43 Gio.

## 30c. Plusieurs dossiers partagés

Huit au plus par VM. Chacun a son nom et sa place : un lecteur sous Windows (Z:, Y:, X:…), `/media/ferrovisor-<nom>` sous Linux. Le premier garde
le nom « Mac » : rien ne change pour les VM existantes. Un dossier dont le disque est débranché est ignoré sans priver des autres.

| VM | Ajouter pendant la marche | Retirer pendant la marche |
|---|---|---|
| Windows | tout de suite | tout de suite |
| Linux (virtio-fs) | au redémarrage de la VM | démonté tout de suite ; fermé pour de bon à l'arrêt |
| Linux (CIFS) | tout de suite | tout de suite |

- `fv-smbd` relit la liste à chaque montage : Windows garde une seule connexion pour tous ses lecteurs, un dossier ajouté y resterait inconnu.
- Linux : l'hôte cite tous les dossiers à garder (`others`), l'agent démonte les autres. Un agent plus ancien ne reçoit que le premier dossier.

`fvctl share <vm> add|remove|set|clear|status`. **Essayé** sur Windows 11 et Ubuntu (virtio-fs et CIFS, agent ancien et nouveau).

## 30d. Exporter et importer une VM

Une VM arrêtée s'écrit dans un seul fichier `.ferrovisor` : disque, UEFI, TPM et réglages, sans les instantanés. Les zones vides du disque sont
sautées, le reste est compressé sur plusieurs cœurs. Format décrit en tête de `fv-core/src/transfer.rs`.

**À l'import, le fichier n'est pas de confiance.** Seuls des noms de fichiers prévus sont acceptés, tailles et blocs sont bornés, et rien n'est
gardé si l'empreinte finale ne correspond pas. L'empreinte détecte un fichier abîmé, pas un fichier fabriqué exprès : elle n'est pas signée. Les
réglages qui touchent au Mac ne sont donc pas repris : dossiers partagés, médias, règles USB, micro, réseaux (les cartes reviennent au réseau
partagé), ouverture avec la session. Un clone sur le même Mac reçoit une nouvelle identité ; sur un autre Mac, la VM garde la sienne.

`fvctl export <vm> [fichier]`, `fvctl import <fichier> --name <nom>`, ou double-clic dans le Finder. **Essayé** avec un Windows 11 de 43 Gio :
disque identique octet par octet après l'aller-retour, Windows démarre. Son disque est chiffré par Windows, donc presque incompressible.

## 30e. Rendre la place au Mac

Le disque d'une VM est un fichier creux : il grossissait à chaque écriture et ne rendait jamais rien. Le disque NVMe de `fv-vmm` accepte
maintenant les libérations de l'invité (Dataset Management « Deallocate », Write Zeroes) et perce des trous dans le fichier (`F_PUNCHHOLE`).
Windows le fait seul dès qu'un fichier est supprimé ; Linux une fois par semaine (`fstrim.timer`).

**À la demande** : « Libérer la place » dans l'onglet Résumé, ou `fvctl agent <vm> reclaim`. La place partagée avec un instantané ou un clone
n'est rendue qu'à la suppression de celui-ci.

**Essayé.** Windows 11 (disque de 64 Gio) : 23,7 Gio signalés en 4 s, fichier passé de 43 à 38 Gio, puis 2 Gio de fichiers supprimés et rendus
sans rien demander. Ubuntu : même chose. Écritures et libérations mêlées pendant plusieurs minutes : aucun fichier abîmé, `chkdsk` et `fsck` sans erreur.

## 30f. Plusieurs écrans par VM

Une VM peut avoir jusqu'à trois écrans, chacun dans sa fenêtre : « Nombre d'écrans » dans les réglages d'écran, VM arrêtée, ou
`fvctl screens <vm> 3`. Une fenêtre fermée se rouvre par le menu « Machine ». La résolution de chaque écran suit sa fenêtre.

| | Windows | Linux |
| --- | --- | --- |
| Carte graphique | une par écran : ses pilotes n'ont qu'une sortie | une seule à plusieurs sorties, 3D comprise |
| Pilote des écrans 2 et 3 | viogpudo (2D) : le pilote 3D refuse une carte sans 3D | celui du noyau |
| Souris | l'agent place le curseur, une souris virtuelle clique | la tablette couvre tout le bureau |

- **Windows donne d'office le pilote 3D aux nouvelles cartes.** Le service de l'agent leur remet viogpudo, une carte à la fois par les
  fonctions de classe de SetupAPI : `pnputil` et `DiInstallDevice` changeraient aussi la carte principale.
- **La tablette absolue de Windows ne couvre que l'écran principal.** Hors de lui, l'app envoie la position à l'agent (`PointerAt`), puis le
  clic 15 ms plus tard. Sans agent, la souris reste donc sur l'écran principal.
- **Sous Linux, l'agent annonce la place des écrans** (Mutter ou RandR), que le moteur applique à la tablette : un écran déplacé dans les
  réglages de l'invité reste juste.

**Essayé** : Windows 11 en 3D, Ubuntu GNOME (Wayland, 3D, 100 et 200 %), Kali Xfce (X11, 2D et 3D). Trois écrans, tailles changées à chaud,
clics justes au pixel, redémarrage ; suspension et reprise sous Kali 2D.

**Limites.** La Cohérence demande un seul écran. Les programmes 3D sont accélérés sur l'écran principal de Windows ; les autres reçoivent une
copie. Le glisser-déposer de fichiers se fait sur l'écran principal. Windows choisit l'ordre des écrans : il se change dans ses paramètres.

## 30g. Cohérence pour Linux

Les fenêtres d'une VM Linux s'affichent parmi celles du Mac, comme celles de Windows. Côté Mac, rien ne change : l'agent Linux répond
maintenant aux mêmes messages que celui de Windows.

- **X11 (Xfce, MATE…)** : `assistant/x11win.rs` lit et commande les fenêtres par les conventions EWMH. Les barres du bureau sont retirées de
  l'écran, et une fenêtre d'un pixel réserve la place de la barre des menus et du Dock du Mac.
- **GNOME (Wayland)** : un programme ordinaire ne voit pas les fenêtres des autres. C'est l'extension GNOME Shell de Ferrovisor, déjà là pour
  le presse-papiers, qui donne la liste et masque la barre et le dock. Elle n'obéit qu'à l'agent installé et ne parle qu'à lui.
- **« Applications Linux »** (menu du Dock) ouvre le menu de Xfce ou la grille de GNOME.
- **Retour garanti** : si l'app disparaît, si la session se verrouille ou si l'agent s'arrête, le bureau redevient normal. Après un arrêt
  brutal sous X11, l'assistant suivant remet les barres, dont la liste est gardée sur l'écran.
- **Corrigé au passage** : après une mise à jour de l'agent, l'assistant de session gardait l'ancien programme jusqu'à la prochaine ouverture
  de session. Il redémarre maintenant seul.

**Essayé par la ligne de commande** (`fvctl agent <vm> coherence`, `windows`, `window`) : Kali Xfce et Ubuntu GNOME 50, à 100 et 200 % ; menus,
agrandissement dans la zone prévue, réduction, retour, fermeture, grille des applications, notifications, session verrouillée, agent tué.

**Limites.** Après la mise à jour de l'agent, GNOME ne charge la nouvelle extension qu'à la prochaine ouverture de session : l'app le dit.
GNOME sur Xorg n'est pas pris en charge.

## 30h. Grande batterie d'essais

**Défauts trouvés et corrigés :**

- **VM figée au démarrage avec plusieurs écrans.** L'app donne sa taille à chaque écran dès l'ouverture des fenêtres. Le périphérique levait
  une interruption avant que Windows ait chargé son pilote : personne ne l'acquittait, et un processeur tournait sans fin. Un périphérique
  virtio n'interrompt plus avant `DRIVER_OK`, comme la norme l'exige. Démarrages par l'app à trois écrans : 6 sur 6, contre 0 sur 6.
- **Windows bloqué après deux arrêts brutaux de suite.** Il ouvrait sa récupération, qui n'a ni l'écran ni le clavier de la VM : image noire
  sans fin. L'agent applique le réglage de Microsoft pour les machines sans écran (`bcdedit bootstatuspolicy IgnoreAllFailures`). La
  récupération s'ouvre toujours si le démarrage échoue vraiment ; l'app explique alors l'écran noir au bout d'une minute.
- **Écran principal perdu.** Windows prenait parfois un écran supplémentaire comme écran principal : barre des tâches et pointeur dans la
  mauvaise fenêtre. L'agent rétablit celui de la fenêtre principale à l'ouverture de session, puis toutes les 30 secondes au plus.
- **Dans l'app** : tailles de disque en Gio partout ; « Démarrer à l'ouverture de session » n'est plus proposé pour un modèle.

**Constaté** : dans Windows, un programme Vulkan ne peut pas afficher de fenêtre (le pilote signé n'a pas `VK_KHR_swapchain`). Godot passe de
lui-même en Direct3D 12. Le README ne promet plus Vulkan.

**Vérifié aussi** : arrêts brutaux répétés, instantané à chaud à trois écrans sous Kali (pris, restauré, puis redémarrage).
