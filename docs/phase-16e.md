# Étape 16e : dossier partagé, transferts, langue, média cidata (Linux)

Document tenu à jour au fil de l'étape. Moteur : `fv-vmm` (natif) ; Samba de Homebrew reste
nécessaire sur le Mac (voir « Sortir de Samba »).

## 1. Dossier partagé Linux

- `fvctl share NOM set|clear|status|mount|unmount`, comme pour Windows, sur les réseaux 15a-15g.
  Le serveur est `smbd` (mode inetd, une instance par connexion) joint par la redirection
  `10.0.2.4:445` du NAT de `fv-vmm`.
- Montage par l'agent avec l'appel système `mount(2)` (type `cifs`) : ni `mount.cifs` ni
  `cifs-utils`. Le noyau négocie SMB 3.1.1. `cifs.ko` était présent sur Ubuntu 26.04 ; sinon
  l'agent essaie `modprobe cifs` (message clair si absent).
- Emplacement : `/media/ferrovisor-<nom>`, **un seul niveau** sous `/media`. GLib (donc GNOME
  Fichiers, Thunar, Nemo) ne présente comme volume que `/media/<x>`, pas `/media/<x>/<y>` : essayé
  d'abord avec `/media/ferrovisor/Mac`, absent de la barre latérale ; `gio mount -l` confirme le
  changement. Le point de montage apparaît donc dans Fichiers (avec son bouton d'éjection) et
  dans Thunar (« Périphériques »).
- Propriétaire : l'utilisateur principal (session active, sinon le plus petit uid 1000-59999 avec un
  vrai shell). Options : `uid/gid`, `file_mode=0600`, `dir_mode=0700` (lecture seule : 0400/0500),
  `nounix,serverino`, `nosuid,nodev` (+`ro`). Un autre compte de l'invité ne lit rien.
- Secret : l'identifiant et le mot de passe SMB (aléatoire, 24 caractères, propre à la VM) ne passent
  que dans la chaîne de données de `mount(2)`, jamais en argument (invisible dans `ps`), jamais
  journalisés (`Debug` masqué). Persistés dans `/etc/ferrovisor/share.conf` (root, 0600) pour que
  le montage revienne au démarrage sans attendre l'hôte ; compromis assumé : un root invité
  l'y lit (il le lirait de toute façon dans le noyau). Le mot de passe est celui d'un compte Samba
  du Mac limité aux partages créés par Ferrovisor.
- Au démarrage l'agent remonte le dossier en tâche de fond (délais 0, 2, 4, 8, 15, 30, 60, 120 s) :
  ne bloque ni le démarrage ni l'arrêt, même si le partage est absent. L'hôte renvoie `MountFolder`
  à chaque `Hello` si un dossier est configuré, sinon `UnmountFolder` (nom vide : tout démonter).
- Lecture seule : `fvctl share NOM set DOSSIER --read-only` (remontage `ro` à chaud).
- Défaut corrigé au passage (touchait aussi Windows) : les sockets Unix de Samba dépassaient la
  limite de 103 octets de macOS avec un nom de VM long (« File name too long », connexion fermée).
  `ShareLayout::sock_root()` utilise `~/.ferrovisor/sock/<hash>/` quand le bundle est trop profond.

Mesures, Ubuntu 26.04 (2 vCPU, 2 Gio), fichier de 1 Gio : lecture brute 84 Mo/s, lecture +
sha256 78,9 Mio/s, copie dans l'invité (lecture + écriture + fsync) 195 Mio/s, empreinte identique
côté Mac.

## 2. Transfert de fichiers

- Mac vers Linux (`fvctl agent NOM drop` / glisser-déposer) : l'hôte clone les éléments (APFS
  `clonefile`) dans `shares/transfer/<id>/`, l'agent monte `FerrovisorTransfer` (lecture seule) le
  temps de la copie sous `/run/ferrovisor/mnt/<pid>-<n>` et copie dans `~/Ferrovisor`, avec
  les droits de l'utilisateur (`setfsuid/setfsgid`, jamais root), sans jamais écraser (`O_EXCL`,
  `O_NOFOLLOW`, « nom (1).ext »), liens symboliques et fichiers spéciaux ignorés, profondeur
  limitée, composants validés (`..`, `/`, noms réservés refusés). Progression (4 par seconde),
  annulation (`ExportCancel`) avec retour arrière des éléments créés.
- Linux vers Mac (`fvctl agent NOM fetch DEST CHEMIN...`) : l'agent copie dans `FerrovisorOutbox`
  (lecture/écriture, montage temporaire) avec les droits de l'utilisateur ; l'hôte exporte vers le
  dossier choisi sans écraser, refuse tout élément contenant un lien symbolique et valide les
  noms.
- Mesure : 1 Gio déposé en 13,9 s (74 Mio/s), empreinte identique ; annulation à 1,5 s : aucun
  fichier partiel, aucun montage résiduel.

## 3. Langue, fuseau, clavier

- Détectés sur le Mac : `AppleLocale`, lien `/etc/localtime`, disposition de clavier active ; chacun
  validé strictement (`fv_agent_proto::regional`) ; repli sûr sans réseau ni préférences.
- Options de création : `--locale`, `--timezone`, `--keyboard`, `--no-regional`. VM existante :
  `fvctl agent NOM regional [--locale ... --timezone ... --keyboard ... --desktop gnome|xfce]`.
- cloud-init pose `locale`, `timezone`, `keyboard` ; l'agent (`fv-agent regional setup`, unité
  `ferrovisor-regional.service`, après le réseau et l'installation du bureau) ajoute les paquets
  de langue (Ubuntu `language-pack-<l>` et `-gnome-<l>`, Fedora `glibc-langpack-<l>` et
  `langpacks-<l>`, Debian et Kali `locales`) puis génère la locale. Sans réseau : l'unité réessaie à
  chaque démarrage ; la création n'échoue jamais pour cela. L'horloge matérielle reste en UTC.

## 4. Média cidata

- Reste branché (lecteur CD, étiquette `cidata`) tant que la première configuration n'est pas
  terminée. L'agent surveille cloud-init (`/run/cloud-init/result.json`), l'installation du bureau
  et les paquets de langue et publie `provision` (`none`, `running`, `done`, `failed`) dans l'état de
  session. Le relais pose `run/provisioned` à `done`.
- Au prochain arrêt (ou démarrage) de la VM, `Manager::finish_cidata` écrase puis supprime
  `cidata.iso` (et le hachage). `fvctl cidata NOM status|detach [--force]`. En cas d'échec ou sans
  agent, le média est conservé et `fvctl agent NOM info` le dit.
- Clone : nouvel `instance-id` ; si l'original n'a plus de média, le clone en reçoit un neuf
  **sans mot de passe** (compte existant, nom d'hôte du clone).

## 5. Essais réels (moteur natif, réseau NAT 15a, Samba 4.25.2)

Mac : dossier de test dans le répertoire temporaire de la session (accents, nom de 124
caractères, fichier de 1 Gio, empreinte `3f893626…ba78e57`). Compte `louis`, mot de passe de test
(jamais copié ici).

| VM | Famille | Partage lecture/écriture, accents | 1 Gio : lecture + sha256 | copie 1 Gio (fsync) | lecture seule | redémarrage (x2) | à chaud | dépôt Mac vers Linux (dossier imbriqué, conflit, 1 Gio, annulation) | Linux vers Mac (imbriqué, conflit, évasions) |
|---|---|---|---|---|---|---|---|---|---|
| t16e-ubuntu | Ubuntu 26.04 (sans bureau) | oui | 78,9 Mio/s | 195 Mio/s | oui | oui | oui | oui, 1 Gio en 13,9 s | oui |
| t16e-debian | Debian 13 | oui | idem (empreinte exacte) | 216 Mo/s | oui | oui | oui | oui, 13 s | oui |
| t16e-fedora | Fedora 45, SELinux Enforcing | oui | 79 Mio/s | 192 Mio/s | oui | oui | oui | oui, 13 s | oui |
| bureau-ubuntu | Ubuntu GNOME | oui | 79 Mio/s | 57 Mio/s (disque sollicité par le bureau) | oui | oui | oui | oui | oui |
| bureau-kali | Kali Xfce | oui | 79 Mio/s | 195 Mio/s | oui | oui | oui | oui | oui |

- Fedora : `ausearch -m avc` vide, aucun refus SELinux dans le journal ; `cifs.ko` présent dans
  le noyau de l'image cloud (pas besoin de `kernel-modules-extra`). Debian 13 (noyau cloud) et Kali
  (`cifs.ko.xz`) aussi.
- Évasions testées, toutes refusées : chemin relatif, `/etc/shadow`, `/home/louis/../../etc/shadow`,
  `/root/s.txt` (droits de l'utilisateur, jamais root) ; lien symbolique vers `/etc/shadow` dans un
  dossier exporté : ignoré (rien n'arrive sur le Mac). Côté invité, les noms venus du Mac
  contenant `..`, `/` ou des composants réservés sont refusés (tests unitaires).
- Captures : [Ubuntu GNOME](phase-16e-ubuntu-gnome.png) (barre latérale de Fichiers : `ferro…r-Mac`
  avec bouton d'éjection, dossier `~/Ferrovisor` avec les éléments déposés, bureau en français,
  heure locale) et [Kali Xfce](phase-16e-kali-xfce.png) (Thunar : `ferrovisor-Mac` sous
  « Périphériques », bureau en français).
- Presse-papiers de fichiers (bureau ouvert) : après un dépôt, le presse-papiers de l'invité
  contient `x-special/gnome-copied-files` (et `text/uri-list` sous X11) avec les URI encodées
  (`Projet%20%C3%A9%20%281%29`), vérifié sur GNOME (extension v3, `SetFiles`) et sur Xfce
  (propriétaire de la sélection X11). La mise à jour de l'extension GNOME Shell n'est prise en
  compte qu'à la prochaine ouverture de session (limite de GNOME sous Wayland).
- Windows (non-régression) : clone de `base-sb`, `convert-backend --to native`, `tools detach`,
  agent reconstruit (`scripts/build-guest.sh`) poussé par `agent update`, `exec`, dossier partagé
  (Z: monté, contenu visible dans l'Explorateur), dépôt Mac vers Windows (dossier et fichier
  sur le Bureau), arrêt, suppression du clone. Le partage n'est actif qu'après un redémarrage de la
  VM (redirection SMB créée au démarrage), comme avant l'étape.

### Langue, fuseau, clavier

| VM | Résultat |
|---|---|
| t16e-debian (sans bureau) | `LANG=fr_FR.UTF-8`, fuseau Europe/Paris, RTC en UTC, clavier `fr` (X11), `cloud-init status: done`, sans erreur |
| t16e-fedora (sans bureau) | `LANG=fr_FR.UTF-8` (`glibc-langpack-fr`), Europe/Paris, RTC UTC, SELinux Enforcing |
| bureau-ubuntu | `fvctl agent bureau-ubuntu regional --desktop gnome` : paquets `language-pack-fr` et `-gnome-fr` (14 s), bureau et Fichiers en français, heure locale |
| bureau-kali | idem (`locales`), Xfce et Thunar en français |

Constat qui a changé la conception : avec `locale:` et `keyboard:` de cloud-init, Debian 13 donne
deux erreurs (`update-locale` échoue, `console-setup.service` absent) : cloud-init finit en
erreur, ce qui ferait conserver le média `cidata` pour toujours. Avec l'agent, cloud-init ne pose
donc que `timezone:` ; la langue, les paquets et le clavier sont à l'agent. Sans agent (aucune
façon de le faire autrement), les trois clés sont données à cloud-init. Autre constat : `localectl`
répond « Access denied » sur Debian (pas de polkit) et reste sans effet pendant cloud-init sur
Fedora : l'agent écrit alors lui-même `/etc/vconsole.conf` et `00-keyboard.conf`, et refait le
clavier depuis l'unité `ferrovisor-regional.service`, une fois le système démarré.

### Média cidata

- Création : `cidata.iso` branché, lisible par tout compte (ISO 9660 en lecture seule, étiquette
  `cidata`), contient le hachage SHA-512 salé (jamais le mot de passe).
- Fin de configuration signalée par l'agent (`provision=done`), puis détachement à l'arrêt :
  vérifié sur Debian, Fedora, `bureau-ubuntu` et `bureau-kali` (les deux `bureau-*` ont profité
  de la mise à jour de l'agent : `fvctl agent NOM update`, puis un arrêt). Ensuite : 2 redémarrages
  sans média, cloud-init « disabled » (le générateur ne trouve pas de source de données), compte,
  mot de passe, réseau (`/etc/netplan/50-cloud-init.yaml`) et hostname intacts, aucun rejeu.
- Clone d'une VM déjà détachée (Debian) : nouveau média sans mot de passe ; au démarrage du clone :
  nouvel identifiant machine, nom d'hôte du clone, nouvelles clés SSH, même compte et même
  mot de passe (hachage inchangé), aucun compte `debian` ajouté, `sudo` fonctionnel ; puis le
  clone détache son propre média à son tour.
- Échec de configuration (cloud-init en erreur, bureau en échec) ou agent absent : `provision`
  reste `running`/`failed`, le média est conservé, `fvctl agent NOM info` et la fiche de l'app le
  disent ; `fvctl cidata NOM detach --force` pour passer outre.
- Limite : l'écrasement par des zéros avant suppression est au mieux sur APFS (copie sur écriture).

## 6. Limites et points douteux

- **Samba du Mac** (Homebrew, `smbd` en mode inetd) reste nécessaire. Pour s'en passer : un
  serveur SMB en Rust branché sur la même redirection `10.0.2.4:445` (crate `fv-vmm`, un flux par
  connexion), ou virtio-fs (périphérique `virtio-fs` + démon FUSE en Rust côté hôte, `mount -t
  virtiofs` dans l'invité, plus de réseau ni de mot de passe : le noyau des quatre distributions
  l'inclut). Rien de cela n'est implémenté.
- Le mot de passe SMB est dans `/etc/ferrovisor/share.conf` (root, 0600) dans l'invité.
- Éjecter le volume dans Fichiers le démonte ; l'agent le remonte au démarrage suivant ou au
  prochain `Hello` de l'hôte.
- Linux vers Mac : pas de glisser-déposer depuis l'écran de l'invité (il faudrait annoncer le
  presse-papiers de fichiers de Linux, comme `ClipboardFiles` sous Windows) ; l'app propose
  « Récupérer un fichier de la VM… » (chemin saisi), `fvctl agent NOM fetch`.
- Tâche de langue sans réseau : elle réessaie à chaque démarrage, sans bloquer.
- Bureau sur Fedora et Debian : option jamais essayée (volume de téléchargement non autorisé),
  recette relue seulement. Doutes : remplacement du noyau cloud de Debian et Kali par
  `linux-image-arm64` (pilote `virtio-gpu`), noms des groupes `dnf` (`gnome-desktop`,
  `xfce-desktop`) et chemin de la configuration de GDM pour l'ouverture de session automatique
  sous Fedora, `kernel-modules` (pilotes virtio) sous Fedora, clavier de GDM.
- Xfce propose, après un changement de langue, de renommer les dossiers de l'utilisateur
  (Documents, etc.) : fenêtre sans conséquence.
