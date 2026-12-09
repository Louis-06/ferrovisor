# Phase 2a — Traduction clavier Mac → Windows

Problème : l'utilisateur a un clavier Mac AZERTY français. Ferrovisor transmet des scancodes
physiques ; Windows les interprète avec sa disposition « Français (France) » de PC. Toutes les
touches dont le caractère diffère entre Mac et PC sont fausses (`@`, `#`, `<`, `>`, `{`, `}`, `[`,
`]`, `|`, `\`, `~`, `€`, `…`, chiffres/ponctuation de la rangée du haut selon Maj, etc.).

Solution (côté Mac uniquement, rien à installer dans Windows) : un mode **« Traduire les
caractères »** (par défaut) dans lequel Ferrovisor envoie, pour chaque caractère imprimable que
macOS a produit, la combinaison de touches qui produit **le même caractère** sous la disposition
Windows cible. Le mode **« Positions physiques »** actuel reste disponible (jeux, raccourcis).

## Règles de décision (Swift, `DisplayNSView`)

Pour chaque `keyDown` en mode Traduire :
1. Touches non imprimables (flèches, F1–F12, Échap, Tab, Entrée, Retour arrière, Suppr, Début/Fin,
   PgPréc/PgSuiv, pavé numérique en mode navigation) → **positionnel**, comme aujourd'hui.
2. Si ⌘ ou Ctrl est enfoncé → **positionnel** (raccourcis : ⌘ = touche Windows, Ctrl+C, etc.).
   Exception : aucune.
3. Sinon, lire `event.characters` (caractères **après** modificateurs Maj/Option et touches mortes) :
   - chaîne vide (touche morte en attente, ex. `^`) → ne rien envoyer, attendre la frappe suivante ;
   - un ou plusieurs caractères → pour chacun, demander à Rust la séquence Windows
     (`DisplaySession.send_char(ch)`) ;
   - si Rust renvoie « inconnu » → repli positionnel pour cette frappe.
4. `keyUp` d'une touche traduite : rien (la séquence envoyée contient déjà appui + relâchement).
   Les modificateurs physiques Maj/Option ne sont **pas** transmis à l'invité tant qu'aucune touche
   positionnelle ne les nécessite : en mode Traduire, `flagsChanged` sur Maj/Option ne fait que mettre
   à jour l'état local ; la réconciliation (`ModifierSync`) n'est appliquée qu'avant une frappe
   positionnelle. Ctrl et ⌘ restent transmis immédiatement.
5. Répétition (`isARepeat`) d'une touche traduite : renvoyer la séquence (la répétition invitée
   ne peut pas fonctionner puisqu'on relâche immédiatement).

## Rust (`fv-display`, nouveau module `charmap.rs`)

- `enum GuestLayout { WindowsFrench }` (extensible : `WindowsUs`, `WindowsSwissFrench`, …).
- `fn char_sequence(layout, ch: char) -> Option<Vec<Stroke>>` où `Stroke` = liste de scancodes XT
  (encodage QEMU déjà utilisé : étendus `0x80 | xx`) à presser dans l'ordre puis relâcher en ordre
  inverse. Modificateurs : Maj gauche `0x2A`, **AltGr = Alt droit étendu `E0 38` → `0xB8`**
  (Windows interprète Alt droit comme AltGr sur la disposition française).
- Table **complète** de la disposition Windows « Français (France) » (AZERTY, KBDFR) :
  - lettres minuscules/majuscules (`a`–`z`, `A`–`Z`), position AZERTY (a↔q, z↔w, m sur `;`) ;
  - rangée du haut : `&é"'(-è_çà)=` sans Maj, `1234567890°+` avec Maj, AltGr : `~#{[|`\^@]}` sur
    2–0, `)`, `=` (`~` et `` ` `` et `^` sont des **touches mortes** sous AltGr : produire le caractère
    seul = touche morte puis Espace) ;
  - `²` (touche à gauche du 1), `^`/`¨` (touche morte à droite de P : `^` seul = morte + Espace),
    `$`/`£`/`¤` (AltGr), `ù`/`%`, `*`/`µ`, `<`/`>` (touche ISO `0x56`), `,`/`?`, `;`/`.`,
    `:`/`/`, `!`/`§`, `€` (AltGr+E) ;
  - **caractères accentués composés** via touches mortes : `â ê î ô û` (^ puis voyelle),
    `ä ë ï ö ü ÿ` (¨ = Maj+^ puis voyelle), majuscules `Â Ê Î Ô Û Ä Ë Ï Ö Ü`, `ã õ ñ Ã Õ Ñ`
    (AltGr+é = ~ mort puis lettre), `à è ì ò ù` / majuscules via `` ` `` mort (AltGr+è) ;
  - `é è ç à ù` directs ; `È À Ù Ì Ò` et majuscules : touche morte `` ` `` + lettre (Maj) ;
    `É Ç` : pas de touche directe ni d'accent aigu mort sous KBDFR → repli Alt + pavé numérique
    (correction de la spec initiale, qui y renvoyait aussi `È À`) ;
  - `³`, `ÿ`/`Ÿ` : `ÿ` via ¨ + y, `Ÿ` et `³` par le repli ; Maj+`²` ne produit rien ;
  - AltGr+9 est aussi une touche morte `^` : on utilise la touche `^` dédiée pour le `^` seul ;
  - espace, espace insécable (AltGr+Espace ? non présent sous KBDFR → repli).
- **Repli universel** pour tout caractère absent de la table : séquence Alt + pavé numérique
  (`Alt` maintenu, `0` puis le code décimal Windows-1252 sur le pavé numérique, Alt relâché)
  si le caractère existe en Windows-1252 ; sinon `None`. Documenter que ce repli ne marche que dans
  les applications Windows classiques.
- Tests unitaires exhaustifs : chaque caractère ASCII imprimable (0x20–0x7E) a une séquence ;
  vérifications ciblées (`@` = AltGr+0 → `[0xB8, 0x0B]`, `a` = `[0x10]`, `A` = `[0x2A, 0x10]`,
  `ê` = `[[0x1A], [0x12]]`, `<` = `[0x56]`, `>` = `[0x2A, 0x56]`, `€` = `[0xB8, 0x12]`).
- `VncSource::send_char(layout, ch) -> Result<bool>` : envoie chaque `Stroke` (appuis puis
  relâchements en ordre inverse, keysym 0), renvoie `false` si inconnu. Pas de délai artificiel.

## Configuration, FFI, App

- `VmConfig.keyboard: KeyboardConfig { mode: Translate | Physical, guest_layout: WindowsFrench }`
  (serde default : Translate, WindowsFrench).
- FFI : `DisplaySession.send_char(ch: String) -> bool`, `set_layout(...)` si utile ;
  `VmInfo.keyboard_mode` ; `FvManager.set_keyboard_mode(name, mode)`.
- App :
  - menu de la fenêtre Écran « Clavier » : « Traduire les caractères (recommandé) » /
    « Positions physiques » (coché selon la config, modifiable VM en marche, persisté) ;
  - ligne « Clavier » dans `DetailView`.
- `FV_DEBUG_KEYS=1` : tracer aussi la décision (traduit / positionnel / touche morte en attente).

## Notes d'implémentation
- `Stroke` est une énumération : `Chord(Vec<scancode>)` (pressées dans l'ordre, relâchées à
  l'envers) ou `Hold { held, taps }` (Alt maintenu pendant les frappes du pavé numérique : un
  `Chord` ne peut pas l'exprimer).
- Mode Traduire : Verr. maj. n'est **pas** transmis à l'invité (les majuscules sont envoyées avec
  Maj explicite ; un Verr. maj. actif côté Windows les inverserait et change `é`→`É`).
- `performKeyEquivalent` ne prend la main que pour ⌘/Ctrl en mode Traduire ; le reste passe par
  `keyDown`.

## Critères de fin
- fmt, clippy `-D warnings`, `cargo test`, `swift test --package-path app`, `scripts/build-app.sh`
  sans avertissement Swift.
- Test réel sur une VM de test (shell UEFI) : `vnc_dump` avec une option pour envoyer des
  caractères (`VNC_CHARS="echo @#{}<>"`) — le shell UEFI utilise une disposition US, donc on ne
  peut **pas** y valider la table française : vérifier seulement que les séquences partent
  (trace) et que rien ne reste enfoncé. La validation réelle se fera sur Windows par Opus.
- La VM `win11` réelle (utilisée par l'utilisateur) n'est pas touchée.
