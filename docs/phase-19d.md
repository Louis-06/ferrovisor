# Étape 19d : fuite de processus Samba et `cargo xtask`

Date : 2026-12-21. Voir `docs/plan-rust-max.md` (sections 2.2, 3.6, 19d).

## 1. Fuite de processus Samba

**Cause (observée).** `smbd` (mode inetd, lancé par le relais `guestfwd` de `fv-net`) démarre à la demande
`samba-dcerpcd --libexec-rpcds --np-helper` puis des `rpcd_*` (`rpc start on demand helpers`, défaut de Samba 4.25).
Ils sont nécessaires à la liste des partages côté Windows (`net view`) et se détachent (parent 1) : ils survivent à
l'arrêt de `smbd`, donc de la VM, et au dossier temporaire des tests. Reproduit : 3 à 6 processus restés après
`cargo test -p fv-backend --test samba_reel`, et dans une VM Windows après `net view` ; Linux (montage cifs) n'en
déclenche pas.

**Choix.** `rpc start on demand helpers = no` demande de lancer `samba-dcerpcd` à la main : on perdrait la liste
des partages. Le réglage de `smb.conf` n'est donc pas modifié (aucun risque pour `net use` ni la liste). Correction
par arrêt explicite, limité à la VM :

- `fv-macos::proc` : `list_pids()` (`proc_listallpids`), `process_cmd(pid)` (exécutable et arguments séparés, `KERN_PROCARGS2`).
- `fv-net::smbreap` : un processus est visé seulement si le nom de son **exécutable** est `smbd`, `samba-dot-org-smbd`,
  `samba-dcerpcd` ou `rpcd_<lettres/chiffres/_>` **et** si un argument désigne exactement le `smb.conf` de la VM
  (`--configfile=<conf>`, `--configfile <conf>`, `-s <conf>`, `-s<conf>`). Comparaison de chaînes exacte (repli : même
  fichier canonique s'il existe). La correspondance est relue avant chaque signal (PID réutilisé) ; jamais notre PID.
  SIGTERM, attente, puis SIGKILL seulement pour ceux qui résistent.
- Appels : fin de `fv-vmm` (guestfwd → `smb.conf`, arrêt normal ou extinction depuis l'invité) ; `clean_run_dir` du
  backend natif (arrêt **et** démarrage : restes d'un arrêt brutal) ; suppression d'une VM (`fv-core`).

**Tests.** 3 tests unitaires de correspondance (autre VM, suffixe, mauvais programme, `argv[0]`…) ; banc `fv-net/tests/smbreap.rs`
(sans harnais : le binaire de test, copié en `samba-dcerpcd`/`rpcd_classic`, sert de faux Samba) : seuls les processus de
la VM A sont arrêtés, la VM B est intacte, SIGKILL pour un processus qui ignore SIGTERM ; `samba_reel.rs` : un garde
arrête les assistants du dossier temporaire de chaque test puis **échoue s'il en reste**. `ps` après les tests : rien.

**Essai réel.** `t19d-kali` (clone de `bureau-kali`) : démarrage, dossier partagé monté par l'agent
(`/media/ferrovisor-Mac`, fichier lu), arrêt : aucun processus Samba ni `fv-vmm` restant. `t19d-win` (clone de `base-sb`,
`convert-backend … --to native --drop-snapshots --gpu virtio`) : lecteur Z: monté, `net view` fait apparaître
`samba-dcerpcd` + 2 `rpcd_*`, la liste des partages fonctionne ; arrêt : plus aucun processus. VM supprimées.

## 2. `cargo xtask`

Crate `xtask/` (alias `.cargo/config.toml`). Commandes : `app`, `vmm [--install]`, `guest-win`, `guest-linux`,
`net-helper`, `verify [APP]`, `manifest DOSSIER`. Les scripts `scripts/build-app.sh`, `build-vmm.sh`, `build-guest.sh`,
`build-guest-linux.sh`, `build-net-helper.sh` sont devenus de simples `exec cargo xtask …` (mêmes variables :
`FV_APP_OUT`, `FV_APP_3D`, `FV_LLVM_MINGW`, `CARGO_PROFILE`). Restent des appels de programmes : `cargo`, `swift build`,
`uniffi-bindgen`, `codesign`, `rustup target list`.

Remplacés par du Rust : `od`/`grep -a` (ELF), `objdump -p` (DLL du PE), `otool -L`/`nm`/`file` (Mach-O) → crate `object`
0.39 (la 0.37 refuse le Mach-O de l'assistant : « Invalid Mach-O number of sections ») ; `shasum` → `sha2` ; `sed -i ''` du
modulemap ; `codesign -d --entitlements | grep` → `fv_macos::codesign`.

**Comparaison avec `build-app.sh` (faite avant la transformation des scripts)** : app produite par l'ancien script
(`app19d-old`) et par `cargo xtask app` (`app19d-new`), même source. Manifestes (`cargo xtask manifest`) :
mêmes 20 fichiers, mêmes droits, mêmes SHA-256, sauf (1) `Contents/MacOS/Ferrovisor` et `_CodeSignature/CodeResources`
(la signature : sans signature, `codesign --remove-signature`, l'exécutable est identique octet pour octet) et (2) un fichier
**ajouté** volontairement : `Resources/net-helper/fv-net-helper-setup`. `codesign --verify --deep --strict` réussit.
Contrôles ELF/PE : tests avec faux binaires (ELF dynamique, mauvaise architecture, 32 bits, big-endian, PE avec DLL non
autorisée, mauvaise machine, troncatures) dans `xtask/src/checks.rs`.

## 3. Assistant réseau root sans shell : `fv-net-helper-setup`

Binaire dédié (crate `crates/fv-net-helper-setup`, sans vmnet ni code C, dépendances `libc`, `sha2`, `fv-net-proto`),
livré dans `Resources/net-helper/` ; l'app (`NetworkModel.swift`) et `fvctl net-helper install-command` l'utilisent. Les
scripts shell restent livrés, en repli (app construite sans l'installateur). `--dry-run` affiche les actions (et le plist) sans
droits root ni modification.

Comparaison ligne à ligne avec `install-net-helper.sh` (`--dry-run` donne la même liste, avec la commande d'origine entre crochets) :

| Script | Rust |
|---|---|
| `id -u = 0` | `geteuid() == 0` (sauf `--dry-run`) |
| `--binary`, `--uid`, `--no-sandbox` ; uid par défaut `SUDO_UID` | mêmes options ; **`--uid` obligatoire** (plus de variable d'environnement lue) ; `--dry-run` |
| binaire par défaut à côté du script ou `target/release` | à côté de l'installateur |
| uid numérique, > 0, `dscl -search` | numérique, > 0 (analyse stricte), `getpwuid` |
| `mktemp -d /var/root/.fv-net-helper.XXXXXX`, `cp`, `chmod 755` | dossier 0700 aléatoire sous `/var/root` ; le binaire est **lu une fois** (fichier ordinaire, pas un lien, ≤ 64 Mio), contrôlé en mémoire, écrit tel quel |
| `file` Mach-O arm64 ; `otool -L` hors `/usr/lib` `/System` ; `nm fvv_open` | analyseur Mach-O interne (`macho.rs`) : arm64 mince (le binaire universel est refusé, plus strict), mêmes règles de bibliothèques (`..` refusé), `_fvv_open` + `vmnet.framework` |
| `"$STAGE/helper" --version`, motif `N*.N*.N*` | exécution (environnement vide, délai 15 s) ; **exactement** `N.N.N` (plus strict) |
| `codesign --force -s - … \|\| true` | `/usr/bin/codesign --force -s -`, échec ignoré ; la copie signée est relue et recontrôlée |
| ancienne version `--version` | idem (fichier ordinaire exécutable seulement) |
| `launchctl bootout` (ignoré) | `/bin/launchctl bootout system/LABEL` (ignoré) |
| `install -d -o root -g wheel -m 755` (2 dossiers) | `mkdirat` + `fchown`/`fchmod` sur descripteur, **refus d'un lien symbolique** ; le parent doit exister (le script créait les parents) |
| `chmod 644` des journaux s'ils existent | idem, **refus d'un lien** ou d'un non-fichier |
| `install -o root -g wheel -m 755/644` | fichier temporaire exclusif `O_EXCL|O_NOFOLLOW`, `fchown`, `fchmod`, `fsync`, `renameat` atomique (remplace un lien sans le suivre) ; **empreinte SHA-256 du fichier installé relue et comparée** (ajout) |
| plist par heredoc, `plutil -lint` | même texte caractère pour caractère (vérifié par `diff` avec le heredoc du script, avec et sans `--no-sandbox`, et `plutil -lint` OK en local) ; plus de `plutil` : caractères XML refusés à la construction |
| `launchctl bootstrap system` (fatal), `kickstart -k` (ignoré) | idem |
| attente du socket 5 s | idem (`lstat` : doit être un socket) |
| `sudo -u "#UID" … --selftest` | le programme prend l'identité de l'utilisateur (`setgroups`/`setgid`/`setuid` entre `fork` et `exec`), sans `sudo` |
| `trap rm -rf "$STAGE"` | nettoyage dans tous les cas |
| `uninstall` : `bootout`, `rm -f` plist et binaire, `rm -rf /var/run/ferrovisor-net`, `--purge-logs` (journaux + `rmdir`) | mêmes actions ; liens retirés sans être suivis |

Tests (`crates/fv-net-helper-setup`, 30 tests) : fichiers et droits dans un dossier temporaire avec un faux `launchctl`
(installation, mise à jour, `--no-sandbox`, binaire invalide, source en lien, uid root/inconnu, version illisible, échec de
`bootstrap`/socket/selftest, destination et dossiers en lien symbolique, journaux en lien, `--dry-run` sans aucun effet,
désinstallation, lien non suivi). Non exécutable ici : l'installation réelle en root.

## 4. À essayer par l'utilisateur (installation réelle de l'assistant réseau)

Rien n'a été installé ni touché sous `/Library` (l'assistant déjà installé est intact). À faire, app construite par
`cargo xtask app` :

1. `fv-net-helper-setup install --uid $(id -u) --binary … --dry-run` : relire le plan.
2. Bouton « Installer l'assistant réseau… » de l'app (ou `fvctl net-helper install-command`, à lancer avec `sudo`) : mise à jour de
   l'assistant existant : même version annoncée, `fvctl net-helper status` prêt, `/Library/PrivilegedHelperTools/…` en `root:wheel 755`,
   plist `root:wheel 644` identique à l'ancien, socket créé, `--selftest` réussi, aucun dossier `/var/root/.fv-net-helper.*` restant.
3. Un réseau « pont » ou « hôte seul » fonctionne dans une VM après l'installation.
4. Bouton de retrait / `fv-net-helper-setup uninstall` (puis réinstallation) : fichiers, plist et `/var/run/ferrovisor-net` retirés ; journal conservé.
5. Repli : app sans `fv-net-helper-setup` : les scripts shell fonctionnent encore.
