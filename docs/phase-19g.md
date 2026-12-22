# Étape 19g : construire nous-mêmes le TPM virtuel (`libtpms` + `swtpm`)

Date : 2026-12-22. Voir `docs/plan-rust-max.md` (section 3.1, étape 19g, décision D2).

Avant cette étape, le moteur natif lançait `/opt/homebrew/bin/swtpm` (0.10.2), lié à la `libtpms` et à l'OpenSSL de Homebrew :
trois binaires précompilés par un tiers pour le TPM 2.0 de Windows 11. Désormais `cargo xtask tpm --install` compile les trois
depuis les sources officielles, à des versions et des empreintes figées, et installe `~/.ferrovisor/bin/swtpm`.

## 1. Commande

```sh
cargo xtask tpm              # construit dans ~/.ferrovisor/build-tpm/out/swtpm (signé ad hoc)
cargo xtask tpm --install    # puis copie vers ~/.ferrovisor/bin/swtpm (+ swtpm.manifest.txt)
scripts/build-tpm.sh --install   # même chose (le script appelle xtask)
```

Variables : `FV_TPM_WORK` (dossier de travail, défaut `~/.ferrovisor/build-tpm`, sans espace, jamais `~/Library/Caches`),
`FV_TPM_PREFIX` (préfixe d'installation, défaut `~/.ferrovisor`). Le code est dans `xtask/src/tpm.rs`.

## 2. Sources épinglées et vérifiées

| Composant | Version | Vérification |
|---|---|---|
| `libtpms` | `v0.10.3` (dépôt `github.com/stefanberger/libtpms`) | commit `e09759c53e2184f5a4865f21aa03ef7036e29bbb`, comparé au `HEAD` cloné et à `v0.10.3^{commit}` ; arbre non modifié |
| `swtpm` | `v0.10.2` (dépôt `github.com/stefanberger/swtpm`) | commit `32b5a0575991a73398de9749d63cafd847008af2`, mêmes contrôles |
| OpenSSL | `3.5.10` (archive de la publication `github.com/openssl/openssl`) | SHA-256 `809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03`, vérifié avant extraction ; même valeur que `openssl.org/source/openssl-3.5.10.tar.gz.sha256` (relevée à la main, une fois) |

Un écart refuse la construction. Les versions de `libtpms` (0.10.3) et de `swtpm` (0.10.2) sont **celles de Homebrew** au moment de
l'étape (voir section 5).

## 3. Ce qui est compilé, et comment

- **Pas de `./configure`** : `automake` n'est pas installé (et l'ordre était de ne rien installer avec Homebrew) ; les dépôts git
  n'embarquent pas de `configure`. `xtask` lit donc les `Makefile.am` amont (mini-analyseur de `VAR = … \` / `+=` /
  `if` / `else` / `endif`, testé) et appelle `clang` lui-même, en parallèle. Les drapeaux reproduisent ceux de `configure.ac` pour
  `--with-openssl --without-tpm1`, et `config.h` / `swtpm.h` sont écrits à la main (quelques `#define`).
- **OpenSSL 3.5.10** : `perl Configure darwin64-arm64-cc no-shared no-apps no-docs no-tests no-legacy no-engine no-module no-dso
  no-ssl3 no-comp`, puis `make build_libs install_dev`. Seule `libcrypto.a` est utilisée (statique). La vérification « une autre
  bibliothèque déjà présente suffit-elle ? » donne : le `libcrypto.a` de Homebrew existe, mais l'enchâsser dans `swtpm` ferait
  livrer du code précompilé par un tiers ; LibreSSL (macOS) n'a pas les API OpenSSL 3 que `libtpms` 0.10 utilise (`EVP_PKEY`, KDF…).
  OpenSSL est donc compilé, en statique.
- **`libtpms` 0.10.3** : TPM 2.0 seul (`disabled_interface.c` remplace l'interface TPM 1.2), `-DTPM_LIBTPMS_CALLBACKS -DTPM_NV_DISK`,
  fonctions OpenSSL 3 activées (`USE_OPENSSL_FUNCTIONS_*=1`), en bibliothèque statique `libtpms.a` (137 fichiers C).
  Durcissement : `-fstack-protector-strong -D_FORTIFY_SOURCE=2`, `-O2`.
- **`swtpm` 0.10.2** : seul le binaire `swtpm` (mode `socket`, celui qu'utilise `native.rs`). Ni `swtpm_cuse`, `swtpm_setup`,
  `swtpm_localca`, `swtpm_cert`, `swtpm_ioctl`, ni seccomp, ni vtpm-proxy (Linux). Donc **ni gnutls, ni libtasn1, ni libseccomp**.
- Signature ad hoc (`codesign -s -`), `codesign --verify --strict`, `--version` et `--print-capabilities` contrôlés par `xtask`.

## 4. Ce qui dépend encore de Homebrew, et pourquoi

`otool -L ~/.ferrovisor/bin/swtpm` :

```
/opt/homebrew/opt/json-glib/lib/libjson-glib-1.0.0.dylib
/opt/homebrew/opt/glib/lib/libgio-2.0.0.dylib
/opt/homebrew/opt/glib/lib/libgobject-2.0.0.dylib
/opt/homebrew/opt/glib/lib/libglib-2.0.0.dylib
/opt/homebrew/opt/gettext/lib/libintl.8.dylib
/usr/lib/libSystem.B.dylib
```

- **`glib` et `json-glib`** (avec leurs propres dépendances : gettext, pcre2, libffi…). `swtpm` les emploie partout : chaînes
  (`g_strdup`, `g_strsplit`, `g_autofree`…), fichiers, et surtout la lecture des profils JSON (`json_parser_*`, `json_reader_*`).
  Les compiler suppose meson, ninja, pcre2, libffi et gettext, c'est-à-dire d'autres sources à télécharger, hors de l'autorisation
  donnée, et une construction qui n'a plus rien de « minimale ». Pistes : (a) accepter (choix fait) ; (b) ajouter ces sources
  épinglées à `xtask tpm` (≈ 5 archives de plus) ; (c) écrire une petite couche de compatibilité glib/json (≈ 40 fonctions, mais du code
  que nous maintiendrions à la place du code amont) ; (d) lier `libtpms` dans `fv-vmm` (option « L » de la section 3.1 du plan).
- **Ce qui n'en dépend plus** : `libtpms` et OpenSSL (le code qui calcule les clés, les signatures et protège les secrets du TPM)
  sont compilés par nous et liés en statique : `otool -L` ne montre ni `libtpms` ni `libcrypto`.
- **Outils de construction** (tolérés par la décision D2, rien n'est installé par le projet) : `git`, `curl`, `perl`, `make`, `clang`
  (Xcode), `pkg-config` (Homebrew), plus les paquets `glib` et `json-glib` de Homebrew pour les en-têtes et les bibliothèques.
  `automake`, `gnutls`, `libtasn1`, `meson` ne sont pas nécessaires. Si un outil manque, `xtask tpm` s'arrête en le nommant.

## 5. Compatibilité de l'état TPM (`<vm>/tpm/tpm2-00.permall`)

- **Mêmes versions que Homebrew** : `libtpms` 0.10.3 (Homebrew : `libtpms 0.10.3`, `libtpms.0.dylib` 11.2.0) et `swtpm` 0.10.2. Le
  format d'état (blocs `permall`, profil libtpms 0.10 `default-v1`/`custom`, marshalling des NV, graines EPS/SPS/PPS) est donc
  celui de la bouteille. La règle pour la suite : **ne jamais passer à une version de `libtpms` plus ancienne que celle qui a écrit
  l'état**, et relire les notes de publication avant toute montée de version (un état écrit par une libtpms plus récente
  peut ne pas se relire par une plus ancienne ; la montée de version est prévue compatible).
- La version d'OpenSSL n'entre pas dans le format d'état (aucune donnée OpenSSL n'y est sérialisée) : 3.5.10 contre
  l'OpenSSL 4.1 de Homebrew ne change rien.
- Le profil actif est inscrit dans l'état ; `swtpm --print-capabilities` annonce `default-v1`, `null`, `custom`, comme avant.
- Les VM existantes n'ont donc **aucune migration** : le même dossier `tpm/` est lu par l'un ou l'autre binaire (vérifié dans les deux
  sens, section 6).

## 6. Essais réels (VM jetable `t19g-win`, clone de `base-sb`, `FV_HOME` de test)

Clone de `base-sb`, conversion `convert-backend --to native --drop-snapshots --gpu virtio` (45 s, 37,7 Gio), état `tpm/` copié avec
le clone (le même TPM que `base-sb`). Windows 10.0.26300 (Pro).

| Étape | swtpm | Résultat |
|---|---|---|
| 1. Premier démarrage | Homebrew (`FV_SWTPM=/opt/homebrew/bin/swtpm`, confirmé par `ps`) | TPM présent, 2.0, fabricant IBM `SW TPM`, version 8228.293.18.0, prêt (`fIsReady = 1`, `IsEnabled/IsActivated/IsOwned = True` par `Win32_Tpm`) |
| | | EK, SHA-256 de la clé publique : `dc046f47…570c8a17` |
| | | clé RSA 2048 créée dans le TPM (`Microsoft Platform Crypto Provider`, nom `fv19g-test`), empreinte de la clé publique `0bb65061…f580cad7`, signature faite |
| 2. BitLocker | Homebrew | le chiffrement automatique de Windows était déjà en cours (63 %) ; attendu jusqu'à 100 % ; protecteur **TPM** ajouté (PCR 0, 2, 4, 11) et protection activée |
| 3. Redémarrage de contrôle | Homebrew | volume déverrouillé par le TPM, même EK, la clé TPM signe (`signature_valide=True`) |
| 4. Arrêt, puis redémarrage | **nouveau** (`~/.ferrovisor/bin/swtpm`, confirmé par `ps`) | **volume déverrouillé par le TPM sans écran de récupération**, **même EK** `dc046f47…570c8a17`, `tpmtool` identique, **la clé TPM de l'étape 1 signe et se vérifie** (même empreinte `0bb65061…`) |
| 5. Instantané à chaud (avec mémoire) puis restauration | nouveau | restauration sans redémarrage, fichiers de test conformes (le disque revient à l'instantané), EK, clé TPM et BitLocker inchangés |
| 6. Arrêt par l'agent | nouveau | arrêt propre, plus aucun `swtpm`/`fv-vmm` |
| 7. Retour en arrière : redémarrage avec **Homebrew** sur l'état réécrit par le nouveau swtpm | Homebrew | volume déverrouillé, même EK, clé TPM valide : l'état reste lisible par l'ancien binaire |

Les empreintes SHA-256 du fichier `tpm2-00.permall` changent (état volatil enregistré à chaque arrêt, 5 645 octets) mais l'en-tête
(version, profil) est identique avant et après. Limites : `Get-Tpm` échoue sous le service de l'agent (session 0, `LocalSystem` : `0x80284001`,
au premier démarrage comme avec le nouveau binaire) ; les mêmes informations viennent de `tpmtool getdeviceinformation`,
`certutil -tpminfo` et `Win32_Tpm`. `Get-TpmEndorsementKeyInfo` fonctionne (même empreinte). Les valeurs des PCR ne sont lisibles
par aucun outil intégré à Windows ; leur effet est prouvé par le déverrouillage BitLocker (profil 0, 2, 4, 11).
BitLocker et la clé TPM ont été essayés sur le clone seulement ; la vérification de **Windows Hello** et du BitLocker des VM de
l'utilisateur est à sa charge (section 8). La VM de test a été supprimée.

## 7. Dans le code

- `crates/fv-backend/src/tools.rs` : ordre `FV_SWTPM`, `~/.ferrovisor/bin/swtpm`, `Resources` de l'app (dossier `Resources` voisin de
  l'exécutable, ou `FV_RESOURCES_DIR`), puis `$PATH`. Plus de repli silencieux vers `/opt/homebrew`. Un `swtpm` de Homebrew trouvé par
  le `$PATH` fonctionne encore, mais `fvctl doctor` affiche « swtpm de Homebrew : lancer cargo xtask tpm --install » ; s'il manque, le message
  est « construire swtpm : cargo xtask tpm --install (ou définir FV_SWTPM) ». Plus aucun `brew install swtpm`.
- `crates/fv-backend/src/native.rs` : messages d'outil manquant.
- Swift : `MissingToolsHint` (bandeau « Outils manquants ») renvoie `cargo xtask tpm --install` pour `swtpm`, tests mis à jour.
- `xtask/src/tpm.rs`, `xtask/src/main.rs`, `scripts/build-tpm.sh`.
- Tests : 5 tests unitaires dans `tools.rs` (ordre de recherche, absence de repli, messages de `doctor`, détection Homebrew) et 2 dans
  `xtask` (analyseur de `Makefile.am`, empreintes figées).

## 8. À vérifier par l'utilisateur sur ses VM

Sur `win11`, `win11-test` et `win11-sb` (non touchées) : `cargo xtask tpm --install`, démarrer la VM, ouvrir une session, vérifier
que le disque se déverrouille sans demander la clé de récupération BitLocker, que Windows Hello (code PIN, visage) reste valide, et
que `tpm.msc` (ou `tpmtool getdeviceinformation`) indique un TPM prêt. Garder une sauvegarde du dossier `tpm/` et la clé de récupération avant
le premier essai. Le retour en arrière est possible : `FV_SWTPM=/opt/homebrew/bin/swtpm`.

## 9. Suite possible

(Fait ensuite : étape 19l, `docs/phase-19l.md` : `fv-tpmd` remplace `swtpm` et supprime la dépendance à `glib`.)

Supprimer `glib`/`json-glib` (voir section 4) ; lier `libtpms` dans `fv-vmm` (section 3.1 du plan) ; construction reproductible
vérifiée (deux constructions, comparaison des binaires) ; reprise de `libtpms.a`/`libcrypto.a` pour un éventuel TPM intégré à `fv-vmm`.
