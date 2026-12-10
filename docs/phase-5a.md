# Phase 5a — Instantanés (snapshots) et clones

Objectif : comme le gestionnaire d'instantanés de Parallels. Prendre un instantané (VM arrêtée
**ou en marche**), y revenir, le supprimer ; cloner une VM en un clic.

## Ce qu'un instantané doit contenir

Une VM Windows 11 a **trois états persistants liés** : le disque (`disk.qcow2`), les variables
UEFI (`efi-vars.fd`) et l'état du TPM (`tpm/`, swtpm). Windows peut avoir activé le chiffrement
de l'appareil (BitLocker scellé par le TPM) : restaurer le disque sans le TPM correspondant peut
rendre la VM inutilisable. **Les trois sont toujours capturés et restaurés ensemble**, plus
`config.json` (taille mémoire, etc. au moment de l'instantané — restauration de la config
optionnelle, voir plus bas).

## Instantané à froid (VM arrêtée) — obligatoire, fiable

- Disque : instantané **interne** qcow2 (`qemu-img snapshot -c <id> disk.qcow2`), id = identifiant
  court aléatoire ; le nom lisible est dans nos métadonnées.
- `snapshots/<id>/` : `efi-vars.fd`, `tpm/` (copie récursive, ou `clonefile` APFS), `config.json`,
  `meta.json` { id, name, description, created_at, kind: "cold"|"live", parent, disk_snapshot,
  vm_state: bool, ferrovisor_version }.
- Restauration : VM arrêtée obligatoirement ; `qemu-img snapshot -a <id>` ; remplacer efi-vars et
  tpm/ par la copie (en gardant l'état actuel dans une sauvegarde temporaire jusqu'à réussite
  complète : restauration transactionnelle, retour arrière si une étape échoue).
- Suppression : `qemu-img snapshot -d <id>` + dossier. Noter (doc et UI) que qcow2 ne rend pas
  la place disque immédiatement.
- Jamais `qemu-img snapshot` sur un disque ouvert par QEMU : vérifier l'état (verrou qcow2) et
  refuser proprement.

## Instantané à chaud (VM en marche) — avec la mémoire

- QMP : `snapshot-save` (job asynchrone, `vmstate` dans le même qcow2, `devices: [disk]`), puis
  `snapshot-load` pour revenir **sans redémarrer Windows**, `snapshot-delete`. Suivre les jobs
  (`query-jobs`, événements `JOB_STATUS_CHANGE`), `job-dismiss`.
- **À vérifier d'abord sur une VM de test** : HVF aarch64 + notre machine (`virt`, GIC, tpm-tis,
  virtio-gpu, xhci, nvme, virtio-serial, guestfwd/slirp, usb-bot du média des outils) supporte-t-il
  la sauvegarde d'état ? Chaque appareil doit être migrable ; un appareil « unmigratable »
  bloque `snapshot-save` avec un message. Tester : démarrer la VM de test sur le shell UEFI, taper
  une commande visible, `snapshot-save`, taper autre chose, `snapshot-load`, capture d'écran →
  l'écran doit revenir à l'état sauvegardé. Documenter le résultat exact dans ce fichier.
- TPM : swtpm sait transmettre son état via la migration QEMU (`tpm-emulator` migrable si swtpm
  le supporte) ; vérifier que l'état TPM est bien dans le vmstate (sinon copier `tpm/` pendant
  que la VM est en pause, et le restaurer avant `snapshot-load` — à concevoir proprement).
  Copier aussi `efi-vars.fd` (VM en pause pendant la copie : `stop` / `cont` QMP).
- Le média des outils (CD amovible) : le détacher avant la sauvegarde s'il gêne, ou documenter.
- **Si le chaud est impossible** sous HVF : l'UI propose « Arrêter Windows et prendre
  l'instantané » (arrêt propre via l'agent, attente de l'arrêt, instantané à froid, redémarrage
  optionnel). Pas d'instantané « disque seul » d'une VM en marche (incohérent).
- Durée : afficher la progression (taille du vmstate ≈ mémoire utilisée).

## Clones

- **Clone complet instantané** : `clonefile` du bundle entier (APFS, copie à la demande, sans
  place disque au départ). VM arrêtée obligatoirement.
- Le clone reçoit : nouveau nom, nouvel UUID, nouvelle adresse MAC (si fixée dans la config),
  nouveau mot de passe Samba, `run/` et `logs/` vides, instantanés **non copiés** par défaut
  (option « Garder les instantanés »). Le TPM est **réinitialisé** par défaut (nouvel état swtpm
  vierge) sauf option « Clone identique » — attention : avec BitLocker actif, un TPM neuf
  demandera la clé de récupération ; l'expliquer dans l'UI (case décochée par défaut, texte
  clair). Choix par défaut : TPM copié (« Clone identique ») si le chiffrement ne peut pas être
  détecté — à toi de proposer et justifier dans le rapport.
- Windows en double (même SID/nom de machine) : acceptable pour un usage personnel ; le signaler.

## Interfaces

- fv-core : `snapshots(vm)`, `take_snapshot(vm, name, description) -> Snapshot` (choisit froid ou
  chaud selon l'état), `restore_snapshot(vm, id)`, `delete_snapshot(vm, id)`,
  `clone_vm(vm, new_name, options)`, avec progression (rappel) pour le chaud et les copies.
- fvctl : `fvctl snapshot <vm> list|take <nom> [--description]|restore <id|nom>|delete <id|nom>`,
  `fvctl clone <vm> <nouveau-nom> [--keep-snapshots] [--fresh-tpm]`.
- FFI + App :
  - fenêtre « Instantanés » (menu Machine et bouton dans le détail) : liste chronologique (nom,
    date, à froid / avec mémoire), boutons Prendre un instantané… (feuille nom + description),
    Revenir (confirmation : « l'état actuel non sauvegardé sera perdu »), Supprimer
    (confirmation) ; progression pendant les opérations ;
  - « Cloner… » dans le menu contextuel de la liste des VM (feuille : nom, options).
- Raccourci : ⌥⌘S « Prendre un instantané ».

## Critères de fin
- fmt, clippy -D warnings, cargo test, swift test, build-app.
- Tests unitaires : métadonnées, transaction de restauration (échec simulé à chaque étape →
  état d'origine intact), choix froid/chaud, clone (identité régénérée, fichiers exclus).
- Tests réels sur VM de test (sans ISO, shell UEFI) : froid complet (take/restore/delete),
  chaud si possible (cycle décrit plus haut), clone qui démarre.
- La VM `win11` de l'utilisateur n'est pas touchée ; la validation sera faite par Opus.


---

# Résultats de l'implémentation

## Essai réel : `snapshot-save` / `snapshot-load` sous HVF (QEMU 11.1.4, swtpm 0.10.2)

VM de test `fv-test-snap` (1 Gio, 2 vCPU, sans ISO, shell UEFI), avec **notre ligne de commande
complète** : `virt,highmem=on` + HVF, GIC, `tpm-tis-device` (swtpm), `virtio-gpu-pci`,
`qemu-xhci` + `usb-kbd` + `usb-tablet`, `nvme`, `virtio-serial-pci` + `virtserialport` (socket
de l'agent), `virtio-balloon-pci`, `virtio-rng-pci`, `virtio-net-pci` (slirp), pflash UEFI.

- **Aucun appareil bloquant** : `snapshot-save` réussit du premier coup, sans message
  « non migrable » (le TPM `tpm-emulator` transmet son état dans le flux de migration).
  Le job est instantané en apparence (progression QEMU toujours 1/1) ; vmstate ≈ 69 à 102 Mio
  pour 1 Gio de RAM (la RAM libre n'est pas écrite), ~0,2 à 0,3 s.
- **Cycle visuel** : `echo AAA` → `snapshot-save` → `echo bbb` → `snapshot-load` → capture d'écran
  **identique octet pour octet** à celle d'avant la sauvegarde (même MD5) ; l'invité répond
  ensuite normalement au clavier.
- Avec le média des outils branché (usb-bot + scsi-cd) : la sauvegarde réussit aussi.
- `snapshot-load` sur une VM **fraîchement démarrée avec `-S`** fonctionne : c'est le seul
  chemin utilisé pour restaurer un instantané à chaud (voir « Correction après essai sur une VM
  de type win11 » plus bas : le chargement dans un QEMU qui a déjà fait tourner l'invité plante).
- Pièges rencontrés (tous traités dans le code) :
  1. `snapshot-save` / `-load` / `-delete` exigent des **noms de noeuds** et le paramètre `devices`
     (même pour `snapshot-delete`) ; le noeud du disque (`-drive id=disk0`) a un nom automatique
     `#blockNNN` qui change à chaque démarrage : on le relit par `query-block` à chaque appel.
  2. **Les appareils doivent être identiques** à la sauvegarde et au chargement, sinon
     `Unknown section or instance '0000:00:03.0/3/usb-storage' 0. Make sure that your current VM
     setup matches your saved VM setup, including any hotplugged devices`. Le chargement se faisant
     maintenant toujours dans un QEMU neuf lancé avec la configuration de l'instantané, le média
     des outils est simplement mis (ou non) dans la ligne de commande de ce QEMU ; le
     périphérique reste sur un **port USB imposé** (`port=3`) pour que le port soit le même à
     la sauvegarde et au chargement.
  3. Un changement de matériel (mémoire, vCPU, ISO branché) rend l'instantané à chaud non
     rechargeable : **refus** avant toute modification (voir plus bas, restauration « disque seul »).
4. Le fichier `efi-vars.fd` n'est pas dans le vmstate comme *fichier* (le contenu du flash est
     migré avec la RAM) : il est copié VM en pause dans l'instantané, et réécrit **sur place**
     (même inode, QEMU le garde ouvert) avant `snapshot-load` pour que le fichier reste cohérent.
- Conséquences à connaître : après un retour à chaud, l'horloge de l'invité est celle de
  l'instantané (Windows se resynchronise seul) ; les connexions réseau ouvertes et la session de
  l'agent invité datent de l'instantané (le canal virtio-série est restauré avec l'état du
  pilote, le relais hôte garde sa socket) : non vérifié avec un vrai Windows.
- Le repli « arrêt propre puis instantané à froid » est tout de même implémenté
  (`take_snapshot_after_shutdown`, `fvctl snapshot <vm> take <nom> --shutdown [--restart]`, bouton
  de l'app) : il est proposé quand QEMU signale un appareil non migrable
  (`CoreError::LiveUnsupported`).

## Modèle de données

`snapshots/<id>/` (id = 8 hex aléatoires, aussi l'étiquette qcow2) : `meta.json` (champs de la
spec + `hardware { cpus, memory_mib, install_iso, tools_media }`), `efi-vars.fd`, `tpm/`,
`config.json` ; `snapshots/current` = dernier instantané pris ou restauré (sert de `parent`).
`snapshots/.lock` : verrou `flock` d'exclusion entre l'app et `fvctl` ; `snapshots/.restore-backup/`
n'existe que pendant une restauration. Noms uniques par VM, 100 caractères.

## Comportement

- **Prise** : VM arrêtée → froid (copie UEFI + TPM par clonefile, `qemu-img snapshot -c`) ; VM
  en marche → chaud (pause QMP, copie UEFI/TPM/config, `snapshot-save`, reprise ; la VM est toujours
  reprise, même en cas d'erreur ; une VM déjà en pause reste en pause). Jamais de disque seul d'une
  VM en marche. Jamais `qemu-img snapshot` sur un disque ouvert (état vérifié dans le backend).
- **Restauration d'un instantané à froid** (VM arrêtée obligatoirement) : transaction — l'état
  actuel (UEFI, TPM, config si demandée) est mis de côté dans `.restore-backup/`, UEFI/TPM/config
  sont posés, **le disque est restauré en dernier** (seule étape qui ne se défait pas) ; tout
  échec remet l'état d'origine ; une restauration interrompue (arrêt brutal) est défaite ou
  validée au prochain appel (marqueur `committed`).
- **Restauration d'un instantané à chaud** (VM en marche ou arrêtée — même chemin) :
  1. vérifications **avant toute modification** (matériel identique, ISO des outils présente) ;
     sinon erreur `MemoryNotRestorable` et rien n'est touché (VM en marche : elle n'est pas arrêtée) ;
  2. VM en marche : arrêt immédiat (`quit`) du QEMU courant ;
  3. transaction ci-dessus **avec en plus un clone APFS du disque** (`.restore-backup/disk.qcow2`,
     instantané et sans place) ;
  4. QEMU **neuf** démarré en pause (`-S`) avec le matériel de l'instantané, `snapshot-load`,
     `cont` ;
  5. si 4 échoue : VM coupée et **retour arrière complet** (disque, UEFI, TPM, config) ; erreur
     `MemoryNotRestorable` qui propose le disque seul. Windows n'est jamais laissé dans un état
     « VM en marche sans mémoire » sans accord.
- **Disque seul** (`fvctl snapshot <vm> restore <x> --disk-only`, ou bouton explicite de l'app
  après un refus, avec le texte « Windows redémarrera comme après une coupure de courant ») :
  seul cas où le disque d'un instantané avec mémoire est restauré sans la mémoire ; VM arrêtée
  obligatoire ; un avertissement est renvoyé. Jamais déclenché automatiquement.
- **Suppression** : `qemu-img snapshot -d` (VM arrêtée) ou `snapshot-delete` (VM en marche) puis
  dossier ; les enfants sont rattachés au parent. qcow2 ne rend pas la place tout de suite.
- **Clone** (`clone_vm`, VM arrêtée) : `clonefile` du bundle entier (repli copie si non APFS) dans
  `<nom>.fvm.partial`, puis : `run/`, `logs/`, `shares/` vidés (nouveau mot de passe Samba généré
  au premier démarrage), nouvel UUID, nom et date, instantanés internes retirés du clone et
  `snapshots/` supprimé (sauf `--keep-snapshots`), puis renommage. Échec → rien ne reste. Pas
  d'adresse MAC dans la configuration : rien à régénérer.
- **TPM des clones — choix : copié par défaut** (« clone identique »), `--fresh-tpm` /
  case « Réinitialiser le TPM » pour un TPM vierge. Raison : l'hôte ne peut pas savoir si Windows a
  activé BitLocker/le chiffrement de l'appareil (scellé au TPM) ; un TPM neuf demanderait alors la
  clé de récupération, avec risque de clone inutilisable si elle est perdue, alors qu'un TPM copié
  ne coûte rien (les deux VM ont des TPM indépendants dès le clone). Windows reste en double (même
  SID et nom de machine) : signalé dans l'UI et par `fvctl`.

## Interfaces livrées

- fv-core : `snapshots`, `take_snapshot`, `take_snapshot_after_shutdown`, `restore_snapshot`
  (`RestoreOptions { restore_config, resume_memory }` → `RestoreOutcome`), `delete_snapshot`,
  `clone_vm` (`CloneOptions { keep_snapshots, fresh_tpm }`) ; progression par rappel
  (`Progress { phase, fraction }`). Pas de progression granulaire côté QEMU : pour le chaud elle est
  estimée par la croissance du qcow2 rapportée à la mémoire de la VM (plafonnée à 97 %).
- fvctl : `snapshot <vm> list|take|restore|delete`, `clone <vm> <nouveau> [--keep-snapshots]
  [--fresh-tpm]` (`--json` partout ; confirmation sauf `-y`).
- FFI : `list_snapshots`, `take_snapshot`, `take_snapshot_after_shutdown`, `restore_snapshot`,
  `delete_snapshot`, `clone_vm`, callback `ProgressListener`, erreurs `LiveSnapshotUnsupported`,
  `VmUnstable`, `Busy`.
- App : fenêtre « Instantanés » (menu Machine, bouton du détail, menu contextuel de la liste),
  feuille « Prendre un instantané », confirmations Revenir/Supprimer, offre de repli
  « Arrêter Windows et prendre l'instantané », feuille « Cloner… » (menu contextuel et bouton),
  raccourci ⌥⌘S.

## Limites

- Instantané à chaud lié à la ligne de commande QEMU : tout changement futur d'appareils
  l'invalide (refus à l'avance si c'est détectable : matériel de la config ; sinon, échec du
  chargement et retour arrière complet).
- Le retour à un instantané à chaud arrête puis relance le processus QEMU (~2 s) : l'écran de
  l'app se reconnecte ; Windows, lui, reprend sans redémarrer.
- Le xHCI n'a que 4 ports : le média des outils (port 3) ne coexiste pas avec l'ISO d'installation
  et le média unattend (ports 3 et 4) — comme avant.
- Les tests avec un Windows installé complet (BitLocker, agent, Samba, virtio-gpu 3840x2400
  avec pilote) restent à faire ; voir les résultats réels ci-dessous.


## Correction après essai sur une VM de type win11 (QEMU 11.1.4, HVF)

### Symptômes observés sur la vraie VM Windows 11
1. `snapshot take` VM en marche : OK. 2. `restore` VM en marche : QEMU meurt
(`Assertion failed: (!auto_alloc || *pptr == NULL), function vmstate_load_next, vmstate.c:290`,
précédée d'un `HV_BAD_ARGUMENT` hvf-all.c:123). 3. `restore` VM arrêtée : message « média des
outils introuvable » alors que les outils étaient attachés, et disque restauré **sans** mémoire.

### Cause 1 — plantage du chargement à chaud (reproduit, cause identifiée)
`snapshot-load` dans un QEMU dont l'invité a déjà tourné fait échouer une assertion de
`migration/vmstate.c` : les champs `aer_reqs`, `sq` et `cq` du contrôleur **NVMe**
(`hw/nvme/ctrl.c`, `VMSTATE_VARRAY_OF_POINTER_TO_STRUCT_*_ALLOC`) exigent un tableau de pointeurs
NULL, or un contrôleur initialisé par Windows a déjà ses files d'E/S et ses requêtes AER
(Event Request) allouées. C'est un défaut de QEMU (le chargement n'est valable que dans un
processus neuf) ; le shell UEFI ne laisse pas assez d'état, d'où des essais « qui passaient ».
- Reproduit avec Windows Setup (WinPE : TPM, NVMe, xHCI initialisés par Windows) : `take` puis
  `restore` VM en marche → même assertion, QEMU mort. Avec `-trace vmstate_load*` la dernière
  ligne avant l'abandon est `vmstate_load_state_field nvme:aer_reqs`.
- Le même instantané chargé dans un QEMU neuf lancé avec `-S` : chargement réussi, écran
  identique octet pour octet à celui de la sauvegarde, invité réactif après `cont`.
- Le `HV_BAD_ARGUMENT` (hv_vm_unmap, branche « région non alignée / hors RAM » de
  `hvf_set_phys_mem`) n'a pas été reproduit ; il accompagne l'arrêt brutal et n'apparaît pas
  dans le chemin « QEMU neuf ». À surveiller sur Windows complet (voir limites).

### Correctif
La restauration à chaud passe **toujours** par un QEMU neuf (`-S`) : VM en marche → vérifications,
arrêt, transaction, démarrage en pause, `snapshot-load`, `cont`. Plus aucun `snapshot-load` dans
un QEMU qui a tourné. Les hotplug/hotunplug du média des outils avant chargement et la copie
en place de `efi-vars.fd` n'ont plus lieu d'être et ont été retirés.

### Cause 2 — « média des outils introuvable »
Le contrôle utilisait `tools_iso_built`, qui compare un marqueur (version du générateur + chemin
et empreinte de l'agent invité trouvé par **l'exécutable courant**) : faux dès que `fvctl` et
l'app ne trouvent pas le même `fv-agent.exe`, alors que le démarrage de la VM ne demande que
l'existence du fichier ISO. Le contrôle est aligné sur le démarrage (`tools_iso.is_file()`).
Reproduit avec une ISO présente sans marqueur (`fvctl tools status` : « construit : non » alors
que « Attaché à : … ») ; test `media_des_outils_et_materiel_verifies_avant_toute_modification`.

### Disque seul : jamais sans accord
Un instantané avec mémoire n'est plus jamais restauré en « disque seul » (équivalent d'une
coupure de courant) sans option explicite : `--disk-only` (fvctl) ou bouton confirmé de l'app
après refus. Par défaut : erreur claire, rien de modifié ; et si le rechargement de la mémoire
échoue après coup, retour arrière complet (clone APFS du disque).

### Résultats des essais (VM de test, FV_HOME temporaire, `win11` non touchée)
| Variante | Avant | Après |
|---|---|---|
| UEFI shell, 6 Gio, 4 vCPU, TPM, virtio-gpu 3840x2400, outils, Samba ; restore VM en marche | OK | OK (QEMU neuf) |
| même VM, restore VM arrêtée | OK | OK |
| Windows Setup (WinPE), 4 Gio, ramfb, TPM, NVMe ; restore VM en marche | **plantage NVMe** | OK, écran identique, ~2,3 s |
| même, `-S` + `snapshot-load` dans un QEMU neuf | OK | OK |
| WinPE 6 Gio, 4 vCPU, config fvctl (os autre que Windows), restore VM arrêtée | non testé | OK |
| matériel changé (vCPU), restore par défaut | disque restauré sans mémoire | refus, rien modifié |
| même, `--disk-only` | n/a | disque seul + avertissement |
| `--disk-only` VM en marche | n/a | refus (VM arrêtée requise) |
| échec simulé du chargement (tests) | disque restauré, avertissement | retour arrière complet |
| avec/sans TPM, sans outils | sans effet sur le plantage (NVMe) | |

Windows Setup avec virtio-gpu `xres=3840,yres=2400` n'a pas pu être amené à l'écran de
configuration dans nos essais (bootmgr reste figé au logo, vCPU à 100 %, sans lecture disque, même
en 2 vCPU/4 Gio) alors qu'avec `ramfb` il démarre en moins d'une minute : le test avec virtio-gpu
sous Windows en marche n'a donc pas pu être fait. Sans lien établi avec les instantanés.


## Écran noir après un retour à chaud sur un vrai Windows (QEMU 11.1.4, HVF)

### Symptômes
Après `snapshot restore` (mémoire rechargée) : l'agent répond, mais le screendump/VNC est tout noir,
`fvctl agent … resolution` répond « appliquée » sans que la taille du screendump change, et le
premier appui sur le bouton ACPI (`fvctl stop`) est sans effet.

### Cause : écran éteint par Windows (veille de l'écran), pas un défaut de QEMU
Après quelques minutes sans entrée clavier/souris, Windows éteint l'écran (délai du plan
d'alimentation). Le pilote viogpudo désactive alors la sortie : image noire. Reproduit **sans
aucun instantané** sur la VM `win11-test` en marche (idle ≈ 5 à 7 min : `screendump` à zéro,
`resolution` « appliquée » mais taille inchangée, `system_powerdown` ne fait que rallumer l'écran
— le second appui arrête Windows). Un instantané pris dans cet état restitue exactement le même
écran noir ; un instantané pris écran allumé revient avec l'image (identique octet pour octet) et
la résolution se change normalement.
Éliminé par essais : état virtio-gpu migré (les pixels des ressources et les scanouts sont dans
le vmstate), console VNC (client connecté avant/pendant le `-S`, avec `SetDesktopSize`), ordre
`snapshot-load`/`cont`, retour immédiat ou après 7 min, instantané après un retour, écran animé
(Gestionnaire des tâches), 3024×1794 → 2560×1600, interruptions (virtio-série et ACPI marchent).
Le geste qui rallume l'écran : n'importe quelle entrée (souris `abs` ou touche Maj) ; la
résolution demandée entre-temps est alors appliquée.

### Correctif
`live_load` (fv-backend/src/snapshot.rs) envoie, juste après `cont`, un appui-relâchement de la
touche Maj par QMP `input-send-event` (`wake_display`, au mieux : une erreur est ignorée). Sans effet
visible si l'écran était allumé. Vérifié : instantané `tB` pris écran noir → restauration →
écran revenu, résolution modifiable, ACPI normal.
Limite : l'écran peut se rééteindre quelques minutes plus tard comme dans une VM en marche
(réglage Windows « Éteindre l'écran : jamais » ou `powercfg /change monitor-timeout-ac 0`, à
proposer plus tard dans l'agent) ; l'app devrait aussi transmettre une entrée à la reconnexion.
