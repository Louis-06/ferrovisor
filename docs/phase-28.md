# Étape 28 : usage quotidien

## 28a. Processeurs, mémoire et disque après la création

App : *Résumé › Matériel › Modifier…* ; ligne de commande : `fvctl hardware <vm> [--cpus N] [--memory Mio] [--disk Gio]`. La VM
doit être arrêtée. Le disque ne fait que grandir : le rétrécir détruirait des données.

Au démarrage suivant, l'agent donne l'espace ajouté à la partition du système (`crates/fv-core/src/hardware.rs`). La demande reste
dans `disk-grow` jusqu'à un résultat : un arrêt au milieu ne la perd pas.

| Système | Obstacle après la partition | Traitement |
|---|---|---|
| Windows | partition de récupération | recréée en fin de disque (procédure Microsoft KB5028997), WinRE réactivé |
| Linux (ext4) | éventuel swap | déplacé en fin de disque avec le même UUID |

Autre disposition (LVM, btrfs, partition de données) : rien n'est modifié, l'app l'indique.

| Essai (clones jetables) | Résultat |
|---|---|
| Windows 64 vers 80 Gio | `C:` agrandi, WinRE actif, volume sain (3 min 30) |
| Ubuntu 32 vers 40 puis 44 Gio | racine agrandie |
| Ubuntu avec swap, 46 vers 60 Gio | swap déplacé, `sfdisk --verify` sans erreur |

## 28b. Pause et suspension

| | Pause | Suspension |
|---|---|---|
| Commande | `fvctl pause` / `resume` | `fvctl suspend`, puis `start` ou `resume` |
| Processeur du Mac | libéré | libéré |
| Mémoire du Mac | gardée | libérée (écrite sur le disque) |
| Survit à un redémarrage du Mac | non | oui |
| Avec la 3D | oui | non |

La suspension est un instantané à chaud dont la VM ne repart pas (`crates/fv-core/src/suspend.rs`). Le fichier `suspended` du
bundle en garde l'identifiant. Tant qu'il existe, instantanés, clones et matériel sont refusés : la mémoire décrit le disque tel
qu'il est. Une reprise en échec garde l'état ; `fvctl suspend --discard` l'abandonne.

La reprise utilise la configuration du démarrage de la séance (`run/session.json`) et ses dossiers virtio-fs. Un réglage modifié
entre-temps compte au démarrage suivant. L'agent remet ensuite l'horloge à l'heure, sous Windows aussi.

| Essai (clones jetables, sans 3D) | Résultat |
|---|---|
| Windows : Bloc-notes et Explorateur ouverts | fenêtres et texte non enregistré retrouvés |
| Ubuntu | même processus après reprise, écriture 3,8 s, reprise 2,4 s, heure juste |
| Ubuntu : agent mis à jour et son coupé pendant la séance | reprise correcte, réglage gardé |

### Pourquoi pas avec la 3D

L'état du moteur de rendu (textures, programmes Metal) ne se sauvegarde pas. Deux contournements essayés sous Windows, abandonnés :

- mise en veille prolongée de Windows : l'extinction réussit, la reprise échoue (`0xC0000225`) ;
- désactiver la carte graphique le temps de la suspension : l'image revient, mais les logiciels ouverts plantent dans le pilote
  signé (`neptune_umd_arm64.dll`), que nous ne pouvons pas modifier sans perdre sa signature.

## 28c. Barre des menus et ouverture de session

L'icône de la barre des menus donne l'état des VM et les commande sans fenêtre ; l'app reste ouverte tant qu'elle est affichée
(menu *Ferrovisor › Icône dans la barre des menus*).

*Démarrer à l'ouverture de session* (ou `fvctl login-start <vm> on`) inscrit Ferrovisor dans les éléments d'ouverture du Mac et
démarre les VM choisies, une par une, une seule fois par session. Une VM suspendue reprend. Un clone ne garde pas ce choix.
Le lancement par macOS à l'ouverture de session n'a pas encore été essayé en vrai : il faut fermer la session du Mac.

## 28d. Mises à jour depuis GitHub

L'app affiche les nouveautés, télécharge l'image disque à la demande, compare sa somme à celle publiée à côté d'elle, la marque
« téléchargée » (Gatekeeper la contrôle comme un téléchargement du navigateur) et l'ouvre. Rien n'est installé tout seul : sans
compte développeur Apple, c'est à l'utilisateur d'approuver la nouvelle app.

La somme protège d'un fichier abîmé, pas d'un compte GitHub volé.

Essai : avec `FV_UPDATE_FROM=1.0.0-alpha.2`, l'app propose, télécharge et ouvre la vraie version alpha.3.

## 28e. Chaîne de tests et de publication

| Fichier | Quand | Rôle |
|---|---|---|
| `.github/workflows/ci.yml` | envoi sur `main`, proposition de changement | format, traductions, clippy, tests Rust et Swift, agents, app |
| `.github/workflows/release.yml` | étiquette `v…`, ou à la main | firmware, pile 3D, app et image disque depuis les sources |

Une étiquette crée un **brouillon** de publication avec l'image, sa somme et son attestation. Le mainteneur relit et publie.
Les Mac de GitHub ne savent pas démarrer nos VM : l'essai complet se fait sur un vrai Mac avant l'étiquette.

## 28f. Diagnostic à joindre à un signalement

*Aide › Exporter un diagnostic…* (ou `fvctl diagnostic rapport.txt`) écrit un fichier texte : versions, modèle du Mac, composants,
réglages techniques de chaque VM, fin des journaux du moteur et de l'agent, cause des derniers plantages de nos programmes.

N'y entrent jamais : le nom des VM, les dossiers partagés, la console série et le journal réseau. Le reste passe par un nettoyage
qui retire comptes, noms du Mac, chemins, adresses IP, MAC et web, courriels, jetons et mots de passe. Un nettoyage automatique
peut laisser passer un cas imprévu : l'app demande de relire le fichier avant de le publier.

## 28g. Essai complet avant une version

```sh
cargo build --release -p fvctl && cargo xtask vmm
FV_HOME=<dossier d'essai> cargo xtask trial <vm-windows> <vm-linux> <vm-3d>
```

Chaque VM est clonée et seul le clone démarre. L'essai met l'agent à jour, ouvre une fenêtre (Windows) ou lance une commande
(Linux), compare l'écran à celui du dernier essai accepté, suspend et reprend (pause avec la 3D), arrête et supprime le clone. Il échoue
aussi si un de nos programmes a planté pendant ce temps. Les images de référence restent dans `~/.ferrovisor/trial`, hors du dépôt.

## 28h. Micro

*Réglages de la VM › Son › Micro du Mac* (ou `fvctl microphone <vm> on`), VM arrêtée. Désactivé par défaut, y compris pour les VM
existantes. Aucun pilote à installer : la carte Intel HD Audio gagne un convertisseur d'entrée et une broche « micro intégré ».

- Le moteur n'ouvre le micro que pendant que l'invité enregistre, et le ferme aussitôt après.
- Il ne demande jamais l'autorisation lui-même : macOS tuerait la VM si le programme qui l'a lancée n'a pas déclaré l'usage du
  micro. C'est l'app qui demande, au moment où l'on active le réglage. Sans accord, la VM entend du silence.
- L'app est signée sans compte Apple : macOS peut redemander l'autorisation après chaque mise à jour.
- La présence du micro fait partie du matériel : un instantané ou une suspension se recharge avec le micro qu'il avait.

Essai sans micro : `FV_VMM_MIC_FILE=<s16le stéréo>` remplace le micro par un fichier. Ubuntu, 440 Hz : fréquence exacte et aucune
coupure en enregistrement direct (`arecord`), y compris après une suspension. Windows 11 : « Microphone » reconnu sans
pilote, 440 Hz exact et aucune coupure (Windows enregistre en 44,1 kHz : le fichier d'essai doit avoir cette fréquence). Avec un vrai
micro : pas encore essayé.

## 28i. Virtualisation imbriquée (Linux, expérimental)

*Réglages de la VM › Virtualisation* (ou `fvctl nested <vm> on`), VM arrêtée. Désactivé par défaut. Puce M3 ou plus récente. L'invité
démarre alors au niveau hyperviseur (EL2) et Linux active KVM. Une VM lancée dans Ubuntu par `/dev/kvm` exécute son code et rend la
main correctement.

- **Pas de suspension ni d'instantané en marche** : l'état EL2 n'est pas enregistré.
- **VHE masqué** : le framework ignore `HCR_EL2.E2H` ; Linux se perdait en croyant l'avoir activé. KVM tourne donc en mode nVHE.
- **SME masqué** : annoncé par le processeur, mais `SMCR_EL2` est refusé à l'invité.
- **PSCI par `smc`** au lieu de `hvc`, puisque l'invité occupe EL2.

**Windows (WSL 2, Docker) : non, essayé sans succès.** Le réglage reste refusé pour une VM Windows. Ce qui a été fait, sans être livré :

1. Le firmware ne démarrait pas en EL2 : le framework n'y délivre jamais le minuteur virtuel. Recompilé pour se servir du minuteur
   physique quand `CurrentEL` vaut EL2, il démarre Windows normalement en EL2.
2. L'hyperviseur de Windows répondait « EL2 absent » : le framework laisse `ID_AA64PFR0_EL1.EL2` à 0. Mis à 1, le message disparaît.
3. Il renonce ensuite avec `BalStatus 0x19, sous-état 0xC`, code non documenté. Annoncer VHE, les VMID de 16 bits, les pages de 4 Kio
   au second étage ou une autre version de PMU n'y change rien.

Cause probable, non prouvée : il a besoin de `HCR_EL2.E2H`, que le framework ignore. Il faudrait alors un changement d'Apple.

## 28j. Appareils USB

*Écran de la VM › USB*, ou la fiche de la VM, ou `fvctl usb list`, `attach`, `detach`. Les nouvelles VM ont des prises USB ; pour une VM
existante, on les ajoute à l'arrêt (*Manettes, clés et disques USB*, ou `fvctl usb ports <vm> on`).

macOS réserve la capture d'un appareil USB aux programmes autorisés par Apple, **même pour root** (mesuré avec une vraie clé :
`docs/phase-9b.md`). Pas d'assistant privilégié, donc : la bibliothèque `fv-usb` emploie les trois voies ouvertes à un programme
ordinaire.

| Appareil | Comment | Limite |
|---|---|---|
| Manette (USB ou Bluetooth) | ses rapports sont lus par IOKit et relayés par une manette USB simulée, mêmes identifiants et même description ; vibrations dans l'autre sens | le Mac continue de la voir ; en Bluetooth, certaines manettes emploient un autre format qu'en USB |
| Clé ou disque USB | démonté, puis ouvert en direct ; macOS demande l'accord de l'utilisateur (`authopen`) ; présenté comme une clé USB 3 | un disque à la fois du côté Mac ou du côté VM |
| Appareil sans pilote macOS | points de terminaison ouverts par IOUSBHost | expérimental |
| Le reste (webcam, casque, imprimante, clavier…) | impossible | affiché en gris |

- **Contrôleur** : xHCI (USB 3) écrit en Rust, `crates/fv-vmm/src/dev/xhci.rs`, quatre prises USB 2 et quatre USB 3. Windows, Linux et le
  firmware ont déjà le pilote. Pas de transferts isochrones, de flux multiples ni de concentrateurs.
- **Jamais le disque du Mac** : seuls les disques de la liste (branchés en USB) sont acceptés, par l'app comme par le moteur, et le moteur
  refuse un disque encore monté.
- **Redémarrage de la VM** : les appareils restent branchés. **Débranchement du Mac** : la VM voit l'appareil partir.
- **Suspension et instantané en marche** : refusés tant qu'un appareil est branché.

**Essayé** : clé simulée en USB 2 et USB 3 et manette simulée, dans Ubuntu et Windows 11 (formatage, écriture et relecture identiques,
axes et boutons) ; disque brut de macOS (image attachée). **Pas encore essayé avec du vrai matériel** : manette, clé, appareil sans
pilote. Pour refaire les essais simulés : démarrer avec `FV_VMM_USB_DISK=<fichier>` (et `FV_VMM_USB2=1`), ou avec
`FV_VMM_USB_PAD=1` puis `fvctl usb attach <vm> essai`.

## 28k. Direct3D 12 : shaders récents (DXIL, modèle 6.0)

Les jeux Direct3D 12 récents livrent leurs shaders au format DXIL. Le pilote Windows signé et le convertisseur de DXMT savaient déjà
le lire ; il manquait l'annonce côté Mac (`VIRGL_RENDERER_CAPSET_NEPTUNE_CAP_DXIL`, dans `virgl-venus-hvf.patch`) et des corrections.

Conséquence importante : dès que le modèle 6.0 est annoncé, **Windows convertit en DXIL tous les shaders Direct3D 12**, même les
anciens. Ce chemin sert donc à tous les programmes Direct3D 12. Direct3D 11 et Vulkan ne changent pas.

Corrections (`scripts/lib/dxmt-d3d12-native.patch`) :

- Opérations 16 bits natives plus annoncées : elles exigent le modèle 6.2, et Windows refusait l'adaptateur.
- Shader de sommets sans entrée venant de la mémoire (triangle plein écran, par exemple) : le pilote n'envoie pas de table d'entrées,
  DXMT y voyait une erreur et rien n'était dessiné.
- `discard` accepté partout, plus seulement en fin de bloc : le shader entier était refusé.
- `CheckAccessFullyMapped` : toujours vrai, il n'y a pas de ressources en tuiles.

`d3d12_probe --complet` recalcule chaque résultat et le compare : tampons de sommets et d'instances, constantes, textures, profondeur,
`discard`, géométrie, tessellation, mémoire de groupe, atomiques, bits, boucles, `Gather`, comparaison d'ombre, texture inscriptible.
Avec `--dxil`, la sonde convertit elle-même ses shaders et les signe.

| Essai (VM Windows jetable, pilote signé) | Résultat |
|---|---|
| `d3d12_probe --complet`, avec et sans `--dxil` | exacts ; niveau 12_1, modèle de shaders 6.0 |
| `d3d12_window` 600 images | couleurs exactes ; même vitesse qu'avant |
| `d3d11_probe`, `d3d11_mapstress`, `vk_probe` | inchangés |

**Plantage à la fermeture d'un programme Direct3D 11 (corrigé).** Présent jusqu'à 1.0.0-alpha.3 : quand un programme se fermait en
plein dessin, DXMT détruisait ses pipelines pendant qu'un autre fil encodait encore les dernières images, et le processus 3D de ce
programme plantait sur le Mac (rapports `virgl_render_server`). Sans effet visible dans Windows, où le programme était déjà fermé.
DXMT attend maintenant la fin de l'encodage. `d3d11_close` reproduit le cas : 14 plantages en 20 fermetures avant, 0 en 40 après.
Même essai avec `d3d12_window` arrêté de force quatre fois : aucun plantage.

## 28l. Direct3D 12 : modèles de shaders jusqu'à 6.6, premiers vrais programmes

**Modèle 6.6 annoncé** (le plus haut que le pilote signé laisse passer). Ajouté dans le convertisseur de DXMT
(`scripts/lib/dxmt-d3d12-native.patch`) :

- opérations de vague (6.0 à 6.5), y compris sur 64 bits, `WaveMatch` et `WaveMultiPrefix*` ;
- opérations 16 bits natives (6.2), produits scalaires compacts (6.4), octets compactés, `IsHelperLane` et `WaveSize(32)` (6.6) ;
- **accès direct aux tas** (`ResourceDescriptorHeap`, `SamplerDescriptorHeap`) : l'adresse des deux tas suit les paramètres de la
  signature racine ; niveau de liaison des ressources 3 ;
- **dérivées et `Sample` dans un shader de calcul** : Metal range les fils d'un groupe par lignes, Direct3D par carrés de 2x2. Les
  numéros de fil sont donc réattribués quand un shader s'en sert.

Autres corrections, trouvées avec de vrais programmes :

- **Tas partagés entre l'invité et l'hôte** (`dxmt_open_existing_heap_from_fd`) : Godot en a besoin.
- **Attributs de sommets** : les shaders produits par Mesa déclarent un masque d'usage trop étroit, seule la composante x était lue et
  les objets restaient invisibles.
- **Présentation « blt »** : les programmes Direct3D d'avant 2015 affichaient une fenêtre noire. Le pilote Windows copie alors l'image
  par un petit jeu de commandes virgl, que `fv-vmm` exécute maintenant en Rust (`crates/fv-vmm/src/dev/gpu_blt.rs`), sans OpenGL.

`d3d12_models` exécute dans Windows des shaders de calcul qui vérifient eux-mêmes leurs résultats. Sources :
`guest/fv-3d-tools/shaders`, à compiler avec DXC, le compilateur de Microsoft :
`dxc -T cs_6_6 -E main -Fo tas.6_6.dxil tas.6_6.hlsl` (ajouter `-enable-16bit-types` pour `demi` et `produits`).

| Programme (VM Windows jetable, pilote signé, 1280x720) | Résultat |
|---|---|
| `d3d12_models` : 8 shaders, modèles 6.0 à 6.6 | tous exacts |
| `d3d12_probe --complet`, avec et sans `--dxil` ; `d3d12_window` | exacts |
| `d3d11_window` : 4 modes de présentation relus à l'écran | exacts |
| Godot 4.8 (ARM, Direct3D 12, Forward+) | image correcte, 38 images/s |
| Unigine Valley 1.0 (x86 émulé, Direct3D 11, qualité haute) | image correcte, 36 à 39 images/s |
| Paint.NET 5.2.1 (ARM) | interface accélérée, ouvre et affiche des images |
| Blender 5.3.1 (ARM) | **refuse de démarrer** : il demande OpenGL 4.3 ou un Vulkan complet (avec le pack de Microsoft : § 28n) |

Limites : pas de shaders de maillage, de lancer de rayons, d'atomiques 64 bits ni de coordonnées barycentriques (annoncés absents ; les shaders de maillage et une partie des atomiques sont venus à l'étape 31) ;
`CalculateLevelOfDetail` refusé dans un shader de calcul. Pas d'OpenGL dans Windows, et le Vulkan du pilote signé ne sait pas afficher
dans une fenêtre (`VK_KHR_swapchain` absent). Aucun jeu commercial essayé.

## 28m. Audit de sécurité, bacs à sable, horloge après une reprise

Relecture du code qui traite ce que la VM envoie : 3D (virglrenderer, Neptune, DXMT), USB, copie d'écran, dossiers partagés,
instantanés, mises à jour, fabrication sur GitHub.

**Bacs à sable (Seatbelt).** Deux profils, posés par le programme lui-même :

- **Moteur** (`crates/fv-vmm/src/sandbox.rs`), juste avant le premier départ des processeurs : aucun lancement de programme (sauf
  `fv-smbd`, qui hérite du profil, et `authopen`, la demande d'accord de macOS pour un disque USB), aucun accès aux clés, trousseaux,
  courriels et navigateurs, aucune écriture là où macOS ou le terminal lancent des programmes. Un dossier partagé qui contient ces
  endroits les voit donc refusés. S'il ne peut pas être posé : signalé au journal, la VM démarre quand même.
- **Processus 3D** (`server/render_sandbox.c`, dans `virgl-venus-hvf.patch`) : ni réseau, ni fichiers de l'utilisateur, ni autre
  programme. S'il ne peut pas être posé, le processus refuse de travailler.

**Défauts corrigés**

| Où | Défaut |
|---|---|
| Direct3D 12 (DXMT) | les poignées de descripteurs rendues à la VM étaient des adresses mémoire du Mac, relues sans contrôle : ce sont maintenant des numéros vérifiés dans une table |
| Direct3D 12 | copies de descripteurs et de tampons sans borne ; mémoire des arguments débordée par une grosse liste de commandes (vrai défaut aussi pour un jeu lourd) ; boucle sans fin sur une vue de profondeur vide |
| Shaders et signatures racine | longueurs annoncées par le fichier crues sans être comparées à la taille reçue |
| Neptune | mise en correspondance et mise à jour d'une ressource bornées par la taille réelle de l'objet, plus par ce que dit la VM ; correspondance oubliée quand l'objet disparaît |
| virglrenderer | mémoire partagée : seuls les objets que macOS interdit de raccourcir sont acceptés d'un processus 3D |
| USB | appareil débranché encore joignable ; anneau de commandes sans fin ; transferts d'un canal abandonné impossibles à annuler ; clé APFS vue comme éjectée alors que son volume était monté |
| Copie d'écran 3D | travail par commande plafonné |
| Reprise d'un instantané ou d'une VM suspendue (Linux) | un dossier retiré ou passé en lecture seule depuis redevenait accessible comme avant : les réglages actuels décident |
| Mises à jour | image téléchargée par `fvctl` marquée comme venant d'Internet ; liens des notes de version limités à GitHub |
| PCI, virtio | une écriture dans la configuration étendue arrêtait le moteur ; des descripteurs superposés occupaient un processeur sans fin |
| Réseau partagé (NAT) | une VM qui prenait l'adresse IP d'une autre recevait ses réponses : elles vont maintenant à la carte qui a ouvert l'échange |
| Tunnel sur un pont | l'adresse annoncée par la VM pouvait être celle du Mac ou du routeur : refusée |
| Pare-feu, noms | trames à étiquette VLAN non filtrées ; noms `wpad` et `isatap` qu'une VM pouvait prendre pour attirer le trafic des autres |
| Cohérence | nombre de fenêtres et d'icônes, format et taille des images : bornés avant d'atteindre macOS |
| Agent | file d'attente du relais bornée en octets ; sous Windows, seul un programme du dossier de l'agent peut être l'assistant, et il ne peut plus se faire passer pour le service |
| `fv-smbd` | un renommage pouvait écraser un lien symbolique du Mac |
| Rapport de diagnostic | chemins `/home`, `/tmp` et mots de passe au format JSON masqués |
| Fabrication | une version étiquetée ne reprend rien du cache ; révision de LLVM vérifiée |

**Horloge après une reprise (défaut ancien).** À la reprise, chaque processeur virtuel recalculait le décalage de son compteur à
son propre instant : quelques microsecondes d'écart entre eux, pour toujours. Linux lit une petite durée négative comme un bond immense ;
`systemd` croyait ses services bloqués et les tuait, parfois plusieurs minutes après. Le décalage est maintenant unique. Mesure
(400 000 lectures en changeant de processeur à chaque fois) : 199 768 retours en arrière avant, 0 après, aucun service tué.

**ACPI.** Processeurs déclarés (`ACPI0007`) et interface de présence physique du TPM (PPI 1.3) : plus d'erreur « TPM 15 » à chaque
démarrage de Windows, `Get-Tpm` répond.

| Essai (VM jetables) | Résultat |
|---|---|
| `d3d11_probe`, `d3d11_mapstress`, `d3d11_close`, `d3d11_window`, `d3d12_probe --complet`, `d3d12_window`, `d3d12_models`, `vk_probe` | exacts |
| Godot 4.8 (Direct3D 12) | 38 images/s, comme avant |
| Windows : dossier partagé (lecture, écriture, 200 Mo), micro, redémarrage | OK |
| Ubuntu : bureau 3D, dossier partagé, suspension et reprise (deux fois), instantané à chaud | OK |
| Ubuntu suspendu, dossier retiré, reprise | dossier absent |

**Restent** : durée de vie de certains objets Direct3D 12 confiée au programme de la VM, comme le veut l'API (une faute reste
enfermée dans le processus 3D). Sur un pont, une VM peut encore annoncer l'adresse d'une autre machine du réseau local. La suite de
l'audit est au § 28n.

## 28n. Fin de l'audit, OpenGL de Linux isolé, assistant réseau

**OpenGL de Linux dans son propre processus** (`crates/fv-vmm/src/glproc.rs`). `vrend` décode en C des commandes et des shaders
écrits par l'invité ; il tournait dans le processus de la machine. `fv-vmm` se relance maintenant lui-même (`--gl-server`), une fois
par VM, avec un bac à sable aussi strict que celui des processus Direct3D : ni réseau, ni programme, ni fichier de l'utilisateur.

- Commandes sur une prise Unix, en messages de mots de 32 bits. Celles qui ne rendent rien (tampons de commandes, clôtures)
  ne sont pas attendues. Celles dont dépend la mémoire de l'invité le sont : au retour d'un détachement, le moteur ne touche plus
  aux pages, que l'invité peut réutiliser.
- La RAM de ces VM est un segment partagé sans nom, que le moteur projette : il en a besoin pour les transferts. Les pixels de l'écran
  reviennent par un second segment, les blobs de Vulkan par passage de descripteur (taille vérifiée).
- La machine ne croit rien de ce que répond le moteur : ni tailles, ni adresses. S'il s'arrête, les clôtures en attente sont
  rendues et l'invité continue sans 3D ; avant, toute la VM tombait.
- Windows est inchangé : sans OpenGL, la bibliothèque ne fait que relayer vers des processus déjà isolés.

| Mesure (Ubuntu 26.04, `glmark2`) | Dans le moteur | Isolé |
|---|---|---|
| Score hors écran, 1280x720 | 2249 | 2352 |
| `desktop` plein écran, 1920x1080 (3 mesures) | 735 à 1029 images/s | 466 à 766 images/s |
| `build` plein écran (3 mesures) | 3291 à 3736 images/s | 2707 à 3151 images/s |

Hors écran, l'écart est dans le bruit. À l'écran, chaque image coûte des allers-retours en plus : environ un quart d'images en moins,
très au-dessus de ce qu'un écran affiche.

**Défauts corrigés**

| Où | Défaut |
|---|---|
| Direct3D 11 (DXMT) | tailles de textures, couches et niveaux non bornés ; numéros de registres des shaders et des entrées utilisés comme indices sans contrôle ; vues et copies hors de la ressource ; valeurs d'énumération hors des tables |
| Neptune | taille d'une boîte de copie mal calculée pour un tampon ou un format rare |
| Dossier partagé | un dossier qui contient les données de Ferrovisor laissait la VM changer ses propres réglages (partages, micro) ou les disques des autres : elles sont cachées, et leurs dossiers parents ne peuvent pas être déplacés. Samba ne sait pas le faire : un tel dossier y est refusé |
| Reprise d'une VM suspendue ou d'un instantané | un micro coupé depuis se rallumait : la reprise est refusée tant qu'il n'est pas réactivé |
| État enregistré | écran, curseur et files virtio relus sans vérifier leurs tailles |
| Agents | les commandes lancées depuis le Mac étaient écrites en clair dans le journal de l'invité (elles peuvent contenir un secret) : seule leur longueur l'est ; après un changement d'utilisateur, l'assistant de l'ancienne session ne reçoit plus rien ; fichiers de réglages lus sans suivre un tube |

**Assistant réseau** : il ne reconnaît plus Ferrovisor à son nom mais à l'empreinte de sa signature. Voir `phase-15e.md`, § 3.
**À réinstaller une fois par version de l'app.**

| Essai (VM jetables) | Résultat |
|---|---|
| Windows : `d3d11_probe`, `d3d11_window`, `d3d11_close`, `d3d12_probe --complet`, `d3d12_window`, `vk_probe` | exacts |
| Ubuntu et Kali en 3D : bureau, `glxinfo` accéléré, `vkcube` (Kali) | OK |
| Redémarrage de l'invité, puis arrêt forcé du processus OpenGL | la VM continue, s'arrête proprement, aucun processus laissé |
| `~/Library/Application Support` partagé : Ubuntu (virtio-fs) et Windows (`fv-smbd`) | données de Ferrovisor refusées |
| Ubuntu sans 3D : suspension et reprise | OK, à l'heure |

**Blender 5.3.1 (ARM) avec le pack « OpenCL, OpenGL & Vulkan Compatibility Pack » de Microsoft** (1.2608.3.0, gratuit, Store). Le pack
traduit OpenGL en Direct3D 12, que Ferrovisor accélère : Blender voit une carte OpenGL 4.6.

| Lancement | Résultat |
|---|---|
| Normal | fenêtre vide, puis plantage dans `OpenGLOn12.dll` au dessin de la scène (2 essais sur 2) ; cause non trouvée |
| `--debug-gpu-force-workarounds` | interface et scène exactes ; vue 3D à 2,3 images/s (solide) et 1,9 (matériaux), fenêtre 1600x1000 ; rendu EEVEE 960x540 en 41 s |
| `--gpu-backend vulkan` | aucune carte acceptée (Venus : ni `VK_KHR_swapchain` ni geometry shaders ; pack : pas de « dual source blending ») ; retour à OpenGL |

Trop lent pour travailler (amélioré ensuite : § 28o). Pendant le dessin, Blender n'utilise qu'un quart de cœur et le processus 3D attend presque tout le temps :
la piste est l'attente entre les deux, pas la puissance de la carte.

**Restent** : à la fermeture, `vkcube` s'arrête parfois sur une erreur de Venus, avec l'ancien moteur comme avec le nouveau (corrigé en 28p). Non relus :
présentation (DXGI), contextes différés, tessellation et vidéo de Direct3D 11. Dans Direct3D 12 et 11, certains décalages lus par la
carte graphique elle-même ne sont pas vérifiés : ils restent dans la mémoire du processus 3D de la VM.

## 28o. Des réponses 3D plus rapides sous Windows

Une trace des silences entre Blender et le moteur 3D a montré deux trous : 27 ms à chaque petite texture partagée, 10 à 46 ms à
chaque fin de travail, alors que la carte avait fini. La cause était dans `fv-vmm` : le fil qui traite les commandes recopiait
l'écran de la VM (37 Mo en 3840x2400) **avant** de rendre ses réponses. Il y passait 71 % de son temps.

- L'écran est recopié par son propre fil (`crates/fv-vmm/src/dev/scanout.rs`) : toutes les 16 ms, ou au changement d'image.
- Les réponses partent dès que les commandes sont traitées.

Tous les programmes 3D de Windows passent par ce chemin ; seul Blender a été mesuré.

| Blender 5.3.1, fenêtre 1600x1000, écran 3840x2400 | Avant | Après |
|---|---|---|
| Vue solide | 2,3 images/s | 14,9 images/s |
| Vue matériaux | 1,9 image/s | 10,8 images/s |
| Rendu EEVEE 960x540 (premier rendu de la séance) | 41 s | 18 s |

Vérifié : `d3d11_probe`, `d3d11_window`, `d3d11_close`, `d3d12_window`, `d3d12_probe --complet`, bureau Ubuntu en 3D.

**Restent** : le pilote Windows dort au moins 1 ms à chaque réponse attendue ; il est signé, donc pas modifiable ici. Sans
`--debug-gpu-force-workarounds`, Blender plante toujours dans `OpenGLOn12.dll`, à la même adresse.

## 28p. Vulkan dans une fenêtre sous Linux

`vkcube` ne plantait pas « parfois à la fermeture » : avec la carte Venus, il plantait à chaque lancement (10 sur 10), et sa
fenêtre restait noire. Les essais réussis notés plus haut utilisaient sans doute `llvmpipe`, choisi quand le compte n'a pas accès
à `/dev/dri/renderD128`. Trois causes, corrigées dans `scripts/lib/virgl-venus-hvf.patch` :

1. la mémoire des images de fenêtre est demandée dans un type réservé à la carte, que MoltenVK ne sait pas importer. Un type
   importable qui a au moins les mêmes propriétés la remplace, sauf pour la mémoire dédiée à une image ;
2. Linux réserve la mémoire sans attendre la réponse, puis la libère si une étape échoue. Libérer une mémoire qui n'a jamais
   existé arrêtait tout le contexte ; c'est maintenant sans effet ;
3. le bureau reçoit l'image par `PIPE_RESOURCE_SET_TYPE`, qui n'était prévu qu'avec EGL. Avec l'OpenGL d'Apple (CGL), l'image
   était refusée. Elle est maintenant recopiée depuis la mémoire partagée, au plus une fois par envoi de commandes. Les dimensions
   données par la VM sont comparées à la taille réelle de cette mémoire.

Kali (Xfce, X11), Apple M5 : 10 lancements sur 10 réussis, cube affiché ; trois fenêtres de tailles différentes ensemble ; arrêt
forcé d'un cube sans effet sur le bureau ; modes de présentation 0 et 1 : environ 1 000 images/s, modes 2 et 3 : 59 images/s.
Limites : Wayland non essayé ; ce que le bureau dessinerait lui-même dans une telle image serait perdu.

## 28q. Direct3D 11 : fin de la relecture, instantané avec la 3D

**Moteur 3D** (`scripts/lib/dxmt-d3d12-native.patch`). La relecture couvre maintenant la présentation, les contextes différés, la
tessellation et la vidéo. Corrigé :

- un dessin direct puis indexé (ou un index de 16 puis de 32 bits) avec les mêmes shaders de tessellation ou de géométrie gardait
  l'ancienne façon de lire les sommets : le second dessin n'apparaissait pas ;
- un patch de tessellation incomplet, ou sans point de contrôle, n'est plus envoyé à la carte ; les tailles sont calculées sur
  64 bits ;
- une liste de commandes terminée avec une requête ouverte relisait de la mémoire déjà libérée ;
- un événement placé dans une liste pouvait être signalé avant la fin du travail de cette liste ;
- une vingtaine d'appels non pris en charge arrêtaient le programme : ils renvoient une erreur ou sont ignorés.

Nouvelle sonde `d3d11_lists` (15 essais) : 2 ratés avec l'ancien moteur, 0 avec le nouveau. Les autres sondes passent toujours.

**Restent** : pas de décodage vidéo par la carte ; une liste jouée dans une autre liste est ignorée ; pas de sortie en lignes ou en
points de la tessellation, ni de geometry shader ou de « stream output » après elle.

**Mesures** (Apple M5, VM à 4 cœurs, fenêtre 1600x900 ; les anciennes valeurs de Valley viennent d'une fenêtre 1280x720, donc
plus légère) :

| Programme | Versions précédentes | Maintenant |
|---|---|---|
| Unigine Valley 1.0 (x86 émulé, Direct3D 11, qualité haute, sans anticrénelage) | 36 à 39 images/s | 46 images/s |
| Godot 4.8 ARM (Direct3D 12, 400 objets, ombres, 12 lumières) | non mesuré avec cette scène | 212 à 222 images/s |

Godot occupe la carte graphique du Mac à 99 % ; Valley à 40 % environ : l'attente entre la VM et le moteur 3D y est négligeable, le
frein probable est l'émulation x86 de Windows. Les valeurs de Valley sont lues à l'écran, à un seul endroit du parcours.

**Instantané d'une VM en 3D, sans l'arrêter.** La mémoire d'une VM en 3D ne peut pas être enregistrée : les programmes de la VM
gardent des adresses propres à la carte graphique, qui changent à la reprise. À la place, `fvctl snapshot <vm> take <nom>
--disk-only` (ou « Disque seul, sans arrêter la VM » dans l'app) demande au système d'écrire ses données en attente, met la VM en
pause, copie le disque, l'UEFI et le TPM, puis la relance. Au retour, le système démarre comme après une coupure de courant.

- Windows, Godot en marche : 3,5 s en tout, image figée 0,18 s ; retour, fichier d'origine retrouvé, `chkdsk` sans problème ;
- Ubuntu en 3D : retour, fichier d'origine retrouvé, aucun service en échec.

« Suspendre » reste impossible avec la 3D ; « Pause » fonctionne.

## 28r. Révision complète du code

Relecture du moteur, du cœur, du réseau, des partages, de l'application et des agents, puis essais dans de vraies VM.

**Ce que ça change pour l'utilisateur :**

- **Disque du Mac plein** : la VM se met en pause au lieu de voir ses écritures échouer. Place libérée, « Reprendre » et tout
  continue. Essai : 2,5 Go écrits par Linux sur un petit volume rempli en cours de route, somme de contrôle identique, aucune erreur
  dans le système.
- **Instantanés et suspensions** : une coupure pendant l'opération ne laisse plus d'état intermédiaire. Essai : moteur tué pendant
  une suspension, Windows redémarre avec ses fichiers.
- **Un seul moteur par disque** : un verrou empêche deux moteurs d'écrire dans la même image.
- **Connexions longues** : une connexion TCP sans trafic est gardée 2 h (10 min avant), puis fermée proprement.
- **Résolveur DNS** : suivi quand le Mac change de réseau.
- **Dossier partagé Windows** : les verrous de fichiers et le partage exclusif sont respectés, comme sur un serveur Windows (Office,
  bases de données).
- **Dossier partagé Linux** : un fichier lent du Mac ne fige plus la VM.
- **Application** : les erreurs s'affichent toujours sur la fenêtre regardée ; quitter pendant un clone ou un instantané demande
  confirmation ; un gros fichier glissé vers le Finder n'est plus effacé avant la fin de la copie.

**Au repos** (Mac M5, processeur d'un seul cœur = 100 %) :

| Mesure | Avant | Maintenant |
|---|---|---|
| Windows 11 en 3D, bureau immobile | 13 à 40 % | 4 à 8 % |
| dont copie de l'écran 3D | 11 % | 1 % |
| Ubuntu en 3D | non mesuré | 2,6 % |
| Démon réseau | non mesuré | 0,1 % |
| Application ouverte (barre des menus) | non mesuré | 0,3 % |
| Agent dans Windows | non mesuré | 0,2 % |

**Débits** (VM Windows, NAT) : redirection de port 830 à 1020 Mo/s vers la VM, 325 à 360 Mo/s au retour ; dossier partagé 300 Mo écrits
en 1 à 1,4 s et relus en 1 à 1,3 s ; 300 petits fichiers en 0,3 s. Ubuntu, virtio-fs : 1 000 petits fichiers en 0,17 s.

**Limites connues :** aucune sur les verrous depuis le § 28y.

**Durcissement issu de la relecture :** le bac à sable du moteur protège aussi les dossiers qui contiennent des secrets contre un
renommage, et la cible des secrets qui sont des liens ; filtres de capture, requêtes au démon réseau et réponses SMB composées bornés ;
génération des clés Secure Boot sous verrou ; variables UEFI d'une mise à jour interrompue conservées ; accès PCI de 64 bits corrects ;
outils Python de la construction de la pile 3D figés par somme de contrôle. Interface : confirmation avant d'effacer des règles de
pare-feu saisies à la main ou un tunnel, capture précédente gardée si l'enregistrement est annulé, fenêtres masquées au repos, relais du
Dock qui ne bloquent plus la fermeture de session.

## 28s. Avant la bêta : disque et téléchargements

**Disque virtuel** (`dev/nvme.rs`). Le fil d'E/S traite une commande à la fois ; il attendait aussi les vidages (`F_FULLFSYNC`, environ
4 ms sur ce Mac), et tout le reste avec lui. Un second fil s'en charge, un seul vidage sert toutes les demandes déjà reçues. Windows 11,
4 lectures de 4 Kio en parallèle, sans cache, deux passages de 4 s :

| Pendant la mesure | Avant | Maintenant |
|---|---|---|
| rien d'autre | 27 500 à 42 100 lectures/s | 20 300 à 38 600 lectures/s |
| 1 programme enregistre en continu | 2 900 à 3 100 lectures/s | 17 700 à 23 600 lectures/s |
| 4 programmes enregistrent | 1 400 à 1 500 lectures/s | 23 300 à 42 300 lectures/s |
| enregistrements garantis, 4 programmes | 370 à 380 par seconde | 480 à 490 par seconde |

La première ligne ne passe pas par le code changé : l'écart est la variation d'un passage à l'autre.

**Écritures garanties (FUA)** : le drapeau était ignoré. Après une coupure de courant du Mac, une écriture annoncée comme garantie pouvait
manquer. Il est maintenant respecté. Démarrage de Windows jusqu'à l'agent, quatre
essais alternés : 9,2 à 9,5 s avant, 9,6 à 9,9 s maintenant. L'écart vient sans doute de ces attentes (cause non mesurée).

Essais sous Ubuntu, 2 à 4 programmes qui enregistrent sans arrêt : moteur tué, instantané à chaud puis retour, disque du Mac plein puis
libéré. Aucun enregistrement garanti perdu, aucune erreur du système. Une vraie coupure de courant n'a pas été essayée.

**Téléchargements** : un passage est limité à 30 s et seuls trois étaient permis par serveur ; une grosse image n'arrivait donc pas au bout
sur une connexion lente. Un passage qui avance ne compte plus.

**Installation automatique en échec ou interrompue** : « Reprendre », « Installer à la main » et même « Démarrer » (après 1 Gio écrit,
sans agent vu) vident le disque. L'app et `fvctl` demandent maintenant confirmation ; la règle est dans le cœur
(`Manager::start_erases_disk`). Ces dialogues n'ont pas encore été essayés à l'écran.

**App** : un échec de copie de fichiers est affiché ; moins de travail quand une fenêtre est masquée ; environ 400 lignes sans aucun appel
retirées (exports UniFFI et restes de l'ancien moteur).

**Réseau** : envoi depuis la VM 460 à 535 Mo/s, réception 760 à 1 120 Mo/s (Ubuntu, NAT). L'envoi se fait paquet par paquet ; le grouper
(TSO) demanderait de revoir le démon, laissé pour après la bêta.

## 28t. Menus de l'app et essais de la bêta

**Menus** (`app/Sources/Ferrovisor/Menus.swift`), un sujet par menu :

| Menu | Contenu |
|---|---|
| Ferrovisor | recherche de version, Réglages… (⌘,) : icône de la barre des menus, recherche quotidienne |
| Fichier | nouvelle machine |
| Présentation | Cohérence, plein écran |
| Machine | nom de la VM visée, puis marche et arrêt, instantanés et clone, matériel, suppression |
| Fenêtre | machines virtuelles, réseaux, topologie |
| Aide | documentation, nouveautés, signalement, diagnostic, licences |

Avant, « Machine » était presque vide sans écran ouvert et ne disait pas quelle VM il visait. Les confirmations (suppression, arrêt
forcé, matériel) sont maintenant liées à un nom de VM, pas à la fiche affichée. Réseaux et Topologie sont des fenêtres uniques : chaque
clic en ouvrait une nouvelle.

**Instantané « disque seul » de Windows** : l'écriture des données en attente passait par PowerShell, qui met 40 à 45 s juste après le
démarrage ; au-delà de 30 s elle était abandonnée avec une simple ligne de journal. `fsutil volume flush` met 3,5 s au même moment
(deux démarrages). Une fois Windows au repos, l'instantané entier prenait déjà 1 s.

**Arrêt refusé** : Ubuntu bloque l'extinction pendant ses mises à jour automatiques. Le menu « Machine » n'en disait rien ; il passe
maintenant par l'arrêt suivi, comme la fiche. Le message d'échec ne conseille plus `--force`.

**Essais faits sur la bêta 1** : mise à jour depuis l'alpha 1 (agent compris), fichier de 2,3 Go dans les deux sens par glisser simulé
(contenu identique ; Windows vers Mac en 70 s), instantané « disque seul » avec la 3D et retour, réseaux, pare-feu, capture, abandon d'un
état suspendu fenêtre principale fermée. Tunnel non essayé (`cloudflared` absent).

**Micro muet** : l'accord de macOS n'était demandé qu'en cochant « Micro ». S'il manquait ensuite (app mise à jour, réglage fait par
`fvctl`), la VM enregistrait du silence sans rien dire. L'app le vérifie maintenant après chaque démarrage d'une VM dont le micro est
activé, et prévient une fois en cas de refus.

**Aussi essayé** : Cohérence (entrée, sortie, app quittée pendant le mode : Windows retrouve son bureau), manette DualSense reconnue par
Windows, sondes Direct3D 11 et 12. Glisser à la
souris d'un fichier de 2,2 Go de Windows vers le Finder, contenu identique. Micro autorisé : Windows reçoit un son, mais très faible, le
volume d'entrée du Mac étant à 0 ; voix intelligible non vérifiée.

## 28u. Petits défauts restants

| Défaut | Correction |
|---|---|
| L'app et `fvctl` changeant deux réglages d'une même VM au même instant : l'un des deux était perdu (pareil pour les réseaux et les tunnels) | verrou tenu de la lecture à l'écriture (`fv-net/src/editlock.rs`), 10 s d'attente au plus |
| Image système ou mise à jour abîmée dans le cache : refusée à chaque fois, jusqu'à une suppression à la main | retéléchargée ; l'ancien fichier n'est remplacé qu'une fois le nouveau vérifié |
| Réseau que macOS met trop longtemps à ouvrir : l'interface ouverte après l'abandon restait ouverte jusqu'à l'arrêt de l'assistant | refermée dès qu'elle répond |
| `fvctl` hors terminal : « utilisez --yes » sans dire ce qui serait effacé | la question est affichée |

**Débit de Windows vers le Mac**, données aléatoires, contenu vérifié : 1 Go à 150-163 Mo/s ; 2,3 Go à 109 Mo/s, puis 119 Mo/s juste après
un démarrage et 163 Mo/s à la seconde copie. Les 33 Mo/s relevés pendant les essais de la bêta 1 n'ont pas été reproduits : rien de changé.

**Fermeture de session pendant la Cohérence** (bêta 2, essai réel) : la session se ferme normalement, Windows retrouve aussitôt sa barre
des tâches et ses pointeurs, la VM continue de tourner et l'app la retrouve à la session suivante, en affichage normal.

## 28v. Éteindre le Mac avec des VM en marche

Jusqu'ici, éteindre ou redémarrer le Mac coupait les VM comme une panne de courant. L'app retient maintenant l'extinction, éteint toutes
les VM en même temps (une VM en pause reprend d'abord), puis laisse le Mac continuer. macOS donne la raison de la demande de quitter
(`kAEQuitReason`) : une simple fermeture de session laisse toujours les VM en marche. « Ne pas éteindre le Mac » annule ; les VM à qui
l'arrêt a déjà été demandé s'éteignent quand même. Si une VM ne s'éteint pas en 70 s environ, l'app demande quoi faire.

**Limites** : l'app doit être ouverte (l'icône de la barre des menus suffit). macOS peut abandonner de lui-même une extinction qui attend
trop longtemps : le Mac reste alors allumé.

**Essayé** en envoyant à l'app la demande que macOS envoie : Windows et Ubuntu en pause éteints en 10 s ; annulation ; VM sans système,
alerte après 75 s ; fermeture de session et ⌘Q, VM toujours en marche. Vraie extinction du Mac non essayée.

## 28w. Grande batterie de tests

Clones jetables de Windows 11 et d'Ubuntu. **Sans défaut** : tests automatiques répétés trois fois (5 208 réussites, aucun échec
intermittent) ; 8 démarrages, 4 arrêts et 12 réglages simultanés ; moteur tué en pleine écriture (Windows et Ubuntu, disques sains) ;
moteur 3D tué en plein rendu (seul le programme concerné tombe) ; pause, suspension, instantanés à chaud ; 800 Mo aller-retour par le
dossier partagé et par le réseau, empreintes identiques ; pare-feu, câble, latence, pertes et débit changés à chaud ; 25 cycles
démarrage/arrêt et une minute de charge mêlée, sans fuite.

**Corrigé** :

- Dossier partagé de Windows : les fichiers du Mac dont le nom contient `: ? * < > " | \`, ou finit par un point ou un espace, étaient
  invisibles. Ils passent par la correspondance standard de macOS (zone privée d'Unicode, U+F001 à U+F029).
- Accents perdus dans la sortie des commandes lancées dans Windows (page de code de la console).
- Une VM pouvait s'appeler « espace », ou avoir 1 Mio de mémoire.
- Messages : numéro de carte réseau décalé d'un cran, JSON brut pour une touche inconnue, « 0×0 » pour une résolution refusée,
  confirmation demandée pour un instantané inexistant, « opération d'instantané » pour un simple démarrage.

**Limites** : `CON`, `NUL`… restent refusés par Windows lui-même. Fenêtres de l'app non essayées ce
jour-là (Mac verrouillé).

## 28x. Dossier partagé de Windows : actualisation automatique

`fv-smbd` gère `CHANGE_NOTIFY` (`notify.rs`) : un fichier ajouté, modifié, renommé ou supprimé sur le Mac apparaît seul dans
l'Explorateur. Les changements viennent de FSEvents (`fsevents.rs`), sous-dossiers compris ; la demande de Windows reste en attente
sans bloquer les autres, et les changements arrivés entre deux demandes sont gardés (512 par dossier, puis relecture demandée). Les
dossiers cachés de Ferrovisor et les liens symboliques ne sont jamais annoncés.

**Essayé** dans Windows 11 : `FileSystemWatcher` reçoit création, modification, suppression, renommage et sous-dossiers en moins de
0,5 s ; 200 fichiers d'un coup, 200 annoncés ; l'Explorateur ouvert se met à jour sans F5.

**Limites** : un renommage est annoncé comme une suppression puis une création. Une liste que Windows garde en mémoire (une dizaine de
secondes) peut dater d'avant l'ouverture de la fenêtre, jusqu'au changement suivant.

## 28y. Petites corrections restantes

- **Verrous du dossier partagé Windows** : un programme qui attend une plage tenue par un autre la reçoit dès qu'elle est rendue, comme
  sur un serveur Windows. Une demande de plusieurs plages à la fois échoue toujours tout de suite.
- **Assistant réseau** : chaque demande est contrôlée par son propre fil (16 au plus) ; un client lent ne retarde plus les autres.
- **Capture d'une carte en pont** : les tampons des trames sont réutilisés.
- **Liste des VM de l'app** : la sélection ne change plus pendant que la liste applique ses lignes (avertissement d'AppKit).
