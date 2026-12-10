# Phase 6b — Cohérence : une icône du Dock par application Windows

Objectif : comme Parallels. En Cohérence, chaque application Windows qui a au moins une fenêtre
ouverte apparaît dans le Dock du Mac (et dans ⌘Tab) avec sa propre icône et son nom. Clic sur
l'icône → sa fenêtre passe au premier plan ; clic droit → liste de ses fenêtres + Fermer ;
fenêtre réduite dans Windows → vignette dans le Dock ; dernière fenêtre fermée → l'icône disparaît.

## Principe : une application relais par application Windows

- Le Dock n'affiche qu'une icône par processus macOS. Ferrovisor génère donc, par application
  Windows (clé : chemin de l'exécutable côté Windows, normalisé en minuscules ; à défaut pid),
  un **bundle relais** minimal dans `~/Library/Application Support/Ferrovisor/AppProxies/<vm>/<hash>.app` :
  - un seul exécutable commun (cible SwiftPM `FerrovisorAppProxy`, embarqué dans
    Ferrovisor.app/Contents/Helpers/), copié ou lié en dur dans chaque bundle ;
  - Info.plist : CFBundleName = nom de l'application Windows (FileDescription de l'exe, sinon
    nom de fichier), CFBundleIdentifier = `io.github.ferrovisor.proxy.<vm>.<hash>`,
    LSUIElement = false, icône `.icns` générée depuis le PNG de l'agent (le plus grand
    disponible ; demander à l'agent l'icône 256 px de l'exe via SHGetFileInfo/ExtractIconEx +
    IShellItemImageFactory si possible) ;
  - signature ad hoc (`codesign -s -`), comme l'app.
- L'app principale lance/arrête ces relais (NSWorkspace.openApplication, `createsNewApplicationInstance`
  non nécessaire puisque chaque bundle est distinct), et dialogue avec eux par XPC anonyme ou
  socket Unix dans `run/` (au choix, le plus simple et fiable ; pas de port réseau).
- Le relais ne crée aucune fenêtre : il fournit l'icône du Dock, son menu (applicationDockMenu),
  réagit à l'activation (applicationDidBecomeActive / applicationShouldHandleReopen) et transmet
  à l'app principale. Il quitte quand l'app principale le lui dit ou quand elle disparaît
  (surveillance du pid parent) : jamais d'icône orpheline.

## Liaison fenêtres ↔ icônes

- L'agent ajoute à chaque fenêtre de `windows_update` : `exe_path` (QueryFullProcessImageNameW),
  `app_name` (FileDescription via GetFileVersionInfo, sinon nom de fichier) et `app_id`
  (AppUserModelID si présent, pour regrouper comme la barre des tâches : Edge PWA, etc. ;
  sinon chemin de l'exe). Les fenêtres `popup/menu/tooltip` ne créent pas d'icône.
- L'Explorateur (explorer.exe) : ses fenêtres de dossier forment l'application « Explorateur de
  fichiers ». Les fenêtres du shell (menu Démarrer, Recherche) n'ont pas d'icône.
- Activation de l'icône → `window_activate` de la fenêtre de l'application la plus récemment au
  premier plan (non réduite ; si toutes réduites → la restaurer) + mettre ses NSWindow devant.
  Inversement, quand une fenêtre Windows passe au premier plan, activer le relais correspondant
  (pour que la barre des menus et ⌘Tab montrent la bonne application) **sans** voler la
  saisie : le clavier doit continuer d'aller à la fenêtre Cohérence de l'app principale.
  ⚠️ Point délicat : la barre des menus affichera le relais (sans menus utiles) — acceptable ;
  mettre au minimum un menu application avec « Quitter » = fermer les fenêtres de l'application
  Windows (WM_CLOSE à chacune) et un menu Fenêtre.
- Fenêtre réduite côté Windows : la NSWindow correspondante est remplacée par une entrée du menu
  du Dock du relais (pas de vraie vignette dans ce jalon si trop complexe : documenter).
  Clic dessus → restore.
- ⌘Q sur un relais : fermer les fenêtres de l'application Windows (pas quitter Ferrovisor).
- Sortie de la Cohérence ou arrêt de la VM : tous les relais quittent.

## Critères de fin

- fmt, clippy -D warnings (hôte + aarch64-pc-windows-gnullvm), cargo test, swift test
  (`--package-path app -Xswiftc -plugin-path -Xswiftc /Library/Developer/CommandLineTools/usr/lib/swift/host/plugins/testing`),
  build-guest.sh, build-app.sh (FV_APP_OUT temporaire ; le relais doit être embarqué et signé).
- Tests purs : regroupement des fenêtres en applications, choix de la fenêtre à activer, nom
  d'application, génération Info.plist / chemin du bundle.
- Essai réel de l'agent sur **win11-test uniquement** : les champs exe/app_name/app_id sont
  justes pour Edge, l'Explorateur et le Bloc-notes ; icône 256 px obtenue.
- Essai du relais possible sans la VM win11 : un petit mode de test de l'app (ou un test
  d'intégration) qui génère et lance un relais factice, vérifie qu'il apparaît (NSRunningApplication)
  puis qu'il quitte proprement. La validation complète dans l'app sera faite par l'utilisateur.
