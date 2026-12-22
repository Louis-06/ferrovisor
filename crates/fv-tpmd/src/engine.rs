//! Le moteur de TPM vu du démon : ce que `libtpms` fournit (voir `libtpms.rs`). Le trait permet de
//! tester tout le protocole avec un faux moteur, sans libtpms.

use crate::consts::*;

/// Les trois blobs d'état de libtpms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    Permanent,
    Volatile,
    SaveState,
}

impl StateKind {
    /// `PTM_BLOB_TYPE_*` → type (`None` : inconnu).
    pub fn from_blob_type(t: u32) -> Option<Self> {
        match t {
            BLOB_PERMANENT => Some(Self::Permanent),
            BLOB_VOLATILE => Some(Self::Volatile),
            BLOB_SAVESTATE => Some(Self::SaveState),
            _ => None,
        }
    }

    /// Nom du fichier d'état correspondant.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Permanent => NAME_PERMALL,
            Self::Volatile => NAME_VOLATILE,
            Self::SaveState => NAME_SAVESTATE,
        }
    }
}

/// Un TPM 2.0 émulé. Toutes les méthodes sont appelées depuis le seul fil du démon.
pub trait Engine {
    /// Met le TPM sous tension (`TPMLIB_MainInit`) : charge l'état par les rappels de stockage,
    /// ou fabrique un TPM neuf s'il n'y en a pas. Renvoie un code `TPM_*`.
    fn start(&mut self) -> u32;
    /// Éteint le TPM (`TPMLIB_Terminate`) : l'état permanent est déjà écrit, le volatil perdu.
    fn terminate(&mut self);
    /// Exécute une commande TPM brute. `Err(code)` : erreur fatale de libtpms.
    fn process(&mut self, cmd: &[u8]) -> Result<Vec<u8>, u32>;
    /// `TPMLIB_CancelCommand`.
    fn cancel(&mut self) -> u32;
    /// `TPMLIB_SetBufferSize` : renvoie (taille retenue, minimum, maximum).
    fn set_buffer_size(&mut self, wanted: u32) -> (u32, u32, u32);
    /// Bit « TPM established ».
    fn established(&mut self) -> Result<bool, u32>;
    fn reset_established(&mut self) -> u32;
    /// Localité vue par libtpms pour les commandes suivantes.
    fn set_locality(&mut self, loc: u8);
    /// Écrit l'état volatil dans le dossier d'état (`TPMLIB_VolatileAll_Store`).
    fn store_volatile(&mut self) -> u32;
    /// `TPMLIB_SetState` : donne à libtpms un blob d'état (TPM arrêté). Vide : vide l'état.
    fn set_state(&mut self, kind: StateKind, data: &[u8]) -> u32;
}

/// Réponse d'erreur fatale TPM 2.0 (`TPM_RC_FAILURE`, 10 octets).
pub fn fatal_response() -> Vec<u8> {
    let mut v = TPM2_ST_NO_SESSION.to_be_bytes().to_vec();
    v.extend_from_slice(&10u32.to_be_bytes());
    v.extend_from_slice(&TPM_RC_FAILURE.to_be_bytes());
    v
}

/// `TPM2_Shutdown(su)` brut.
pub fn shutdown_command(su: u16) -> Vec<u8> {
    let mut v = TPM2_ST_NO_SESSION.to_be_bytes().to_vec();
    v.extend_from_slice(&12u32.to_be_bytes());
    v.extend_from_slice(&TPM2_CC_SHUTDOWN.to_be_bytes());
    v.extend_from_slice(&su.to_be_bytes());
    v
}

/// `TPM2_Startup(su)` brut (option `--flags startup-…`).
pub fn startup_command(su: u16) -> Vec<u8> {
    let mut v = TPM2_ST_NO_SESSION.to_be_bytes().to_vec();
    v.extend_from_slice(&12u32.to_be_bytes());
    v.extend_from_slice(&TPM2_CC_STARTUP.to_be_bytes());
    v.extend_from_slice(&su.to_be_bytes());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commandes_brutes() {
        assert_eq!(
            shutdown_command(1),
            [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x45, 0, 1]
        );
        assert_eq!(
            startup_command(0),
            [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x44, 0, 0]
        );
        assert_eq!(
            fatal_response(),
            [0x80, 0x01, 0, 0, 0, 10, 0, 0, 0x01, 0x01]
        );
    }

    #[test]
    fn types_de_blob() {
        assert_eq!(StateKind::from_blob_type(1), Some(StateKind::Permanent));
        assert_eq!(
            StateKind::from_blob_type(2).unwrap().file_name(),
            "volatilestate"
        );
        assert_eq!(
            StateKind::from_blob_type(3).unwrap().file_name(),
            "savestate"
        );
        assert_eq!(StateKind::from_blob_type(0), None);
        assert_eq!(StateKind::from_blob_type(4), None);
    }
}
