//! Périphérique virtio-fs (type 26, étape 19e) : dossiers partagés des invités Linux, sans Samba ni
//! `virtiofsd`. Spécification virtio 1.2, § 5.11.
//!
//! - Configuration : `tag[36]` (texte UTF-8 complété par des NUL) puis `num_request_queues` (u32).
//! - Files : 0 = `hiprio` (les `FORGET` et `INTERRUPT`), 1.. = files de requêtes (une seule ici).
//! - Chaque requête est une chaîne : tampons lisibles (`fuse_in_header`, arguments, données
//!   d'écriture) puis tampons inscriptibles (`fuse_out_header`, corps de la réponse, données lues).
//!   Le serveur FUSE (`fuse_server.rs`) fait le travail ; ici, seulement le transport, avec une
//!   lecture bornée des descripteurs de l'invité (jamais fiables).
//!
//! Le noyau de l'invité monte avec `mount -t virtiofs <tag> <point>`.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, Weak};

use super::fuse_server::{FsConfig, FuseServer, MAX_REQUEST};
use super::virtio::{Chain, Io, VirtioBackend, VirtioCore, VirtioPci};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::snap::{self, SnapReader, SnapResult, SnapWriter};

/// Type de périphérique virtio pour le système de fichiers partagé.
pub const DEVICE_TYPE_FS: u16 = 26;
/// Taille du champ `tag` de la configuration.
pub const TAG_LEN: usize = 36;
const HIPRIO: usize = 0;
const REQUEST: usize = 1;

/// Un dossier partagé demandé en ligne de commande : `--share tag=dossier[,ro][,uid=N][,gid=N]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareSpec {
    pub tag: String,
    pub path: PathBuf,
    pub readonly: bool,
    pub uid: u32,
    pub gid: u32,
}

impl ShareSpec {
    /// Analyse `tag=dossier[,ro][,uid=N][,gid=N]`. Les options se lisent depuis la fin : une
    /// virgule dans le chemin du dossier reste donc possible.
    pub fn parse(s: &str) -> Result<Self, String> {
        let (tag, mut rest) = s
            .split_once('=')
            .ok_or_else(|| format!("--share « {s} » : attendu tag=dossier[,ro]"))?;
        check_tag(tag)?;
        let (mut readonly, mut uid, mut gid) = (false, 1000u32, 1000u32);
        #[allow(clippy::while_let_loop)]
        loop {
            let Some((head, last)) = rest.rsplit_once(',') else {
                break;
            };
            if last == "ro" {
                readonly = true;
            } else if last == "rw" {
                readonly = false;
            } else if let Some(v) = last.strip_prefix("uid=") {
                uid = v
                    .parse()
                    .map_err(|_| format!("--share : uid « {v} » invalide"))?;
            } else if let Some(v) = last.strip_prefix("gid=") {
                gid = v
                    .parse()
                    .map_err(|_| format!("--share : gid « {v} » invalide"))?;
            } else {
                break;
            }
            rest = head;
        }
        if rest.is_empty() {
            return Err("--share : dossier vide".into());
        }
        Ok(Self {
            tag: tag.to_string(),
            path: PathBuf::from(rest),
            readonly,
            uid,
            gid,
        })
    }

    /// Texte équivalent, pour la ligne de commande de `fv-vmm`.
    pub fn to_arg(&self) -> String {
        format!(
            "{}={}{},uid={},gid={}",
            self.tag,
            self.path.display(),
            if self.readonly { ",ro" } else { "" },
            self.uid,
            self.gid
        )
    }
}

/// Étiquette valable : 1 à 36 octets, ASCII visible, sans `=`, `,` ni `/`.
pub fn check_tag(tag: &str) -> Result<(), String> {
    if tag.is_empty() || tag.len() > TAG_LEN {
        return Err(format!(
            "étiquette « {tag} » : 1 à {TAG_LEN} octets attendus"
        ));
    }
    if !tag
        .bytes()
        .all(|b| b.is_ascii_graphic() && b != b'=' && b != b',' && b != b'/')
    {
        return Err(format!("étiquette « {tag} » : caractères non permis"));
    }
    Ok(())
}

/// Requêtes prises en une fois par le fil de travail.
const BATCH: usize = 16;

/// Requête en cours : file, chaîne, demande, place pour la réponse.
struct Job {
    q: usize,
    chain: Chain,
    req: Vec<u8>,
    room: usize,
}

#[derive(Default)]
struct Desk {
    /// L'invité a signalé des requêtes.
    kick: bool,
    quit: bool,
    /// Nombre de requêtes que `poll` peut retirer des files.
    want: usize,
    jobs: Vec<Job>,
    done: Vec<(Job, Option<Vec<u8>>)>,
    /// Change à chaque réinitialisation : les réponses d'avant ne vont pas dans les files d'après.
    epoch: u64,
}

/// Fil de travail : une opération lente du Mac (fichier iCloud à télécharger, volume réseau) ne doit pas
/// arrêter le processeur virtuel qui l'a demandée, ni tous ceux qui attendent le bus PCI.
#[derive(Default)]
struct Shelf {
    desk: Mutex<Desk>,
    wake: Condvar,
}

impl Shelf {
    fn kick(&self) {
        self.desk.lock().unwrap().kick = true;
        self.wake.notify_one();
    }
}

pub struct VirtioFs {
    cfg: [u8; TAG_LEN + 4],
    server: Arc<Mutex<FuseServer>>,
    /// Absent dans les tests : les requêtes sont alors servies sur place.
    worker: Option<Arc<Shelf>>,
}

impl Drop for VirtioFs {
    fn drop(&mut self) {
        // Pas d'attente : le dernier exemplaire peut être détruit par le fil lui-même.
        if let Some(w) = &self.worker {
            w.desk.lock().unwrap().quit = true;
            w.wake.notify_one();
        }
    }
}

fn work(shelf: &Shelf, server: &Mutex<FuseServer>, core: &Weak<Mutex<VirtioCore>>) {
    loop {
        {
            let mut d = shelf.desk.lock().unwrap();
            while !d.kick && !d.quit {
                d = shelf.wake.wait(d).unwrap();
            }
            if d.quit {
                return;
            }
            d.kick = false;
        }
        loop {
            // Du retrait à la réponse d'un seul tenant : un instantané ne doit pas perdre de requête.
            let _gate = snap::gate().enter();
            let Some(core) = core.upgrade() else { return };
            shelf.desk.lock().unwrap().want = BATCH;
            core.lock().unwrap().poll();
            let (jobs, epoch) = {
                let mut d = shelf.desk.lock().unwrap();
                d.want = 0;
                (std::mem::take(&mut d.jobs), d.epoch)
            };
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                let reply = server.lock().unwrap().handle(&job.req, job.room);
                let mut d = shelf.desk.lock().unwrap();
                if d.epoch == epoch {
                    d.done.push((job, reply));
                }
            }
            core.lock().unwrap().poll();
        }
    }
}

impl VirtioFs {
    pub fn new(tag: &str, server: FuseServer) -> Result<Self, String> {
        check_tag(tag)?;
        let mut cfg = [0u8; TAG_LEN + 4];
        cfg[..tag.len()].copy_from_slice(tag.as_bytes());
        cfg[TAG_LEN..].copy_from_slice(&1u32.to_le_bytes());
        Ok(Self {
            cfg,
            server: Arc::new(Mutex::new(server)),
            worker: None,
        })
    }

    /// Traite une chaîne : lit la requête (bornée), exécute, écrit la réponse, rend la chaîne.
    fn serve(&mut self, io: &mut Io, q: usize) {
        while let Some(chain) = io.pop(q) {
            let req = io.read_chain_max(&chain, MAX_REQUEST);
            let room = chain.writable_len();
            let written = match self.server.lock().unwrap().handle(&req, room) {
                Some(reply) => io.write_chain(&chain, &reply),
                None => 0,
            };
            io.complete(q, &chain, written as u32);
        }
    }
}

impl VirtioBackend for VirtioFs {
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> usize {
        2
    }
    fn config_read(&self, off: u64, size: usize) -> u64 {
        let mut v = 0u64;
        for i in 0..size.min(8) {
            let b = usize::try_from(off)
                .ok()
                .and_then(|o| o.checked_add(i))
                .and_then(|p| self.cfg.get(p))
                .copied()
                .unwrap_or(0);
            v |= u64::from(b) << (8 * i);
        }
        v
    }
    fn notify(&mut self, io: &mut Io, q: usize) {
        match &self.worker {
            Some(w) => w.kick(),
            None if q == HIPRIO || q == REQUEST => self.serve(io, q),
            None => {}
        }
    }
    /// Appelé par le fil de travail : rend les réponses prêtes, retire les requêtes suivantes.
    fn poll(&mut self, io: &mut Io) {
        let Some(w) = &self.worker else { return };
        let mut d = w.desk.lock().unwrap();
        for (job, reply) in std::mem::take(&mut d.done) {
            let n = reply.map_or(0, |r| io.write_chain(&job.chain, &r));
            io.complete(job.q, &job.chain, n as u32);
        }
        for q in [HIPRIO, REQUEST] {
            while d.want > 0 {
                let Some(chain) = io.pop(q) else { break };
                d.want -= 1;
                let req = io.read_chain_max(&chain, MAX_REQUEST);
                let room = chain.writable_len();
                d.jobs.push(Job {
                    q,
                    chain,
                    req,
                    room,
                });
            }
        }
    }
    fn reset(&mut self) {
        if let Some(w) = &self.worker {
            let mut d = w.desk.lock().unwrap();
            d.epoch += 1;
            d.done.clear();
            d.jobs.clear();
        }
        self.server.lock().unwrap().reset();
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn save_state(&self, w: &mut SnapWriter) {
        self.server.lock().unwrap().save_state(w);
    }
    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        self.server.lock().unwrap().load_state(r)?;
        // Des requêtes peuvent attendre dans les files enregistrées.
        if let Some(w) = &self.worker {
            w.kick();
        }
        Ok(())
    }
}

/// Construit un périphérique PCI virtio-fs pour `spec`.
pub fn new_virtio_fs(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    spec: &ShareSpec,
) -> Result<VirtioPci, String> {
    let server = FuseServer::new(
        &spec.path,
        FsConfig {
            readonly: spec.readonly,
            uid: spec.uid,
            gid: spec.gid,
        },
    )
    .map_err(|e| format!("dossier partagé {} : {e}", spec.path.display()))?;
    let mut dev = VirtioFs::new(&spec.tag, server)?;
    let shelf = Arc::new(Shelf::default());
    dev.worker = Some(shelf.clone());
    let server = dev.server.clone();
    let (pci, core) = VirtioPci::new(
        DEVICE_TYPE_FS,
        0x01_8000,
        VirtioCore::new(mem, irq, Box::new(dev)).with_msix(msi),
    );
    let core = Arc::downgrade(&core.0);
    std::thread::Builder::new()
        .name("virtio-fs".into())
        .spawn(move || work(&shelf, &server, &core))
        .map_err(|e| format!("fil des dossiers partagés : {e}"))?;
    Ok(pci)
}

#[cfg(test)]
mod tests;
