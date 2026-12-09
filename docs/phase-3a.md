# Phase 3a — Dossiers partagés (Samba via le réseau QEMU)

Objectif : un dossier du Mac apparaît dans Windows comme un lecteur (`Z:` par défaut, nommé
« Mac »), monté automatiquement par l'agent à chaque ouverture de session.

## Pourquoi Samba

- virtiofs exige vhost-user + mémoire partagée memfd : indisponible avec QEMU sur macOS.
  virtiofs viendra avec notre VMM natif (phase 1) ; le pilote viofs Windows est déjà installé.
- 9p : pas de pilote Windows.
- Samba : Windows a le client SMB intégré ; QEMU (réseau « user ») sait relayer une connexion
  invitée vers une commande hôte (`guestfwd`), c'est ce que fait son option `smb=`.

## Contraintes Windows 11 24H2

Windows 11 24H2 exige par défaut la **signature SMB** et refuse les **connexions invité**
(`AllowInsecureGuestAuth = 0`). L'option `smb=` de QEMU génère une configuration Samba en accès
invité : elle échoue donc sans affaiblir le client SMB de Windows. **On ne l'affaiblit pas** :
on lance notre propre smbd avec un vrai compte et un mot de passe.

## Conception

- Dépendance : Samba de Homebrew (`/opt/homebrew/sbin/samba-dot-org-smbd`, `smbpasswd`,
  `pdbedit` dans `/opt/homebrew/bin`). Absent → partage indisponible, message clair
  (« Installez Samba : brew install samba »), la VM démarre quand même.
- Par VM, dans le bundle `shares/` : `smb.conf` généré, `private/` (base tdbsam, droits 0700),
  `state/`, `cache/`, `lock/`, `logs/`, et `shares/password` (aléatoire, 24 caractères
  alphanumériques, 0600, généré une fois).
- Compte Samba = nom de l'utilisateur Unix courant (nécessaire : Samba associe le compte SAM à un
  compte Unix) ; créé/mis à jour avant chaque démarrage par `smbpasswd -c <conf> -a -s <user>`
  (mot de passe sur stdin, deux fois) — à valider ; sinon `pdbedit -c <conf> -a -t`.
- `smb.conf` : `server min protocol = SMB2_10`, `server signing = mandatory` (ou `auto` si
  mandatory échoue : à tester), `map to guest = Never`, `security = user`,
  `passdb backend = tdbsam:<private>/passdb.tdb`, chemins pid/lock/state/cache/private/log dans le
  bundle, `smb ports = 445` (inutile en inetd), pas d'imprimantes, `disable spoolss = yes`,
  `load printers = no`, `unix extensions = no`, `vfs objects = fruit streams_xattr`
  (noms et métadonnées compatibles macOS), `ea support = yes`, `wide links = no`,
  `follow symlinks = yes`.
  Partage `[Mac]` : `path = <dossier choisi>`, `read only = no` (ou yes selon le réglage),
  `valid users = <user>`, `force user = <user>`, `create mask = 0644`, `directory mask = 0755`.
- Démarrage : `-netdev user,...,guestfwd=tcp:10.0.2.4:445-cmd:<smbd> --configfile=<conf>
  --debug-stdout? ...` — reprendre exactement la forme utilisée par QEMU pour `smb=`
  (`slirp_add_exec` → smbd en mode inetd, `-l <log> -s <conf>`) ; vérifier dans les sources
  QEMU (net/slirp.c, fonction `slirp_smb`) et l'aide de `samba-dot-org-smbd`. Échapper les
  virgules dans les chemins (`,,`) pour la ligne de commande QEMU. Tester que smbd démarre bien
  en utilisateur non root.
- Config VM : `sharing.folders: Vec<SharedFolder { name, path, read_only }>` — **une seule
  entrée gérée pour l'instant** (champ liste pour l'avenir), défaut : vide (aucun partage).
  `sharing.drive_letter` (défaut `Z`).
- Agent : nouveau message hôte→invité `MountShare { unc, user, password, letter, label }`,
  envoyé après chaque `Hello` si un partage est configuré ; l'agent (session utilisateur, non
  élevé) fait `WNetAddConnection2W` (RESOURCETYPE_DISK, sans `CONNECT_UPDATE_PROFILE`), après
  `WNetCancelConnection2W` de la lettre si elle pointe ailleurs ; renomme l'étiquette du lecteur
  en « Mac » si possible (`HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\
  ##10.0.2.4#Mac`, valeur `_LabelFromReg`). Réponse `MountResult { ok, letter, message }`.
  `UnmountShare { letter }` quand le partage est retiré.
  Le mot de passe ne doit apparaître dans aucun journal (hôte ni invité).
- fvctl : `fvctl share <vm> set <dossier> [--read-only]`, `fvctl share <vm> clear`,
  `fvctl share <vm> status` (Samba présent ?, partage, montage signalé par l'agent).
  Changement VM en marche : pris en compte au prochain démarrage pour la partie QEMU (le dire),
  mais si le dossier change seulement, régénérer `smb.conf` suffit (smbd est relancé à chaque
  connexion en mode inetd) — à vérifier.
- App : section « Partage » du détail de la VM : case « Partager un dossier du Mac », bouton
  « Choisir… » (NSOpenPanel, dossier), case « Lecture seule », état du montage (« Monté sur Z: »).
  Suggestion par défaut à l'ouverture : le dossier personnel.

## Critères de fin
- fmt, clippy -D warnings (hôte + cible Windows), cargo test, swift test, build-guest, build-app.
- Tests unitaires : génération de smb.conf (échappements, chemins avec espaces et virgules),
  ligne de commande QEMU, messages du protocole, absence du mot de passe dans les sorties Debug
  (implémenter `Debug` à la main en masquant le mot de passe).
- Test réel si Samba est installé : depuis le Mac, `smbclient` (Homebrew) ne peut pas passer par
  guestfwd ; à la place lancer smbd en inetd à la main sur la config générée à travers `socat` ou
  un petit programme Rust de test qui relaie un port TCP local vers `smbd` en stdin/stdout, puis
  `smbclient //127.0.0.1/Mac -p <port> -U <user>%<mdp> -c ls`. Si Samba est absent, le signaler.
- La VM `win11` n'est pas touchée ; la validation dans Windows sera faite par Opus.
