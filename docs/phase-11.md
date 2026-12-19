# Phase 11 : moteur natif par défaut, conversion de moteur, menu Cohérence

## 1. Moteur par défaut des nouvelles VM

`BackendKind` a volontairement deux défauts :

- `Default` reste `Qemu` : une `config.json` sans champ `backend` (VM créée avant la phase 9) reste sur QEMU, y compris après mise à jour de la configuration. Des tests de non-régression le vérifient (`fv-config`, `fv-backend::auto`).
- `BackendKind::NEW_VM_DEFAULT = Native` n'est appliqué qu'à la création (`fvctl create` et le bouton « + » de l'app).

Une VM existante ne change jamais de moteur toute seule.

### Ce que le natif ne gère pas (inventaire vérifié dans le code)

| Option | Natif | Raison |
|---|---|---|
| Secure Boot `on` | oui (depuis la phase 13) | l'enrôlement écrit `efi-vars.fd`, indépendant du moteur : voir `docs/phase-13.md` (à la phase 11 : non, pas d'enrôlement de clés sous le natif) |
| USB (règles, redirection) | non | pas de xhci |
| Invité Linux | non | pas d'agent ni de GPU |
| Fenêtre QEMU, snapshots qcow2 internes | non | propres à QEMU |

### Politique de choix

- Sans `--backend` et avec une option réservée à QEMU (à la phase 11 : `--secure-boot on` ; ni lui depuis la phase 13, ni l'ISO d'installation depuis la phase 12 : il ne reste que l'ISO avec un firmware sans pile CD-ROM) : QEMU est choisi automatiquement, avec une note (stderr, `backend_note` en JSON).
- `--backend native` explicite avec une telle option : refus (`CoreError::BackendChoice`), le message liste les raisons.
- `--backend qemu` reste toujours possible. L'assistant de l'app a un sélecteur de moteur et une ligne qui explique le choix.
- `--secure-boot auto` n'est pas un blocage ; depuis la phase 13, sous le natif comme sous QEMU, il active Secure Boot quand le firmware Ferrovisor est construit.

### Format de disque

Natif : `disk.raw` (sparse, créé à la création), NVMe. QEMU : `disk.qcow2`, NVMe aussi (sinon INACCESSIBLE_BOOT_DEVICE). Un test vérifie le NVMe des deux côtés (`build_qemu_args` / `build_vmm_args`).

## 2. Conversion : `fvctl convert-backend <vm> --to native` (refaite en 17e)

> Mise à jour 17e : la conversion se fait **en Rust** (`fv-image`), sans `qemu-img`, et **dans un seul sens** (QEMU vers
> natif). `--to qemu` est refusé (QEMU sera retiré) ; `--revert` annule une conversion récente. Détails dans
> `docs/plan-retrait-qemu.md`, section « 17e fait ». L'historique de la phase 11 (conversion dans les deux sens par
> `qemu-img`) reste dans l'essai du §3.

Options : `--dry-run`, `--yes`, `--revert`, `--discard-backup`, `--no-verify` (la comparaison complète est la règle),
`--drop-snapshots`, `--keep-snapshot ID_OU_NOM` (répétable), `--gpu virtio`.

### Choix techniques

- Conversion du disque par `fv-image::qcow2` (`info`, `convert_to_raw_with` avec progression et annulation, `verify_raw`) :
  lecture seule du qcow2, écriture dans un fichier partiel, relecture de comparaison (≈ 45 s pour 64 Gio dont 40 alloués, vérification
  comprise, sur le M5). Ctrl-C annule sans rien modifier.
- Clones APFS (`clonefile`) pour la sauvegarde de config, variables UEFI et TPM ; l'ancien disque est déplacé par rename (aucune copie).
- Le firmware passe à celui de Ferrovisor (`firmware.ferrovisor = true`).

### Ordre atomique

1. Écriture de `disk.raw.partial` (et, pour chaque instantané gardé, de `snapshots/<étiquette>.disk.raw`), vérification par
   relecture, fsync.
2. Dossier `conversion-backup/` : `config.json`, `efi-vars.fd`, `tpm/`, `snapshots/` (fiches d'instantanés d'avant),
   `snapshots-current`, `meta.json` (état converting puis complete).
3. Rename du `.partial` vers le disque final.
4. Fiches d'instantanés : les gardées deviennent des instantanés à froid natifs, les autres sont déplacées dans la sauvegarde.
5. Sauvegarde atomique de `config.json` (bascule du moteur).
6. Déplacement de l'ancien disque dans la sauvegarde.

En cas d'erreur à n'importe quelle étape : retour arrière complet (`revert_inner`), aucune perte.

- `--revert` : remet disque, config, variables UEFI, TPM et instantanés d'origine, supprime le disque converti et les disques
  d'instantanés natifs créés. Tout ce qui a été fait dans Windows depuis la conversion est perdu.
- `--discard-backup` : valide la conversion, supprime l'ancien disque **et avec lui les instantanés abandonnés**.
- Une sauvegarde existante bloque une nouvelle conversion.

### Instantanés internes qcow2 (décision D2)

Un disque brut n'a pas d'instantanés internes. Sans option, la conversion **refuse** et explique les choix :

- `--drop-snapshots` : abandon contrôlé de tous, avec avertissement qui les liste ; le qcow2 d'origine reste dans la sauvegarde.
- `--keep-snapshot X` : le disque de X devient un instantané à froid natif (`snapshots/<étiquette>.disk.raw`, UEFI, TPM et
  configuration de l'instantané réutilisés, `meta.json` avec `converted_from`) ; l'état mémoire d'un instantané à chaud est perdu.
  Les instantanés non gardés exigent **en plus** `--drop-snapshots` (choix le plus sûr : on n'abandonne jamais par omission).
  Chaque instantané gardé occupe un disque complet (pas de partage de place dans cette version).

### Blocages

VM en cours d'exécution ; moteur cible autre que natif ; déjà natif ; sauvegarde déjà présente ; instantanés internes sans choix ;
disque source absent, illisible ou non pris en charge (fichier de base, chiffrement, zstd, L2 étendus…) ; disque cible existant
(jamais écrasé) ; dossier inconnu dans `snapshots/` ; prérequis manquants (fv-vmm, firmware, swtpm, relais, pile 3D) ; espace
disque insuffisant (disque + un disque par instantané gardé).

Avertissements : frontend fenêtre QEMU, média d'outils (non branché sous le natif, les pilotes installés servent toujours),
ISO d'installation, qcow2 « non fermé proprement », instantanés abandonnés ou gardés, affichage 3D.

Affichage `virgl` : conservé (3D Windows expérimentale, D1) tant que la pile 3D est présente ; sinon la conversion est refusée avec
l'indication `--gpu virtio` (affichage 2D).

### Réserves

- TPM : TIS (QEMU) contre CRB (natif), même swtpm et même état. Une clé BitLocker scellée aux PCR peut demander la clé de récupération.
- Windows redétecte brièvement du matériel au premier démarrage.
- Le clone d'une VM n'emporte pas `conversion-backup/`.

## 3. Test réel (headless, `FV_HOME=~/Library/Caches/Ferrovisor/fvh`)

VM jetable `conv-test`, disque cloné de `disk-fresh.raw` (converti en qcow2 pour le départ QEMU).

| Étape | Résultat |
|---|---|
| Démarrage QEMU | bureau Windows (capture VNC), agent connecté, arrêt propre en 4 s |
| `convert-backend --to native` | 25 s, `disk.raw` 37,7 Gio, sauvegarde créée |
| Démarrage natif | bureau (1920x1200), agent connecté |
| `share set` + redémarrage natif | « Redirection SMB dans fv-vmm : oui », Z: monté (texte corrigé) |
| `--discard-backup` puis `--to qemu` | 36 s, `firmware.ferrovisor` activé |
| Démarrage QEMU converti | bureau, agent connecté, « Redirection SMB dans QEMU », Z: monté, arrêt propre |
| `--revert` | retour natif, disque/config/vars/TPM d'avant |
| `delete conv-test` | supprimée, aucun processus restant |

Un arrêt forcé du natif (interruption pendant la session) n'a pas abîmé le disque : le redémarrage a fonctionné.

## 4. Affichage du moteur

`fvctl list` (colonne MOTEUR), `fvctl status`, fiche VM de l'app (ligne moteur, conversion). Le texte de `fvctl share status` dit désormais fv-vmm ou QEMU selon le moteur.

## 5. Bug : menu Présentation › Cohérence sans effet

Cause (déduite du code) : `PresentationCommands` ne connaissait la VM de la fenêtre Écran que par `@FocusedValue(\.vmName)`. Après Ctrl+Option, `DisplayNSView.flagsChanged` appelle `makeFirstResponder(nil)` : plus aucune vue n'a le focus, la valeur devient nil. La cible retombait sur `model.selection`, l'entrée était désactivée (`.disabled(reason != nil)`), et l'erreur éventuelle s'affichait dans une `.alert` de la fenêtre principale seulement, invisible. ^⌘C marchait car le clavier était capturé (valeur présente).

Correctif :

- `DisplayKeyTracker` (FerrovisorKit) : suit la fenêtre Écran qui est key, indépendamment du focus.
- `MenuTarget.resolve` : focus, sinon fenêtre Écran key, sinon Cohérence active, sinon sélection.
- Entrée de menu jamais désactivée ; le clic résout la cible, `Coherence.enterFromMenu` affiche une erreur si rien.
- `.alert` sur la fenêtre Écran (`shouldShowError(inDisplay:)`), alerte principale masquée tant qu'une fenêtre Écran est key.
- Les menus Machine et USB utilisent la même cible.
- Tests : `MenuTargetTests`.

## 6. À valider dans l'app (non testé, pas de pilotage d'écran)

- Assistant « + » : sélecteur de moteur et ligne explicative ; l'ISO donne désormais le natif automatiquement (phase 12).
- Fiche VM : bouton de conversion, feuille de progression, boutons Valider / Annuler la conversion avec confirmations.
- Menu Présentation › Cohérence par clic après Ctrl+Option (clavier non capturé), avec la fenêtre Écran ouverte ; ^⌘C inchangé ; actions du menu Machine.
