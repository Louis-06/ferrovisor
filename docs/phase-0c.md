# Phase 0c — Écran de la VM dans une fenêtre Ferrovisor

Objectif : l'écran, le clavier et la souris de la VM passent par une fenêtre de l'app Ferrovisor
au lieu de la fenêtre QEMU (`-display cocoa`). C'est le socle de la résolution dynamique, du Retina
et, plus tard, du mode Cohérence.

## Choix techniques

- **Transport : VNC (RFB 3.8) sur socket Unix local**, `-display none -vnc unix:<run>/vnc.sock`.
  D-Bus est exclu (pas de démon D-Bus sur macOS). Le client RFB est écrit **en Rust** (pas de
  bibliothèque VNC externe) : il servira aussi de modèle pour l'abstraction d'affichage du futur VMM.
- **Abstraction** : trait Rust `DisplaySource` (connexion, framebuffer, événements d'entrée).
  Implémentation actuelle `VncSource` ; le VMM natif fournira plus tard une autre implémentation.
- **Clavier indépendant de la disposition** : l'extension RFB **QEMU Extended Key Event**
  (pseudo-encodage −258, message client 255/0) envoie le **scancode PC (XT/set 1)** physique en plus
  du keysym. Indispensable : le Mac de l'utilisateur est en AZERTY français, Windows aussi ;
  avec de simples keysyms, QEMU traduirait via une table en-us et les touches seraient fausses.
  → Table de correspondance `macOS keyCode (kVK_*) → scancode XT` (y compris touches étendues
  0xE0, pavé numérique, F1–F12, flèches, Cmd → touche Windows, Option → Alt, touche ISO `<>`
  (kVK_ISO_Section → 0x56), `@#` en haut à gauche du clavier français).
- **Souris absolue** : le périphérique `usb-tablet` existe déjà ; `PointerEvent` RFB en coordonnées
  framebuffer. Molette : boutons 4/5 (vertical), 6/7 (horizontal).
- **Encodages RFB supportés** : Raw (0), CopyRect (1), DesktopSize (−223),
  ExtendedDesktopSize (−308, lecture seule pour l'instant), QEMU Extended Key Event (−258).
  Optionnel si simple : Cursor (−239) pour afficher le curseur invité côté Mac.
  Pas de compression : le transport est local (socket Unix), Raw est le plus rapide.

## Rust

### Nouveau crate `crates/fv-display`
- `rfb` : client RFB 3.8 minimal, `std` + threads (pas de tokio) :
  handshake (sécurité « None »), ServerInit, SetPixelFormat (32 bpp, BGRA little-endian, profondeur 24),
  SetEncodings, FramebufferUpdateRequest incrémental en boucle, décodage des rectangles dans un
  framebuffer partagé, gestion du redimensionnement.
- `Framebuffer` : `Arc<Mutex<…>>` (ou double tampon) contenant largeur, hauteur, stride, pixels BGRA,
  numéro de génération, et l'union des zones modifiées depuis la dernière lecture.
- `keymap` : table `mac_keycode_to_xt(u16) -> Option<u32>` donnant directement la valeur du champ
  `keycode` du message QEMU Extended Key Event (`u8 255, u8 0, u16 down, u32 keysym, u32 keycode`).
  Convention RFB : scancode XT d'un octet < 0x7f → tel quel ; scancode étendu `0xE0 xx` (xx < 0x7f)
  → `0x80 | xx` (ex. flèche haut `E0 48` → `0xC8`, Ctrl droit `E0 1D` → `0x9D`, Windows gauche
  `E0 5B` → `0xDB`). Le keysym envoyé à côté est indicatif (QEMU utilise le keycode) : envoyer un
  keysym plausible ou 0. Tests unitaires sur toute la table (lettres, chiffres, touches étendues).
- `VncSource::connect(path)`, `send_key(mac_keycode, down)`, `send_pointer(x, y, buttons)`,
  `send_scroll(dx, dy)`, `snapshot()` (copie ou verrou en lecture), `close()`. Thread de lecture
  dédié ; reconnexion non nécessaire (la session se termine avec la VM).
- Tests : un **faux serveur RFB** dans les tests (socket Unix temporaire) qui envoie un
  framebuffer Raw, un CopyRect et un DesktopSize, et vérifie les messages client reçus
  (SetEncodings, clé étendue, pointeur).

### `fv-config` / `fv-backend`
- `DisplayConfig` gagne `frontend: DisplayFrontend { App, QemuWindow }`, défaut `App`
  (sérialisé en snake_case ; les configs existantes sans ce champ prennent `App` via `serde(default)`).
- QEMU : `App` → `-display none -vnc unix:<run>/vnc.sock` (vérifier la longueur du chemin comme
  pour les autres sockets) ; `QemuWindow` → `-display cocoa` comme aujourd'hui.
- `fvctl start --qemu-window` force le frontend QEMU pour ce lancement, sans modifier la config.
- `VmBundle::vnc_socket()`.

### `fv-ffi`
- Objet `DisplaySession` (UniFFI) : `DisplaySession::open(vm_name)`, `send_key(keycode: u16, down: bool)`,
  `send_pointer(x: u32, y: u32, buttons: u8)`, `send_scroll(dx: i32, dy: i32)`, `size() -> DisplaySize`,
  `close()`.
- **Accès aux pixels sans copie inutile** : UniFFI ne gère pas les pointeurs bruts. Ajouter dans
  `fv-ffi` une petite ABI C manuelle (`#[no_mangle] extern "C"`) déclarée dans un en-tête
  `fv_display.h` placé à côté de l'en-tête généré :
  `fv_display_acquire(session_handle, *mut FvFrame) -> bool` (renvoie pointeur, largeur, hauteur,
  stride, génération, zone modifiée, et garde le verrou) / `fv_display_release(session_handle)`.
  `DisplaySession::handle() -> u64` fournit la poignée. Documenter la sûreté (durée de vie,
  thread). Si cette approche bloque, repli acceptable : `copy_frame_if_changed(since_generation)
  -> Option<Frame>` avec `Vec<u8>`, mais le signaler.

## Swift

- Nouvelle scène `WindowGroup("Écran", id: "display", for: String.self)` (nom de la VM) :
  fenêtre de l'écran de la VM, titre = nom de la VM.
- `VMDisplayView` : `NSViewRepresentable` autour d'une `NSView` adossée à un `CAMetalLayer` ou à
  un `CALayer` dont le `contents` est un `CGImage`/`IOSurface` mis à jour à chaque nouvelle génération
  (CVDisplayLink / `CADisplayLink` de NSView sur macOS 14+, à 60 Hz max ; ne recopier que si la
  génération change). Le plus simple qui tient 60 fps en 1920×1080 sur Apple Silicon.
  Mise à l'échelle avec rapport d'aspect conservé, fond noir, filtrage linéaire.
- Entrées : la vue devient `firstResponder` au clic ; `keyDown`/`keyUp`/`flagsChanged` → `send_key`
  avec `event.keyCode` (les modificateurs via `flagsChanged` : détecter appui/relâche par touche) ;
  souris (déplacement, clics gauche/droit/milieu, glisser, molette) → coordonnées converties dans
  l'espace du framebuffer. Les raccourcis ⌘ ne doivent pas déclencher les menus de l'app quand la
  vue a le focus (sauf ⌘Q ? non : tout envoyer à l'invité, et prévoir le menu pour quitter).
  **Libération du clavier/souris** : Ctrl+Option (les deux ensemble) rend la main au Mac ; afficher
  une petite indication dans la barre de titre ou en surimpression au premier focus.
- Curseur Mac masqué au-dessus de la vue quand la VM a le focus (l'invité dessine le sien avec ramfb).
- `DetailView` : bouton « Afficher l'écran » (actif si la VM tourne et que le frontend est `App`) ;
  la fenêtre s'ouvre automatiquement après un « Démarrer » réussi. Si la VM s'arrête, la fenêtre
  affiche « Machine virtuelle arrêtée » puis se ferme après 2 s.
- Corriger les libellés de boutons tronqués de `DetailView` (phase 0b) : regrouper Démarrer/Arrêter/
  Forcer en `ControlGroup` ou passer en icônes + `help`, et laisser la vue s'élargir.

## Tests et critères de fin

- Rust : fmt, clippy `-D warnings`, test (dont faux serveur RFB et table de touches).
- `scripts/build-app.sh` réussit sans avertissement Swift.
- **Test réel sans toucher à la VM `win11`** : une VM de test sans ISO dans un `FV_HOME` du scratchpad
  (1 vCPU, 1 Gio) démarre jusqu'au shell UEFI ; `fv-display` doit pouvoir s'y connecter et obtenir un
  framebuffer non vide (ex. petit binaire d'exemple `examples/vnc_dump.rs` qui écrit un PNG ou PPM).
  Arrêter la VM de test ensuite.
