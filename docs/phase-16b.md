# Étape 16b : catalogue d'images cloud (Ubuntu, Debian, Fedora, Kali)

Suite de `phase-16a.md`. Tout est sur le moteur natif `fv-vmm` ; tout le chemin « télécharger, vérifier,
extraire, convertir, configurer » est en Rust (aucun `curl`, `tar`, `xz`, `qemu-img` ni `hdiutil`).
Aucun accès réseau pendant le travail : le serveur HTTP de test est local (127.0.0.1) et sert les fichiers
déjà vérifiés de `~/Library/Application Support/Ferrovisor-tests/images/`, qui est aussi le cache de l'essai
(les originaux n'ont été ni modifiés ni supprimés, vérifié à la fin).

## 1. Ce qui a été fait

### Crate `fv-catalog` (nouveau)

| Module | Rôle |
|---|---|
| `catalog` | Catalogue **épinglé** : id, distribution, version, nom de fichier, URL HTTPS (miroirs dans l'ordre d'essai), taille, somme (SHA-256 ou SHA-512), URL du fichier de sommes, signature (URL + empreinte de clé) quand elle existe, format, groupe administrateur, compte par défaut à éviter, Secure Boot, taille minimale du disque, « roulant ». `check_catalog()` contrôle la cohérence (testé). |
| `cache` | Cache `<données>/images/` (`$FV_HOME/images`) : un fichier par entrée sous son nom officiel, `.part` pendant le téléchargement ; états `Absent / Partial / Present / WrongSize` lus sans relire le contenu ; `verify` relit et compare la somme ; `remove`. |
| `fetch` | Client HTTPS `ureq` 3 + `rustls` (racines Mozilla embarquées, fournisseur aws-lc-rs) : redirections suivies mais **jamais vers du HTTP** (`https_only`), reprise `Range` (réponse 206 contrôlée, 200 = repart de zéro, 416 = repart de zéro), 3 essais par miroir pour les coupures puis miroir suivant, page de blocage anti-robots détectée par la taille annoncée, plus d'octets que la taille épinglée refusé, progression (octets, débit, hôte), annulation (`AtomicBool`, le `.part` est gardé), taille puis somme vérifiées **sur le `.part` avant renommage** : jamais de fichier non vérifié dans le cache. Somme fausse après téléchargement : `.part` supprimé. Fichier déjà en cache : somme relue (aucun réseau) ; somme fausse : erreur, **fichier conservé** (jamais supprimé sans demande explicite). |
| `tarxz` | Extraction d'un membre d'une archive `tar.xz` : décompression xz Rust pur (`lzma-rust2`), lecture tar maison avec **fichiers creux GNU** (`typeflag 'S'`, table creuse en ligne et en blocs d'extension, taille logique en base 256) ; les blocs de zéros (64 Kio) ne sont pas écrits : le disque reste creux. Jamais d'écrasement, aucune sortie partielle en cas d'erreur ou d'annulation. |
| `testserver` | Serveur HTTP local (127.0.0.1) pour les tests : `Range`, pannes injectables (statut d'erreur, coupure unique, `Range` ignoré, page HTML de blocage), journal des requêtes. Exemple `cargo run -p fv-catalog --example serve -- <dossier>`. |

**URL de base de test** : variable `FV_CATALOG_TEST_BASE_URL=http://127.0.0.1:PORT/` ; remplace toutes les URL du
catalogue par `<base><nom du fichier>`. **Refusée** si l'hôte n'est pas 127.0.0.1, localhost ou [::1] en HTTP
(testé : `https://…`, `http://192.168…`, `http://127.0.0.1.evil.org/` refusés).

### Format réel de l'image Kali (archive locale ouverte)

`kali-linux-2026.3-cloud-genericcloud-arm64.tar.xz` (217 Mio, xz multi-blocs 47 blocs, CRC64) contient **un seul
membre `disk.raw` : image BRUTE (pas qcow2) de 26 843 545 600 octets (25 Gio) en tar creux GNU** (1,03 Gio stocké).
L'extraction écrit donc directement le disque de la VM, restée creuse (1,2 Go alloués pour 30 Gio logiques). Vérifié
**identique octet pour octet** à l'extraction de `bsdtar` sur les 25 Gio (`cmp`).

### Intégration

- `fv-core` : `LinuxCreate.catalog` (exclusif avec `image`/`iso`) ; `Manager::images()`, `fetch_image`,
  `verify_image`, `remove_image`, `with_image_cache` ; `create` retrouve l'image dans le cache, **relit sa somme avant
  tout effet de bord**, prend la distribution, le groupe administrateur (`wheel` Fedora, `sudo`/`adm` ailleurs), la
  taille minimale du disque (refus sinon) et Secure Boot du catalogue ; refuse le compte que l'image crée elle-même
  (`ubuntu`, `debian`, `fedora`, `kali`). Archive : extraction Rust vers `disk.raw`, puis agrandissement à `--disk`.
  `CoreError::Image` (annulation distinguée côté app : `FvError.Cancelled`).
- `fvctl` : `create --os linux --distro <d> --cloud [--version <v>] --user … --password-stdin|--password-file`
  (contrôle le compte **avant** de télécharger ; télécharge si absent ; progression sur stderr) ;
  `fvctl images list|pull|verify|remove` (`--json` partout ; Ctrl-C interrompt un téléchargement et le `.part` reste).
- `fv-ffi` : `image_catalog()`, `fetch_image(id, listener, cancel)`, `verify_image`, `remove_image`, `CancelToken`,
  `ImageListener` ; `LinuxCreateRequest.catalog_id`.
- **App** : l'assistant « Nouvelle VM Linux » propose par défaut « Image officielle (téléchargée) » : liste du
  catalogue (symboles SF génériques, aucune marque en image), taille, état du cache (« À télécharger », « Dans le
  cache », « Téléchargement interrompu : reprise possible », « fichier inutilisable »), mentions (Secure Boot coupé pour
  Kali, archive, adresse « latest », groupe administrateur), disque proposé ≥ minimum de l'image (Kali : 32 Gio et
  plus), « Télécharger et créer » avec barre, débit, temps restant, « Annuler le téléchargement » (reprise ensuite) et
  « Retirer du cache ». Logique dans `FerrovisorKit/ImageCatalogLogic.swift` (10 tests Swift ajoutés).
- **Clones** (fait, simple) : le clone d'une VM créée depuis une image cloud reçoit un **nouvel `instance-id`**
  (remplacement sur place des 16 hexadécimaux du `meta-data` dans la copie de `cidata.iso`, l'original n'est jamais
  touché) ; le `user-data` des nouvelles VM contient un `runcmd` par instance qui, au 2e passage seulement, régénère
  `/etc/machine-id` (cloud-init régénère aussi les clés SSH de l'hôte). Les VM de 16a n'ont pas ce `runcmd` : leurs
  clones changent d'instance mais pas de machine-id (à refaire si besoin, voir §5).

### Découvertes des essais réels (corrigées)

1. **Kali nomme sa carte `eth0`** (`net.ifnames=0`) : le `network-config` de 16a (`match: name: "en*"`) ne la
   configurait pas (aucune IP). Il vaut maintenant `name: "e*"` (couvre `enp0s5`, `ens3`, `eth0`), toujours sans MAC.
2. **Kali ne démarre pas avec Secure Boot** : le firmware répond `Access Denied -- rejected` pour le disque NVMe (le
   chargeur de l'image n'est pas signé par une clé de notre `db`). Le catalogue marque Kali `secure_boot: false` et la
   création `auto` le coupe ; l'assistant l'indique. À revoir si Kali publie un shim signé.
3. **Console série de Kali : shell root déjà ouvert, sans mot de passe** (autologin de l'image sur `ttyAMA0`).
   Accessible seulement par la socket du Mac de l'utilisateur ; noté, pas modifié.
4. Les fichiers de moins d'une quinzaine de Mio sont intégralement alloués par APFS : les tests de fichier creux
   utilisent 64 Mio.

## 2. Essais réels (moteur natif installé, `fvctl` en `release`, 2 vCPU, 2 Gio, disque 30 Gio, cache local, aucun réseau pour la création)

Création : `fvctl create t16b-<d> --os linux --distro <d> --cloud --user louis --password-file …` (le mot de passe est
haché `$6$` dans `cidata.iso`, jamais en clair). Démarrage : `fvctl start` puis connexion par la console série
(socket `run/serial.sock`) avec le compte créé ; durées mesurées depuis `fvctl start`.

| Distribution | Création (somme + conversion/extraction) | Invite de connexion | Shell authentifié | Arrêt ACPI | IP sur `partage` | Secure Boot |
|---|---|---|---|---|---|---|
| Debian 13 genericcloud | 2,3 s | 5,5 s | 6,5 s | 3,9 s | 10.0.2.100 (`enp0s5`) | actif |
| Fedora Cloud Base 45 | 2,6 s | 11,3 s | 12,3 s | 3,5 s | 10.0.2.100 (`enp0s5`) | actif |
| Ubuntu 26.04 | 6,4 s | 8,8 s | 9,8 s | 5,0 s | 10.0.2.101 (`enp0s5`) | actif |
| Kali 2026.3 (tar.xz) | 8,5 s (dont extraction de 25 Gio creux) | 9,9 s | 10,9 s | 4,0 s | 10.0.2.101 (`eth0`) | **coupé** |

Pour chacune : `id` (groupes `sudo`/`adm`, Fedora `wheel`), `sudo -n true` OK, `cloud-init status: done`, route par
défaut 10.0.2.2, `curl -sI https://example.com` : HTTP/2 200, `timedatectl` : UTC (RTC = UTC), arrêt ACPI propre
(`reboot: Power down` dans le journal), aucun compte par défaut (`debian`, `ubuntu`, `fedora`, `kali`) créé.
Kali : mot de passe du compte créé vérifié par `su` depuis un compte non root (« accepté »).

| Autre essai | Résultat |
|---|---|
| `fvctl images pull` (4 images, depuis le serveur local vers un cache vide) | 0,5 à 2,0 s chacune (disque local, somme comprise) ; `images verify` des 4 originaux : SHA-256/512 correctes (Ubuntu 1,6 s, Debian 0,4 s, Fedora 1,0 s, Kali 0,4 s) |
| Octet corrompu dans une copie du cache | `images verify` et `create --cloud` : « somme SHA-512 incorrecte … fichier refusé » ; le fichier reste ; `images remove` le retire |
| `--distro alpine --cloud`, `--user ubuntu` sur Ubuntu | refus clairs avant tout téléchargement |
| `FV_CATALOG_TEST_BASE_URL=http://example.com/` | refusé |
| **Clone** de la VM Debian (après un premier démarrage) | `machine-id` `fed096…` → `012798…`, `instance-id` `iid-44aa…` → `iid-bfdf…`, clé SSH hôte ED25519 différente, nouvelle MAC ; `cloud-init status: done`, `sudo` OK. Même nom d'hôte (renommage : 16h) et même IP (la VM d'origine était arrêtée) |
| Essai Kali avec Secure Boot actif | pas de démarrage (« Access Denied ») ; sans : démarrage |

HTTPS réel (certificats Mozilla, miroirs Fedora `mirror.in2p3.fr` et `download.fedoraproject.org`) **non exercé** : aucun
accès réseau n'était permis. Le chemin HTTPS de `ureq`/`rustls` est celui de la bibliothèque ; seul HTTP local est testé.

## 3. Décisions

- **Pas de vérification GPG à l'exécution.** Les sommes sont épinglées dans le catalogue, livré avec l'application :
  c'est la racine de confiance, une signature ne protège que le fichier de sommes qu'on ne télécharge pas. La clé n'est
  utile qu'au moment de mettre le catalogue à jour (opération de développeur). Évalué : `pgp` (rPGP, Rust pur) se
  compile en une dizaine de secondes mais tire environ 500 lignes d'arbre de dépendances (RSA, courbes, etc.), et il
  faudrait embarquer les clés (non disponibles hors ligne ici, absentes du trousseau de la machine). Le catalogue
  conserve l'URL de la signature et l'empreinte de la clé (Ubuntu D2EB4462…7C81, Fedora 4F50A611…861E) pour la mise à jour :
  `gpg --verify SHA256SUMS.gpg SHA256SUMS` (Ubuntu), `gpg --verify Fedora-Cloud-45-1.4-aarch64-CHECKSUM` (Fedora,
  signé en clair) ; Debian et Kali : pas de signature publiée dans ces dossiers.
- **Debian « latest »** : l'adresse bouge ; la somme et la taille de **ce** fichier sont épinglées. Quand Debian publie
  une nouvelle image, `fetch` échoue (somme ou taille) avec une mention explicite et le catalogue doit être mis à jour
  (nouvelle somme prise dans `SHA512SUMS`). L'entrée porte `rolling: true` (affiché dans `images list` et l'app).
- **Miroirs Fedora** : `dl.fedoraproject.org` d'abord, puis `mirror.in2p3.fr` et `download.fedoraproject.org`
  (redirecteur). Les deux derniers chemins sont ceux de l'arborescence standard de Fedora mais **n'ont pas pu être
  vérifiés hors ligne** ; une erreur de chemin ne fait que passer au miroir suivant (la somme épinglée reste le garde-fou).
- **MSRV** : `fv-catalog` déclare `rust-version = "1.85"` (dépendances en édition 2024) ; le reste du dépôt reste à 1.80.
- Cache = `<données>/images/` (le même dossier que les images de test de l'utilisateur) ; la somme est relue à chaque
  usage (≈ 0,4 à 1,6 s) plutôt que mise en cache dans un fichier de marque, par prudence.

## 4. Tests ajoutés

- `fv-catalog` (20) : cohérence du catalogue, recherches, états du cache, sommes connues, annulation du hachage ;
  `fetch` : téléchargement complet vérifié (+ aucun réseau au 2e appel), reprise `Range`, `Range` ignoré, coupure puis
  reprise automatique, somme fausse (aucun fichier final ni `.part`), cache à somme fausse ou taille fausse (fichier
  conservé, aucune requête), erreurs 403/404/500 et page de blocage, miroir suivant, annulation (`.part` gardé puis
  reprise), base de test non locale refusée, HTTP refusé hors base de test ; `tarxz` : fichier creux GNU avec bloc
  d'extension et vérification du trou (`SEEK_DATA`), membre ordinaire, membre absent, annulation, archive tronquée ou
  invalide (aucune sortie partielle), nombres base 256, archive Kali réelle si présente (taille, GPT).
- `fv-image` (2) : nouvel `instance-id` sur place, `runcmd` de régénération de l'identité ; `network-config` `e*`.
- `fv-core` (3) : clone d'une VM cloud (instance-id changé, original intact, hachage conservé) ; catalogue : absente,
  partielle, mauvaise taille, mauvaise somme, exclusivité, aucune VM laissée, fichier jamais supprimé ; création réelle
  Debian avec les images de l'utilisateur si présentes (compte réservé, disque trop petit, cidata).
- `fv-ffi` (2) : catalogue exposé (ordre, distributions, état partiel), jeton d'annulation.
- Swift `ImageCatalogLogicTests` (10) : tailles, durées, progression et temps restant, état du cache, tailles de disque
  minimales (Kali), compte réservé, mentions, symboles, recherche, requête et problèmes avec le catalogue.

## 5. Points douteux et suite

- HTTPS réel non essayé (voir plus haut) ; le premier vrai `images pull` en ligne est à surveiller (Anubis chez
  `dl.fedoraproject.org`, redirections de `cdimage.debian.org`).
- `aws-lc-sys` (rustls) compile du C avec `cmake` : première compilation plus longue ; ce n'est pas du « Rust pur »
  côté chiffrement (rustls lui-même l'est).
- Le test de `fv-net` `portfwd::tests::conflit_de_port_detecte` a échoué une fois dans la suite complète (concurrence
  sur un port) et réussit isolément : sans lien avec cette étape.
- Hostname du clone identique à celui de l'original ; machine-id non régénéré pour les clones de VM de 16a : 16h.
- Alpine n'est pas au catalogue (ISO seulement, hors images cloud) ; ISO Kali (installateur) : étape 16f.
- Secure Boot de Kali coupé : si l'on veut le garder, il faudrait installer le shim Debian dans l'ESP (fichier d'image à
  modifier) ou enrôler la clé du chargeur dans notre `db`.
- La console série root de Kali est celle de l'image ; l'agent Linux (16c) pourra la verrouiller.
