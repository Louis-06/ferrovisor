//! Serveur SMB 3 : une instance par connexion (entrée et sortie standard), comme `smbd` en mode
//! inetd. Dialectes 3.0, 3.0.2 et 3.1.1 ; signature obligatoire ; un seul compte (NTLMv2).
//!
//! La machine à états est synchrone : une requête (ou une chaîne de requêtes composées) à la fois,
//! sans fil. Les entrées et sorties sont bornées (trames, nombre de sessions, de partages connectés
//! et de fichiers ouverts), aucun chemin ne sort du dossier partagé (voir `fsops` et `fv-fspass`).

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::RawFd;
use std::path::PathBuf;

use crate::config::Config;
use crate::crypto::{self, SignAlg};
use crate::fsops::{self, ShareRoot};
use crate::log::Log;
use crate::ntlm::Ntlm;
use crate::proto::*;
use crate::rpc::{Pipe, ShareEntry};
use crate::spnego;
use crate::status::{self, Status};
use crate::wire::{slice, utf16le_to_string, Rd, Wr};

/// Taille maximale d'une lecture, d'une écriture ou d'un IOCTL.
pub const MAX_IO: usize = 1 << 20;
/// Taille maximale d'une trame (en-tête et corps compris).
pub const MAX_FRAME: usize = MAX_IO + 128 * 1024;
/// Plus grande réponse (requêtes composées comprises).
const MAX_REPLY: usize = 0xFF_0000;
/// Taille maximale d'une trame avant l'authentification.
pub const MAX_PREAUTH_FRAME: usize = 64 * 1024;
pub const MAX_SESSIONS: usize = 8;
pub const MAX_SHARES: usize = 64;
const MAX_TREES: usize = 16;
pub const MAX_OPENS: usize = 2048;
/// Entrées de listage gardées en mémoire au plus par session, tous dossiers ouverts confondus
/// (environ 200 octets chacune) : deux dossiers de la taille maximale.
pub const MAX_LISTED: usize = 2 * fsops::MAX_DIR_ENTRIES;
/// Crédits accordés au plus par réponse.
pub const MAX_GRANT: u16 = 256;
/// Fenêtre de crédits maximale détenue par le client (requêtes de 1 Mio = 16 crédits en parallèle).
pub const MAX_WINDOW: u32 = 512;
/// Échecs d'authentification tolérés avant de couper la connexion.
pub const MAX_LOGON_FAILURES: u32 = 3;

pub const DIALECT_300: u16 = 0x0300;
pub const DIALECT_302: u16 = 0x0302;
pub const DIALECT_311: u16 = 0x0311;

/// Un dossier du Mac ouvert, ou un tube.
pub(crate) enum Kind {
    File(std::os::fd::OwnedFd),
    Dir(std::os::fd::OwnedFd),
    Pipe(Pipe),
}

pub(crate) struct Listing {
    pub entries: Vec<fsops::DirEntry>,
    pub pos: usize,
}

pub(crate) struct Open {
    pub session: u64,
    pub tree: u32,
    pub share: usize,
    pub kind: Kind,
    /// Composants du chemin depuis la racine du partage (NFC).
    pub path: Vec<Vec<u8>>,
    pub ident: (u64, u64),
    pub access: u32,
    pub delete_on_close: bool,
    /// Mode de partage accordé aux autres ouvertures (FILE_SHARE_READ, WRITE, DELETE).
    pub share_access: u32,
    /// Verrous d'octets détenus par cette ouverture, libérés avec elle.
    pub locks: Vec<crate::locks::Lock>,
    pub listing: Option<Listing>,
}

struct Tree {
    /// Index du partage ; `None` : `IPC$`.
    share: Option<usize>,
}

enum SessState {
    InProgress,
    Valid,
}

struct Auth {
    ntlm: Ntlm,
    /// 1 : attend NEGOTIATE ; 2 : attend AUTHENTICATE.
    stage: u8,
    raw: bool,
}

struct Session {
    state: SessState,
    signing_key: [u8; 16],
    trees: HashMap<u32, Tree>,
    next_tree: u32,
    preauth: [u8; 64],
    auth: Option<Auth>,
}

/// Contexte d'une chaîne de requêtes composées (MS-SMB2 3.3.5.2.7).
#[derive(Default)]
pub(crate) struct Cc {
    started: bool,
    session_id: u64,
    tree_id: u32,
    pub file_id: Option<u64>,
    pub last_status: Status,
}

/// Contexte d'une commande : session, arbre et partage résolus.
pub(crate) struct Cx {
    pub sid: u64,
    pub tid: u32,
    pub share: Option<usize>,
}

pub(crate) enum Post {
    None,
    Negotiate(Vec<u8>),
    SessionMore(u64),
}

pub(crate) struct Out {
    pub command: u16,
    pub status: Status,
    pub credit_charge: u16,
    pub credit: u16,
    pub message_id: u64,
    pub tree_id: u32,
    pub session_id: u64,
    /// Réponse à une requête mise en attente : ce numéro remplace l'arbre dans l'en-tête.
    pub async_id: Option<u64>,
    pub body: Vec<u8>,
    pub sign: Option<(SignAlg, [u8; 16])>,
    pub post: Post,
}

pub struct Server {
    pub(crate) cfg: Config,
    password: String,
    /// Les arbres désignent un partage par sa position : on ajoute, on n'enlève jamais.
    pub(crate) shares: Vec<ShareRoot>,
    config_path: Option<PathBuf>,
    pub(crate) dialect: u16,
    negotiated: bool,
    sign_alg: SignAlg,
    prefer_gmac: bool,
    /// Crédits que le client détient d'après nos octrois (1 à la connexion).
    credits_held: u32,
    /// Taille maximale d'une lecture/écriture annoncée (`FV_SMBD_MAXIO`, 64 Kio à 1 Mio).
    pub(crate) io_limit: usize,
    preauth: [u8; 64],
    client_guid: [u8; 16],
    client_caps: u32,
    client_secmode: u16,
    client_dialects: Vec<u16>,
    server_guid: [u8; 16],
    sessions: HashMap<u64, Session>,
    next_session: u64,
    pub(crate) opens: HashMap<u64, Open>,
    pub(crate) next_open: u64,
    pub(crate) max_listed: usize,
    logon_failures: u32,
    pub terminate: bool,
    pub(crate) log: Log,
    pub(crate) notify: crate::notify::Notify,
}

/// Écrit une trame précédée de sa longueur.
pub(crate) fn write_frame<W: Write>(w: &mut W, frame: &[u8]) -> std::io::Result<()> {
    let n = frame.len();
    let mut out = Vec::with_capacity(4 + n);
    out.extend_from_slice(&[0, (n >> 16) as u8, (n >> 8) as u8, n as u8]);
    out.extend_from_slice(frame);
    w.write_all(&out)?;
    w.flush()
}

impl Server {
    /// Crée une instance : ouvre les partages (un partage introuvable est omis et journalisé).
    pub fn new(cfg: Config, password: String) -> Self {
        let mut log = Log::open(cfg.log_dir.as_ref());
        let mut shares = Vec::new();
        for s in &cfg.shares {
            match ShareRoot::open(&s.name, &s.path, s.read_only, s.hidden) {
                Ok(r) => shares.push(r),
                Err(e) => log.line(&format!("partage {} indisponible : {e}", s.name)),
            }
        }
        let mut guid = [0u8; 16];
        crypto::random_bytes(&mut guid);
        let prefer_gmac = std::env::var("FV_SMBD_SIGNING").is_ok_and(|v| v == "gmac");
        Self {
            cfg,
            password,
            shares,
            config_path: None,
            dialect: 0,
            negotiated: false,
            sign_alg: SignAlg::AesCmac,
            prefer_gmac,
            credits_held: 1,
            io_limit: std::env::var("FV_SMBD_MAXIO")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .map_or(MAX_IO, |v| v.clamp(64 * 1024, MAX_IO)),
            preauth: [0; 64],
            client_guid: [0; 16],
            client_caps: 0,
            client_secmode: 0,
            client_dialects: Vec::new(),
            server_guid: guid,
            sessions: HashMap::new(),
            next_session: 0x0000_0001_0000_0000 | u64::from(std::process::id()),
            opens: HashMap::new(),
            next_open: 1,
            max_listed: MAX_LISTED,
            logon_failures: 0,
            notify: Default::default(),
            terminate: false,
            log,
        }
    }

    /// Abaisse [`MAX_LISTED`] (essais).
    pub fn set_max_listed(&mut self, n: usize) {
        self.max_listed = n;
    }

    /// Une session est-elle authentifiée ?
    pub fn authenticated(&self) -> bool {
        self.sessions
            .values()
            .any(|s| matches!(s.state, SessState::Valid))
    }

    /// Algorithme de signature négocié (tests).
    pub(crate) fn session_key(&self, sid: u64) -> Option<[u8; 16]> {
        self.sessions.get(&sid).map(|s| s.signing_key)
    }

    pub fn sign_alg(&self) -> SignAlg {
        self.sign_alg
    }

    pub fn dialect(&self) -> u16 {
        self.dialect
    }

    /// Écrit une ligne dans le journal de la connexion.
    pub fn note(&mut self, msg: &str) {
        self.log.line(msg);
    }

    /// Choisit AES-GMAC de préférence quand le client le propose (par défaut : AES-CMAC).
    pub fn set_prefer_gmac(&mut self, v: bool) {
        self.prefer_gmac = v;
    }

    // ---- boucle de service -------------------------------------------------------------------

    /// Sert la connexion jusqu'à sa fermeture. `on_auth` est appelé quand l'état d'authentification
    /// change (pour régler les délais du socket).
    pub fn serve<R: Read, W: Write>(
        &mut self,
        r: &mut R,
        w: &mut W,
        on_auth: impl FnMut(bool),
    ) -> std::io::Result<()> {
        self.serve_watching(r, w, on_auth, |_| None)
    }

    /// Comme [`Self::serve`], en envoyant aussi les changements des dossiers surveillés pendant
    /// l'attente. `idle` rend le descripteur à attendre, ou `None` si des octets sont déjà lus.
    pub fn serve_watching<R: Read, W: Write>(
        &mut self,
        r: &mut R,
        w: &mut W,
        mut on_auth: impl FnMut(bool),
        idle: impl Fn(&R) -> Option<RawFd>,
    ) -> std::io::Result<()> {
        let mut buf: Vec<u8> = Vec::new();
        let mut was_auth = false;
        loop {
            if let Some(fd) = idle(r) {
                self.notify_wait(fd, w)?;
            }
            let mut h = [0u8; 4];
            match r.read_exact(&mut h) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(()),
                Err(e) => return Err(e),
            }
            let len = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
            // 0x85 : keep-alive NetBIOS ; autre chose que 0x00 : pas du SMB2 direct.
            if h[0] == 0x85 {
                continue;
            }
            if h[0] != 0 {
                self.log
                    .line("type de session NetBIOS inattendu : connexion fermée");
                return Ok(());
            }
            let max = if self.authenticated() {
                MAX_FRAME
            } else {
                MAX_PREAUTH_FRAME
            };
            if len > max {
                self.log.line(&format!(
                    "trame trop grande ({len} octets) : connexion fermée"
                ));
                return Ok(());
            }
            buf.clear();
            buf.resize(len, 0);
            r.read_exact(&mut buf)?;
            if let Some(resp) = self.handle_frame(&buf) {
                write_frame(w, &resp)?;
            }
            // Jamais avant la réponse provisoire de la demande concernée.
            self.notify_collect();
            self.notify_flush(w)?;
            let a = self.authenticated();
            if a != was_auth {
                was_auth = a;
                on_auth(a);
            }
            if self.terminate {
                return Ok(());
            }
        }
    }

    // ---- trame et requêtes composées -----------------------------------------------------------

    /// Windows ouvre la connexion par un NEGOTIATE SMB1 « multi-protocole » listant des dialectes
    /// SMB2 (`SMB 2.002`, `SMB 2.???`) : on répond par un NEGOTIATE SMB2 de dialecte joker
    /// (0x02FF, MS-SMB2 3.3.5.3.1), puis le client renvoie son vrai NEGOTIATE SMB2. Tout autre
    /// message SMB1 est ignoré (connexion fermée par l'appelant). Hors intégrité de préauthentification.
    fn smb1_negotiate(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        if self.negotiated || frame.len() < 40 || frame[..4] != [0xFF, b'S', b'M', b'B'] {
            return None;
        }
        // Commande SMB_COM_NEGOTIATE (0x72), puis WordCount = 0, ByteCount, dialectes (0x02 + ASCIIZ).
        if frame[4] != 0x72 || frame[32] != 0 {
            return None;
        }
        let count = usize::from(u16::from_le_bytes([frame[33], frame[34]]));
        let data = frame.get(35..35 + count)?;
        let mut wildcard = false;
        let mut smb202 = false;
        for d in data.split(|&b| b == 0).filter(|d| !d.is_empty()) {
            match d {
                [0x02, rest @ ..] if rest == b"SMB 2.???" => wildcard = true,
                [0x02, rest @ ..] if rest == b"SMB 2.002" => smb202 = true,
                _ => {}
            }
        }
        let dialect: u16 = if wildcard {
            0x02FF
        } else if smb202 {
            0x0202
        } else {
            return None;
        };
        let blob = spnego::server_init();
        let mut resp = build_hdr(cmd::NEGOTIATE, 0, 0, 1, 0, 0, 0, 0);
        let mut w = Wr::new();
        w.u16(65).u16(3).u16(dialect).u16(0);
        w.bytes(&self.server_guid);
        w.u32(0);
        w.u32(self.io_limit as u32)
            .u32(self.io_limit as u32)
            .u32(self.io_limit as u32);
        w.u64(fsops::now_filetime()).u64(0);
        w.u16((HDR_LEN + 64) as u16).u16(blob.len() as u16).u32(0);
        w.bytes(&blob);
        resp.extend_from_slice(&w.0);
        Some(resp)
    }

    /// Traite une trame (un ou plusieurs messages composés) et rend la trame de réponse.
    pub fn handle_frame(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        if let Some(resp) = self.smb1_negotiate(frame) {
            return Some(resp);
        }
        let mut outs: Vec<Out> = Vec::new();
        let mut cc = Cc::default();
        let mut off = 0usize;
        let (mut count, mut total) = (0, 0usize);
        loop {
            count += 1;
            let Some(hdr) = parse_hdr(&frame[off..]) else {
                self.log.line(&format!(
                    "en-tête SMB2 invalide ({} octets, début {:02x?}) : connexion fermée",
                    frame.len(),
                    &frame[..frame.len().min(8)]
                ));
                self.terminate = true;
                break;
            };
            let end = if hdr.next == 0 {
                frame.len()
            } else {
                let n = hdr.next as usize;
                if n < HDR_LEN || n % 8 != 0 || off + n > frame.len() {
                    self.log.line("NextCommand invalide : connexion fermée");
                    self.terminate = true;
                    break;
                }
                off + n
            };
            let msg = &frame[off..end];
            if let Some(o) = self.process(&hdr, msg, &mut cc) {
                total += o.body.len() + HDR_LEN + 8;
                outs.push(o);
            }
            // La longueur d'une trame tient sur 24 bits.
            if total > MAX_REPLY {
                self.log
                    .line("réponse composée trop grande : connexion fermée");
                self.terminate = true;
                return None;
            }
            if self.terminate || hdr.next == 0 || count >= 64 {
                break;
            }
            off = end;
        }
        self.assemble(outs)
    }

    pub(crate) fn assemble(&mut self, outs: Vec<Out>) -> Option<Vec<u8>> {
        if outs.is_empty() {
            return None;
        }
        let n = outs.len();
        let mut frame: Vec<u8> = Vec::new();
        let mut starts: Vec<(usize, usize)> = Vec::new();
        for (i, o) in outs.iter().enumerate() {
            let start = frame.len();
            let flags = if o.sign.is_some() { FLAG_SIGNED } else { 0 };
            let mut m = build_hdr(
                o.command,
                o.status,
                o.credit_charge,
                o.credit,
                flags,
                o.message_id,
                o.tree_id,
                o.session_id,
            );
            if let Some(a) = o.async_id {
                m[16] |= FLAG_ASYNC as u8;
                m[32..40].copy_from_slice(&a.to_le_bytes());
            }
            m.extend_from_slice(&o.body);
            if i + 1 < n {
                while m.len() % 8 != 0 {
                    m.push(0);
                }
                let next = m.len() as u32;
                m[20..24].copy_from_slice(&next.to_le_bytes());
            }
            if let Some((alg, key)) = &o.sign {
                let sig = crypto::sign_message(*alg, key, &m, o.message_id, true, false);
                m[48..64].copy_from_slice(&sig);
            }
            frame.extend_from_slice(&m);
            starts.push((start, frame.len()));
        }
        // Empreinte de pré-authentification : requête et réponse exactes (3.1.1).
        for (o, (s, e)) in outs.iter().zip(starts) {
            match &o.post {
                Post::None => {}
                Post::Negotiate(req) => {
                    if self.dialect >= DIALECT_311 {
                        let h = crypto::preauth_update(&[0; 64], req);
                        self.preauth = crypto::preauth_update(&h, &frame[s..e]);
                    }
                }
                Post::SessionMore(sid) => {
                    if self.dialect >= DIALECT_311 {
                        if let Some(sess) = self.sessions.get_mut(sid) {
                            sess.preauth = crypto::preauth_update(&sess.preauth, &frame[s..e]);
                        }
                    }
                }
            }
        }
        Some(frame)
    }

    fn process(&mut self, hdr: &Hdr, msg: &[u8], cc: &mut Cc) -> Option<Out> {
        let body = &msg[HDR_LEN..];
        let related = hdr.flags & FLAG_RELATED != 0 && cc.started;
        let (sid, tid) = if related {
            (cc.session_id, cc.tree_id)
        } else {
            (hdr.session_id, hdr.tree_id)
        };
        let command = hdr.command;
        let bulk = command == cmd::READ || command == cmd::WRITE;
        self.log.trace(|| {
            if bulk {
                return String::new();
            }
            format!(
                "cmd={command} msg={} sess={sid:x} tree={tid} len={} corps={:02x?}",
                hdr.message_id,
                msg.len(),
                &body[..body.len().min(24)]
            )
        });
        let mut out_sid = sid;
        let mut out_tid = tid;
        let mut post = Post::None;
        let mut sig_ok = true;
        let mut sign_response = false;
        let reply: Reply = match command {
            cmd::NEGOTIATE => {
                let (r, p) = self.negotiate(msg, body);
                post = p;
                r
            }
            cmd::SESSION_SETUP => {
                let (r, s, p) = self.session_setup(hdr, msg, body, sid);
                out_sid = s;
                post = p;
                r
            }
            cmd::ECHO => Reply::ok(vec![4, 0, 0, 0]),
            cmd::CANCEL => {
                self.log.trace(|| "annulation".into());
                if self.authorize(hdr, msg, sid).is_ok() {
                    self.notify_cancel(hdr);
                }
                return None;
            }
            _ => match self.authorize(hdr, msg, sid) {
                Err(r) => {
                    sig_ok = false;
                    r
                }
                Ok(()) => {
                    sign_response = true;
                    self.dispatch(hdr, msg, body, sid, tid, cc, &mut out_tid)
                }
            },
        };
        cc.started = true;
        cc.session_id = out_sid;
        cc.tree_id = out_tid;
        cc.last_status = reply.status;
        if !bulk || reply.status != 0 {
            self.log.trace(|| {
                format!(
                    "  -> cmd={command} statut {:#010x}, {} octets",
                    reply.status,
                    reply.body.len()
                )
            });
        }
        // Signature de la réponse.
        let mut sign = None;
        if sig_ok && command != cmd::NEGOTIATE {
            if let Some(s) = self.sessions.get(&out_sid) {
                let established = matches!(s.state, SessState::Valid);
                let more = command == cmd::SESSION_SETUP
                    && reply.status == status::MORE_PROCESSING_REQUIRED;
                if established && !more && (sign_response || command == cmd::SESSION_SETUP) {
                    sign = Some((self.sign_alg, s.signing_key));
                }
            }
        }
        // Une réponse provisoire n'est pas signée (le client ne la vérifie pas, MS-SMB2 3.2.5.1.3).
        let async_id = self.notify.started.take();
        if async_id.is_some() {
            sign = None;
        }
        // Comptabilité des crédits : la requête en consomme `max(1, CreditCharge)`. On en accorde au
        // moins autant (sinon la fenêtre d'un client qui lit par 1 Mio se vide et il bloque), au
        // moins ce qu'il demande, dans la limite de la fenêtre.
        let consumed = u32::from(hdr.credit_charge.max(1));
        self.credits_held = self.credits_held.saturating_sub(consumed);
        let want = u32::from(hdr.credit).max(consumed).max(1);
        let room = MAX_WINDOW.saturating_sub(self.credits_held);
        let credit = want
            .min(room)
            .min(u32::from(MAX_GRANT))
            .max(u32::from(self.credits_held == 0)) as u16;
        self.credits_held += u32::from(credit);
        Some(Out {
            command,
            status: reply.status,
            credit_charge: hdr.credit_charge,
            credit,
            message_id: hdr.message_id,
            tree_id: out_tid,
            session_id: out_sid,
            async_id,
            body: reply.body,
            sign,
            post: match post {
                Post::None => Post::None,
                p => p,
            },
        })
    }

    /// Session valide et signature correcte (obligatoire : la session l'exige toujours).
    fn authorize(&mut self, hdr: &Hdr, msg: &[u8], sid: u64) -> Result<(), Reply> {
        let Some(sess) = self.sessions.get(&sid) else {
            return Err(Reply::err(status::USER_SESSION_DELETED));
        };
        if !matches!(sess.state, SessState::Valid) {
            return Err(Reply::err(status::ACCESS_DENIED));
        }
        // Signature obligatoire : drapeau présent et valeur exacte.
        let signed = hdr.flags & FLAG_SIGNED != 0;
        let cancel = hdr.command == cmd::CANCEL;
        let calc = crypto::sign_message(
            self.sign_alg,
            &sess.signing_key,
            msg,
            hdr.message_id,
            false,
            cancel,
        );
        let given: &[u8] = msg.get(48..64).unwrap_or(&[]);
        if !signed || !crypto::ct_eq(&calc, given) {
            self.log
                .line("signature de requête absente ou fausse : refusée");
            return Err(Reply::err(status::ACCESS_DENIED));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        hdr: &Hdr,
        msg: &[u8],
        body: &[u8],
        sid: u64,
        tid: u32,
        cc: &mut Cc,
        out_tid: &mut u32,
    ) -> Reply {
        match hdr.command {
            cmd::LOGOFF => return self.logoff(sid),
            cmd::TREE_CONNECT => {
                let (r, t) = self.tree_connect(sid, msg, body);
                *out_tid = t;
                return r;
            }
            cmd::TREE_DISCONNECT => return self.tree_disconnect(sid, tid),
            _ => {}
        }
        // Les autres commandes exigent un arbre connecté.
        let share = match self.sessions.get(&sid).and_then(|s| s.trees.get(&tid)) {
            Some(t) => t.share,
            None => return Reply::err(status::NETWORK_NAME_DELETED),
        };
        let cx = Cx { sid, tid, share };
        let r = match hdr.command {
            cmd::CREATE => self.op_create(&cx, cc, msg, body),
            cmd::CLOSE => self.op_close(&cx, cc, body),
            cmd::FLUSH => self.op_flush(&cx, cc, body),
            cmd::READ => self.op_read(&cx, cc, body),
            cmd::WRITE => self.op_write(&cx, cc, msg, body),
            cmd::LOCK => self.op_lock(&cx, cc, hdr, body),
            cmd::IOCTL => self.op_ioctl(&cx, cc, msg, body),
            cmd::QUERY_DIRECTORY => self.op_query_directory(&cx, cc, msg, body),
            cmd::CHANGE_NOTIFY => self.op_change_notify(&cx, cc, hdr, body),
            cmd::QUERY_INFO => self.op_query_info(&cx, cc, msg, body),
            cmd::SET_INFO => self.op_set_info(&cx, cc, msg, body),
            cmd::OPLOCK_BREAK => Err(status::INVALID_DEVICE_REQUEST),
            _ => Err(status::NOT_SUPPORTED),
        };
        match r {
            Ok(rep) => rep,
            Err(s) => Reply::err(s),
        }
    }

    // ---- NEGOTIATE ---------------------------------------------------------------------------

    fn negotiate(&mut self, msg: &[u8], body: &[u8]) -> (Reply, Post) {
        if self.negotiated {
            // Une seconde négociation sur la même connexion est une erreur de protocole.
            self.terminate = true;
            return (Reply::err(status::INVALID_PARAMETER), Post::None);
        }
        match self.negotiate_inner(msg, body) {
            Ok(r) => (r, Post::Negotiate(msg.to_vec())),
            Err(s) => (Reply::err(s), Post::None),
        }
    }

    fn negotiate_inner(&mut self, msg: &[u8], body: &[u8]) -> Res {
        let mut r = Rd::new(body);
        if r.u16()? != 36 {
            return Err(status::INVALID_PARAMETER);
        }
        let count = usize::from(r.u16()?);
        let secmode = r.u16()?;
        r.skip(2)?;
        let caps = r.u32()?;
        let guid: [u8; 16] = r.arr()?;
        let ctx_off = r.u32()? as usize;
        let ctx_count = usize::from(r.u16()?);
        r.skip(2)?;
        if count == 0 || count > 64 {
            return Err(status::INVALID_PARAMETER);
        }
        let mut dialects = Vec::with_capacity(count);
        for _ in 0..count {
            dialects.push(r.u16()?);
        }
        let dialect = [DIALECT_311, DIALECT_302, DIALECT_300]
            .into_iter()
            .find(|d| dialects.contains(d))
            .ok_or(status::NOT_SUPPORTED)?;
        // Contextes de 3.1.1.
        let mut sign_alg = SignAlg::AesCmac;
        if dialect == DIALECT_311 {
            if ctx_count == 0 || ctx_count > 16 || ctx_off % 8 != 0 {
                return Err(status::INVALID_PARAMETER);
            }
            let mut c = Rd::new(msg.get(ctx_off..).ok_or(status::INVALID_PARAMETER)?);
            let mut preauth_ok = false;
            let mut offered: Vec<u16> = Vec::new();
            for i in 0..ctx_count {
                if i > 0 {
                    // Les contextes sont alignés sur 8 octets (relativement au premier).
                    let p = c.pos();
                    c.skip((8 - p % 8) % 8)?;
                }
                let ty = c.u16()?;
                let len = usize::from(c.u16()?);
                c.skip(4)?;
                let data = c.bytes(len)?;
                let mut d = Rd::new(data);
                match ty {
                    1 => {
                        let n = usize::from(d.u16()?);
                        let salt = usize::from(d.u16()?);
                        let _ = salt;
                        for _ in 0..n.min(8) {
                            if d.u16()? == 1 {
                                preauth_ok = true;
                            }
                        }
                    }
                    8 => {
                        let n = usize::from(d.u16()?);
                        for _ in 0..n.min(8) {
                            offered.push(d.u16()?);
                        }
                    }
                    _ => {}
                }
            }
            if !preauth_ok {
                return Err(status::INVALID_PARAMETER);
            }
            if self.prefer_gmac && offered.contains(&2) {
                sign_alg = SignAlg::AesGmac;
            }
        }
        self.negotiated = true;
        self.dialect = dialect;
        self.sign_alg = sign_alg;
        self.client_guid = guid;
        self.client_caps = caps;
        self.client_secmode = secmode;
        self.client_dialects = dialects;

        let blob = spnego::server_init();
        let mut w = Wr::new();
        w.u16(65).u16(3).u16(dialect);
        let ctx_n: u16 = if dialect == DIALECT_311 { 2 } else { 0 };
        w.u16(ctx_n);
        w.bytes(&self.server_guid);
        w.u32(0x4); // SMB2_GLOBAL_CAP_LARGE_MTU
        w.u32(self.io_limit as u32)
            .u32(self.io_limit as u32)
            .u32(self.io_limit as u32);
        let now = fsops::now_filetime();
        w.u64(now).u64(0);
        let sec_off = (HDR_LEN + 64) as u16;
        w.u16(sec_off).u16(blob.len() as u16);
        let ctx_off_pos = w.len();
        w.u32(0);
        w.bytes(&blob);
        if dialect == DIALECT_311 {
            w.align(8);
            // `w` part du début du corps : 64 + 64 = 128 est un multiple de 8, l'alignement relatif
            // au corps est donc aussi l'alignement absolu.
            let off = (HDR_LEN + w.len()) as u32;
            w.put_u32_at(ctx_off_pos, off);
            // Intégrité de pré-authentification : SHA-512 et sel aléatoire.
            let mut salt = [0u8; 32];
            crypto::random_bytes(&mut salt);
            w.u16(1).u16(2 + 2 + 2 + 32).u32(0);
            w.u16(1).u16(32).u16(1).bytes(&salt);
            w.align(8);
            // Algorithme de signature retenu.
            w.u16(8).u16(4).u32(0);
            w.u16(1)
                .u16(if sign_alg == SignAlg::AesGmac { 2 } else { 1 });
        }
        Ok(Reply::ok(w.0))
    }

    // ---- SESSION_SETUP -------------------------------------------------------------------------

    fn session_setup(
        &mut self,
        hdr: &Hdr,
        msg: &[u8],
        body: &[u8],
        sid: u64,
    ) -> (Reply, u64, Post) {
        if !self.negotiated {
            self.terminate = true;
            return (Reply::err(status::INVALID_PARAMETER), sid, Post::None);
        }
        let _ = hdr;
        match self.session_setup_inner(msg, body, sid) {
            Ok(v) => v,
            Err(s) => (Reply::err(s), sid, Post::None),
        }
    }

    fn session_setup_inner(
        &mut self,
        msg: &[u8],
        body: &[u8],
        mut sid: u64,
    ) -> Result<(Reply, u64, Post), Status> {
        let mut r = Rd::new(body);
        if r.u16()? != 25 {
            return Err(status::INVALID_PARAMETER);
        }
        let flags = r.u8()?;
        let _secmode = r.u8()?;
        let _caps = r.u32()?;
        let _channel = r.u32()?;
        let sec_off = usize::from(r.u16()?);
        let sec_len = usize::from(r.u16()?);
        let _prev = r.u64()?;
        if flags & 1 != 0 {
            // Liaison de canal (multi-canal) : non pris en charge.
            return Err(status::REQUEST_NOT_ACCEPTED);
        }
        let blob = slice(msg, sec_off, sec_len)?;
        if sid == 0 {
            if self.sessions.len() >= MAX_SESSIONS || self.logon_failures >= MAX_LOGON_FAILURES {
                return Err(status::INSUFFICIENT_RESOURCES);
            }
            self.next_session = self.next_session.wrapping_add(1).max(1);
            sid = self.next_session;
            let mut rnd = [0u8; 4];
            crypto::random_bytes(&mut rnd);
            sid ^= u64::from(u32::from_le_bytes(rnd)) << 32 & 0x7fff_ffff_0000_0000;
            if sid == 0 || self.sessions.contains_key(&sid) {
                return Err(status::INSUFFICIENT_RESOURCES);
            }
            let ntlm = Ntlm::new(&self.cfg.user, &self.password);
            self.sessions.insert(
                sid,
                Session {
                    state: SessState::InProgress,
                    signing_key: [0; 16],
                    trees: HashMap::new(),
                    next_tree: 1,
                    preauth: self.preauth,
                    auth: Some(Auth {
                        ntlm,
                        stage: 1,
                        raw: false,
                    }),
                },
            );
        }
        let dialect = self.dialect;
        let Some(sess) = self.sessions.get_mut(&sid) else {
            return Err(status::USER_SESSION_DELETED);
        };
        if !matches!(sess.state, SessState::InProgress) {
            return Err(status::REQUEST_NOT_ACCEPTED);
        }
        if dialect >= DIALECT_311 {
            sess.preauth = crypto::preauth_update(&sess.preauth, msg);
        }
        let Some(auth) = sess.auth.as_mut() else {
            return Err(status::INVALID_PARAMETER);
        };
        // Enveloppe : NTLMSSP brut ou SPNEGO.
        let raw = blob.starts_with(b"NTLMSSP\0");
        let (token, offers_ntlm): (Option<&[u8]>, bool) = if raw {
            (Some(blob), true)
        } else {
            match spnego::parse(blob) {
                Some(p) => (p.token, p.offers_ntlm || !blob.starts_with(&[0x60])),
                None => {
                    let s = sid;
                    return self.fail_logon(s, "jeton SPNEGO illisible");
                }
            }
        };
        auth.raw = raw;
        let wrap = |state: u8, tok: Option<&[u8]>, raw: bool| -> Vec<u8> {
            if raw {
                tok.map(<[u8]>::to_vec).unwrap_or_default()
            } else {
                spnego::resp(state, state == spnego::ACCEPT_INCOMPLETE, tok)
            }
        };
        let session_body = |blob: &[u8]| -> Vec<u8> {
            let mut w = Wr::new();
            w.u16(9).u16(0).u16(72).u16(blob.len() as u16).bytes(blob);
            w.0
        };
        match auth.stage {
            1 => {
                let tok = match token {
                    Some(t) if t.starts_with(b"NTLMSSP\0") && offers_ntlm => t,
                    _ if !raw && offers_ntlm => {
                        // Premier mécanisme inconnu : invite à passer par NTLMSSP.
                        let b = spnego::resp(spnego::ACCEPT_INCOMPLETE, true, None);
                        return Ok((
                            Reply::with_status(status::MORE_PROCESSING_REQUIRED, session_body(&b)),
                            sid,
                            Post::SessionMore(sid),
                        ));
                    }
                    _ => return self.fail_logon(sid, "NTLMSSP non proposé"),
                };
                match auth.ntlm.negotiate(tok, fsops::now_filetime()) {
                    Ok(ch) => {
                        auth.stage = 2;
                        let b = wrap(spnego::ACCEPT_INCOMPLETE, Some(&ch), raw);
                        Ok((
                            Reply::with_status(status::MORE_PROCESSING_REQUIRED, session_body(&b)),
                            sid,
                            Post::SessionMore(sid),
                        ))
                    }
                    Err(_) => self.fail_logon(sid, "NEGOTIATE NTLM invalide"),
                }
            }
            _ => {
                let Some(tok) = token else {
                    return self.fail_logon(sid, "AUTHENTICATE absent");
                };
                match auth.ntlm.authenticate(tok) {
                    Ok(key) => {
                        let hash = sess.preauth;
                        sess.signing_key = crypto::signing_key(dialect, &key, &hash);
                        sess.state = SessState::Valid;
                        sess.auth = None;
                        self.log.line("session authentifiée");
                        let b = wrap(spnego::ACCEPT_COMPLETED, None, raw);
                        Ok((Reply::ok(session_body(&b)), sid, Post::None))
                    }
                    Err(e) => {
                        self.log.line(&format!("authentification refusée : {e:?}"));
                        self.fail_logon(sid, "échec")
                    }
                }
            }
        }
    }

    fn fail_logon(&mut self, sid: u64, why: &str) -> Result<(Reply, u64, Post), Status> {
        self.logon_failures += 1;
        self.log
            .line(&format!("échec d'ouverture de session : {why}"));
        self.sessions.remove(&sid);
        if self.logon_failures >= MAX_LOGON_FAILURES {
            self.terminate = true;
        }
        Ok((Reply::err(status::LOGON_FAILURE), sid, Post::None))
    }

    fn logoff(&mut self, sid: u64) -> Reply {
        self.close_session_opens(sid);
        self.sessions.remove(&sid);
        Reply::ok(vec![4, 0, 0, 0])
    }

    fn close_session_opens(&mut self, sid: u64) {
        let ids: Vec<u64> = self
            .opens
            .iter()
            .filter(|(_, o)| o.session == sid)
            .map(|(k, _)| *k)
            .collect();
        for id in ids {
            self.close_open(id);
        }
    }

    // ---- TREE_CONNECT --------------------------------------------------------------------------

    fn tree_connect(&mut self, sid: u64, msg: &[u8], body: &[u8]) -> (Reply, u32) {
        match self.tree_connect_inner(sid, msg, body) {
            Ok((r, t)) => (r, t),
            Err(s) => (Reply::err(s), 0),
        }
    }

    /// Partages relus dans `path` à chaque montage : Windows garde une seule connexion pour tous ses
    /// lecteurs, un dossier ajouté depuis y serait sinon inconnu.
    pub fn set_config_path(&mut self, path: PathBuf) {
        self.config_path = Some(path);
    }

    fn share_named(&mut self, name: &str) -> Result<usize, Status> {
        let fresh = self.config_path.as_deref().map(Config::load);
        let Some(Ok(cfg)) = fresh else {
            if let Some(Err(e)) = fresh {
                self.log.line(&e);
            }
            return self
                .shares
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(name))
                .ok_or(status::BAD_NETWORK_NAME);
        };
        let wanted = cfg
            .shares
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .ok_or(status::BAD_NETWORK_NAME)?;
        let root = ShareRoot::open(&wanted.name, &wanted.path, wanted.read_only, wanted.hidden)
            .map_err(|e| {
                self.log
                    .line(&format!("partage {} indisponible : {e}", wanted.name));
                status::BAD_NETWORK_NAME
            })?;
        let known = self
            .shares
            .iter()
            .position(|s| s.name == root.name && s.key == root.key && s.readonly == root.readonly);
        if let Some(i) = known {
            return Ok(i);
        }
        if self.shares.len() >= MAX_SHARES {
            return Err(status::INSUFFICIENT_RESOURCES);
        }
        self.shares.push(root);
        Ok(self.shares.len() - 1)
    }

    fn tree_connect_inner(
        &mut self,
        sid: u64,
        msg: &[u8],
        body: &[u8],
    ) -> Result<(Reply, u32), Status> {
        let mut r = Rd::new(body);
        if r.u16()? != 9 {
            return Err(status::INVALID_PARAMETER);
        }
        let _flags = r.u16()?;
        let off = usize::from(r.u16()?);
        let len = usize::from(r.u16()?);
        let path = utf16le_to_string(slice(msg, off, len)?).ok_or(status::BAD_NETWORK_NAME)?;
        // `\\serveur\partage` : le nom du serveur n'est pas vérifié (adresse IP, nom NetBIOS…).
        let rest = path.strip_prefix("\\\\").ok_or(status::BAD_NETWORK_NAME)?;
        let mut parts = rest.split('\\');
        let _server = parts.next().ok_or(status::BAD_NETWORK_NAME)?;
        let name = parts.next().ok_or(status::BAD_NETWORK_NAME)?;
        if parts.next().is_some() || name.is_empty() {
            return Err(status::BAD_NETWORK_NAME);
        }
        let share = if name.eq_ignore_ascii_case("IPC$") {
            None
        } else {
            Some(self.share_named(name)?)
        };
        let sess = self
            .sessions
            .get_mut(&sid)
            .ok_or(status::USER_SESSION_DELETED)?;
        if sess.trees.len() >= MAX_TREES {
            return Err(status::INSUFFICIENT_RESOURCES);
        }
        let tid = sess.next_tree;
        sess.next_tree = sess.next_tree.wrapping_add(1).max(1);
        sess.trees.insert(tid, Tree { share });
        let (ty, access) = match share {
            None => (2u8, 0x001F_01FFu32),
            Some(i) if self.shares[i].readonly => (1, 0x0012_00A9),
            Some(_) => (1, 0x001F_01FF),
        };
        let mut w = Wr::new();
        w.u16(16).u8(ty).u8(0);
        w.u32(0); // ShareFlags : mise en cache manuelle
        w.u32(0); // Capabilities
        w.u32(access);
        Ok((Reply::ok(w.0), tid))
    }

    fn tree_disconnect(&mut self, sid: u64, tid: u32) -> Reply {
        let ids: Vec<u64> = self
            .opens
            .iter()
            .filter(|(_, o)| o.session == sid && o.tree == tid)
            .map(|(k, _)| *k)
            .collect();
        for id in ids {
            self.close_open(id);
        }
        if let Some(s) = self.sessions.get_mut(&sid) {
            if s.trees.remove(&tid).is_none() {
                return Reply::err(status::NETWORK_NAME_DELETED);
            }
        }
        Reply::ok(vec![4, 0, 0, 0])
    }

    /// Partages décrits au client (`NetrShareEnum`).
    pub(crate) fn share_entries(&self) -> Vec<ShareEntry> {
        let mut v: Vec<ShareEntry> = self
            .shares
            .iter()
            .filter(|s| !s.hidden)
            .map(|s| ShareEntry {
                name: s.name.clone(),
                comment: "Ferrovisor".into(),
                path: format!("C:\\{}", s.name),
                ipc: false,
            })
            .collect();
        v.push(ShareEntry {
            name: "IPC$".into(),
            comment: "IPC distant".into(),
            path: String::new(),
            ipc: true,
        });
        v
    }

    /// Validation de la négociation (FSCTL_VALIDATE_NEGOTIATE_INFO) : doit refléter exactement ce qui
    /// a été négocié ; sinon la connexion est coupée (attaque par rétrogradation).
    pub(crate) fn validate_negotiate(&mut self, input: &[u8]) -> Result<Vec<u8>, Status> {
        let mut r = Rd::new(input);
        let caps = r.u32()?;
        let guid: [u8; 16] = r.arr()?;
        let secmode = r.u16()?;
        let n = usize::from(r.u16()?);
        if n == 0 || n > 64 {
            return Err(status::INVALID_PARAMETER);
        }
        let mut dialects = Vec::with_capacity(n);
        for _ in 0..n {
            dialects.push(r.u16()?);
        }
        if caps != self.client_caps
            || guid != self.client_guid
            || secmode != self.client_secmode
            || dialects != self.client_dialects
        {
            self.terminate = true;
            return Err(status::ACCESS_DENIED);
        }
        let mut w = Wr::new();
        w.u32(0x4).bytes(&self.server_guid).u16(3).u16(self.dialect);
        Ok(w.0)
    }
}
