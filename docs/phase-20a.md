# Étape 20a : résolution de l'écran modifiable (Windows et Linux)

Objectif : changer la résolution de l'écran d'une VM depuis ses réglages, comme dans Parallels, sans casser le
comportement d'origine (la résolution suit la fenêtre).

## Réglages

| Réglage | Valeurs | Défaut |
|---|---|---|
| Mode | `fit` (ajusté à la fenêtre) ou `fixed` (résolution fixe) | `fit` |
| Résolution fixe | LARGEURxHAUTEUR | aucune (en mode `fixed` sans résolution : l'invité n'est pas touché, ancien comportement) |
| Haute résolution (Retina) | oui / non, utile en mode `fit` seulement | oui |
| Échelle de l'invité | 100, 125, 150, 200 % ou automatique | automatique (200 % en `fit` Retina, 100 % sinon) |

Configuration (`config.json`, section `display`) : `resize` (existant : `auto` = fit, `fixed`), nouveaux champs
`fixed_resolution {width, height}` et `scale_percent`, absents tant qu'ils ne sont pas utilisés (les anciennes
configurations se lisent à l'identique, mode `fit`). Passer de `fixed` à `fit` garde la résolution mémorisée.

### Validation (`fv_config::Resolution::normalize`, une seule source pour l'app et `fvctl`)

- minimum 640x480, maximum 5120x2880 ;
- surface au plus 3840x2400 pixels : c'est la taille de départ du virtio-gpu de `fv-vmm`, et le BAR0 de 64 Mio lève la
  limite de 16 Mio du pilote Windows `viogpudo` (voir `docs/phase-2c.md`). 3840x2160 passe, 5120x2880 est refusé ;
- largeur arrondie vers le bas à un multiple de 8 (exigence du pilote et du protocole de redimensionnement) : 1366x768
  devient 1360x768, et le dit ;
- échelle : 100, 125, 150 ou 200.

## Où ça se règle

- **App** : section « Écran » de la fiche de la VM (`DisplaySettingsSection.swift`) : sélecteur « Ajuster à la
  fenêtre » / « Résolution fixe », liste (11 résolutions courantes + tailles natives des écrans du Mac), saisie
  personnalisée bornée (message d'erreur du cœur Rust), Retina (mode `fit`), échelle. La logique pure est dans
  `DisplaySettingsLogic.swift` (testée). Le menu « Affichage » de la fenêtre Écran garde son interrupteur ; en mode
  fixe la fenêtre met l'image à l'échelle avec des bandes (aspect conservé, la souris suit).
- **`fvctl display VM [--mode fit|fixed] [--resolution 1920x1080] [--retina on|off] [--scale 150|auto] [--no-apply]`** :
  sans option, affiche le réglage ; `--resolution` seul implique `--mode fixed`.

## Application

- **VM arrêtée** : prise au démarrage. En mode `fixed`, la résolution est passée à `fv-vmm` par `--gpu-size` (Linux :
  toujours ; Windows : seulement en mode fixe, sinon le défaut 3840x2400 du moteur est gardé). Le GPU virtio l'annonce
  par `GET_DISPLAY_INFO` et l'EDID : firmware, GRUB, écran de connexion et premier affichage sont déjà à la bonne taille.
- **VM en marche** : `fvctl display` envoie la commande QMP `fv-resize` (nouvelle, `fv-vmm/src/ctl.rs`) : même chemin
  que le `SetDesktopSize` du VNC (nouvelle taille dans `display_info` et l'EDID, puis évènement de changement de
  configuration du GPU). Il mesure l'écran par une capture, puis, si la taille n'a pas changé au bout de 6 s, demande
  la résolution à l'agent (`SetResolution`). L'app (fenêtre ouverte) fait pareil avec son planificateur existant
  (`ResizePlanner` : virtio puis agent) : en mode fixe, la taille voulue est la résolution choisie, sans réduction.
  L'échelle passe par l'agent (`SetDisplayScale`).

### Pourquoi le GPU virtio d'abord, l'agent ensuite (Linux)

Le GPU est le chemin commun à tous les bureaux : le noyau reçoit l'évènement de configuration, relit l'EDID, et le
bureau (GNOME/Mutter, Xfce/xrandr) bascule seul, sans agent ni session ouverte. L'assistant de session n'est qu'un repli
(modes `xrandr`, `monitors.xml` de GNOME) et pose l'échelle. C'est la seule approche qui marche aussi sans agent
(Debian sans bureau, écran de connexion).

## Essais réels (moteur `target/signed/fv-vmm`, `FV_HOME` des essais)

| Invité | Au démarrage | À chaud | Vérifié par |
|---|---|---|---|
| Ubuntu 26.04 GNOME (Wayland) | 1280x800 | 1920x1080 puis 1280x800, par le GPU virtio | capture (taille du PNG) et agent (`info` : écran) |
| Kali Xfce (X11) | 1280x800 | 1920x1080 puis 1280x800, par le GPU virtio | idem |
| Windows 11 ARM, 2D (viogpudo) | 1600x900 | 1920x1080, 1280x800, 2560x1440, **par l'agent** (le GPU seul n'a pas suffi en 6 à 12 s) | capture et `fvctl agent diag` (mode courant, PowerShell/`ENUM_CURRENT_SETTINGS`) |
| Windows 11 ARM, 3D (viogpu3d) | 2560x1440 (session ouverte) | 1920x1080 puis 1280x800, **par le GPU virtio** | capture et `diag` |

Échelle : Ubuntu 150 % donne 133 % (Mutter n'accepte que les échelles fractionnaires de sa grille à cette taille) ;
Kali : 200 % puis 100 % appliqués ; l'agent Linux du clone Kali a dû être mis à jour, puis la VM redémarrée pour que
l'assistant de session se relie.

## Limites et état de la 3D

- Windows 2D : le changement à chaud passe par l'agent (le service virtio-win ne suit pas l'EDID assez vite ou pas du
  tout sur cette image) ; sans agent, il faut redémarrer la VM (la nouvelle taille est alors annoncée au démarrage).
- Windows 3D (viogpu3d) : pas de `SET_CUSTOM_RESOLUTION`, la résolution suit l'EDID, donc seulement le GPU virtio.
  **Avant la connexion, Windows reste à 1024x768** (non traité ici) ; après la connexion la résolution voulue est prise
  à chaud. La 3D du clone d'essai a demandé de retirer la politique Code Integrity (VM jetable,
  `gpu-driver install --testsigning --remove-ci-policy`) et un redémarrage : sans cela le pilote est refusé (code 39).
- Une résolution refusée par l'invité (mode inconnu du pilote) reste sans effet ; `fvctl display` l'indique avec la
  taille réelle de l'écran.
- Pas encore de sélecteur de résolution dans le menu « Affichage » de la fenêtre Écran : les réglages sont dans la fiche
  de la VM.
- Le mode fixe de l'app n'a pas été piloté à l'écran (consigne) ; sa logique Swift est testée (`swift test`).

## Tests

- Rust : `fv-config` (validation, anciennes configurations, aller-retour), `fv-backend` (taille de départ, Windows et
  Linux), `fv-vmm` (commande QMP `fv-resize`), `fv-core` (`update_display`, `apply_display_live`), `fv-ffi`, `fvctl`
  (lecture PNG, options, réglage persisté).
- Swift : `DisplaySettingsLogicTests` (liste, saisie bornée, cible, changement, résumé).
