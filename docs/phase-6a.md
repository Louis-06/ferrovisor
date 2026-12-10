# Phase 6a — Mode Cohérence (premier jalon)

Objectif : comme Parallels. Les fenêtres des applications Windows apparaissent directement sur le
bureau du Mac, chacune dans sa propre fenêtre macOS, sans le fond d'écran ni la barre des tâches
de Windows. On entre et on sort du mode par le menu Présentation (⌃⌘C) ou un bouton de la fenêtre.

## Principe : correspondance 1:1 des coordonnées

- En Cohérence, le bureau Windows prend **exactement la taille de l'écran principal du Mac** en
  pixels (points × facteur Retina, cf. phase 2c : SetDesktopSize + plafond de 3840×2400 ; si l'écran
  dépasse le plafond, échelle Windows et facteur de correspondance à documenter). Le point
  (x, y) de Windows correspond au point (x / s, y / s) de l'écran du Mac (s = facteur Retina),
  origine en haut à gauche de l'écran principal (hors barre des menus : voir plus bas).
- L'hôte crée une **NSWindow sans bordure** par fenêtre Windows de premier niveau visible, placée
  exactement au rectangle correspondant, et y affiche **la région du framebuffer** (VNC existant)
  de ce rectangle. La composition de Windows est donc conservée telle quelle (ombres exclues : on
  utilise DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS) pour le rectangle visible).
- Les entrées (souris absolue, molette, clavier) reçues par ces fenêtres sont envoyées à l'invité
  aux coordonnées globales correspondantes : l'utilisateur interagit avec les vraies barres de titre
  Windows (déplacer, redimensionner, fermer) ; l'agent signale le nouveau rectangle et l'hôte suit.
- La barre des menus du Mac (et l'encoche) : la zone haute de l'écran Mac correspondante est
  exclue du bureau Windows via la zone de travail (SystemParametersInfo SPI_SETWORKAREA) pour que
  les fenêtres maximisées ne passent pas dessous ; idem pour le Dock si visible (lire
  NSScreen.visibleFrame et l'envoyer à l'agent).

## Agent invité (assistant de session)

- Suivi des fenêtres : SetWinEventHook (EVENT_OBJECT_SHOW/HIDE/DESTROY/LOCATIONCHANGE/
  NAMECHANGE, EVENT_SYSTEM_FOREGROUND, MINIMIZESTART/END) + EnumWindows au démarrage. Filtre :
  visibles, non cloquées (DWMWA_CLOAKED), non minimisées, rectangle non vide, pas la barre des
  tâches ni le Bureau (Progman/WorkerW/Shell_TrayWnd/Shell_SecondaryTrayWnd), fenêtres
  propriétaires incluses (menus, boîtes de dialogue, info-bulles, menus contextuels `#32768`,
  menu Démarrer et Rechercher : ce sont des fenêtres du shell → les inclure pour qu'ils soient
  utilisables).
- Message `windows_update { seq, windows: [{ id (HWND), pid, title, rect (DWM), z (ordre, 0 = au
  dessus), kind: normal|popup|menu|tooltip|dialog, owner, topmost, foreground, minimized }] }`,
  regroupé (au plus 30 Hz, différentiel ou complet : choisir, complet au début).
- Icône de l'application (WM_GETICON / GetClassLongPtr / SHGetFileInfo sur l'exe) : message
  `window_icon { id, png }` (une fois par fenêtre, 64 px), pour le Dock (jalon 6b) et le
  sélecteur de fenêtres.
- Commandes hôte → invité : `coherence { enabled, work_area: rect }` (masque la barre des tâches
  (ABM_SETSTATE autohide + masquage) et règle la zone de travail ; à la sortie tout est restauré,
  y compris après plantage de l'hôte : état mémorisé et restauré si l'hôte se déconnecte ou au
  redémarrage de l'assistant), `window_activate { id }` (SetForegroundWindow avec les
  contournements habituels : AttachThreadInput/AllowSetForegroundWindow ou ALT simulé),
  `window_close { id }` (WM_CLOSE), `window_minimize/restore`.

## App Mac

- Contrôleur Cohérence : diff des listes → créer / déplacer / redimensionner / ordonner / fermer les
  NSWindow. Niveau des fenêtres : normal pour `normal`/`dialog`, `.popUpMenu` pour menus et
  info-bulles. Ordre Z : respecter `z` entre fenêtres Windows ; une fenêtre Windows au premier
  plan dans Windows → NSWindow orderFront + app active si l'utilisateur vient de cliquer dedans.
- Clic dans une NSWindow inactive : la rendre clé ET transmettre le clic (acceptsFirstMouse).
  Activation côté Mac (clic, ⌘Tab, Mission Control) → `window_activate`.
- Fenêtres transparentes au clic hors de la zone utile (ombres) : non nécessaire si on découpe au
  rectangle DWM.
- Rendu : chaque fenêtre dessine sa sous-région du même framebuffer partagé (CALayer.contents avec
  contentsRect, ou IOSurface partagée) — pas de copie par fenêtre ; rafraîchissement sur les
  rectangles modifiés VNC qui intersectent.
- Clavier : les touches vont à l'invité quand une fenêtre Cohérence est clé (même traduction que
  la fenêtre normale) ; ⌘Q / ⌘Tab / ⌘Espace restent au Mac.
- Entrée/sortie : bascule ⌃⌘C et menu Présentation ▸ Cohérence ; la fenêtre Ferrovisor normale
  se cache en Cohérence et revient à la sortie (avec la résolution précédente). Prérequis :
  agent connecté (sinon menu grisé avec explication).
- Menu de l'icône du Dock Ferrovisor : liste des fenêtres Windows (titres), « Menu Démarrer »
  (envoie la touche Windows), « Quitter la Cohérence ».
- Presse-papiers, glisser-déposer (phases 3–4b) : doivent continuer à marcher depuis/vers les
  fenêtres Cohérence (les sources/cibles de glisser sont ces NSWindow).

## Hors de ce jalon (6b)

Icône Dock par application Windows, multi-écrans, Mission Control fin, transparence
réelle des coins arrondis, fenêtres Windows minimisées dans le Dock.

## Critères de fin

- fmt, clippy -D warnings (hôte + aarch64-pc-windows-gnullvm), cargo test, swift test
  (`--package-path app -Xswiftc -plugin-path -Xswiftc /Library/Developer/CommandLineTools/usr/lib/swift/host/plugins/testing`),
  build-guest.sh, build-app.sh (FV_APP_OUT temporaire).
- Tests purs : filtre des fenêtres, conversion de coordonnées (Retina, zone de travail), diff de
  listes, ordre Z.
- Essais réels de l'agent sur **win11-test uniquement** : `fvctl agent win11-test windows` affiche
  la liste (ouvrir le Bloc-notes et l'Explorateur via des commandes de test de l'agent, pas de
  frappes à l'aveugle), `coherence on/off` masque/restaure la barre des tâches (captures).
- La validation dans l'app sera faite par l'utilisateur sur win11.

## Mise en œuvre

### Ce qui est fait

- **Protocole** (`fv-agent-proto`, `fv-core::agent`, `fv-ffi`) : messages de la spec (`windows_update`, `window_icon`, `coherence`, `window_activate/close/minimize/restore`) plus `coherence_result`, et pour les essais `list_windows`, `start_menu`, `launch_app`/`launch_result`. `fvctl agent <vm> windows | coherence on|off [--hold] | window <id> <action> | launch | start-menu`.
- **Agent** (`guest/fv-agent/src/coherence.rs`, thread `fv-coherence`) : crochets `SetWinEventHook` + sondage de secours (500 ms), liste complète à 30 Hz au plus sans doublon, filtre et classement purs dans `logic.rs` (testés), icônes PNG 64 px, barre des tâches masquée (`SW_HIDE` + masquage automatique, réappliqué chaque seconde), zone de travail (`SPI_SETWORKAREA`).
- **App** : `CoherenceLogic.swift` (géométrie, différences de listes, ordre Z, déroulement `CoherenceFlow`, raccourcis réservés ; testés), `Coherence.swift` (miroir du framebuffer, fenêtres, entrées, sortie, menu du Dock), `KeyboardForwarder.swift` (clavier extrait de la vue Écran, partagé), menu « Présentation ▸ Cohérence » (⌃⌘C), grisé avec la raison si impossible.

### Choix

- **Bail (lease) plutôt que détection de déconnexion.** Le relais `fv-agent-relay` survit à l'app : l'agent ne voit jamais l'app tomber. L'hôte renvoie donc `coherence { enabled: true }` toutes les 2 s ; sans renouvellement pendant `lease_ms` (8 s ; 3 s minimum côté agent), l'agent restaure seul barre des tâches, zone de travail et résolution (`restore_size`). Un fichier d'état (`%LOCALAPPDATA%\Ferrovisor\coherence.state`), écrit avant toute modification, permet aussi de restaurer au redémarrage de l'assistant (plantage de l'agent, reboot).
- **Pas de réponse aux battements** : `coherence_result` n'est envoyé qu'à la première activation, à un changement de zone de travail et à la désactivation/perte du bail.
- **Ordre d'entrée** : redimensionnement à la taille de l'écran du Mac (pixels, plafonnée par `clampedDisplaySize`), attente que le framebuffer l'ait (15 s max), puis `coherence on`. Le facteur utilisé pour les coordonnées est le rapport réel framebuffer/écran (pas le facteur Retina), l'échelle de Windows en est déduite.
- **Rendu** : un miroir unique lit le framebuffer (double tampon d'IOSurface) ; chaque fenêtre porte une sous-couche montrant l'image entière décalée de −rect (`contentsGravity .resize`), rognée par la fenêtre. Pas de `contentsRect` (orientation ambiguë) ni de copie par fenêtre. La vue Écran cesse de lire pendant ce temps (`VMDisplay.readerSuspended`) : la zone modifiée est « depuis la dernière lecture », deux lecteurs se la voleraient.
- **Fenêtre Écran masquée par transparence** (alpha 0, sans souris) et non fermée : sa session reste ouverte, et SwiftUI ne déclenche pas `onDisappear`/`closeDisplay`.
- **Menu Démarrer / Recherche** : `EnumWindows` ne les renvoie pas (fenêtres `Windows.UI.Core.CoreWindow` du shell). L'agent les retrouve via les événements et des sondes `WindowFromPoint` sur l'écran, et réduit leur rectangle (transparent, plein écran) à la partie cliquable par dichotomie (`refine_extent`).
- `dwmapi.dll` ajoutée à la liste des DLL système de `build-guest.sh` ; `BTreeSet` plutôt que `HashSet` (évite `bcryptprimitives.dll`).
- Icônes PNG non compressées (blocs « stored »), redimensionnement au plus proche voisin : suffisant à 64 px, sans dépendance.

### Vérifié (VM jetable `win11-test`)

Liste des fenêtres (Bloc-notes, Explorateur, menu Démarrer), `launch`, `window activate`, barre des tâches masquée puis restaurée par `coherence off`, restauration par expiration du bail (résolution 1280×800 → 1024×768 incluse), restauration après plantage de l'assistant (fichier d'état), envoi des icônes. Tests purs : `cargo test` (agent, proto, core, ffi) et `swift test` (géométrie, différences, ordre Z, flux d'entrée).

### Corrections après l'essai réel (win11)

- **Zone de travail robuste** (`WorkAreaPolicy` dans `CoherenceLogic.swift`) : `visibleFrame` seul est peu sûr (barre des menus absente quand l'app n'est pas active, Dock qui apparaît). Haut = max(écart `visibleFrame`, encoche `safeAreaInsets.top`, barre mesurée, 24 pt) : jamais 0 ; Dock retiré de la zone (bas, côtés) s'il est en masquage automatique (`com.apple.dock autohide`). Recalculée à chaque battement (2 s) et immédiatement sur `didChangeScreenParametersNotification` (la Cohérence ne se quitte plus que si la géométrie de l'écran change).
- **Fenêtres maximisées recadrées** (agent, `fit_maximized`) : après chaque changement de zone, entrée, sortie, et chaque seconde, les fenêtres maximisées dont le rectangle DWM n'est pas la zone sont replacées par `SetWindowPos` (asynchrone) en compensant les bordures invisibles (`maximized_target`, testé) ; trois essais par cible au plus. Journal : zone demandée/mise à jour, recadrages.
- **Cause du scintillement d'Edge** (reproduit sur win11-test) : `SPI_SETWORKAREA` avec `SPIF_SENDCHANGE` fait recalculer la zone par l'Explorateur (barre des tâches en masquage automatique) qui la remet à l'écran entier, puis l'agent la réimposait chaque seconde : les fenêtres maximisées oscillaient entre les deux zones. Corrigé : pas de diffusion (la zone tient), et `taskbar_visible` ne prend plus pour visible une barre masquée automatiquement (≥ 8 px à l'écran requis), ce qui évitait un masquage répété chaque seconde.
- **WARN « zone de travail non rétablie »** : à la sortie, l'hôte rétablit la résolution en même temps qu'il envoie `coherence off` ; la zone d'avant (taille d'écran de la Cohérence) dépassait l'écran en cours de changement et `SPI_SETWORKAREA` la refusait. La restauration recalcule désormais la cible à chaque essai (jusqu'à 10 × 400 ms), accepte une zone déjà en place, journalise le code d'erreur, puis recadre les fenêtres maximisées.
- **Menu Présentation** : les commandes sont dans le menu Présentation du système (`CommandGroup(after: .toolbar)`), plus de second menu du même nom.
- **Raccourcis des menus avant l'invité** (`KeyboardForwarder.performKeyEquivalent`, donc fenêtre Écran capturée et fenêtres Cohérence) : tout raccourci d'un élément activé du menu principal (⌃⌘C, ⌥⌘S…) est exécuté par l'app ; seules les actions d'édition standard (copier, couper, coller, tout sélectionner, annuler…) restent à Windows.
- **Pointeur** : l'image du pointeur de Windows est dessinée dans le framebuffer recopié. L'agent remplace les pointeurs système par un pointeur transparent pendant la Cohérence (`SetSystemCursor`) et les recharge à la sortie (`SPI_SETCURSORS`, aussi après plantage) ; les fenêtres montrent la flèche du Mac (forme du pointeur Windows non transmise : pas de pseudo-encodage Cursor). Mesuré sur win11-test à 3024×1964 : un point RFB (x, y) donne exactement (x−1, y−1) pour `GetCursorPos` (arrondi de QEMU), donc pas de décalage de correspondance côté invité ; `windowsPoint` est testé (coins, barre des menus). Si un décalage subsiste dans l'app, activer `FV_DEBUG_COHERENCE=1` : les cadres réels des NSWindow différents du cadre voulu sont journalisés (et réimposés).
- **Fenêtres invisibles** : une fenêtre `WS_EX_LAYERED` d'opacité 0 est traitée comme transparente aux clics et écartée (pas de NSWindow qui vole la souris).
- **Journalisation des oscillations** : agent (`agent.log`) : chaque changement de rectangle ou de rang Z d'une fenêtre (plafonné à 400 lignes par session) ; app : `FV_DEBUG_COHERENCE=1` journalise mises à jour, ordre Z et cadres corrigés sur stderr.
- Vérifié sur win11-test : Edge maximisé recadré à (0, 66, 3024×1898), stable (plus d'oscillation), recadré sur 3024×1916 à `coherence off` et sur 1280×752 à l'expiration du bail avec changement de résolution, sans WARN.

### Deuxième essai réel (win11) : corrections

- **A. Fenêtres sous la barre des menus** (agent) : `constrain_target` (pure, testée, `logic.rs`) ramène toute fenêtre `Normal`/`Dialog` non maximisée et non plein écran dont le haut (rectangle DWM) est au-dessus de la zone de travail, ou dont la barre de titre (40 px) sort par le bas, par `SetWindowPos` asynchrone (`SWP_NOSIZE|SWP_NOZORDER|SWP_NOACTIVATE`, sans `NOSIZE` si la hauteur doit aussi être réduite, seulement si la fenêtre est redimensionnable). Appliqué à chaque publication de liste (≤ 500 ms), trois essais par cible. **Pas de lutte contre l'utilisateur** : crochet `EVENT_SYSTEM_MOVESIZESTART` ; rien n'est corrigé tant que le déplacement dure (30 s max si la fin est perdue), la correction part à `MOVESIZEEND`. Vérifié sur win11-test : Explorateur glissé à y = 32 : inchangé pendant le glisser, puis ramené à y = 66 (journal « ramenée dans la zone »).
- **B. Pointeur de Windows** : le pointeur est composé **par l'invité** dans le framebuffer (une capture `screendump` montre la flèche en Cohérence off, pas en Cohérence on avec les pointeurs transparents : `SetSystemCursor` fonctionne sur win11-test). Le pseudo-encodage RFB Cursor (-239) n'aiderait pas ici : il ne transporte que le curseur *matériel* signalé par QEMU, que viogpudo n'utilise pas (fv-display ne l'annonce pas aujourd'hui, et rien n'est incrusté par QEMU). On garde donc `SetSystemCursor`, rendu observable et durci : journal INFO « N pointeurs système remplacés » (ERROR avec API et code d'erreur au premier échec, avertissement envoyé à l'hôte), 14 pointeurs obligatoires + `IDC_PIN`/`IDC_PERSON`, et **contrôle chaque seconde** (`LoadCursor` + contenu du masque) : si Windows a rechargé ses pointeurs (échelle, thème, résolution), ils sont masqués de nouveau (journal). Limite : un pointeur *propre à l'application* (Chromium, jeux) n'est pas un pointeur système et reste visible. Une vraie forme de pointeur côté Mac (NSCursor) exigerait de lire la forme courante dans l'invité (`GetCursorInfo`) et de la transmettre : à faire en 6b.
- **C. Souris** (`PointerSequencer`, pure, testée) : position de l'**événement** (`locationInWindow` converti en écran) et non `NSEvent.mouseLocation` au moment du traitement ; un appui est toujours précédé d'un `PointerEvent` de position (mêmes boutons), le relâchement part à sa position après un déplacement bouton maintenu ; ordre déplacement → appui → relâchement ; un appui reçu bouton déjà enfoncé, ou un déplacement sans glisser alors qu'on croit un bouton enfoncé (relâchement perdu parce qu'une fenêtre a été fermée sous le pointeur), est corrigé par un relâchement explicite ; relâchement de tout à la perte d'activation de l'app. **Activation** : un clic qui rend une fenêtre clé n'envoie plus `window_activate` (Windows l'active lui-même, et `AttachThreadInput` / la touche Alt simulée perturbaient le clic et la sélection). Les `NSWindow` ne sont jamais recréées pour un changement de cadre ou de rang Z (test `changementDeCadreNeRecreePas`). `FV_DEBUG_COHERENCE=1` journalise chaque événement souris (type, fenêtre, point, `clickCount`, point Windows) et chaque `PointerEvent` RFB envoyé. Non essayé dans l'app réelle (interdit) : à valider.
- **D. Fenêtres fantômes** : l'agent surveillait déjà SHOW/HIDE/DESTROY (plage 0x8001-0x800C) ; il journalise maintenant aussi « fenêtre … disparue ». Côté app, cause probable : les listes sont livrées au fil principal par des `Task` non ordonnées, une liste ancienne ressuscitait une fenêtre. Corrections : `WindowsSeqGate` (liste de numéro ≤ au dernier appliqué ignorée), purge à chaque liste (`CoherencePurge`, toute NSWindow absente de la liste est fermée), `make` ferme une éventuelle fenêtre de même identifiant, et liste complète redemandée toutes les 5 s.
- **E. Rafale de `mount_share`/`mount_transfer`** : chaque lien hôte (app, chaque `fvctl`) envoie `Hello` en se connectant ; le relais rejoue le `Hello` de l'agent à tous et chaque lien réagit en demandant les montages. Corrigé à deux niveaux : lien hôte (`mount_due` : une demande par type et par 10 s) et agent (`Coalesce` : une demande identique en moins de 5 s n'est pas refaite, son résultat est rejoué ; réinitialisé par un démontage). Vérifié : 4 clients simultanés → un seul montage réel dans le journal.
- À noter pour les essais : une app Ferrovisor en cours qui voit `win11-test` remet l'agent embarqué dans l'app (`update_agent_if_needed`, une fois par connexion au relais) ; refaire `agent update` après cette première remise.

### Troisième essai réel (win11) : corrections

- **Déplacement d'une fenêtre par sa barre de titre dans le mauvais sens.** Depuis 32fde0c la position venait de `locationInWindow` convertie avec le cadre de la NSWindow ; or pendant le glisser cette NSWindow suit la fenêtre Windows (cadre mis à jour en retard par `windows_update`) : rétroaction et dérive. La position est maintenant **globale** : `CGEvent.location` de l'événement (coordonnées Quartz, au moment de l'événement), retournée avec la hauteur de l'écran principal (`GlobalPointer.macPoint`), à défaut `NSEvent.mouseLocation`, puis `windowsPoint(forMac:)`. Elle ne dépend plus d'aucun cadre de fenêtre, ce qui vaut aussi pour le redimensionnement par un bord et le dépôt de fichiers (déjà en coordonnées globales). Les autres apports de 32fde0c (position avant appui, ordre, relâchement) sont conservés. Test pur : glisser pendant lequel le cadre de la fenêtre change, les points suivent la souris.
- **Entrée en Cohérence juste après l'ouverture de l'Écran.** Le redimensionnement automatique de la fenêtre Écran (en vol ou tardif) écrasait celui de la Cohérence. À l'entrée, la taille imposée remplace toute demande de la fenêtre (en attente ou à venir : ignorées tant que la Cohérence est active), et `coherence on` n'est envoyé que lorsque (1) le framebuffer a la taille voulue, (2) il l'a **depuis 0,6 s** sans changer, (3) plus aucune demande de redimensionnement n'est en vol. Si Windows change de résolution pendant l'entrée (ou dans les 3 s qui suivent l'activation), le flux repasse **une fois** par le redimensionnement et renvoie `coherence on` (zone de travail recalculée) avant d'abandonner ; l'activation n'est pas rejouée (fenêtres déjà montrées).
- **Agent** : une zone de travail refusée (par ex. plus grande que l'écran actuel) n'est plus journalisée en WARN chaque seconde : elle est réessayée à chaque passage, un seul WARN (avec la taille d'écran) par taille d'écran, et un INFO quand elle finit par s'appliquer (`WarnOnce`).
- Pas encore revalidé en réel : le glisser de fenêtre, le redimensionnement par un bord, le dépôt de fichiers et l'entrée juste après l'ouverture de l'Écran sont à refaire sur win11.

### Quatrième essai réel (win11) : corrections

- **1. Écran de Windows en veille.** Windows éteint l'écran après quelques minutes sans entrée et n'y applique pas les changements de résolution. `VMDisplay.wakeGuest` (appui-relâchement de Maj, code macOS 56, par RFB, plus le dernier pointeur rejoué au même point et mêmes boutons ; limité à un réveil par 10 s sauf `force`) est appelé : à l'entrée en Cohérence **avant toute demande de résolution** (la demande part 0,8 s plus tard : `setCoherence(notBefore:)`) ; à l'ouverture de la fenêtre Écran (`viewDidMoveToWindow`) ; au survol de la fenêtre Écran non capturée (`mouseEntered`, même limite). Le pointeur de Windows ne suit pas le survol non capturé (évalué : deux pointeurs à l'écran, comportement trompeur) : seul le réveil est envoyé. Tant que la taille n'est pas prise, `CoherenceFlow` renvoie `.wake` à 3,5 s, 7 s et 10,5 s après le début de l'étape (le premier réveil est celui de l'entrée), l'app réveille et `ResizePlanner.retryRejected` retire le refus de la taille pour la redemander ; abandon à 20 s (au lieu de 15). Une reprise (résolution changée) réveille aussitôt. Tests purs : réveils programmés, pas de réveil quand la taille est prise, abandon après les réveils, relance d'une taille refusée, limite de fréquence.
- **2. Fenêtre Écran invisible après une entrée avortée.** `AppWindowHider` (pure, testée) remplace la liste de fenêtres masquées : `restore` est idempotent, `hide` n'écrase jamais l'état d'une fenêtre déjà masquée, et une opacité mémorisée quasi nulle (reste d'un masquage antérieur) est rendue à 1 avec la souris active. `exit` (toute sortie : normale, abandon, erreur, agent déconnecté, VM arrêtée, `⌘Q`) commence par `restoreAppWindows()` : fenêtres rendues, `VMDisplay.resumeReader()` (`readerSuspended = false` et `needsFullRefresh`, que la vue Écran traite en refaisant une copie complète à sa prochaine image, même si le miroir n'a jamais tourné) ; `enter` fait de même au départ. Le noir « jusqu'au clic » venait en réalité de l'écran de Windows éteint (point 1), que le réveil à l'ouverture et au survol rallume.
- **3. Redimensionnement par un bord.** Protocole : `WindowInfo.grab` (`Margins`, champ optionnel, absent chez un ancien agent) = `GetWindowRect` − cadre DWM par côté (`grab_margins`, ≥ 0, plafonné à 48 px), seulement pour les fenêtres `Normal`/`Dialog` avec `WS_THICKFRAME` et sans `WS_MAXIMIZE` (`grab_for`, testé) ; relayé par `WinInfo.grab` (`PixelMargins`). Hôte : le cadre de la NSWindow est élargi de ces marges (`CoherenceLayout.macFrame(for:grab:)`, plafonnées une seconde fois par `GrabPolicy`, jamais pour menus, info-bulles, fenêtres minimisées) ; la vue rogne le framebuffer à la partie visible (`clipLayer`) et peint les marges d'un noir d'opacité 2 % (un pixel tout à fait transparent laisserait la souris traverser jusqu'au bureau du Mac ; la fenêtre est non opaque seulement quand elle a des marges). La souris y est transmise en coordonnées globales, donc exactement comme dans la fenêtre. Pointeur : `GrabGeometry.cursorRects` (zones sans recouvrement : bords gauche-droite, haut-bas, coins ↖↘ et ↗↙, marge + 3 pt à l'intérieur, coins d'au moins 12 pt) traduites en `NSCursor.resizeLeftRight`/`resizeUpDown`/`frameResize(position:directions:)` (macOS 15, déjà la cible) ; flèche à l'intérieur. La marge ne couvre que l'écart que Windows traite de toute façon comme sa propre bordure (≈ 8 px à 100 %, 4 pt à 200 %) ; une fenêtre Mac voisine perd donc au plus ces 4 pt de chaque côté, et seulement sous une fenêtre Windows redimensionnable non maximisée (l'ordre Z reste celui de Windows : une fenêtre au-dessus recouvre la marge).
- Non revalidé en réel : le seuil d'opacité à partir duquel le serveur de fenêtres du Mac laisse passer la souris (2 % attendu suffisant ; sinon augmenter l'opacité dans `CoherenceView.applyGeometry`), l'effet du réveil par RFB sur l'écran éteint de win11, la forme exacte des curseurs diagonaux.

### Limites connues

- L'interface de l'app (fenêtres, clavier, souris, Dock) n'a pas pu être essayée dans cette session (pas de seconde instance de l'app) : elle compile, sa logique est testée, mais à valider à la main (ci-dessous).
- Un seul écran (écran principal) ; pas de Mission Control, d'icônes Dock par application, de coins arrondis transparents ni de fenêtres minimisées dans le Dock (6b).
- Le glisser Windows → Mac depuis une fenêtre de Cohérence n'est pas géré (le dépôt Mac → Windows l'est) ; le presse-papiers (texte et fichiers) est inchangé.
- La barre des tâches peut réapparaître jusqu'à 1 s (réappliquée chaque seconde). La touche Windows bascule le menu Démarrer : sensible aux doubles envois.
- Plein écran de la fenêtre Écran : la Cohérence est refusée (quittez le plein écran d'abord). Un changement de configuration des écrans la quitte.

### À valider dans l'app

1. Ouvrir l'Écran d'une VM avec agent connecté, ⌃⌘C : l'écran passe à la résolution du Mac, la fenêtre disparaît, chaque fenêtre Windows apparaît, sans fond d'écran ni barre des tâches.
2. Souris et clavier dans les fenêtres (⌘Q, ⌘Tab, ⌘Espace restent au Mac), menus contextuels et Démarrer (menu du Dock), premier clic sur une fenêtre inactive.
3. Presse-papiers texte/fichiers et dépôt de fichiers depuis le Finder.
4. Sortie par ⌃⌘C, par le Dock, en quittant l'app (⌘Q) et en la tuant (`kill -9`) : barre des tâches, zone de travail et résolution reviennent (par bail, en moins de 10 s, dans le dernier cas).

## Glisser hors de la fenêtre (cinquième essai réel)

- **Défaut** : pendant un glisser, les mouvements étaient perdus dès que le pointeur sortait de la NSWindow Cohérence (bord droit tiré de 200 pt en 3 pas : seul le premier pas appliqué). Cause exacte non établie sans l'app réelle (AppKit devrait livrer les `mouseDragged` à la vue d'appui ; une fenêtre qui rétrécit, un `ignoresMouse` ou un panneau non activant peuvent rompre la chaîne) ; la correction ne dépend plus de la livraison par la vue.
- **Correction** : `DragRelay` (pure, testée, `CoherenceLogic.swift`) suit les boutons tenus. À l'appui dans une fenêtre Cohérence, `CoherenceController` installe, pour la durée du glisser, un moniteur **global** (pointeur sur une autre application ou le bureau) et un moniteur **local** (autre fenêtre de l'app, y compris une autre fenêtre Cohérence) sur `…MouseDragged` et `…MouseUp`. Ils appellent le même `mouse(…)` que les vues, en coordonnées globales (`CGEvent.location`). Les doublons (pointeur dans la fenêtre : la vue et le moniteur reçoivent le même événement) sont écartés par horodatage + nature (`acceptDrag`/`acceptRelease`). Les moniteurs sont retirés au relâchement du dernier bouton, à la sortie de la Cohérence, à l'entrée et à la perte d'activation.
- **Garde-fou** : un minuteur (0,25 s) compare les boutons suivis à `NSEvent.pressedMouseButtons` ; un bouton relevé sans relâchement vu est relâché chez l'invité à la position courante (`DragRelay.lost`).
- Aucune NSWindow n'est reconstruite ni réordonnée pour cela (déjà le cas : cadre/Z mis à jour en place).
- Tests : `glisserHorsCadreTransmisSansDoublons`, `glisserRelacheManqueCorrige`. À valider en réel : bord droit tiré en 3 pas, barre de titre rapide, sélection de texte débordant, glisser d'un fichier entre deux Explorateurs. Les moniteurs globaux de souris ne demandent pas de permission d'accessibilité (à confirmer).
