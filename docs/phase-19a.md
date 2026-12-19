# Phase 19a, 19b, 19c, 19f : « Rust maximum », premiers lots

Date : 2026-12-19. Suite de `docs/plan-rust-max.md`. Rien n'est commité. Ce document dit, étape par étape, ce qui est remplacé, ce
qui a été comparé (**[obs]** = observé sur cette machine, **[supposé]** = non vérifié), et ce qui reste.

Contraintes tenues : aucun binaire tiers précompilé, aucune dépense, aucun téléchargement Internet (les essais de téléchargement
passent par un serveur de test sur 127.0.0.1), aucune modification des réglages réseau ou des préférences du Mac (lectures seules).

## 19a. Médias ISO en Rust (fin de `hdiutil` et `plutil`)

**Remplacé.**
- `tools_media.rs` : lecture de l'ISO virtio-win par `fv_image::IsoReader` (plus de `hdiutil attach`, de `plutil`, de point de montage
  ni de `MountGuard`) ; écriture de l'ISO « Outils » en mémoire par `fv_image::iso9660::build` (plus de `hdiutil makehybrid`),
  puis écriture atomique (`.building.iso` puis renommage). Marqueur de génération passé de 7 à 8 : les ISO existantes sont
  reconstruites au prochain attachement, depuis l'ISO virtio-win déjà en cache (aucun nouveau téléchargement).
- `unattend.rs` : l'ISO `FVUNATTEND` est écrite par `iso9660::build` (`unattend.iso.part` puis renommage).
- `fv-image/iso9660.rs` : le graveur gère maintenant les sous-dossiers, les tables de chemins complètes (arbre de base et arbre Joliet),
  les répertoires de plusieurs secteurs, les noms de base 8.3 uniques, et refuse ce que Joliet ne porte pas (plus de 64 caractères
  UCS-2, caractères `* : ; ? \`). `IsoReader` gagne `list_dir_joliet` (ce que voit Windows) et `has_joliet`.
- Sécurité de lecture : fichiers `.pdb` ignorés, 128 Mio par fichier et 512 Mio au total au plus ; ISO tronquée ou illisible : erreur, pas
  de panique (tests).

**Comparaisons.**
- [obs] `IsoReader` lit toute l'ISO virtio-win réelle (877 Mo) : 1732 fichiers, 531 dossiers, 1 567 299 641 octets, étiquette
  `virtio-win-0.1.302`, en 16 s (release). La liste SHA-256 fichier par fichier est identique à celle d'un montage `hdiutil` en lecture
  seule (différence vide). Test réel : `crates/fv-image/tests/iso_virtio_win_reel.rs` (variable `FV_VIRTIO_ISO`, ignoré sinon).
- [obs] ISO « Outils » construite **avec l'ancien code** avant toute modification, puis avec le nouveau, toutes deux montées en lecture
  seule : 59 fichiers, même arborescence, 58 SHA-256 identiques ; seul `version.txt` diffère (`generator=7` contre `generator=8`).
  Taille identique (7 755 776 octets). macOS monte la nouvelle ISO avec les noms longs Joliet (`Desinstaller-agent.cmd`).
- [obs] Vue **Windows** : VM `t19a-win` (clone de `base-sb`, convertie `--to native --drop-snapshots --gpu virtio`), nouvelle ISO
  attachée sans téléchargement. Dans Windows, le lecteur `D:` est `FV_TOOLS` en CDFS, 7 755 776 octets ; `Get-ChildItem -Recurse` y
  trouve les 59 fichiers, mêmes chemins (noms longs, casse) et mêmes SHA-256 que l'arbre calculé côté Mac (`Get-FileHash`), via
  `fvctl agent exec`. VM supprimée ensuite.
- [obs] ISO unattend : contenu `autounattend.xml` identique (même SHA-256 `8de29a11…`) entre l'ancienne (hdiutil, 921 600 octets) et la
  nouvelle (53 248 octets), les deux montées en lecture seule ; `IsoReader` voit `autounattend.xml` (1303 octets) dans l'arbre Joliet.
  **Pas d'installation Windows complète** : aucune ISO d'installation Windows dans l'environnement de test (seulement des ISO et images
  Linux). Le démarrage de Windows depuis cette ISO reste à vérifier par un essai d'installation automatique (liste des gros essais).

**Reste.** Rien de `hdiutil`/`plutil` dans `crates/`. Les scripts de construction ne sont pas concernés (étape 19d).

## 19b. `curl` et `openssl` en Rust

**Remplacé.**
- Téléchargements : `fv-catalog` expose `fetch_file` et `Target` (nom, taille, SHA-256 attendus) en plus du catalogue ; `ureq` + `rustls`,
  fichier `.part` repris par `Range`, taille et SHA-256 vérifiés **avant** le renommage, miroirs, refus d'un fichier corrompu. Utilisé par
  `tools_media.rs` (ISO virtio-win) et `fv-secureboot/ms.rs` (objets Microsoft : KEK, db, dbx, avec taille épinglée). Plus de `curl`.
  Le HTTP en clair n'est admis que pour une base de test locale (127.0.0.1) ; hors test, https seulement.
- Clés Secure Boot (`keys.rs`) : RustCrypto de crates.io (`rsa` 0.9, `x509-cert` 0.2.5, `rand_core`), RSA 2048, PKCS#8 en PEM, certificat
  assemblé à la main (`TbsCertificate` + `SigningKey<Sha256>`) pour maîtriser la criticité des extensions. Plus d'`openssl`.
- Dépendances ajoutées : `rsa`, `x509-cert` (et `tls_codec`, `num-bigint-dig`... par transitivité), `rand_core`. Le profil `dev` compile
  `rsa` et les crates de grands entiers en `opt-level = 3` (tests de `fv-secureboot` : 49 s puis 3 s).

**Comparaisons.**
- [obs] Certificats lus par `openssl x509 -text` (local, en test seulement) : même structure que ceux de l'ancien code. Version 3,
  `sha256WithRSAEncryption`, sujet CN puis O en UTF8String, `basicConstraints` critique (CA:TRUE pour PK/KEK, CA:FALSE pour la clé de
  signature des pilotes), `keyUsage` critique (`03 02 02 84` ou `03 02 07 80`), `subjectKeyIdentifier` (SHA-1), `extendedKeyUsage`
  codeSigning pour la signature de pilotes. Seuls diffèrent le numéro de série, les dates, la clé, le SKI et la signature. Dates en UTCTime
  (une première version les émettait en GeneralizedTime : corrigé et testé). `openssl verify` du certificat auto-signé : OK.
- [obs] `enroll.rs` accepte les certificats générés (test `enrolement_avec_les_certificats_generes_en_rust`).
- [obs] Aucune clé existante n'est réécrite : `ensure_key` ne fait rien si clé et certificat existent ; avec une clé seule, il refait
  uniquement le certificat à partir de la clé ; une clé illisible est une erreur sans toucher au fichier. `ensure_all` n'est appelé que
  pour une **nouvelle** VM (`prepare_new_vm_secure_boot`) et par `fvctl keys init` (test `nouvelle_vm_ne_touche_ni_aux_cles_ni_aux_vm_existantes`).
- [obs] Téléchargement : reprise après coupure, refus d'un fichier corrompu, redirections HTML refusées, contre le serveur de test
  127.0.0.1 (tests de `fv-catalog`, `tools_media`, `ms`). Aucun accès Internet.
- [obs] **Secure Boot dans une vraie VM** : maison de test vierge, clés générées par le nouveau code, VM Linux `t19a-sb` (image cloud Ubuntu
  26.04 du cache, `--secure-boot on`). Dans l'invité : `SecureBoot=1`, `SetupMode=0`, variables `PK`, `KEK`, `db`, `dbx` présentes, noyau
  « locked down from EFI Secure Boot mode », `secureboot: Secure boot enabled`. Les DER de `pk.der` et `kek.der` sont dans `efi-vars.fd`.
  `mokutil` n'est pas installé dans l'image : l'état a été lu dans `efivars` et `dmesg`. VM supprimée.
- Non fait : comparaison de PCR 7 avec une inscription de l'ancien code ([supposé] dans le plan) ; Windows avec Secure Boot (pas d'ISO).

**Reste.** `curl` et `openssl` ne subsistent que dans des scripts de construction (19d).

## 19c. Appels système macOS par API directes (nouvelle crate `fv-macos`)

| Avant | Maintenant |
|---|---|
| `codesign -d --entitlements -` (`native.rs`) | lecture du bloc de signature du Mach-O (`LC_CODE_SIGNATURE`, SuperBlob, entitlements XML emplacement 5 puis DER emplacement 7), binaire simple ou universel (tranche arm64), toutes les lectures bornées |
| `defaults read` (`fv-core/regional.rs`) | CoreFoundation `CFPreferencesCopyAppValue` |
| `networksetup -listallhardwareports` (`fv-net/egress.rs`) | SystemConfiguration `SCNetworkInterfaceCopyAll` |
| `route -n get default` (`fv-net/egress.rs`) | `sysctl` `NET_RT_DUMP` (PF_ROUTE), analyse du tampon, `if_indextoname` |
| `ps -p PID -o args=` (`fv-net/tunnel.rs`) | `sysctl` `KERN_PROCARGS2` |

Une différence voulue : un entitlement hyperviseur à `false` n'est plus compté comme présent (l'ancien `grep` le comptait, alors que
Hypervisor.framework le refuserait).

**Comparaisons avec les outils, sur cette machine, lecture seule.** Les comparaisons sont aussi rejouables : `crates/fv-macos/tests/comparaison_outils.rs`
lance l'outil et l'API et exige l'égalité.
- [obs] `AppleLocale` : `fr_FR` des deux côtés ; `AppleCurrentKeyboardLayoutInputSourceID` : `com.apple.keylayout.French` des deux côtés ; clé
  inexistante : l'outil échoue, l'API renvoie `None`.
- [obs] Ports matériels : 8 interfaces (`en4`, `en5`, `en6`, `bridge0`, `en0` Wi-Fi, `en1` à `en3` Thunderbolt), liste et ordre **identiques**.
- [obs] Route par défaut : `en0` des deux côtés.
- [obs] Arguments de processus : 396 processus de l'utilisateur sur 400 identiques à `ps` ; les 4 écarts sont 3 processus sans arguments lisibles et
  1 zombie (`<defunct>`), où l'API renvoie `None` (la couche appelante traite `None` comme « pas notre processus » : sûr).
- [obs] Entitlements : 700 exécutables (`/usr/bin`, `/usr/sbin`, `/bin`, `/sbin`, applications système, binaires du dépôt) × 5 clés = 3500
  comparaisons avec `codesign -d --entitlements -`. 3494 identiques. Les 6 écarts concernent des clés qui ne sont pas un booléen vrai (`com.apple.private.tcc.allow-prompting` de `osascript`, `brctl`, `fdesetup`, `fontrestore` : tableaux ; `app-sandbox` de `fm` et `modelmanagerdump` : le nom de clé apparaît dans la sortie sans valeur vraie) : l'ancien `grep` sur le nom les voyait « présentes », l'API ne retient que `true`. Aucun écart sur
  `com.apple.security.hypervisor`.
- [obs] `fv-vmm` : le binaire signé de `~/.ferrovisor/bin` (lecture seule) et `target/signed/fv-vmm` : `true` ; `target/debug` et `target/release` (signature ad hoc du lieur) : `false` ;
  copie signée avec l'entitlement : `true` ; signée avec `<false/>` : `false` (alors que `codesign` + `grep` aurait répondu vrai).

**Reste, et pourquoi.**
- `pbcopy` (`fvctl`, copie d'un texte) : gain faible, et le presse-papiers ne doit pas être lu ni modifié sur cette machine pendant les essais : laissé.
- `sandbox-exec` (`fv-helper-common/sandbox.rs`) : aucune API publique équivalente : laissé.
- `codesign` de `ProxyBundle.swift` et `osascript` (Swift) : hors Rust, laissés. `cloudflared` et `tailscale` : clients Go non livrés. `swtpm`, `smbd`,
  `pdbedit` : hors de ce lot (19g, 19e, 19k). `iasl`, `cc`, `ar` : construction seulement.

## 19f. `guestfwd` sans `/bin/sh`

`fv-net/nat.rs` : la commande d'une redirection n'est plus lancée par `/bin/sh -c exec ...`. `split_command` la découpe comme
`g_shell_parse_argv` (espaces, guillemets simples, guillemets doubles, antislash : aucune expansion, redirection ni substitution),
puis `Command::new(argv[0])` lance l'exécutable directement, dans son propre groupe de processus comme avant. L'analyse de `--guestfwd`
refuse maintenant une ligne mal formée (guillemet non fermé) dès le démarrage.

- [obs] Tests : `decoupe_de_la_ligne_de_commande` (dont la forme exacte produite par `shell_quote`, chemins avec espaces et apostrophes),
  `guestfwd_sans_shell` (un `;` et une redirection restent des arguments littéraux, rien n'est exécuté), `fv-net/tests/netd.rs` (18 verts),
  `fv-backend/tests/samba_reel.rs` (3 verts, avec le vrai `smbd` et `smbclient` ; il découpe désormais la ligne `smbd_command` du partage par
  `split_command`, comme le moteur).
- [obs] Dans la VM `t19a-win` en marche, `ps` montre `samba-dot-org-smbd` **enfant direct** de `fv-vmm` (puis ses propres enfants), sans `/bin/sh`.

## Vérifications

`cargo fmt --all --check`, `cargo clippy --workspace --exclude fv-display --all-targets -- -D warnings`, clippy `fv-agent-linux` (cible
`aarch64-unknown-linux-musl`) : propres. `FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display` : 1055 réussis, 0 échec, 2 ignorés.
`scripts/build-app.sh` : réussi (`FV_APP_OUT` dans le dossier de travail). Swift non modifié : `swift test` non relancé.

## Essais à garder pour la fin

- Installation automatique de Windows (ISO unattend) puis `Confirm-SecureBootUEFI` : nécessite une ISO Windows.
- Installation des pilotes depuis le média « Outils » dans Windows (`Installer.cmd`), au-delà de la lecture des fichiers.
- Comparaison de PCR 7 avec une inscription de l'ancien code ([supposé] dans le plan).
