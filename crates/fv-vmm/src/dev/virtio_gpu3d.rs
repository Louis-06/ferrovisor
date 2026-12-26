//! virtio-gpu 3D (jalon 10h) : contextes Venus (Vulkan) et Neptune (Direct3D 11) du moteur
//! `virglrenderer`, blobs mappés dans la région de mémoire partagée (BAR « hostmem »), clôtures
//! par contexte et présentation de l'écran par copie du blob de scanout.
//!
//! Même découpage que `virtio-gpu-virgl.c` de QEMU, avec ces différences :
//!
//! * pas de moteur GL (`VIRGL_RENDERER_NO_VIRGL`) : seuls les capsets Venus et Neptune existent,
//!   les ressources 2D classiques (écran UEFI, premières images du pilote) restent dans notre code 2D ;
//! * **un fil de travail unique** possède l'état 2D, la table des ressources et tous les appels à la
//!   bibliothèque. Le transport (fil du vCPU) ne fait que retirer les chaînes de la file de commandes
//!   et les transmettre ; les réponses reviennent par une liste de complétions que le transport rend à
//!   l'invité (`VirtioBackend::poll`). Les commandes sont donc exécutées dans l'ordre, et celles qui
//!   portent une clôture ne répondent qu'à son retrait ;
//! * le scanout d'un blob (mémoire partagée remplie par le GPU Metal) est copié vers l'image
//!   présentée au serveur VNC, toutes les 16 ms tant qu'il est actif et seulement si son contenu a
//!   changé (équivalent du correctif `qemu-fv-scanout.patch`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::direct::{direct, Desc};

use super::gpu_blt::{self, Blt, SharedMap};
use super::pixels::Pixels;
use super::scanout::{BlobScanout, Presenter, ScanMap, SyncPage};
use super::virtio::{BarHook, Chain, Io, VirtioBackend, VirtioCore, VirtioPci};
use super::virtio_gpu::{
    format_layout, GpuHandle, Hdr, Shared, VirtioGpu, FLAG_FENCE, FLAG_INFO_RING_IDX, HDR_LEN,
    MAX_SIZE, RESP_ERR_INVALID_CONTEXT_ID, RESP_ERR_INVALID_PARAMETER,
    RESP_ERR_INVALID_RESOURCE_ID, RESP_ERR_OUT_OF_MEMORY, RESP_ERR_UNSPEC, RESP_OK_NODATA,
};
use super::virtio_gpu_gl::{
    ctx_id_valid, global_fence_retires, parse_attach_backing, parse_create_3d, parse_set_scanout,
    parse_transfer, CmdRing, GlTable,
};
use crate::bus::IrqLine;
use crate::glproc::Engine;
use crate::hostmem::{HostMem, Mapper};
use crate::mem::{GuestMemory, PAGE};
use crate::msi::MsiSink;
use crate::virgl::{self, CreateBlobArgs, FenceEvent, VBox};

// Commandes (virtio_gpu.h).
const CMD_RESOURCE_CREATE_2D: u32 = 0x101;
const CMD_RESOURCE_UNREF: u32 = 0x102;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x105;
const CMD_SET_SCANOUT: u32 = 0x103;
const CMD_RESOURCE_FLUSH: u32 = 0x104;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x106;
const CMD_RESOURCE_DETACH_BACKING: u32 = 0x107;
const CMD_GET_CAPSET_INFO: u32 = 0x108;
const CMD_GET_CAPSET: u32 = 0x109;
const CMD_CTX_CREATE: u32 = 0x200;
const CMD_CTX_DESTROY: u32 = 0x201;
const CMD_CTX_ATTACH_RESOURCE: u32 = 0x202;
const CMD_CTX_DETACH_RESOURCE: u32 = 0x203;
const CMD_RESOURCE_CREATE_3D: u32 = 0x204;
const CMD_TRANSFER_TO_HOST_3D: u32 = 0x205;
const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x206;
const CMD_SUBMIT_3D: u32 = 0x207;
const CMD_RESOURCE_MAP_BLOB: u32 = 0x208;
const CMD_RESOURCE_UNMAP_BLOB: u32 = 0x209;
const CMD_RESOURCE_CREATE_BLOB: u32 = 0x10c;
const CMD_SET_SCANOUT_BLOB: u32 = 0x10d;
// Réponses.
const RESP_OK_CAPSET_INFO: u32 = 0x1102;
const RESP_OK_CAPSET: u32 = 0x1103;
const RESP_OK_MAP_INFO: u32 = 0x1106;

// Fonctions du périphérique (bits).
const F_VIRGL: u64 = 1 << 0;
const F_EDID: u64 = 1 << 1;
const F_RESOURCE_BLOB: u64 = 1 << 3;
const F_CONTEXT_INIT: u64 = 1 << 4;
const F_BLOB_ALIGNMENT: u64 = 1 << 5;

/// Identifiant de mémoire partagée de la fenêtre visible de l'hôte.
pub const SHM_ID_HOST_VISIBLE: u8 = 1;
/// BAR de la fenêtre hostmem (le transport virtio est dans le BAR 4).
pub const HOSTMEM_BAR: usize = 2;
/// Taille par défaut de la fenêtre hostmem (comme `hostmem=4G` sous QEMU).
pub const DEFAULT_HOSTMEM: u64 = 4 << 30;
/// Période de recopie du blob de scanout.
const REFRESH: Duration = Duration::from_millis(16);
/// Lignes du journal de commandes copiées dans le journal de la machine à un blocage.
const DUMP_LINES: usize = 300;
/// Période d'interrogation des clôtures tant qu'il en reste d'en attente.
const FENCE_POLL: Duration = Duration::from_millis(2);
/// Période rapide, tant que la dernière clôture date de moins de `FAST_WINDOW`.
const FENCE_POLL_FAST: Duration = Duration::from_micros(100);
const FAST_WINDOW: Duration = Duration::from_millis(20);
/// Plafond d'une soumission (garde-fou ; `VIRTIO_GPU_MAX_CMD_SUBMIT_SIZE` de QEMU).
const MAX_SUBMIT: usize = 64 << 20;
/// Taille maximale d'un blob et nombre maximal de blobs par machine (bornes sur l'invité).
const MAX_BLOB_SIZE: u64 = 4 << 30;
const MAX_BLOBS: usize = 16384;
/// Contextes maximaux hors moteur OpenGL (Windows : quelques-uns en pratique).
const MAX_CTX_NO_GL: usize = 256;
/// Octets de commandes reçues et pas encore exécutées avant de laisser la suite dans la file
/// (deux soumissions maximales ; une de plus peut déjà être engagée).
const MAX_QUEUED_BYTES: usize = 2 * MAX_SUBMIT;
/// Morceaux (`iovec`) par blob et cumulés sur toute la machine, supports `vrend` compris
/// (64 Mio de tableaux ; 16 Gio en pages de 4 Kio).
const MAX_BLOB_IOV: usize = 1 << 20;
const MAX_TOTAL_IOV: usize = 1 << 22;
/// Bits de `virgl_renderer_resource_create_blob_args.blob_mem`.
const BLOB_MEM_GUEST: u32 = 1;
const BLOB_MEM_HOST3D: u32 = 2;

/// Total des blobs alloués côté hôte : deux fois la fenêtre hostmem (les blobs mappés y tiennent,
/// autant restent non mappés), sans dépasser la moitié de la RAM du Mac, avec au moins la fenêtre.
fn host_blob_budget(hostmem: u64, ram: u64) -> u64 {
    hostmem.saturating_mul(2).min((ram / 2).max(hostmem))
}

/// RAM physique du Mac (8 Gio supposés si elle est illisible).
fn host_ram() -> u64 {
    let mut v = 0u64;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: nom terminé par un zéro, tampon de 8 octets de taille annoncée.
    let r = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut v as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if r == 0 {
        v
    } else {
        8 << 30
    }
}

/// Ce que l'invité a en vol : commandes non répondues et octets non encore exécutés.
#[derive(Default)]
struct Flight {
    cmds: AtomicUsize,
    bytes: AtomicUsize,
    cursors: AtomicUsize,
    /// Des chaînes attendent dans la file de commandes.
    stalled: AtomicBool,
}

impl Flight {
    fn full(&self, max_cmds: usize) -> bool {
        self.cmds.load(Ordering::SeqCst) >= max_cmds
            || self.bytes.load(Ordering::SeqCst) >= MAX_QUEUED_BYTES
    }
}

/// Jeton d'une commande ou d'une forme de curseur : sa destruction rend le compte, quel que soit
/// le chemin (réponse remise, réinitialisation, fin de machine).
struct Ticket {
    flight: Arc<Flight>,
    bytes: usize,
    cursor: bool,
}

impl Ticket {
    fn cmd(flight: &Arc<Flight>, bytes: usize) -> Self {
        flight.cmds.fetch_add(1, Ordering::SeqCst);
        flight.bytes.fetch_add(bytes, Ordering::SeqCst);
        Self {
            flight: flight.clone(),
            bytes,
            cursor: false,
        }
    }

    fn cursor(flight: &Arc<Flight>) -> Self {
        flight.cursors.fetch_add(1, Ordering::SeqCst);
        Self {
            flight: flight.clone(),
            bytes: 0,
            cursor: true,
        }
    }

    /// La commande a été exécutée : son tampon est libéré.
    fn free_bytes(&mut self) {
        self.flight.bytes.fetch_sub(self.bytes, Ordering::SeqCst);
        self.bytes = 0;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.free_bytes();
        let n = if self.cursor {
            &self.flight.cursors
        } else {
            &self.flight.cmds
        };
        n.fetch_sub(1, Ordering::SeqCst);
    }
}

enum Msg {
    Cmd {
        epoch: u64,
        chain: Chain,
        cmd: Vec<u8>,
        ticket: Ticket,
    },
    /// Commande de la file du curseur (déjà acquittée : elle n'a pas de réponse).
    Cursor(Vec<u8>, Ticket),
    Fence(FenceEvent),
    Reset,
    Quit,
}

struct Done {
    /// Rendu quand la réponse est remise à l'invité.
    _ticket: Ticket,
    epoch: u64,
    chain: Chain,
    resp: Vec<u8>,
}

/// Le blob demandé tient-il dans le budget ?
fn blob_fits(used: u64, size: u64, budget: u64) -> bool {
    used.saturating_add(size) <= budget
}

/// Transport : ne fait que passer les commandes au fil de travail et rendre ses réponses.
struct Front {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    done: Arc<Mutex<Vec<Done>>>,
    epoch: Arc<AtomicU64>,
    num_capsets: u32,
    /// Sorties de la carte.
    outputs: u32,
    flight: Arc<Flight>,
}

impl Front {
    /// Transmet les commandes au fil de travail, dans la limite de ce qui peut être en vol (une
    /// file entière) ; la suite reste dans la file et repart à la prochaine réponse.
    fn submit_queue(&mut self, io: &mut Io) {
        let epoch = self.epoch.load(Ordering::Acquire);
        let max = io.queue_size(0);
        loop {
            if self.flight.full(max) {
                // Drapeau posé avant de relire les comptes : pas de réveil perdu.
                self.flight.stalled.store(true, Ordering::SeqCst);
                if self.flight.full(max) {
                    return;
                }
            }
            self.flight.stalled.store(false, Ordering::SeqCst);
            let Some(chain) = io.pop(0) else { return };
            let cmd = io.read_chain(&chain);
            let ticket = Ticket::cmd(&self.flight, cmd.len());
            let _ = self.tx.send(Msg::Cmd {
                epoch,
                chain,
                cmd,
                ticket,
            });
        }
    }
}

impl VirtioBackend for Front {
    fn features(&self) -> u64 {
        F_VIRGL | F_EDID | F_RESOURCE_BLOB | F_CONTEXT_INIT | F_BLOB_ALIGNMENT
    }
    fn num_queues(&self) -> usize {
        2
    }

    fn config_read(&self, off: u64, size: usize) -> u64 {
        let mut c = [0u8; 20];
        let ev = self.shared.events_read.load(Ordering::Acquire);
        c[0..4].copy_from_slice(&ev.to_le_bytes());
        c[8..12].copy_from_slice(&self.outputs.to_le_bytes()); // num_scanouts
        c[12..16].copy_from_slice(&self.num_capsets.to_le_bytes());
        c[16..20].copy_from_slice(&(PAGE as u32).to_le_bytes()); // blob_alignment : page hôte
        let mut out = [0u8; 8];
        for (k, b) in out.iter_mut().enumerate().take(size.min(8)) {
            *b = c.get(off as usize + k).copied().unwrap_or(0);
        }
        u64::from_le_bytes(out)
    }

    fn config_write(&mut self, off: u64, size: usize, value: u64) {
        if off == 4 && size >= 4 {
            self.shared
                .events_read
                .fetch_and(!(value as u32), Ordering::AcqRel);
        }
    }

    fn notify(&mut self, io: &mut Io, q: usize) {
        match q {
            0 => self.submit_queue(io),
            1 => {
                // Curseur : pas de réponse ; le fil de travail lit la forme (il a les ressources).
                while let Some(chain) = io.pop(1) {
                    // Fil de travail en retard : la forme est abandonnée plutôt qu'accumulée.
                    if self.flight.cursors.load(Ordering::SeqCst) < io.queue_size(1) {
                        let cmd = io.read_chain_max(&chain, 64);
                        let ticket = Ticket::cursor(&self.flight);
                        let _ = self.tx.send(Msg::Cursor(cmd, ticket));
                    }
                    io.complete(1, &chain, 0);
                }
            }
            _ => {}
        }
    }

    fn poll(&mut self, io: &mut Io) {
        let items = std::mem::take(&mut *self.done.lock().unwrap());
        let epoch = self.epoch.load(Ordering::Acquire);
        for d in items {
            if d.epoch != epoch {
                continue;
            }
            let n = io.write_chain(&d.chain, &d.resp);
            io.complete(0, &d.chain, n as u32);
        }
        if self.flight.stalled.load(Ordering::SeqCst) {
            self.submit_queue(io);
        }
    }

    fn reset(&mut self) {
        self.flight.stalled.store(false, Ordering::SeqCst);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.done.lock().unwrap().clear();
        let _ = self.tx.send(Msg::Reset);
    }
}

impl Drop for Front {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
    }
}

/// Ressource de type blob connue du moteur.
struct BlobRes {
    size: u64,
    /// Mémoire allouée côté hôte (hors blobs faits des seules pages de l'invité).
    host: bool,
    /// Décalage où elle est mappée dans la fenêtre hostmem.
    mapped: Option<u64>,
    /// Pages de l'invité passées au moteur (doivent vivre autant que la ressource).
    _iov: Vec<libc::iovec>,
}

// SAFETY: les `iovec` pointent la RAM de l'invité (qui survit à la machine) et ne sont utilisés que
// par le fil de travail et la bibliothèque de rendu.
unsafe impl Send for BlobRes {}

/// Réponse en attente de la clôture `(ctx, ring, fence_id)`.
struct Pending {
    ticket: Ticket,
    ctx: u32,
    ring: u32,
    fence_id: u64,
    chain: Chain,
    resp: Vec<u8>,
    epoch: u64,
    /// Création de la clôture (diagnostic : clôture jamais retirée).
    since: Instant,
    /// Déjà signalée au journal comme trop longue.
    reported: bool,
    /// Clôture « globale » de `vrend` (sans anneau), retirée par `write_fence` (32 bits).
    global: bool,
}

/// Présentation « blt » dont la carte graphique n'a pas encore fini l'image : copiée, et répondue, quand elle l'est.
struct LateBlt {
    ticket: Ticket,
    epoch: u64,
    chain: Chain,
    h: Hdr,
    words: Vec<u32>,
    frames: Vec<gpu_blt::Frame>,
    /// Ressources lues ou écrites.
    uses: Vec<u32>,
    since: Instant,
}

/// Attente maximale d'une image (rendu bloqué, programme arrêté).
const LATE_LIMIT: Duration = Duration::from_millis(100);
const LATE_POLL: Duration = Duration::from_micros(200);

/// Support (pages de l'invité) attaché à une ressource `vrend` : doit vivre et ne pas bouger
/// tant que la bibliothèque le référence.
struct GlBacking(Vec<libc::iovec>);

// SAFETY: les `iovec` pointent la RAM de l'invité (qui survit à la machine) et ne sont utilisés que
// par le fil de travail et la bibliothèque de rendu.
unsafe impl Send for GlBacking {}

/// Écran alimenté par une ressource `vrend` (relue par `transfer_read_iov`).
struct GlScanout {
    res: u32,
    rect: (u32, u32, u32, u32),
    layout: [usize; 3],
    /// Contenu à relire (clôture de l'écran ou `RESOURCE_FLUSH` depuis la dernière lecture).
    dirty: bool,
    last: Instant,
}

/// Écran : au plus la plus grande taille demandable (8192 × 8192), comme les autres chemins.
fn scanout_size_ok(w: u32, h: u32) -> bool {
    w <= MAX_SIZE.0 && h <= MAX_SIZE.1
}

/// Fil de travail de la machine courante : le moteur de rendu est global au processus, une
/// nouvelle machine (redémarrage de l'invité) attend la fin de la précédente.
static ACTIVE: Mutex<Option<(Sender<Msg>, std::thread::JoinHandle<()>)>> = Mutex::new(None);

/// Images gardées projetées pour l'affichage.
const MAX_SHOWN: usize = 16;

struct Worker {
    flight: Arc<Flight>,
    /// Jeton de la commande en cours, repris par sa réponse ou sa clôture.
    ticket: Option<Ticket>,
    /// Plafond des blobs alloués côté hôte (`host_blob_budget`).
    blob_budget: u64,
    api: Engine,
    gpu: VirtioGpu,
    mem: Arc<GuestMemory>,
    hostmem: HostMem,
    capsets: Vec<u32>,
    ctxs: HashSet<u32>,
    res: HashMap<u32, BlobRes>,
    pending: Vec<Pending>,
    /// Présentations en attente de leur image, dans l'ordre.
    late: VecDeque<LateBlt>,
    /// Blob affiché, recopié par son propre fil.
    scan: Presenter,
    done: Arc<Mutex<Vec<Done>>>,
    core: Arc<OnceLock<Weak<Mutex<VirtioCore>>>>,
    trace: bool,
    /// Moteur OpenGL (`vrend`) actif : 3D d'un invité Linux (étape 20c).
    gl: bool,
    /// Contextes créés pour `vrend` (parmi `ctxs`) : leurs clôtures sont globales.
    vrend_ctxs: HashSet<u32>,
    /// Présentation « blt » de Windows (sans moteur OpenGL) : contextes virgl servis ici.
    blt: Blt,
    vres: GlTable,
    vbacking: HashMap<u32, GlBacking>,
    /// Par sortie de la carte.
    gl_scan: Vec<Option<GlScanout>>,
    /// Images déjà affichées, gardées projetées : Windows en alterne deux ou trois.
    shown: HashMap<u32, Arc<BlobScanout>>,
    /// Journal borné des commandes (`FV_VMM_3D_CMDLOG`).
    ring: CmdRing,
    /// Le journal a déjà été copié (blocage ou fin de machine).
    /// Commandes lentes déjà journalisées.
    slow_logged: u32,
    ring_dumped: bool,
    /// Période d'interrogation des clôtures (`FENCE_POLL`, ou `FV_VMM_3D_FENCE_POLL_US`).
    fence_poll: Duration,
    /// Période imposée par l'environnement (pas d'interrogation rapide adaptative).
    fence_poll_fixed: bool,
}

fn le32(b: &[u8], i: usize) -> Option<u32> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn le64(b: &[u8], i: usize) -> Option<u64> {
    b.get(i..i + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Contenu d'une soumission, en mots de 32 bits (aligné comme l'exige le moteur).
fn submit_words(b: &[u8]) -> Option<Vec<u32>> {
    let size = le32(b, 0)? as usize;
    if size > MAX_SUBMIT || b.len() < 8 + size {
        return None;
    }
    let words = b[8..8 + size].chunks_exact(4);
    Some(
        words
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect(),
    )
}

impl Worker {
    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let timeout = if !self.late.is_empty() {
                Some(LATE_POLL)
            } else if !self.pending.is_empty() {
                Some(self.next_poll())
            } else if self.gl_scan.iter().flatten().any(|g| g.dirty) {
                Some(REFRESH)
            } else {
                None
            };
            let first = match timeout {
                Some(t) => match rx.recv_timeout(t) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            let mut quit = false;
            let mut next = first;
            while let Some(m) = next {
                if self.handle(m) {
                    quit = true;
                    break;
                }
                next = rx.try_recv().ok();
            }
            if quit {
                break;
            }
            if !self.pending.is_empty() {
                self.api.poll();
                if self.api.dead() {
                    // Plus aucune clôture ne viendra : l'invité n'attend pas pour rien.
                    for p in std::mem::take(&mut self.pending) {
                        self.finish(p.ticket, p.epoch, p.chain, p.resp);
                    }
                }
                // Les clôtures retirées par `poll` arrivent par le canal depuis ce même fil : on les
                // traite tout de suite (sinon elles attendraient le tour suivant, soit 2 ms de plus).
                while let Ok(m) = rx.try_recv() {
                    if self.handle(m) {
                        quit = true;
                        break;
                    }
                }
                if quit {
                    break;
                }
                self.report_stuck_fences();
            }
            self.run_late(false);
            // Les réponses d'abord : l'invité attend.
            self.flush();
            self.refresh_gl_scanouts();
        }
        // Fin de machine : contextes, ressources et projections sont libérés (le moteur de
        // rendu est unique dans le processus ; une machine suivante attend cette fin, voir
        // `new_gpu3d`).
        self.release();
    }

    /// Délai avant la prochaine interrogation des clôtures : court (100 µs) tant que la dernière
    /// clôture est récente (la latence de retrait borne alors directement le débit d'images :
    /// 3,1 ms constants avec 2 ms de période, mesure de l'étape 20c), puis 2 ms (travail long :
    /// pas d'attente active inutile).
    fn next_poll(&self) -> Duration {
        if self.fence_poll_fixed {
            return self.fence_poll;
        }
        let recent = self
            .pending
            .last()
            .is_some_and(|p| p.since.elapsed() < FAST_WINDOW);
        if recent {
            FENCE_POLL_FAST
        } else {
            self.fence_poll
        }
    }

    /// Traite un message ; `true` : fin de la machine.
    fn handle(&mut self, m: Msg) -> bool {
        match m {
            Msg::Cmd {
                epoch,
                chain,
                cmd,
                mut ticket,
            } => {
                ticket.free_bytes();
                self.ticket = Some(ticket);
                let start = Instant::now();
                self.command(epoch, chain, &cmd);
                self.report_slow(&cmd, start.elapsed());
            }
            Msg::Cursor(cmd, _ticket) => self.cursor(&cmd),
            Msg::Fence(e) => self.retire(e),
            Msg::Reset => self.reset(),
            Msg::Quit => return true,
        }
        false
    }

    /// Journalise une commande qui a occupé ce fil plus de 100 ms : tous les programmes 3D de l'invité, bureau
    /// compris, ont attendu pendant ce temps. 50 lignes au plus par machine : l'invité ne remplit pas le journal.
    fn report_slow(&mut self, cmd: &[u8], took: Duration) {
        const LIMIT: Duration = Duration::from_millis(100);
        if took < LIMIT || self.slow_logged >= 50 {
            return;
        }
        self.slow_logged += 1;
        if let Some(h) = Hdr::parse(cmd) {
            eprintln!(
                "[fv-vmm] gpu3d : commande {:#x} (contexte {}) lente : {} ms",
                h.kind,
                h.ctx,
                took.as_millis()
            );
        }
    }

    /// Journalise (une fois par clôture) une clôture en attente depuis plus de 3 s : une application
    /// de l'invité qui attend ce `vkWaitForFences` reste alors bloquée (diagnostic de l'étape 16g).
    fn report_stuck_fences(&mut self) {
        const LIMIT: Duration = Duration::from_secs(3);
        let n = self.pending.len();
        let mut first_report = false;
        for p in self.pending.iter_mut().filter(|p| !p.reported) {
            if p.since.elapsed() >= LIMIT {
                p.reported = true;
                first_report = true;
                eprintln!(
                    "[fv-vmm] gpu3d : clôture {} du contexte {} (anneau {}) en attente depuis {} s ({n} en attente)",
                    p.fence_id,
                    p.ctx,
                    p.ring,
                    p.since.elapsed().as_secs()
                );
            }
        }
        // Premier blocage : on vide le journal de commandes (s'il est activé) dans le journal de la
        // machine, pour voir ce qui a précédé.
        if first_report && self.ring.enabled() && !self.ring_dumped {
            self.ring_dumped = true;
            self.dump_ring();
        }
    }

    /// Copie le journal de commandes : dans `FV_VMM_3D_CMDLOG_FILE` (tout l'anneau, fichier recréé)
    /// si la variable est posée, sinon dans le journal de la machine (`FV_VMM_3D_CMDLOG_DUMP=N`
    /// dernières lignes, 300 par défaut).
    fn dump_ring(&self) {
        if let Some(path) = std::env::var_os("FV_VMM_3D_CMDLOG_FILE").filter(|p| !p.is_empty()) {
            let text = self.ring.dump(usize::MAX).join("\n");
            match std::fs::write(&path, text + "\n") {
                Ok(()) => eprintln!(
                    "[fv-vmm] gpu3d : journal des commandes écrit dans {}",
                    std::path::Path::new(&path).display()
                ),
                Err(e) => eprintln!("[fv-vmm] gpu3d : journal des commandes non écrit : {e}"),
            }
            return;
        }
        let n = std::env::var("FV_VMM_3D_CMDLOG_DUMP")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(DUMP_LINES);
        for l in self.ring.dump(n) {
            eprintln!("[fv-vmm] gpu3d : {l}");
        }
    }

    /// Rend à l'invité les réponses prêtes (réveille le transport, hors de tout verrou).
    fn flush(&self) {
        // `stalled` : une réinitialisation rend des jetons sans produire de réponse.
        if self.done.lock().unwrap().is_empty() && !self.flight.stalled.load(Ordering::SeqCst) {
            return;
        }
        if let Some(core) = self.core.get().and_then(Weak::upgrade) {
            core.lock().unwrap().poll();
        }
    }

    fn finish(&mut self, ticket: Ticket, epoch: u64, chain: Chain, resp: Vec<u8>) {
        if self.ring.enabled() {
            let kind = le32(&resp, 0).unwrap_or(0);
            let fence = le64(&resp, 8).unwrap_or(0);
            self.ring.record("resp", kind, 0, 0, fence, 0);
        }
        self.done.lock().unwrap().push(Done {
            _ticket: ticket,
            epoch,
            chain,
            resp,
        });
    }

    fn retire(&mut self, e: FenceEvent) {
        self.ring
            .record("retire", 0, e.ctx_id, e.ring_idx, e.fence_id, 0);
        let global = e.ctx_id == 0;
        let mut i = 0;
        while i < self.pending.len() {
            let p = &self.pending[i];
            let done = if global {
                // Clôture globale de `vrend` : 32 bits, retirée dans l'ordre de création.
                p.global && global_fence_retires(p.fence_id, e.fence_id as u32)
            } else {
                !p.global && p.ctx == e.ctx_id && p.ring == e.ring_idx && p.fence_id <= e.fence_id
            };
            if done {
                let p = self.pending.remove(i);
                self.finish(p.ticket, p.epoch, p.chain, p.resp);
            } else {
                i += 1;
            }
        }
    }

    fn reset(&mut self) {
        self.release();
    }

    /// Détruit contextes, ressources, projections et remet le moteur à zéro.
    fn release(&mut self) {
        if self.ring.enabled() && !self.ring.is_empty() && !self.ring_dumped {
            self.dump_ring();
        }
        self.ring_dumped = false;
        self.pending.clear();
        self.late.clear();
        self.scan.clear();
        self.shown.clear();
        self.gl_scan.fill_with(|| None);
        // Ressources `vrend` : support détaché avant de les libérer (la bibliothèque référence les `iovec`).
        for id in self.vres.ids() {
            self.drop_gl_res(id);
        }
        self.vres.clear();
        self.vrend_ctxs.clear();
        self.blt.clear();
        let ids: Vec<u32> = self.res.keys().copied().collect();
        for id in ids {
            self.drop_blob(id);
        }
        for c in self.ctxs.drain() {
            self.api.context_destroy(c);
        }
        self.hostmem.clear();
        self.api.reset();
        self.gpu.reset_state();
    }

    fn drop_blob(&mut self, id: u32) {
        let Some(b) = self.res.remove(&id) else {
            return;
        };
        self.blt.forget(id);
        if b.mapped.is_some() {
            self.unmap(id, &b);
        }
        if self.scan.shows(id) {
            self.scan.clear();
        }
        self.shown.remove(&id);
        self.api.detach_iov(id);
        self.api.resource_unref(id);
    }

    fn unmap(&self, id: u32, b: &BlobRes) {
        if let Some(off) = b.mapped {
            self.hostmem.unmap_blob(off);
            self.api.unmap(id);
        }
    }

    /// Exécute une commande de la file de contrôle et prépare sa réponse.
    fn command(&mut self, epoch: u64, chain: Chain, cmd: &[u8]) {
        self.scan.poke();
        let Some(h) = Hdr::parse(cmd) else {
            let bad = Hdr {
                kind: 0,
                flags: 0,
                fence: 0,
                ctx: 0,
                ring: 0,
            };
            self.reply(epoch, chain, bad.response(RESP_ERR_UNSPEC, &[]));
            return;
        };
        let body = &cmd[HDR_LEN..];
        self.ring.record(
            "cmd",
            h.kind,
            h.ctx,
            if h.flags & FLAG_INFO_RING_IDX != 0 {
                u32::from(h.ring)
            } else {
                u32::MAX
            },
            if h.flags & FLAG_FENCE != 0 {
                h.fence
            } else {
                0
            },
            cmd.len() as u64,
        );
        let t0 = self.trace.then(Instant::now);
        if self.trace {
            eprintln!(
                "[fv-vmm] gpu3d : > {:#x} ctx {} flags {:#x} corps {:02x?}",
                h.kind,
                h.ctx,
                h.flags,
                &body[..body.len().min(40)]
            );
        }
        // Ce qu'une présentation en attente utilise va disparaître : elle passe d'abord.
        let ends = match h.kind {
            CMD_CTX_DESTROY | CMD_CTX_DETACH_RESOURCE => self.blt.has(h.ctx),
            CMD_RESOURCE_UNREF => {
                le32(body, 0).is_some_and(|id| self.late.iter().any(|l| l.uses.contains(&id)))
            }
            _ => false,
        };
        if ends {
            self.run_late(true);
        }
        if let Some((words, frames, uses)) = self.late_blt(&h, body) {
            if let Some(ticket) = self.ticket.take() {
                self.late.push_back(LateBlt {
                    ticket,
                    epoch,
                    chain,
                    h,
                    words,
                    frames,
                    uses,
                    since: Instant::now(),
                });
            }
            return;
        }
        let (kind, extra) = match h.kind {
            // Moteur OpenGL : ressources 3D, support, transferts et écran passent par `vrend`.
            CMD_RESOURCE_CREATE_3D if self.gl => (self.gl_create_3d(body), Vec::new()),
            CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D if self.gl => {
                (self.gl_transfer(&h, body), Vec::new())
            }
            CMD_RESOURCE_ATTACH_BACKING | CMD_RESOURCE_DETACH_BACKING
                if self.gl && le32(body, 0).is_some_and(|id| self.vres.contains(id)) =>
            {
                (self.gl_backing(h.kind, body), Vec::new())
            }
            CMD_RESOURCE_FLUSH
                if self.gl && le32(body, 16).is_some_and(|id| self.vres.contains(id)) =>
            {
                (self.gl_flush(body), Vec::new())
            }
            CMD_SET_SCANOUT
                if self.gl && le32(body, 20).is_some_and(|id| self.vres.contains(id)) =>
            {
                (self.gl_set_scanout(body), Vec::new())
            }
            CMD_CTX_CREATE => (self.ctx_create(&h, body), Vec::new()),
            CMD_CTX_DESTROY => (self.ctx_destroy(&h), Vec::new()),
            CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE => {
                (self.ctx_attach(&h, body), Vec::new())
            }
            CMD_SUBMIT_3D => (self.submit(&h, body), Vec::new()),
            CMD_RESOURCE_CREATE_BLOB => (self.create_blob(&h, body), Vec::new()),
            CMD_RESOURCE_MAP_BLOB => self.map_blob(body),
            CMD_RESOURCE_UNMAP_BLOB => (self.unmap_blob(body), Vec::new()),
            CMD_RESOURCE_UNREF => (self.unref(cmd, body), Vec::new()),
            CMD_SET_SCANOUT_BLOB => (self.set_scanout_blob(body), Vec::new()),
            CMD_SET_SCANOUT => {
                // Le scanout 2D reprend la main sur un éventuel blob ou écran `vrend`.
                let sid = le32(body, 16).unwrap_or(0) as usize;
                if sid == 0 {
                    self.scan.clear();
                    self.shown.clear();
                }
                if let Some(g) = self.gl_scan.get_mut(sid) {
                    *g = None;
                }
                let r = self.gpu.handle_ctrl(cmd);
                self.finish_2d(epoch, chain, r);
                return;
            }
            CMD_GET_CAPSET_INFO => self.capset_info(body),
            CMD_GET_CAPSET => self.capset(body),
            CMD_TRANSFER_FROM_HOST_3D if !self.gl => {
                (self.gpu.transfer_from_host(body), Vec::new())
            }
            CMD_RESOURCE_CREATE_3D | CMD_TRANSFER_TO_HOST_3D if !self.gl => {
                // Sans moteur GL, seules les surfaces primaires du pilote (texture 2D
                // simple) sont servies, par le chemin 2D ; le reste est refusé.
                let r = match Self::as_2d(h.kind, cmd) {
                    Some(c2d) => self.gpu.handle_ctrl(&c2d),
                    None => {
                        if self.trace {
                            eprintln!(
                                "[fv-vmm] gpu3d : commande {:#x} refusée (moteur GL absent) corps {:02x?}",
                                h.kind,
                                &body[..body.len().min(48)]
                            );
                        }
                        h.response(RESP_ERR_UNSPEC, &[])
                    }
                };
                self.finish_2d(epoch, chain, r);
                return;
            }
            _ => {
                // Commandes 2D : état propre à `VirtioGpu`.
                let r = self.gpu.handle_ctrl(cmd);
                self.finish_2d(epoch, chain, r);
                return;
            }
        };
        if let Some(t0) = t0 {
            eprintln!(
                "[fv-vmm] gpu3d : {:#x} ctx {} flags {:#x} -> {:#x} ({} µs)",
                h.kind,
                h.ctx,
                h.flags,
                kind,
                t0.elapsed().as_micros()
            );
        }
        self.answer(&h, kind, &extra, epoch, chain);
    }

    /// Réponse à la commande en cours, différée si elle porte une clôture.
    fn answer(&mut self, h: &Hdr, kind: u32, extra: &[u8], epoch: u64, chain: Chain) {
        let resp = h.response(kind, extra);
        if (kind == RESP_OK_NODATA || kind == RESP_OK_MAP_INFO)
            && h.flags & FLAG_FENCE != 0
            && self.fence(h, &chain, &resp, epoch)
        {
            return;
        }
        self.reply(epoch, chain, resp);
    }

    /// Exécute les présentations dont l'image est finie ; `all` : toutes, sans plus attendre.
    fn run_late(&mut self, all: bool) {
        let current = self.ticket.take();
        while let Some(l) = self.late.front() {
            let ready = all
                || l.since.elapsed() >= LATE_LIMIT
                || l.frames.iter().all(|f| self.blt.ready(f));
            if !ready {
                break;
            }
            let Some(l) = self.late.pop_front() else {
                break;
            };
            self.blt_submit(l.h.ctx, &l.words);
            self.ticket = Some(l.ticket);
            self.answer(&l.h, RESP_OK_NODATA, &[], l.epoch, l.chain);
        }
        self.ticket = current;
    }

    /// Images à attendre avant d'exécuter cette présentation (et les mots de la commande) ; `None` : tout de suite.
    fn late_blt(
        &mut self,
        h: &Hdr,
        body: &[u8],
    ) -> Option<(Vec<u32>, Vec<gpu_blt::Frame>, Vec<u32>)> {
        if h.kind != CMD_SUBMIT_3D || !self.blt.has(h.ctx) {
            return None;
        }
        let words = submit_words(body)?;
        let (mut frames, mut uses) = (Vec::new(), Vec::new());
        let now = Instant::now();
        for c in gpu_blt::parse(&words) {
            if let gpu_blt::Cmd::Copy(c) = c {
                uses.extend(c.resources());
                if self.blt.attached(h.ctx, c.src) {
                    frames.extend(self.blt.frame(c.src, now).filter(|f| !frames.contains(f)));
                }
            }
        }
        // Une présentation déjà en attente passe d'abord.
        (!frames.is_empty() || !self.late.is_empty()).then_some((words, frames, uses))
    }

    /// Réponse immédiate à la commande en cours.
    fn reply(&mut self, epoch: u64, chain: Chain, resp: Vec<u8>) {
        if let Some(t) = self.ticket.take() {
            self.finish(t, epoch, chain, resp);
        }
    }

    fn finish_2d(&mut self, epoch: u64, chain: Chain, resp: Vec<u8>) {
        self.reply(epoch, chain, resp);
    }

    /// Crée la clôture d'une commande ; `true` si la réponse est différée jusqu'à son retrait.
    fn fence(&mut self, h: &Hdr, chain: &Chain, resp: &[u8], epoch: u64) -> bool {
        // Moteur OpenGL : toute commande à clôture hors des contextes à anneaux (Venus) passe par la
        // file « globale » de `vrend` (comme `virgl_renderer_create_fence` de QEMU).
        if self.gl
            && (h.ctx == 0 || self.vrend_ctxs.contains(&h.ctx) || !self.ctxs.contains(&h.ctx))
        {
            let r = self.api.create_fence(h.fence as u32, h.ctx);
            self.ring
                .record("fence+", h.kind, h.ctx, u32::MAX, h.fence, r as u64);
            if r != 0 {
                eprintln!("[fv-vmm] gpu3d : clôture globale {} refusée ({r})", h.fence);
                return false;
            }
            let Some(ticket) = self.ticket.take() else {
                return false;
            };
            self.pending.push(Pending {
                ticket,
                ctx: h.ctx,
                ring: u32::MAX,
                fence_id: h.fence,
                chain: chain.clone(),
                resp: resp.to_vec(),
                epoch,
                since: Instant::now(),
                reported: false,
                global: true,
            });
            return true;
        }
        if h.ctx == 0 || !self.ctxs.contains(&h.ctx) {
            return false;
        }
        let ring = if h.flags & FLAG_INFO_RING_IDX != 0 {
            u32::from(h.ring)
        } else {
            0
        };
        const MERGEABLE: u32 = 1;
        let r = self.api.context_fence(h.ctx, MERGEABLE, ring, h.fence);
        self.ring
            .record("fence+", 0, h.ctx, ring, h.fence, r as u64);
        if r != 0 {
            eprintln!(
                "[fv-vmm] gpu3d : clôture {} du contexte {} refusée ({r})",
                h.fence, h.ctx
            );
            return false;
        }
        let Some(ticket) = self.ticket.take() else {
            return false;
        };
        self.pending.push(Pending {
            ticket,
            ctx: h.ctx,
            ring,
            fence_id: h.fence,
            chain: chain.clone(),
            resp: resp.to_vec(),
            epoch,
            since: Instant::now(),
            reported: false,
            global: false,
        });
        true
    }

    fn ctx_create(&mut self, h: &Hdr, b: &[u8]) -> u32 {
        let (Some(nlen), Some(init)) = (le32(b, 0), le32(b, 4)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let name = b.get(8..72).unwrap_or(&[]);
        let n = (nlen as usize).min(name.len());
        let name = String::from_utf8_lossy(&name[..n]).into_owned();
        let capset = init & 0xff;
        // Moteur OpenGL : `init == 0` est un contexte virgl « historique » (pilotes sans `context_init`).
        let vrend = self.gl
            && (init == 0 || capset == virgl::CAPSET_VIRGL || capset == virgl::CAPSET_VIRGL2);
        if self.gl && !ctx_id_valid(h.ctx, self.ctxs.len()) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if self.gl && self.ctxs.contains(&h.ctx) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if !self.gl && self.ctxs.len() >= MAX_CTX_NO_GL {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if !vrend && (init == 0 || !self.capsets.contains(&capset)) {
            if self.trace {
                eprintln!(
                    "[fv-vmm] gpu3d : contexte sans capset 3D pris en charge (init {init:#x})"
                );
            }
            return RESP_ERR_UNSPEC;
        }
        if !self.gl && capset == virgl::CAPSET_VIRGL {
            if h.ctx == 0 || self.ctxs.contains(&h.ctx) || self.blt.len() >= MAX_CTX_NO_GL {
                return RESP_ERR_INVALID_CONTEXT_ID;
            }
            self.blt.create(h.ctx);
            return RESP_OK_NODATA;
        }
        if self.blt.has(h.ctx) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        let r = self.api.context_create(h.ctx, init, &name);
        if self.trace {
            eprintln!(
                "[fv-vmm] gpu3d : contexte {} « {name} » capset {capset} -> {r}",
                h.ctx
            );
        }
        if r != 0 {
            return RESP_ERR_UNSPEC;
        }
        self.ctxs.insert(h.ctx);
        if vrend {
            self.vrend_ctxs.insert(h.ctx);
        }
        RESP_OK_NODATA
    }

    fn ctx_destroy(&mut self, h: &Hdr) -> u32 {
        if self.blt.destroy(h.ctx) {
            return RESP_OK_NODATA;
        }
        if !self.ctxs.remove(&h.ctx) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        self.vrend_ctxs.remove(&h.ctx);
        self.api.context_destroy(h.ctx);
        // Les clôtures d'un contexte détruit ne seront jamais retirées : on libère l'invité.
        let ctx = h.ctx;
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].ctx == ctx {
                let p = self.pending.remove(i);
                self.finish(p.ticket, p.epoch, p.chain, p.resp);
            } else {
                i += 1;
            }
        }
        RESP_OK_NODATA
    }

    /// Traduit une commande 3D de texture 2D simple en commande 2D équivalente.
    fn as_2d(kind: u32, cmd: &[u8]) -> Option<Vec<u8>> {
        let b = &cmd[HDR_LEN..];
        let mut out = cmd[..HDR_LEN].to_vec();
        match kind {
            CMD_RESOURCE_CREATE_3D => {
                let (id, target, format) = (le32(b, 0)?, le32(b, 4)?, le32(b, 8)?);
                let (w, h, depth, layers, last) = (
                    le32(b, 16)?,
                    le32(b, 20)?,
                    le32(b, 24)?,
                    le32(b, 28)?,
                    le32(b, 32)?,
                );
                if target != 2 || depth != 1 || layers != 1 || last != 0 {
                    return None;
                }
                out[0..4].copy_from_slice(&CMD_RESOURCE_CREATE_2D.to_le_bytes());
                for v in [id, format, w, h] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            CMD_TRANSFER_TO_HOST_3D => {
                // boîte (x, y, z, w, h, d), offset u64, ressource, niveau, pas, pas de couche.
                let (x, y, z, w, h, d) = (
                    le32(b, 0)?,
                    le32(b, 4)?,
                    le32(b, 8)?,
                    le32(b, 12)?,
                    le32(b, 16)?,
                    le32(b, 20)?,
                );
                if z != 0 || d != 1 {
                    return None;
                }
                out[0..4].copy_from_slice(&CMD_TRANSFER_TO_HOST_2D.to_le_bytes());
                for v in [x, y, w, h] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                out.extend_from_slice(b.get(24..32)?);
                out.extend_from_slice(&le32(b, 32)?.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
            }
            _ => return None,
        }
        Some(out)
    }

    fn ctx_attach(&mut self, h: &Hdr, b: &[u8]) -> u32 {
        let Some(res) = le32(b, 0) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if self.blt.has(h.ctx) {
            if !self.res.contains_key(&res) && !self.gpu.has_resource(res) {
                return RESP_ERR_INVALID_RESOURCE_ID;
            }
            self.blt
                .attach(h.ctx, res, h.kind == CMD_CTX_ATTACH_RESOURCE);
            return RESP_OK_NODATA;
        }
        if !self.ctxs.contains(&h.ctx) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if self.trace {
            eprintln!(
                "[fv-vmm] gpu3d : ctx {} {:#x} ressource {res}",
                h.ctx, h.kind
            );
        }
        if self.gl && !self.vres.contains(res) && !self.res.contains_key(&res) {
            // Ressource 2D (tampon d'affichage) : le noyau l'associe aussi au contexte, sans effet
            // côté moteur de rendu (la bibliothèque ne la connaît pas). Inconnue : refusée.
            return if self.gpu.has_resource(res) {
                RESP_OK_NODATA
            } else {
                RESP_ERR_INVALID_RESOURCE_ID
            };
        }
        if h.kind == CMD_CTX_ATTACH_RESOURCE {
            self.api.ctx_attach(h.ctx, res);
        } else {
            self.api.ctx_detach(h.ctx, res);
        }
        RESP_OK_NODATA
    }

    fn submit(&mut self, h: &Hdr, b: &[u8]) -> u32 {
        let Some(size) = le32(b, 0) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(words) = submit_words(b) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let blt = self.blt.has(h.ctx);
        if !blt && !self.ctxs.contains(&h.ctx) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if blt {
            self.blt_submit(h.ctx, &words);
            return RESP_OK_NODATA;
        }
        let r = self.api.submit(h.ctx, words);
        if r != 0 && self.trace {
            eprintln!(
                "[fv-vmm] gpu3d : submit contexte {} ({size} octets) -> {r}",
                h.ctx
            );
        }
        // Comme QEMU, le code retour n'est pas remonté à l'invité.
        RESP_OK_NODATA
    }

    /// Commandes de présentation « blt » du pilote Windows. Comme pour les autres contextes, un échec n'est pas
    /// remonté à l'invité.
    fn blt_submit(&mut self, ctx: u32, words: &[u32]) {
        // Une présentation copie quelques images : au-delà, l'invité ne ferait qu'occuper le fil de la carte.
        let mut left = 1u64 << 30;
        for c in gpu_blt::parse(words) {
            let ok = match &c {
                gpu_blt::Cmd::SetType(res, shape) => {
                    let api = &self.api;
                    let size = self.res.get(res).map(|b| b.size);
                    self.blt.attached(ctx, *res)
                        && self.blt.set_type(*res, *shape, || {
                            SharedMap::new(api.share(*res)?.as_raw_fd(), size?)
                        })
                }
                gpu_blt::Cmd::Copy(c) => {
                    let Some(rest) = left.checked_sub(c.bytes()) else {
                        break;
                    };
                    left = rest;
                    c.resources().iter().all(|r| self.blt.attached(ctx, *r))
                        && self.blt.copy(c, &mut self.gpu)
                }
            };
            if !ok && self.trace {
                eprintln!("[fv-vmm] gpu3d : présentation blt refusée : {c:?}");
            }
        }
    }

    fn create_blob(&mut self, h: &Hdr, b: &[u8]) -> u32 {
        let (Some(id), Some(mem), Some(flags), Some(n), Some(blob_id), Some(size)) = (
            le32(b, 0),
            le32(b, 4),
            le32(b, 8),
            le32(b, 12),
            le64(b, 16),
            le64(b, 24),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if id == 0 {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if self.res.contains_key(&id) || self.gpu.has_resource(id) || self.vres.contains(id) {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        // Bornes (étape 20c) : l'invité n'est pas fiable, la taille et le nombre de blobs que la
        // bibliothèque doit allouer côté hôte sont plafonnés.
        if size == 0 || size > MAX_BLOB_SIZE || self.res.len() >= MAX_BLOBS {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let host = mem != BLOB_MEM_GUEST;
        if host && !blob_fits(self.host_blob_bytes(), size, self.blob_budget) {
            eprintln!(
                "[fv-vmm] gpu3d : blob {id} de {size:#x} octets refusé (budget de {:#x} atteint)",
                self.blob_budget
            );
            return RESP_ERR_OUT_OF_MEMORY;
        }
        let mut iov = Vec::new();
        if mem != BLOB_MEM_HOST3D {
            let n = n as usize;
            if n > MAX_BLOB_IOV || b.len() < 32 + 16 * n {
                return RESP_ERR_INVALID_PARAMETER;
            }
            if self.iov_count() + n > MAX_TOTAL_IOV {
                return RESP_ERR_OUT_OF_MEMORY;
            }
            for i in 0..n {
                let o = 32 + 16 * i;
                let (Some(addr), Some(len)) = (le64(b, o), le32(b, o + 8)) else {
                    return RESP_ERR_INVALID_PARAMETER;
                };
                let Some(p) = self.mem.host_ptr_at(addr, u64::from(len)) else {
                    return RESP_ERR_UNSPEC;
                };
                iov.push(libc::iovec {
                    iov_base: p.cast(),
                    iov_len: len as usize,
                });
            }
        }
        let args = CreateBlobArgs {
            res_handle: id,
            ctx_id: h.ctx,
            blob_mem: mem,
            blob_flags: flags,
            blob_id,
            size,
            iovecs: if iov.is_empty() {
                std::ptr::null()
            } else {
                iov.as_ptr()
            },
            num_iovs: iov.len() as u32,
        };
        // SAFETY: `iov` est conservé dans `BlobRes` jusqu'à la destruction de la ressource.
        let r = unsafe { self.api.create_blob(&args) };
        if r != 0 {
            eprintln!(
                "[fv-vmm] gpu3d : création du blob {id} (mem {mem}, flags {flags:#x}, taille {size:#x}) : {r}"
            );
            return RESP_ERR_UNSPEC;
        }
        if !self.api.exists(id) {
            self.api.resource_unref(id);
            return RESP_ERR_UNSPEC;
        }
        self.res.insert(
            id,
            BlobRes {
                size,
                host,
                mapped: None,
                _iov: iov,
            },
        );
        RESP_OK_NODATA
    }

    /// Octets des blobs alloués côté hôte (recomptés : justes après destruction et remise à zéro).
    fn host_blob_bytes(&self) -> u64 {
        self.res.values().filter(|b| b.host).map(|b| b.size).sum()
    }

    /// `iovec` retenus : blobs et supports `vrend`.
    fn iov_count(&self) -> usize {
        self.res.values().map(|b| b._iov.len()).sum::<usize>()
            + self.vbacking.values().map(|b| b.0.len()).sum::<usize>()
    }

    fn map_blob(&mut self, b: &[u8]) -> (u32, Vec<u8>) {
        let (Some(id), Some(offset)) = (le32(b, 0), le64(b, 8)) else {
            return (RESP_ERR_INVALID_PARAMETER, Vec::new());
        };
        let Some(blob) = self.res.get(&id) else {
            return (RESP_ERR_INVALID_RESOURCE_ID, Vec::new());
        };
        let hm_size = self.hostmem.size();
        if !offset.checked_add(blob.size).is_some_and(|e| e <= hm_size) {
            return (RESP_ERR_INVALID_PARAMETER, Vec::new());
        }
        if blob.mapped.is_some() {
            return (RESP_ERR_UNSPEC, Vec::new());
        }
        let (ptr, size) = match self.api.map(id, blob.size) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[fv-vmm] gpu3d : map du blob {id} : {e}");
                return (RESP_ERR_UNSPEC, Vec::new());
            }
        };
        if let Err(e) = self.hostmem.map_blob(offset, ptr as usize, size) {
            eprintln!(
                "[fv-vmm] gpu3d : blob {id} refusé dans hostmem (décalage {offset:#x}, taille {size:#x}, hôte {ptr:p}) : {e:?}"
            );
            self.api.unmap(id);
            return (RESP_ERR_UNSPEC, Vec::new());
        }
        if let Some(b) = self.res.get_mut(&id) {
            b.mapped = Some(offset);
        }
        let mut extra = Vec::with_capacity(8);
        extra.extend_from_slice(&self.api.map_info(id).to_le_bytes());
        extra.extend_from_slice(&0u32.to_le_bytes());
        (RESP_OK_MAP_INFO, extra)
    }

    fn unmap_blob(&mut self, b: &[u8]) -> u32 {
        let Some(id) = le32(b, 0) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(blob) = self.res.get_mut(&id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if let Some(off) = blob.mapped.take() {
            self.hostmem.unmap_blob(off);
            self.api.unmap(id);
        }
        RESP_OK_NODATA
    }

    fn unref(&mut self, cmd: &[u8], b: &[u8]) -> u32 {
        let Some(id) = le32(b, 0) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if self.res.contains_key(&id) {
            self.drop_blob(id);
            return RESP_OK_NODATA;
        }
        if self.vres.contains(id) {
            self.drop_gl_res(id);
            return RESP_OK_NODATA;
        }
        self.blt.forget(id);
        // Ressource 2D : réponse déjà complète de `VirtioGpu` (type seulement ici).
        let r = self.gpu.handle_ctrl(cmd);
        le32(&r, 0).unwrap_or(RESP_ERR_UNSPEC)
    }

    fn set_scanout_blob(&mut self, b: &[u8]) -> u32 {
        let (Some(x), Some(y), Some(w), Some(hh)) =
            (le32(b, 0), le32(b, 4), le32(b, 8), le32(b, 12))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let (Some(sid), Some(id), Some(fw), Some(fh), Some(format)) = (
            le32(b, 16),
            le32(b, 20),
            le32(b, 24),
            le32(b, 28),
            le32(b, 32),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let (Some(stride), Some(offset)) = (le32(b, 40), le32(b, 56)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if sid != 0 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        if id == 0 || w == 0 || hh == 0 {
            self.scan.clear();
            self.gl_scan[0] = None;
            return RESP_OK_NODATA;
        }
        self.gl_scan[0] = None;
        let Some(blob) = self.res.get(&id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let Some(pixels) = Pixels::from_virgl(format) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let px = pixels.size() as u64;
        let rect_ok = scanout_size_ok(w, hh)
            && u64::from(x) + u64::from(w) <= u64::from(fw)
            && u64::from(y) + u64::from(hh) <= u64::from(fh);
        let need = u64::from(offset)
            + u64::from(stride) * (u64::from(y) + u64::from(hh) - 1)
            + (u64::from(x) + u64::from(w)) * px;
        if !rect_ok || u64::from(stride) < u64::from(fw) * px || need > blob.size {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let rect = (x, y, w, hh);
        let layout = (stride as usize, offset as usize, pixels);
        if let Some(s) = self.shown.get(&id).filter(|s| s.is(rect, layout)) {
            let s = s.clone();
            self.show_blob(s);
            return RESP_OK_NODATA;
        }
        let Some(fd) = self.api.share(id) else {
            eprintln!("[fv-vmm] gpu3d : blob {id} sans segment de mémoire partagée");
            return RESP_ERR_UNSPEC;
        };
        // SAFETY: descripteur valide ; fstat sur une structure locale.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } < 0 || st.st_size <= 0 {
            return RESP_ERR_UNSPEC;
        }
        // Le segment entier : la page d'ordre de rendu suit les pixels, au-delà de la taille annoncée.
        let len = st.st_size as usize;
        if need > len as u64 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        // SAFETY: projection en lecture d'un segment partagé de `len` octets.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return RESP_ERR_UNSPEC;
        }
        let map = ScanMap { ptr: p, len };
        let sync = SyncPage::find(&map, need as usize);
        let at = u64::from(offset) + u64::from(y) * u64::from(stride) + u64::from(x) * px;
        let desc = Desc {
            width: w,
            height: hh,
            stride,
            format,
            offset: at,
            sync: sync.map_or(0, |s| s.at() as u64),
        };
        // Borne la mémoire projetée ; les images encore utilisées reviennent d'elles-mêmes.
        if self.shown.len() >= MAX_SHOWN {
            self.shown.clear();
        }
        let scan = Arc::new(BlobScanout {
            res: id,
            map,
            rect,
            stride: stride as usize,
            offset: offset as usize,
            pixels,
            sync,
            direct: direct().map(|d| d.announce(fd, desc)),
        });
        self.shown.insert(id, scan.clone());
        self.show_blob(scan);
        RESP_OK_NODATA
    }

    fn show_blob(&mut self, scan: Arc<BlobScanout>) {
        self.gpu.clear_scanout(0);
        // Même taille qu'avant : pas d'attente du verrou de l'image, pris pendant une recopie.
        let (w, h) = (scan.rect.2, scan.rect.3);
        let resized = self.scan.size() != Some((w, h));
        if resized {
            self.gpu.resize_frame_pub(0, w, h);
        }
        self.scan.set(scan);
        if resized {
            // La taille a pu changer sans qu'aucun pixel n'ait varié.
            self.gpu.shared.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    // ---- Moteur OpenGL (`vrend`), étape 20c ---------------------------------------------------

    /// `RESOURCE_CREATE_3D` : texture, tampon, etc. du moteur OpenGL.
    fn gl_create_3d(&mut self, b: &[u8]) -> u32 {
        let (mut args, est) = match parse_create_3d(b) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let id = args.handle;
        // Un identifiant ne peut désigner qu'une seule ressource (2D, blob ou `vrend`).
        if self.res.contains_key(&id) || self.gpu.has_resource(id) {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if let Err(e) = self.vres.can_create(id, est) {
            return e;
        }
        let r = self.api.resource_create(&mut args);
        if r != 0 {
            if self.trace {
                eprintln!("[fv-vmm] gpu3d : création 3D {args:?} refusée par vrend ({r})");
            }
            return RESP_ERR_UNSPEC;
        }
        self.vres.insert(args, est);
        RESP_OK_NODATA
    }

    /// `RESOURCE_ATTACH_BACKING` / `RESOURCE_DETACH_BACKING` d'une ressource `vrend`.
    fn gl_backing(&mut self, kind: u32, b: &[u8]) -> u32 {
        if kind == CMD_RESOURCE_DETACH_BACKING {
            let Some(id) = le32(b, 0) else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            if !self.vres.contains(id) {
                return RESP_ERR_INVALID_RESOURCE_ID;
            }
            self.detach_gl_backing(id);
            return RESP_OK_NODATA;
        }
        let (id, entries) = match parse_attach_backing(b) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if !self.vres.contains(id) {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if self.vbacking.contains_key(&id) {
            return RESP_ERR_UNSPEC;
        }
        if self.iov_count() + entries.len() > MAX_TOTAL_IOV {
            return RESP_ERR_OUT_OF_MEMORY;
        }
        let mut iov = Vec::with_capacity(entries.len());
        let mut total = 0u64;
        for (addr, len) in entries {
            let Some(p) = self.mem.host_ptr_at(addr, u64::from(len)) else {
                return RESP_ERR_UNSPEC;
            };
            total += u64::from(len);
            iov.push(libc::iovec {
                iov_base: p.cast(),
                iov_len: len as usize,
            });
        }
        let mut back = GlBacking(iov);
        // SAFETY: le tampon d'`iovec` est conservé dans `vbacking` (adresse stable) jusqu'au détachement.
        let r = unsafe { self.api.attach_iov(id, &mut back.0) };
        if r != 0 {
            return RESP_ERR_UNSPEC;
        }
        self.vres.set_backing_len(id, total);
        self.vbacking.insert(id, back);
        RESP_OK_NODATA
    }

    fn detach_gl_backing(&mut self, id: u32) {
        if self.vbacking.remove(&id).is_some() {
            self.api.detach_iov(id);
        }
        self.vres.set_backing_len(id, 0);
    }

    /// Libère une ressource `vrend` (support détaché d'abord) et ce qui s'y rattache.
    fn drop_gl_res(&mut self, id: u32) {
        if self.vres.remove(id).is_none() {
            return;
        }
        for g in &mut self.gl_scan {
            if g.as_ref().is_some_and(|g| g.res == id) {
                *g = None;
            }
        }
        if self.vbacking.remove(&id).is_some() {
            self.api.detach_iov(id);
        }
        self.api.resource_unref(id);
    }

    /// `TRANSFER_TO_HOST_3D` (support de l'invité vers la texture hôte) ou `TRANSFER_FROM_HOST_3D`.
    fn gl_transfer(&mut self, h: &Hdr, b: &[u8]) -> u32 {
        let t = match parse_transfer(b) {
            Ok(t) => t,
            Err(e) => return e,
        };
        let Some(res) = self.vres.get(t.resource) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if let Err(e) = res.check_transfer(&t) {
            return e;
        }
        if h.ctx != 0 && !self.vrend_ctxs.contains(&h.ctx) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        let mut vb: VBox = t.vbox;
        // Le support attaché borne la copie (`check_transfer`).
        let r = self.api.transfer(
            h.kind == CMD_TRANSFER_TO_HOST_3D,
            t.resource,
            h.ctx,
            t.level,
            t.stride,
            t.layer_stride,
            &mut vb,
            t.offset,
        );
        if r != 0 {
            if self.trace {
                eprintln!(
                    "[fv-vmm] gpu3d : transfert {:#x} ressource {} : {r}",
                    h.kind, t.resource
                );
            }
            return RESP_ERR_UNSPEC;
        }
        RESP_OK_NODATA
    }

    /// Forme du curseur : ressource 2D, ou texture `vrend` relue depuis l'hôte.
    fn cursor(&mut self, cmd: &[u8]) {
        for i in 0..self.gl_scan.len() {
            let shared = self.gpu.output(i).clone();
            shared.cursor_command(i as u32, cmd, |id| match self.gpu.resource_pixels(id) {
                None => self.gl_cursor_pixels(id),
                found => found,
            });
        }
    }

    fn gl_cursor_pixels(&mut self, id: u32) -> Option<(u32, u32, Vec<u8>)> {
        let a = self.vres.get(id)?.args;
        let l = format_layout(a.format)?;
        if a.target != 2 || a.width == 0 || a.height == 0 || a.width > 256 || a.height > 256 {
            return None;
        }
        let mut vb = VBox {
            x: 0,
            y: 0,
            z: 0,
            w: a.width,
            h: a.height,
            d: 1,
        };
        let mut buf = match self.api.read_pixels(id, &mut vb, <[u8]>::to_vec) {
            Ok(v) => v,
            Err(r) => {
                if self.trace {
                    eprintln!("[fv-vmm] gpu3d : lecture du curseur {id} : {r}");
                }
                return None;
            }
        };
        // Le quatrième octet du pixel est celui que les trois couleurs n'occupent pas.
        let alpha = 6 - l.iter().sum::<usize>();
        for px in buf.chunks_exact_mut(4) {
            let v = [px[l[0]], px[l[1]], px[l[2]], px[alpha]];
            px.copy_from_slice(&v);
        }
        Some((a.width, a.height, buf))
    }

    /// `SET_SCANOUT` sur une ressource `vrend` : l'écran est relu depuis la texture hôte.
    fn gl_set_scanout(&mut self, b: &[u8]) -> u32 {
        let (x, y, w, h, sid, rid) = match parse_set_scanout(b) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let sid = sid as usize;
        if sid >= self.gl_scan.len() {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(res) = self.vres.get(rid) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let a = res.args;
        let Some(layout) = format_layout(a.format) else {
            if self.trace {
                eprintln!(
                    "[fv-vmm] gpu3d : format d'écran {} non pris en charge",
                    a.format
                );
            }
            return RESP_ERR_INVALID_PARAMETER;
        };
        let within = u64::from(x) + u64::from(w) <= u64::from(a.width)
            && u64::from(y) + u64::from(h) <= u64::from(a.height);
        if a.target != 2 || w == 0 || h == 0 || !within || !scanout_size_ok(w, h) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        if sid == 0 {
            self.scan.clear();
        }
        self.gpu.clear_scanout(sid);
        self.gpu.resize_frame_pub(sid, w, h);
        self.gl_scan[sid] = Some(GlScanout {
            res: rid,
            rect: (x, y, w, h),
            layout,
            dirty: true,
            last: Instant::now() - REFRESH,
        });
        self.refresh_gl_output(sid, true);
        // La taille a pu changer sans qu'aucun pixel n'ait varié.
        self.gpu
            .output(sid)
            .generation
            .fetch_add(1, Ordering::AcqRel);
        RESP_OK_NODATA
    }

    /// `RESOURCE_FLUSH` d'une ressource `vrend` : relit l'écran si c'est le scanout.
    fn gl_flush(&mut self, b: &[u8]) -> u32 {
        let Some(rid) = le32(b, 16) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if !self.vres.contains(rid) {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        for g in self.gl_scan.iter_mut().flatten().filter(|g| g.res == rid) {
            g.dirty = true;
        }
        self.refresh_gl_scanouts();
        RESP_OK_NODATA
    }

    fn refresh_gl_scanouts(&mut self) {
        for i in 0..self.gl_scan.len() {
            self.refresh_gl_output(i, false);
        }
    }

    /// Relit l'écran `vrend` vers l'image présentée si le contenu a pu changer. Hors `force`, au
    /// plus une lecture par période de rafraîchissement (la lecture synchronise avec le GPU).
    fn refresh_gl_output(&mut self, i: usize, force: bool) {
        let Some(g) = self.gl_scan[i].as_mut() else {
            return;
        };
        if !g.dirty || (!force && g.last.elapsed() < REFRESH) {
            return;
        }
        g.dirty = false;
        g.last = Instant::now();
        let (x, y, w, h) = g.rect;
        let mut vb = VBox {
            x,
            y,
            z: 0,
            w,
            h,
            d: 1,
        };
        let (w, h) = (w as usize, h as usize);
        let (l, shared) = (g.layout, self.gpu.output(i));
        // Copie les pixels vers l'image présentée ; vrai si elle a changé.
        let present = |buf: &[u8]| {
            let mut f = shared.frame.lock().unwrap();
            if f.width as usize != w || f.height as usize != h {
                return false;
            }
            let mut changed = false;
            for (dst, src) in f.pixels.chunks_exact_mut(4).zip(buf.chunks_exact(4)) {
                let px = [src[l[0]], src[l[1]], src[l[2]], 0xff];
                if dst != px {
                    dst.copy_from_slice(&px);
                    changed = true;
                }
            }
            changed
        };
        match self.api.read_pixels(g.res, &mut vb, present) {
            Ok(true) => {
                shared.generation.fetch_add(1, Ordering::AcqRel);
            }
            Ok(false) => {}
            Err(r) => {
                if self.trace {
                    eprintln!("[fv-vmm] gpu3d : lecture de l'écran {} : {r}", g.res);
                }
            }
        }
    }

    /// `(version, taille)` d'un capset. Sans moteur OpenGL, « virgl » n'annonce que la présentation blt : capacités
    /// vides.
    fn cap_set(&self, id: u32) -> (u32, u32) {
        if !self.gl && id == virgl::CAPSET_VIRGL {
            return (1, 4);
        }
        self.api.cap_set(id)
    }

    fn capset_info(&mut self, b: &[u8]) -> (u32, Vec<u8>) {
        let Some(index) = le32(b, 0) else {
            return (RESP_ERR_INVALID_PARAMETER, Vec::new());
        };
        let mut e = vec![0u8; 16];
        if let Some(&id) = self.capsets.get(index as usize) {
            let (ver, size) = self.cap_set(id);
            e[0..4].copy_from_slice(&id.to_le_bytes());
            e[4..8].copy_from_slice(&ver.to_le_bytes());
            e[8..12].copy_from_slice(&size.to_le_bytes());
        }
        (RESP_OK_CAPSET_INFO, e)
    }

    fn capset(&mut self, b: &[u8]) -> (u32, Vec<u8>) {
        let (Some(id), Some(ver)) = (le32(b, 0), le32(b, 4)) else {
            return (RESP_ERR_INVALID_PARAMETER, Vec::new());
        };
        let (_, size) = self.cap_set(id);
        if size == 0 || !self.capsets.contains(&id) {
            return (RESP_ERR_INVALID_PARAMETER, Vec::new());
        }
        let mut data = vec![0u8; size as usize];
        if self.gl || id != virgl::CAPSET_VIRGL {
            self.api.fill_caps(id, ver, &mut data);
        }
        (RESP_OK_CAPSET, data)
    }
}

/// Arrête proprement le fil de travail du GPU 3D à la fin du processus (contextes, ressources et
/// journal de commandes libérés/écrits avant la sortie). Attend au plus `limit` : le fil peut être
/// bloqué dans la bibliothèque de rendu.
pub fn shutdown_worker(limit: Duration) {
    let Some((tx, th)) = ACTIVE.lock().unwrap().take() else {
        return;
    };
    let _ = tx.send(Msg::Quit);
    let (done_tx, done_rx) = channel();
    let _ = std::thread::Builder::new()
        .name("gpu3d-join".into())
        .spawn(move || {
            let _ = th.join();
            let _ = done_tx.send(());
        });
    if done_rx.recv_timeout(limit).is_err() {
        eprintln!("[fv-vmm] gpu3d : le fil du GPU 3D ne s'est pas arrêté en {limit:?}");
    }
}

/// Crée le virtio-gpu 3D : `hostmem_size` octets de fenêtre (puissance de 2), `mapper` pour
/// l'insertion des blobs dans l'espace de l'invité, `prefix` : pile 3D imposée (sinon recherche), `extra` : sorties en plus
/// de la première (Linux).
#[allow(clippy::too_many_arguments)] // reflète les réglages de la machine (un argument par option)
pub fn new_gpu3d(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    size: (u32, u32),
    hostmem_size: u64,
    mapper: Box<dyn Mapper>,
    prefix: Option<&std::path::Path>,
    opengl: bool,
    extra: u16,
) -> Result<(VirtioPci, Vec<GpuHandle>), String> {
    if let Some((tx, th)) = ACTIVE.lock().unwrap().take() {
        let _ = tx.send(Msg::Quit);
        let _ = th.join();
    }
    let max_pixels = MAX_SIZE.0 as usize * MAX_SIZE.1 as usize * 4;
    let api = Engine::open(prefix, opengl, &mem, max_pixels)?;
    let wanted: &[u32] = if opengl {
        &[
            virgl::CAPSET_VIRGL,
            virgl::CAPSET_VIRGL2,
            virgl::CAPSET_VENUS,
        ]
    } else {
        &[virgl::CAPSET_VENUS, virgl::CAPSET_NEPTUNE]
    };
    let mut capsets: Vec<u32> = wanted
        .iter()
        .copied()
        .filter(|id| api.cap_set(*id).1 > 0)
        .collect();
    if capsets.is_empty() {
        return Err("virglrenderer n'offre ni Venus ni Neptune".into());
    }
    if !opengl {
        // Copies de présentation des programmes Direct3D d'avant 2015 (`gpu_blt`).
        capsets.push(virgl::CAPSET_VIRGL);
    }
    if opengl && !capsets.contains(&virgl::CAPSET_VIRGL) && !capsets.contains(&virgl::CAPSET_VIRGL2)
    {
        return Err("virglrenderer n'offre pas le moteur OpenGL (capsets virgl)".into());
    }
    let hostmem = HostMem::new(hostmem_size, mapper, crate::hvf::ipa_page())?;
    hostmem.register_active();
    let shared = Shared::with_refresh(size.0, size.1, crate::screen::refresh(), 0);
    let (tx, rx) = channel();
    let done = Arc::new(Mutex::new(Vec::new()));
    let epoch = Arc::new(AtomicU64::new(0));
    let flight = Arc::new(Flight::default());
    let front = Front {
        flight: flight.clone(),
        shared: shared.clone(),
        tx: tx.clone(),
        done: done.clone(),
        epoch,
        num_capsets: capsets.len() as u32,
        outputs: 1 + u32::from(extra),
    };
    // Linux (`opengl`) : registres avant la fenêtre des blobs, comme QEMU, pour que le firmware
    // pilote la carte et affiche GRUB. Windows garde l'ordre historique (firmware sans la carte).
    let (regs_bar, hostmem_bar) = if opengl { (2, 4) } else { (4, HOSTMEM_BAR) };
    let (mut pci, core) = VirtioPci::new_at(
        regs_bar,
        super::virtio_gpu::DEVICE_TYPE_GPU,
        0x03_8000,
        VirtioCore::new(mem.clone(), irq, Box::new(front)).with_msix(msi),
    );
    let hm = hostmem.clone();
    let hook: BarHook = Arc::new(move |b| hm.set_base(b));
    pci.add_shared_memory(hostmem_bar, hostmem_size, SHM_ID_HOST_VISIBLE, hook);
    let mut gpu = VirtioGpu::state(shared.clone(), mem.clone());
    gpu.add_outputs(extra);
    let handles = (0..=extra)
        .map(|i| GpuHandle::new(gpu.output(i.into()).clone(), core.clone()))
        .collect();

    // Clôtures retirées → fil de travail.
    let fence_tx = tx.clone();
    virgl::set_fence_sink(Some(Box::new(move |e| {
        let _ = fence_tx.send(Msg::Fence(e));
    })));

    let poll_override = std::env::var("FV_VMM_3D_FENCE_POLL_US")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|us| Duration::from_micros(us.clamp(50, 100_000)));
    let weak: Arc<OnceLock<Weak<Mutex<VirtioCore>>>> = Arc::new(OnceLock::new());
    let _ = weak.set(Arc::downgrade(&core.0));
    let scan = Presenter::new(shared.clone()).map_err(|e| format!("fil de l'écran 3D : {e}"))?;
    let worker = Worker {
        flight,
        ticket: None,
        blob_budget: host_blob_budget(hostmem_size, host_ram()),
        api,
        gpu,
        mem,
        hostmem,
        capsets,
        ctxs: HashSet::new(),
        res: HashMap::new(),
        pending: Vec::new(),
        late: VecDeque::new(),
        scan,
        done,
        core: weak,
        trace: std::env::var_os("FV_VMM_TRACE_GPU3D").is_some(),
        gl: opengl,
        vrend_ctxs: HashSet::new(),
        blt: Blt::default(),
        vres: GlTable::default(),
        vbacking: HashMap::new(),
        gl_scan: (0..=extra).map(|_| None).collect(),
        shown: HashMap::new(),
        ring: CmdRing::from_env(),
        ring_dumped: false,
        slow_logged: 0,
        fence_poll: poll_override.unwrap_or(FENCE_POLL),
        fence_poll_fixed: poll_override.is_some(),
    };
    let th = std::thread::Builder::new()
        .name("virtio-gpu3d".into())
        .spawn(move || worker.run(rx))
        .map_err(|e| format!("fil du GPU 3D : {e}"))?;
    *ACTIVE.lock().unwrap() = Some((tx, th));
    Ok((pci, handles))
}

#[cfg(test)]
mod tests {
    use super::super::virtio::testutil::*;
    use super::*;

    #[allow(clippy::type_complexity)] // banc d'essai : les quatre bouts du transport
    fn front() -> (Rig, Receiver<Msg>, Arc<Mutex<Vec<Done>>>, Arc<Flight>) {
        let (tx, rx) = channel();
        let done = Arc::new(Mutex::new(Vec::new()));
        let flight = Arc::new(Flight::default());
        let f = Front {
            shared: Shared::new(640, 480),
            tx,
            done: done.clone(),
            epoch: Arc::new(AtomicU64::new(0)),
            num_capsets: 0,
            outputs: 1,
            flight: flight.clone(),
        };
        (Rig::new(Box::new(f)), rx, done, flight)
    }

    /// Publie `n` fois la même chaîne et fixe l'index disponible à `idx`.
    fn offer(r: &mut Rig, q: usize, idx: u16) {
        r.post(
            q,
            &[(q_data(q), 24, false), (q_data(q) + 0x100, 24, true)],
            0,
        );
        for slot in 0..64u64 {
            r.mem.write_u16(q_avail(q) + 4 + 2 * slot, 0);
        }
        r.mem.write_u16(q_avail(q) + 2, idx);
        r.kick(q);
    }

    #[test]
    fn commandes_en_vol_bornees_a_la_file() {
        let (mut r, rx, done, flight) = front();
        // La file de test compte 64 entrées.
        offer(&mut r, 0, 64);
        let mut got: Vec<Msg> = rx.try_iter().collect();
        assert_eq!(got.len(), 64);
        // L'invité republie sans attendre les réponses : rien de plus n'est pris.
        r.mem.write_u16(q_avail(0) + 2, 128);
        r.kick(0);
        assert!(rx.try_recv().is_err());
        assert!(flight.stalled.load(Ordering::SeqCst));
        // Une réponse remise libère une place.
        let Msg::Cmd {
            epoch,
            chain,
            mut ticket,
            ..
        } = got.pop().unwrap()
        else {
            panic!("commande attendue");
        };
        ticket.free_bytes();
        done.lock().unwrap().push(Done {
            _ticket: ticket,
            epoch,
            chain,
            resp: vec![0; 24],
        });
        r.core.lock().unwrap().poll();
        assert_eq!(rx.try_iter().count(), 1);
        drop(got);
    }

    #[test]
    fn index_disponible_incoherent_ignore() {
        let (mut r, rx, _done, _flight) = front();
        offer(&mut r, 0, 65);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn curseur_borne_quand_le_fil_de_travail_est_en_retard() {
        let (mut r, rx, _done, flight) = front();
        offer(&mut r, 1, 64);
        r.mem.write_u16(q_avail(1) + 2, 128);
        r.kick(1);
        assert_eq!(flight.cursors.load(Ordering::SeqCst), 64);
        assert_eq!(rx.try_iter().count(), 64);
        assert_eq!(flight.cursors.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn budget_des_blobs_et_taille_d_ecran() {
        const G: u64 = 1 << 30;
        assert_eq!(host_blob_budget(4 * G, 8 * G), 4 * G);
        assert_eq!(host_blob_budget(4 * G, 16 * G), 8 * G);
        assert_eq!(host_blob_budget(4 * G, 128 * G), 8 * G);
        assert!(blob_fits(7 * G, G, 8 * G));
        assert!(!blob_fits(7 * G, G + 1, 8 * G));
        assert!(!blob_fits(u64::MAX, 1, 8 * G));
        assert!(scanout_size_ok(8192, 8192));
        assert!(!scanout_size_ok(8193, 1) && !scanout_size_ok(1, 8193));
        assert!(host_ram() >= G);
    }
}
