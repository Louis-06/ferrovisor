//! Configuration d'une instance : relue à chaque connexion (comme `smb.conf` de Samba), donc un
//! changement de dossier partagé s'applique à la connexion suivante sans redémarrer la VM.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Un partage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareCfg {
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
    /// Non listé par l'énumération (partages techniques).
    #[serde(default)]
    pub hidden: bool,
}

/// Fichier de configuration (JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Seul compte accepté.
    pub user: String,
    /// Fichier qui contient le mot de passe (droits 0600). Il n'est jamais passé en argument.
    pub password_file: PathBuf,
    pub shares: Vec<ShareCfg>,
    /// Dossiers jamais montrés, même si un partage les contient (ceux des VM de Ferrovisor).
    #[serde(default)]
    pub protected: Vec<PathBuf>,
    /// Dossier du journal (facultatif).
    #[serde(default)]
    pub log_dir: Option<PathBuf>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("lecture de {} : {e}", path.display()))?;
        let c: Config = serde_json::from_str(&text)
            .map_err(|e| format!("configuration invalide ({}) : {e}", path.display()))?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.user.is_empty() || self.user.len() > 64 {
            return Err("nom d'utilisateur invalide".into());
        }
        if self.shares.is_empty() || self.shares.len() > 16 {
            return Err("nombre de partages invalide".into());
        }
        for s in &self.shares {
            let ok = !s.name.is_empty()
                && s.name.len() <= 32
                && s.name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && !s.name.eq_ignore_ascii_case("IPC");
            if !ok {
                return Err(format!("nom de partage invalide : {:?}", s.name));
            }
            if !s.path.is_absolute() {
                return Err(format!("chemin du partage {} non absolu", s.name));
            }
        }
        Ok(())
    }

    /// Mot de passe lu dans son fichier (espaces de fin retirés).
    pub fn read_password(&self) -> Result<String, String> {
        let s = std::fs::read_to_string(&self.password_file)
            .map_err(|e| format!("lecture du mot de passe : {e}"))?;
        let s = s.trim().to_string();
        if s.is_empty() {
            return Err("mot de passe vide".into());
        }
        Ok(s)
    }
}
