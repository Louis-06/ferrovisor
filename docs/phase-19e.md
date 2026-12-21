# Étape 19e : partage de fichiers virtio-fs natif pour les VM Linux

Date : 2026-12-22. Voir `docs/plan-rust-max.md` (sections 3.2, 19e, décisions D1 et D2).

Les dossiers partagés des VM Linux natives passent par un périphérique **virtio-fs** servi par `fv-vmm` lui-même
(serveur FUSE en Rust, sans `virtiofsd` ni Samba). Les VM Windows ne changent pas (Samba, lecteur Z:). Le test de
WinFsp est une autre étape.

## 1. Ce qui a été fait

| Élément | Où |
|---|---|
| Serveur FUSE minimal (protocole 7.31) | `crates/fv-vmm/src/dev/fuse_server.rs` |
| Périphérique virtio-fs (type 26, file hiprio + 1 file de requêtes, étiquette, MSI-X) | `crates/fv-vmm/src/dev/virtio_fs.rs` |
| Option `--share TAG=DOSSIER[,ro][,uid=N][,gid=N]` (répétable) | `crates/fv-vmm/src/main.rs`, `vm.rs` |
| Lecture bornée d'une chaîne de descripteurs | `Io::read_chain_max` dans `dev/virtio.rs` |
| Choix de la pile, périphériques, marqueurs | `crates/fv-backend/src/sharing.rs`, `native.rs` |
| Réglage `linux_backend` (`auto`, `virtiofs`, `cifs`), `guest_uid`, `guest_gid` | `crates/fv-config` (`SharingConfig`) |
| Messages `MountVirtiofs`, `MountTransferVirtiofs`, `Hello.features` | `crates/fv-agent-proto` |
| Montage `virtiofs` par l'agent Linux | `guest/fv-agent-linux/src/share.rs` |
| `fvctl share <vm> backend [auto\|virtiofs\|cifs] [--guest-uid N --guest-gid N]` | `crates/fvctl` |

Opérations FUSE gérées : INIT, LOOKUP, FORGET, BATCH_FORGET, GETATTR, SETATTR, OPEN, OPENDIR, RELEASE, RELEASEDIR, READ,
WRITE, READDIR, READDIRPLUS, CREATE, MKNOD (fichiers ordinaires seulement), MKDIR, UNLINK, RMDIR, RENAME, RENAME2 (NOREPLACE
et EXCHANGE), SYMLINK, READLINK, LINK, STATFS, FLUSH, FSYNC, FSYNCDIR, ACCESS, INTERRUPT, DESTROY. Le reste répond `ENOSYS`
(pas d'attributs étendus, pas de verrous, pas de DAX, pas de `fallocate`, pas de `copy_file_range`).

## 2. Sécurité (point critique)

Tout ce que le noyau de l'invité envoie est hostile.

- **Racine** : le dossier partagé est ouvert **une seule fois** (descripteur de racine). Aucun chemin absolu n'est
  jamais réutilisé.
- **Résolution sans confiance** : un nœud mémorise `(nœud parent, nom)`. Chaque accès **reparcourt** l'arbre depuis la
  racine, un nom à la fois, avec `openat(O_RDONLY|O_DIRECTORY|O_NOFOLLOW)`. Jamais de `..`, jamais de lien symbolique
  suivi : un lien symbolique posé à n'importe quel niveau (par le Mac ou par l'invité) ne peut qu'être **lu** (`READLINK`
  renvoie son contenu, que l'invité interprète dans son propre système de fichiers). L'identité `(dev, ino)` du nœud est
  recontrôlée : si le chemin désigne autre chose qu'au `LOOKUP` (renommage, remplacement par un lien), la réponse est
  `ESTALE`. Une course renommage/lien symbolique ne peut donc pas sortir du dossier.
- **Noms** : refus (`EINVAL`) du nom vide, de `.`, `..`, de tout nom contenant `/` ou un octet NUL, et des noms trop longs.
- **Fichiers** : ouverts en `O_NOFOLLOW|O_NONBLOCK|O_NOCTTY` puis `fstat` : seuls les fichiers ordinaires sont servis
  (tube, socket, périphérique : `EPERM`/`ENXIO`). `MKNOD` ne crée que des fichiers ordinaires (jamais de périphérique).
- **Bornes** : requête au plus `MAX_WRITE + 64 Kio` (1 Mio de données), `READ`/`WRITE` plafonnés à 1 Mio, `READDIR` borné
  par la taille de réponse, 4096 poignées au plus, table de nœuds bornée, `RLIMIT_NOFILE` relevée. Une requête tronquée,
  une longueur incohérente, un identifiant forgé : erreur, jamais de panique.
- **Descripteurs virtio hostiles** : adresse hors RAM, longueur `u32::MAX`, chaîne cyclique, tampon de réponse trop petit,
  file inconnue : la requête est abandonnée ou répond une erreur ; aucune allocation non bornée (les 3 Gio d'une requête
  forgée ne sont pas lus).
- **Lecture seule** (`ro`) : toute opération qui modifie l'arbre répond `EROFS` (création, écriture, `SETATTR`, suppression,
  renommage, liens, `OPEN` en écriture/troncature). Le dossier de transfert (Mac vers invité) est toujours en lecture seule.
- **Droits** : `setuid`/`setgid` effacés des modes demandés ; `chown` accepté sans effet (jamais d'élévation) ; les
  fichiers créés appartiennent à l'**utilisateur du Mac** (le serveur tourne sous son compte).
- **Propriétaire présenté à l'invité** : `uid:gid` configurable, **1000:1000 par défaut** (premier utilisateur créé par
  cloud-init ou l'installateur, donc l'utilisateur du bureau). Choix documenté : l'agent tourne en root, mais ce qui compte
  est l'utilisateur de l'invité. À changer par `fvctl share <vm> backend --guest-uid N --guest-gid N` (effectif au prochain
  démarrage). Les droits de l'invité (`mode`) s'appliquent normalement ; les fichiers apparaissent côté Mac au nom de l'utilisateur du Mac.
- **Inodes** : un inode supprimé est retiré de la table (pas de réutilisation d'un numéro d'inode recyclé par APFS).

### Tests

- 37 tests du serveur FUSE sur des requêtes forgées (`fuse_server/tests.rs`) : négociation INIT, opérations avant INIT,
  `ENOSYS`, création/écriture/lecture avec décalages 64 bits (fichier creux de 5 Gio), répertoires avec tampons minuscules,
  renommages (remplacement, `NOREPLACE`, `EXCHANGE`, répertoire non vide), liens, `SETATTR`, `MKNOD` refusé pour les
  périphériques, FORGET et comptage de références, mode lecture seule sur chaque opération, noms hostiles sur chaque
  opération, **évasions** (lien symbolique absolu/relatif créé côté Mac et côté invité, répertoire remplacé par un lien après
  le `LOOKUP`, nœud remplacé par un lien, identifiants forgés), **course renommage/lien** (fil qui bascule pendant 1,5 s),
  requêtes tronquées, **fuzz** de 30 000 itérations avec contrôle que rien n'a changé hors de l'arbre, sauvegarde/restauration d'état.
- 10 tests du périphérique (`virtio_fs/tests.rs`) : configuration, INIT et LOOKUP à travers les files, descripteurs
  multiples, FORGET sur la file hiprio, descripteurs hostiles, réinitialisation.
- Agent Linux : configuration mémorisée (ancienne configuration CIFS relue à l'identique), détection du noyau (module
  `.ko`, `.ko.xz`, `.ko.zst`, `modules.builtin`, `/proc/filesystems`), étiquettes hostiles refusées.
- Hôte : choix de la pile, arguments `--share`, marqueurs, aucun Samba pour une VM virtio-fs.

## 3. Compatibilité des VM existantes (rien ne casse)

`SharingConfig.linux_backend` :

| Valeur | Effet |
|---|---|
| `auto` (défaut des VM existantes) | virtio-fs **seulement si** l'agent a annoncé la fonction `virtiofs` dans son dernier `Hello` (marqueur `<VM>.fvm/linux-virtiofs`) ; sinon CIFS par Samba, comme avant |
| `virtiofs` (défaut des VM Linux **créées** à partir de 19e) | toujours virtio-fs |
| `cifs` | toujours Samba (repli explicite, noyau sans `virtiofs`) |

- VM existante avec **ancien agent** : reste en CIFS tant que l'agent n'est pas mis à jour (aucune erreur). Après
  `fvctl agent <vm> update`, le `Hello` annonce `virtiofs` et, **au prochain démarrage**, la VM passe en virtio-fs.
- L'agent n'annonce `virtiofs` que si le noyau le gère (`/proc/filesystems`, ou module présent dans `/lib/modules`).
  Sinon l'hôte reste en CIFS. Un noyau sans virtiofs avec `virtiofs` imposé donne un message clair (« réglez … sur cifs »).
- Un **nouvel hôte avec un vieil agent** n'envoie jamais `MountVirtiofs` (le champ `features` du `Hello` est absent donc
  vide) ; un **nouvel agent avec un vieil hôte** garde CIFS (il ne reçoit que `MountFolder`).
- Le périphérique virtio-fs est figé au démarrage de la VM : changer de dossier ou de mode demande un redémarrage
  (`restart_needed`, marqueur `run/virtiofs.active`). Les dossiers de transfert et la boîte d'envoi sont présents à chaque démarrage.
- Les fonctions de transfert (glisser-déposer, `fvctl agent … fetch`) utilisent les étiquettes `fvtransfer` et
  `fvoutbox` ; le code hôte garde ses chemins UNC, seul le montage dans l'invité change.
- Windows : strictement inchangé (le `Hello` Windows n'a pas de `features`).

## 4. Essais réels (2026-12-22, VM clonées ou créées sous `Ferrovisor-tests`, supprimées ensuite)

Dossier partagé : un dossier créé dans le répertoire temporaire de la session. Noyaux : Ubuntu 26.04, Kali 7.2.15, Debian
13 (6.12.122), Fedora 45 (7.2.11).

| Distribution | Pile avant | Montage | Écriture 1 Gio (fsync) | Lecture 1 Gio | SHA-256 |
|---|---|---|---|---|---|
| Ubuntu (clone de `bureau-ubuntu`) | CIFS : 421 Mo/s | virtiofs | 234 Mo/s | 4,8 Go/s (cache invité) | identique |
| Kali (clone de `bureau-kali`) | CIFS : 396 Mo/s | virtiofs | 289 Mo/s | 3,3 Go/s | identique |
| Debian 13 (créée de l'image cloud) | n/a | virtiofs | 219 Mo/s | 3,4 Go/s | identique |
| Fedora 45 (créée de l'image cloud) | n/a | virtiofs | 242 Mo/s | 3,7 Go/s | identique |

- Fichiers de 4 Gio (écrit par l'invité) et 2 Gio (écrit par le Mac) : SHA-256 identique des deux côtés (Ubuntu).
- 1000 petits fichiers (Ubuntu) : création 0,19 s (CIFS 0,59 s), lecture et liste 0,15 s (CIFS 1,71 s), suppression 0,10 s (CIFS 1,12 s).
- **Critère 5 (débit supérieur à CIFS pour un gros fichier)** : vrai pour la lecture et les petits fichiers ; **non atteint pour
  l'écriture** d'un gros fichier avec `fsync` (234-289 Mo/s contre 396-421 Mo/s en CIFS). Cause : le serveur tourne de façon
  synchrone dans le fil du vCPU, un `WRITE` de 1 Mio à la fois, sans écriture groupée ; voir section 5.
- Chaque distribution : `mount | grep virtiofs` (`fvshare … type virtiofs (rw,nosuid,nodev,relatime)`), lecture, écriture,
  renommage, suppression, `mkdir`/`rmdir` (non vide refusé), lien symbolique, lien matériel (même inode), `chmod`, `touch -d`,
  `truncate`, `df`, vus depuis le Mac.
- **Évasion depuis l'invité** : `ln -s / x; cat x/etc/passwd` lit le `/etc/passwd` **de l'invité** ; `ln -s /Users u` donne un lien
  pendant ; `ln -s ../../../../etc/passwd` lit celui de l'invité ; côté Mac ces liens restent des liens, jamais suivis. `touch a/b`,
  `mknod`, `mkfifo` : refusés.
- **Lecture seule** (Ubuntu) : `touch`, `rm`, `mkdir`, redirection : « Système de fichiers accessible en lecture seulement ».
- **Aucun `smbd`** lancé pour les VM virtio-fs ; avec `backend cifs`, Samba redémarre et le montage CIFS fonctionne (repli vérifié).
- **Transfert** : `fvctl agent … fetch` (invité vers Mac par `fvoutbox`) : fichier livré.
- **`inotify` (critère 6)** : `inotifywait` n'est installé dans aucun des invités et rien n'a été installé (consigne) : **non
  vérifié**. Le noyau gère `inotify` pour les écritures de l'invité sur FUSE ; les écritures du Mac ne sont pas notifiées (limite connue).

## 5. Limites connues et suite

- Serveur synchrone dans le fil du vCPU (sous le verrou du cœur virtio) : un gros `READ`/`WRITE` bloque ce vCPU. Piste : un
  fil de service dédié avec files d'attente, écriture groupée (`write_back`), `max_pages` plus grand, pour dépasser CIFS en écriture.
- Instantanés à chaud : l'état du serveur est sauvegardé (nœuds, poignées rouvertes par chemin), à valider par un essai réel ; non essayé ici.
- APFS est insensible à la casse (par défaut) : deux noms qui ne diffèrent que par la casse désignent le même fichier.
- Pas d'attributs étendus, de verrous POSIX, de DAX, ni de notifications des écritures faites sur le Mac.
- Les liens matériels d'un fichier renommé : les noms mémorisés des autres liens peuvent devenir périmés (`ESTALE`, relecture par `LOOKUP`).
- Windows : Samba reste (décision D1 ; test de WinFsp à part).
