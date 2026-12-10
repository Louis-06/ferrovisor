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
