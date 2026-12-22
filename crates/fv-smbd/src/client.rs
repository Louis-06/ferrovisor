//! Client SMB 3 minimal pour les tests (et les essais à la main) : négociation, ouverture de session
//! NTLMv2 avec SPNEGO, signature, et quelques aides pour les commandes courantes. Il ne sert qu'à
//! éprouver le serveur ; il partage volontairement les primitives de `crypto` avec lui (les
//! vecteurs de test des primitives sont, eux, indépendants).

use std::io::{Read, Write};

use crate::crypto::{self, SignAlg};
use crate::ntlm;
use crate::proto::{self, cmd, FLAG_RELATED, FLAG_SIGNED};
use crate::spnego;
use crate::status::{self, Status};
use crate::wire::{string_to_utf16le, Rd, Wr};

/// Réponse reçue.
#[derive(Debug, Clone)]
pub struct Resp {
    pub status: Status,
    pub command: u16,
    pub flags: u32,
    pub credit: u16,
    pub session_id: u64,
    pub tree_id: u32,
    pub msg: Vec<u8>,
    pub body: Vec<u8>,
}

pub struct Client<S: Read + Write> {
    pub s: S,
    pub msg_id: u64,
    pub session_id: u64,
    pub tree_id: u32,
    pub dialect: u16,
    pub alg: SignAlg,
    pub key: Option<[u8; 16]>,
    pub sign: bool,
    pub corrupt_signature: bool,
    pub preauth: [u8; 64],
    pub negotiate_resp: Vec<u8>,
    pub credit_charge: u16,
}

pub fn fid_of(body: &[u8], off: usize) -> [u8; 16] {
    let mut f = [0u8; 16];
    f.copy_from_slice(&body[off..off + 16]);
    f
}

impl<S: Read + Write> Client<S> {
    pub fn new(s: S) -> Self {
        Self {
            s,
            msg_id: 0,
            session_id: 0,
            tree_id: 0,
            dialect: 0,
            alg: SignAlg::AesCmac,
            key: None,
            sign: false,
            corrupt_signature: false,
            preauth: [0; 64],
            negotiate_resp: Vec::new(),
            credit_charge: 1,
        }
    }

    fn header(&mut self, command: u16, flags: u32, tree: u32, session: u64) -> Vec<u8> {
        let mut w = Wr::new();
        w.bytes(&proto::MAGIC)
            .u16(64)
            .u16(self.credit_charge)
            .u32(0);
        w.u16(command).u16(64).u32(flags).u32(0);
        w.u64(self.msg_id).u32(0).u32(tree).u64(session).zeros(16);
        self.msg_id += 1;
        w.0
    }

    /// Message complet (en-tête et corps), signé si la session le demande.
    pub fn build(&mut self, command: u16, body: &[u8], flags: u32) -> Vec<u8> {
        let sign = self.sign && self.key.is_some();
        let f = flags | if sign { FLAG_SIGNED } else { 0 };
        let (t, s) = (self.tree_id, self.session_id);
        let mut m = self.header(command, f, t, s);
        m.extend_from_slice(body);
        if sign {
            self.sign_in_place(&mut m);
        }
        m
    }

    pub fn sign_in_place(&self, m: &mut [u8]) {
        let Some(key) = self.key else { return };
        let mid = u64::from_le_bytes(m[24..32].try_into().unwrap());
        let mut sig = crypto::sign_message(self.alg, &key, m, mid, false, false);
        if self.corrupt_signature {
            sig[0] ^= 0xff;
        }
        m[48..64].copy_from_slice(&sig);
    }

    pub fn send_frame(&mut self, frame: &[u8]) -> std::io::Result<()> {
        let n = frame.len();
        let mut out = vec![0, (n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(frame);
        self.s.write_all(&out)?;
        self.s.flush()
    }

    pub fn recv_frame(&mut self) -> std::io::Result<Vec<u8>> {
        let mut h = [0u8; 4];
        self.s.read_exact(&mut h)?;
        let n = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
        let mut b = vec![0u8; n];
        self.s.read_exact(&mut b)?;
        Ok(b)
    }

    /// Décode (et vérifie la signature de) un message de réponse.
    pub fn parse_resp(&self, m: &[u8], check_sig: bool) -> Resp {
        let mut r = Rd::new(m);
        r.skip(8).unwrap();
        let status = r.u32().unwrap();
        let command = r.u16().unwrap();
        let credit = r.u16().unwrap();
        let flags = r.u32().unwrap();
        let _next = r.u32().unwrap();
        let mid = r.u64().unwrap();
        r.skip(4).unwrap();
        let tree_id = r.u32().unwrap();
        let session_id = r.u64().unwrap();
        if check_sig && flags & FLAG_SIGNED != 0 {
            if let Some(key) = self.key {
                let calc = crypto::sign_message(self.alg, &key, m, mid, true, false);
                assert_eq!(&calc[..], &m[48..64], "signature de réponse fausse");
            }
        }
        Resp {
            status,
            command,
            flags,
            credit,
            session_id,
            tree_id,
            msg: m.to_vec(),
            body: m[64..].to_vec(),
        }
    }

    /// Envoie une commande et lit sa réponse.
    pub fn request(&mut self, command: u16, body: &[u8]) -> Resp {
        let m = self.build(command, body, 0);
        self.send_frame(&m).expect("envoi");
        let f = self.recv_frame().expect("réponse");
        self.parse_resp(&f, true)
    }

    // ---- ouverture de connexion ------------------------------------------------------------------

    pub fn negotiate(&mut self, dialects: &[u16], sign_algs: &[u16]) -> Resp {
        let mut w = Wr::new();
        w.u16(36).u16(dialects.len() as u16).u16(1).u16(0).u32(0x7f);
        w.bytes(&[7u8; 16]);
        let has311 = dialects.contains(&0x0311);
        let ctx_pos = w.len();
        w.u32(0).u16(0).u16(0);
        for d in dialects {
            w.u16(*d);
        }
        if has311 {
            w.align(8);
            // Les décalages sont comptés depuis le début du message : 64 + position dans le corps.
            let off = (64 + w.len()) as u32;
            w.put_u32_at(ctx_pos, off);
            w.put_u16_at(ctx_pos + 4, 2);
            w.u16(1)
                .u16(2 + 2 + 2 + 32)
                .u32(0)
                .u16(1)
                .u16(32)
                .u16(1)
                .bytes(&[9u8; 32]);
            w.align(8);
            w.u16(8)
                .u16((2 + 2 * sign_algs.len()) as u16)
                .u32(0)
                .u16(sign_algs.len() as u16);
            for a in sign_algs {
                w.u16(*a);
            }
        }
        let m = self.build(cmd::NEGOTIATE, &w.0, 0);
        self.send_frame(&m).unwrap();
        let f = self.recv_frame().unwrap();
        let resp = self.parse_resp(&f, false);
        if resp.status == 0 {
            self.dialect = u16::from_le_bytes([resp.body[4], resp.body[5]]);
            self.preauth = crypto::preauth_update(&crypto::preauth_update(&[0; 64], &m), &f);
            self.negotiate_resp = f;
            // Algorithme retenu (contexte de signature), AES-CMAC par défaut.
            self.alg = SignAlg::AesCmac;
            if self.dialect >= 0x0311 {
                let ctx_off =
                    u32::from_le_bytes(resp.body[60..64].try_into().unwrap()) as usize - 64;
                let n = u16::from_le_bytes([resp.body[6], resp.body[7]]) as usize;
                let mut r = Rd::new(&resp.body[ctx_off..]);
                for i in 0..n {
                    if i > 0 {
                        let p = r.pos();
                        r.skip((8 - p % 8) % 8).unwrap();
                    }
                    let ty = r.u16().unwrap();
                    let len = r.u16().unwrap() as usize;
                    r.skip(4).unwrap();
                    let d = r.bytes(len).unwrap();
                    if ty == 8 && d.len() >= 4 && u16::from_le_bytes([d[2], d[3]]) == 2 {
                        self.alg = SignAlg::AesGmac;
                    }
                }
            }
        }
        resp
    }

    /// Ouverture de session NTLMv2 (SPNEGO). Rend le statut final.
    pub fn login(&mut self, user: &str, password: &str, with_mic: bool, corrupt: bool) -> Status {
        let n1 = ntlm::client_negotiate();
        let blob1 = {
            // NegTokenInit : mécanismes [NTLMSSP], jeton NTLM.
            let mut v = Vec::new();
            let oid = der(0x06, spnego::OID_NTLMSSP);
            let mech_types = der(0xa0, &der(0x30, &oid));
            let mech_token = der(0xa2, &der(0x04, &n1));
            let mut seq = mech_types;
            seq.extend_from_slice(&mech_token);
            let init = der(0xa0, &der(0x30, &seq));
            let mut inner = der(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x02]);
            inner.extend_from_slice(&init);
            v.extend_from_slice(&der(0x60, &inner));
            v
        };
        let r1 = self.session_setup(&blob1, 0);
        if r1.status != status::MORE_PROCESSING_REQUIRED {
            return r1.status;
        }
        self.session_id = r1.session_id;
        // Jeton de réponse du serveur.
        let sec_off = u16::from_le_bytes([r1.body[4], r1.body[5]]) as usize - 64;
        let sec_len = u16::from_le_bytes([r1.body[6], r1.body[7]]) as usize;
        let tok = spnego::parse(&r1.body[sec_off..sec_off + sec_len])
            .and_then(|p| p.token.map(<[u8]>::to_vec))
            .expect("jeton CHALLENGE");
        let (n3, key) = ntlm::client_authenticate(user, "", password, &n1, &tok, with_mic, corrupt)
            .expect("CHALLENGE illisible");
        let blob3 = der(0xa1, &der(0x30, &der(0xa2, &der(0x04, &n3))));
        let r2 = self.session_setup(&blob3, self.session_id);
        if r2.status == 0 {
            let mut k = [0u8; 16];
            k.copy_from_slice(&key);
            self.key = Some(crypto::signing_key(self.dialect, &k, &self.preauth));
            self.sign = true;
            // La réponse finale est signée avec la clé de session.
            if r2.flags & FLAG_SIGNED != 0 {
                let mid = u64::from_le_bytes(r2.msg[24..32].try_into().unwrap());
                let calc =
                    crypto::sign_message(self.alg, &self.key.unwrap(), &r2.msg, mid, true, false);
                assert_eq!(
                    &calc[..],
                    &r2.msg[48..64],
                    "signature de la réponse SESSION_SETUP"
                );
            } else {
                panic!("réponse SESSION_SETUP finale non signée");
            }
        }
        r2.status
    }

    fn session_setup(&mut self, blob: &[u8], sid: u64) -> Resp {
        let mut w = Wr::new();
        w.u16(25)
            .u8(0)
            .u8(1)
            .u32(1)
            .u32(0)
            .u16(88)
            .u16(blob.len() as u16)
            .u64(0)
            .bytes(blob);
        let saved = (self.session_id, self.sign);
        self.session_id = sid;
        self.sign = false;
        let m = self.build(cmd::SESSION_SETUP, &w.0, 0);
        self.session_id = saved.0;
        self.sign = saved.1;
        if self.dialect >= 0x0311 {
            self.preauth = crypto::preauth_update(&self.preauth, &m);
        }
        self.send_frame(&m).unwrap();
        let f = self.recv_frame().unwrap();
        let resp = self.parse_resp(&f, false);
        if self.dialect >= 0x0311 && resp.status == status::MORE_PROCESSING_REQUIRED {
            self.preauth = crypto::preauth_update(&self.preauth, &f);
        }
        resp
    }

    // ---- commandes courantes -----------------------------------------------------------------------

    pub fn tree_connect(&mut self, path: &str) -> Resp {
        let p = string_to_utf16le(path);
        let mut w = Wr::new();
        w.u16(9).u16(0).u16(72).u16(p.len() as u16).bytes(&p);
        let r = self.request(cmd::TREE_CONNECT, &w.0);
        if r.status == 0 {
            self.tree_id = r.tree_id;
        }
        r
    }

    pub fn create_body(name: &str, access: u32, disp: u32, opts: u32, contexts: &[u8]) -> Vec<u8> {
        let n = string_to_utf16le(name);
        let mut w = Wr::new();
        w.u16(57).u8(0).u8(0).u32(2).zeros(16);
        w.u32(access).u32(0x80).u32(7).u32(disp).u32(opts);
        let name_off = 64 + 56;
        w.u16(name_off as u16).u16(n.len() as u16);
        let mut tail = Wr::new();
        tail.bytes(&n);
        let (co, cl) = if contexts.is_empty() {
            (0u32, 0u32)
        } else {
            tail.align(8);
            ((name_off + tail.len()) as u32, contexts.len() as u32)
        };
        w.u32(co).u32(cl);
        w.bytes(&tail.0).bytes(contexts);
        if n.is_empty() && contexts.is_empty() {
            w.u8(0);
        }
        w.0
    }

    pub fn create(&mut self, name: &str, access: u32, disp: u32, opts: u32) -> Resp {
        let b = Self::create_body(name, access, disp, opts, &[]);
        self.request(cmd::CREATE, &b)
    }

    pub fn close_body(fid: [u8; 16]) -> Vec<u8> {
        let mut w = Wr::new();
        w.u16(24).u16(1).u32(0).bytes(&fid);
        w.0
    }

    pub fn close(&mut self, fid: [u8; 16]) -> Resp {
        self.request(cmd::CLOSE, &Self::close_body(fid))
    }

    pub fn read(&mut self, fid: [u8; 16], off: u64, len: u32) -> Resp {
        let mut w = Wr::new();
        w.u16(49)
            .u8(0)
            .u8(0)
            .u32(len)
            .u64(off)
            .bytes(&fid)
            .u32(0)
            .u32(0)
            .u32(0)
            .u16(0)
            .u16(0)
            .u8(0);
        self.request(cmd::READ, &w.0)
    }

    pub fn write(&mut self, fid: [u8; 16], off: u64, data: &[u8]) -> Resp {
        let mut w = Wr::new();
        w.u16(49)
            .u16(64 + 48)
            .u32(data.len() as u32)
            .u64(off)
            .bytes(&fid);
        w.u32(0).u32(0).u16(0).u16(0).u32(0).bytes(data);
        self.request(cmd::WRITE, &w.0)
    }

    pub fn query_directory(
        &mut self,
        fid: [u8; 16],
        class: u8,
        flags: u8,
        pattern: &str,
        out_len: u32,
    ) -> Resp {
        let p = string_to_utf16le(pattern);
        let mut w = Wr::new();
        w.u16(33)
            .u8(class)
            .u8(flags)
            .u32(0)
            .bytes(&fid)
            .u16(64 + 32)
            .u16(p.len() as u16)
            .u32(out_len)
            .bytes(&p);
        self.request(cmd::QUERY_DIRECTORY, &w.0)
    }

    pub fn query_info(
        &mut self,
        fid: [u8; 16],
        info_type: u8,
        class: u8,
        out_len: u32,
        additional: u32,
    ) -> Resp {
        let mut w = Wr::new();
        w.u16(41)
            .u8(info_type)
            .u8(class)
            .u32(out_len)
            .u16(0)
            .u16(0)
            .u32(0)
            .u32(additional)
            .u32(0)
            .bytes(&fid);
        self.request(cmd::QUERY_INFO, &w.0)
    }

    pub fn set_info(&mut self, fid: [u8; 16], info_type: u8, class: u8, data: &[u8]) -> Resp {
        let mut w = Wr::new();
        w.u16(33)
            .u8(info_type)
            .u8(class)
            .u32(data.len() as u32)
            .u16(64 + 32)
            .u16(0)
            .u32(0)
            .bytes(&fid)
            .bytes(data);
        self.request(cmd::SET_INFO, &w.0)
    }

    pub fn rename(&mut self, fid: [u8; 16], new_name: &str, replace: bool) -> Resp {
        let n = string_to_utf16le(new_name);
        let mut d = Wr::new();
        d.u8(u8::from(replace))
            .zeros(7)
            .u64(0)
            .u32(n.len() as u32)
            .bytes(&n);
        self.set_info(fid, 1, 10, &d.0)
    }

    pub fn set_delete(&mut self, fid: [u8; 16]) -> Resp {
        self.set_info(fid, 1, 13, &[1])
    }

    /// Ouvre un fichier existant en lecture ; rend le `FileId`.
    pub fn open_ro(&mut self, name: &str) -> Result<[u8; 16], Status> {
        let r = self.create(name, 0x0012_0089, 1, 0x40);
        if r.status != 0 {
            return Err(r.status);
        }
        Ok(fid_of(&r.body, 64))
    }
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    let n = content.len();
    if n < 0x80 {
        v.push(n as u8);
    } else if n < 0x100 {
        v.extend_from_slice(&[0x81, n as u8]);
    } else {
        v.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]);
    }
    v.extend_from_slice(content);
    v
}

/// Aide : FLAG_RELATED pour les tests de requêtes composées.
pub const RELATED: u32 = FLAG_RELATED;
