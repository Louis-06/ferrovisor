# Phase 13 : Secure Boot sous le moteur natif

## 1. Constat

Secure Boot marchait déjà sous le moteur natif (`fv-vmm`) : `Manager::set_secure_boot`
(`crates/fv-core/src/secureboot.rs`) ne dépend pas du moteur. Il bascule la VM sur le firmware Ferrovisor et
réécrit `efi-vars.fd` (clés PK, KEK, db enrôlées), que le natif passe au firmware en `--vars`. Le natif démarre
déjà le firmware de production `~/.ferrovisor/firmware/ferrovisor-aarch64-code.fd`, le même que QEMU
(Secure Boot compilé : `manifest.json` `secure_boot: true`).

Ce qui restait, c'étaient des garde-fous (phase 11) qui envoyaient Secure Boot vers QEMU :

- `native_blockers_with` bloquait `--secure-boot on` ;
- `create` ne préparait pas l'enrôlement pour le natif (`auto` donnait « sans Secure Boot », `on` donnait QEMU) ;
- l'avertissement de `convert-backend` disait « il sera effectif sous QEMU » ;
- commentaires de l'app (« actif sous QEMU », « le moteur natif démarre sans clés »).

## 2. Changements

| Fichier | Changement |
|---|---|
| `crates/fv-core/src/lib.rs` | `native_blockers_with` ne bloque plus `SecureBootChoice::On` (doc mise à jour). `create` appelle `prepare_new_vm_secure_boot` pour les deux moteurs : `auto` = enrôlé si le firmware Ferrovisor est construit, `on` l'exige (erreur sinon, aucun bundle créé), `off` = sans. `efi-vars.fd` enrôlé est écrit **avant** `Backend::prepare`, qui ne copie le modèle de variables du firmware que si le fichier n'existe pas : l'enrôlement n'est jamais écrasé (vérifié par test). |
| `crates/fv-core/src/lib.rs` (`start_with`) | Garde 3D : refus explicite au démarrage, quel que soit le moteur, d'une VM qui combine `display.gpu = virgl` et Secure Boot (configuration modifiée à la main). La création ne peut pas produire cette combinaison (GPU virtio par défaut), et `set_secure_boot` / `set_display_gpu` refusaient déjà dans les deux sens. |
| `crates/fv-backend/src/native.rs` | `wants_production_firmware` : une VM avec Secure Boot prend toujours le firmware de production (jamais le firmware « shell » de test, qui ne vérifierait pas les clés), même sans disque ni ISO. |
| `crates/fv-core/src/convert.rs` | Avertissement faux retiré. La conversion ne touche ni `config.firmware` ni `efi-vars.fd` : Secure Boot se conserve dans les deux sens. |
| `app/Sources/FerrovisorKit/EngineSummary.swift` | Commentaire corrigé ; la logique ne forçait déjà pas « inactif » au natif (état réel des variables, sinon la configuration). |
| `app/Sources/Ferrovisor/NewVMSheet.swift` | Commentaire de `secureBoot: true` (« si possible », sous les deux moteurs). La case « Démarrage sécurisé » de `DetailView` ne mentionnait pas QEMU : rien à changer. |
| `docs/phase-11.md` | Tableau et politique de choix mis à jour. |

## 3. Tests ajoutés ou adaptés

Rust (`fv-core`, `fv-backend`) :

- `secureboot::nouvelle_vm_native_on_et_auto_enrolent_les_cles` : création native `on` et `auto` -> `firmware.secure_boot`, rapport `effective`, PK Ferrovisor, 2 KEK, variables toujours enrôlées après `prepare`, disque brut créé.
- `secureboot::nouvelle_vm_native_off_sans_secure_boot_et_on_exige_le_firmware` : `off` sans clés ; sans firmware, `auto` retombe sur « sans » et `on` est refusé sans bundle.
- `secureboot::demarrage_refuse_3d_avec_secure_boot_meme_natif` : 3D et Secure Boot s'excluent (réglage, activation, démarrage).
- `convert::secure_boot_se_conserve_dans_les_deux_sens` : natif et QEMU, firmware, configuration et `efi-vars.fd` inchangés, plus d'avertissement.
- `native::secure_boot_demande_le_firmware_de_production`.
- Adaptés : `moteur_des_nouvelles_vm_natif_par_defaut_avec_disque_brut` (`auto` donne natif + Secure Boot, avec l'environnement de test, sans lire le disque du Mac), `moteur_option_que_seul_qemu_gere` (`on` donne natif sans note, `plan_backend` natif explicite accepté ; le refus explicite est testé avec l'ISO sans pile CD-ROM).

Swift : `EngineSummaryTests.moteurNatifSecureBootActif`.

## 4. Tests réels (`FV_HOME=~/Library/Caches/Ferrovisor/fvh`)

| Test | Résultat |
|---|---|
| a) `win11-native` : `secure-boot off`, démarrage, `Confirm-SecureBootUEFI` | agent en 8 s, **False** ; arrêt propre 8 s |
| a) `secure-boot on`, démarrage | agent en 16 s, **True** ; arrêt propre |
| b) `convert-backend --to qemu --yes` (Secure Boot actif) | 33 s (disque 42,1 Gio) ; démarrage QEMU, agent en 15 s, **True**, `Secure Boot : actif` |
| b) `convert-backend --revert --yes` | immédiat ; démarrage natif, agent en 14 s, **True** |
| c) `create sb-install --iso ... --unattended` (défaut) | natif + `Firmware : Ferrovisor ; Secure Boot : actif` d'emblée (PK Ferrovisor, KEK Ferrovisor + Microsoft 2011/2023, db Microsoft, 26 dbx) |
| c) `start sb-install` jusqu'au bureau | installation terminée en 5 min 58 s, VM redémarrée sans ISO, agent connecté à **6 min 3 s** (375 s mesurées autour de `fvctl start`) ; `Confirm-SecureBootUEFI` = **True** ; arrêt 3 s ; VM supprimée |

À titre de comparaison, la phase 12 (sans Secure Boot) donnait 364 s : Secure Boot ne coûte rien de mesurable à l'installation.

## 5. Points d'attention

- La ligne « Le firmware devient celui de Ferrovisor » du plan de conversion est affichée même pour une VM qui est déjà sur ce firmware (texte statique, sans conséquence).
- `fvctl firmware <vm> secure-boot status` affiche le moteur comme pour QEMU (`print_secure_boot_report` ne reçoit pas le moteur) ; sans effet sur l'état réel.
