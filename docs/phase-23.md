# Étape 23 : essais de l'app installée et corrections

Essais faits le 2026-12-22 avec l'app copiée depuis l'image disque dans Applications, sur des clones de VM de test (Mac M5,
16 Go). Les VM de travail n'ont pas été touchées.

## 1. Défaut sérieux corrigé : deux mises à jour de l'agent en même temps

L'app met à jour l'agent invité dès sa connexion ; `fvctl agent VM update` aussi. Le relais diffuse à l'agent les messages de
tous ses clients. Lancées dans la même seconde, les deux mises à jour donnaient ceci dans `service.log` (Windows) :

1. premier envoi reçu dans `fv-agent.new`, validation demandée ;
2. second envoi : `fv-agent.new` est rouvert et vidé, pendant la mise en place du premier ;
3. `fv-agent.new` prend la place de `fv-agent.exe` : l'exécutable installé est incomplet, le service ne démarre plus, même après
   un redémarrage de Windows.

Corrections :

- **Mac** (`crates/fv-core/src/agent_update_lock.rs`) : `flock` sur `run/agent-update.lock`, un seul envoi à la fois par VM,
  tous programmes confondus. Celui qui a attendu constate que la version vient d'être installée et ne renvoie rien. Cela protège
  aussi les VM dont l'agent est ancien.
- **Agents Windows et Linux** : pendant la mise en place, tout nouvel envoi est ignoré.

Vérifié sur un clone neuf avec l'ancien agent 0.1.0 : quatre `fvctl agent update` simultanés, un seul envoi, quatre réussites,
agent joignable ensuite. Le blocage dans les agents n'a pas été rejoué sur une VM (le verrou du Mac empêche d'y arriver).

Réparer un agent déjà abîmé : `Installer.cmd` du média des outils, dans Windows.

## 2. Autres corrections

- Icône de l'app ; textes de la fiche affichés en entier ; conseil d'ouverture « Ouvrir quand même ».
- Menu Machine : « Arrêter la VM », « Redémarrer la VM » (et non « Windows »).
- Secure Boot : texte valable aussi pour Linux. Écran invité : « taille réglable ».
- Instantanés : message court quand la 3D empêche l'instantané avec la mémoire ; plus de texte de suppression affiché en permanence.

## 3. Résultats

| Essai | Résultat |
|---|---|
| Ubuntu, Kali : démarrage, dossier partagé (accents, copie comparée) | OK |
| Ubuntu, Kali : 3D (`eglinfo`) | `virgl (Apple M5)`, OpenGL 4.1 |
| Ubuntu : instantané à froid puis retour | OK |
| Kali : résolution à chaud, dès le démarrage | OK (4 sur 4) |
| Windows : TPM, BitLocker (chiffré, protégé, redémarrage sans clé) | OK |
| Windows : `Z:` vers `C:`, 1 Gio | 121 Mo/s |
| Windows : `C:` vers `Z:`, 1 Gio | 337 Mo/s |
| Windows : dépôt de fichier, résolution à chaud | OK |
| Windows : 3D (`d3d11_probe`, `vk_probe`) | niveau 11_0, triangle Vulkan OK |
| Interface : fiche, réglages, réseaux, carte, capture, instantanés, création, écran | OK |

Limites observées :

- Un jeu en plein écran sur le Mac fait passer toutes les autres apps en priorité basse : copies Windows à 20 à 51 Mo/s pendant ce
  temps, et un changement de résolution ignoré une fois par Kali (non reproduit ensuite).
- Le mode Cohérence s'active et se désactive par `fvctl` ; son affichage n'a pas été contrôlé dans cette série.

## 23c : écran noir en 3D quand l'app est lancée depuis le Finder

**Constat.** Une VM Windows en 3D (`virgl`) devient noire à l'activation de la Cohérence, avec « l'agent Windows n'a pas
répondu ». Une app lancée par le Finder donne 256 descripteurs de fichiers à ses enfants, et la 3D de Windows en ouvre
un par surface partagée. À 256, `fv-vmm` ne peut plus créer de surface (`création du blob … : -1`) et les processus de
rendu s'arrêtent en boucle. Les essais précédents partaient d'un terminal, dont la limite est bien plus haute.

**Correction.** `fv-vmm` relève la limite au tout début de `main` (les processus de rendu en héritent) ; `fv-netd` aussi,
car il ouvre un descripteur par connexion. La fonction existait dans `fv-fspass`, mais ne servait qu'aux dossiers partagés.

**Mesures**, sur un clone, limite du lanceur fixée à 256 :

| Version | Charge | Plus grand descripteur | Surfaces refusées | Arrêts du rendu | Agent |
|---|---|---|---|---|---|
| avant | 6 programmes | 255 | 8 | 3 | ne répond plus |
| après | 6 programmes | 246 | 0 | 0 | répond |
| après | 18 lancements | 302 | 0 | 0 | répond |
| après | 18 lancements + Cohérence (`fvctl`) | 302 | 0 | 0 | répond |

**Non vérifié :** l'affichage des fenêtres sur le bureau du Mac en Cohérence (essai par `fvctl` seulement), et `fv-netd`
au-delà de 256 connexions. Deux VM Windows en 3D à la fois saturent la mémoire d'un Mac de 16 Go.

## 23d : glisser-déposer refusé après le démarrage (« MountTransfer non reçu »)

**Constat.** Dépôt et collage de fichiers refusés sous Windows, alors que l'agent est connecté. Au démarrage, le service
de l'agent répond avant l'ouverture de la session : l'app lui envoie `MountShare` et `MountTransfer`, il refuse (aucune
session). L'assistant de la session s'annonce une seconde après, mais l'app n'envoyait qu'une demande par 10 s, et plus
aucun `Hello` ne suivait. Le dossier partagé `Z:` était touché de la même façon. Les commandes `fvctl` masquaient le
défaut : chacune ouvre un lien, donc provoque un nouveau `Hello`.

**Correction** (`crates/fv-core/src/agent.rs`). Une réponse d'échec lève l'attente de 10 s : le `Hello` suivant renvoie la
demande. Test ajouté, qui échoue sans la correction.

**Vérifié** sur un clone, avec un seul lien ouvert dès le démarrage : avant, une seule demande, perdue ; après, une
seconde demande arrive à l'assistant, le partage se connecte sans autre commande, et un dépôt par `fvctl` réussit.
**Validé par l'utilisateur** (22 décembre 2026) : le geste à la souris dans l'app.

**À améliorer.** Si le dossier du Mac choisi pour le partage n'existe plus, Windows affiche seulement « partage
introuvable (code 67) ».

## 23e : fichiers de Windows vers le Mac

**Cohérence.** Le glisser de Windows vers le Mac n'existait que dans la fenêtre de l'écran. Il est ajouté à la Cohérence :
- « Dehors » est tout ce qui n'est pas une fenêtre Windows. Les menus et l'image dessinée par Windows sous le pointeur
  ne comptent pas, et déplacer ou redimensionner une fenêtre n'est pas un glisser de fichier.
- La sonde part après 80 ms dehors ; le pointeur de Windows y reste au plus 350 ms, pour ne pas gêner une sélection ou
  une barre de défilement (`DragOutState`, Rust, testé).
- Si le pointeur revient sur une fenêtre Windows, le glisser de Windows reprend et dépose lui-même.

**Boîte d'envoi.** L'app la cherchait seulement dans l'ancien `smb.conf`. Sur une VM créée depuis `fv-smbd`, ce fichier
n'existe pas : tout envoi de Windows vers le Mac était refusé (« démarrée avant l'existence de la boîte d'envoi »).
Elle lit maintenant la configuration de `fv-smbd`, ou `smb.conf` à défaut.

**Vérifié** sur un clone, souris pilotée par la connexion d'affichage, Cohérence activée par `fvctl` : fichier reconnu en
0,17 s, exporté sur le Mac, et déposé par Windows quand la souris revient dans Windows.
**Validé ensuite dans l'app**, à la souris, en Cohérence et dans la fenêtre de l'écran.

**À revoir.** Juste après le démarrage, le premier accès de Windows au partage peut prendre une vingtaine de secondes.
`fvctl agent … drag-test` échoue dans ce cas : la cible abandonne avant le glisser simulé.

## 23f : curseur et fichiers déposés sous Linux

**Curseur invisible.** Linux confie son curseur à la carte graphique (file « curseur » de virtio-gpu) : il n'est pas dans
l'image. Le moteur ignorait ces commandes, et l'app masque le curseur du Mac pendant la capture : il ne restait rien.
- `fv-vmm` garde la forme (ressource 2D, ou texture relue en 3D) et l'envoie par le pseudo-encodage RFB « Cursor With
  Alpha » (-314), à chaque changement. `MOVE_CURSOR` suffit à la retrouver après une restauration.
- L'app l'affiche comme curseur du Mac, à l'échelle de l'image. Sans forme reçue, rien ne change.
- Il faut redémarrer la VM avec la nouvelle version pour en profiter.

**Fichiers déposés.** Ils arrivent sur le Bureau (`XDG_DESKTOP_DIR`, vrai dossier appartenant à l'utilisateur), ou dans
`~/Ferrovisor` s'il n'y en a pas. La barre de titre l'annonce (« a.txt copié sur le Bureau »). Le copier-coller de
fichiers passe toujours par `~/Ferrovisor`.

**Vérifié** sur un clone de Kali (Xfce), par la connexion d'affichage : flèche et barre de texte reçues, en 2D et en 3D ;
dépôts par `fvctl` sur le Bureau, sans écraser l'existant, et repli sans Bureau.
**Validé par l'utilisateur** sous Kali : curseur et dépôt à la souris dans l'app. **Non vérifié :** GNOME (Ubuntu, Debian, Fedora), qui
n'affiche pas toujours les fichiers du Bureau.

## 23g : dépôt refusé après une mise à jour de l'agent (« identifiants non reçus »)

**Constat.** Au premier démarrage de Kali avec une nouvelle version de l'app, tout dépôt est refusé. L'app envoie la
demande de partage à la connexion, puis met l'agent à jour ; l'agent relancé 2 s plus tard a tout oublié, et l'app ne
redemandait pas avant 10 s. Comme plus aucun `Hello` ne suivait, la demande était perdue jusqu'au redémarrage de la VM.

**Correction** (`crates/fv-core/src/agent.rs`). Un `Hello` différent (empreinte, utilisateur) refait les demandes aussitôt ;
une demande retenue par le délai de 10 s part à la fin de ce délai. Cela vaut pour Windows et Linux. Test ajouté, qui
échoue sans la correction.

**Vérifié** sur un clone de Kali, un seul lien ouvert, agent relancé 2 à 3 s après la demande : ancienne version, aucune
nouvelle demande ; nouvelle version, demande refaite à la fin du délai. Le dépôt par `fvctl` réussit.
**Validé par l'utilisateur** (22 décembre 2026) : le dépôt à la souris dans l'app.
