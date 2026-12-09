# Phase 4a — Glisser-déposer Mac → Windows

Objectif : l'utilisateur glisse des fichiers ou dossiers depuis le Finder sur la fenêtre Écran ;
ils sont déposés **là où ils ont été lâchés** dans Windows (Bureau, dossier ouvert dans
l'Explorateur, pièce jointe d'une application…), comme un vrai glisser-déposer Windows.
Windows → Mac et copier/coller de fichiers seront la phase 4b.

## Principe

1. **Transport des fichiers : un partage Samba « transfert » toujours présent.** Indépendant du
   dossier partagé choisi par l'utilisateur.
   - `<bundle>/shares/transfer/` (0700), exposé comme partage `[FerrovisorTransfer]` en lecture
     seule (`browseable = no`) dans le même `smb.conf` que le partage `[Mac]`, mêmes identifiants.
   - La redirection guestfwd/smbd est donc active dès que Samba est installé, même sans dossier
     partagé (adapter `share.active` et les messages ; sans Samba, le glisser-déposer est
     indisponible avec un message clair dans l'app).
   - L'agent (assistant) se connecte à `\\10.0.2.4\FerrovisorTransfer` **sans lettre de lecteur**
     (`WNetAddConnection2W` avec `lpLocalName` nul) à chaque Hello, en plus de `MountShare`.
   - Message existant ou nouveau : `MountTransfer { unc, user, password }`, idempotent.
2. **Copie côté Mac sans coût.** Pour chaque dépôt, créer `transfer/<id>/` (id aléatoire) et y
   **cloner** les éléments déposés avec `clonefile(2)` (APFS, instantané, sans place disque ;
   récursif pour les dossiers, `CLONE_NOFOLLOW`). Si clonefile échoue (autre volume), copie
   ordinaire avec progression. Garder les noms d'origine. Nettoyage : supprimer les
   `transfer/<id>` de plus de 24 h au démarrage de la VM et à l'arrêt ; un dépôt n'est supprimé
   qu'après accusé de l'agent (`DropResult`) + 10 min de marge (l'Explorateur peut copier
   longtemps).
3. **Dépôt réel dans Windows (assistant, session utilisateur).** Message
   `DropFiles { id, x, y, paths }` (`paths` = chemins UNC complets
   `\\10.0.2.4\FerrovisorTransfer\<id>\<nom>`, `x, y` = coordonnées écran Windows en pixels du
   point de dépôt). L'assistant, sur un fil STA dédié (OleInitialize) :
   - construit un `IDataObject` (implémentation COM minimale en Rust via `windows-sys` ou crate
     `windows` si plus simple — préférer la crate `windows` avec `implement` pour COM ; vérifier
     que l'exe reste sans DLL non système) proposant `CF_HDROP` (DROPFILES + liste) et
     `Preferred DropEffect` = DROPEFFECT_COPY ;
   - un `IDropSource` qui termine le glisser au relâchement du bouton gauche ;
   - place le curseur (`SetCursorPos(x, y)`), injecte bouton gauche enfoncé (`SendInput`),
     appelle `DoDragDrop(DROPEFFECT_COPY)` ; un fil auxiliaire injecte après ~80 ms un petit
     déplacement (2 px aller-retour) puis le relâchement du bouton ; `DoDragDrop` livre alors le
     dépôt à la cible sous le curseur ;
   - répond `DropResult { id, ok, effect, message }` (`ok=false` si DRAGDROP_S_CANCEL ou si la
     cible refuse) ;
   - **repli** si la cible refuse : copier les éléments sur le Bureau de l'utilisateur
     (`SHFileOperationW`/`IFileOperation` depuis l'UNC) et le signaler dans `DropResult`.
   - Le Bureau Windows et l'Explorateur doivent accepter le dépôt ; les fenêtres élevées
     refuseront (UIPI) : repli Bureau.
4. **Hôte (app).** `DisplayNSView` s'enregistre pour `NSPasteboard.PasteboardType.fileURL`
   (`registerForDraggedTypes`) :
   - `draggingEntered/Updated` : accepter (`.copy`) si l'agent est connecté et le transfert
     disponible, sinon refuser (et l'indiquer brièvement dans la barre d'état de la fenêtre) ;
     pendant le survol, envoyer la position du pointeur à l'invité (mouvement souris normal) pour
     que l'utilisateur voie où il va déposer ;
   - `performDragOperation` : convertir le point en coordonnées framebuffer (DisplayGeometry),
     cloner dans `transfer/<id>`, envoyer `DropFiles` ; afficher une petite indication
     « Copie vers Windows… » jusqu'au `DropResult`, puis une notification discrète en cas de repli
     ou d'échec ;
   - pendant le glisser, ne pas capturer le clavier/souris (pas de capture déclenchée par le
     dépôt).
   - Les coordonnées : le framebuffer VNC est l'écran Windows en pixels (un seul écran) ; si
     l'échelle de l'affichage n'est pas 1:1 pendant un redimensionnement, la conversion existante
     s'applique.
5. **fv-core / FFI.** `prepare_drop(vm, file_urls) -> DropTicket { id, unc_paths }` (clone),
   `AgentSession.drop_files(id, x, y, paths)`, événement `on_drop_result`. `fvctl agent <vm> drop
   <x> <y> <fichier>...` pour les tests.

## Critères de fin
- fmt, clippy -D warnings (hôte + Windows), cargo test, swift test, build-guest, build-app.
- Tests unitaires : smb.conf avec le partage transfert, clonage (fichier, dossier, lien
  symbolique non suivi, autre volume → copie), nettoyage par âge, messages du protocole, structure
  DROPFILES (octets exacts : offset 20, fWide=1, double NUL final), conversion de coordonnées.
- Test réel côté hôte : smbclient sur `FerrovisorTransfer` (lecture OK, écriture refusée).
- La VM `win11` n'est pas touchée ; la validation Windows sera faite par Opus.

## Mise en œuvre (réalisé)

- **Protocole** : `MountTransfer { unc, user, password }` (hôte → invité, mot de passe masqué dans
  `Debug`), `DropFiles { id, x, y, paths }`, réponses `TransferResult { ok, message }` et
  `DropResult { id, ok, effect, message }`. `ok && effect == 0` = repli sur le Bureau.
- **Hôte** : `fv-backend::transfer` (clonage `clonefile` + `CLONE_NOFOLLOW`, repli copie avec
  progression, noms rendus valides pour Windows et collisions numérotées, nettoyage > 24 h au
  démarrage et à l'arrêt, suppression d'un dépôt 10 min après l'accusé de l'agent par `AgentLink`).
  `smb.conf` : `[FerrovisorTransfer]` toujours présent (lecture seule, non listé) ; la redirection
  `guestfwd` et le marqueur `share.active` existent dès que Samba est installé, même sans dossier
  partagé (un dossier invalide n'empêche plus le transfert).
- **Invité** (`guest/fv-agent/src/dragdrop.rs`) : fil STA dédié (`OleInitialize`, messages pompés
  entre deux dépôts), crate `windows` limitée à `#[implement]` pour `IDataObject` (`CF_HDROP` +
  `Preferred DropEffect`, énumérateur par `SHCreateStdEnumFmtEtc`) et `IDropSource` ; reste en
  `windows-sys`. DLL ajoutées : ole32, oleaut32, shell32, combase (système).
- **Séquence de dépôt** : chemins validés (préfixe `\\10.0.2.4\FerrovisorTransfer\<id>\`, pas de
  `..`) → connexion vérifiée/rétablie → `SetCursorPos` + déplacement absolu → bouton gauche
  enfoncé (`SendInput`) → fil auxiliaire (+80 ms : déplacement de 2 px, +60 ms : retour, +120 ms :
  relâchement) pendant `DoDragDrop(COPY)` → `DropResult`. Annulation sur Échap, après 12 s, ou
  par Échap injecté à 10,5 s si le glisser ne finit pas ; le bouton est toujours relâché en sortie.
  Refus/annulation/échec : copie sur le Bureau (`SHFileOperationW`, collisions renommées).
- **App** : `DisplayNSView` enregistre `.fileURL` ; survol = pointeur de Windows suivi (sans prise
  de focus clavier/souris) ; dépôt = `AgentModel.dropFiles` (clonage hors fil principal, attente
  de l'accusé 90 s max) ; indications dans le sous-titre de la fenêtre.
- **fvctl** : `fvctl agent <vm> drop <x> <y> <fichier>...`, ligne « Glisser-déposer » dans
  `fvctl share <vm> status`.

### Mise à jour d'une VM existante
1. Mettre à jour Ferrovisor (app, `fvctl`). **Arrêter puis redémarrer la VM** : la redirection SMB
   (`guestfwd`) n'existe qu'au démarrage de QEMU, et sans dossier partagé elle n'était pas créée
   avant cette phase.
2. Régénérer le média des outils (`GENERATOR_VERSION` 5), le rattacher, puis dans Windows lancer
   **Installer.cmd** (élevé) : il remplace `fv-agent.exe` (idempotent) et relance le service.
3. Vérifier : `fvctl share <vm> status` (« Glisser-déposer : disponible »), `agent.log`
   (« transfert : connecté à \\10.0.2.4\FerrovisorTransfer »), puis glisser un fichier du Finder.
