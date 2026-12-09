//! Session avec l'agent invité, exposée à Swift (`AgentSession` + rappel `AgentListener`).

use std::sync::Arc;

use fv_core::agent::{AgentEvent, AgentInfo as CoreInfo, AgentLink};
use fv_core::Manager;

use crate::FvError;

/// Identité de l'agent invité.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentInfo {
    pub agent_version: String,
    pub os_version: String,
    pub hostname: String,
    pub user: String,
    /// Empreinte SHA-256 de l'exécutable de l'agent (vide : agent trop ancien pour se mettre
    /// à jour seul).
    pub agent_build: String,
}

/// Issue de la vérification de version de l'agent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentUpdateOutcome {
    /// Une mise à jour vient d'être installée (l'agent redémarre et se ré-annoncera).
    pub updated: bool,
    /// Texte de trace lisible (vide si rien à signaler : agent déjà à jour).
    pub message: String,
}

impl From<CoreInfo> for AgentInfo {
    fn from(i: CoreInfo) -> Self {
        Self {
            agent_version: i.agent_version,
            os_version: i.os_version,
            hostname: i.hostname,
            user: i.user,
            agent_build: i.agent_build,
        }
    }
}

/// Rappels de l'agent (appelés depuis un fil d'arrière-plan : revenir sur le fil principal
/// côté Swift si besoin).
#[uniffi::export(with_foreign)]
pub trait AgentListener: Send + Sync {
    /// L'agent invité s'est annoncé.
    fn on_connected(&self, info: AgentInfo);
    /// Le presse-papiers de Windows a changé (fins de ligne LF).
    fn on_clipboard(&self, text: String);
    /// Le canal avec la VM est perdu (VM arrêtée) ; il se rétablit seul.
    fn on_disconnected(&self);
    /// Résultat d'une demande de résolution.
    fn on_resolution_result(&self, ok: bool, width: u32, height: u32, message: String);
    /// Résultat d'une demande de mise à l'échelle de Windows (`percent` : échelle en vigueur).
    fn on_scale_result(&self, ok: bool, percent: u32);
    /// Résultat du montage (ou démontage) du dossier partagé : `letter` est le lecteur,
    /// `message` un texte lisible.
    fn on_mount_result(&self, ok: bool, letter: String, message: String);
    /// Fin d'un glisser-déposer (`id` du `DropTicket`). `ok && effect == 0` : la cible a refusé
    /// et les fichiers ont été copiés sur le Bureau de Windows (repli) ; `!ok` : rien déposé.
    fn on_drop_result(&self, id: String, ok: bool, effect: u32, message: String);
}

/// Dépôt préparé (fichiers clonés dans le partage de transfert), à annoncer à l'agent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DropTicket {
    pub id: String,
    /// Chemins UNC vus de Windows, un par élément déposé.
    pub unc_paths: Vec<String>,
}

/// Lien avec l'agent d'une VM : un seul par VM.
#[derive(uniffi::Object)]
pub struct AgentSession {
    link: AgentLink,
}

#[uniffi::export]
impl AgentSession {
    /// Ouvre le lien (non bloquant ; reconnexion automatique).
    #[uniffi::constructor]
    pub fn open(vm_name: String, listener: Arc<dyn AgentListener>) -> Result<Arc<Self>, FvError> {
        let link = Manager::new().open_agent(&vm_name, move |e| match e {
            AgentEvent::Connected(i) => listener.on_connected(i.into()),
            AgentEvent::Clipboard(t) => listener.on_clipboard(t),
            AgentEvent::Disconnected => listener.on_disconnected(),
            AgentEvent::ResolutionResult {
                ok,
                width,
                height,
                message,
            } => listener.on_resolution_result(ok, width, height, message),
            AgentEvent::ScaleResult { ok, percent } => listener.on_scale_result(ok, percent),
            AgentEvent::MountResult {
                ok,
                letter,
                message,
            } => listener.on_mount_result(ok, letter, message),
            AgentEvent::DropResult {
                id,
                ok,
                effect,
                message,
            } => listener.on_drop_result(id, ok, effect, message),
            AgentEvent::Pong(_)
            | AgentEvent::UpdateResult { .. }
            | AgentEvent::Log { .. }
            | AgentEvent::Diagnostics(_)
            | AgentEvent::TransferResult { .. } => {}
        })?;
        Ok(Arc::new(Self { link }))
    }

    /// L'agent s'est-il annoncé depuis la dernière connexion ?
    pub fn is_agent_connected(&self) -> bool {
        self.link.agent_info().is_some()
    }

    pub fn agent_info(&self) -> Option<AgentInfo> {
        self.link.agent_info().map(Into::into)
    }

    pub fn set_clipboard(&self, text: String) -> Result<(), FvError> {
        self.link.set_clipboard(&text).map_err(agent_err)
    }

    pub fn shutdown(&self, reboot: bool) -> Result<(), FvError> {
        self.link.shutdown(reboot).map_err(agent_err)
    }

    pub fn request_resolution(&self, width: u32, height: u32) -> Result<(), FvError> {
        self.link
            .request_resolution(width, height)
            .map_err(agent_err)
    }

    /// Demande la mise à l'échelle de l'affichage de Windows (100, 125, … 200 %).
    pub fn set_display_scale(&self, percent: u32) -> Result<(), FvError> {
        self.link.set_display_scale(percent).map_err(agent_err)
    }

    /// Demande à l'agent de monter le dossier partagé configuré. `false` : rien à monter
    /// (aucun dossier, ou VM lancée sans la redirection SMB : redémarrage nécessaire).
    pub fn mount_share(&self) -> Result<bool, FvError> {
        self.link.mount_share().map_err(agent_err)
    }

    /// Demande à l'agent de démonter le lecteur `letter` (« Z »).
    pub fn unmount_share(&self, letter: String) -> Result<(), FvError> {
        let c = letter.trim().trim_end_matches(':').chars().next();
        let Some(c) = c.filter(|c| c.is_ascii_alphabetic()) else {
            return Err(FvError::InvalidConfig {
                message: format!("lettre de lecteur invalide : « {letter} »"),
            });
        };
        self.link
            .unmount_share(c.to_ascii_uppercase())
            .map_err(agent_err)
    }

    /// Le glisser-déposer est-il possible ? `None` si oui, sinon la raison (texte lisible :
    /// agent absent, Samba absent, VM à redémarrer).
    pub fn drop_unavailable_reason(&self) -> Option<String> {
        self.link.drop_availability().err()
    }

    /// Prépare un dépôt : clone `file_urls` (URL `file://` du Finder ou chemins absolus) dans le
    /// partage de transfert (instantané sur APFS, copie ordinaire sinon). Bloquant : à appeler
    /// hors du fil principal.
    pub fn prepare_drop(&self, file_urls: Vec<String>) -> Result<DropTicket, FvError> {
        let t = self.link.prepare_drop(&file_urls).map_err(agent_err)?;
        Ok(DropTicket {
            id: t.id,
            unc_paths: t.unc_paths,
        })
    }

    /// Demande à l'agent de déposer `paths` au point `(x, y)` de l'écran Windows (pixels du
    /// framebuffer). Réponse : `AgentListener::on_drop_result`.
    pub fn drop_files(
        &self,
        id: String,
        x: i32,
        y: i32,
        paths: Vec<String>,
    ) -> Result<(), FvError> {
        self.link.drop_files(&id, x, y, paths).map_err(agent_err)
    }

    /// Met à jour l'agent invité si son empreinte diffère de l'exécutable embarqué (une seule
    /// tentative par exécutable et par connexion). Bloquant (quelques secondes) : hors du fil
    /// principal.
    pub fn update_agent_if_needed(&self) -> Result<AgentUpdateOutcome, FvError> {
        use fv_core::agent::UpdateCheck;
        let (updated, message) = match self.link.update_agent_if_needed().map_err(agent_err)? {
            UpdateCheck::UpToDate | UpdateCheck::NoExe | UpdateCheck::AlreadyTried => {
                (false, String::new())
            }
            UpdateCheck::Unsupported => (
                false,
                "agent trop ancien pour se mettre à jour seul : lancer Installer.cmd une dernière fois"
                    .to_string(),
            ),
            UpdateCheck::Updated(m) => (true, m),
        };
        Ok(AgentUpdateOutcome { updated, message })
    }

    /// Ferme le lien (aussi fait à la libération de l'objet).
    pub fn close(&self) {
        self.link.close();
    }
}

fn agent_err(e: fv_core::agent::AgentError) -> FvError {
    match e {
        fv_core::agent::AgentError::NotConnected => FvError::NotRunning,
        other => FvError::Io {
            message: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_LOCK;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl AgentListener for Rec {
        fn on_connected(&self, i: AgentInfo) {
            self.0
                .lock()
                .unwrap()
                .push(format!("connected {}", i.hostname));
        }
        fn on_clipboard(&self, t: String) {
            self.0.lock().unwrap().push(format!("clip {t}"));
        }
        fn on_disconnected(&self) {
            self.0.lock().unwrap().push("disc".into());
        }
        fn on_resolution_result(&self, ok: bool, w: u32, h: u32, _: String) {
            self.0.lock().unwrap().push(format!("res {ok} {w}x{h}"));
        }
        fn on_scale_result(&self, ok: bool, p: u32) {
            self.0.lock().unwrap().push(format!("scale {ok} {p}"));
        }
        fn on_mount_result(&self, ok: bool, l: String, _: String) {
            self.0.lock().unwrap().push(format!("mount {ok} {l}"));
        }
        fn on_drop_result(&self, id: String, ok: bool, effect: u32, _: String) {
            self.0
                .lock()
                .unwrap()
                .push(format!("drop {id} {ok} {effect}"));
        }
    }

    #[test]
    fn session_avec_faux_agent() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Chemin court : la limite des sockets Unix est de 104 octets.
        let dir = tempfile::Builder::new()
            .prefix("fa")
            .tempdir_in("/tmp")
            .unwrap();
        std::env::set_var("FV_HOME", dir.path());
        let m = crate::FvManager::new();
        m.create_vm(crate::CreateVmRequest {
            name: "a".into(),
            iso_path: None,
            cpus: 1,
            memory_mib: 512,
            disk_gib: 1,
        })
        .unwrap();
        let sock = dir.path().join("VMs/a.fvm/run/agent.sock");
        std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let rec = Arc::new(Rec::default());
        let s = AgentSession::open("a".into(), rec.clone()).unwrap();
        assert!(matches!(
            AgentSession::open("zz".into(), rec.clone()),
            Err(FvError::NotFound { .. })
        ));
        let (mut c, _) = listener.accept().unwrap();
        let mut buf = [0u8; 256];
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"type\":\"hello\""));
        c.write_all(
            b"{\"v\":1,\"type\":\"hello\",\"agent_version\":\"1\",\"os_version\":\"10\",\"hostname\":\"PC\",\"user\":\"u\"}\n{\"v\":1,\"type\":\"clipboard_changed\",\"text\":\"abc\"}\n",
        )
        .unwrap();
        for _ in 0..100 {
            if rec.0.lock().unwrap().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(*rec.0.lock().unwrap(), ["connected PC", "clip abc"]);
        assert!(s.is_agent_connected());
        s.set_clipboard("x".into()).unwrap();
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("clipboard_set"));
        // Glisser-déposer : indisponible sans redirection SMB (raison lisible), résultat relayé.
        assert!(s.drop_unavailable_reason().is_some());
        assert!(s.prepare_drop(vec!["/tmp".into()]).is_err());
        s.drop_files("ab".into(), 1, 2, vec![r"\\h\s\ab\f".into()])
            .unwrap();
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"type\":\"drop_files\""));
        c.write_all(
            b"{\"v\":1,\"type\":\"drop_result\",\"id\":\"ab\",\"ok\":true,\"effect\":1,\"message\":\"\"}\n",
        )
        .unwrap();
        for _ in 0..100 {
            if rec.0.lock().unwrap().len() >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(rec.0.lock().unwrap()[2], "drop ab true 1");
        s.close();
        assert!(matches!(
            s.set_clipboard("y".into()),
            Err(FvError::NotRunning)
        ));
    }
}
