//! Le firmware Ferrovisor construit par `scripts/build-firmware.sh`
//! (`~/.ferrovisor/firmware` par défaut, ou `$FV_FIRMWARE_DIR`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CODE_FILE: &str = "ferrovisor-aarch64-code.fd";
pub const VARS_FILE: &str = "ferrovisor-aarch64-vars.fd";
pub const MANIFEST_FILE: &str = "manifest.json";

/// Contenu de `manifest.json` (écrit par le script de construction).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareManifest {
    pub edk2_tag: String,
    pub edk2_commit: String,
    /// Correctifs amont appliqués après l'étiquette (hash de commits, séparés par des espaces).
    #[serde(default)]
    pub upstream_fixes: String,
    pub platform: String,
    pub target: String,
    pub toolchain: String,
    pub flags: String,
    pub secure_boot: bool,
    pub code_sha256: String,
    pub vars_sha256: String,
}

/// Firmware Ferrovisor installé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FerrovisorFirmware {
    pub code: PathBuf,
    /// Modèle de variables vierges.
    pub vars: PathBuf,
    pub manifest: Option<FirmwareManifest>,
}

/// Dossiers où chercher, dans l'ordre : `$FV_FIRMWARE_DIR`, le firmware embarqué dans l'app
/// (`Contents/Resources/firmware`), `~/.ferrovisor/firmware` (`$FV_DEV_DIR/firmware`), puis
/// `<données>/firmware`.
pub fn search_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("FV_FIRMWARE_DIR").filter(|d| !d.is_empty()) {
        v.push(PathBuf::from(d));
    }
    if let Some(res) = std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.parent()?.join("Resources/firmware")))
    {
        v.push(res);
    }
    if let Some(d) = fv_net::dev_dir() {
        v.push(d.join("firmware"));
    }
    v.push(fv_config::data_root().join("firmware"));
    v
}

impl FerrovisorFirmware {
    pub fn in_dir(dir: &Path) -> Option<Self> {
        let (code, vars) = (dir.join(CODE_FILE), dir.join(VARS_FILE));
        if !code.is_file() || !vars.is_file() {
            return None;
        }
        let manifest = std::fs::read(dir.join(MANIFEST_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        Some(Self {
            code,
            vars,
            manifest,
        })
    }

    pub fn discover() -> Option<Self> {
        search_dirs().iter().find_map(|d| Self::in_dir(d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decouverte_dans_un_dossier() {
        let t = tempfile::tempdir().unwrap();
        assert!(FerrovisorFirmware::in_dir(t.path()).is_none());
        std::fs::write(t.path().join(CODE_FILE), b"c").unwrap();
        assert!(FerrovisorFirmware::in_dir(t.path()).is_none());
        std::fs::write(t.path().join(VARS_FILE), b"v").unwrap();
        let f = FerrovisorFirmware::in_dir(t.path()).unwrap();
        assert!(f.manifest.is_none());
        std::fs::write(
            t.path().join(MANIFEST_FILE),
            r#"{"edk2_tag":"t","edk2_commit":"c","platform":"p","target":"RELEASE","toolchain":"g","flags":"f","secure_boot":true,"code_sha256":"a","vars_sha256":"b"}"#,
        )
        .unwrap();
        assert!(
            FerrovisorFirmware::in_dir(t.path())
                .unwrap()
                .manifest
                .unwrap()
                .secure_boot
        );
    }
}
