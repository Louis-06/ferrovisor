//! Plan d'installation et de désinstallation : liste d'actions, identique en mode réel et en
//! `--dry-run` (celui-ci n'exécute rien, il décrit).

use std::path::{Path, PathBuf};

use fv_net_proto::codeid::CdHash;

/// Emplacements (ceux du système en production ; des dossiers temporaires dans les tests).
#[derive(Debug, Clone)]
pub struct Layout {
    pub label: String,
    pub bin_dst: PathBuf,
    pub plist_dst: PathBuf,
    pub tools_dir: PathBuf,
    pub log_dir: PathBuf,
    pub sock_dir: PathBuf,
    pub sock: PathBuf,
    /// Dossier de root où l'on prépare la copie (`/var/root`).
    pub stage_parent: PathBuf,
}

impl Layout {
    pub fn system() -> Self {
        use fv_net_proto::{BINARY_PATH, LABEL, LOG_PATH, PLIST_PATH, SOCKET_DIR, SOCKET_NAME};
        Self {
            label: LABEL.into(),
            bin_dst: BINARY_PATH.into(),
            plist_dst: PLIST_PATH.into(),
            tools_dir: Path::new(BINARY_PATH).parent().unwrap().into(),
            log_dir: Path::new(LOG_PATH).parent().unwrap().into(),
            sock_dir: SOCKET_DIR.into(),
            sock: Path::new(SOCKET_DIR).join(SOCKET_NAME),
            stage_parent: "/var/root".into(),
        }
    }
    pub fn log(&self) -> PathBuf {
        self.log_dir.join("net-helper.log")
    }
    pub fn log_old(&self) -> PathBuf {
        self.log_dir.join("net-helper.log.1")
    }
    pub fn service(&self) -> String {
        format!("system/{}", self.label)
    }
}

/// Fichier `.plist` de launchd. `client` : empreinte du `fv-netd` autorisé.
pub fn plist_text(
    label: &str,
    bin_dst: &Path,
    uid: u32,
    client: &CdHash,
    no_sandbox: bool,
) -> Result<String, String> {
    let bin = bin_dst.to_str().ok_or("chemin du démon non UTF-8")?;
    for s in [label, bin] {
        if s.contains(['<', '>', '&', '"', '\n']) {
            return Err(format!("caractère interdit dans le plist : {s:?}"));
        }
    }
    let ns = if no_sandbox {
        "        <string>--no-sandbox</string>\n"
    } else {
        ""
    };
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
\x20   <key>Label</key><string>{label}</string>\n\
\x20   <key>ProgramArguments</key>\n\
\x20   <array>\n\
\x20       <string>{bin}</string>\n\
\x20       <string>--uid</string>\n\
\x20       <string>{uid}</string>\n\
\x20       <string>--client</string>\n\
\x20       <string>{client}</string>\n\
{ns}\x20   </array>\n\
\x20   <key>RunAtLoad</key><true/>\n\
\x20   <key>KeepAlive</key><true/>\n\
\x20   <key>ThrottleInterval</key><integer>10</integer>\n\
\x20   <key>ProcessType</key><string>Interactive</string>\n\
\x20   <key>StandardOutPath</key><string>/dev/null</string>\n\
\x20   <key>StandardErrorPath</key><string>/dev/null</string>\n\
</dict>\n\
</plist>\n"
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `mktemp -d /var/root/.fv-net-helper.XXXXXX` (mode 0700, root).
    CreateStage,
    /// `cp SRC stage/helper ; chmod 755` : écrit les octets déjà contrôlés.
    StageBinary,
    /// Exécute `stage/helper --version` et exige `N.N.N`.
    CheckVersion,
    /// `codesign --force -s - stage/helper` (échec ignoré, comme `|| true`).
    SignStage,
    /// Relit la version du démon déjà installé, s'il existe.
    ReadOldVersion,
    /// `launchctl bootout system/LABEL` (échec ignoré).
    Bootout,
    /// `install -d -o root -g wheel -m 755 DIR`.
    EnsureDir(PathBuf),
    /// `[ -f F ] && chmod 644 F` (fichier absent : rien).
    ChmodLogIfPresent(PathBuf),
    /// `install -o root -g wheel -m 755 stage/helper BIN_DST`.
    InstallBinary,
    /// Écrit le plist (`install -o root -g wheel -m 644`).
    InstallPlist(String),
    /// `launchctl bootstrap system PLIST` (échec fatal).
    Bootstrap,
    /// `launchctl kickstart -k system/LABEL` (échec ignoré).
    Kickstart,
    /// Attend le socket du démon (5 s au plus).
    WaitSocket,
    /// `sudo -u "#UID" BIN_DST --selftest`, sans sudo : le programme prend l'identité de l'utilisateur.
    Selftest,
    /// Supprime la copie de travail.
    RemoveStage,
    // -- Désinstallation --
    /// `rm -f` d'un fichier.
    RemoveFile(PathBuf),
    /// `rm -rf` d'un dossier (jamais en suivant un lien).
    RemoveTree(PathBuf),
    /// `rmdir` (échec ignoré).
    RemoveDirIfEmpty(PathBuf),
}

impl Action {
    /// Texte du mode `--dry-run`, avec la commande du script d'origine entre parenthèses.
    pub fn describe(&self, l: &Layout, uid: Option<u32>) -> String {
        let svc = l.service();
        match self {
            Action::CreateStage => format!(
                "créer un dossier de travail privé {}/.fv-net-helper.XXXXXX (root, 0700)  [mktemp -d]",
                l.stage_parent.display()
            ),
            Action::StageBinary => {
                "copier le binaire contrôlé dans le dossier de travail (0755)  [cp ; chmod 755]".into()
            }
            Action::CheckVersion => {
                "exécuter la copie avec --version (attendu : N.N.N)  [\"$STAGE/helper\" --version]".into()
            }
            Action::SignStage => {
                "signer la copie (ad hoc) : /usr/bin/codesign --force -s - ; échec ignoré  [codesign --force -s -]".into()
            }
            Action::ReadOldVersion => format!(
                "lire la version de l'assistant déjà installé : {} --version, s'il existe  [OLD_VERSION=…]",
                l.bin_dst.display()
            ),
            Action::Bootout => format!("/bin/launchctl bootout {svc} ; échec ignoré  [launchctl bootout]"),
            Action::EnsureDir(p) => format!(
                "dossier {} : créé si absent, propriétaire root:wheel, mode 755, refus d'un lien symbolique  [install -d -o root -g wheel -m 755]",
                p.display()
            ),
            Action::ChmodLogIfPresent(p) => {
                format!("{} : mode 644 s'il existe (refus d'un lien symbolique)  [chmod 644]", p.display())
            }
            Action::InstallBinary => format!(
                "installer le binaire en {} (root:wheel, 755), écriture atomique, empreinte SHA-256 relue  [install -o root -g wheel -m 755]",
                l.bin_dst.display()
            ),
            Action::InstallPlist(_) => format!(
                "écrire {} (root:wheel, 644), atomique  [install -o root -g wheel -m 644 ; plutil -lint]",
                l.plist_dst.display()
            ),
            Action::Bootstrap => format!(
                "/bin/launchctl bootstrap system {} ; échec fatal  [launchctl bootstrap]",
                l.plist_dst.display()
            ),
            Action::Kickstart => format!("/bin/launchctl kickstart -k {svc} ; échec ignoré  [launchctl kickstart -k]"),
            Action::WaitSocket => format!("attendre le socket {} (5 s au plus)  [seq 1 50 ; sleep 0.1]", l.sock.display()),
            Action::Selftest => format!(
                "exécuter {} --selftest avec l'identité de l'uid {} (groupes réduits), sans sudo  [sudo -u \"#UID\" … --selftest]",
                l.bin_dst.display(),
                uid.map(|u| u.to_string()).unwrap_or_else(|| "?".into())
            ),
            Action::RemoveStage => "supprimer le dossier de travail  [trap 'rm -rf \"$STAGE\"' EXIT]".into(),
            Action::RemoveFile(p) => format!("supprimer {} (sans suivre de lien)  [rm -f]", p.display()),
            Action::RemoveTree(p) => format!("supprimer {} récursivement (sans suivre de lien)  [rm -rf]", p.display()),
            Action::RemoveDirIfEmpty(p) => format!("supprimer le dossier {} s'il est vide  [rmdir]", p.display()),
        }
    }
}

pub fn plan_install(
    l: &Layout,
    uid: u32,
    client: &CdHash,
    no_sandbox: bool,
) -> Result<Vec<Action>, String> {
    let plist = plist_text(&l.label, &l.bin_dst, uid, client, no_sandbox)?;
    Ok(vec![
        Action::CreateStage,
        Action::StageBinary,
        Action::CheckVersion,
        Action::SignStage,
        Action::ReadOldVersion,
        Action::Bootout,
        Action::EnsureDir(l.tools_dir.clone()),
        Action::EnsureDir(l.log_dir.clone()),
        Action::ChmodLogIfPresent(l.log()),
        Action::ChmodLogIfPresent(l.log_old()),
        Action::InstallBinary,
        Action::InstallPlist(plist),
        Action::Bootstrap,
        Action::Kickstart,
        Action::WaitSocket,
        Action::Selftest,
        Action::RemoveStage,
    ])
}

pub fn plan_uninstall(l: &Layout, purge_logs: bool) -> Vec<Action> {
    let mut v = vec![
        Action::Bootout,
        Action::RemoveFile(l.plist_dst.clone()),
        Action::RemoveFile(l.bin_dst.clone()),
        Action::RemoveTree(l.sock_dir.clone()),
    ];
    if purge_logs {
        v.push(Action::RemoveFile(l.log()));
        v.push(Action::RemoveFile(l.log_old()));
        v.push(Action::RemoveDirIfEmpty(l.log_dir.clone()));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_exact() {
        let t = plist_text(
            "io.github.ferrovisor.net-helper",
            Path::new("/Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper"),
            501,
            &CdHash([0xab; 20]),
            false,
        )
        .unwrap();
        let attendu = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>io.github.ferrovisor.net-helper</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper</string>
        <string>--uid</string>
        <string>501</string>
        <string>--client</string>
        <string>abababababababababababababababababababab</string>
    </array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>ThrottleInterval</key><integer>10</integer>
    <key>ProcessType</key><string>Interactive</string>
    <key>StandardOutPath</key><string>/dev/null</string>
    <key>StandardErrorPath</key><string>/dev/null</string>
</dict>
</plist>
"#;
        assert_eq!(t, attendu);
    }

    #[test]
    fn plist_avec_no_sandbox() {
        let t = plist_text("a.b", Path::new("/x/y"), 7, &CdHash([0; 20]), true).unwrap();
        assert!(t.contains("00</string>\n        <string>--no-sandbox</string>\n    </array>\n"));
    }

    #[test]
    fn plist_refuse_les_caracteres_xml() {
        assert!(plist_text("a<b", Path::new("/x"), 1, &CdHash([0; 20]), false).is_err());
        assert!(plist_text("a", Path::new("/x&y"), 1, &CdHash([0; 20]), false).is_err());
        assert!(plist_text("a", Path::new("/x\"y"), 1, &CdHash([0; 20]), false).is_err());
    }

    #[test]
    fn plan_d_installation_dans_l_ordre_du_script() {
        let l = Layout::system();
        let p = plan_install(&l, 501, &CdHash([0; 20]), false).unwrap();
        let noms: Vec<String> = p
            .iter()
            .map(|a| format!("{a:?}").chars().take(12).collect())
            .collect();
        assert_eq!(p.first(), Some(&Action::CreateStage));
        assert_eq!(p.last(), Some(&Action::RemoveStage));
        let pos = |a: &Action| p.iter().position(|x| x == a).unwrap();
        // L'ancien démon est arrêté avant que ses fichiers soient remplacés ; on ne démarre qu'après.
        assert!(pos(&Action::Bootout) < pos(&Action::InstallBinary));
        assert!(pos(&Action::InstallBinary) < pos(&Action::Bootstrap));
        assert!(pos(&Action::Bootstrap) < pos(&Action::Kickstart));
        assert!(pos(&Action::Kickstart) < pos(&Action::WaitSocket));
        assert!(pos(&Action::WaitSocket) < pos(&Action::Selftest));
        assert!(
            pos(&Action::CheckVersion) < pos(&Action::Bootout),
            "{noms:?}"
        );
        assert_eq!(
            l.bin_dst,
            Path::new("/Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper")
        );
        assert_eq!(
            l.plist_dst,
            Path::new("/Library/LaunchDaemons/io.github.ferrovisor.net-helper.plist")
        );
        assert_eq!(
            l.log(),
            Path::new("/Library/Logs/Ferrovisor/net-helper.log")
        );
        assert_eq!(l.sock, Path::new("/var/run/ferrovisor-net/net-helper.sock"));
    }

    #[test]
    fn plan_de_desinstallation() {
        let l = Layout::system();
        let p = plan_uninstall(&l, false);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0], Action::Bootout);
        let p = plan_uninstall(&l, true);
        assert!(p.contains(&Action::RemoveFile(l.log())));
        assert!(p.contains(&Action::RemoveFile(l.log_old())));
        assert_eq!(p.last(), Some(&Action::RemoveDirIfEmpty(l.log_dir.clone())));
    }
}
