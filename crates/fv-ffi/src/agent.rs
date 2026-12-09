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
}

impl From<CoreInfo> for AgentInfo {
    fn from(i: CoreInfo) -> Self {
        Self {
            agent_version: i.agent_version,
            os_version: i.os_version,
            hostname: i.hostname,
            user: i.user,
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
            AgentEvent::Pong(_) | AgentEvent::Log { .. } | AgentEvent::Diagnostics(_) => {}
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
        s.close();
        assert!(matches!(
            s.set_clipboard("y".into()),
            Err(FvError::NotRunning)
        ));
    }
}
