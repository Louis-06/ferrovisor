//! Boucle principale : canal de contrôle (socket Unix, protocole de swtpm) et canal de données
//! (descripteur passé par `CMD_SET_DATAFD`), dans un seul fil, comme `mainLoop` de swtpm.
//!
//! Tout ce qui vient d'un socket est borné : taille d'un blob, nombre de descripteurs reçus,
//! délais de lecture. Une entrée hostile ou tronquée donne une réponse d'erreur ou la fermeture
//! de la connexion, jamais une panique.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use crate::consts::*;
use crate::engine::{fatal_response, shutdown_command, startup_command, Engine, StateKind};
use crate::nvstore::{self, DirLock, NvDir, MAX_STATE_SIZE};
use crate::options::{Settings, Startup};
use crate::tpm_log;

/// Plus grosse commande TPM acceptée sur le canal de données (le tampon de libtpms fait ≤ 8 Kio).
const MAX_DATA_COMMAND: usize = 64 * 1024;
/// En-tête d'une commande TPM : tag (2), taille (4), ordinal (4).
const TPM_HEADER: usize = 10;
/// Taille du tampon de réception du canal de contrôle (`sizeof(struct input)` de swtpm).
const CTRL_BUF: usize = 4 + 4 + 4096;
/// Délai maximal pour recevoir une commande de contrôle complète (swtpm : 500 ms).
const CTRL_DEADLINE: Duration = Duration::from_millis(500);
/// Délai maximal entre deux morceaux d'un blob d'état.
const BLOB_CHUNK_TIMEOUT: Duration = Duration::from_secs(5);
/// Descripteurs acceptés dans un seul message (les autres sont fermés).
const MAX_FDS: usize = 8;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Descripteur d'écriture du tube d'arrêt (gestionnaire de signal).
static STOP_PIPE_W: AtomicI32 = AtomicI32::new(-1);

/// Demande d'arrêt : un tube que `poll` surveille (sûr dans un gestionnaire de signal).
pub struct Stop {
    r: OwnedFd,
    w: OwnedFd,
    flag: AtomicBool,
}

impl Stop {
    pub fn new() -> std::io::Result<Self> {
        let mut fds = [0i32; 2];
        // SAFETY: `fds` a la place de deux entiers, comme l'exige pipe(2).
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pipe(2) vient de renvoyer deux descripteurs neufs que nous possédons.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&r, &w] {
            // SAFETY: descripteurs valides ; options de fichier standard.
            unsafe {
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
        }
        Ok(Self {
            r,
            w,
            flag: AtomicBool::new(false),
        })
    }

    /// Demande l'arrêt (peut être appelée depuis un autre fil).
    pub fn trigger(&self) {
        self.flag.store(true, Ordering::SeqCst);
        // SAFETY: écriture d'un octet dans un tube que nous possédons.
        unsafe { libc::write(self.w.as_raw_fd(), b"T".as_ptr().cast(), 1) };
    }

    pub fn requested(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Installe les gestionnaires de SIGTERM, SIGINT, SIGHUP, SIGQUIT qui écrivent dans le tube.
    pub fn install_signal_handlers(&self) {
        extern "C" fn on_signal(_sig: libc::c_int) {
            let w = STOP_PIPE_W.load(Ordering::SeqCst);
            if w >= 0 {
                // SAFETY: write(2) est async-signal-safe ; `w` est le tube d'arrêt, toujours ouvert.
                unsafe { libc::write(w, b"S".as_ptr().cast(), 1) };
            }
        }
        STOP_PIPE_W.store(self.w.as_raw_fd(), Ordering::SeqCst);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
            // SAFETY: `sigaction` zéro-initialisée, gestionnaire `extern "C"` qui n'utilise que
            // write(2).
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = on_signal as *const () as usize;
                libc::sigemptyset(&mut sa.sa_mask);
                libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    }

    fn fd(&self) -> RawFd {
        self.r.as_raw_fd()
    }

    fn drain(&self) {
        let mut b = [0u8; 16];
        // SAFETY: lecture dans un tampon local d'un tube non bloquant que nous possédons.
        unsafe { libc::read(self.r.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) };
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn poll_fds(fds: &mut [libc::pollfd], timeout_ms: i32) -> std::io::Result<usize> {
    // SAFETY: `fds` est une tranche valide de `pollfd` ; la longueur est celle de la tranche.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if n < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn pollfd(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Reçoit un message du canal de contrôle avec les descripteurs joints (`SCM_RIGHTS`).
fn recv_with_fds(fd: RawFd, buf: &mut [u8]) -> std::io::Result<(usize, Vec<OwnedFd>)> {
    // SAFETY: CMSG_SPACE est un calcul de taille pur.
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<i32>()) as u32) } as usize;
    let mut ctl = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: structure C de zéros ; les champs utilisés sont remplis ci-dessous.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let n = loop {
        msg.msg_control = ctl.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        // SAFETY: `msg` pointe vers `iov` et `ctl`, vivants et assez grands (espace calculé).
        let n = unsafe { libc::recvmsg(fd, &mut msg, 0) };
        if n >= 0 {
            break n as usize;
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut fds = Vec::new();
    // SAFETY: parcours des messages de contrôle écrits par le noyau dans `ctl` ; chaque entier est
    // lu sans alignement exigé, dans la limite de `cmsg_len` et des octets reçus.
    unsafe {
        // Message tronqué : `cmsg_len` garde la longueur d'origine, on s'arrête au tampon reçu.
        let end = ctl.as_ptr() as usize + (msg.msg_controllen as usize).min(space);
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            let h = &*c;
            if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_RIGHTS {
                let p = libc::CMSG_DATA(c) as *const i32;
                let data = (h.cmsg_len as usize)
                    .saturating_sub(libc::CMSG_LEN(0) as usize)
                    .min(end.saturating_sub(p as usize));
                for k in 0..data / std::mem::size_of::<i32>() {
                    let raw = std::ptr::read_unaligned(p.add(k));
                    if raw >= 0 {
                        libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
                        fds.push(OwnedFd::from_raw_fd(raw));
                    }
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    Ok((n, fds))
}

fn is_socket(fd: RawFd) -> bool {
    // SAFETY: `stat` est une sortie ; descripteur quelconque (l'erreur est testée).
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK
    }
}

/// Sortie d'une commande de contrôle.
enum Reply {
    /// Réponse à écrire telle quelle.
    Bytes(Vec<u8>),
    /// Réponse déjà envoyée (GET_STATEBLOB, SET_STATEBLOB) ; connexion à garder.
    Sent,
    /// Fermer le client de contrôle.
    Close,
}

fn res(code: u32) -> Reply {
    Reply::Bytes(code.to_be_bytes().to_vec())
}

/// Le démon : un moteur, un dossier d'état, les deux canaux.
pub struct Daemon<E: Engine> {
    engine: E,
    nv: NvDir,
    cfg: Settings,
    running: bool,
    locality: u8,
    last_command: u32,
    data: Option<UnixStream>,
    data_buf: Vec<u8>,
    exit: bool,
    lock: Option<DirLock>,
}

impl<E: Engine> Daemon<E> {
    pub fn new(engine: E, nv: NvDir, cfg: Settings) -> Self {
        Self {
            engine,
            nv,
            cfg,
            running: false,
            locality: 0,
            last_command: ORDINAL_NONE,
            data: None,
            data_buf: Vec::new(),
            exit: false,
            lock: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    // ----- cycle de vie du TPM ------------------------------------------------------------

    /// `tpmlib_start` : mise sous tension (verrou, MainInit, suppression facultative du volatil).
    fn start_tpm(&mut self, init_flags: u32) -> u32 {
        let rc = self.engine.start();
        if rc != TPM_SUCCESS {
            return rc;
        }
        if self.cfg.lock && self.lock.is_none() {
            match DirLock::acquire(self.nv.dir(), 0) {
                Ok(l) => self.lock = Some(l),
                Err(e) => {
                    tpm_log!("{e}");
                    self.engine.terminate();
                    return TPM_FAIL;
                }
            }
        }
        if init_flags & PTM_INIT_FLAG_DELETE_VOLATILE != 0
            && self.nv.delete(NAME_VOLATILE, false).is_err()
        {
            tpm_log!("Error: Could not delete the volatile state of the TPM.");
            self.engine.terminate();
            return TPM_FAIL;
        }
        TPM_SUCCESS
    }

    /// `tpmlib_maybe_send_tpm2_shutdown` : `TPM2_Shutdown(STATE)` (sinon `CLEAR`) si la dernière
    /// commande n'était pas déjà un Shutdown, pour ne perdre ni PCR ni état d'hibernation.
    fn maybe_send_shutdown(&mut self) {
        if self.last_command == TPM2_CC_SHUTDOWN {
            return;
        }
        for su in [TPM2_SU_STATE, TPM2_SU_CLEAR] {
            let Ok(r) = self.engine.process(&shutdown_command(su)) else {
                continue;
            };
            if r.len() < TPM_HEADER {
                continue;
            }
            match be32(&r[6..10]) {
                TPM_SUCCESS => {
                    self.last_command = TPM2_CC_SHUTDOWN;
                    break;
                }
                // TPM pas encore démarré par TPM2_Startup : rien à sauvegarder.
                TPM_RC_INITIALIZE => break,
                _ => {}
            }
        }
    }

    fn stop_tpm(&mut self) {
        if self.running && !self.cfg.disable_auto_shutdown {
            self.maybe_send_shutdown();
        }
        self.engine.terminate();
        self.running = false;
    }

    /// Démarrage sans `CMD_INIT` (`--flags not-need-init`) ou envoi de `TPM2_Startup`.
    pub fn startup(&mut self) -> Result<(), String> {
        if !self.cfg.need_init {
            let rc = self.start_tpm(0);
            if rc != TPM_SUCCESS {
                return Err(format!("impossible de démarrer le TPM (code {rc:#x})"));
            }
            self.running = true;
        }
        let su = match self.cfg.startup {
            Startup::None => return Ok(()),
            Startup::Clear => TPM2_SU_CLEAR,
            Startup::State => TPM2_SU_STATE,
        };
        if !self.running {
            return Err("--flags startup-… exige not-need-init".into());
        }
        let cmd = startup_command(su);
        self.last_command = TPM2_CC_STARTUP;
        self.engine
            .process(&cmd)
            .map(|_| ())
            .map_err(|rc| format!("TPM2_Startup a échoué (code {rc:#x})"))
    }

    /// Arrêt ordonné (signal, `CMD_SHUTDOWN`, fin du client) : Shutdown automatique puis arrêt.
    pub fn finish(&mut self) {
        self.stop_tpm();
        self.lock = None;
    }

    // ----- boucle -----------------------------------------------------------------------

    /// Sert jusqu'à `CMD_SHUTDOWN`, signal d'arrêt ou perte du client (selon les options).
    pub fn run(&mut self, listener: &UnixListener, stop: &Stop) {
        let mut ctrl: Option<UnixStream> = None;
        let mut ctrl_seen = false;
        while !self.exit && !stop.requested() {
            let mut fds = vec![pollfd(stop.fd())];
            let (mut i_data, mut i_ctrl, mut i_listen) = (None, None, None);
            if let Some(d) = &self.data {
                i_data = Some(fds.len());
                fds.push(pollfd(d.as_raw_fd()));
            }
            if let Some(c) = &ctrl {
                i_ctrl = Some(fds.len());
                fds.push(pollfd(c.as_raw_fd()));
            } else {
                i_listen = Some(fds.len());
                fds.push(pollfd(listener.as_raw_fd()));
            }
            match poll_fds(&mut fds, -1) {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    tpm_log!("poll : {e}");
                    break;
                }
            }
            if fds[0].revents != 0 {
                // Demande d'arrêt (signal ou `trigger`).
                stop.drain();
                break;
            }
            if let Some(i) = i_listen {
                if fds[i].revents & libc::POLLIN != 0 {
                    match listener.accept() {
                        Ok((s, _)) => {
                            let _ = s.set_write_timeout(Some(SEND_TIMEOUT));
                            ctrl = Some(s);
                            ctrl_seen = true;
                        }
                        Err(e) => tpm_log!("accept : {e}"),
                    }
                }
            }
            if let (Some(i), Some(c)) = (i_ctrl, ctrl.as_mut()) {
                if fds[i].revents != 0 {
                    let keep = self.serve_ctrl(c);
                    if !keep {
                        ctrl = None;
                        if self.cfg.ctrl.as_ref().is_some_and(|c| c.terminate) && ctrl_seen {
                            self.exit = true;
                        }
                    }
                    if self.exit {
                        break;
                    }
                }
            }
            if let (Some(i), true) = (i_data, self.data.is_some()) {
                if fds[i].revents != 0 && !self.serve_data() {
                    // Canal de données fermé : avec --terminate, c'est la fin (swtpm de même).
                    self.data = None;
                    self.data_buf.clear();
                    if self.cfg.terminate {
                        self.exit = true;
                    }
                }
            }
        }
        self.finish();
    }

    // ----- canal de données ---------------------------------------------------------------

    /// Lit ce qui est disponible, exécute chaque commande complète. `false` : canal fermé.
    fn serve_data(&mut self) -> bool {
        let Some(mut d) = self.data.take() else {
            return false;
        };
        let mut chunk = [0u8; 4096];
        let n = loop {
            match d.read(&mut chunk) {
                Ok(n) => break n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break 0,
            }
        };
        if n == 0 {
            return false;
        }
        self.data_buf.extend_from_slice(&chunk[..n]);
        let mut ok = true;
        while self.data_buf.len() >= TPM_HEADER {
            let declared = be32(&self.data_buf[2..6]) as usize;
            let cmd: Vec<u8> = if (TPM_HEADER..=MAX_DATA_COMMAND).contains(&declared) {
                if self.data_buf.len() < declared {
                    // Commande incomplète : attendre la suite (le tampon reste borné).
                    break;
                }
                self.data_buf.drain(..declared).collect()
            } else {
                // Taille incohérente : libtpms renverra sa propre erreur ; on jette le tampon.
                let n = self.data_buf.len().min(MAX_DATA_COMMAND);
                let v = self.data_buf[..n].to_vec();
                self.data_buf.clear();
                v
            };
            let rsp = self.process_command(&cmd);
            if d.write_all(&rsp).is_err() {
                ok = false;
                break;
            }
        }
        if self.data_buf.len() > MAX_DATA_COMMAND {
            self.data_buf.clear();
            ok = false;
        }
        self.data = Some(d);
        ok
    }

    /// Une commande TPM : réponse d'erreur fatale si le TPM est arrêté.
    pub fn process_command(&mut self, cmd: &[u8]) -> Vec<u8> {
        if !self.running {
            return fatal_response();
        }
        if cmd.len() >= TPM_HEADER {
            let ord = be32(&cmd[6..10]);
            if ord != ORDINAL_NONE {
                self.last_command = ord;
            }
        }
        match self.engine.process(cmd) {
            Ok(r) if !r.is_empty() => r,
            _ => fatal_response(),
        }
    }

    // ----- canal de contrôle --------------------------------------------------------------

    /// Lit et exécute une commande de contrôle. `false` : fermer ce client.
    fn serve_ctrl(&mut self, c: &mut UnixStream) -> bool {
        let mut buf = vec![0u8; CTRL_BUF];
        let fd = c.as_raw_fd();
        let (mut n, mut fds) = match recv_with_fds(fd, &mut buf) {
            Ok((0, _)) | Err(_) => return false,
            Ok(v) => v,
        };
        let deadline = Instant::now() + CTRL_DEADLINE;
        let needed = |buf: &[u8], n: usize| -> usize {
            if n < 4 {
                return 4;
            }
            4 + match be32(&buf[0..4]) {
                CMD_INIT | CMD_SET_BUFFERSIZE | CMD_LOCK_STORAGE => 4,
                CMD_SET_LOCALITY | CMD_RESET_TPMESTABLISHED => 1,
                CMD_GET_STATEBLOB | CMD_SET_STATEBLOB => 12,
                _ => 0,
            }
        };
        while n < needed(&buf, n) && n < buf.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut p = [pollfd(fd)];
            match poll_fds(&mut p, left.as_millis().min(i32::MAX as u128) as i32) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
            match recv_with_fds(fd, &mut buf[n..]) {
                Ok((0, _)) | Err(_) => return false,
                Ok((m, more)) => {
                    n += m;
                    fds.extend(more);
                }
            }
        }
        if n < 4 {
            return self.write_reply(c, Reply::Bytes(TPM_BAD_PARAMETER.to_be_bytes().to_vec()));
        }
        let cmd = be32(&buf[0..4]);
        let body = buf[4..n].to_vec();
        let reply = self.exec_ctrl(c, cmd, &body, fds);
        self.write_reply(c, reply)
    }

    fn write_reply(&mut self, c: &mut UnixStream, r: Reply) -> bool {
        match r {
            Reply::Bytes(b) => c.write_all(&b).is_ok(),
            Reply::Sent => true,
            Reply::Close => false,
        }
    }

    fn exec_ctrl(&mut self, c: &mut UnixStream, cmd: u32, body: &[u8], fds: Vec<OwnedFd>) -> Reply {
        let n = body.len();
        // Les descripteurs joints à autre chose que SET_DATAFD sont fermés (à la sortie de la fonction).
        if cmd != CMD_SET_DATAFD {
            drop(fds);
            return self.exec_ctrl_nofd(c, cmd, body, n);
        }
        // CMD_SET_DATAFD
        if self.data.is_some() {
            return res(TPM_IOERROR);
        }
        let mut it = fds.into_iter();
        let Some(first) = it.next() else {
            tpm_log!("no valid data socket in message");
            return res(TPM_BAD_PARAMETER);
        };
        drop(it);
        if !is_socket(first.as_raw_fd()) {
            tpm_log!("data descriptor is not a socket");
            return res(TPM_BAD_PARAMETER);
        }
        let s = UnixStream::from(first);
        let _ = s.set_write_timeout(Some(SEND_TIMEOUT));
        self.data = Some(s);
        self.data_buf.clear();
        res(TPM_SUCCESS)
    }

    fn exec_ctrl_nofd(&mut self, c: &mut UnixStream, cmd: u32, body: &[u8], n: usize) -> Reply {
        match cmd {
            CMD_GET_CAPABILITY => {
                let mut v = TPM_SUCCESS.to_be_bytes().to_vec();
                v.extend_from_slice(&SUPPORTED_CAPS.to_be_bytes());
                Reply::Bytes(v)
            }
            CMD_INIT => {
                if n != 4 {
                    return res(TPM_BAD_PARAMETER);
                }
                if self.running && !self.cfg.disable_auto_shutdown {
                    self.maybe_send_shutdown();
                }
                self.engine.terminate();
                self.running = false;
                let rc = self.start_tpm(be32(body));
                if rc == TPM_SUCCESS {
                    self.running = true;
                } else {
                    tpm_log!("Error: Could not initialize the TPM (code {rc:#x})");
                }
                res(rc)
            }
            CMD_STOP => {
                if n != 0 {
                    return res(TPM_BAD_PARAMETER);
                }
                self.stop_tpm();
                res(TPM_SUCCESS)
            }
            CMD_SHUTDOWN => {
                if n != 0 {
                    return res(TPM_BAD_PARAMETER);
                }
                self.stop_tpm();
                self.exit = true;
                res(TPM_SUCCESS)
            }
            CMD_GET_TPMESTABLISHED => {
                if !self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                if n != 0 {
                    return res(TPM_BAD_PARAMETER);
                }
                let mut v = vec![0u8; 8];
                match self.engine.established() {
                    Ok(bit) => v[4] = u8::from(bit),
                    Err(rc) => v[0..4].copy_from_slice(&rc.to_be_bytes()),
                }
                Reply::Bytes(v)
            }
            CMD_RESET_TPMESTABLISHED => {
                if !self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                if n < 1 {
                    return res(TPM_BAD_PARAMETER);
                }
                if body[0] > 4 {
                    return res(TPM_BAD_LOCALITY);
                }
                self.engine.set_locality(body[0]);
                let rc = self.engine.reset_established();
                self.engine.set_locality(self.locality);
                res(rc)
            }
            CMD_SET_LOCALITY => {
                if n < 1 {
                    return res(TPM_BAD_PARAMETER);
                }
                let loc = body[0];
                if loc > 4 || (loc == 4 && self.cfg.reject_locality_4) {
                    return res(TPM_BAD_LOCALITY);
                }
                self.locality = loc;
                self.engine.set_locality(loc);
                res(TPM_SUCCESS)
            }
            CMD_CANCEL_TPM_CMD => {
                if !self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                if n != 0 {
                    return res(TPM_BAD_PARAMETER);
                }
                res(self.engine.cancel())
            }
            CMD_STORE_VOLATILE => {
                if !self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                if n != 0 {
                    return res(TPM_BAD_PARAMETER);
                }
                res(self.engine.store_volatile())
            }
            CMD_GET_STATEBLOB => {
                if !self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                if n < 12 {
                    return res(TPM_BAD_PARAMETER);
                }
                self.get_state_blob(c, be32(&body[4..8]), be32(&body[8..12]))
            }
            CMD_SET_STATEBLOB => {
                if self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                if n < 12 {
                    return res(TPM_BAD_PARAMETER);
                }
                self.set_state_blob(
                    c,
                    be32(&body[0..4]),
                    be32(&body[4..8]),
                    be32(&body[8..12]),
                    &body[12..],
                )
            }
            CMD_GET_CONFIG => {
                if n != 0 {
                    return res(TPM_BAD_PARAMETER);
                }
                // Résultat, drapeaux : ni clé de fichier ni clé de migration.
                Reply::Bytes(vec![0u8; 8])
            }
            CMD_SET_BUFFERSIZE => {
                if n < 4 {
                    return res(TPM_BAD_PARAMETER);
                }
                let wanted = be32(body);
                if wanted > 0 && self.running {
                    return res(TPM_BAD_ORDINAL);
                }
                let (size, min, max) = self.engine.set_buffer_size(wanted);
                let mut v = TPM_SUCCESS.to_be_bytes().to_vec();
                for x in [size, min, max] {
                    v.extend_from_slice(&x.to_be_bytes());
                }
                Reply::Bytes(v)
            }
            CMD_LOCK_STORAGE => {
                if n < 4 {
                    return res(TPM_BAD_PARAMETER);
                }
                if self.cfg.lock && self.lock.is_none() {
                    match DirLock::acquire(self.nv.dir(), be32(body).min(1000)) {
                        Ok(l) => self.lock = Some(l),
                        Err(_) => return res(TPM_FAIL),
                    }
                }
                res(TPM_SUCCESS)
            }
            // Hachage (TPM 1.2) et CMD_GET_INFO : non gérés, comme une commande inconnue.
            other => {
                tpm_log!("Error: Unknown command: {other:#010x}");
                res(TPM_BAD_ORDINAL)
            }
        }
    }

    /// `CMD_GET_STATEBLOB` : en-tête de 16 octets (résultat, drapeaux, longueur totale, longueur
    /// du morceau) puis les données ; tout le blob (à partir de `offset`) d'un seul morceau.
    fn get_state_blob(&mut self, c: &mut UnixStream, blob_type: u32, offset: u32) -> Reply {
        let mut rc = TPM_SUCCESS;
        let mut blob: Vec<u8> = Vec::new();
        match StateKind::from_blob_type(blob_type) {
            None => rc = TPM_FAIL,
            Some(kind) => {
                if kind == StateKind::Volatile {
                    rc = self.engine.store_volatile();
                }
                if rc == TPM_SUCCESS {
                    match self
                        .nv
                        .load(kind.file_name())
                        .and_then(|p| nvstore::encode_blob(&p))
                    {
                        Ok(b) => blob = b,
                        Err(e) => rc = e,
                    }
                }
                if kind == StateKind::Volatile {
                    // Le fichier d'état volatil ne doit pas rester sur le disque.
                    let _ = self.nv.delete(kind.file_name(), false);
                }
            }
        }
        let off = offset as usize;
        let data: &[u8] = if rc == TPM_SUCCESS && off < blob.len() {
            &blob[off..]
        } else {
            &[]
        };
        let mut out = Vec::with_capacity(16 + data.len());
        out.extend_from_slice(&rc.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // jamais chiffré
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
        if c.write_all(&out).is_err() {
            return Reply::Close;
        }
        Reply::Sent
    }

    /// `CMD_SET_STATEBLOB` : la longueur annoncée est bornée, le blob est lu en entier (même s'il
    /// est refusé, pour ne pas laisser d'octets pris pour une commande), puis donné à libtpms.
    fn set_state_blob(
        &mut self,
        c: &mut UnixStream,
        state_flags: u32,
        blob_type: u32,
        length: u32,
        first: &[u8],
    ) -> Reply {
        let length = length as usize;
        if length > MAX_STATE_SIZE {
            // Pas question de lire autant : on répond puis on ferme.
            let _ = c.write_all(&TPM_SIZE.to_be_bytes());
            return Reply::Close;
        }
        let mut blob = Vec::with_capacity(length);
        blob.extend_from_slice(&first[..first.len().min(length)]);
        let mut rc = TPM_SUCCESS;
        if first.len() > length {
            rc = TPM_BAD_PARAMETER;
        }
        while blob.len() < length {
            let mut p = [pollfd(c.as_raw_fd())];
            match poll_fds(&mut p, BLOB_CHUNK_TIMEOUT.as_millis() as i32) {
                Ok(0) => return Reply::Close,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Reply::Close,
            }
            let mut chunk = vec![0u8; (length - blob.len()).min(64 * 1024)];
            match c.read(&mut chunk) {
                Ok(0) | Err(_) => return Reply::Close,
                Ok(m) => blob.extend_from_slice(&chunk[..m]),
            }
        }
        if rc == TPM_SUCCESS {
            rc = match StateKind::from_blob_type(blob_type) {
                None => TPM_BAD_PARAMETER,
                Some(kind) if length == 0 => self.engine.set_state(kind, &[]),
                Some(kind) => match nvstore::decode_blob(&blob, state_flags & 2 != 0) {
                    Ok(plain) => self.engine.set_state(kind, &plain),
                    Err(e) => e,
                },
            };
        }
        if c.write_all(&rc.to_be_bytes()).is_err() {
            return Reply::Close;
        }
        Reply::Sent
    }
}

/// Ouvre le socket de contrôle (`unixio_open_socket` de swtpm : l'ancien fichier est supprimé,
/// droits `mode`).
pub fn open_ctrl_socket(path: &PathBuf, mode: u32) -> Result<UnixListener, String> {
    let _ = std::fs::remove_file(path);
    // Pas de `umask` (réglage global du processus) : le socket est créé avec le masque courant,
    // puis reçoit tout de suite ses droits ; sans le bit d'écriture pour les autres, personne
    // d'autre ne peut s'y connecter entre-temps.
    let l = UnixListener::bind(path)
        .map_err(|e| format!("socket de contrôle {} : {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("droits du socket {} : {e}", path.display()))?;
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::sync::{Arc, Mutex};

    /// Faux moteur : garde un « état permanent » en mémoire et le range comme libtpms le ferait.
    #[derive(Default)]
    struct Fake {
        log: Arc<Mutex<Vec<String>>>,
        nv: Option<NvDir>,
        started: bool,
        shutdown_seen: bool,
    }

    impl Engine for Fake {
        fn start(&mut self) -> u32 {
            self.started = true;
            self.log.lock().unwrap().push("start".into());
            if let Some(nv) = &self.nv {
                if nv.load(NAME_PERMALL) == Err(TPM_RETRY) {
                    nv.store(NAME_PERMALL, b"neuf").unwrap();
                }
            }
            TPM_SUCCESS
        }
        fn terminate(&mut self) {
            self.started = false;
            self.log.lock().unwrap().push("terminate".into());
        }
        fn process(&mut self, cmd: &[u8]) -> Result<Vec<u8>, u32> {
            if cmd.len() >= 10 && be32(&cmd[6..10]) == TPM2_CC_SHUTDOWN {
                self.shutdown_seen = true;
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("shutdown {}", cmd[11]));
            }
            // Réponse : tag, taille, code 0, puis les octets reçus.
            let mut v = vec![0x80, 0x01];
            v.extend_from_slice(&((10 + cmd.len()) as u32).to_be_bytes());
            v.extend_from_slice(&0u32.to_be_bytes());
            v.extend_from_slice(cmd);
            Ok(v)
        }
        fn cancel(&mut self) -> u32 {
            TPM_SUCCESS
        }
        fn set_buffer_size(&mut self, wanted: u32) -> (u32, u32, u32) {
            (
                if wanted == 0 {
                    4096
                } else {
                    wanted.clamp(1024, 8192)
                },
                1024,
                8192,
            )
        }
        fn established(&mut self) -> Result<bool, u32> {
            Ok(true)
        }
        fn reset_established(&mut self) -> u32 {
            TPM_SUCCESS
        }
        fn set_locality(&mut self, loc: u8) {
            self.log.lock().unwrap().push(format!("loc {loc}"));
        }
        fn store_volatile(&mut self) -> u32 {
            self.nv
                .as_ref()
                .unwrap()
                .store(NAME_VOLATILE, b"vol")
                .err()
                .unwrap_or(0)
        }
        fn set_state(&mut self, kind: StateKind, data: &[u8]) -> u32 {
            self.log
                .lock()
                .unwrap()
                .push(format!("set_state {:?} {}", kind, data.len()));
            TPM_SUCCESS
        }
    }

    fn settings(dir: &std::path::Path, sock: &std::path::Path) -> Settings {
        let a: Vec<String> = [
            "--tpm2",
            "--tpmstate",
            &format!("dir={}", dir.display()),
            "--ctrl",
            &format!("type=unixio,path={}", sock.display()),
            "--terminate",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        match crate::options::parse(&a).unwrap() {
            crate::options::Action::Run(s) => *s,
            o => panic!("{o:?}"),
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        sock: PathBuf,
        state: PathBuf,
        log: Arc<Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
        stop: Arc<Stop>,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::Builder::new()
                .prefix("fvd")
                .tempdir_in("/tmp")
                .unwrap();
            let state = dir.path().join("tpm");
            std::fs::create_dir(&state).unwrap();
            let sock = dir.path().join("c.sock");
            let nv = NvDir::new(&state, None).unwrap();
            let log = Arc::new(Mutex::new(Vec::new()));
            let engine = Fake {
                log: log.clone(),
                nv: Some(nv.clone()),
                ..Default::default()
            };
            let listener = open_ctrl_socket(&sock, 0o770).unwrap();
            let stop = Arc::new(Stop::new().unwrap());
            let cfg = settings(&state, &sock);
            let st = stop.clone();
            let handle = std::thread::spawn(move || {
                let mut d = Daemon::new(engine, nv, cfg);
                d.run(&listener, &st);
            });
            Rig {
                _dir: dir,
                sock,
                state,
                log,
                handle: Some(handle),
                stop,
            }
        }

        fn client(&self) -> UnixStream {
            let c = UnixStream::connect(&self.sock).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            c
        }

        fn finish(mut self) -> Vec<String> {
            self.stop.trigger();
            self.handle.take().unwrap().join().unwrap();
            self.log.lock().unwrap().clone()
        }
    }

    fn cmd(c: &mut UnixStream, code: u32, body: &[u8], resp: usize) -> Vec<u8> {
        let mut req = code.to_be_bytes().to_vec();
        req.extend_from_slice(body);
        c.write_all(&req).unwrap();
        let mut r = vec![0u8; resp];
        c.read_exact(&mut r).unwrap();
        r
    }

    fn send_fd(c: &UnixStream, code: u32, fds: &[i32]) {
        // SAFETY: structures de sendmsg locales, comme dans fv-vmm.
        unsafe {
            let payload = code.to_be_bytes();
            let mut iov = libc::iovec {
                iov_base: payload.as_ptr() as *mut _,
                iov_len: 4,
            };
            let space = libc::CMSG_SPACE((4 * fds.len()) as u32) as usize;
            let mut ctl = vec![0u64; space.div_ceil(8)];
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            if !fds.is_empty() {
                msg.msg_control = ctl.as_mut_ptr().cast();
                msg.msg_controllen = space as _;
                let h = libc::CMSG_FIRSTHDR(&msg);
                (*h).cmsg_level = libc::SOL_SOCKET;
                (*h).cmsg_type = libc::SCM_RIGHTS;
                (*h).cmsg_len = libc::CMSG_LEN((4 * fds.len()) as u32) as _;
                for (i, fd) in fds.iter().enumerate() {
                    std::ptr::write_unaligned(libc::CMSG_DATA(h).cast::<i32>().add(i), *fd);
                }
            }
            assert!(libc::sendmsg(c.as_raw_fd(), &msg, 0) >= 0);
        }
    }

    fn rc(r: &[u8]) -> u32 {
        be32(r)
    }

    #[test]
    fn cycle_complet_avec_faux_moteur() {
        let rig = Rig::new();
        let mut c = rig.client();
        // Capacités.
        let caps = cmd(&mut c, CMD_GET_CAPABILITY, &[], 8);
        assert_eq!(be32(&caps[4..8]), SUPPORTED_CAPS);
        // Commande de données avant SET_DATAFD / INIT : il n'y a pas de canal de données.
        // SET_DATAFD sans descripteur : refus.
        assert_eq!(rc(&cmd(&mut c, CMD_SET_DATAFD, &[], 4)), TPM_BAD_PARAMETER);
        // Un fichier ordinaire n'est pas un socket.
        let f = std::fs::File::open("/dev/null").unwrap();
        send_fd(&c, CMD_SET_DATAFD, &[f.as_raw_fd()]);
        let mut r = [0u8; 4];
        c.read_exact(&mut r).unwrap();
        assert_eq!(rc(&r), TPM_BAD_PARAMETER);
        // Descripteurs en excès : le premier sert, les autres sont fermés.
        let (mine, theirs) = UnixStream::pair().unwrap();
        let (_x, y) = UnixStream::pair().unwrap();
        send_fd(&c, CMD_SET_DATAFD, &[theirs.as_raw_fd(), y.as_raw_fd()]);
        c.read_exact(&mut r).unwrap();
        assert_eq!(rc(&r), TPM_SUCCESS);
        drop(theirs);
        // Un second SET_DATAFD est refusé.
        let (_a, b) = UnixStream::pair().unwrap();
        send_fd(&c, CMD_SET_DATAFD, &[b.as_raw_fd()]);
        c.read_exact(&mut r).unwrap();
        assert_eq!(rc(&r), TPM_IOERROR);
        let mut mine = mine;
        mine.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();

        // Hors tension : réponse d'échec.
        let tpm = [0x80, 1, 0, 0, 0, 12, 0, 0, 1, 0x44, 0, 0];
        mine.write_all(&tpm).unwrap();
        let mut rsp = [0u8; 10];
        mine.read_exact(&mut rsp).unwrap();
        assert_eq!(be32(&rsp[6..10]), TPM_RC_FAILURE);
        // Commandes qui exigent un TPM en marche.
        for k in [
            CMD_GET_TPMESTABLISHED,
            CMD_STORE_VOLATILE,
            CMD_CANCEL_TPM_CMD,
            CMD_GET_STATEBLOB,
        ] {
            assert_eq!(rc(&cmd(&mut c, k, &[], 4)), TPM_BAD_ORDINAL, "{k}");
        }
        // Taille de tampon, INIT.
        let sb = cmd(&mut c, CMD_SET_BUFFERSIZE, &0xf80u32.to_be_bytes(), 16);
        assert_eq!(be32(&sb[4..8]), 0xf80);
        assert_eq!(rc(&cmd(&mut c, CMD_INIT, &0u32.to_be_bytes(), 4)), 0);
        assert!(rig.state.join("tpm2-00.permall").is_file());
        // Taille du tampon figée une fois en marche.
        assert_eq!(
            rc(&cmd(&mut c, CMD_SET_BUFFERSIZE, &512u32.to_be_bytes(), 4)),
            TPM_BAD_ORDINAL
        );
        // Une commande TPM traverse le canal de données.
        mine.write_all(&tpm).unwrap();
        let mut rsp = [0u8; 22];
        mine.read_exact(&mut rsp).unwrap();
        assert_eq!(&rsp[10..], &tpm);
        // Établissement, localité.
        let e = cmd(&mut c, CMD_GET_TPMESTABLISHED, &[], 8);
        assert_eq!((rc(&e), e[4]), (0, 1));
        assert_eq!(rc(&cmd(&mut c, CMD_SET_LOCALITY, &[3], 4)), 0);
        assert_eq!(
            rc(&cmd(&mut c, CMD_SET_LOCALITY, &[5], 4)),
            TPM_BAD_LOCALITY
        );
        // Instantané : blobs permanent et volatil.
        let mut g = vec![0u8; 0];
        for v in [1u32, BLOB_PERMANENT, 0] {
            g.extend_from_slice(&v.to_be_bytes());
        }
        c.write_all(&[&CMD_GET_STATEBLOB.to_be_bytes()[..], &g].concat())
            .unwrap();
        let mut hdr = [0u8; 16];
        c.read_exact(&mut hdr).unwrap();
        assert_eq!(be32(&hdr[0..4]), 0);
        let mut blob = vec![0u8; be32(&hdr[12..16]) as usize];
        c.read_exact(&mut blob).unwrap();
        assert_eq!(nvstore::decode_blob(&blob, false).unwrap(), b"neuf");
        let mut g = Vec::new();
        for v in [1u32, BLOB_VOLATILE, 0] {
            g.extend_from_slice(&v.to_be_bytes());
        }
        c.write_all(&[&CMD_GET_STATEBLOB.to_be_bytes()[..], &g].concat())
            .unwrap();
        c.read_exact(&mut hdr).unwrap();
        let mut vol = vec![0u8; be32(&hdr[12..16]) as usize];
        c.read_exact(&mut vol).unwrap();
        assert_eq!(nvstore::decode_blob(&vol, false).unwrap(), b"vol");
        assert!(!rig.state.join("tpm2-00.volatilestate").exists());
        // SET_STATEBLOB refusé en marche.
        let mut s = Vec::new();
        for v in [1u32, 1, blob.len() as u32] {
            s.extend_from_slice(&v.to_be_bytes());
        }
        s.extend_from_slice(&blob);
        assert_eq!(rc(&cmd(&mut c, CMD_SET_STATEBLOB, &s, 4)), TPM_BAD_ORDINAL);
        // STOP : Shutdown(STATE) automatique, puis SET_STATEBLOB accepté, type inconnu refusé.
        assert_eq!(rc(&cmd(&mut c, CMD_STOP, &[], 4)), 0);
        assert_eq!(rc(&cmd(&mut c, CMD_SET_STATEBLOB, &s, 4)), 0);
        let mut bad = s.clone();
        bad[7] = 9; // type 9
        assert_eq!(
            rc(&cmd(&mut c, CMD_SET_STATEBLOB, &bad, 4)),
            TPM_BAD_PARAMETER
        );
        // Blob chiffré (drapeau d'état) : clé introuvable.
        let mut enc = s.clone();
        enc[3] = 2;
        assert_eq!(
            rc(&cmd(&mut c, CMD_SET_STATEBLOB, &enc, 4)),
            TPM_KEYNOTFOUND
        );
        // Blob vide : état vidé.
        let mut vide = Vec::new();
        for v in [1u32, 1, 0] {
            vide.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(rc(&cmd(&mut c, CMD_SET_STATEBLOB, &vide, 4)), 0);
        // CMD_SHUTDOWN : arrêt du démon.
        assert_eq!(rc(&cmd(&mut c, CMD_SHUTDOWN, &[], 4)), 0);
        let log = rig.finish();
        assert!(log.contains(&"shutdown 1".to_string()), "{log:?}");
        assert!(log.contains(&"loc 3".to_string()));
        assert!(log.iter().any(|l| l == "set_state Permanent 4"), "{log:?}");
        assert!(log.iter().any(|l| l == "set_state Permanent 0"), "{log:?}");
    }

    #[test]
    fn arret_du_canal_de_donnees_termine_le_demon() {
        let rig = Rig::new();
        let mut c = rig.client();
        let (mine, theirs) = UnixStream::pair().unwrap();
        send_fd(&c, CMD_SET_DATAFD, &[theirs.as_raw_fd()]);
        let mut r = [0u8; 4];
        c.read_exact(&mut r).unwrap();
        assert_eq!(rc(&cmd(&mut c, CMD_INIT, &0u32.to_be_bytes(), 4)), 0);
        drop(theirs);
        drop(mine);
        // --terminate : le démon sort sans attendre un signal ; Shutdown automatique envoyé.
        let t0 = Instant::now();
        let h = rig.handle.as_ref().unwrap();
        while !h.is_finished() {
            assert!(t0.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        let log = rig.finish();
        assert!(log.contains(&"shutdown 1".to_string()), "{log:?}");
    }

    #[test]
    fn pas_de_second_shutdown_apres_un_shutdown_du_client() {
        let rig = Rig::new();
        let mut c = rig.client();
        let (mut mine, theirs) = UnixStream::pair().unwrap();
        send_fd(&c, CMD_SET_DATAFD, &[theirs.as_raw_fd()]);
        let mut r = [0u8; 4];
        c.read_exact(&mut r).unwrap();
        assert_eq!(rc(&cmd(&mut c, CMD_INIT, &0u32.to_be_bytes(), 4)), 0);
        mine.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let sd = crate::engine::shutdown_command(TPM2_SU_CLEAR);
        mine.write_all(&sd).unwrap();
        let mut rsp = vec![0u8; 10 + sd.len()];
        mine.read_exact(&mut rsp).unwrap();
        assert_eq!(rc(&cmd(&mut c, CMD_STOP, &[], 4)), 0);
        let log = rig.finish();
        assert_eq!(
            log.iter().filter(|l| l.starts_with("shutdown")).count(),
            1,
            "{log:?}"
        );
    }

    #[test]
    fn entrees_hostiles_bornees() {
        let rig = Rig::new();
        let mut c = rig.client();
        assert_eq!(rc(&cmd(&mut c, 0xdead_beef, &[], 4)), TPM_BAD_ORDINAL);
        assert_eq!(rc(&cmd(&mut c, CMD_INIT, &[], 4)), TPM_BAD_PARAMETER);
        assert_eq!(rc(&cmd(&mut c, CMD_STOP, &[1, 2, 3], 4)), TPM_BAD_PARAMETER);
        assert_eq!(
            rc(&cmd(&mut c, CMD_SET_LOCALITY, &[], 4)),
            TPM_BAD_PARAMETER
        );
        // Longueur de blob gigantesque : refus puis fermeture, sans lire ni allouer.
        let mut s = Vec::new();
        for v in [1u32, 1, u32::MAX] {
            s.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(rc(&cmd(&mut c, CMD_SET_STATEBLOB, &s, 4)), TPM_SIZE);
        let mut b = [0u8; 1];
        assert_eq!(c.read(&mut b).unwrap_or(0), 0);
        // Blob annoncé plus long que ce qui arrive puis client qui part : le démon survit.
        let mut c = rig.client();
        let mut s = Vec::new();
        for v in [1u32, 1, 100] {
            s.extend_from_slice(&v.to_be_bytes());
        }
        s.extend_from_slice(&[7; 10]);
        c.write_all(&[&CMD_SET_STATEBLOB.to_be_bytes()[..], &s].concat())
            .unwrap();
        drop(c);
        // Données superflues derrière les 12 octets d'en-tête avec longueur 0 : refus net.
        let mut c = rig.client();
        let mut s = Vec::new();
        for v in [1u32, 1, 0] {
            s.extend_from_slice(&v.to_be_bytes());
        }
        s.extend_from_slice(&[1, 2, 3]);
        assert_eq!(
            rc(&cmd(&mut c, CMD_SET_STATEBLOB, &s, 4)),
            TPM_BAD_PARAMETER
        );
        // Le démon ne sert qu'un client à la fois : celui-ci doit partir avant les suivants.
        drop(c);
        // Mélange d'octets pseudo-aléatoires : jamais de panique.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..300 {
            let mut junk = Vec::new();
            for _ in 0..(x % 48) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                junk.push((x >> 16) as u8);
            }
            let mut c = rig.client();
            let _ = c.write_all(&junk);
            let _ = c.set_read_timeout(Some(Duration::from_millis(20)));
            let mut sink = [0u8; 32];
            let _ = c.read(&mut sink);
        }
        let mut c = rig.client();
        assert_eq!(be32(&cmd(&mut c, CMD_GET_CAPABILITY, &[], 8)), 0);
        drop(rig.finish());
    }

    #[test]
    fn demarrage_sans_init_et_startup_automatique() {
        let dir = tempfile::tempdir().unwrap();
        let nv = NvDir::new(dir.path(), None).unwrap();
        let a: Vec<String> = format!(
            "--tpm2 --tpmstate dir={} --ctrl type=unixio,path=/x --flags not-need-init,startup-clear",
            dir.path().display()
        )
        .split_whitespace()
        .map(String::from)
        .collect();
        let crate::options::Action::Run(cfg) = crate::options::parse(&a).unwrap() else {
            panic!()
        };
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut d = Daemon::new(
            Fake {
                log: log.clone(),
                nv: Some(nv),
                ..Default::default()
            },
            NvDir::new(dir.path(), None).unwrap(),
            *cfg,
        );
        d.startup().unwrap();
        assert!(d.is_running());
        // Une commande passe directement ; le dernier ordinal est suivi pour le Shutdown final.
        let r = d.process_command(&crate::engine::startup_command(0));
        assert_eq!(r.len(), 22);
        d.finish();
        assert!(log.lock().unwrap().contains(&"shutdown 1".to_string()));
        assert!(!d.is_running());
    }
}
