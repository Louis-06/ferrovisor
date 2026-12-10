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
- **Séquence de dépôt (première version, remplacée par le correctif ci-dessous : blocage réel
  dans Windows, voir « Correctif »)** : chemins validés (préfixe `\\10.0.2.4\FerrovisorTransfer\<id>\`, pas de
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

## Correctif : fenêtre de départ, chien de garde, mise à jour de l'agent

### Constat (test réel, Windows 11 ARM)

Chaque dépôt était reçu (« dépôt <id> demandé »), puis plus rien : ni `DropResult`, ni repli, ni
journal, pendant des minutes ; les dépôts suivants restaient en file. Cause : l'assistant n'a
aucune fenêtre au premier plan. `SetCursorPos` + `SendInput(LEFTDOWN)` puis `DoDragDrop` depuis un
fil sans fenêtre : OLE ne reçoit pas les messages souris de sa capture, `QueryContinueDrag` n'est
jamais appelé, le relâchement injecté et l'Échap de secours n'atteignent pas la boucle modale, et
le délai n'était testé que dans `QueryContinueDrag`.

### Séquence de dépôt retenue (`dragdrop.rs`)

1. Le fil superviseur (`fv-dragdrop-sup`, jamais le STA) prend le dépôt en file et le confie au
   fil STA (`fv-dragdrop`, `OleInitialize`).
2. Validation des chemins, puis `ensure_transfer` (borné à 8 s, voir plus bas).
3. Le STA crée une fenêtre de départ 8×8 px, popup `WS_EX_TOPMOST | WS_EX_LAYERED |
   WS_EX_TOOLWINDOW` (alpha 2/255, non `NOACTIVATE` : le clic l'active, ce qui donne au fil le
   premier plan), centrée sur le point de dépôt ramené dans le bureau virtuel.
4. Le fil d'entrées (`fv-dragdrop-input`) place le pointeur au centre (`SetCursorPos` + mouvement
   absolu), attend que `WindowFromPoint` désigne la fenêtre (1 s au plus), puis `LEFTDOWN`.
5. Le `WM_LBUTTONDOWN` de la fenêtre, reçu par le STA, appelle `SetCapture` puis `DoDragDrop`
   (boucle modale d'OLE). Si le message n'arrive pas en 2 s : bouton relâché, échec explicite
   (avec la fenêtre trouvée sous le pointeur) puis repli Bureau.
6. Le fil d'entrées rejoue le script (`logic::drag_script`) : masquer la fenêtre
   (`SetWindowPos(SWP_HIDEWINDOW | SWP_ASYNCWINDOWPOS)`, attente de `IsWindowVisible == 0`, 400 ms
   au plus), +40 ms déplacement à 6 px du point (hors de la fenêtre ; vers la gauche au bord
   droit de l'écran) = `DragEnter` sur la cible voisine, +60 ms à 2 px, +60 ms **au point exact**
   (`DragOver`), +120 ms **relâchement** (`Drop`). La cible sous le point de dépôt reçoit donc
   `DragEnter`/`DragOver`/`Drop` avec le pointeur exactement là où l'hôte l'a demandé.
7. `DoDragDrop` revient, la fenêtre est détruite, `DropResult` ou repli Bureau.

### Copie asynchrone de la cible (Explorateur)

L'objet de données implémente `IDataObjectAsyncCapability`. Si la cible a appelé `StartOperation`
(copie sur son propre fil, cas de l'Explorateur), l'agent **n'attend plus `EndOperation`** : test
réel sous Windows 11, l'Explorateur copie le fichier mais ne l'appelle jamais, et l'hôte affichait
un délai dépassé (accusé de 90 s) puis « fin non signalée ».

- Dès le retour de `DoDragDrop`, l'agent envoie l'unique `DropResult { ok: true, effect: <effet de
  DoDragDrop>, message: "déposé (copie en cours côté cible)" }`. Jamais de second `DropResult`
  pour un même id.
- L'objet de données et le suivi sont conservés (au plus 10 min, `ASYNC_MAX_WAIT`) :
  - `EndOperation` en succès (HRESULT >= 0 et effet non nul, ou effet de `DoDragDrop` non nul) :
    simple journal INFO ;
  - `EndOperation` en échec (HRESULT d'échec, ou effet nul sans effet de repli) : journal WARN,
    repli sur le Bureau, et `Log` de niveau warn envoyé à l'hôte (« la copie du dépôt <id> a échoué
    côté Windows : … ») ;
  - pas d'`EndOperation` au bout de 10 min : objet libéré, rien n'est envoyé.
- Si `EndOperation` est déjà reçu au retour de `DoDragDrop`, le résultat est final et direct
  (comportement inchangé).

### Garde-fous

- **Minuterie indépendante de l'entrée** : si le glisser dure plus de 12 s (et que la cible n'a pas
  déjà reçu le `Drop`, pour ne jamais annuler la boîte de dialogue d'une cible), le fil d'entrées
  lève l'annulation (prochain `QueryContinueDrag` = `DRAGDROP_S_CANCEL`), provoque cet appel
  (`WM_MOUSEMOVE` posté au fil STA et à la fenêtre, relâchement, mouvement, Échap) et, 1,5 s plus
  tard, poste `WM_QUIT` au fil STA si `DoDragDrop` ne rend toujours pas la main.
- **Chien de garde** : le superviseur attend chaque dépôt 20 s au plus (le repli, copie réseau
  possiblement longue, a sa propre limite de 5 min depuis son début). Au-delà : `DropResult
  { ok: false, "délai dépassé à l'étape « … »" }`, étape journalisée, fil STA abandonné (bouton
  relâché, fenêtre masquée, `WM_QUIT`), nouveau fil STA pour les dépôts suivants.
- **Étapes** (variable atomique, chacune journalisée en INFO) : validation des chemins, connexion
  au partage de transfert, création de la fenêtre, placement du pointeur, appui du bouton,
  DoDragDrop, déplacement, relâchement, dépôt livré à la cible, repli sur le Bureau, terminé.
- **`ensure_transfer` ne bloque plus** : `GetFileAttributesW` sur un UNC mort et
  `WNetAddConnection2W` n'ont pas de délai propre, et le verrou `BUSY` peut être tenu par un
  montage lent. Tout se fait sur un fil jetable attendu 8 s au plus. La connexion est sans
  interface (`dwFlags` = 0 : ni `CONNECT_INTERACTIVE` ni `CONNECT_PROMPT`, identifiants fournis).
  Le repli Bureau passe `FOF_NOERRORUI` (aucune boîte d'erreur bloquante).

### Mise à jour de l'agent depuis l'hôte

- `Hello.agent_build` : SHA-256 de l'exécutable **tel qu'au lancement** du processus (calculé par
  l'agent sur son propre fichier ; un exe ne peut pas contenir sa propre empreinte). Absent chez un
  agent antérieur : il ne sait pas se mettre à jour (`Installer.cmd` une dernière fois).
  `scripts/build-guest.sh` affiche la même empreinte.
- Hôte → service (jamais relayé à l'assistant, avec ou sans assistant) :
  `UpdateAgentChunk { offset, data_b64 }` (morceaux de 32 Kio, ~43 Kio en base64, ~40 lignes pour
  1,3 Mio, très en deçà de la file de 512 lignes du relais) puis `UpdateAgentCommit { sha256, size }`.
  Réponse : `UpdateResult { ok, message }`, envoyée **avant** le redémarrage ; les morceaux
  réussis ne reçoivent pas de réponse, un échec (offset hors séquence, disque) est signalé tout de
  suite.
- Service : morceaux écrits dans `fv-agent.new` (offset 0 = repart de zéro, offset strictement
  consécutif sinon), SHA-256 au fil de l'eau ; au commit, taille et empreinte annoncées vérifiées,
  puis **relecture du fichier écrit** (taille, SHA-256, en-tête PE ARM64 `0xAA64`) ; `fv-agent.exe`
  renommé en `fv-agent.old`, `fv-agent.new` renommé en `fv-agent.exe` (retour arrière au moindre
  échec) ; `UpdateResult { ok: true }`, 1,5 s d'attente (la file d'écriture du port est
  asynchrone) ; assistants terminés (`TerminateProcess` des autres `fv-agent.exe`) ; relance.
- **Relance** (les deux mécanismes se doublent) : processus détaché `cmd /c "ping -n 4 127.0.0.1
  >nul & sc start FerrovisorAgent"` (~3 s), puis sortie du processus avec le code 1 **sans passer
  par l'état « arrêté »** : le gestionnaire de services y voit une défaillance et applique
  `sc failure` (`restart/5000`). Le premier arrivé démarre le service, l'autre trouve le service
  déjà démarré. Au démarrage suivant, `fv-agent.old` (et un `fv-agent.new` orphelin) sont
  supprimés (10 tentatives, 3 s d'écart, tant qu'un assistant en fin de vie verrouille le fichier).
  `Installer.cmd` supprime aussi ces restes avant de copier.
- Hôte : `fvctl agent <vm> update [--exe <chemin>]` (par défaut l'exécutable embarqué, même
  recherche que `tools_media` : `FV_AGENT_EXE`, `Resources/`, `guest/` ; sans effet si l'empreinte
  est déjà la bonne ; attend le nouveau `Hello` et affiche la nouvelle empreinte). L'app (via
  `AgentSession.update_agent_if_needed`) met à jour automatiquement quand l'empreinte du `Hello`
  diffère de celle de l'exécutable embarqué : au plus **une tentative par exécutable et par
  connexion au relais** (pas de boucle), trace sur stderr (`[agent <vm>] …`) et dans le sous-titre
  de la fenêtre.
- Rien n'est remplacé qu'un exécutable dont taille et SHA-256 ont été vérifiés de bout en bout :
  fichier de l'hôte → réseau (flux) → disque de l'invité (relecture) → en-tête PE ARM64.

### Première installation et mises à jour

1. **Dernière fois par Installer.cmd** (cet agent ne connaît pas encore la mise à jour) : mettre à
   jour Ferrovisor (app, `fvctl`), arrêter puis redémarrer la VM, régénérer/rattacher le média des
   outils (`GENERATOR_VERSION` 6), puis dans Windows lancer `Installer.cmd` (élevé).
2. Vérifier : `fvctl agent <vm> status` affiche une « empreinte » (non « inconnue »).
3. **Ensuite** : plus d'Installer.cmd. Après chaque nouvelle build (`scripts/build-guest.sh` ou
   `scripts/build-app.sh`), ouvrir l'app (mise à jour automatique à la connexion de l'agent) ou
   lancer `fvctl agent <vm> update`. Vérifier avec `status` (nouvelle empreinte = SHA-256 affiché
   par `build-guest.sh`) et `%ProgramData%\Ferrovisor\service.log`.
