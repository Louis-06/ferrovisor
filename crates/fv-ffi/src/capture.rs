//! Capture de trafic exposée à Swift (étape 15c).

use std::path::Path;

use fv_core::capture::{
    check_filter, hex_decode, CaptureDir, CaptureInfo, CaptureSpec, CaptureTarget, CaptureVerdict,
    PacketDetail, PacketPage, PacketRow, StreamData, TreeNode,
};

use crate::{FvError, FvManager};

/// Vérifie un filtre de capture ou d'affichage. `None` : valide ; sinon le message d'erreur
/// (trois lignes : erreur, filtre, repère).
#[uniffi::export]
pub fn check_capture_filter(text: String) -> Option<String> {
    check_filter(&text).err()
}

/// Une capture connue du démon.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureStatus {
    pub id: u32,
    /// « VM app3d carte 1 », « réseau partage »…
    pub target: String,
    pub filter: String,
    pub file: Option<String>,
    pub running: bool,
    pub seen: u64,
    pub matched: u64,
    pub blocked: u64,
    pub stored: u64,
    pub stored_bytes: u64,
    pub overwritten: u64,
    pub file_packets: u64,
    /// Paquets non écrits dans le fichier (disque trop lent) ; 0 en usage normal.
    pub file_dropped: u64,
    pub file_error: Option<String>,
    pub first_seq: u64,
    pub next_seq: u64,
    pub snaplen: u32,
    pub buffer_bytes: u64,
}

impl From<CaptureInfo> for CaptureStatus {
    fn from(c: CaptureInfo) -> Self {
        Self {
            id: c.id,
            target: c.target_text,
            filter: c.filter,
            file: c.file,
            running: c.running,
            seen: c.seen,
            matched: c.matched,
            blocked: c.blocked,
            stored: c.stored,
            stored_bytes: c.stored_bytes,
            overwritten: c.overwritten,
            file_packets: c.file_packets,
            file_dropped: c.file_dropped,
            file_error: c.file_error,
            first_seq: c.first_seq,
            next_seq: c.next_seq,
            snaplen: c.snaplen,
            buffer_bytes: c.buffer_bytes,
        }
    }
}

/// Une ligne de la liste de paquets.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureRow {
    pub seq: u64,
    /// Nanosecondes depuis 1970.
    pub ts_ns: u64,
    pub len: u32,
    pub caplen: u32,
    /// `out` (émis par la VM), `in` (livré à la VM), `gateway` (émis par la passerelle).
    pub dir: String,
    /// `pass`, `firewall` (bloqué par le pare-feu), `cable` (câble débranché).
    pub verdict: String,
    pub iface: String,
    pub src: String,
    pub dst: String,
    pub proto: String,
    pub info: String,
}

fn dir_key(d: CaptureDir) -> &'static str {
    match d {
        CaptureDir::FromVm => "out",
        CaptureDir::ToVm => "in",
        CaptureDir::FromGateway => "gateway",
        CaptureDir::FromUplink => "network",
    }
}

fn verdict_key(v: CaptureVerdict) -> &'static str {
    match v {
        CaptureVerdict::Pass => "pass",
        CaptureVerdict::Firewall => "firewall",
        CaptureVerdict::Cable => "cable",
        CaptureVerdict::Loss => "loss",
    }
}

impl From<PacketRow> for CaptureRow {
    fn from(r: PacketRow) -> Self {
        Self {
            seq: r.seq,
            ts_ns: r.ts_ns,
            len: r.len,
            caplen: r.caplen,
            dir: dir_key(r.dir).into(),
            verdict: verdict_key(r.verdict).into(),
            iface: r.iface,
            src: r.src,
            dst: r.dst,
            proto: r.proto,
            info: r.info,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CapturePageInfo {
    pub rows: Vec<CaptureRow>,
    /// À repasser comme `after` pour lire la suite en direct.
    pub next: u64,
    pub first: u64,
    pub last: u64,
    pub running: bool,
}

impl From<PacketPage> for CapturePageInfo {
    fn from(p: PacketPage) -> Self {
        Self {
            rows: p.rows.into_iter().map(Into::into).collect(),
            next: p.next,
            first: p.first,
            last: p.last,
            running: p.running,
        }
    }
}

/// Nœud de l'arbre de détails, à plat : `depth` donne l'imbrication (l'arbre se rebâtit côté Swift).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureTreeLine {
    pub label: String,
    /// Octets de la trame couverts (surbrillance du vidage hexadécimal).
    pub offset: u32,
    pub len: u32,
    pub depth: u32,
}

fn flatten(nodes: &[TreeNode], depth: u32, out: &mut Vec<CaptureTreeLine>) {
    for n in nodes {
        out.push(CaptureTreeLine {
            label: n.label.clone(),
            offset: n.offset as u32,
            len: n.len as u32,
            depth,
        });
        flatten(&n.children, depth + 1, out);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureDetail {
    pub row: CaptureRow,
    pub tree: Vec<CaptureTreeLine>,
    /// Octets conservés de la trame.
    pub bytes: Vec<u8>,
}

impl From<PacketDetail> for CaptureDetail {
    fn from(d: PacketDetail) -> Self {
        let mut tree = vec![];
        flatten(&d.tree, 0, &mut tree);
        Self {
            row: d.row.into(),
            tree,
            bytes: hex_decode(&d.hex).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureStreamChunk {
    /// 0 : client vers serveur, 1 : serveur vers client.
    pub dir: u8,
    pub data: Vec<u8>,
    /// Octets manquants juste avant ce morceau.
    pub gap_before: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureStreamInfo {
    pub client: String,
    pub server: String,
    pub packets: u32,
    pub chunks: Vec<CaptureStreamChunk>,
    pub client_bytes: u64,
    pub server_bytes: u64,
    pub truncated: bool,
}

impl From<StreamData> for CaptureStreamInfo {
    fn from(s: StreamData) -> Self {
        Self {
            client: s.client,
            server: s.server,
            packets: s.packets,
            chunks: s
                .chunks
                .into_iter()
                .map(|c| CaptureStreamChunk {
                    dir: c.dir,
                    data: hex_decode(&c.hex).unwrap_or_default(),
                    gap_before: c.gap_before,
                })
                .collect(),
            client_bytes: s.client_bytes,
            server_bytes: s.server_bytes,
            truncated: s.truncated,
        }
    }
}

#[uniffi::export]
impl FvManager {
    /// Démarre une capture sur une VM (`nic` : carte à partir de 0, `None` : toutes) ou, si `vm`
    /// est vide, sur le réseau `network`. `snaplen` et `buffer_mb` à 0 : valeurs par défaut.
    #[allow(clippy::too_many_arguments)]
    pub fn start_capture(
        &self,
        vm: String,
        nic: Option<u32>,
        network: String,
        filter: String,
        file: Option<String>,
        snaplen: u32,
        buffer_mb: u32,
    ) -> Result<CaptureStatus, FvError> {
        let target = if vm.is_empty() {
            CaptureTarget::Network { network }
        } else {
            self.manager.capture_target(&format!("vm:{vm}"), nic)?
        };
        let mut spec = CaptureSpec::new(target);
        spec.filter = filter;
        spec.file = file.filter(|f| !f.is_empty());
        if snaplen > 0 {
            spec.snaplen = snaplen;
        }
        if buffer_mb > 0 {
            spec.buffer_bytes = u64::from(buffer_mb) << 20;
        }
        Ok(self.manager.capture_start(spec)?.into())
    }

    pub fn list_captures(&self) -> Result<Vec<CaptureStatus>, FvError> {
        Ok(self
            .manager
            .capture_list()?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Arrête la capture ; son tampon reste lisible jusqu'à `remove_capture`.
    pub fn stop_capture(&self, id: u32) -> Result<CaptureStatus, FvError> {
        Ok(self.manager.capture_stop(id)?.into())
    }

    pub fn remove_capture(&self, id: u32) -> Result<(), FvError> {
        Ok(self.manager.capture_remove(id)?)
    }

    /// Paquets numérotés à partir de `after` (inclus), au plus `max` lignes retenues par le filtre
    /// d'affichage `filter` (vide : tout).
    pub fn read_capture(
        &self,
        id: u32,
        after: u64,
        max: u32,
        filter: String,
    ) -> Result<CapturePageInfo, FvError> {
        Ok(self.manager.capture_read(id, after, max, &filter)?.into())
    }

    pub fn capture_packet(&self, id: u32, seq: u64) -> Result<CaptureDetail, FvError> {
        Ok(self.manager.capture_packet(id, seq)?.into())
    }

    /// Reconstitue les deux sens de la connexion TCP du paquet `seq`.
    pub fn follow_capture(&self, id: u32, seq: u64) -> Result<CaptureStreamInfo, FvError> {
        Ok(self.manager.capture_follow(id, seq)?.into())
    }

    /// Écrit le tampon dans un fichier pcapng ; renvoie le nombre de paquets.
    pub fn export_capture(
        &self,
        id: u32,
        path: String,
        filter: String,
        overwrite: bool,
    ) -> Result<u64, FvError> {
        Ok(self
            .manager
            .capture_export(id, Path::new(&path), &filter, overwrite)?)
    }
}
