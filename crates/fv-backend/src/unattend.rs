//! Média d'installation automatique de Windows 11 ARM (`autounattend.xml` + ISO).
//!
//! Deux variantes :
//! - **assistée** (défaut) : le fichier contourne uniquement la vérification Secure Boot du
//!   programme d'installation et l'obligation de compte réseau à l'OOBE. Ni licence, ni clé,
//!   ni partitionnement, ni compte : l'utilisateur conduit l'installateur ;
//! - **entièrement automatique** (`VmConfig::unattended`, `fvctl create --unattended`) : en plus,
//!   langue de l'ISO, formats et clavier du Mac, disque 0 effacé et partitionné (EFI, MSR, Windows), édition Windows 11 Pro
//!   sans clé, compte local administrateur « ferrovisor » sans mot de passe avec ouverture de
//!   session automatique, puis, à la première ouverture de session, installation des pilotes et
//!   de l'agent depuis le média des outils (`Installer.cmd /silent`) et extinction de la VM, qui
//!   signale la fin de l'installation à l'hôte.

use std::fs;

use fv_config::{GuestOs, VmBundle, VmConfig};
use tracing::info;

use crate::winlocale::WinLocale;
use crate::BackendError;

/// Étiquette de volume du média unattend.
pub const UNATTEND_LABEL: &str = "FVUNATTEND";

/// Le média d'installation automatique s'applique-t-il à cette VM ?
pub fn applies_to(config: &VmConfig) -> bool {
    config.os == GuestOs::Windows11Arm && config.install_iso.is_some()
}

/// Contenu de `autounattend.xml` pour cette VM.
pub fn autounattend_xml_for(config: &VmConfig) -> String {
    if config.unattended {
        let iso = config.install_iso.as_deref().map(std::path::Path::new);
        autounattend_full_xml(&WinLocale::detect(iso))
    } else {
        autounattend_xml()
    }
}

const BYPASS_SECURE_BOOT: &str =
    r"reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f";
const BYPASS_NRO: &str = r"reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f";

/// Clé d'installation générique de Windows 10/11 Pro, publiée par Microsoft (documentation de
/// l'installation automatique) : elle choisit l'édition sans l'activer. Pas une licence.
pub const GENERIC_PRO_KEY: &str = "VK7JG-NPHTM-C97JM-9MPGT-3V66T";

/// Nom de l'édition installée (métadonnée `/IMAGE/NAME` de `install.wim`, identique dans toutes
/// les langues). Les médias grand public contiennent Famille, Famille unilingue et Pro.
pub const FULL_EDITION: &str = "Windows 11 Pro";
/// Nom du compte local créé par l'installation automatique.
pub const FULL_ACCOUNT: &str = "ferrovisor";

/// Installation entièrement automatique (voir l'en-tête du module).
fn autounattend_full_xml(loc: &WinLocale) -> String {
    const COMPONENT: &str = r#"processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance""#;
    let WinLocale { ui, user, input } = loc;
    let locale = format!(
        r#"<InputLocale>{input}</InputLocale>
      <SystemLocale>{ui}</SystemLocale>
      <UILanguage>{ui}</UILanguage>
      <UserLocale>{user}</UserLocale>"#
    );
    let run = |order: u32, cmd: &str| {
        format!(
            r#"        <RunSynchronousCommand wcm:action="add">
          <Order>{order}</Order>
          <Path>{cmd}</Path>
        </RunSynchronousCommand>
"#
        )
    };
    let first_logon = |order: u32, cmd: &str, desc: &str| {
        format!(
            r#"        <SynchronousCommand wcm:action="add">
          <Order>{order}</Order>
          <CommandLine>{cmd}</CommandLine>
          <Description>{desc}</Description>
          <RequiresUserInput>false</RequiresUserInput>
        </SynchronousCommand>
"#
        )
    };
    let partition = |order: u32, kind: &str, size: Option<u32>| match size {
        Some(mb) => format!(
            r#"            <CreatePartition wcm:action="add">
              <Order>{order}</Order>
              <Type>{kind}</Type>
              <Size>{mb}</Size>
            </CreatePartition>
"#
        ),
        None => format!(
            r#"            <CreatePartition wcm:action="add">
              <Order>{order}</Order>
              <Type>{kind}</Type>
              <Extend>true</Extend>
            </CreatePartition>
"#
        ),
    };
    let account = FULL_ACCOUNT;
    let edition = FULL_EDITION;
    let bypass_sb = BYPASS_SECURE_BOOT;
    let bypass_nro = BYPASS_NRO;
    // Première ouverture de session : outils (lecteur dont l'étiquette est FV_TOOLS : on
    // cherche Installer.cmd sur chaque lettre), puis extinction qui signale la fin à l'hôte.
    let tools_cmd = r#"cmd /c "for %d in (D E F G H I J K L M N O P Q R S T U V W X Y Z) do @if exist %d:\Installer.cmd call %d:\Installer.cmd /silent""#;
    let mut x = String::new();
    x.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<unattend xmlns=\"urn:schemas-microsoft-com:unattend\">\n");
    // windowsPE : langue, contournement Secure Boot, disque, image, licence.
    x.push_str(&format!(
        r#"  <settings pass="windowsPE">
    <component name="Microsoft-Windows-International-Core-WinPE" {COMPONENT}>
      <SetupUILanguage>
        <UILanguage>{ui}</UILanguage>
      </SetupUILanguage>
      {locale}
    </component>
    <component name="Microsoft-Windows-Setup" {COMPONENT}>
      <RunSynchronous>
{bypass}      </RunSynchronous>
      <DiskConfiguration>
        <WillShowUI>OnError</WillShowUI>
        <Disk wcm:action="add">
          <DiskID>0</DiskID>
          <WillWipeDisk>true</WillWipeDisk>
          <CreatePartitions>
{p1}{p2}{p3}          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add">
              <Order>1</Order>
              <PartitionID>1</PartitionID>
              <Format>FAT32</Format>
              <Label>Systeme</Label>
            </ModifyPartition>
            <ModifyPartition wcm:action="add">
              <Order>2</Order>
              <PartitionID>2</PartitionID>
            </ModifyPartition>
            <ModifyPartition wcm:action="add">
              <Order>3</Order>
              <PartitionID>3</PartitionID>
              <Format>NTFS</Format>
              <Label>Windows</Label>
              <Letter>C</Letter>
            </ModifyPartition>
          </ModifyPartitions>
        </Disk>
      </DiskConfiguration>
      <ImageInstall>
        <OSImage>
          <InstallFrom>
            <MetaData wcm:action="add">
              <Key>/IMAGE/NAME</Key>
              <Value>{edition}</Value>
            </MetaData>
          </InstallFrom>
          <InstallTo>
            <DiskID>0</DiskID>
            <PartitionID>3</PartitionID>
          </InstallTo>
          <WillShowUI>OnError</WillShowUI>
        </OSImage>
      </ImageInstall>
      <UserData>
        <AcceptEula>true</AcceptEula>
        <ProductKey>
          <Key>{GENERIC_PRO_KEY}</Key>
          <WillShowUI>OnError</WillShowUI>
        </ProductKey>
      </UserData>
    </component>
  </settings>
"#,
        bypass = run(1, bypass_sb),
        p1 = partition(1, "EFI", Some(300)),
        p2 = partition(2, "MSR", Some(16)),
        p3 = partition(3, "Primary", None),
    ));
    // specialize : pas de compte réseau obligatoire.
    x.push_str(&format!(
        r#"  <settings pass="specialize">
    <component name="Microsoft-Windows-Deployment" {COMPONENT}>
      <RunSynchronous>
{nro}      </RunSynchronous>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" {COMPONENT}>
      <TimeZone>Romance Standard Time</TimeZone>
    </component>
  </settings>
"#,
        nro = run(1, bypass_nro),
    ));
    // oobeSystem : langue, compte local, ouverture de session automatique, première session.
    x.push_str(&format!(
        r#"  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" {COMPONENT}>
      {locale}
    </component>
    <component name="Microsoft-Windows-Shell-Setup" {COMPONENT}>
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <ProtectYourPC>3</ProtectYourPC>
        <SkipMachineOOBE>true</SkipMachineOOBE>
        <SkipUserOOBE>true</SkipUserOOBE>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>{account}</Name>
            <DisplayName>Ferrovisor</DisplayName>
            <Group>Administrators</Group>
            <Password>
              <Value></Value>
              <PlainText>true</PlainText>
            </Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <LogonCount>999</LogonCount>
        <Username>{account}</Username>
        <Password>
          <Value></Value>
          <PlainText>true</PlainText>
        </Password>
      </AutoLogon>
      <FirstLogonCommands>
{tools}{off}      </FirstLogonCommands>
    </component>
  </settings>
"#,
        tools = first_logon(1, tools_cmd, "Pilotes et agent Ferrovisor"),
        off = first_logon(
            2,
            r#"shutdown /s /t 20 /c "Installation Ferrovisor terminee""#,
            "Fin de l'installation"
        ),
    ));
    x.push_str("</unattend>\n");
    x
}

/// Contenu de `autounattend.xml` (variante assistée : contournements seulement).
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
            BYPASS_SECURE_BOOT
        ),
        component(
            "specialize",
            "Microsoft-Windows-Deployment",
            BYPASS_NRO
        ),
    )
}

/// Génère `unattend/autounattend.xml` et `unattend.iso` (régénérés si le XML change).
pub fn prepare_unattend(bundle: &VmBundle) -> Result<(), BackendError> {
    let xml = autounattend_xml_for(&bundle.load()?);
    let xml_path = bundle.unattend_xml();
    let iso = bundle.unattend_iso();
    let unchanged = fs::read_to_string(&xml_path).is_ok_and(|old| old == xml) && iso.is_file();
    if unchanged {
        return Ok(());
    }
    let dir = bundle.unattend_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
    fs::write(&xml_path, &xml)
        .map_err(|e| BackendError::io(format!("écriture de {}", xml_path.display()), e))?;
    info!(iso = %iso.display(), "génération du média unattend");
    // ISO 9660 + Joliet écrite en Rust (`fv-image`), écriture atomique (fichier temporaire puis
    // renommage) : aucun `hdiutil`, et l'ISO précédente n'est jamais laissée à moitié écrite.
    let bytes = fv_image::iso9660::build(
        UNATTEND_LABEL,
        &[fv_image::iso9660::IsoFile {
            name: "autounattend.xml",
            data: xml.as_bytes(),
        }],
    )
    .map_err(|e| BackendError::ToolsMedia(e.to_string()))?;
    let tmp = iso.with_extension("iso.part");
    fs::write(&tmp, bytes)
        .map_err(|e| BackendError::io(format!("écriture de {}", tmp.display()), e))?;
    fs::rename(&tmp, &iso)
        .map_err(|e| BackendError::io(format!("création de {}", iso.display()), e))?;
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
    fn variante_automatique_bien_formee() {
        let mut c = VmConfig::new("x");
        c.install_iso = Some("/a.iso".into());
        assert_eq!(
            autounattend_xml_for(&c),
            autounattend_xml(),
            "assistée par défaut"
        );
        c.unattended = true;
        let xml = autounattend_xml_for(&c);
        let doc = roxmltree::Document::parse(&xml).expect("XML bien formé");
        let text = |tag: &str| -> Vec<String> {
            doc.descendants()
                .filter(|n| n.has_tag_name(tag))
                .map(|n| n.text().unwrap_or("").to_string())
                .collect()
        };
        let passes: Vec<_> = doc
            .descendants()
            .filter(|n| n.has_tag_name("settings"))
            .map(|n| n.attribute("pass").unwrap())
            .collect();
        assert_eq!(passes, ["windowsPE", "specialize", "oobeSystem"]);
        // Les contournements de la variante assistée sont conservés.
        let paths = text("Path");
        assert_eq!(paths, [BYPASS_SECURE_BOOT, BYPASS_NRO]);
        // Disque 0 effacé, trois partitions, Windows sur la troisième.
        assert_eq!(text("DiskID"), ["0", "0"]);
        assert_eq!(text("WillWipeDisk"), ["true"]);
        assert_eq!(text("Type"), ["EFI", "MSR", "Primary"]);
        assert_eq!(text("PartitionID"), ["1", "2", "3", "3"]);
        assert_eq!(
            text("Value").first().map(String::as_str),
            Some(FULL_EDITION)
        );
        // Compte local sans mot de passe, ouverture de session automatique.
        assert_eq!(text("Name"), [FULL_ACCOUNT]);
        assert_eq!(text("Username"), [FULL_ACCOUNT]);
        assert_eq!(text("Enabled"), ["true"]);
        // Outils puis extinction, dans cet ordre.
        let cmds = text("CommandLine");
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].contains(r"Installer.cmd /silent"), "{}", cmds[0]);
        assert!(cmds[1].starts_with("shutdown /s"), "{}", cmds[1]);
        assert_eq!(text("Order").len(), 3 + 3 + 1 + 1 + 2);
        // Seule clé : la clé d'installation générique publique (aucune licence, aucun secret).
        assert_eq!(text("Key"), ["/IMAGE/NAME", GENERIC_PRO_KEY]);
        for c in doc.descendants().filter(|n| n.has_tag_name("component")) {
            assert_eq!(c.attribute("processorArchitecture"), Some("arm64"));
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

    /// Non-régression (étape 16f) : l'installation automatique de Linux ne touche pas celle de
    /// Windows. Les empreintes sont celles des fichiers générés avant l'étape 16f.
    #[test]
    fn autounattend_windows_inchange_depuis_16e() {
        use sha2::{Digest, Sha256};
        let h = |s: String| {
            Sha256::digest(s.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(
            h(autounattend_full_xml(&WinLocale {
                ui: "fr-FR",
                user: "fr-FR",
                input: "040c:0000040c",
            })),
            "6a9500c1a66f99b7d675853abf958681b5b8902558ac882b7abde2360725bc96"
        );
        assert_eq!(
            h(autounattend_xml()),
            "8de29a114240b5540ffa1a9b9d5ebf3dae591588fb89dfd2eedd644fea6f93f0"
        );
    }
}
