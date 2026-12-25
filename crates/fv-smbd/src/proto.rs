//! En-tête SMB2 et constantes de protocole.

use crate::status::{self, Status};
use crate::wire::{Rd, Wr};

pub const HDR_LEN: usize = 64;
pub const MAGIC: [u8; 4] = [0xFE, b'S', b'M', b'B'];

pub mod cmd {
    pub const NEGOTIATE: u16 = 0;
    pub const SESSION_SETUP: u16 = 1;
    pub const LOGOFF: u16 = 2;
    pub const TREE_CONNECT: u16 = 3;
    pub const TREE_DISCONNECT: u16 = 4;
    pub const CREATE: u16 = 5;
    pub const CLOSE: u16 = 6;
    pub const FLUSH: u16 = 7;
    pub const READ: u16 = 8;
    pub const WRITE: u16 = 9;
    pub const LOCK: u16 = 10;
    pub const IOCTL: u16 = 11;
    pub const CANCEL: u16 = 12;
    pub const ECHO: u16 = 13;
    pub const QUERY_DIRECTORY: u16 = 14;
    pub const CHANGE_NOTIFY: u16 = 15;
    pub const QUERY_INFO: u16 = 16;
    pub const SET_INFO: u16 = 17;
    pub const OPLOCK_BREAK: u16 = 18;
}

pub const FLAG_RESPONSE: u32 = 0x1;
pub const FLAG_ASYNC: u32 = 0x2;
pub const FLAG_RELATED: u32 = 0x4;
pub const FLAG_SIGNED: u32 = 0x8;

/// En-tête décodé.
#[derive(Debug, Clone)]
pub struct Hdr {
    pub credit_charge: u16,
    pub command: u16,
    pub credit: u16,
    pub flags: u32,
    pub next: u32,
    pub message_id: u64,
    pub tree_id: u32,
    /// Numéro d'une requête en attente (seulement avec `FLAG_ASYNC`).
    pub async_id: u64,
    pub session_id: u64,
}

/// Décode l'en-tête (64 octets) au début de `b`.
pub fn parse_hdr(b: &[u8]) -> Option<Hdr> {
    if b.len() < HDR_LEN || b[..4] != MAGIC {
        return None;
    }
    let mut r = Rd::new(b);
    r.skip(4).ok()?;
    if r.u16().ok()? != 64 {
        return None;
    }
    let credit_charge = r.u16().ok()?;
    let _status = r.u32().ok()?;
    let command = r.u16().ok()?;
    let credit = r.u16().ok()?;
    let flags = r.u32().ok()?;
    let next = r.u32().ok()?;
    let message_id = r.u64().ok()?;
    let (tree_id, async_id) = if flags & FLAG_ASYNC != 0 {
        let a = r.u64().ok()?;
        (0, a)
    } else {
        r.skip(4).ok()?;
        (r.u32().ok()?, 0)
    };
    let session_id = r.u64().ok()?;
    Some(Hdr {
        credit_charge,
        command,
        credit,
        flags,
        next,
        message_id,
        tree_id,
        async_id,
        session_id,
    })
}

/// En-tête de réponse (signature à zéro).
#[allow(clippy::too_many_arguments)]
pub fn build_hdr(
    command: u16,
    status: Status,
    credit_charge: u16,
    credit: u16,
    flags: u32,
    message_id: u64,
    tree_id: u32,
    session_id: u64,
) -> Vec<u8> {
    let mut w = Wr::with_capacity(HDR_LEN);
    w.bytes(&MAGIC).u16(64).u16(credit_charge).u32(status);
    w.u16(command).u16(credit).u32(flags | FLAG_RESPONSE).u32(0);
    w.u64(message_id)
        .u32(0)
        .u32(tree_id)
        .u64(session_id)
        .zeros(16);
    w.0
}

/// Corps d'une réponse d'erreur (MS-SMB2 2.2.2).
pub fn error_body() -> Vec<u8> {
    vec![9, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Résultat d'une commande : statut et corps.
#[derive(Debug)]
pub struct Reply {
    pub status: Status,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn ok(body: Vec<u8>) -> Self {
        Self {
            status: status::SUCCESS,
            body,
        }
    }
    pub fn err(status: Status) -> Self {
        Self {
            status,
            body: error_body(),
        }
    }
    pub fn with_status(status: Status, body: Vec<u8>) -> Self {
        Self { status, body }
    }
}

impl From<Status> for Reply {
    fn from(s: Status) -> Self {
        Reply::err(s)
    }
}

pub type Res = Result<Reply, Status>;

/// `FileId` de 16 octets : `(persistant, volatil)`.
pub fn parse_fid(r: &mut Rd<'_>) -> Option<[u8; 16]> {
    r.arr::<16>().ok()
}

pub const FID_ANY: [u8; 16] = [0xFF; 16];

pub fn fid_bytes(id: u64) -> [u8; 16] {
    let mut f = [0u8; 16];
    f[..8].copy_from_slice(&id.to_le_bytes());
    f[8..].copy_from_slice(&id.to_le_bytes());
    f
}

pub fn fid_id(f: &[u8; 16]) -> u64 {
    u64::from_le_bytes([f[8], f[9], f[10], f[11], f[12], f[13], f[14], f[15]])
}
