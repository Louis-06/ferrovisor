# Phase 12 : jalon 10m, installation complète de Windows 11 ARM sous le moteur natif

Matériel : ISO officielle `Windows11_Client_arm64_fr-fr_26300_9457.iso` (8,5 Go, non modifiée), média des
outils et virtio-win (en lecture seule). VM jetable `inst-test` dans `FV_HOME=~/Library/Caches/Ferrovisor/fvh`.

## 1. Résultat

`fvctl create inst-test --iso <ISO> --backend native --unattended`, puis `fvctl start inst-test`, installent
Windows sans aucune frappe de ma part (le seul geste est l'appui automatique sur une touche pour « Press any key
to boot from CD », déjà fait par `fvctl start`).

| Étape | Durée |
|---|---|
| Démarrage, Setup, copie, 2 redémarrages, OOBE, ouverture de session automatique, `Installer.cmd /silent` (pilotes, agent), extinction par Windows | **364 s (6 min 4 s)** |
| `fvctl eject` puis `fvctl start` (ISO éjectée, virtio-gpu) jusqu'à l'agent qui répond | quelques secondes (bureau déjà prêt à la première capture) |
| Arrêt propre (`fvctl stop`, bouton ACPI) | 13 s |

Aucun chiffre QEMU n'existe dans la doc (l'installation sous QEMU était conduite à la main) : pas de comparaison.

Preuves : captures `fvctl screenshot` (Setup en français, « Installation en cours » à 75 %, bureau avec la fenêtre
`Installer.cmd` ouverte puis bureau 3840x2400) ; `fvctl agent inst-test status` : « Agent connecté : version 0.1.0,
Windows 10.0.26300, utilisateur ferrovisor » ; `ping` : « Pong en 55 ms » ; `diag` : adaptateur
« Red Hat VirtIO GPU DOD controller » actif et principal, 3840x2400, service vgpusrv en marche ; réseau :
`agent make-test-file` + `export` (SMB par virtio-net et le NAT maison) livre un fichier de 100 000 octets dont le
SHA-256 est identique. Une copie raw du disque installé est gardée dans
`~/Library/Caches/Ferrovisor/native-win/disk-install-unattended-26300.raw` (`disk-fresh.raw` intact).

## 2. Ce qui manquait au natif, et ce qui a été ajouté

1. **Lecteur de CD-ROM** (`crates/fv-vmm/src/dev/ahci.rs`, option `--cdrom`, répétable). Premier essai : l'ISO en NVMe
   (jalon 10g) démarre, mais Setup affiche « Installer le pilote pour afficher le matériel » : Windows PE ne monte
   l'UDF que sur un vrai CD. Un HBA AHCI (8086:2922, BAR5, 1 à 6 ports) avec lecteurs ATAPI en lecture seule est
   donc émulé : IDENTIFY PACKET DEVICE, PACKET (PIO et DMA), COMRESET, SCSI MMC (INQUIRY, READ CAPACITY, READ 10/12,
   READ TOC, GET CONFIGURATION, GET EVENT STATUS, MODE SENSE, REQUEST SENSE…). Un port par ISO, dans l'ordre :
   ISO d'installation (démarrée par le firmware), `autounattend`, outils. 8 tests.
2. **Firmware** (`scripts/build-firmware.sh`, fonction `apply_local_edk2_changes`) : `SataControllerDxe` et
   `AtaAtapiPassThru` d'EDK2 ajoutés au DSC et au FDF (idempotent, fins de ligne CRLF préservées) ; le manifeste
   porte `"cdrom_ahci": true`. Sans `SataControllerDxe`, `AtaAtapiPassThru` refuse le contrôleur (il exige
   `EFI_IDE_CONTROLLER_INIT_PROTOCOL`). **Il faut reconstruire le firmware** :
   `scripts/build-firmware.sh` (installe dans `~/.ferrovisor/firmware`). J'ai construit le mien dans
   `~/Library/Caches/Ferrovisor/fw-ahci` (utilisé par `FV_VMM_FIRMWARE_DIR`) et n'ai pas touché
   `~/.ferrovisor/firmware`. Le backend refuse de démarrer une VM avec un lecteur de CD si le firmware n'a pas la
   pile AHCI, avec ce message (`firmware_has_cdrom`) ; `missing_for_native` le signale aussi.
3. **Accès MMIO non décodés par le matériel** (`crates/fv-vmm/src/insn.rs`) : Windows PE 26300 accède au TPM CRB
   par une paire `stp`/`ldp` (`ESR.ISV = 0`), ce qui arrêtait le VMM. Le VMM relit l'instruction (traduction du `pc`
   par les tables de pages de l'invité : 4 Kio, 4 niveaux, table de départ réduite pour T1SZ = 17), la décode
   (`LDP`/`STP`/`LDPSW`, `LDR`/`STR` avec écriture de la base) et l'émule. 10 tests.
4. **Affichage** : pendant l'installation (ISO présente), `--gpu ramfb` seul : ni le firmware ni Windows PE n'ont de
   pilote virtio-gpu. Après `fvctl eject`, virtio-gpu comme avant (`viogpudo` installé par les outils).
5. **Backend natif** : `--cdrom` pour l'ISO, l'`autounattend` et les outils (`tools_media` branché au démarrage ;
   pas de branchement à chaud sous le natif), `autounattend` généré par `prepare`, `disk_usage_bytes` (l'appui
   automatique sur une touche de `fvctl start` plantait avec « disk usage non pris en charge »).
6. **Installation automatique** : `fvctl create --unattended` (`VmConfig.unattended`) : `autounattend.xml` complet
   (`unattend.rs`) : français, disque 0 effacé (EFI 300 Mio, MSR 16 Mio, Windows), édition « Windows 11 Pro » avec la
   clé d'installation générique publique de Microsoft (sans elle Setup demande une clé), contournement Secure Boot
   (inchangé), compte local administrateur `ferrovisor` sans mot de passe avec ouverture de session automatique,
   puis `Installer.cmd /silent` depuis le média des outils (nouvelle option, `GENERATOR_VERSION` 7) et
   `shutdown /s` qui signale la fin à l'hôte. Le mode « assisté » (contournements seulement) reste le défaut.
   L'`autounattend` du natif est le même que sous QEMU.

## 3. Levée du blocage

`native_blockers` ne contient plus l'ISO (seul `--secure-boot on` reste). Une nouvelle VM avec ISO est donc créée en
natif par défaut ; l'assistant de l'app l'affiche (la ligne vient du plan Rust, plus de note « QEMU choisi : ISO »).
Tests : `image_iso_choisit_le_natif_automatiquement`, `moteur_option_que_seul_qemu_gere` (Secure Boot).

## 4. Écarts et ce qui reste

- Le dossier de données `FV_HOME` porte `cache/` et `tools/` : pour `--unattended` il faut avoir fait
  `fvctl tools fetch --from <virtio-win.iso>` (aucun téléchargement n'a été fait ici).
- ~~Après l'installation, `fvctl eject` puis `fvctl start` restent des gestes manuels~~ : supprimé par la phase 12b
  (section 5). `fvctl eject` reste disponible (installation assistée, VM arrêtée).
- Non essayé : installation « assistée » (sans `--unattended`) au clavier, assistant de l'app, réseau vers
  Internet (seul le SMB vers l'hôte est prouvé), instantané à chaud avec lecteur de CD (refusé exprès).
- La mise à jour du firmware de production par l'utilisateur est nécessaire pour utiliser l'ISO en natif.

## 5. Phase 12b : installation « en un clic »

`fvctl create X --iso <ISO> --unattended` puis **un seul** `fvctl start X` (ou « Démarrer » dans l'app) : à la fin
de l'installation, Ferrovisor éjecte l'ISO, le média autounattend et le média des outils, puis redémarre la VM
dans sa configuration normale (virtio-gpu, sans lecteur de CD).

### 5.1 Fin réelle de l'installation (choix)

Deux faits, **durables sur disque** dans `run/` du bundle (lisibles par n'importe quel processus) :

1. `agent-seen` : posé par le relais d'agent (`fv-agent-relay`) au premier `hello` de l'agent invité de la séance.
   Setup, les redémarrages, l'OOBE, l'ouverture de session et l'installation de l'agent par `Installer.cmd` ont eu lieu.
2. pas de `stop-requested` : posé par `Backend::stop` (natif et QEMU) **avant** tout arrêt demandé par l'hôte
   (ACPI ou forcé). La VM s'est donc éteinte d'elle-même, par le `shutdown /s` final de l'`autounattend`.

Les deux marqueurs sont effacés au démarrage de la VM, conservés à son arrêt. Un arrêt demandé qui échoue (VM encore
vivante) retire sa demande. Alternatives écartées : message de l'agent ou marqueur d'`Installer.cmd` (exigeraient
de reconstruire l'agent et le média), champ `installing/installed` dans `config.json` (état à synchroniser entre
processus, écrit par un relais concurrent), signal PSCI de `fv-vmm` (le natif seul). Limite connue : un plantage de
`fv-vmm` après l'annonce de l'agent ressemble à une fin (l'éjection serait prématurée) ; rare, car l'annonce a lieu
à la fin de `Installer.cmd`.

### 5.2 Phases et qui enchaîne

`InstallPhase` (`fv-core/src/install.rs`, calculée à chaque lecture, aucun état stocké) :
`none` (pas d'installation automatique, ou ISO éjectée), `pending` (prête ou interrompue), `installing` (VM en marche),
`finalizing` (éteinte d'elle-même, ISO encore là). Elle est dans `VmInfo` (JSON de `fvctl status --json` :
champ `install` ; FFI : `installPhase`).

- **fvctl** : `fvctl start` d'une VM `--unattended` ne rend pas la main : après l'appui automatique, il surveille
  (`Manager::supervise_install`), puis éjecte, redémarre et attend l'agent (`--no-wait` pour rendre la main).
  Ctrl-C ou fermeture du terminal n'arrête pas la VM ; relancer `fvctl start X` reprend la surveillance.
- **App** : `AppModel.refresh` voit `finalizing` et appelle `finishInstall` (éjection + redémarrage), une seule
  tentative par passage en `finalizing`. Marche aussi pour une installation lancée par fvctl.
- **Rattrapage** (aucun processus vivant à la fin) : `Manager::start_with` éjecte d'abord si la phase est
  `finalizing`. Donc le prochain `start` (fvctl ou app) suffit, même après redémarrage du Mac.
- Le média des outils est retiré aussi (`tools_media = false`) : pilotes et agent sont dans Windows, l'agent se met
  à jour par le canal de l'agent.

### 5.3 Progression

App : bandeau de la fiche VM « Installation de Windows en cours… », puis « Finalisation : éjection de l'ISO et
redémarrage de Windows… ». fvctl : `status` affiche « Install. : … » ; `start` écrit les étapes horodatées sur stderr.

### 5.4 Erreurs

- Éjection impossible : configuration inchangée, phase toujours `finalizing`, erreur claire, un nouveau `start` réessaie.
- Redémarrage impossible après éjection : « Windows est installé et l'ISO éjectée, mais le redémarrage a échoué… » ;
  VM arrêtée, phase `none`, aucune boucle (une seule tentative).
- **Arrêt forcé (ou fermeture) pendant l'installation** : jamais d'éjection (`finalize_install` refuse hors
  `finalizing`) ; le `fvctl start` qui surveillait s'arrête avec une erreur explicite. Constat réel : relancer Setup
  sur le disque à moitié écrit s'arrête sur la boîte « Il semble que vous ayez lancé une mise à niveau… » que
  personne ne valide. Le `start` suivant vide donc le disque d'une installation automatique interrompue (fichier creux
  recréé, ou qcow2 supprimé puis recréé par QEMU) et appuie sur une touche : l'installation repart **depuis le
  début** (~6 min). Jamais appliqué à une installation terminée (elle est finalisée d'abord).

### 5.5 QEMU

Même `autounattend`, même relais, même `stop` : la logique est celle du cœur, indépendante du moteur (tests sur
backend factice, `install.rs`). Non lancé en réel sous QEMU (le natif est le moteur par défaut de l'ISO).

### 5.6 Test réel (`FV_HOME=~/Library/Caches/Ferrovisor/fvh`)

Moteur natif, ISO 26300 fr-fr, tout via `fvctl`, `fv-vmm` signé construit par `scripts/build-vmm.sh`.

| Cas | Résultat |
|---|---|
| **Parcours principal** (VM neuve `oneclick-main`, `create --unattended` puis un seul `start`) | **6 min 11 s** (370 s) de `start` jusqu'à « Prête » : appui de touche 12 s, installation, extinction par Windows à 5 min 50, éjection, redémarrage (4 s), agent connecté 3 s plus tard. Bureau 3840x2400, `Red Hat VirtIO GPU DOD controller` actif et principal, `agent ping` 57 ms, `status` : plus d'ISO ni d'outils. |
| **Arrêt forcé pendant Setup** (`stop --force` à ~90 s, Setup à 46 %) | ISO, autounattend et outils conservés, état « installation interrompue », le `start` qui surveillait sort avec une erreur claire. Premier essai de relance : Setup s'arrêtait sur la boîte « mise à niveau » (voir 5.4), d'où le vidage du disque. Relance corrigée : un seul `start`, installation depuis le début jusqu'au bureau, agent connecté (5 min 46 s, sans compter l'arrêt). |
| **Rattrapage** (VM neuve `oneclick-catch`, `start --no-wait`, aucun superviseur, Windows s'éteint seul) | `status` : « finalisation… » avec ISO encore attachée ; un `fvctl start` : message de rattrapage, éjection, démarrage, agent connecté en moins de 40 s. |

Tests : `fv-core/src/install.rs` (10 : phases, arrêt forcé jamais éjecté, rattrapage, supervision, vidage du disque,
échec du redémarrage sans boucle), relais (marqueur du `hello`). `cargo fmt`, clippy `-D warnings` (hôte ; `fv-agent`
inchangé), `FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display`, `swift test` (184), `build-app.sh` vers
`~/Library/Caches/Ferrovisor/testapp` : tous verts. VM de test supprimées, aucun processus restant, aucun disque gardé.

### 5.7 Test dans l'app (2026-12-16)

L'assistant « Nouvelle machine virtuelle » propose, dès qu'une ISO est choisie, « Installation automatique de
Windows » (cochée par défaut ; `CreateVmRequest.unattended`). Premier essai : échec instructif. `fvctl create
--unattended` branchait le média des outils après la création, l'app non : sans `Installer.cmd`, pas d'agent,
Windows s'éteint sans s'annoncer, et le démarrage suivant vide le disque (boucle). Désormais `Manager::start_with`
branche le média des outils à chaque démarrage d'une installation automatique qui ne l'a pas (test
`le_media_des_outils_est_branche_au_demarrage_de_l_installation`).

Second essai, un seul clic sur Démarrer (la VM du premier essai, disque vidé à la relance comme prévu) : bandeau
« Installation de Windows en cours… », agent connecté à 5 min 11, extinction, éjection de l'ISO, du média
`autounattend` et des outils, redémarrage en 3 s, bureau à environ 6 min. La fenêtre Écran, restée ouverte, se
reconnecte seule et affiche le bureau à sa taille.

Reste : erreur affichée si l'éjection échoue ; installation lancée par fvctl et suivie par l'app. Les boutons du
média des outils sont grisés pendant l'installation (`InstallProgress.locksToolsMedia`).

### 5.8 Vérifications annexes (2026-12-16)

- Secure Boot sous QEMU avec le firmware reconstruit (AHCI) : `win11-native` convertie vers QEMU, `fvctl firmware
  … secure-boot on`, démarrage dans l'app : `Confirm-SecureBootUEFI` répond `True`. Conversion annulée ensuite.
- Échelle Windows à 100 % sous QEMU (vue après la phase 11) : non reproduite, l'agent rapporte 200 % courant.
- Arrêt ACPI dépassant 70 s : vu deux fois, au premier démarrage dans un environnement neuf (Windows tout juste
  installé ; premier démarrage sous QEMU après conversion). Mesuré ensuite : 6 s à 2 min du démarrage, 9 s juste
  après l'agent, 12 s avec l'app et l'écran ouverts. Windows finit sa configuration ; le message de délai le dit.
- `fvctl` : la progression d'une conversion n'affiche plus « Conversion du disque » deux fois (100 % à la fin).
