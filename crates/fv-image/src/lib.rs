//! Outils d'images en Rust pur (étape 16a, « le maximum en Rust ») : aucun outil externe de conversion d'image, `hdiutil`
//! ni script.
//!
//! - [`qcow2`] : qcow2 complet (infos, instantanés internes, conversion en brut creux avec progression,
//!   annulation et vérification), pour le moteur natif (`fv-vmm` lit du brut) ;
//! - [`iso9660`] : écrivain d'ISO 9660 + Joliet (petits médias de configuration) ;
//! - [`cloudinit`] : média NoCloud `cidata` (user-data, meta-data, network-config) ;
//! - [`crypt`] : hachage de mot de passe SHA-512 crypt (`$6$`), le format de `/etc/shadow`.

pub mod cloudinit;
pub mod cpio;
pub mod crypt;
pub mod fatimg;
pub mod iso9660;
pub mod isoread;
pub mod linuxinstall;
pub mod qcow2;

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("{0}")]
    Invalid(String),
    #[error("opération annulée")]
    Cancelled,
    #[error("{context} : {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl ImageError {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}
