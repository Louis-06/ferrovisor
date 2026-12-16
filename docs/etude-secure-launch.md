# Étude de faisabilité : System Guard Secure Launch (Windows 11 ARM64) sous Ferrovisor

Date : 2026-12-16. Étude en lecture seule : aucun code du projet n'a été modifié. La VM `win11-native` (Windows 10.0.26300.10251) n'a servi qu'à lire des fichiers ; elle est arrêtée, config et disque inchangés.

Objectif : charger notre pilote 3D signé par notre propre certificat avec Secure Boot actif, via les « custom kernel signers » de Microsoft. Sur ARM64, la documentation exige System Guard Secure Launch (Windows 11 24H2+, mise à jour de juillet 2026) [1].

## Verdict

| Question | Verdict |
|---|---|
| Q1. Hyperviseur de Windows dans notre VM (EL2 imbriqué) | **Faisable.** Prouvé par un programme de test sur le M5 / macOS 27.2. |
| Q2. Interface DRTM attendue par Windows ARM64 | **Hybride, donc incertain.** Le lancement dynamique utilise le DRTM standard d'Arm (DEN0113). Autour, il y a des éléments propriétaires Qualcomm (QHEE, QSEE, blob `QCOMDRTM`, table CSRT), dont le caractère obligatoire n'est pas établi. |
| Global | **Incertain, probablement faisable techniquement mais lourd** (ordre de grandeur 3 à 6 mois-personne, risque élevé de blocage sur des détails que seul un essai peut trancher). Pas d'impasse démontrée. |

Point à ne pas oublier : sur AMD64 la fonction ne demande que Secure Boot [1]. Si le but est seulement de charger notre pilote, la voie ARM64 par Secure Launch est le chemin le plus coûteux (voir « Alternatives »).

## Question 1 : virtualisation imbriquée

### Preuves (programme de test)

Programme : `/private/tmp/claude-501/s/328538923121/scratchpad/sl-study/el2probe.c` (binaire signé ad hoc avec l'entitlement `com.apple.security.hypervisor`, comme `scripts/build-vmm.sh`). Sorties : `run-gic.txt`, `run-gic2.txt`, `run-nogic.txt` dans le même dossier. Les en-têtes lus : `Hypervisor.framework/Headers/{hv_vm_config.h,hv_vcpu_types.h,hv_gic.h,hv_gic_types.h,hv_vcpu.h}`.

Résultats sur Apple M5, macOS 27.2.1 :

- `hv_vm_config_get_el2_supported` renvoie vrai. `hv_vm_config_set_el2_enabled(true)` puis `hv_vm_create` : OK. API disponibles depuis macOS 15.0 ; `hv_vcpu_invalidate_tlb` (EL2) depuis macOS 27.0.
- `hv_gic_create` après création de la VM EL2 : OK. L'en-tête précise que, avec EL2, le GIC de HVF expose les registres de contrôle d'hyperviseur (ICH_*), que `hv_gic_{get,set}_ich_reg` ne fonctionnent qu'avec EL2, et que `hv_vcpu_set_pending_interrupt` ne sert pas à injecter dans un invité imbriqué. Deux PPI supplémentaires existent : maintenance (25) et minuteur physique EL2 (26).
- Un vCPU démarré avec `CPSR=0x3c9` (EL2h) exécute du code EL2 : `mrs CurrentEL` lit `0x8`.
- Registres EL2 lisibles/écrits via `hv_vcpu_get/set_sys_reg` : HCR_EL2, SCTLR_EL2, VTTBR_EL2, VTCR_EL2, VBAR_EL2, CPTR_EL2, MDCR_EL2, VPIDR/VMPIDR_EL2, CNTHCTL_EL2, CNTHP_{CTL,CVAL,TVAL}_EL2, CNTVOFF_EL2, TTBR0/1_EL2, TCR_EL2, MAIR_EL2, ESR/FAR/HPFAR/ELR/SPSR/SP/TPIDR_EL2 (tous lus avec succès).
- Registres GIC d'hyperviseur : `ICH_VTR_EL2 = 0x90580007`, `ICC_SRE_EL2 = 0xf`, accessibles par l'invité sans sortie. Sans GIC de HVF (`nogic`), ces accès sortent vers le VMM (EC=0x18) : le GIC de HVF est donc indispensable.
- Descente EL2 vers EL1 (`HCR_EL2.RW=1`, `eret`) : `CurrentEL` = `0x4`, un `hvc` depuis EL1 est livré au vecteur EL2 de l'invité (`ESR_EL2 = 0x5a000077`). L'acheminement des exceptions imbriquées fonctionne. Non testé : un stage 2 imbriqué réel (VTTBR_EL2 non nul).
- `HCR_EL2.E2H` (VHE) est inscriptible (relu `0x480000000`) et `TTBR1_EL2` est lisible. Mais `ID_AA64MMFR1_EL1.VH` vaut 0 par défaut ; or `hvaa64.exe` contient la chaîne `ID_AA64MMFR1_EL1.VH` (il la teste). `hv_vcpu_set_sys_reg(ID_AA64MMFR1_EL1, …|1<<8)` réussit et l'invité voit VH=1 : correctif disponible.
- Le minuteur CNTHP_EL2 est armé et relu (`CTL=1`). Non testé : la livraison de l'interruption PPI 26.
- Différences de conduit : un **`smc` depuis EL2 sort vers le VMM** (EC=0x17, comme avant), mais un **`hvc` depuis EL2 est traité par l'invité lui-même** (vecteur EL2 courant). Un invité EL2 ne peut donc plus faire de PSCI par HVC.
- Un seul accès système sort vers le VMM avec le GIC actif : la lecture de `CNTHCTL_EL2` (EC=0x18, op0=3 op1=4 CRn=14 CRm=1 op2=0). Il faut l'émuler avec `hv_vcpu_get/set_sys_reg(HV_SYS_REG_CNTHCTL_EL2)`.
- `ID_AA64PFR0_EL1 = 0x1101000011110011` : EL2 AArch64, pas d'EL3 (donc les `smc` sont forcément pour nous), GICv3 par registres système. `ID_AA64MMFR2.NV = 2` est annoncé.

### Ce qu'il faut changer dans fv-vmm (lecture du code)

Fichiers lus : `crates/fv-vmm/src/{hvf.rs,vm.rs,psci.rs,acpi.rs,fdt.rs,esr.rs}`.

1. `hvf.rs::Vm::create` utilise `hv_vm_config_create` + `set_ipa_size` seulement : ajouter `hv_vm_config_set_el2_enabled(true)` (option par VM, macOS ≥ 15 et M3+ ; M1 sans EL2). Le GIC doit rester créé après la VM et avant les vCPU (déjà le cas).
2. `vm.rs` (~l. 1092) : `RESET_CPSR` met les vCPU en EL1 ; passer à `0x3c9` (EL2h) et initialiser `SCTLR_EL2` (au lieu de `SCTLR_EL1`) pour un démarrage EL2. Le firmware EDK2 maison doit s'accommoder d'un démarrage en EL2 (à vérifier : ArmVirt le supporte en principe).
3. PSCI : `vm.rs` traite déjà HVC et SMC avec le même dispatcher, mais avec EL2 seul le SMC arrive. Côté tables : `acpi.rs` (FADT `ARM_BOOT_ARCH = 0b11`, « conduit HVC ») doit devenir `0b01` (PSCI conforme, conduit SMC), et `fdt.rs` (`method = "hvc"`) devenir `"smc"`. À noter : le code de Windows impose exactement ce réglage (voir Q2, `BlQheeIssueSmc`).
4. Traps `EC_SYSREG` (`vm.rs` ~l. 1255) : émuler `CNTHCTL_EL2` ; vérifier les autres accès EL2 qui sortent avec d'autres configurations (PMU : le comportement dépend de `PMUVer` quand EL2 est actif).
5. Minuteurs : router PPI 26 (CNTHP) et PPI 25 (maintenance GIC) ; les déclarer dans l'ACPI (GTDT : GSIV du minuteur EL2 ; MADT : `PerformanceInterruptGSIV`/maintenance GSIV 25 pour les GICC).
6. ID registres : forcer `ID_AA64MMFR1_EL1.VH = 1` par vCPU (et revérifier les champs que `hvaa64.exe` teste : `ID_AA64MMFR1_EL1.*`, `ID_AA64DFR0_EL1.PMUVer`, `ICH_VTR_EL2.PREbits/PRIbits`, option `GicV3V4`).
7. Snapshots (`vmsnap.rs`, `hvf.rs::save_state`) : ajouter la liste des registres EL2 et l'état ICH ; `hv_gic_state` couvre déjà le GIC.
8. Le chemin PSCI actuel est un émulateur de firmware EL3 : il faudra le généraliser en dispatcher SMCCC (voir Q2).

Estimation : 2 à 4 semaines pour obtenir « EDK2 + Windows qui démarre avec hvaa64 actif » (le plus gros risque est la compatibilité fine de HVF avec Hyper-V : stage 2 imbriqué, TLB, interruptions virtuelles).

## Question 2 : interface DRTM utilisée par Windows ARM64

### Méthode

Fichiers extraits de `win11-native` par `fvctl agent … exec` (PowerShell, lecture par blocs de 150 Ko, octets exacts vérifiés par taille), puis analysés sur le Mac avec `llvm-objdump`, `strings` et des scripts Python : `/private/tmp/claude-501/s/328538923121/scratchpad/sl-study/win/` (`tcblaunch.exe`, `winload.efi`, `securekernel.exe`, `hvaa64.exe`, `hvloader.dll`, `mssecflt.sys`, `DrtmAuthArm.wim`, désassemblages `*.dis`). Il n'existe pas de `hvloader.efi` ni de `mssecflt`-SecureLaunch spécifique : le chargeur d'hyperviseur est `hvloader.dll` (l'hyperviseur : `hvaa64.exe`).

### Identifiants SMCCC DRTM d'Arm (référence)

D'après TF-A `include/services/drtm_svc.h` [3] : VERSION `0xC4000110`, FEATURES `0xC4000111`, UNPROTECT_MEM `0xC4000113`, DYNAMIC_LAUNCH `0xC4000114`, CLOSE_LOCALITY `0xC4000115`, GET_ERROR `0xC4000116`, SET_ERROR `0xC4000117`, SET_TCB_HASH `0xC4000118`, LOCK_TCB_HASH `0xC4000119` ; version 1.0 (`0x00010000`). La spécification est Arm DEN0113 v1.0 [2]. Je n'ai trouvé aucune table ACPI « DRTM » dans cette spécification : la découverte se fait par SMC (DRTM_VERSION/FEATURES). Le DLME reçoit ses données (tables ACPI, journal TPM, hachages TCB, régions protégées) dans une structure `dlme_data_header` [4].

### Preuves : le DRTM standard d'Arm est bien utilisé

- `winload.efi` : le texte UTF-16 `Arm DRTM Launch` (VA `0x1802cfb50`) est écrit dans le journal de démarrage juste avant `smc` avec `x0 = 0xC4000114` (DYNAMIC_LAUNCH) et `x1` = adresse physique de la structure de lancement :

  ```
  1801ca4a0: adrp x8,0x1802cf000 ; add x0,x8,#0xb50   ; "Arm DRTM Launch"
  1801ca4a8: bl McGenEventWriteBoot
  1801ca4b0: ldr x1,[sp,#0x38]                        ; adresse de la structure
  1801ca4d4: ldr x0,0x1801ca528                       ; = 0xC4000114
  1801ca4d8: bl  <enveloppe SMC>
  ```
  Autres constantes dans `winload.efi` : `0xC4000110/111/113/115/116` (table de fonctionnalités à `0x1801ca868`, enveloppe FEATURES à `0x1801c9cf8` = `0xC4000111`). Chaînes : `DrtmAuth`, `system32\DrtmAuthArm.wim`, `system32\config\VsmDrtmEncLkeyPkg`, `StartupLocality`.
- `tcblaunch.exe` : `0xC4000117` (SET_ERROR) à `0x430d88`, dans `BlDrtmSetError` (`0x4169c8`) ; `BlDrtmFatalError` = SET_ERROR puis `BlFwReboot` ; `0xC4000113` (UNPROTECT_MEM) à `0x430e68` ; en tête de fichier (offset `0x1054`) un petit stub : `mov w0,#0x117 ; movk w0,#0xc400,lsl#16 ; smc #0`, puis PSCI `0x84000009` (SYSTEM_RESET) et `0x84000008` (SYSTEM_OFF). Exports : `BlDrtmFatalError`, `BlDrtmSetError`, `BlTcbIsDrtmCapable`, `BlSiDrtmEnvironmentUnsafe`, `OslGetDrtmSvn`, `TpmApiDrtmGetSigningKeys`, `TpmApiDrtmGetFlightSigningKeys`.
- `hvaa64.exe` : table de `0xC4000110` à `0xC4000118` (et suivants) à l'offset fichier `0x4d918`, avec les chaînes `Blocking SMC due to handling policy (Blocked By EL2)`, `SMC issued by EL1`, `HvSmcDataPathState…` : l'hyperviseur de Windows filtre/relaie les SMC (VTL0/VTL1), dont les appels DRTM.
- `DrtmAuthArm.wim` (8 383 octets, présent dans le System32 de l'image) contient le label de politique TPM `DRTM1`, utilisé aussi dans `tcblaunch.exe` (`TpmApiSealPolicyAuthorized20`, SHA-256 de `DRTM1`) : le DRTM Windows scelle des secrets sur la politique des PCR de lancement.

### Preuves : des éléments propriétaires Qualcomm sont présents

- `tcblaunch.exe` exporte `BlArchQcSlSupported` (« Qualcomm Secure Launch supported », `0x415510`), `BlQheeIssueSmc`, `BlQheeCleanParametersBefore/AfterSmc` (QHEE = Qualcomm Hypervisor Execution Environment).
- `BlArchQcSlSupported` cherche dans la table ACPI **CSRT** (signature à `0x414ea0`) un descripteur de ressource de type 4, sous-type 1, puis émet un appel QHEE (commande 1).
- `BlQheeIssueSmc` (`0x40db40`) :
  - exige dans la **FADT** `ARM_BOOT_ARCH` (u16 à l'offset 0x81) : bit 0 (PSCI conforme) à 1 **et** bit 1 (conduit HVC) à 0, sinon `STATUS_NOT_SUPPORTED` ;
  - construit en mémoire une structure de 4 Ko (en-tête u16=1, taille 0x10, numéro de commande 1 à 5) ;
  - appelle `smc #0` avec `x0 = 0xC3000001` (littéral à `0x40dc50`) : appel rapide, SMC64, propriétaire « OEM » (3). Ce n'est pas du DRTM Arm.
  - `BlArchReserveDmaRegion` (`0x415170`) l'utilise avec la commande 3 pour réserver une région DMA.
- `tcblaunch.exe` contient la chaîne `qcom.tz.mssecapp` (`0x4ca290`, fonction à `0x482db8`) : recherche d'une application TrustZone par SMC `x0 = 0x72000103` (littéral à `0x482f18`), puis envoi de commande par `x0 = 0x70000001` (littéral `0x482fe8`). Ces valeurs correspondent à ma lecture des identifiants QSEECOM de Linux (`APP_LOOKUP`, `APP_SEND`), à vérifier dans la source du noyau Linux (non relue ici).
- `tcblaunch.exe` compare un en-tête de 8 octets `QCOMDRTM` (`0x42cb50`, dans la routine d'analyse des paramètres de lancement, `0x42ca74`) : le bloc de données transmis par le firmware au chargeur TCB est au format Qualcomm.
- `winload.efi` et `hvloader.dll` contiennent aussi des identifiants OEM `QCOM`/`QCOMEDK2` (tables ACPI de plateformes Qualcomm), sans valeur de preuve sur l'exigence.

### Conclusion Q2

**Interface hybride.** Le lancement dynamique lui-même (DYNAMIC_LAUNCH, UNPROTECT_MEM, GET/SET_ERROR, FEATURES) est le DRTM d'Arm, avec un chemin « Arm DRTM Launch » dans `winload.efi`, ce qui laisse espérer une voie indépendante de Qualcomm. Mais `tcblaunch.exe` s'appuie aussi sur des services Qualcomm (CSRT, SMC OEM `0xC3000001`, application TrustZone `mssecapp`, blob `QCOMDRTM`). Je n'ai pas pu établir, sans exécuter le chemin, lesquels sont fatals si absents : `BlTcbIsDrtmCapable` appelle `BlArchQcSlSupported` mais n'utilise pas son résultat dans la fonction (retour fondé sur `BlFwGetSystemTable(12)`, entrée non identifiée). **Statut : indéterminé quant au caractère obligatoire des éléments Qualcomm.**

### `Win32_DeviceGuard` dans la VM `win11-native` (lecture seule)

```
AvailableSecurityProperties : {2, 5, 7}   (Secure Boot, NX, MBEC/GMET)
SecurityServicesConfigured / Running : {0}
SecurityFeaturesEnabled : {0}   RequiredSecurityProperties : {0}
VirtualizationBasedSecurityStatus : 0   CodeIntegrityPolicyEnforcementStatus : 2
```

La propriété 1 (support de l'hyperviseur) et la 3 (protection DMA) sont absentes, ce qui est cohérent avec un démarrage en EL1 sans EL2. `Get-Tpm` échoue dans cette VM (HRESULT 0x80284001, non investigué).

## Pièces à construire (si l'on poursuit) et effort grossier

| Pièce | Contenu | Effort |
|---|---|---|
| 1. EL2 imbriqué dans fv-vmm | Voir Q1 : config EL2, CPSR/SCTLR EL2, SMC comme conduit, émulation CNTHCTL_EL2, PPI 25/26, VH=1, snapshots, option par VM | 2 à 4 semaines |
| 2. Dispatcher SMCCC/DRTM | `SMCCC_VERSION`, `ARCH_FEATURES`, DRTM `0x110` à `0x119`, codes d'erreur d'Arm, état « lancement effectué » | 2 à 3 semaines |
| 3. DYNAMIC_LAUNCH | Lire la structure de paramètres, mesurer le DLME dans le TPM, arrêter les autres vCPU, réinitialiser l'état CPU et lancer le DLME (Windows : `tcblaunch.exe`) en EL2/EL1, remplir `dlme_data_header` (journal, tables ACPI, régions protégées) ; déclaration de protection DMA (aucun IOMMU n'est émulé : à simuler) | 4 à 8 semaines |
| 4. TPM et localités | Localités 3/4 et PCR 17-22 : le modèle CRB et `swtpm` doivent exposer la localité de lancement dynamique. `swtpm` propose des commandes de contrôle de séquence de hachage (type `_TPM_Hash_Start`) : à vérifier dans la version utilisée. Journal d'événements au format TCG DRTM | 2 à 4 semaines |
| 5. Émulation Qualcomm (si obligatoire) | Table CSRT (type 4, sous-type 1), SMC OEM `0xC3000001` (commandes 1 à 5, format de structure à rétro-concevoir), TrustZone `mssecapp` (lookup/send), blob `QCOMDRTM` | 3 à 8 semaines, incertain (rétro-ingénierie sans symboles) |
| 6. Côté Windows | Activation de VBS/HVCI/System Guard (politique, BCD, registre), installation propre avec politique CI signée par notre KEK, débogage d'un démarrage où l'hyperviseur et le noyau sécurisé sont en boîte noire | 3 à 6 semaines, ouvert |

Total ordre de grandeur : 4 à 8 mois-personne si tout est nécessaire.

## Risques

1. **Exigences cachées de Secure Launch** : la liste de contrôles de Windows (CSRT, QHEE, TPM DRTM, mesures) n'est pas documentée ; un seul refus bloque la fonction. Seul un essai sur un invité EL2 le dira.
2. **Fidélité de HVF pour Hyper-V** : stage 2 imbriqué, invalidations TLB, interruptions virtuelles via ICH_*, minuteurs EL2, ID registres. Rien n'indique un blocage, mais seul le test de `hvaa64.exe` réel conclura.
3. **Attestation** : Windows scelle des secrets sur la politique `DRTM1` et des clés de signature Microsoft (`TpmApiDrtmGetSigningKeys`, `DrtmAuthArm.wim`). Un DRTM émulé (sans racine matérielle) peut être accepté par Windows mais n'a aucune valeur de sécurité réelle : il s'agit ici de satisfaire une condition logicielle.
4. **Dépendance à la version** : binaires de la build 26300 ; la mise à jour de juillet 2026 peut changer des conditions.
5. **Récupération** : une politique CI signée mal déployée empêche Windows de démarrer [1] ; travailler sur des clones de VM.
6. **Licence/éthique** : émuler le DRTM de Qualcomm revient à imiter un composant propriétaire à partir de binaires Microsoft ; vérifier que cela reste de l'interopérabilité à usage personnel.

## Alternatives à considérer

- Signature par le programme WHCP / attestation Microsoft (pas d'exigence de Secure Launch).
- Mode test de Windows (`--testsigning`), incompatible avec Secure Boot actif.
- Image x64 : custom kernel signers n'y demande que Secure Boot [1] (mais ce n'est pas notre architecture invitée).

## Sources

1. Microsoft Learn, Custom kernel signers : https://learn.microsoft.com/en-us/windows/security/application-security/application-control/app-control-for-business/design/custom-kernel-signers
2. Arm DEN0113, DRTM Architecture 1.0 : https://documentation-service.arm.com/static/647731f816f0f201aa6b7607
3. TF-A, `include/services/drtm_svc.h` : https://raw.githubusercontent.com/ARM-software/arm-trusted-firmware/master/include/services/drtm_svc.h
4. TF-A, `services/std_svc/drtm/drtm_main.h` : https://raw.githubusercontent.com/ARM-software/arm-trusted-firmware/master/services/std_svc/drtm/drtm_main.h
5. TF-A, DRTM Proof of Concept : https://trustedfirmware-a.readthedocs.io/en/v2.14.0/design_documents/drtm_poc.html
6. Trusted Firmware, DRTM Implementation : https://www.trustedfirmware.org/docs/DRTM_Implementation.pdf
7. En-têtes locaux : `/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/System/Library/Frameworks/Hypervisor.framework/Headers/`
8. Binaires Windows analysés (build 26300.10251) : voir le dossier `win/` ci-dessus.
