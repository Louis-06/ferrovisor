# Phase 4b — Fichiers de Windows vers le Mac (copier-coller et glisser-déposer)

Objectif : comme Parallels. Copier des fichiers/dossiers dans l'Explorateur (Ctrl+C) et les coller
dans le Finder (⌘V) ; glisser des fichiers hors de la fenêtre Windows et les déposer dans le Finder
(ou toute app Mac qui accepte des fichiers).

## Transport : partage « boîte d'envoi »

- Nouveau partage Samba caché **[FerrovisorOutbox]**, en **écriture** pour l'utilisateur Samba de la
  VM, sur `<bundle>/shares/outbox/` (même smbd, même configuration de sécurité que la phase 3a).
- L'invité copie les fichiers demandés dans `\\10.0.2.4\FerrovisorOutbox\<id>\` (assistant de
  session, contexte utilisateur : il voit les fichiers de l'utilisateur, y compris réseau).
  Copie du **seul flux de données principal** (CreateFileW/ReadFile/WriteFile par blocs de 1 Mio,
  progression, annulation, date de modification conservée), dossiers récursifs, noms Unicode.
  Pas de `CopyFileExW` : il recrée les flux NTFS alternatifs (`Zone.Identifier`, marque du Web posée
  par l'Explorateur sur un fichier venu du réseau) et Samba/macOS refuse (code 87) ; ces flux ne
  sont jamais propagés au Mac. Test : `fvctl agent <vm> make-test-file [taille]` puis `export`.
- L'hôte déplace ensuite (`rename`, même volume) ou clone les fichiers vers la destination Mac.
  Nettoyage de `outbox/<id>` après livraison, et des restes de plus de 24 h au démarrage de la VM.
- Limites : refuser proprement les chemins qui ne sont pas des fichiers (éléments virtuels du
  shell sans CF_HDROP, ex. contenus d'un zip ouvert dans l'Explorateur → v2 avec
  FileGroupDescriptorW/FileContents si simple, sinon message clair).

## Protocole agent (fv-agent-proto), messages ajoutés

- Invité → hôte `clipboard_files { seq, items: [{ name, is_dir, size }] , total_size }` : le
  presse-papiers Windows contient des fichiers (CF_HDROP) ; envoyé à chaque changement
  (AddClipboardFormatListener, déjà utilisé pour le texte ? sinon l'ajouter), sans les chemins
  complets inutiles côté hôte (l'agent garde la liste par `seq`).
- Hôte → invité `export_files { id, source: { clipboard: seq } | { drag: seq } }` → l'invité copie
  dans l'outbox ; invité → hôte `export_progress { id, done_bytes, total_bytes }` (au plus 4/s)
  puis `export_result { id, ok, message, items: [noms relatifs] }`. Annulation :
  `export_cancel { id }`.
- Glisser : voir plus bas (`drag_probe`, `drag_files`, `drag_finish`).
- Tests de sérialisation comme pour les messages existants.

## Copier-coller Windows → Mac

- À réception de `clipboard_files`, l'app place sur le NSPasteboard général un élément **paresseux**
  (NSPasteboardItem + dataProvider) qui annonce `public.file-url` (un par fichier :
  NSPasteboardItem multiples) ; aucune copie tant que le Mac ne demande rien.
- Quand le Finder colle, le dataProvider demande l'export (`export_files`), attend le résultat
  (avec fenêtre/notification de progression si > 1 s, bouton Annuler), puis fournit les URL des
  fichiers dans l'outbox… **à vérifier** : le Finder copie-t-il depuis ces URL (souhaité) ? Si le
  dataProvider bloquant pose problème (délai du Finder), solution de repli documentée : copie
  anticipée en arrière-plan dès `clipboard_files` si total < 256 Mio, sinon « Coller » via un
  élément de menu de l'app (Édition ▸ Coller les fichiers de Windows dans le Finder) qui exporte
  dans le dossier de la fenêtre Finder au premier plan. Choisir et justifier après essais réels.
- Ne pas écraser le presse-papiers du Mac si l'utilisateur copie ensuite sur le Mac (règle de
  propriété habituelle de la phase presse-papiers texte : le dernier qui copie gagne, pas de
  boucle).
- Le copier-coller de fichiers Mac → Windows (Finder ⌘C, Windows Ctrl+V) : via le partage de
  transfert existant (phase 4a) en plaçant CF_HDROP dans le presse-papiers Windows. À faire dans
  cette phase si simple (réutiliser le clonage dans shares/transfer).

## Glisser Windows → Mac

1. L'app détecte : bouton gauche maintenu dans la vue VNC **et** le pointeur sort de la vue (ou
   atteint le bord) → elle envoie `drag_probe { seq, x, y }` (coordonnées invité du bord).
2. L'agent (assistant de session) place à cet endroit une fenêtre transparente, au premier plan,
   enregistrée comme IDropTarget (RegisterDragDrop), et l'hôte bouge le pointeur invité dessus
   (événement souris absolu, bouton toujours enfoncé). Si un glisser OLE est en cours, `DragEnter`
   reçoit l'IDataObject : l'agent lit CF_HDROP, mémorise, répond `DROPEFFECT_COPY`, et envoie
   `drag_files { seq, items, total_size }`. Sans glisser OLE en ~300 ms : `drag_files` vide → l'app
   ne fait rien.
3. L'app démarre une NSDraggingSession avec des **NSFilePromiseProvider** (un par élément, type
   UTI d'après l'extension, nom de fichier) ; l'image de glisser = icônes système.
4. Dépôt côté Mac : `filePromiseProvider(_:writePromiseTo:)` → `export_files { source: drag }`,
   puis déplacement des fichiers de l'outbox vers l'URL demandée ; progression dans l'app.
5. Fin côté Windows : quand la session Mac se termine (déposée ou annulée), l'app relâche le bouton
   invité sur la fenêtre transparente ; `Drop` renvoie DROPEFFECT_COPY (déposé) ou l'app envoie
   `drag_finish { seq, dropped }` et l'agent répond DROPEFFECT_NONE / annule (la source Windows ne
   doit jamais déplacer/supprimer ses fichiers : toujours COPY ou NONE). Retirer la fenêtre.
- Robustesse : délais partout, journal « étape » comme pour la phase 4a, `fvctl agent <vm>`
  commandes de test : `clipboard-files` (affiche l'état), `export <seq> <dossier Mac>`,
  `drag-probe <x> <y>` (simulé : un glisser doit être en cours dans l'invité).

## Critères de fin

- fmt, clippy -D warnings (hôte + aarch64-pc-windows-gnullvm), cargo test, swift test
  (`--package-path app -Xswiftc -plugin-path -Xswiftc /Library/Developer/CommandLineTools/usr/lib/swift/host/plugins/testing`),
  build-guest.sh, build-app.sh (vers FV_APP_OUT temporaire).
- Essais réels sur **win11-test uniquement** (jamais win11) : copier un fichier et un dossier dans
  l'Explorateur → `fvctl agent win11-test clipboard-files` les liste → `export` les livre intacts
  (SHA-256 comparés) ; glisser simulé côté invité si faisable par SendInput depuis l'agent de test.
- La validation dans l'app (Finder) sera faite par l'utilisateur sur win11.
