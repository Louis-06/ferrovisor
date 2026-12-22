# Étape 19l : un TPM sans glib (`fv-tpmd`)

Avant : le TPM de Windows 11 était `swtpm` (étape 19g), compilé par nous mais lié dynamiquement à `glib`, `gio`, `gobject`,
`json-glib` et `gettext` de Homebrew. Maintenant : `fv-tpmd`, un petit démon Rust (crate `crates/fv-tpmd`) qui lie `libtpms` et
OpenSSL (`libcrypto`) **en statique** et ne dépend plus que des bibliothèques du système. C'est un remplaçant direct : même
ligne de commande, même protocole de contrôle, **même état** sur disque (lu et écrit dans les deux sens avec l'ancien `swtpm`).

## 1. Commande

```sh
cargo xtask tpm              # libtpms + OpenSSL (sources épinglées de 19g), puis fv-tpmd ; rien n'est installé
cargo xtask tpm --install    # copie dans ~/.ferrovisor/bin/fv-tpmd (+ fv-tpmd.manifest.txt), signature ad hoc
cargo xtask tpm --with-swtpm # construit aussi l'ancien swtpm (il faut alors pkg-config, glib, json-glib de Homebrew)
```

Aucun téléchargement de plus : les sources de 19g (libtpms v0.10.3, OpenSSL 3.5.10) servent telles quelles. `cargo xtask tpm`
vérifie `fv-tpmd` : `otool -L` ne doit montrer que `/usr/lib/…` ou `/System/…` (refus de tout lien Homebrew ou de
`libtpms`/`libcrypto` dynamiques), `--version` doit citer `libtpms 0.10.3`, `--print-capabilities` doit citer `tpm-2.0`, et la
signature doit se vérifier. `cargo xtask verify` refait le contrôle des bibliothèques sur `target/release/fv-tpmd`.
`cargo xtask app` construit `fv-tpmd` et l'embarque dans `Ferrovisor.app/Contents/MacOS/` (signé comme `fv-smbd`).

Résultat réel : `otool -L fv-tpmd` donne `/usr/lib/libiconv.2.dylib` (bibliothèque standard de Rust) et
`/usr/lib/libSystem.B.dylib`. Rien d'autre.

## 2. Découverte (`fv-backend/src/tools.rs`)

Ordre : `FV_SWTPM` (force l'ancien binaire, retour en arrière) ; `FV_TPMD` ; `fv-tpmd` à côté de l'exécutable (app :
`Contents/MacOS`) puis un cran au-dessus (binaires de test) ; `~/.ferrovisor/bin/fv-tpmd` ; **ensuite seulement** l'ancien
`swtpm` (`~/.ferrovisor/bin/swtpm`, `Resources`, `$PATH`). `fvctl doctor` affiche `fv-tpmd` ; si c'est l'ancien `swtpm` qui est
utilisé, il le dit (dépend de `glib`, et binaire précompilé par un tiers s'il vient de Homebrew) et propose
`cargo xtask tpm --install`. Les arguments sont ceux de `build_swtpm_args`, inchangés
(`socket --tpm2 --tpmstate dir=… --ctrl type=unixio,path=… --log file=… --pid file=… --terminate`), ainsi que les noms du
journal (`logs/swtpm.log`) et du fichier de PID : le reste du code n'a rien vu changer.

## 3. Ce que `fv-vmm` envoie vraiment, et ce que `fv-tpmd` couvre

Canal de contrôle (socket Unix, commandes de `tpm_ioctl.h`, entiers en gros-boutiste) : `SET_DATAFD` (16, le bout d'une paire de
sockets passé par `SCM_RIGHTS`), `SET_BUFFERSIZE` (17, 0xf80), `INIT` (2), `STOP` (14), `GET_STATEBLOB` (12, état déchiffré,
instantané à chaud) et `SET_STATEBLOB` (13, restauration). Sur le canal de données : les commandes TPM brutes de Windows.

`fv-tpmd` répond en plus aux autres commandes utiles du protocole (capacités, `SHUTDOWN`, `GET_TPMESTABLISHED`,
`RESET_TPMESTABLISHED`, `CANCEL_TPM_CMD`, `STORE_VOLATILE`, `GET_CONFIG`, `SET_LOCALITY`, `LOCK_STORAGE`, …) comme swtpm. Le
hachage `HASH_*` (TPM 1.2) et `GET_INFO` ne sont pas gérés (traités comme une commande inconnue) et ne sont pas annoncés dans les capacités.
Comportements repris : arrêt automatique par `TPM2_Shutdown(STATE)` (puis `CLEAR`) à l'arrêt, à `STOP`, à `INIT` et à la sortie
si le dernier ordre du client n'était pas déjà un `Shutdown` ; réponse d'échec fatal (balise 0x8001, taille 10, code 0x101) si une
commande arrive alors que le TPM n'est pas démarré ; `--terminate` : fin quand le canal de données se ferme ; un seul client de
contrôle à la fois ; permissions du socket (0770 par défaut) ; fichier de PID.

Options acceptées : `socket`, `--tpm2` (obligatoire), `--tpmstate dir=…[,mode=…][,lock]` (et `TPM_PATH`),
`--ctrl type=unixio,path=…[,mode=…][,terminate]`, `--log file=…`, `--pid file=…`, `-t/--terminate`,
`--flags not-need-init,startup-clear|state|none,disable-auto-shutdown`, `--locality …`, `--print-capabilities`, `--print-states`,
`--version`, `-h`. Les options de swtpm hors du périmètre (chiffrement `--key`/`--migration-key`, `--server`, `--seccomp`, `-d`,
`--profile`, TPM 1.2, …) sont **refusées avec un message clair** : sans clé, rien n'est jamais chiffré, comme avant.

## 4. Format de l'état (compatibilité impérative)

Dossier `tpm/` de la VM, mêmes noms que swtpm : `tpm2-00.permall` (permanent), `tpm2-00.volatilestate`, `tpm2-00.savestate`.
Écriture dans un fichier temporaire `TMP2-00.<nom>` puis renommage, droits 0640, ouverture sans suivre les liens
(`O_NOFOLLOW`), verrou `.lock` (`fcntl`). Contenu, sans chiffrement :

- en-tête de 10 octets : version 2, version minimale 1, taille de l'en-tête 10 (BE16), drapeaux BE16 (0), longueur totale BE32 ;
- puis un TLV : balise BE16 = 1 (`TAG_DATA`), longueur BE32, données de libtpms.

Les blobs d'instantané (`GET/SET_STATEBLOB`) ont le même en-tête avec le drapeau 0x04 et une balise 4 (`MIGRATION_DATA`) qui
contient la balise 1. Un blob de version 1 (corps brut) est accepté en lecture. Un état chiffré (drapeaux de chiffrement) est
refusé (`TPM_KEYNOTFOUND`), comme swtpm sans clé. Tout ce qui est lu est borné (taille de fichier 16 Mio, noms validés, symlinks
refusés, longueurs vérifiées sans dépassement d'entier).

## 5. Dans le code

- `crates/fv-tpmd/src/` : `options.rs` (ligne de commande), `nvstore.rs` (fichiers d'état, verrou), `daemon.rs` (boucle `poll`,
  canaux, protocole ; générique sur un trait `Engine`), `engine.rs` (le trait, `Shutdown`/`Startup`), `libtpms.rs` (liaison FFI et
  rappels `nvram`/`io` de libtpms, compilé seulement si les bibliothèques sont là), `cli.rs`, `log.rs`, `consts.rs`.
- `build.rs` lie `out/libtpms.a` et `openssl-root/lib/libcrypto.a` (`FV_TPM_WORK`, par défaut `~/.ferrovisor/build-tpm` ;
  `FV_TPM_REQUIRE=1` fait échouer la compilation s'il en manque). Sans elles, `fv-tpmd` compile quand même (`cargo test` sur une
  machine vierge) mais refuse de lancer un TPM et `--version` annonce « sans libtpms ».
- `fv-backend` (`tools.rs`, `native.rs`), `xtask` (`tpm.rs`, `app.rs`, `verify.rs`, `main.rs`), `scripts/build-tpm.sh`, `NOTICE`.
- Code `unsafe` ajouté : appels FFI vers libtpms (`libtpms.rs`, tampons alloués par libtpms, `slice::from_raw_parts` après
  vérification des tailles ; rappels entourés de `catch_unwind`, un seul TPM par processus), appels système dans `daemon.rs`
  (`pipe`, `fcntl`, `poll`, `recvmsg` avec `SCM_RIGHTS`, gestionnaire de signaux qui n'écrit qu'un octet dans un tube) et
  `nvstore.rs` (`fcntl F_SETLK`), plus `sendmsg`/`kill` dans les tests.

## 6. Essais

Tests unitaires et d'intégration (`cargo test -p fv-tpmd`) : formats d'octets exacts, noms et tailles hostiles, symlinks, faux client
du protocole complet (cycle `INIT`/`STOP`/`SET_DATAFD`, fin à la fermeture du canal de données, pas de second `Shutdown`, entrées
hostiles et fragmentées sur les deux canaux), puis le vrai binaire avec un faux client façon `fv-vmm` (Startup, `PCR_Extend`,
`NV_DefineSpace`/`NV_Write`, clé EK ECC, état conservé après redémarrage, instantanés permanent + volatil, `SIGTERM`).
Trois tests marqués `#[ignore]`, lancés avec `FV_SWTPM_REF=<ancien swtpm>` : état écrit par `swtpm` relu par `fv-tpmd` (mêmes
NV, mêmes PCR, même clé EK dérivée), état écrit par `fv-tpmd` relu par `swtpm`, blobs d'instantané échangés dans les deux sens :
**3 sur 3 passent**.

Essai réel (VM jetable `t19l-win`, clone de `base-sb`, `FV_HOME` de test, moteur natif, `FV_VMM=target/signed/fv-vmm`) :

| Étape | TPM | Résultat |
|---|---|---|
| 1. Premier démarrage | `fv-tpmd` (confirmé par `ps`) | TPM 2.0 présent, activé et possédé (`Win32_Tpm`), fabricant IBM `SW TPM` 8228.293.18.0, `tpmtool` : prêt ; **EK identique à celui de 19g** (`dc046f47…570c8a17`) : l'état de `base-sb` a été relu à l'identique |
| 2. BitLocker | `fv-tpmd` | chiffrement terminé à 100 %, protecteurs TPM + mot de passe de récupération (clé gardée hors dépôt), protection activée |
| 3. Clé RSA créée dans le TPM (`Microsoft Platform Crypto Provider`) | `fv-tpmd` | signature valide, empreinte `7b20acf9…496de3a` |
| 4. Redémarrage de Windows | `fv-tpmd` (même processus) | volume déverrouillé sans clé de récupération, même EK, même clé TPM qui signe |
| 5. Arrêt, puis démarrage | **ancien `swtpm`** (`FV_SWTPM`, confirmé par `ps`) sur l'état écrit par `fv-tpmd` | déverrouillé par le TPM, même EK, la clé TPM signe encore |
| 6. Arrêt, puis démarrage | `fv-tpmd` sur l'état réécrit par `swtpm` + redémarrage de Windows | déverrouillé, même EK, même clé |
| 7. Instantané à chaud (avec mémoire) et restauration | `fv-tpmd` | restauration sans redémarrage (blobs `GET/SET_STATEBLOB`), BitLocker, EK et clé inchangés |
| 8. Arrêt et suppression de la VM | | plus aucun `fv-vmm`, `fv-tpmd` ni `swtpm` |

L'en-tête de `tpm2-00.permall` (`0201 000a 0000 0000 …`) est le même avant et après chaque passage. Limites : seule la VM jetable a
été essayée ; la vérification de **Windows Hello** n'a pas été faite (pas de session interactive) ; les VM de l'utilisateur n'ont
pas été touchées.

## 7. À vérifier par l'utilisateur

`cargo xtask tpm --install`, puis démarrer une VM Windows de test (copie du dossier `tpm/` gardée avant) : le disque doit se
déverrouiller sans clé de récupération BitLocker, Windows Hello (code PIN) doit rester valide, `tpmtool getdeviceinformation` doit
indiquer un TPM prêt. `ps` doit montrer `~/.ferrovisor/bin/fv-tpmd` (ou celui de l'app) et non `swtpm`.

## 8. Retour en arrière

`FV_SWTPM=~/.ferrovisor/bin/swtpm` (ou le chemin de l'ancien binaire, reconstruit au besoin par
`cargo xtask tpm --install --with-swtpm`) force l'ancien TPM ; le format d'état étant le même, rien à convertir. Supprimer
`~/.ferrovisor/bin/fv-tpmd` suffit aussi : la découverte retombe sur `swtpm`.

## 9. Suite possible

Lier `libtpms` directement dans `fv-vmm` (plus de processus séparé) ; construction reproductible vérifiée ; chiffrement de l'état
(`--key`) si un jour utile (non pris en charge, volontairement).
