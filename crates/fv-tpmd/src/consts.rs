//! Constantes du protocole de contrôle de swtpm (`tpm_ioctl.h`, BSD-3-Clause) et codes de retour
//! de libtpms (`tpm_error.h`). Les valeurs sont celles de swtpm 0.10 : un client écrit pour swtpm
//! (fv-vmm, `swtpm_ioctl`) parle donc à ce démon sans changement.

// Codes de retour du TPM (champ `tpm_result` des réponses, entiers en gros-boutiste).
pub const TPM_SUCCESS: u32 = 0;
pub const TPM_BAD_PARAMETER: u32 = 3;
pub const TPM_FAIL: u32 = 9;
pub const TPM_BAD_ORDINAL: u32 = 10;
pub const TPM_KEYNOTFOUND: u32 = 13;
pub const TPM_SIZE: u32 = 23;
pub const TPM_IOERROR: u32 = 31;
pub const TPM_BAD_DATASIZE: u32 = 43;
pub const TPM_BAD_VERSION: u32 = 46;
pub const TPM_BAD_LOCALITY: u32 = 61;
/// « Pas d'état enregistré » : premier démarrage (non fatal).
pub const TPM_RETRY: u32 = 0x800;

// Réponses TPM 2.0 construites ici.
pub const TPM_RC_INITIALIZE: u32 = 0x100;
pub const TPM_RC_FAILURE: u32 = 0x101;
pub const TPM2_ST_NO_SESSION: u16 = 0x8001;
pub const TPM2_CC_SHUTDOWN: u32 = 0x145;
pub const TPM2_CC_STARTUP: u32 = 0x144;
pub const TPM2_SU_CLEAR: u16 = 0;
pub const TPM2_SU_STATE: u16 = 1;
/// Valeur de « pas de commande » (swtpm : `TPM_ORDINAL_NONE`).
pub const ORDINAL_NONE: u32 = 0;

// Commandes du canal de contrôle (u32 en gros-boutiste).
pub const CMD_GET_CAPABILITY: u32 = 1;
pub const CMD_INIT: u32 = 2;
pub const CMD_SHUTDOWN: u32 = 3;
pub const CMD_GET_TPMESTABLISHED: u32 = 4;
pub const CMD_SET_LOCALITY: u32 = 5;
pub const CMD_HASH_START: u32 = 6;
pub const CMD_HASH_DATA: u32 = 7;
pub const CMD_HASH_END: u32 = 8;
pub const CMD_CANCEL_TPM_CMD: u32 = 9;
pub const CMD_STORE_VOLATILE: u32 = 10;
pub const CMD_RESET_TPMESTABLISHED: u32 = 11;
pub const CMD_GET_STATEBLOB: u32 = 12;
pub const CMD_SET_STATEBLOB: u32 = 13;
pub const CMD_STOP: u32 = 14;
pub const CMD_GET_CONFIG: u32 = 15;
pub const CMD_SET_DATAFD: u32 = 16;
pub const CMD_SET_BUFFERSIZE: u32 = 17;
pub const CMD_GET_INFO: u32 = 18;
pub const CMD_LOCK_STORAGE: u32 = 19;

// Capacités annoncées par CMD_GET_CAPABILITY (`PTM_CAP_*`). Ni le hachage (TPM 1.2), ni
// CMD_GET_INFO, ni l'en-tête « send command » ne sont gérés.
pub const PTM_CAP_INIT: u32 = 1;
pub const PTM_CAP_SHUTDOWN: u32 = 1 << 1;
pub const PTM_CAP_GET_TPMESTABLISHED: u32 = 1 << 2;
pub const PTM_CAP_SET_LOCALITY: u32 = 1 << 3;
pub const PTM_CAP_CANCEL_TPM_CMD: u32 = 1 << 5;
pub const PTM_CAP_STORE_VOLATILE: u32 = 1 << 6;
pub const PTM_CAP_RESET_TPMESTABLISHED: u32 = 1 << 7;
pub const PTM_CAP_GET_STATEBLOB: u32 = 1 << 8;
pub const PTM_CAP_SET_STATEBLOB: u32 = 1 << 9;
pub const PTM_CAP_STOP: u32 = 1 << 10;
pub const PTM_CAP_GET_CONFIG: u32 = 1 << 11;
pub const PTM_CAP_SET_DATAFD: u32 = 1 << 12;
pub const PTM_CAP_SET_BUFFERSIZE: u32 = 1 << 13;
pub const PTM_CAP_LOCK_STORAGE: u32 = 1 << 16;
pub const SUPPORTED_CAPS: u32 = PTM_CAP_INIT
    | PTM_CAP_SHUTDOWN
    | PTM_CAP_GET_TPMESTABLISHED
    | PTM_CAP_SET_LOCALITY
    | PTM_CAP_CANCEL_TPM_CMD
    | PTM_CAP_STORE_VOLATILE
    | PTM_CAP_RESET_TPMESTABLISHED
    | PTM_CAP_GET_STATEBLOB
    | PTM_CAP_SET_STATEBLOB
    | PTM_CAP_STOP
    | PTM_CAP_GET_CONFIG
    | PTM_CAP_SET_DATAFD
    | PTM_CAP_SET_BUFFERSIZE
    | PTM_CAP_LOCK_STORAGE;

/// Drapeau de CMD_INIT : supprimer l'état volatil.
pub const PTM_INIT_FLAG_DELETE_VOLATILE: u32 = 1;

/// Types de blobs d'état (`PTM_BLOB_TYPE_*`).
pub const BLOB_PERMANENT: u32 = 1;
pub const BLOB_VOLATILE: u32 = 2;
pub const BLOB_SAVESTATE: u32 = 3;

/// Noms des fichiers d'état de libtpms (`tpm_nvfilename.h`).
pub const NAME_PERMALL: &str = "permall";
pub const NAME_VOLATILE: &str = "volatilestate";
pub const NAME_SAVESTATE: &str = "savestate";
