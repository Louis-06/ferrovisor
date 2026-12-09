//! Média d'installation automatique de Windows 11 ARM (`autounattend.xml` + ISO).
//!
//! Le fichier contourne uniquement la vérification Secure Boot du programme d'installation et
//! l'obligation de compte réseau à l'OOBE. Ni licence, ni clé, ni partitionnement, ni compte.

use std::fs;
use std::process::Command;

use fv_config::{GuestOs, VmBundle, VmConfig};
use tracing::info;

use crate::BackendError;

/// Le média d'installation automatique s'applique-t-il à cette VM ?
pub fn applies_to(config: &VmConfig) -> bool {
    config.os == GuestOs::Windows11Arm && config.install_iso.is_some()
}

/// Contenu de `autounattend.xml`.
pub fn autounattend_xml() -> String {
    let component = |pass: &str, name: &str, command: &str| {
        format!(
            r#"  <settings pass="{pass}">
    <component name="{name}" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Path>{command}</Path>
        </RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
"#
        )
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<unattend xmlns=\"urn:schemas-microsoft-com:unattend\">\n{}{}</unattend>\n",
        component(
            "windowsPE",
            "Microsoft-Windows-Setup",
            r"reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f"
        ),
        component(
            "specialize",
            "Microsoft-Windows-Deployment",
            r"reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f"
        ),
    )
}

/// Génère `unattend/autounattend.xml` et `unattend.iso` (régénérés si le XML change).
pub fn prepare_unattend(bundle: &VmBundle) -> Result<(), BackendError> {
    let xml = autounattend_xml();
    let xml_path = bundle.unattend_xml();
    let iso = bundle.unattend_iso();
    let unchanged = fs::read_to_string(&xml_path).is_ok_and(|old| old == xml) && iso.is_file();
    if unchanged {
        return Ok(());
    }
    let dir = bundle.unattend_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
    fs::write(&xml_path, xml)
        .map_err(|e| BackendError::io(format!("écriture de {}", xml_path.display()), e))?;
    // hdiutil refuse d'écraser un fichier existant.
    match fs::remove_file(&iso) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(BackendError::io(
                format!("suppression de {}", iso.display()),
                e,
            ))
        }
    }
    info!(iso = %iso.display(), "génération du média unattend");
    let out = Command::new("/usr/bin/hdiutil")
        .args([
            "makehybrid",
            "-iso",
            "-joliet",
            "-default-volume-name",
            "FVUNATTEND",
            "-o",
        ])
        .arg(&iso)
        .arg(&dir)
        .output()
        .map_err(|e| BackendError::io("lancement de hdiutil", e))?;
    if !out.status.success() {
        return Err(BackendError::CommandFailed {
            program: "hdiutil makehybrid".into(),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Supprime `unattend/` et `unattend.iso`.
pub fn remove_unattend(bundle: &VmBundle) -> Result<(), BackendError> {
    let dir = bundle.unattend_dir();
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| BackendError::io(format!("suppression de {}", dir.display()), e))?;
    }
    let iso = bundle.unattend_iso();
    if iso.exists() {
        fs::remove_file(&iso)
            .map_err(|e| BackendError::io(format!("suppression de {}", iso.display()), e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_bien_forme_avec_les_deux_commandes() {
        let xml = autounattend_xml();
        let doc = roxmltree::Document::parse(&xml).expect("XML bien formé");
        let paths: Vec<&str> = doc
            .descendants()
            .filter(|n| n.has_tag_name("Path"))
            .filter_map(|n| n.text())
            .collect();
        assert_eq!(
            paths,
            [
                r"reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f",
                r"reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f",
            ]
        );
        let settings: Vec<_> = doc
            .descendants()
            .filter(|n| n.has_tag_name("settings"))
            .map(|n| n.attribute("pass").unwrap())
            .collect();
        assert_eq!(settings, ["windowsPE", "specialize"]);
        for c in doc.descendants().filter(|n| n.has_tag_name("component")) {
            assert_eq!(c.attribute("processorArchitecture"), Some("arm64"));
            assert_eq!(c.attribute("publicKeyToken"), Some("31bf3856ad364e35"));
            assert_eq!(c.attribute("language"), Some("neutral"));
            assert_eq!(c.attribute("versionScope"), Some("nonSxS"));
        }
    }

    #[test]
    fn applicabilite() {
        let mut c = VmConfig::new("x");
        assert!(!applies_to(&c));
        c.install_iso = Some("/a.iso".into());
        assert!(applies_to(&c));
        c.os = GuestOs::Linux;
        assert!(!applies_to(&c));
    }
}
