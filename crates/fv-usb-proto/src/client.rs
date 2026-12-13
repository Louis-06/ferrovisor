//! Client de l'assistant USB : utilisé par `fvctl`, l'app (via `fv-core`) et les tests.

use std::fmt;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::wire::{peer_ids, recv_line, send_line};
use crate::{
    HelperDevice, HelperSession, Request, Response, BINARY_PATH, HELPER_VERSION, PLIST_PATH,
    PROTOCOL_VERSION,
};

/// Délai d'une requête (une capture inclut le détachement du pilote et la réénumération).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Délai d'un diagnostic (réénumérations, attente de la restitution à macOS).
const DIAGNOSE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum ClientError {
    /// Le socket n'existe pas : assistant non installé ou arrêté.
    Unreachable(String),
    /// Le socket ou son dossier n'appartient pas à la bonne personne : on ne parle pas.
    Untrusted(String),
    /// Réponse illisible ou incohérente.
    Protocol(String),
    /// L'assistant a refusé (politique, appelant, appareil absent…).
    Refused(String),
    Io(std::io::Error),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(m) => write!(f, "assistant USB injoignable : {m}"),
            Self::Untrusted(m) => write!(f, "assistant USB non fiable : {m}"),
            Self::Protocol(m) => write!(f, "assistant USB : réponse invalide ({m})"),
            Self::Refused(m) => write!(f, "{m}"),
            Self::Io(e) => write!(f, "assistant USB : {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Capture réussie : l'extrémité de la `socketpair` à donner à QEMU.
#[derive(Debug)]
pub struct Capture {
    pub id: String,
    pub qemu_end: OwnedFd,
}

pub struct HelperClient {
    path: PathBuf,
    expected_server_uid: u32,
}

impl HelperClient {
    /// Client de l'assistant installé (socket système, serveur root).
    pub fn system() -> Self {
        // Essais sans root : `FV_USB_HELPER_TEST_SOCKET` désigne le socket d'un assistant lancé
        // par l'utilisateur lui-même (il doit alors être servi par ce même uid). Ne donne aucun
        // pouvoir : l'assistant, lui, vérifie toujours l'appelant et refuse selon sa politique.
        if let Some(p) = std::env::var_os("FV_USB_HELPER_TEST_SOCKET") {
            // SAFETY: geteuid n'a aucun effet de bord.
            return Self::new(PathBuf::from(p), unsafe { libc::geteuid() });
        }
        Self::new(crate::socket_path(), 0)
    }

    /// `expected_server_uid` : uid du processus qui doit répondre (0 en production ; l'uid de
    /// l'utilisateur pour les essais sans root).
    pub fn new(path: PathBuf, expected_server_uid: u32) -> Self {
        Self {
            path,
            expected_server_uid,
        }
    }

    fn connect(&self) -> Result<UnixStream, ClientError> {
        let dir = self.path.parent().unwrap_or_else(|| Path::new("/"));
        // Le dossier doit appartenir au serveur attendu et ne pas être modifiable par d'autres :
        // sinon un processus de l'utilisateur pourrait y déposer un faux socket.
        let md = std::fs::symlink_metadata(dir)
            .map_err(|e| ClientError::Unreachable(format!("{} : {e}", dir.display())))?;
        if !md.is_dir() || md.uid() != self.expected_server_uid || md.mode() & 0o022 != 0 {
            return Err(ClientError::Untrusted(format!(
                "le dossier {} n'appartient pas à l'assistant ou est modifiable par d'autres",
                dir.display()
            )));
        }
        let sm = std::fs::symlink_metadata(&self.path)
            .map_err(|e| ClientError::Unreachable(format!("{} : {e}", self.path.display())))?;
        if sm.file_type().is_symlink() {
            return Err(ClientError::Untrusted("le socket est un lien".into()));
        }
        let s = UnixStream::connect(&self.path)
            .map_err(|e| ClientError::Unreachable(format!("{} : {e}", self.path.display())))?;
        // Le processus en face doit être le serveur attendu (root en production).
        let (uid, _) = peer_ids(s.as_raw_fd()).map_err(ClientError::Io)?;
        if uid != self.expected_server_uid {
            return Err(ClientError::Untrusted(format!(
                "le socket est servi par l'uid {uid}, pas {}",
                self.expected_server_uid
            )));
        }
        Ok(s)
    }

    fn call(&self, req: &Request, fd: Option<&OwnedFd>) -> Result<Response, ClientError> {
        self.call_timeout(req, fd, REQUEST_TIMEOUT)
    }

    fn call_timeout(
        &self,
        req: &Request,
        fd: Option<&OwnedFd>,
        timeout: Duration,
    ) -> Result<Response, ClientError> {
        let s = self.connect()?;
        let line = serde_json::to_string(req).map_err(|e| ClientError::Protocol(e.to_string()))?;
        send_line(s.as_raw_fd(), &line, fd.map(AsRawFd::as_raw_fd)).map_err(ClientError::Io)?;
        let (resp, fds) = recv_line(s.as_raw_fd(), timeout).map_err(ClientError::Io)?;
        drop(fds);
        let r: Response =
            serde_json::from_slice(&resp).map_err(|e| ClientError::Protocol(e.to_string()))?;
        if r.ok {
            Ok(r)
        } else {
            Err(ClientError::Refused(
                r.error
                    .unwrap_or_else(|| "refusé par l'assistant USB".into()),
            ))
        }
    }

    /// Version de l'assistant et du protocole.
    pub fn hello(&self) -> Result<(String, u32), ClientError> {
        let r = self.call(&Request::Hello {}, None)?;
        Ok((r.version.unwrap_or_default(), r.proto.unwrap_or(0)))
    }

    pub fn list(&self) -> Result<Vec<HelperDevice>, ClientError> {
        Ok(self
            .call(&Request::List {}, None)?
            .devices
            .unwrap_or_default())
    }

    pub fn sessions(&self) -> Result<Vec<HelperSession>, ClientError> {
        Ok(self
            .call(&Request::Sessions {}, None)?
            .sessions
            .unwrap_or_default())
    }

    /// Diagnostic d'un appareil : lignes du rapport de l'assistant.
    pub fn diagnose(
        &self,
        vid: u16,
        pid: u16,
        bus: u8,
        ports: &[u8],
    ) -> Result<Vec<String>, ClientError> {
        let req = Request::Diagnose {
            vid,
            pid,
            bus,
            ports: ports.to_vec(),
        };
        Ok(self
            .call_timeout(&req, None, DIAGNOSE_TIMEOUT)?
            .report
            .unwrap_or_default())
    }

    pub fn release(&self, id: &str) -> Result<(), ClientError> {
        self.call(&Request::Release { id: id.into() }, None)
            .map(|_| ())
    }

    /// Capture un appareil. Le client crée une `socketpair`, envoie une extrémité à l'assistant
    /// et renvoie l'autre : à donner à QEMU (`getfd` + `chardev-add`). La capture dure tant que
    /// l'une des extrémités est ouverte : si QEMU meurt, l'assistant le voit et relâche seul.
    pub fn capture(
        &self,
        vid: u16,
        pid: u16,
        bus: u8,
        ports: &[u8],
        vm: &str,
    ) -> Result<Capture, ClientError> {
        let (mine, theirs) = UnixStream::pair().map_err(ClientError::Io)?;
        let theirs: OwnedFd = theirs.into();
        let req = Request::Capture {
            vid,
            pid,
            bus,
            ports: ports.to_vec(),
            vm: vm.into(),
        };
        let r = self.call(&req, Some(&theirs))?;
        drop(theirs);
        let id =
            r.id.ok_or_else(|| ClientError::Protocol("identifiant de capture absent".into()))?;
        Ok(Capture {
            id,
            qemu_end: mine.into(),
        })
    }
}

/// État de l'assistant installé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HelperState {
    /// Ni binaire ni plist installés.
    NotInstalled,
    /// Installé mais ne répond pas (arrêté, plantage, mauvais propriétaire).
    NotRunning {
        detail: String,
    },
    /// Répond mais d'une autre version que celle de Ferrovisor : mise à jour nécessaire.
    Outdated {
        installed: String,
        expected: String,
    },
    Ready {
        version: String,
    },
}

impl HelperState {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Phrase pour `fvctl doctor` et l'app.
    pub fn describe(&self) -> String {
        match self {
            Self::NotInstalled => "non installé (sudo scripts/install-usb-helper.sh)".into(),
            Self::NotRunning { detail } => format!("installé mais injoignable : {detail}"),
            Self::Outdated {
                installed,
                expected,
            } => format!(
                "version {installed} installée, {expected} attendue : relancer \
                 sudo scripts/install-usb-helper.sh"
            ),
            Self::Ready { version } => format!("installé et prêt (version {version})"),
        }
    }
}

/// Sonde l'assistant système.
pub fn probe() -> HelperState {
    probe_with(
        &HelperClient::system(),
        Path::new(BINARY_PATH),
        Path::new(PLIST_PATH),
    )
}

pub fn probe_with(client: &HelperClient, binary: &Path, plist: &Path) -> HelperState {
    match client.hello() {
        Ok((v, proto)) if v == HELPER_VERSION && proto == PROTOCOL_VERSION => {
            HelperState::Ready { version: v }
        }
        Ok((v, _)) => HelperState::Outdated {
            installed: v,
            expected: HELPER_VERSION.into(),
        },
        Err(e) => {
            if !binary.exists() && !plist.exists() {
                HelperState::NotInstalled
            } else {
                HelperState::NotRunning {
                    detail: e.to_string(),
                }
            }
        }
    }
}
