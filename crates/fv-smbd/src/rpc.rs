//! DCE/RPC minimal sur le tube `\srvsvc` de `IPC$` : seulement ce qu'il faut à `net view` et à
//! l'Explorateur de Windows pour lister les partages (`NetrShareEnum`, niveaux 0, 1, 2) et connaître
//! le serveur (`NetrServerGetInfo`, niveaux 100 et 101). Un seul fragment par requête ; tout le
//! reste produit un « fault » propre.

use std::collections::VecDeque;

use crate::wire::{string_to_utf16le, Rd, Wr};

const PTYPE_REQUEST: u8 = 0;
const PTYPE_RESPONSE: u8 = 2;
const PTYPE_FAULT: u8 = 3;
const PTYPE_BIND: u8 = 11;
const PTYPE_BIND_ACK: u8 = 12;

const UUID_SRVSVC: [u8; 16] = [
    0xC8, 0x4F, 0x32, 0x4B, 0x70, 0x16, 0xD3, 0x01, 0x12, 0x78, 0x5A, 0x47, 0xBF, 0x6E, 0xE1, 0x88,
];
const UUID_NDR32: [u8; 16] = [
    0x04, 0x5D, 0x88, 0x8A, 0xEB, 0x1C, 0xC9, 0x11, 0x9F, 0xE8, 0x08, 0x00, 0x2B, 0x10, 0x48, 0x60,
];

/// Fault : opération hors de la plage.
const FAULT_OP_RANGE: u32 = 0x1C01_0002;
/// Fault : erreur de protocole.
const FAULT_PROTO: u32 = 0x1C01_000B;

/// Taille maximale d'un PDU accepté.
pub const MAX_PDU: usize = 64 * 1024;
/// Réponses en attente d'un `READ` (borne).
const MAX_QUEUE: usize = 8;

/// Partage décrit au client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareEntry {
    pub name: String,
    pub comment: String,
    pub path: String,
    /// `IPC$` : type 0x80000003.
    pub ipc: bool,
}

/// État d'un tube.
#[derive(Default)]
pub struct Pipe {
    out: VecDeque<Vec<u8>>,
    pub max_frag: usize,
}

fn align4(w: &mut Wr) {
    w.align(4);
}

/// Chaîne NDR conformante et variable, terminée par NUL.
fn ndr_str(w: &mut Wr, s: &str) {
    let u = string_to_utf16le(s);
    let n = (u.len() / 2 + 1) as u32;
    w.u32(n).u32(0).u32(n).bytes(&u).u16(0);
    align4(w);
}

fn pdu(ptype: u8, call_id: u32, body: &[u8]) -> Vec<u8> {
    let mut w = Wr::new();
    w.u8(5).u8(0).u8(ptype).u8(0x03); // version 5.0, premier et dernier fragment
    w.bytes(&[0x10, 0, 0, 0]); // représentation des données : petit-boutiste
    w.u16((16 + body.len()) as u16).u16(0).u32(call_id);
    w.bytes(body);
    w.0
}

fn fault(call_id: u32, ctx: u16, code: u32) -> Vec<u8> {
    let mut b = Wr::new();
    b.u32(0).u16(ctx).u8(0).u8(0).u32(code).u32(0);
    pdu(PTYPE_FAULT, call_id, &b.0)
}

fn response(call_id: u32, ctx: u16, stub: &[u8]) -> Vec<u8> {
    let mut b = Wr::new();
    b.u32(stub.len() as u32).u16(ctx).u8(0).u8(0).bytes(stub);
    pdu(PTYPE_RESPONSE, call_id, &b.0)
}

impl Pipe {
    pub fn new() -> Self {
        Self {
            out: VecDeque::new(),
            max_frag: 4280,
        }
    }

    /// Réponse en attente ?
    pub fn has_reply(&self) -> bool {
        !self.out.is_empty()
    }

    /// Prend la prochaine réponse ; `max` : taille du tampon du lecteur. Une réponse plus longue est
    /// coupée : `(données, true)` (STATUS_BUFFER_OVERFLOW), le reste est conservé.
    pub fn take_reply(&mut self, max: usize) -> Option<(Vec<u8>, bool)> {
        let mut m = self.out.pop_front()?;
        if m.len() > max {
            let rest = m.split_off(max);
            self.out.push_front(rest);
            return Some((m, true));
        }
        Some((m, false))
    }

    /// Reçoit un PDU du client (`WRITE` sur le tube ou `FSCTL_PIPE_TRANSCEIVE`).
    #[allow(clippy::result_unit_err)]
    pub fn write(&mut self, data: &[u8], shares: &[ShareEntry], server: &str) -> Result<(), ()> {
        if data.len() > MAX_PDU || self.out.len() >= MAX_QUEUE {
            return Err(());
        }
        let reply = self.process(data, shares, server).ok_or(())?;
        self.out.push_back(reply);
        Ok(())
    }

    fn process(&mut self, d: &[u8], shares: &[ShareEntry], server: &str) -> Option<Vec<u8>> {
        let mut r = Rd::new(d);
        let (ver, minor, ptype, flags) = (r.u8().ok()?, r.u8().ok()?, r.u8().ok()?, r.u8().ok()?);
        let drep = r.bytes(4).ok()?;
        let frag_len = usize::from(r.u16().ok()?);
        let auth_len = r.u16().ok()?;
        let call_id = r.u32().ok()?;
        if ver != 5 || minor > 1 || drep[0] & 0x10 == 0 || frag_len != d.len() {
            return Some(fault(call_id, 0, FAULT_PROTO));
        }
        match ptype {
            PTYPE_BIND => self.bind(&mut r, call_id),
            PTYPE_REQUEST => {
                // Fragment unique, sans authentification de niveau RPC.
                if flags & 0x03 != 0x03 || auth_len != 0 {
                    return Some(fault(call_id, 0, FAULT_PROTO));
                }
                let _alloc = r.u32().ok()?;
                let ctx = r.u16().ok()?;
                let op = r.u16().ok()?;
                if flags & 0x80 != 0 {
                    r.skip(16).ok()?; // UUID d'objet
                }
                let stub = r.bytes(r.remaining()).ok()?;
                Some(match op {
                    15 => net_share_enum(call_id, ctx, stub, shares),
                    21 => net_server_get_info(call_id, ctx, stub, server),
                    _ => fault(call_id, ctx, FAULT_OP_RANGE),
                })
            }
            _ => Some(fault(call_id, 0, FAULT_PROTO)),
        }
    }

    fn bind(&mut self, r: &mut Rd<'_>, call_id: u32) -> Option<Vec<u8>> {
        let max_xmit = r.u16().ok()?;
        let max_recv = r.u16().ok()?;
        let assoc = r.u32().ok()?;
        let n = usize::from(r.u8().ok()?);
        r.skip(3).ok()?;
        if n == 0 || n > 16 {
            return Some(fault(call_id, 0, FAULT_PROTO));
        }
        self.max_frag = usize::from(max_xmit.min(max_recv)).clamp(1024, 4280);
        let mut results: Vec<(u16, u16, [u8; 16], u32)> = Vec::new();
        for _ in 0..n {
            let _ctx_id = r.u16().ok()?;
            let nt = usize::from(r.u8().ok()?);
            r.skip(1).ok()?;
            let abs: [u8; 16] = r.arr().ok()?;
            let _abs_ver = r.u32().ok()?;
            let mut ndr_ok = false;
            for _ in 0..nt.min(16) {
                let t: [u8; 16] = r.arr().ok()?;
                let v = r.u32().ok()?;
                if t == UUID_NDR32 && v == 2 {
                    ndr_ok = true;
                }
            }
            if abs == UUID_SRVSVC && ndr_ok {
                results.push((0, 0, UUID_NDR32, 2));
            } else if abs == UUID_SRVSVC {
                results.push((2, 2, [0; 16], 0)); // syntaxe de transfert refusée
            } else {
                results.push((2, 1, [0; 16], 0)); // interface inconnue (dont la négociation de fonctions)
            }
        }
        let mut b = Wr::new();
        b.u16(self.max_frag as u16)
            .u16(self.max_frag as u16)
            .u32(if assoc == 0 { 0x0001_2345 } else { assoc });
        let addr = b"\\PIPE\\srvsvc\0";
        b.u16(addr.len() as u16).bytes(addr);
        // Alignement sur 4 par rapport au début du PDU (16 octets d'en-tête).
        while (16 + b.len()) % 4 != 0 {
            b.u8(0);
        }
        b.u8(results.len() as u8).zeros(3);
        for (res, reason, uuid, ver) in results {
            b.u16(res).u16(reason).bytes(&uuid).u32(ver);
        }
        Some(pdu(PTYPE_BIND_ACK, call_id, &b.0))
    }
}

/// Saute le nom du serveur (`[in, unique, string] WCHAR*`) au début d'un stub.
fn skip_server_name(r: &mut Rd<'_>) -> Option<()> {
    let referent = r.u32().ok()?;
    if referent != 0 {
        let max = r.u32().ok()? as usize;
        let _off = r.u32().ok()?;
        let actual = r.u32().ok()? as usize;
        if actual > max || actual > 1024 {
            return None;
        }
        r.skip(actual * 2).ok()?;
        while r.pos() % 4 != 0 {
            r.u8().ok()?;
        }
    }
    Some(())
}

fn share_type(s: &ShareEntry) -> u32 {
    if s.ipc {
        0x8000_0003
    } else {
        0
    }
}

fn net_share_enum(call_id: u32, ctx: u16, stub: &[u8], shares: &[ShareEntry]) -> Vec<u8> {
    let mut r = Rd::new(stub);
    let level = (|| {
        skip_server_name(&mut r)?;
        r.u32().ok()
    })();
    let Some(level) = level else {
        return fault(call_id, ctx, FAULT_PROTO);
    };
    let n = shares.len() as u32;
    let mut w = Wr::new();
    if !matches!(level, 0..=2) {
        // ERROR_INVALID_LEVEL (124), liste vide.
        w.u32(level).u32(level).u32(0).u32(0).u32(0).u32(124);
        return response(call_id, ctx, &w.0);
    }
    w.u32(level).u32(level);
    w.u32(0x0002_0000); // pointeur du conteneur
    w.u32(n); // EntriesRead
    w.u32(if n > 0 { 0x0002_0004 } else { 0 }); // pointeur du tableau
    if n > 0 {
        w.u32(n); // MaxCount
        let mut id = 0x0002_0008u32;
        let mut next = || {
            id += 4;
            id
        };
        for s in shares {
            match level {
                0 => {
                    w.u32(next());
                }
                1 => {
                    w.u32(next()).u32(share_type(s)).u32(next());
                }
                _ => {
                    w.u32(next()).u32(share_type(s)).u32(next());
                    w.u32(0).u32(0xFFFF_FFFF).u32(0); // permissions, max_uses, current_uses
                    w.u32(next()).u32(0); // chemin, mot de passe (nul)
                }
            }
        }
        for s in shares {
            ndr_str(&mut w, &s.name);
            if level >= 1 {
                ndr_str(&mut w, &s.comment);
            }
            if level == 2 {
                ndr_str(&mut w, &s.path);
            }
        }
    }
    w.u32(n); // TotalEntries
    w.u32(0); // ResumeHandle (nul)
    w.u32(0); // WERROR
    response(call_id, ctx, &w.0)
}

fn net_server_get_info(call_id: u32, ctx: u16, stub: &[u8], server: &str) -> Vec<u8> {
    let mut r = Rd::new(stub);
    let level = (|| {
        skip_server_name(&mut r)?;
        r.u32().ok()
    })();
    let Some(level) = level else {
        return fault(call_id, ctx, FAULT_PROTO);
    };
    let mut w = Wr::new();
    match level {
        100 | 101 => {
            w.u32(level).u32(0x0002_0000);
            w.u32(500); // plate-forme : NT
            w.u32(0x0002_0004); // nom
            if level == 101 {
                w.u32(10).u32(0); // version
                w.u32(0x0000_9003); // poste, serveur, NT, serveur de fichiers
                w.u32(0x0002_0008); // commentaire
            }
            ndr_str(&mut w, server);
            if level == 101 {
                ndr_str(&mut w, "Ferrovisor");
            }
            w.u32(0);
        }
        _ => {
            w.u32(level).u32(0).u32(124);
        }
    }
    response(call_id, ctx, &w.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind_pdu() -> Vec<u8> {
        let mut b = Wr::new();
        b.u16(4280).u16(4280).u32(0).u8(1).zeros(3);
        b.u16(0).u8(1).u8(0).bytes(&UUID_SRVSVC).u32(3);
        b.bytes(&UUID_NDR32).u32(2);
        pdu(PTYPE_BIND, 1, &b.0)
    }

    fn req_pdu(op: u16, stub: &[u8]) -> Vec<u8> {
        let mut b = Wr::new();
        b.u32(stub.len() as u32).u16(0).u16(op).bytes(stub);
        pdu(PTYPE_REQUEST, 2, &b.0)
    }

    fn shares() -> Vec<ShareEntry> {
        vec![
            ShareEntry {
                name: "Mac".into(),
                comment: String::new(),
                path: "C:\\Mac".into(),
                ipc: false,
            },
            ShareEntry {
                name: "IPC$".into(),
                comment: "IPC".into(),
                path: String::new(),
                ipc: true,
            },
        ]
    }

    #[test]
    fn bind_puis_enum() {
        let mut p = Pipe::new();
        p.write(&bind_pdu(), &shares(), "FERROVISOR").unwrap();
        let (ack, _) = p.take_reply(65536).unwrap();
        assert_eq!(ack[2], PTYPE_BIND_ACK);
        // Résultat : acceptation.
        let n = ack.len();
        assert_eq!(u16::from_le_bytes([ack[n - 24], ack[n - 23]]), 0);
        // NetrShareEnum niveau 1 : serveur nul, niveau 1, conteneur nul.
        let mut stub = Wr::new();
        stub.u32(0)
            .u32(1)
            .u32(1)
            .u32(0x0002_0000)
            .u32(0)
            .u32(0)
            .u32(0xFFFF_FFFF)
            .u32(0x0002_0004)
            .u32(0);
        p.write(&req_pdu(15, &stub.0), &shares(), "FERROVISOR")
            .unwrap();
        let (resp, _) = p.take_reply(65536).unwrap();
        assert_eq!(resp[2], PTYPE_RESPONSE);
        let text = String::from_utf8_lossy(&resp).to_string();
        assert!(!text.is_empty());
        let utf16 = string_to_utf16le("Mac");
        assert!(resp.windows(utf16.len()).any(|w| w == utf16.as_slice()));
        // Réponse tronquée : le reste est rendu au prochain READ.
        let mut p2 = Pipe::new();
        p2.write(&bind_pdu(), &shares(), "S").unwrap();
        let (a, over) = p2.take_reply(10).unwrap();
        assert!(over && a.len() == 10);
        assert!(p2.take_reply(1000).is_some());
    }

    #[test]
    fn fautes_propres_et_aucune_panique() {
        let mut p = Pipe::new();
        p.write(&req_pdu(99, &[]), &shares(), "S").unwrap();
        let (f, _) = p.take_reply(4096).unwrap();
        assert_eq!(f[2], PTYPE_FAULT);
        let good = bind_pdu();
        for cut in 0..good.len() {
            let _ = Pipe::new().write(&good[..cut], &shares(), "S");
        }
        for i in 0..good.len() {
            let mut b = good.clone();
            b[i] ^= 0xff;
            let _ = Pipe::new().write(&b, &shares(), "S");
        }
        let req = req_pdu(15, &[1, 2, 3]);
        for i in 0..req.len() {
            let mut b = req.clone();
            b[i] ^= 0x7f;
            let _ = Pipe::new().write(&b, &shares(), "S");
        }
    }
}
