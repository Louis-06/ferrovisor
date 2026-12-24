//! Capture de trafic (étape 15c) : tampon circulaire en mémoire, filtre à la capture, écriture
//! continue facultative en pcapng, lecture par pages, détails d'un paquet, suivi de flux TCP.
//!
//! Coût nul quand aucune capture n'est active : le démon ne consulte que `CaptureHub::is_active`
//! (un chargement atomique) avant d'appeler `record`.

use std::collections::VecDeque;
use std::io::{BufWriter, Write};
use std::net::IpAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::analyze::{dissect, hex_encode, hexdump, tcp_segment, TreeNode, TCP_ACK, TCP_SYN};
use crate::capfilter::Filter;
use crate::pcapng;

/// Sort d'une trame dans le réseau virtuel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Livrée (ou transmise) normalement.
    Pass,
    /// Bloquée par le pare-feu de la carte.
    Firewall,
    /// Abandonnée : câble débranché.
    Cable,
    /// Perdue volontairement par le lien dégradé de la carte (perte simulée, étape 15d).
    Loss,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Pass => "",
            Verdict::Firewall => "bloqué",
            Verdict::Cable => "câble débranché",
            Verdict::Loss => "perte simulée",
        }
    }
}

/// Où la trame a été vue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    /// Émise par la VM (entre dans le commutateur).
    FromVm,
    /// Livrée à la VM.
    ToVm,
    /// Émise par la passerelle du réseau (DHCP, DNS, NAT).
    FromGateway,
    /// Venue du réseau réel (pont) ou du Mac (hôte seul) par l'assistant privilégié : entre dans
    /// le commutateur (étape 15e).
    FromUplink,
}

impl Dir {
    pub fn label(self) -> &'static str {
        match self {
            Dir::FromVm => "sortant",
            Dir::ToVm => "entrant",
            Dir::FromGateway => "passerelle",
            Dir::FromUplink => "réseau réel",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureTarget {
    /// Une carte d'une VM (`nic` absent : toutes ses cartes).
    Vm {
        vm: String,
        #[serde(default)]
        nic: Option<u32>,
    },
    /// Tout le trafic du commutateur d'un réseau.
    Network { network: String },
}

impl CaptureTarget {
    pub fn describe(&self) -> String {
        match self {
            CaptureTarget::Vm { vm, nic: Some(n) } => format!("VM {vm} carte {}", n + 1),
            CaptureTarget::Vm { vm, nic: None } => format!("VM {vm} (toutes les cartes)"),
            CaptureTarget::Network { network } => format!("réseau {network}"),
        }
    }
}

pub const DEFAULT_SNAPLEN: u32 = 262_144;
pub const DEFAULT_BUFFER: u64 = 32 << 20;
pub const MAX_CAPTURES: usize = 8;

fn default_snaplen() -> u32 {
    DEFAULT_SNAPLEN
}
fn default_buffer() -> u64 {
    DEFAULT_BUFFER
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureSpec {
    pub target: CaptureTarget,
    /// Filtre à la capture (vide : tout).
    #[serde(default)]
    pub filter: String,
    /// Fichier pcapng écrit en continu (chemin absolu).
    #[serde(default)]
    pub file: Option<String>,
    /// Remplace un fichier existant (sinon : refus).
    #[serde(default)]
    pub overwrite: bool,
    /// Octets conservés par paquet.
    #[serde(default = "default_snaplen")]
    pub snaplen: u32,
    /// Taille du tampon circulaire en mémoire.
    #[serde(default = "default_buffer")]
    pub buffer_bytes: u64,
}

impl CaptureSpec {
    pub fn new(target: CaptureTarget) -> Self {
        Self {
            target,
            filter: String::new(),
            file: None,
            overwrite: false,
            snaplen: DEFAULT_SNAPLEN,
            buffer_bytes: DEFAULT_BUFFER,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureInfo {
    pub id: u32,
    pub target: CaptureTarget,
    pub target_text: String,
    pub filter: String,
    pub file: Option<String>,
    pub snaplen: u32,
    pub buffer_bytes: u64,
    pub running: bool,
    pub started_ns: u64,
    /// Trames vues dans le périmètre de la capture, avant le filtre.
    pub seen: u64,
    /// Trames retenues par le filtre.
    pub matched: u64,
    /// Parmi elles, trames bloquées (pare-feu ou câble).
    pub blocked: u64,
    /// Paquets actuellement dans le tampon, et octets qu'ils occupent.
    pub stored: u64,
    pub stored_bytes: u64,
    /// Paquets écartés du tampon (le plus ancien est remplacé quand il est plein).
    pub overwritten: u64,
    /// Paquets écrits dans le fichier pcapng.
    pub file_packets: u64,
    /// Paquets non écrits dans le fichier (l'écriture n'a pas suivi le débit : tampon plus petit
    /// que le retard). 0 en usage normal.
    #[serde(default)]
    pub file_dropped: u64,
    pub file_error: Option<String>,
    /// Numéros du plus ancien paquet du tampon et du prochain à venir.
    pub first_seq: u64,
    pub next_seq: u64,
}

/// Une ligne de la liste de paquets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketRow {
    pub seq: u64,
    pub ts_ns: u64,
    /// Longueur d'origine et longueur conservée.
    pub len: u32,
    pub caplen: u32,
    pub dir: Dir,
    pub verdict: Verdict,
    pub iface: String,
    pub src: String,
    pub dst: String,
    pub proto: String,
    pub info: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketPage {
    pub rows: Vec<PacketRow>,
    /// À passer comme `after` pour la page suivante (lecture en direct).
    pub next: u64,
    pub first: u64,
    pub last: u64,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketDetail {
    pub row: PacketRow,
    pub tree: Vec<TreeNode>,
    /// Octets conservés, en hexadécimal.
    pub hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamChunk {
    /// 0 : client vers serveur, 1 : serveur vers client.
    pub dir: u8,
    pub hex: String,
    /// Octets manquants juste avant ce morceau (paquets absents du tampon ou tronqués).
    #[serde(default)]
    pub gap_before: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamData {
    pub client: String,
    pub server: String,
    pub packets: u32,
    pub chunks: Vec<StreamChunk>,
    pub client_bytes: u64,
    pub server_bytes: u64,
    /// Flux plus long que la limite de reconstitution.
    pub truncated: bool,
}

/// Reconstitution au plus de cette taille (par flux).
pub const MAX_STREAM: usize = 4 << 20;

// -- Capture ---------------------------------------------------------------------------------

#[derive(Clone)]
struct Stored {
    seq: u64,
    ts_ns: u64,
    orig_len: u32,
    data: Vec<u8>,
    iface: u32,
    dir: Dir,
    verdict: Verdict,
}

struct Iface {
    vm: Option<String>,
    nic: u32,
    network: String,
    name: String,
    descr: String,
}

impl Iface {
    fn label(&self) -> String {
        match &self.vm {
            Some(v) => format!("{v} carte {}", self.nic + 1),
            None => "passerelle".into(),
        }
    }
}

/// Fichier pcapng d'une capture : écrit par un fil dédié qui lit le tampon (le chemin des données
/// ne fait jamais d'entrée-sortie disque). Compteurs partagés avec la capture.
#[derive(Default)]
struct FileCtl {
    packets: AtomicU64,
    /// Paquets sortis du tampon avant d'avoir pu être écrits (disque trop lent pour le débit).
    dropped: AtomicU64,
    error: Mutex<Option<String>>,
}

/// En dessous de cet espace libre sur le volume, l'écriture s'arrête : un fichier sans limite
/// remplirait le disque du Mac.
const MIN_FREE: u64 = 2 << 30;
/// Espacement des contrôles d'espace libre (jamais à chaque paquet).
const FREE_CHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// Espace disponible sur le volume du fichier ; `None` si inconnu (on continue alors d'écrire).
fn free_space(f: &std::fs::File) -> Option<u64> {
    // SAFETY: structure remplie par l'appel sur un descripteur valide.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::fstatvfs(f.as_raw_fd(), &mut s) == 0)
            .then(|| u64::from(s.f_bavail).saturating_mul(s.f_frsize as u64))
    }
}

struct CapState {
    ring: VecDeque<Stored>,
    ring_bytes: usize,
    next_seq: u64,
    ifaces: Vec<Iface>,
}

pub struct Ev<'a> {
    pub network: &'a str,
    pub vm: Option<&'a str>,
    pub nic: u32,
    pub dir: Dir,
}

pub struct Capture {
    pub id: u32,
    spec: CaptureSpec,
    filter: Filter,
    running: std::sync::atomic::AtomicBool,
    started_ns: u64,
    seen: AtomicU64,
    matched: AtomicU64,
    blocked: AtomicU64,
    overwritten: AtomicU64,
    fctl: FileCtl,
    /// Numéro suivant le dernier paquet déjà exporté (le démon attend avant de quitter sinon).
    exported: AtomicU64,
    /// Compteur de captures actives du concentrateur (le fil d'écriture peut arrêter la capture).
    active: Arc<AtomicUsize>,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
    st: Mutex<CapState>,
}

/// Surcoût mémoire compté par paquet en plus de ses octets.
const PKT_OVERHEAD: usize = 64;

pub fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

fn direction_flag(d: Dir) -> u32 {
    match d {
        Dir::FromVm => 2,
        Dir::ToVm => 1,
        Dir::FromGateway | Dir::FromUplink => 0,
    }
}

fn comment_of(v: Verdict, d: Dir) -> Option<String> {
    let sens = match d {
        Dir::FromVm => "sortant",
        Dir::ToVm => "entrant",
        Dir::FromGateway => "passerelle",
        Dir::FromUplink => "réseau réel",
    };
    match v {
        Verdict::Pass => None,
        Verdict::Firewall => Some(format!("BLOQUÉ par le pare-feu ({sens})")),
        Verdict::Cable => Some(format!("ABANDONNÉ : câble débranché ({sens})")),
        Verdict::Loss => Some(format!("PERDU : perte simulée du lien dégradé ({sens})")),
    }
}

impl CapState {
    fn iface_for(&mut self, ev: &Ev) -> u32 {
        let (name, descr) = match (ev.vm, ev.dir) {
            (Some(v), _) => (
                format!("{v}/carte{}", ev.nic + 1),
                format!("réseau {}", ev.network),
            ),
            (None, Dir::FromUplink) => (
                format!("réseau-réel/{}", ev.network),
                format!("réseau {}", ev.network),
            ),
            (None, _) => (
                format!("passerelle/{}", ev.network),
                format!("réseau {}", ev.network),
            ),
        };
        if let Some(i) = self.ifaces.iter().position(|i| {
            i.vm.as_deref() == ev.vm && i.nic == ev.nic && i.network == ev.network && i.name == name
        }) {
            return i as u32;
        }
        self.ifaces.push(Iface {
            vm: ev.vm.map(String::from),
            nic: ev.nic,
            network: ev.network.to_string(),
            name,
            descr,
        });
        (self.ifaces.len() - 1) as u32
    }
}

impl Capture {
    fn wants(&self, ev: &Ev, v: Verdict) -> bool {
        match &self.spec.target {
            CaptureTarget::Vm { vm, nic } => {
                ev.vm == Some(vm.as_str())
                    && (nic.is_none() || *nic == Some(ev.nic))
                    && matches!(ev.dir, Dir::FromVm | Dir::ToVm)
            }
            CaptureTarget::Network { network } => {
                ev.network == network
                    && match ev.dir {
                        Dir::FromVm | Dir::FromGateway | Dir::FromUplink => true,
                        // Vu à l'entrée du commutateur ; la remise n'ajoute que les pertes.
                        Dir::ToVm => v != Verdict::Pass,
                    }
            }
        }
    }

    fn offer(&self, ev: &Ev, v: Verdict, frame: &[u8], ts: u64) {
        if !self.wants(ev, v) {
            return;
        }
        self.seen.fetch_add(1, Ordering::Relaxed);
        if !self.filter.matches(frame, v) {
            return;
        }
        self.matched.fetch_add(1, Ordering::Relaxed);
        if v != Verdict::Pass {
            self.blocked.fetch_add(1, Ordering::Relaxed);
        }
        let cap = frame.len().min(self.spec.snaplen as usize);
        let data = frame[..cap].to_vec();
        let mut st = self.st.lock().unwrap();
        let iface = st.iface_for(ev);
        let seq = st.next_seq;
        st.next_seq += 1;
        st.ring_bytes += data.len() + PKT_OVERHEAD;
        st.ring.push_back(Stored {
            seq,
            ts_ns: ts,
            orig_len: frame.len() as u32,
            data,
            iface,
            dir: ev.dir,
            verdict: v,
        });
        let limit = self.spec.buffer_bytes as usize;
        while st.ring_bytes > limit && st.ring.len() > 1 {
            if let Some(p) = st.ring.pop_front() {
                st.ring_bytes -= p.data.len() + PKT_OVERHEAD;
                self.overwritten.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn info(&self) -> CaptureInfo {
        let st = self.st.lock().unwrap();
        CaptureInfo {
            id: self.id,
            target: self.spec.target.clone(),
            target_text: self.spec.target.describe(),
            filter: self.filter.text().to_string(),
            file: self.spec.file.clone(),
            snaplen: self.spec.snaplen,
            buffer_bytes: self.spec.buffer_bytes,
            running: self.is_running(),
            started_ns: self.started_ns,
            seen: self.seen.load(Ordering::Relaxed),
            matched: self.matched.load(Ordering::Relaxed),
            blocked: self.blocked.load(Ordering::Relaxed),
            stored: st.ring.len() as u64,
            stored_bytes: st.ring_bytes as u64,
            overwritten: self.overwritten.load(Ordering::Relaxed),
            file_packets: self.fctl.packets.load(Ordering::Relaxed),
            file_dropped: self.fctl.dropped.load(Ordering::Relaxed),
            file_error: self.fctl.error.lock().unwrap().clone(),
            first_seq: st.ring.front().map_or(st.next_seq, |p| p.seq),
            next_seq: st.next_seq,
        }
    }

    fn row_of(p: &Stored, label: &str) -> PacketRow {
        let d = dissect(&p.data);
        PacketRow {
            seq: p.seq,
            ts_ns: p.ts_ns,
            len: p.orig_len,
            caplen: p.data.len() as u32,
            dir: p.dir,
            verdict: p.verdict,
            iface: label.to_string(),
            src: d.src,
            dst: d.dst,
            proto: d.proto,
            info: d.info,
        }
    }

    /// Copie jusqu'à `n` paquets à partir du numéro `cursor` (sous verrou, brièvement).
    #[allow(clippy::type_complexity)]
    fn chunk(&self, cursor: u64, n: usize) -> (Vec<(Stored, String)>, u64, u64, u64) {
        let st = self.st.lock().unwrap();
        let first = st.ring.front().map_or(st.next_seq, |p| p.seq);
        let start = cursor.max(first);
        let idx = (start - first) as usize;
        let v: Vec<(Stored, String)> = st
            .ring
            .iter()
            .skip(idx)
            .take(n)
            .map(|p| (p.clone(), st.ifaces[p.iface as usize].label()))
            .collect();
        let next = v.last().map_or(start.max(cursor), |(p, _)| p.seq + 1);
        (v, next, first, st.next_seq - 1)
    }

    /// Page de paquets numérotés à partir de `after` (inclus), au plus `max` lignes retenues par
    /// le filtre d'affichage. `next` permet de continuer (lecture en direct).
    pub fn read(&self, after: u64, max: usize, display: &Filter) -> PacketPage {
        let mut rows = vec![];
        let mut cursor = after.max(1);
        'outer: loop {
            let (chunk, next, _, _) = self.chunk(cursor, 256);
            if chunk.is_empty() {
                cursor = next.max(cursor);
                break;
            }
            for (p, label) in &chunk {
                if display.matches(&p.data, p.verdict) {
                    rows.push(Self::row_of(p, label));
                    if rows.len() >= max {
                        cursor = p.seq + 1;
                        break 'outer;
                    }
                }
            }
            cursor = next;
        }
        let (first, last) = {
            let st = self.st.lock().unwrap();
            (
                st.ring.front().map_or(st.next_seq, |p| p.seq),
                st.next_seq - 1,
            )
        };
        PacketPage {
            rows,
            next: cursor,
            first,
            last,
            running: self.is_running(),
        }
    }

    fn find(&self, seq: u64) -> Result<(Stored, String), String> {
        let st = self.st.lock().unwrap();
        let first = st.ring.front().map_or(st.next_seq, |p| p.seq);
        if seq < first {
            return Err(format!(
                "le paquet {seq} n'est plus dans le tampon (le plus ancien est le {first})"
            ));
        }
        let p = st.ring.get((seq - first) as usize).ok_or_else(|| {
            format!(
                "le paquet {seq} n'existe pas (dernier : {})",
                st.next_seq.saturating_sub(1)
            )
        })?;
        Ok((p.clone(), st.ifaces[p.iface as usize].label()))
    }

    pub fn detail(&self, seq: u64) -> Result<PacketDetail, String> {
        let (p, label) = self.find(seq)?;
        let d = dissect(&p.data);
        Ok(PacketDetail {
            row: PacketRow {
                seq: p.seq,
                ts_ns: p.ts_ns,
                len: p.orig_len,
                caplen: p.data.len() as u32,
                dir: p.dir,
                verdict: p.verdict,
                iface: label,
                src: d.src,
                dst: d.dst,
                proto: d.proto,
                info: d.info,
            },
            tree: d.tree,
            hex: hex_encode(&p.data),
        })
    }

    /// Reconstitue les deux sens de la connexion TCP à laquelle appartient le paquet `seq`.
    pub fn follow(&self, seq: u64) -> Result<StreamData, String> {
        let (p0, _) = self.find(seq)?;
        let s0 = tcp_segment(&p0.data).ok_or("ce paquet n'est pas un segment TCP")?;
        let a = (s0.src, s0.sport);
        let b = (s0.dst, s0.dport);
        // Les paquets de la connexion, dans l'ordre de capture.
        let mut segs: Vec<(u64, bool, u32, u8, Vec<u8>)> = vec![]; // (seq capture, a->b, seq tcp, drapeaux, données)
        {
            let st = self.st.lock().unwrap();
            for p in &st.ring {
                let Some(s) = tcp_segment(&p.data) else {
                    continue;
                };
                let fwd = (s.src, s.sport) == a && (s.dst, s.dport) == b;
                let rev = (s.src, s.sport) == b && (s.dst, s.dport) == a;
                if fwd || rev {
                    segs.push((
                        p.seq,
                        fwd,
                        s.seq,
                        s.flags,
                        p.data[s.data.0..s.data.1].to_vec(),
                    ));
                }
            }
        }
        // Client : l'émetteur du SYN sans ACK, sinon le premier à parler.
        let a_is_client = segs
            .iter()
            .find(|s| s.3 & TCP_SYN != 0 && s.3 & TCP_ACK == 0)
            .map(|s| s.1)
            .or_else(|| segs.first().map(|s| s.1))
            .unwrap_or(true);
        let (client, server) = if a_is_client { (a, b) } else { (b, a) };
        let fmt = |x: (IpAddr, u16)| match x.0 {
            IpAddr::V4(i) => format!("{i}:{}", x.1),
            IpAddr::V6(i) => format!("[{i}]:{}", x.1),
        };
        let mut pieces: Vec<(u64, u8, usize, u64, Vec<u8>)> = vec![]; // (date, sens, rang, trou avant, données)
        let mut truncated = false;
        let mut totals = [0u64; 2];
        for dirn in 0..2u8 {
            let from_a = (dirn == 0) == a_is_client;
            let mut ds: Vec<&(u64, bool, u32, u8, Vec<u8>)> =
                segs.iter().filter(|s| s.1 == from_a).collect();
            if ds.is_empty() {
                continue;
            }
            let syn = ds
                .iter()
                .find(|s| s.3 & TCP_SYN != 0)
                .map(|s| s.2.wrapping_add(1));
            let base = syn.unwrap_or(ds[0].2);
            let ext = |s: &(u64, bool, u32, u8, Vec<u8>)| i64::from(s.2.wrapping_sub(base) as i32);
            ds.retain(|s| !s.4.is_empty());
            ds.sort_by_key(|s| (ext(s), s.0));
            let mut pos: Option<i64> = if syn.is_some() { Some(0) } else { None };
            // Date d'un morceau : le plus récent des paquets vus jusque-là dans ce sens (les
            // segments arrivés en désordre ne s'intervertissent pas avec l'autre sens).
            let (mut date, mut rank) = (0u64, 0usize);
            for s in ds {
                let start = ext(s);
                let end = start + s.4.len() as i64;
                let cur = *pos.get_or_insert(start);
                if end <= cur {
                    continue;
                }
                let gap = (start - cur).max(0) as u64;
                let skip = (cur - start).max(0) as usize;
                let data = s.4[skip..].to_vec();
                if totals[0] + totals[1] + data.len() as u64 > MAX_STREAM as u64 {
                    truncated = true;
                    break;
                }
                totals[usize::from(dirn)] += data.len() as u64;
                date = date.max(s.0);
                pieces.push((date, dirn, rank, gap, data));
                rank += 1;
                pos = Some(end);
            }
        }
        pieces.sort_by_key(|p| (p.0, p.1, p.2));
        let mut chunks: Vec<StreamChunk> = vec![];
        let mut cur: Option<(u8, u64, Vec<u8>)> = None;
        for (_, d, _, gap, data) in pieces {
            match cur.as_mut() {
                Some((cd, _, buf)) if *cd == d && gap == 0 => buf.extend_from_slice(&data),
                _ => {
                    if let Some((cd, g, buf)) = cur.take() {
                        chunks.push(StreamChunk {
                            dir: cd,
                            hex: hex_encode(&buf),
                            gap_before: g,
                        });
                    }
                    cur = Some((d, gap, data));
                }
            }
        }
        if let Some((cd, g, buf)) = cur {
            chunks.push(StreamChunk {
                dir: cd,
                hex: hex_encode(&buf),
                gap_before: g,
            });
        }
        Ok(StreamData {
            client: fmt(client),
            server: fmt(server),
            packets: segs.len() as u32,
            chunks,
            client_bytes: totals[0],
            server_bytes: totals[1],
            truncated,
        })
    }

    /// Des paquets du tampon ne sont ni exportés ni (entièrement) dans un fichier.
    fn has_unexported(&self) -> bool {
        let in_file = self.spec.file.is_some()
            && self.fctl.dropped.load(Ordering::Relaxed) == 0
            && self.fctl.error.lock().unwrap().is_none();
        let st = self.st.lock().unwrap();
        !in_file && !st.ring.is_empty() && self.exported.load(Ordering::Relaxed) < st.next_seq
    }

    /// Arrête l'enregistrement (une seule fois).
    fn halt(&self) {
        if self.running.swap(false, Ordering::Relaxed) {
            self.active.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Écrit le tampon (éventuellement filtré) dans un fichier pcapng. Renvoie le nombre de paquets.
    pub fn export(&self, path: &str, filter: &Filter, overwrite: bool) -> Result<u64, String> {
        if !path.starts_with('/') {
            return Err("chemin absolu requis".into());
        }
        let upto;
        let (packets, ifaces): (Vec<Stored>, Vec<(String, String)>) = {
            let st = self.st.lock().unwrap();
            upto = st.next_seq;
            (
                st.ring
                    .iter()
                    .filter(|p| filter.matches(&p.data, p.verdict))
                    .cloned()
                    .collect(),
                st.ifaces
                    .iter()
                    .map(|i| (i.name.clone(), i.descr.clone()))
                    .collect(),
            )
        };
        let mut f = open_out(path, overwrite)?;
        let mut w = BufWriter::new(&mut f);
        let mut out = pcapng::section_header("Ferrovisor fv-netd (export)");
        for (n, d) in &ifaces {
            out.extend(pcapng::interface_block(n, d, self.spec.snaplen));
        }
        w.write_all(&out).map_err(|e| e.to_string())?;
        for p in &packets {
            let b = pcapng::packet_block(
                p.iface,
                p.ts_ns,
                &p.data,
                p.orig_len,
                direction_flag(p.dir),
                comment_of(p.verdict, p.dir).as_deref(),
            );
            w.write_all(&b).map_err(|e| e.to_string())?;
        }
        w.flush().map_err(|e| e.to_string())?;
        self.exported.fetch_max(upto, Ordering::Relaxed);
        Ok(packets.len() as u64)
    }

    /// Texte du vidage hexadécimal d'un paquet (aide pour fvctl).
    pub fn hexdump_of(&self, seq: u64) -> Result<String, String> {
        Ok(hexdump(&self.find(seq)?.0.data))
    }
}

fn open_out(path: &str, overwrite: bool) -> Result<std::fs::File, String> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).mode(0o600);
    if overwrite {
        o.create(true).truncate(true);
    } else {
        o.create_new(true);
    }
    o.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{path} existe déjà (utilisez l'option d'écrasement)")
        } else {
            format!("{path} : {e}")
        }
    })
}

/// Fil d'écriture du fichier pcapng : copie les nouveaux paquets du tampon par lots, les écrit,
/// vide le fichier quand il n'y a plus rien à écrire, et se termine (après un dernier passage) quand
/// la capture est arrêtée.
fn file_writer(cap: Arc<Capture>, mut w: BufWriter<std::fs::File>, min_free: u64) {
    let mut checked: Option<std::time::Instant> = None;
    let mut cursor = 1u64;
    let mut ifaces_written = 0usize;
    let mut out: Vec<u8> = Vec::with_capacity(2 << 20);
    loop {
        if checked.map_or(true, |t| t.elapsed() >= FREE_CHECK) {
            checked = Some(std::time::Instant::now());
            if free_space(w.get_ref()).is_some_and(|n| n < min_free) {
                *cap.fctl.error.lock().unwrap() = Some(format!(
                    "capture arrêtée : moins de {} Mio libres sur le volume du fichier",
                    min_free >> 20
                ));
                let _ = w.flush();
                cap.halt();
                return;
            }
        }
        let running = cap.is_running();
        out.clear();
        let mut n = 0u64;
        let mut dropped = 0u64;
        {
            let st = cap.st.lock().unwrap();
            while ifaces_written < st.ifaces.len() {
                let i = &st.ifaces[ifaces_written];
                out.extend(pcapng::interface_block(&i.name, &i.descr, cap.spec.snaplen));
                ifaces_written += 1;
            }
            let first = st.ring.front().map_or(st.next_seq, |p| p.seq);
            if cursor < first {
                dropped = first - cursor;
                cursor = first;
            }
            for p in st.ring.iter().skip((cursor - first) as usize).take(2048) {
                out.extend(pcapng::packet_block(
                    p.iface,
                    p.ts_ns,
                    &p.data,
                    p.orig_len,
                    direction_flag(p.dir),
                    comment_of(p.verdict, p.dir).as_deref(),
                ));
                cursor = p.seq + 1;
                n += 1;
                if out.len() > (4 << 20) {
                    break;
                }
            }
        }
        if dropped > 0 {
            cap.fctl.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
        if !out.is_empty() {
            if let Err(e) = w.write_all(&out) {
                *cap.fctl.error.lock().unwrap() = Some(e.to_string());
                return;
            }
            cap.fctl.packets.fetch_add(n, Ordering::Relaxed);
        }
        if n == 0 {
            if let Err(e) = w.flush() {
                *cap.fctl.error.lock().unwrap() = Some(e.to_string());
                return;
            }
            if !running {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

// -- Concentrateur ---------------------------------------------------------------------------

#[derive(Default)]
pub struct CaptureHub {
    active: Arc<AtomicUsize>,
    /// Espace libre minimal des fichiers (0 : valeur par défaut ; modifiable par les tests).
    min_free: std::sync::atomic::AtomicU64,
    next_id: AtomicU32,
    caps: Mutex<Vec<Arc<Capture>>>,
}

impl CaptureHub {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU32::new(1),
            ..Self::default()
        }
    }

    /// Une capture au moins tourne (chemin rapide du démon : un seul chargement atomique).
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed) > 0
    }

    pub fn start(&self, spec: CaptureSpec) -> Result<CaptureInfo, String> {
        let filter = Filter::parse(&spec.filter).map_err(|e| e.explain(&spec.filter))?;
        let mut spec = spec;
        spec.snaplen = spec.snaplen.clamp(64, 262_144);
        spec.buffer_bytes = spec.buffer_bytes.clamp(64 << 10, 1 << 30);
        spec.filter = filter.text().to_string();
        let mut caps = self.caps.lock().unwrap();
        if caps.iter().filter(|c| c.is_running()).count() >= MAX_CAPTURES {
            return Err(format!("{MAX_CAPTURES} captures simultanées au plus"));
        }
        let file = match &spec.file {
            Some(p) => {
                if !p.starts_with('/') {
                    return Err("le fichier de capture doit être un chemin absolu".into());
                }
                let f = open_out(p, spec.overwrite)?;
                let mut w = BufWriter::with_capacity(1 << 20, f);
                w.write_all(&pcapng::section_header("Ferrovisor fv-netd"))
                    .map_err(|e| e.to_string())?;
                w.flush().map_err(|e| e.to_string())?;
                Some(w)
            }
            None => None,
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let cap = Arc::new(Capture {
            id,
            spec,
            filter,
            running: std::sync::atomic::AtomicBool::new(true),
            started_ns: now_ns(),
            seen: AtomicU64::new(0),
            matched: AtomicU64::new(0),
            blocked: AtomicU64::new(0),
            overwritten: AtomicU64::new(0),
            fctl: FileCtl::default(),
            exported: AtomicU64::new(0),
            active: self.active.clone(),
            writer: Mutex::new(None),
            st: Mutex::new(CapState {
                ring: VecDeque::new(),
                ring_bytes: 0,
                next_seq: 1,
                ifaces: vec![],
            }),
        });
        self.active.fetch_add(1, Ordering::Relaxed);
        if let Some(w) = file {
            let c2 = cap.clone();
            let min_free = match self.min_free.load(Ordering::Relaxed) {
                0 => MIN_FREE,
                n => n,
            };
            let h = std::thread::Builder::new()
                .name(format!("cap-file-{id}"))
                .spawn(move || file_writer(c2, w, min_free))
                .map_err(|e| {
                    cap.halt();
                    e.to_string()
                })?;
            *cap.writer.lock().unwrap() = Some(h);
        }
        let info = cap.info();
        caps.push(cap);
        Ok(info)
    }

    pub fn get(&self, id: u32) -> Result<Arc<Capture>, String> {
        self.caps
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.id == id)
            .cloned()
            .ok_or_else(|| format!("capture {id} inconnue"))
    }

    pub fn list(&self) -> Vec<CaptureInfo> {
        self.caps.lock().unwrap().iter().map(|c| c.info()).collect()
    }

    /// Arrête la capture (le tampon reste lisible, le fichier est vidé et fermé).
    pub fn stop(&self, id: u32) -> Result<CaptureInfo, String> {
        let c = self.get(id)?;
        c.halt();
        // Le fil d'écriture vide ce qui reste du tampon puis ferme le fichier.
        let h = c.writer.lock().unwrap().take();
        if let Some(h) = h {
            let _ = h.join();
        }
        Ok(c.info())
    }

    /// Une capture détient des paquets non exportés.
    pub fn has_unexported(&self) -> bool {
        self.caps.lock().unwrap().iter().any(|c| c.has_unexported())
    }

    /// Arrête puis libère la capture et son tampon.
    pub fn remove(&self, id: u32) -> Result<(), String> {
        self.stop(id)?;
        self.caps.lock().unwrap().retain(|c| c.id != id);
        Ok(())
    }

    /// Attend (1 s au plus) que les fichiers aient rattrapé le tampon (tests, export).
    pub fn sync_files(&self) {
        let caps: Vec<Arc<Capture>> = self.caps.lock().unwrap().iter().cloned().collect();
        let t = std::time::Instant::now();
        for c in caps {
            if c.spec.file.is_none() || !c.is_running() {
                continue;
            }
            while t.elapsed() < std::time::Duration::from_secs(1) {
                let done =
                    c.fctl.packets.load(Ordering::Relaxed) + c.fctl.dropped.load(Ordering::Relaxed);
                if done + 1 >= c.st.lock().unwrap().next_seq {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            std::thread::sleep(std::time::Duration::from_millis(40)); // vidage du tampon d'écriture
        }
    }

    /// Propose une trame aux captures en cours.
    pub fn record(&self, ev: &Ev, verdict: Verdict, frame: &[u8]) {
        let ts = now_ns();
        for c in self.caps.lock().unwrap().iter() {
            if c.is_running() {
                c.offer(ev, verdict, frame, ts);
            }
        }
    }

    /// Arrêt du démon : ferme tout.
    pub fn stop_all(&self) {
        let ids: Vec<u32> = self.caps.lock().unwrap().iter().map(|c| c.id).collect();
        for id in ids {
            let _ = self.stop(id);
        }
    }
}

// -- Rendu texte (fvctl) ---------------------------------------------------------------------

/// Heure d'un horodatage en nanosecondes Unix : `12:34:56.123456` (heure locale du Mac).
pub fn clock_text(ts_ns: u64) -> String {
    let secs = (ts_ns / 1_000_000_000) as libc::time_t;
    // SAFETY: `localtime_r` écrit dans une structure locale ; l'entrée est un entier valide.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    };
    format!(
        "{:02}:{:02}:{:02}.{:06}",
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        (ts_ns % 1_000_000_000) / 1000
    )
}

/// Rendu d'un flux TCP : `text` (caractères imprimables, le reste en `.`) ou `hex`.
pub fn render_stream(s: &StreamData, hex: bool) -> String {
    let mut out = format!(
        "Flux TCP {} (client) <-> {} (serveur) : {} paquets, {} octets vers le serveur, {} octets vers le client{}\n",
        s.client,
        s.server,
        s.packets,
        s.client_bytes,
        s.server_bytes,
        if s.truncated { " [tronqué à 4 Mio]" } else { "" }
    );
    for c in &s.chunks {
        let data = crate::analyze::hex_decode(&c.hex).unwrap_or_default();
        if c.gap_before > 0 {
            out.push_str(&format!("[... {} octets manquants ...]\n", c.gap_before));
        }
        out.push_str(&format!(
            "--- {} ({} octets) ---\n",
            if c.dir == 0 {
                "client -> serveur"
            } else {
                "serveur -> client"
            },
            data.len()
        ));
        if hex {
            out.push_str(&hexdump(&data));
        } else {
            let t: String = data
                .iter()
                .map(|b| match b {
                    b'\n' | b'\r' | b'\t' | 0x20..=0x7e => *b as char,
                    _ => '.',
                })
                .collect();
            out.push_str(&t);
            if !t.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::tests::*;
    use crate::analyze::{TCP_ACK, TCP_PSH};

    fn ev<'a>(vm: &'a str, nic: u32, dir: Dir) -> Ev<'a> {
        Ev {
            network: "partage",
            vm: Some(vm),
            nic,
            dir,
        }
    }

    fn spec(t: CaptureTarget) -> CaptureSpec {
        CaptureSpec::new(t)
    }

    fn vm_target(vm: &str, nic: Option<u32>) -> CaptureTarget {
        CaptureTarget::Vm { vm: vm.into(), nic }
    }

    #[test]
    fn periodes_de_carte_et_de_reseau() {
        let hub = CaptureHub::new();
        assert!(!hub.is_active());
        let card = hub.start(spec(vm_target("a", Some(0)))).unwrap().id;
        let all = hub.start(spec(vm_target("a", None))).unwrap().id;
        let net = hub
            .start(spec(CaptureTarget::Network {
                network: "partage".into(),
            }))
            .unwrap()
            .id;
        let other = hub
            .start(spec(CaptureTarget::Network {
                network: "lab".into(),
            }))
            .unwrap()
            .id;
        assert!(hub.is_active());
        let f = &sample_frames()[3];
        hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f); // visible partout sauf « lab »
        hub.record(&ev("a", 1, Dir::FromVm), Verdict::Pass, f); // pas la carte 0
        hub.record(&ev("a", 0, Dir::ToVm), Verdict::Pass, f); // carte : oui, réseau : non (déjà vu à l'entrée)
        hub.record(&ev("a", 0, Dir::ToVm), Verdict::Firewall, f); // les pertes à la remise : oui partout
        hub.record(
            &Ev {
                network: "partage",
                vm: None,
                nic: 0,
                dir: Dir::FromGateway,
            },
            Verdict::Pass,
            f,
        ); // réseau seul
        hub.record(&ev("b", 0, Dir::FromVm), Verdict::Pass, f); // autre VM : réseau seul
        let n = |id| hub.get(id).unwrap().info().matched;
        assert_eq!(
            n(card),
            3,
            "carte 1 de a : sortant, entrant, entrant bloqué"
        );
        assert_eq!(n(all), 4);
        assert_eq!(
            n(net),
            5,
            "sortants a0, a1, bloqué à la remise, passerelle, b"
        );
        assert_eq!(n(other), 0);
        assert_eq!(hub.get(card).unwrap().info().blocked, 1);
        hub.stop_all();
        assert!(!hub.is_active());
        // Arrêtées : plus rien n'est enregistré, mais le tampon reste lisible.
        hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f);
        assert_eq!(n(card), 3);
        assert_eq!(
            hub.get(card)
                .unwrap()
                .read(1, 100, &Filter::parse("").unwrap())
                .rows
                .len(),
            3
        );
    }

    #[test]
    fn filtre_a_la_capture_snaplen_et_horodatage() {
        let hub = CaptureHub::new();
        let mut s = spec(vm_target("a", None));
        s.filter = "port 53".into();
        s.snaplen = 64;
        let id = hub.start(s).unwrap().id;
        let frames = sample_frames();
        let t0 = now_ns();
        for f in &frames {
            hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f);
        }
        let c = hub.get(id).unwrap();
        let i = c.info();
        assert_eq!(
            (i.seen, i.matched),
            (frames.len() as u64, 2),
            "ne garde que le DNS (requête et réponse)"
        );
        let page = c.read(1, 10, &Filter::parse("").unwrap());
        assert_eq!(page.rows.len(), 2);
        assert!(page
            .rows
            .iter()
            .all(|r| r.proto == "DNS" && r.caplen <= 64 && r.len >= r.caplen));
        assert!(page.rows[0].ts_ns >= t0 && page.rows[1].ts_ns >= page.rows[0].ts_ns);
        assert_eq!(page.rows[0].iface, "a carte 1");
        // Filtre invalide : refusé avec explication.
        let mut bad = spec(vm_target("a", None));
        bad.filter = "port".into();
        assert!(hub.start(bad).unwrap_err().contains("filtre invalide"));
    }

    #[test]
    fn tampon_circulaire_borne() {
        let hub = CaptureHub::new();
        let mut s = spec(vm_target("a", None));
        s.buffer_bytes = 64 << 10;
        let id = hub.start(s).unwrap().id;
        let f = &sample_frames()[3];
        let per = f.len() + PKT_OVERHEAD;
        for _ in 0..2000 {
            hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f);
        }
        let i = hub.get(id).unwrap().info();
        assert!(
            i.stored_bytes <= 64 << 10 && i.stored as usize <= (64 << 10) / per + 1,
            "{i:?}"
        );
        assert_eq!(i.stored + i.overwritten, 2000);
        assert_eq!(i.next_seq, 2001);
        assert_eq!(i.first_seq, 2001 - i.stored);
        let c = hub.get(id).unwrap();
        // Lecture depuis un numéro évincé : repart du plus ancien.
        let p = c.read(1, 5, &Filter::parse("").unwrap());
        assert_eq!(p.rows[0].seq, i.first_seq);
        assert!(c
            .detail(1)
            .unwrap_err()
            .contains("n'est plus dans le tampon"));
        assert!(c.detail(5000).unwrap_err().contains("n'existe pas"));
        assert_eq!(c.detail(2000).unwrap().row.proto, "DNS");
    }

    #[test]
    fn lecture_par_pages_et_filtre_d_affichage() {
        let hub = CaptureHub::new();
        let id = hub.start(spec(vm_target("a", None))).unwrap().id;
        let frames = sample_frames();
        for f in &frames {
            hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f);
        }
        let c = hub.get(id).unwrap();
        let all = Filter::parse("").unwrap();
        let p1 = c.read(1, 5, &all);
        assert_eq!(
            (p1.rows.len(), p1.next, p1.first, p1.last),
            (5, 6, 1, frames.len() as u64)
        );
        let p2 = c.read(p1.next, 100, &all);
        assert_eq!(p2.rows.len(), frames.len() - 5);
        assert_eq!(p2.next, frames.len() as u64 + 1);
        // En direct : rien de nouveau, puis un paquet.
        assert!(c.read(p2.next, 10, &all).rows.is_empty());
        hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, &frames[0]);
        let p3 = c.read(p2.next, 10, &all);
        assert_eq!((p3.rows.len(), p3.rows[0].proto.as_str()), (1, "ARP"));
        // Filtre d'affichage.
        let dns = c.read(1, 100, &Filter::parse("dns").unwrap());
        assert_eq!(dns.rows.len(), 2);
        let tcp = c.read(1, 2, &Filter::parse("tcp").unwrap());
        assert_eq!((tcp.rows.len(), tcp.next), (2, tcp.rows[1].seq + 1));
    }

    #[test]
    fn detail_arbre_et_hex() {
        let hub = CaptureHub::new();
        let id = hub.start(spec(vm_target("a", None))).unwrap().id;
        hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, &sample_frames()[7]);
        let d = hub.get(id).unwrap().detail(1).unwrap();
        assert_eq!(d.row.proto, "TLS");
        assert!(d
            .tree
            .iter()
            .map(|n| n.label.as_str())
            .any(|l| l.starts_with("Ethernet")));
        assert_eq!(d.hex, hex_encode(&sample_frames()[7]));
        assert!(d
            .tree
            .iter()
            .all(|n| n.offset + n.len <= sample_frames()[7].len() + 1));
    }

    #[test]
    fn fichier_pcapng_continu_et_export() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.pcapng").to_string_lossy().into_owned();
        let hub = CaptureHub::new();
        let mut s = spec(vm_target("a", None));
        s.file = Some(path.clone());
        s.snaplen = 100;
        let id = hub.start(s.clone()).unwrap().id;
        assert!(
            hub.start(s).unwrap_err().contains("existe déjà"),
            "pas d'écrasement par défaut"
        );
        let frames = sample_frames();
        for f in &frames {
            hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f);
        }
        hub.record(&ev("a", 1, Dir::ToVm), Verdict::Firewall, &frames[6]);
        hub.record(&ev("a", 1, Dir::ToVm), Verdict::Cable, &frames[6]);
        hub.sync_files();
        let r = pcapng::read(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(r.packets.len(), frames.len() + 2);
        assert_eq!(r.ifaces.len(), 2, "une interface par carte");
        assert_eq!(r.ifaces[0].0, "a/carte1");
        assert_eq!(r.ifaces[1].0, "a/carte2");
        assert_eq!((r.ifaces[0].2, r.ifaces[0].3), (100, 9));
        assert_eq!(r.packets[7].orig_len as usize, frames[7].len());
        assert!(r.packets[7].data.len() <= 100);
        assert_eq!(r.packets[0].flags, 2);
        let n = r.packets.len();
        assert_eq!(r.packets[n - 2].flags, 1);
        assert!(r.packets[n - 2]
            .comment
            .as_deref()
            .unwrap()
            .contains("BLOQUÉ par le pare-feu (entrant)"));
        assert!(r.packets[n - 1]
            .comment
            .as_deref()
            .unwrap()
            .contains("câble débranché"));
        assert!(r.packets[..n - 2].iter().all(|p| p.comment.is_none()));
        assert!(r.packets.windows(2).all(|w| w[0].ts_ns <= w[1].ts_ns));
        let c = hub.get(id).unwrap();
        assert_eq!(c.info().file_packets, n as u64);
        // Export filtré du tampon.
        let out = dir.path().join("e.pcapng").to_string_lossy().into_owned();
        assert_eq!(
            c.export(&out, &Filter::parse("blocked").unwrap(), false)
                .unwrap(),
            2
        );
        assert!(c
            .export(&out, &Filter::parse("").unwrap(), false)
            .unwrap_err()
            .contains("existe déjà"));
        assert_eq!(
            c.export(&out, &Filter::parse("").unwrap(), true).unwrap(),
            n as u64
        );
        assert!(c
            .export("relatif.pcapng", &Filter::parse("").unwrap(), false)
            .is_err());
        assert_eq!(
            pcapng::read(&std::fs::read(&out).unwrap())
                .unwrap()
                .packets
                .len(),
            n
        );
        // Arrêt : le fichier est fermé et complet.
        hub.stop(id).unwrap();
        assert!(pcapng::read(&std::fs::read(&path).unwrap()).is_ok());
        assert!(hub.get(id).unwrap().info().file_error.is_none());
    }

    fn feed(hub: &CaptureHub, f: &[u8]) {
        hub.record(&ev("a", 0, Dir::FromVm), Verdict::Pass, f);
    }

    #[test]
    fn suivi_de_flux_tcp() {
        let hub = CaptureHub::new();
        let id = hub.start(spec(vm_target("a", None))).unwrap().id;
        let (cp, sp) = (50000, 80);
        // Client : SYN, requête en deux segments reçus dans le désordre, avec une retransmission.
        feed(&hub, &tcp_frame(cp, sp, 100, 0, TCP_SYN, &[]));
        feed(
            &hub,
            &tcp_frame_rev(sp, cp, 900, 101, TCP_SYN | TCP_ACK, &[]),
        );
        feed(&hub, &tcp_frame(cp, sp, 101, 901, TCP_ACK, &[]));
        feed(
            &hub,
            &tcp_frame(cp, sp, 107, 901, TCP_PSH | TCP_ACK, b"WORLD\n"),
        ); // 2e segment d'abord
        feed(
            &hub,
            &tcp_frame(cp, sp, 101, 901, TCP_PSH | TCP_ACK, b"HELLO "),
        ); // puis le 1er
        feed(
            &hub,
            &tcp_frame(cp, sp, 101, 901, TCP_PSH | TCP_ACK, b"HELLO "),
        ); // retransmission
        feed(
            &hub,
            &tcp_frame_rev(
                sp,
                cp,
                901,
                113,
                TCP_PSH | TCP_ACK,
                b"HTTP/1.1 200 OK\r\n\r\n",
            ),
        );
        // Un autre flux ne se mélange pas.
        feed(&hub, &tcp_frame(50001, sp, 1, 0, TCP_PSH, b"AUTRE"));
        let c = hub.get(id).unwrap();
        let s = c.follow(5).unwrap();
        assert_eq!(
            (s.client.as_str(), s.server.as_str()),
            ("10.0.2.15:50000", "93.184.216.34:80")
        );
        assert_eq!(s.packets, 7);
        let text = |c: &StreamChunk| {
            String::from_utf8(crate::analyze::hex_decode(&c.hex).unwrap()).unwrap()
        };
        // Les deux sens sont reconstitués dans l'ordre d'arrivée des paquets.
        assert_eq!(s.chunks.len(), 2, "{:?}", s.chunks);
        assert_eq!(
            (s.chunks[0].dir, text(&s.chunks[0]).as_str()),
            (0, "HELLO WORLD\n")
        );
        assert_eq!(
            (s.chunks[1].dir, text(&s.chunks[1]).as_str()),
            (1, "HTTP/1.1 200 OK\r\n\r\n")
        );
        assert_eq!((s.client_bytes, s.server_bytes), (12, 19));
        // Depuis un paquet du sens inverse : même résultat.
        assert_eq!(c.follow(7).unwrap().chunks, s.chunks);
        let r = render_stream(&s, false);
        assert!(
            r.contains("--- client -> serveur (12 octets) ---\nHELLO WORLD")
                && r.contains("--- serveur -> client")
        );
        assert!(render_stream(&s, true).contains("48 45 4c 4c 4f"));
        assert!(c.follow(1).is_ok());
        assert!(hub.get(id).unwrap().follow(500).is_err());
    }

    #[test]
    fn suivi_de_flux_avec_trou_et_non_tcp() {
        let hub = CaptureHub::new();
        let id = hub.start(spec(vm_target("a", None))).unwrap().id;
        feed(&hub, &tcp_frame(1, 2, 10, 0, TCP_SYN, &[]));
        feed(&hub, &tcp_frame(1, 2, 11, 0, TCP_ACK, b"AAAA"));
        feed(&hub, &tcp_frame(1, 2, 20, 0, TCP_ACK, b"BBBB")); // 11+4=15 → 5 octets manquants
        feed(&hub, &sample_frames()[3]);
        let c = hub.get(id).unwrap();
        let s = c.follow(2).unwrap();
        assert_eq!(s.chunks.len(), 2);
        assert_eq!((s.chunks[1].gap_before, s.chunks[1].dir), (5, 0));
        assert!(render_stream(&s, false).contains("5 octets manquants"));
        assert!(c.follow(4).unwrap_err().contains("pas un segment TCP"));
    }

    #[test]
    fn limites_de_configuration() {
        let hub = CaptureHub::new();
        let mut s = spec(vm_target("a", None));
        s.snaplen = 1;
        s.buffer_bytes = 1;
        let i = hub.start(s).unwrap();
        assert_eq!((i.snaplen, i.buffer_bytes), (64, 64 << 10));
        for _ in 0..MAX_CAPTURES {
            let _ = hub.start(spec(vm_target("a", None)));
        }
        assert!(hub
            .start(spec(vm_target("a", None)))
            .unwrap_err()
            .contains("simultanées"));
        let mut r = spec(vm_target("a", None));
        r.file = Some("relatif.pcapng".into());
        hub.stop_all();
        assert!(hub.start(r).unwrap_err().contains("chemin absolu"));
        hub.remove(1).unwrap();
        assert!(hub.get(1).is_err());
    }

    #[test]
    fn disque_presque_plein_arrete_la_capture_et_donnees_a_exporter() {
        let dir = tempfile::tempdir().unwrap();
        let hub = CaptureHub::new();
        let target = CaptureTarget::Network {
            network: "n".into(),
        };
        let ev = Ev {
            network: "n",
            vm: Some("v"),
            nic: 0,
            dir: Dir::FromVm,
        };
        // Sans fichier : les paquets sont à exporter, puis ne le sont plus.
        let id = hub.start(CaptureSpec::new(target.clone())).unwrap().id;
        assert!(!hub.has_unexported());
        hub.record(&ev, Verdict::Pass, &[0u8; 60]);
        hub.stop(id).unwrap();
        assert!(hub.has_unexported());
        let out = dir.path().join("x.pcapng");
        hub.get(id)
            .unwrap()
            .export(out.to_str().unwrap(), &Filter::parse("").unwrap(), false)
            .unwrap();
        assert!(!hub.has_unexported());
        // Seuil d'espace libre inatteignable : arrêt propre avec la raison.
        hub.min_free.store(u64::MAX, Ordering::Relaxed);
        let mut spec = CaptureSpec::new(target);
        spec.file = Some(dir.path().join("y.pcapng").to_string_lossy().into());
        let id = hub.start(spec).unwrap().id;
        let c = hub.get(id).unwrap();
        for _ in 0..500 {
            if !c.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!c.is_running() && !hub.is_active());
        assert!(c.info().file_error.unwrap().contains("libres"));
        hub.stop(id).unwrap();
        assert!(!hub.is_active());
    }
}
