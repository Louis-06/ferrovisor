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
- Après l'installation, `fvctl eject` puis `fvctl start` restent des gestes manuels (la VM s'éteint seule à la fin).
  `fvctl tools detach` a aussi retiré le média des outils.
- Non essayé : installation « assistée » (sans `--unattended`) au clavier, assistant de l'app, réseau vers
  Internet (seul le SMB vers l'hôte est prouvé), instantané à chaud avec lecteur de CD (refusé exprès).
- La mise à jour du firmware de production par l'utilisateur est nécessaire pour utiliser l'ISO en natif.
