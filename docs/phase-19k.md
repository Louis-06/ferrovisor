# Phase 19k : dossiers partagés de Windows sans Samba (`fv-smbd`)

Windows partage ses dossiers avec le Mac par un serveur SMB 3 écrit en Rust, `fv-smbd`, lancé par le relais
`guestfwd` du moteur (comme `smbd` : une instance par connexion, entrée et sortie sur la connexion). Le client SMB
intégré de Windows s'en sert : aucun pilote, aucun Samba à installer.

## Réglage

`sharing.windows_backend` : `rust` (défaut) ou `samba` (repli explicite, ancien comportement).
`fvctl share <VM> backend [rust|samba]` l'affiche ou le change (effectif au prochain démarrage de la VM).
`fvctl doctor` exige `fv-smbd` ; Samba n'est plus qu'une ligne facultative. Les VM Linux gardent virtio-fs.

## Composants

- `crates/fv-fspass` : passerelle sécurisée vers le dossier (racine ouverte une fois, chemins reparcourus composant par
  composant en `O_NOFOLLOW`, identité `(dev, ino)`), extraite du serveur FUSE de virtio-fs (qui l'utilise toujours, tests inchangés).
- `crates/fv-smbd` : bibliothèque + binaire. `--config <fv-smbd.json>` relu à chaque connexion (un changement de dossier
  ou de « lecture seule » s'applique à chaud). Le mot de passe n'est jamais sur la ligne de commande : fichier 0600.
- Intégration : `fv-backend/sharing.rs` (`write_rust_conf`, `smbd_rust_binary` : `FV_SMBD`, à côté de l'exécutable, `~/.ferrovisor/bin`),
  `xtask app` (copie, signe et vérifie `Contents/MacOS/fv-smbd`), `fv-net/smbreap.rs` (arrêt des `fv-smbd` de la VM).

## Pris en charge

Dialectes 3.0, 3.0.2, 3.1.1 (contextes préauthentification SHA-512 et signature) ; NEGOTIATE SMB1 « multi-protocole »
de Windows (réponse joker 0x02FF) ; NTLMv2 (SPNEGO ou brut), compte par VM, mot de passe aléatoire, invité/anonyme refusés,
3 échecs coupent la connexion ; **signature obligatoire** (AES-CMAC ; AES-GMAC si `FV_SMBD_SIGNING=gmac`), comparaison à temps constant ;
TREE_CONNECT (`Mac`, `FerrovisorTransfer` en lecture seule, `FerrovisorOutbox`, `IPC$` avec srvsvc `NetShareEnum`/`NetServerGetInfo`) ;
CREATE (toutes dispositions, contextes MxAc/QFid, les autres ignorés), CLOSE, READ/WRITE (jusqu'à 1 Mio, crédits multiples), FLUSH,
QUERY_DIRECTORY (7 classes), QUERY_INFO / SET_INFO (basique, standard, réseau, tout, renommage, suppression, taille, FS*,
descripteur de sécurité minimal), IOCTL (validate-negotiate, pipe), LOCK (accepté sans verrou réel), ECHO, requêtes composées, LOGOFF.
Noms : UTF-16 vers UTF-8 en NFC (repli NFD du Mac), `..`, chemins absolus, flux `:` et caractères interdits refusés, noms
inutilisables par Windows masqués.

## Limites connues

CHANGE_NOTIFY, oplocks/baux, DFS, compression, chiffrement SMB 3, multicanal, ACL réelles (descripteur fictif) : non pris en charge
(refus propre). Les liens symboliques et fichiers spéciaux sont invisibles et inaccessibles.

## Sécurité

Rien hors du dossier partagé (essais : `..`, chemins absolus, liens vers fichier et dossier, dossier remplacé par un lien pendant
qu'un fichier est ouvert) ; tailles de trames, crédits, sessions, arbres et ouvertures bornés ; décodeurs sur octets hostiles
sans panique (essais de fuzz déterministes) ; mot de passe jamais journalisé.

## Tests

`cargo test -p fv-smbd` : 23 unitaires (vecteurs MS-NLMP, RFC 4493, RFC 6229), 21 de protocole (client de test interne),
5 croisés avec `smbclient` de Samba (3.0, 3.0.2, 3.1.1, CMAC, GMAC, refus, liste des partages) s'il est installé.

Windows 11 ARM (clone de `base-sb`, moteur natif, aucun `smbd` en marche) : Z: monté, `dir`, création, ajout, renommage, déplacement,
dossiers, accents, dates, attribut lecture seule, suppression, `net use`, `net view \\10.0.2.4`, Explorateur, partage de transfert en
lecture seule, boîte d'envoi, mauvais mot de passe et utilisateur inconnu refusés ; lecture de 5 Gio (SHA-256 identique), écriture de
5 Gio (SHA-256 identique au Mac).

Débit (même VM) : écriture Windows vers Mac 84 Mo/s avec `fv-smbd` contre 234 Mo/s avec Samba ; lecture Z: vers disque C: lente avec
les deux serveurs (voir ci-dessous) ; lecture vers la mémoire 46 Mo/s.

## Correctif découvert : TCP du NAT

Avec des lectures de 1 Mio, Windows (avec Samba comme avec `fv-smbd`) coupait la connexion (« erreur réseau inattendue ») : le NAT
envoyait jusqu'à 16 Mio non acquittés et ne retransmettait qu'un segment par délai. `fv-net/nat.rs` : au plus 1 Mio en vol,
retransmission rapide (3 ACK en double), récupération rythmée par les ACK, délai exponentiel. Variable `FV_NAT_DEBUG=<fichier>` :
état des flux toutes les 2 s. **Reste à étudier** : la copie Z: vers C: est lente (quelques Mo/s) avec les deux serveurs, l'invité
acquitte lentement quand il écrit sur son disque.

## Reste à faire

Débit d'écriture de `fv-smbd`, GMAC par défaut après essai sur Windows, copie Z: vers C: (NAT/invité), verrous réels.

Mise à jour (étape 21a, `docs/phase-21a.md`) : écriture Windows vers Mac 400 Mo/s (signature AES-CMAC matérielle), copie Z: vers C:
250 Mo/s (récupération de pertes du NAT). Restent : requêtes en parallèle, verrous réels.
