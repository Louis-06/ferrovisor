# Phase 6b — Cohérence : une icône du Dock par application Windows

Objectif : comme Parallels. En Cohérence, chaque application Windows qui a au moins une fenêtre
ouverte apparaît dans le Dock du Mac (et dans ⌘Tab) avec sa propre icône et son nom. Clic sur
l'icône → sa fenêtre passe au premier plan ; clic droit → liste de ses fenêtres + Fermer ;
fenêtre réduite dans Windows → vignette dans le Dock ; dernière fenêtre fermée → l'icône disparaît.

## Principe : une application relais par application Windows

- Le Dock n'affiche qu'une icône par processus macOS. Ferrovisor génère donc, par application
  Windows (clé : chemin de l'exécutable côté Windows, normalisé en minuscules ; à défaut pid),
  un **bundle relais** minimal dans `~/Library/Application Support/Ferrovisor/AppProxies/<vm>/<hash>/<Nom>.app` :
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

## Mise en œuvre

### Ce qui est fait

- **Protocole** (`fv-agent-proto`, `fv-core`, `fv-ffi`) : `WindowInfo` gagne `exe_path`, `app_name`, `app_id` (champs optionnels : absents si vides, ignorés par un ancien hôte, vides pour un ancien agent) ; nouveau message agent → hôte `app_icon { app_id, exe_path, png_b64 }` (PNG jusqu'à 256 px, une fois par application et par session de Cohérence) ; `app_key(app_id, exe_path)` = clé de regroupement (`id:<AUMID>` sinon `exe:<chemin en minuscules>`), répliquée en Swift (`AppKey`). `fvctl agent <vm> windows [--icons <dossier>]` affiche l'application de chaque fenêtre et enregistre les icônes reçues.
- **Agent** (`guest/fv-agent/src/apps.rs`, `coherence.rs`, `logic.rs`) :
  - exécutable (`QueryFullProcessImageNameW`), nom (FileDescription via `GetFileVersionInfoW`, sans « .exe », sinon nom de fichier), AppUserModelID de la fenêtre (`SHGetPropertyStoreForWindow`, lu sans propsys.dll) puis du paquet (`GetApplicationUserModelId`) ; caches par pid et par fenêtre. Seules les fenêtres `normal`/`dialog` ont une application (menus, info-bulles, panneaux du shell : aucune).
  - règles pures testées (`app_identity`) : `explorer.exe` n'a d'application que pour ses fenêtres de dossier (`CabinetWClass`/`ExploreWClass`) et s'appelle « Explorateur de fichiers » ; les fenêtres d'`ApplicationFrameHost.exe` prennent leur nom de l'AppUserModelID (`Microsoft.WindowsCalculator`).
  - icône : exécutable à 256 px (`PrivateExtractIconsW`), sinon icône de la fenêtre, sinon icône du shell ; icône de la fenêtre d'abord pour les PWA de navigateur (AUMID `…_crx_…`) et `ApplicationFrameHost` (`prefers_window_icon`). PNG à la taille de la source (16 à 256 px).
  - **Fenêtres réduites** : elles figurent désormais dans `windows_update` avec `minimized: true` et un rectangle vide (fenêtre visible, non masquée, avec barre de titre et titre, ni fenêtre d'outil ni shell) ; l'hôte ne crée pas de NSWindow pour elles (déjà filtrées) mais leur application garde son icône.
  - `version.dll` ajoutée à la liste des DLL système de `build-guest.sh`.
- **ProxyKit** (nouvelle cible SwiftPM, Swift pur) : messages `ProxyEvent`/`ProxyCommand` en lignes JSON, `LineBuffer`, `ProxyConfig` (arguments `--socket --key --parent`), `ProxyPaths` (socket `run/coherence-<pid>.sock` du dossier de support, repli dans le dossier temporaire si plus de 103 octets), socket Unix (`UnixServer`/`UnixConnection`, 0600, dossier 0700), `ProxyBundle` (chemin stable `AppProxies/<vm>/<hash>.app`, hash = 16 hexadécimaux de SHA-256 de la clé ; Info.plist avec nom, `io.github.ferrovisor.proxy.<vm>.<hash>`, `LSUIElement=false`, icône ; écriture atomique, signature ad hoc `codesign -s -`, reconnaissance d'un bundle à jour par empreintes de l'icône et de l'exécutable), `IconFile` (`.icns` 128/256/512 px depuis le PNG de l'agent).
- **Relais** (`FerrovisorAppProxy`, embarqué et signé dans `Ferrovisor.app/Contents/Helpers/`) : AppKit sans fenêtre, policy `.regular` ; menu du Dock = fenêtres de l'application (coche sur la plus récente, « (réduite) » le cas échéant) + « Fermer » ; ⌘Q et « Quitter » du Dock = demande de fermeture des fenêtres Windows (le relais ne quitte pas de lui-même) ; menus minimaux (application, Fenêtre). Il quitte quand Ferrovisor le lui demande, quand la socket tombe, quand le processus parent disparaît (`DispatchSource` process exit, y compris `kill -9`) ou s'il ne peut pas se connecter pendant 5 s.
- **App** (`CoherenceProxies.swift`, `AppGroups.swift` dans FerrovisorKit, `Coherence.swift`) : regroupement par clé (`AppGrouping`, pur), planification (`ProxyPlanner`, pur : lancement après 0,3 s de présence et réception de l'icône — au plus 1,5 s d'attente —, arrêt après 1,2 s sans fenêtre, 24 relais au plus, un relais tué par l'utilisateur n'est pas relancé tant que l'application garde ses fenêtres), lancement par `NSWorkspace.openApplication` avec `activates = false` (jamais de vol du focus), arrêt de tous les relais à la sortie de la Cohérence (message `quit`, fermeture de la socket, `forceTerminate` après 1,5 s en filet). Sans exécutable relais (build de développement) la Cohérence marche sans icônes du Dock (`FV_PROXY_EXE` pour en indiquer un).

### Choix

- **IPC : une socket Unix d'écoute dans l'app**, un seul serveur par processus ; chaque relais s'y connecte et s'identifie par sa clé. Plus simple et plus robuste que XPC ou `NSDistributedNotificationCenter` (pas de service Mach à déclarer, la fermeture de la connexion sert aussi de détection de mort de l'app).
- **Activation sans boucle** : les fenêtres Cohérence appartiennent au processus Ferrovisor, donc le clavier ne va qu'à Ferrovisor actif. **Ferrovisor n'active jamais un relais** (le sens Windows → relais de la spec est abandonné : le relais actif volerait la saisie et la barre des menus resterait celle du relais). Un relais n'est actif que quand l'utilisateur clique son icône ou ⌘Tab vers lui : il cède aussitôt l'activation à Ferrovisor (`yieldActivation` + `activate(from:)`) et envoie `activate`. Ferrovisor (`bringFront`) demande `window_restore` si besoin, `window_activate` de la fenêtre la plus haute de l'application (pure : `AppGroup.activationTarget`), s'active (`NSApp.activate()`, et depuis le relais), place toutes les NSWindow de l'application devant (de la plus basse à la plus haute) et rend la plus récente clé. `suppressedActivation` et `lastForeground` évitent le renvoi d'un `window_activate` par `becameKey`. Le relais ignore les activations des 0,7 premières secondes (lancement) et les rebonds de moins de 0,25 s.
- **Conséquence visible** : pendant qu'on utilise une fenêtre Windows, la barre des menus et le point d'activité du Dock sont ceux de Ferrovisor, pas du relais de l'application.
- **Fenêtre réduite** : pas de vignette dans le Dock ; l'entrée « (réduite) » du menu du Dock du relais la restaure (la plus récente d'une application toute réduite est restaurée au clic sur l'icône).
- **Icône du Dock** : l'`.icns` du bundle (128/256/512) et, au lancement du relais, `applicationIconImage` ; une icône reçue après le lancement (délai dépassé) est appliquée à chaud (`icon` par la socket, PNG écrit à côté du bundle) ; le bundle est régénéré (à l'arrêt seulement) au lancement suivant.
- **Pas de repli par pid** pour une fenêtre dont l'exécutable est illisible (processus protégé) : elle n'a pas d'icône.
- Les relais sont exclus de l'indexation Spotlight (`.metadata_never_index` dans `AppProxies/`).

### Vérifié

- Tests purs : `cargo test` (proto : compatibilité ancien agent/hôte, clé d'application ; agent : identité, noms, Explorateur, fenêtres réduites, taille des icônes, choix de l'icône ; core : événement `AppIcon`), `swift test` (regroupement, nom, fenêtre à activer, restauration, dialogues, `ProxyPlanner`, messages et découpe en lignes, arguments, chemins, aller-retour sur une vraie socket Unix, Info.plist, chemin stable, `.icns`, écriture + signature + reconnaissance d'un bundle à jour).
- **Essai du relais sans VM** (`ProxyLaunchTests`, activé par `FV_PROXY_EXE=<chemin de FerrovisorAppProxy>` après `swift build --product FerrovisorAppProxy`) : génère un vrai bundle signé, le lance par `NSWorkspace`, vérifie qu'il apparaît (identifiant, nom, `activationPolicy == .regular`), se présente (`hello`), transmet une activation (`activate`), puis quitte sur `quit`, à la mort du processus parent et à la chute de la connexion.
- **Agent réel sur win11-test** (VM jetable, remise à l'arrêt ensuite) : Bloc-notes (empaqueté : « Notepad », AUMID `Microsoft.WindowsNotepad_8wekyb3d8bbwe!App`), Explorateur (« Explorateur de fichiers », sans AUMID), Edge (« Microsoft Edge », AUMID `MSEdge`) ; icônes PNG 256×256 pour les trois ; fenêtre réduite signalée `[réduite]` avec son application.
- `build-app.sh` (avec `FV_APP_OUT` temporaire) : `Contents/Helpers/FerrovisorAppProxy` embarqué, signé ad hoc, `codesign --verify --deep --strict` valide.

### Limites connues

- Pas de vignette de fenêtre réduite dans le Dock (voir plus haut). Pas de pastille ni de rebond pour les notifications. Un seul écran.
- Une PWA d'Edge n'a pas été essayée (heuristique `_crx_` non vérifiée) ; les applications UWP (hôte `ApplicationFrameHost`) ne l'ont pas été non plus : nom tiré de l'AppUserModelID, icône de la fenêtre (souvent 32 px, donc floue dans le Dock).
- Une application dont les fenêtres sont toutes « masquées » (`cloaked`, bureau virtuel, UWP suspendue) perd son icône.
- Cliquer l'icône d'un relais alors que Ferrovisor est déjà actif fait un bref aller-retour d'activation (le relais devient actif puis rend la main).

### À valider dans l'app (win11)

1. Entrer en Cohérence : une icône par application ouverte (Edge, Explorateur, Bloc-notes…) avec le bon nom et la bonne icône ; l'icône de Ferrovisor reste dans le Dock ; pas de doublon (plusieurs fenêtres d'une même application = une icône).
2. Clic sur l'icône d'une application pendant qu'une autre est devant : sa fenêtre la plus récente passe devant, **le clavier lui va aussitôt** (taper dans le Bloc-notes), sans clignotement répété ni boucle entre relais et Ferrovisor ; idem depuis ⌘Tab et depuis une autre app du Mac.
3. Clic droit sur une icône : liste des fenêtres (coche sur la dernière), choix d'une fenêtre, « Fermer ». ⌘Q sur le relais (ou « Quitter » du Dock) ferme les fenêtres de l'application Windows sans quitter Ferrovisor ; l'icône disparaît environ 1 s après la dernière fenêtre.
4. Fenêtre réduite dans Windows : l'icône reste ; clic → la fenêtre est restaurée et devant.
5. Sortie de la Cohérence (⌃⌘C), arrêt de la VM, ⌘Q de Ferrovisor et `kill -9` de Ferrovisor : tous les relais disparaissent (en moins de 2 s ; `pgrep FerrovisorAppProxy`).
6. Arrêt forcé d'un relais depuis le Dock : il n'est pas relancé tant que l'application garde ses fenêtres.
7. L'activation coopérative (`yieldActivation` / `activate(from:)`) rend bien Ferrovisor actif après un clic sur un relais sur le macOS de l'utilisateur ; sinon, repli à envisager (`NSApp.activate(ignoringOtherApps:)` côté Ferrovisor).

## Premier essai réel (win11) : corrections

Essai : une icône par application avec la vraie icône, clic sur une fenêtre masquée derrière une
autre, menu du Dock, « Quitter », sortie de Cohérence : tout fonctionne. Quatre défauts relevés,
corrigés ci-dessous (non revalidés dans l'app : tests purs, clippy et builds seulement).

1. **Fenêtre réduite restaurée mais restée derrière** (Explorateur réduit, Bloc-notes devant).
   Cause (hypothèse confirmée par la lecture du code) : à l'activation, la NSWindow de la fenêtre
   réduite n'existe pas ; `NSApp.activate()` rend clé la dernière NSWindow existante (Bloc-notes) et
   `becameKey` renvoyait `window_activate(Bloc-notes)`, qui remettait Bloc-notes devant.
   - Hôte : `ActivationGate` (FerrovisorKit, pur, `ActivationGateTests`). `bringFront` ouvre une
     **activation en attente** (≤ 2 s) quand la NSWindow cible n'existe pas ; tant qu'elle dure,
     aucune clé n'est renvoyée à Windows (`becameKey`) et la liste de Windows ne rend clé aucune
     autre fenêtre (`lastForeground` reste sur la cible). Quand la NSWindow apparaît
     (`windows_update`), `settlePending` redemande `window_activate`, place l'application devant et
     rend la fenêtre clé ; délai dépassé ou fenêtre disparue : l'attente est abandonnée (`tick`
     vérifie aussi l'échéance).
   - Agent : `activate` restaure une fenêtre réduite puis **attend la fin de l'animation** (≤ 300 ms,
     `IsIconic`), réessaie jusqu'à 3 fois (`AllowSetForegroundWindow`, `AttachThreadInput`, Alt
     simulé en dernier recours : déjà en place) et vérifie par `GetForegroundWindow` (la fenêtre ou
     l'une de ses fenêtres possédées) ; avertissement journalisé si le premier plan est refusé.
2. **Info-bulle du Dock = hash** : le bundle est maintenant `AppProxies/<vm>/<hash>/<Nom>.app`
   (dossier stable par hash, nom de fichier = nom de l'application nettoyé : `/ : \` → `-`,
   caractères de contrôle et espaces multiples compactés, point initial et `.app` retirés, 100
   caractères, « Application Windows » à défaut ; `ProxyBundle.fileName`). Nom changé : nouveau
   fichier dans le même dossier, l'ancien est supprimé ; l'ancien `<hash>.app` aussi
   (`ProxyBundle.removeStale`, appelé à chaque lancement, relais arrêté). Info.plist inchangé
   (`CFBundleName`/`CFBundleDisplayName`). Le PNG de l'icône est relu dans `AppProxies/<vm>/<hash>.png`
   quand il n'est pas encore reçu (évite un bundle sans icône après renommage).
3. **Noms localisés** (agent) : ordre de priorité du nom = Explorateur (fixe) > nom d'affichage du
   shell pour l'AppUserModelID (`SHCreateItemInKnownFolder(FOLDERID_AppsFolder, aumid)` puis
   `GetDisplayName(SIGDN_NORMALDISPLAY)`, mis en cache, absences comprises ; nouveau champ
   `WindowFacts.app_localized`) > FileDescription localisée (`GetFileVersionInfoExW` avec
   `FILE_VER_GET_LOCALISED` pour les fichiers MUI, puis table de traduction dans l'ordre de
   `logic::translation_order` : langue de l'interface de l'utilisateur, même langue primaire,
   traductions du fichier, anglais, neutre) > nom de fichier. Pour `ApplicationFrameHost`, le nom du
   shell remplace celui tiré de l'AppUserModelID. Attendu : « Bloc-notes », « Explorateur de
   fichiers », « Microsoft Edge ». **Non essayé sur une VM** (aucune frappe à l'aveugle) : à
   vérifier sur win11 avec le nouvel agent ; sinon repli silencieux sur le comportement précédent.
4. **`window_activate` répétés sans action** : aucune boucle trouvée côté Ferrovisor (les seuls
   émetteurs sont `becameKey`, `bringFront`, le menu du Dock et l'attente ci-dessus ; l'agent
   n'active jamais seul). L'alternance Edge z0 ↔ z1 avec un Popup de la zone de notification vient
   probablement de Windows lui-même. Une source possible côté Mac a toutefois été fermée : quand la
   fenêtre clé est fermée, AppKit en choisit une autre et `becameKey` l'envoyait à Windows ; un
   silence de 0,5 s suit désormais toute fermeture de la fenêtre clé
   (`ActivationGate.noteProgrammaticChange`). Avec `FV_DEBUG_COHERENCE=1`, chaque `window_activate`
   envoyé sur une clé est tracé (« window_activate N (fenêtre devenue clé) »), ainsi que ceux
   bloqués : en cas de répétition, le journal dira si Ferrovisor en est l'origine.
