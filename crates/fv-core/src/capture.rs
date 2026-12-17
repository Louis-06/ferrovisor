//! Capture de trafic (étape 15c) : résolution des cibles et passage des requêtes au démon `fv-netd`.

use std::path::{Path, PathBuf};

pub use fv_net::analyze::{hex_decode, hexdump, TreeNode};
pub use fv_net::capfilter::Filter;
pub use fv_net::capture::{
    clock_text, render_stream, CaptureInfo, CaptureSpec, CaptureTarget, Dir as CaptureDir,
    PacketDetail, PacketPage, PacketRow, StreamChunk, StreamData, Verdict as CaptureVerdict,
    DEFAULT_BUFFER, DEFAULT_SNAPLEN,
};
use fv_net::client::request;
use fv_net::proto::Request;

use crate::{CoreError, Manager};

fn e(s: impl Into<String>) -> CoreError {
    CoreError::Network(s.into())
}

/// Vérifie la syntaxe d'un filtre ; renvoie l'explication (sur trois lignes) en cas d'erreur.
pub fn check_filter(text: &str) -> Result<(), String> {
    Filter::parse(text).map(|_| ()).map_err(|x| x.explain(text))
}

/// Chemin absolu (le démon n'a pas le même dossier courant que l'appelant).
pub fn absolute(p: &Path) -> Result<PathBuf, CoreError> {
    std::path::absolute(p).map_err(|x| e(format!("{} : {x}", p.display())))
}

impl Manager {
    /// Cible d'une capture à partir d'un nom : VM ou réseau (préfixes `vm:` et `net:` pour lever une
    /// ambiguïté). `nic` : numéro de carte à partir de 0, seulement pour une VM.
    pub fn capture_target(&self, name: &str, nic: Option<u32>) -> Result<CaptureTarget, CoreError> {
        let (forced, bare) = match name.split_once(':') {
            Some(("vm", n)) => (Some(true), n),
            Some(("net" | "reseau", n)) => (Some(false), n),
            _ => (None, name),
        };
        let is_net = self.network_list()?.iter().any(|n| n.def.name == bare);
        let is_vm = self.list()?.iter().any(|v| v.config.name == bare);
        let vm = match (forced, is_vm, is_net) {
            (Some(v), _, _) => v,
            (None, true, true) => {
                return Err(e(format!(
                    "« {bare} » est à la fois une VM et un réseau : écrivez `vm:{bare}` ou `net:{bare}`"
                )))
            }
            (None, true, false) => true,
            (None, false, true) => false,
            (None, false, false) => return Err(e(format!("« {bare} » n'est ni une VM ni un réseau"))),
        };
        if vm {
            if !is_vm {
                return Err(CoreError::NotFound(bare.to_string()));
            }
            let nics = self.vm_nics(bare)?;
            if nics.is_empty() {
                return Err(e(format!(
                    "la VM « {bare} » est en réseau « user » historique : migrez-la d'abord (`fvctl network use {bare} partage`)"
                )));
            }
            if let Some(n) = nic {
                if n as usize >= nics.len() {
                    return Err(e(format!(
                        "la VM « {bare} » n'a que {} carte(s)",
                        nics.len()
                    )));
                }
            }
            Ok(CaptureTarget::Vm {
                vm: bare.to_string(),
                nic,
            })
        } else {
            if !is_net {
                return Err(e(format!("réseau « {bare} » inconnu")));
            }
            if nic.is_some() {
                return Err(e("le numéro de carte n'a de sens que pour une VM"));
            }
            Ok(CaptureTarget::Network {
                network: bare.to_string(),
            })
        }
    }

    fn netd<T: serde::de::DeserializeOwned>(&self, r: Request) -> Result<T, CoreError> {
        request(&self.data_home(), r).map_err(e)
    }

    pub fn capture_start(&self, spec: CaptureSpec) -> Result<CaptureInfo, CoreError> {
        let mut spec = spec;
        if let Some(f) = &spec.file {
            spec.file = Some(absolute(Path::new(f))?.to_string_lossy().into_owned());
        }
        if !self.netd_running() {
            return Err(e(
                "le démon réseau ne tourne pas : démarrez d'abord la VM (aucun trafic à capturer)",
            ));
        }
        self.netd(Request::CaptureStart(spec))
    }

    /// Captures en cours et arrêtées dont le tampon est encore lisible (liste vide si le démon est arrêté).
    pub fn capture_list(&self) -> Result<Vec<CaptureInfo>, CoreError> {
        if !self.netd_running() {
            return Ok(vec![]);
        }
        self.netd(Request::CaptureList)
    }

    pub fn capture_stop(&self, id: u32) -> Result<CaptureInfo, CoreError> {
        self.netd(Request::CaptureStop { id })
    }

    pub fn capture_remove(&self, id: u32) -> Result<(), CoreError> {
        self.netd::<serde_json::Value>(Request::CaptureRemove { id })
            .map(|_| ())
    }

    pub fn capture_read(
        &self,
        id: u32,
        after: u64,
        max: u32,
        filter: &str,
    ) -> Result<PacketPage, CoreError> {
        self.netd(Request::CaptureRead {
            id,
            after,
            max,
            filter: filter.to_string(),
        })
    }

    pub fn capture_packet(&self, id: u32, seq: u64) -> Result<PacketDetail, CoreError> {
        self.netd(Request::CapturePacket { id, seq })
    }

    pub fn capture_follow(&self, id: u32, seq: u64) -> Result<StreamData, CoreError> {
        self.netd(Request::CaptureFollow { id, seq })
    }

    /// Écrit le tampon (filtré par `filter`) dans un fichier pcapng ; renvoie le nombre de paquets.
    pub fn capture_export(
        &self,
        id: u32,
        path: &Path,
        filter: &str,
        overwrite: bool,
    ) -> Result<u64, CoreError> {
        #[derive(serde::Deserialize)]
        struct R {
            packets: u64,
        }
        let path = absolute(path)?.to_string_lossy().into_owned();
        Ok(self
            .netd::<R>(Request::CaptureExport {
                id,
                path,
                filter: filter.to_string(),
                overwrite,
            })?
            .packets)
    }
}
