//! Client de l'assistant réseau : utilisé par `fv-netd`, `fvctl`, l'app (via `fv-core`) et les
//! tests.

use std::fmt;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fv_helper_common::sock::{connect_trusted, TrustError};
use serde::Serialize;

use crate::codeid::CdHash;
use crate::wire::{recv_line, send_line};
use crate::{
    Answer, HelperIface, LinkInfo, Request, Response, BINARY_PATH, HELPER_VERSION, PLIST_PATH,
    PROTOCOL_VERSION,
};

/// Délai des requêtes simples.
const QUICK_TIMEOUT: Duration = Duration::from_secs(8);
/// Délai d'une ouverture (démarrage de vmnet : jusqu'à 10 s côté assistant).
const OPEN_TIMEOUT: Duration = Duration::from_secs(25);
/// Tampons des sockets de relais : plusieurs rafales de trames.
const SOCK_BUF: libc::c_int = 4 * 1024 * 1024;

#[derive(Debug)]
pub enum ClientError {
    /// Le socket n'existe pas : assistant non installé ou arrêté.
    Unreachable(String),
    /// Le socket ou son dossier n'appartient pas à la bonne personne : on ne parle pas.
    Untrusted(String),
    /// Réponse illisible ou incohérente.
    Protocol(String),
    /// L'assistant a refusé (politique, appelant, vmnet…).
    Refused(String),
    Io(std::io::Error),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(m) => write!(f, "assistant réseau injoignable : {m}"),
            Self::Untrusted(m) => write!(f, "assistant réseau non fiable : {m}"),
            Self::Protocol(m) => write!(f, "assistant réseau : réponse invalide ({m})"),
            Self::Refused(m) => write!(f, "{m}"),
            Self::Io(e) => write!(f, "assistant réseau : {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<TrustError> for ClientError {
    fn from(e: TrustError) -> Self {
        match e {
            TrustError::Unreachable(m) => Self::Unreachable(m),
            TrustError::Untrusted(m) => Self::Untrusted(m),
            TrustError::Io(e) => Self::Io(e),
        }
    }
}

/// Interface ouverte : le bout du socket de données à garder, et ce que l'assistant en dit.
#[derive(Debug)]
pub struct Opened {
    pub info: LinkInfo,
    /// Une trame Ethernet par datagramme. La fermer referme l'interface côté assistant.
    pub sock: UnixDatagram,
}

pub struct HelperClient {
    path: PathBuf,
    expected_server_uid: u32,
}

fn set_bufs(fd: i32) {
    for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        // SAFETY: option entière sur un descripteur valide.
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                (&SOCK_BUF as *const libc::c_int).cast(),
                4,
            );
        }
    }
}

impl HelperClient {
    /// Client de l'assistant installé (socket système, serveur root).
    pub fn system() -> Self {
        // Essais sans root : `FV_NET_HELPER_TEST_SOCKET` désigne le socket d'un assistant lancé
        // par l'utilisateur lui-même (il doit alors être servi par ce même uid). Ne donne aucun
        // pouvoir : l'assistant, lui, vérifie toujours l'appelant et refuse selon sa politique.
        if let Some(p) = std::env::var_os("FV_NET_HELPER_TEST_SOCKET") {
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

    fn call(
        &self,
        req: &Request,
        fd: Option<&OwnedFd>,
        timeout: Duration,
    ) -> Result<Response, ClientError> {
        let s = connect_trusted(&self.path, self.expected_server_uid)?;
        let line = serde_json::to_string(req).map_err(|e| ClientError::Protocol(e.to_string()))?;
        send_line(s.as_raw_fd(), &line, fd.map(AsRawFd::as_raw_fd)).map_err(ClientError::Io)?;
        let recv = || -> Result<Response, ClientError> {
            let (resp, fds) = recv_line(s.as_raw_fd(), timeout).map_err(ClientError::Io)?;
            drop(fds);
            serde_json::from_slice(&resp).map_err(|e| ClientError::Protocol(e.to_string()))
        };
        let mut r = recv()?;
        // Un assistant d'avant la version 0.2 répond tout de suite, sans défi.
        if let Some(answer) = r.challenge.take() {
            let line = serde_json::to_string(&Answer { answer })
                .map_err(|e| ClientError::Protocol(e.to_string()))?;
            send_line(s.as_raw_fd(), &line, None).map_err(ClientError::Io)?;
            r = recv()?;
        }
        if r.ok {
            Ok(r)
        } else {
            Err(ClientError::Refused(
                r.error
                    .unwrap_or_else(|| "refusé par l'assistant réseau".into()),
            ))
        }
    }

    /// Version de l'assistant, du protocole, et état de son bac à sable.
    pub fn hello(&self) -> Result<Hello, ClientError> {
        let r = self.call(&Request::Hello {}, None, QUICK_TIMEOUT)?;
        Ok(Hello {
            version: r.version.unwrap_or_default(),
            proto: r.proto.unwrap_or(0),
            sandboxed: r.sandboxed.unwrap_or(false),
            client: r.client.and_then(|c| c.parse().ok()),
        })
    }

    pub fn interfaces(&self) -> Result<Vec<HelperIface>, ClientError> {
        Ok(self
            .call(&Request::Interfaces {}, None, QUICK_TIMEOUT)?
            .interfaces
            .unwrap_or_default())
    }

    pub fn links(&self) -> Result<Vec<LinkInfo>, ClientError> {
        Ok(self
            .call(&Request::Links {}, None, QUICK_TIMEOUT)?
            .links
            .unwrap_or_default())
    }

    pub fn close(&self, id: &str) -> Result<(), ClientError> {
        self.call(&Request::Close { id: id.into() }, None, QUICK_TIMEOUT)
            .map(|_| ())
    }

    fn open(&self, req: &Request) -> Result<Opened, ClientError> {
        let (mine, theirs) = UnixDatagram::pair().map_err(ClientError::Io)?;
        set_bufs(mine.as_raw_fd());
        set_bufs(theirs.as_raw_fd());
        let theirs: OwnedFd = theirs.into();
        let r = self.call(req, Some(&theirs), OPEN_TIMEOUT)?;
        drop(theirs);
        let info = r
            .link
            .ok_or_else(|| ClientError::Protocol("description de l'interface absente".into()))?;
        Ok(Opened { info, sock: mine })
    }

    /// Ouvre un pont sur `interface`.
    pub fn open_bridge(
        &self,
        interface: &str,
        bpf_fallback: bool,
        label: &str,
    ) -> Result<Opened, ClientError> {
        self.open(&Request::OpenBridge {
            interface: interface.into(),
            bpf_fallback,
            label: label.into(),
        })
    }

    /// Ouvre une interface « hôte seul ».
    pub fn open_host_only(&self, subnet: Option<&str>, label: &str) -> Result<Opened, ClientError> {
        self.open(&Request::OpenHostOnly {
            subnet: subnet.map(str::to_string),
            label: label.into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub version: String,
    pub proto: u32,
    pub sandboxed: bool,
    /// Programme autorisé à ouvrir une interface.
    pub client: Option<CdHash>,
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
    /// Bonne version, mais installé pour un autre `fv-netd` : l'app a été mise à jour depuis.
    OtherClient {
        version: String,
    },
    Ready {
        version: String,
        sandboxed: bool,
    },
}

impl HelperState {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Phrase pour `fvctl` et l'app.
    pub fn describe(&self) -> String {
        match self {
            Self::NotInstalled => {
                "assistant réseau non installé".into()
            }
            Self::NotRunning { detail } => {
                format!("assistant réseau installé mais injoignable : {detail}")
            }
            Self::Outdated {
                installed,
                expected,
            } => format!(
                "assistant réseau en version {installed}, {expected} attendue : à réinstaller"
            ),
            Self::OtherClient { .. } => {
                "assistant réseau à réautoriser : il n'accepte que la version de Ferrovisor avec laquelle il a été \
                 installé, et l'app a changé depuis"
                    .into()
            }
            Self::Ready { version, sandboxed } => format!(
                "assistant réseau installé et prêt (version {version}, {})",
                if *sandboxed {
                    "bac à sable actif"
                } else {
                    "SANS bac à sable"
                }
            ),
        }
    }
}

/// Sonde l'assistant système. `netd` : empreinte du `fv-netd` de cette copie de Ferrovisor, si elle est lisible.
pub fn probe(netd: Option<CdHash>) -> HelperState {
    probe_with(
        &HelperClient::system(),
        Path::new(BINARY_PATH),
        Path::new(PLIST_PATH),
        netd,
    )
}

pub fn probe_with(
    client: &HelperClient,
    binary: &Path,
    plist: &Path,
    netd: Option<CdHash>,
) -> HelperState {
    match client.hello() {
        Ok(h)
            if h.version == HELPER_VERSION
                && h.proto == PROTOCOL_VERSION
                && netd.is_some()
                && h.client != netd =>
        {
            HelperState::OtherClient { version: h.version }
        }
        Ok(h) if h.version == HELPER_VERSION && h.proto == PROTOCOL_VERSION => HelperState::Ready {
            version: h.version,
            sandboxed: h.sandboxed,
        },
        Ok(h) => HelperState::Outdated {
            installed: h.version,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etat_sans_assistant() {
        let d = tempfile::tempdir().unwrap();
        let c = HelperClient::new(d.path().join("absent/x.sock"), 0);
        let s = probe_with(&c, &d.path().join("bin"), &d.path().join("plist"), None);
        assert_eq!(s, HelperState::NotInstalled);
        assert!(s.describe().contains("non installé"));
        // binaire présent mais socket absent : installé mais injoignable
        std::fs::write(d.path().join("bin"), b"x").unwrap();
        assert!(matches!(
            probe_with(&c, &d.path().join("bin"), &d.path().join("plist"), None),
            HelperState::NotRunning { .. }
        ));
    }
}
