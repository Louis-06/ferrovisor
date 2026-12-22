//! Transport commun aux assistants : une ligne JSON (4 096 octets au plus) par message, avec au plus
//! un descripteur de fichier joint (`SCM_RIGHTS`) sur un socket Unix.

use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

/// Taille maximale d'un message (ligne JSON comprise).
pub const MAX_LINE: usize = 4096;

/// Nombre maximal de descripteurs par ligne (au-delà : message refusé, descripteurs fermés).
const MAX_FDS: usize = 4;

fn wait_readable(fd: RawFd, deadline: Instant) -> io::Result<()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "délai dépassé"));
        }
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = left.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: `p` est valide pour un seul pollfd.
        let r = unsafe { libc::poll(&mut p, 1, ms) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if r > 0 {
            return Ok(());
        }
    }
}

/// Envoie `line` (terminée par `\n`) avec, éventuellement, un descripteur joint.
pub fn send_line(sock: RawFd, line: &str, fd: Option<RawFd>) -> io::Result<()> {
    let mut data = line.as_bytes().to_vec();
    if !data.ends_with(b"\n") {
        data.push(b'\n');
    }
    if data.len() > MAX_LINE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "message trop long",
        ));
    }
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: structures C initialisées à zéro puis remplies ; les tampons vivent pendant sendmsg.
    unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let space = libc::CMSG_SPACE(mem::size_of::<RawFd>() as u32) as usize;
        let mut ctl = vec![0u8; space];
        if let Some(fd) = fd {
            msg.msg_control = ctl.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(mem::size_of::<RawFd>() as u32) as _;
            std::ptr::copy_nonoverlapping(
                (&fd as *const RawFd).cast::<u8>(),
                libc::CMSG_DATA(c),
                mem::size_of::<RawFd>(),
            );
        }
        let first = libc::sendmsg(sock, &msg, 0);
        if first < 0 {
            return Err(io::Error::last_os_error());
        }
        // Un message de moins de 4 Kio part d'un bloc sur un socket Unix ; par prudence, le reste
        // éventuel est envoyé sans descripteur.
        let mut sent = first as usize;
        while sent < data.len() {
            let n = libc::send(sock, data[sent..].as_ptr().cast(), data.len() - sent, 0);
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            sent += n as usize;
        }
    }
    Ok(())
}

/// Lit une ligne (sans le `\n`) et les descripteurs joints, avant `timeout`. Au plus
/// [`MAX_LINE`] octets : au-delà, erreur (et aucun descripteur conservé).
pub fn recv_line(sock: RawFd, timeout: Duration) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    let deadline = Instant::now() + timeout;
    let mut line: Vec<u8> = Vec::new();
    let mut fds: Vec<OwnedFd> = Vec::new();
    let mut buf = [0u8; MAX_LINE + 1];
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * mem::size_of::<RawFd>()) as u32) } as usize;
    loop {
        wait_readable(sock, deadline)?;
        let mut ctl = vec![0u8; space];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        // SAFETY: tampons valides pendant recvmsg ; les descripteurs reçus sont aussitôt
        // enveloppés dans des OwnedFd (fermés au drop), même en cas d'erreur ultérieure.
        let n = unsafe {
            let mut msg: libc::msghdr = mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = ctl.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let n = libc::recvmsg(sock, &mut msg, 0);
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            // Un message tronqué garde sa longueur d'origine dans `cmsg_len` : on ne lit jamais
            // au-delà des octets de contrôle réellement reçus.
            let end = ctl.as_ptr() as usize + (msg.msg_controllen as usize).min(space);
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let p = libc::CMSG_DATA(c).cast::<RawFd>();
                    let data_len = ((*c).cmsg_len as usize)
                        .saturating_sub(libc::CMSG_LEN(0) as usize)
                        .min(end.saturating_sub(p as usize));
                    let count = data_len / mem::size_of::<RawFd>();
                    for i in 0..count {
                        let mut fd: RawFd = -1;
                        std::ptr::copy_nonoverlapping(
                            p.add(i).cast::<u8>(),
                            (&mut fd as *mut RawFd).cast::<u8>(),
                            mem::size_of::<RawFd>(),
                        );
                        if fd >= 0 {
                            fds.push(OwnedFd::from_raw_fd(fd));
                        }
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
            // Aussi en plusieurs envois : un client ne remplit pas la table des descripteurs.
            if msg.msg_flags & libc::MSG_CTRUNC != 0 || fds.len() > MAX_FDS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "trop de descripteurs joints",
                ));
            }
            n as usize
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connexion fermée",
            ));
        }
        line.extend_from_slice(&buf[..n]);
        if let Some(pos) = line.iter().position(|&b| b == b'\n') {
            line.truncate(pos);
            if line.len() > MAX_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ligne trop longue",
                ));
            }
            return Ok((line, fds));
        }
        if line.len() > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ligne trop longue",
            ));
        }
    }
}

/// UID effectif et GID du pair d'un socket Unix connecté (`getpeereid`).
pub fn peer_ids(sock: RawFd) -> io::Result<(u32, u32)> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: pointeurs vers des variables locales.
    if unsafe { libc::getpeereid(sock, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((uid, gid))
}

/// PID du pair (`LOCAL_PEERPID`, macOS).
pub fn peer_pid(sock: RawFd) -> io::Result<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SOL_LOCAL = 0, LOCAL_PEERPID = 2 (sys/un.h) ; non exposés par la crate libc.
    // SAFETY: pointeurs vers des variables locales de bonne taille.
    let r =
        unsafe { libc::getsockopt(sock, 0, 2, (&mut pid as *mut libc::pid_t).cast(), &mut len) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Nom du fichier exécutable d'un processus (`proc_pidpath`), sans le dossier.
pub fn exe_name_of(pid: i32) -> Option<String> {
    let mut buf = [0u8; 4096];
    extern "C" {
        fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, size: u32) -> libc::c_int;
    }
    // SAFETY: tampon de 4096 octets, taille passée correctement.
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    let path = std::str::from_utf8(&buf[..n as usize]).ok()?;
    path.rsplit('/').next().map(str::to_string)
}

/// Chemin complet de l'exécutable d'un processus (journal).
pub fn exe_path_of(pid: i32) -> Option<String> {
    let mut buf = [0u8; 4096];
    extern "C" {
        fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, size: u32) -> libc::c_int;
    }
    // SAFETY: voir `exe_name_of`.
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    std::str::from_utf8(&buf[..n as usize])
        .ok()
        .map(str::to_string)
}

/// Raccourci : descripteur brut d'un flux.
pub fn raw<T: AsRawFd>(t: &T) -> RawFd {
    t.as_raw_fd()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    #[test]
    fn ligne_et_descripteur() {
        let (a, b) = UnixStream::pair().unwrap();
        let (mut x, y) = UnixStream::pair().unwrap();
        send_line(a.as_raw_fd(), r#"{"op":"hello"}"#, Some(y.as_raw_fd())).unwrap();
        drop(y);
        let (line, fds) = recv_line(b.as_raw_fd(), Duration::from_secs(2)).unwrap();
        assert_eq!(line, br#"{"op":"hello"}"#);
        assert_eq!(fds.len(), 1);
        // le descripteur reçu est bien l'autre bout de la paire
        let mut got = std::os::unix::net::UnixStream::from(fds.into_iter().next().unwrap());
        got.write_all(b"ok").unwrap();
        let mut s = [0u8; 2];
        x.read_exact(&mut s).unwrap();
        assert_eq!(&s, b"ok");
    }

    /// Envoie `data` avec `fds` joints d'un seul coup (ce que `send_line` ne permet pas).
    fn send_fds(sock: RawFd, data: &[u8], fds: &[RawFd]) {
        // SAFETY: tampons locaux de la taille calculée par CMSG_SPACE, valides pendant sendmsg.
        unsafe {
            let bytes = mem::size_of_val(fds) as u32;
            let mut ctl = vec![0u64; (libc::CMSG_SPACE(bytes) as usize).div_ceil(8)];
            let mut iov = libc::iovec {
                iov_base: data.as_ptr() as *mut _,
                iov_len: data.len(),
            };
            let mut msg: libc::msghdr = mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = ctl.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(bytes) as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(bytes) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(c),
                bytes as usize,
            );
            assert_eq!(libc::sendmsg(sock, &msg, 0), data.len() as isize);
        }
    }

    #[test]
    fn trop_de_descripteurs_refuse() {
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = f.as_raw_fd();
        // En un seul message : le tampon de contrôle est tronqué par le noyau.
        for n in [MAX_FDS + 1, 40] {
            let (a, b) = UnixStream::pair().unwrap();
            send_fds(a.as_raw_fd(), b"{}\n", &vec![fd; n]);
            assert!(recv_line(b.as_raw_fd(), Duration::from_secs(1)).is_err());
        }
        // En plusieurs messages d'un octet.
        let (a, b) = UnixStream::pair().unwrap();
        for _ in 0..=MAX_FDS {
            send_fds(a.as_raw_fd(), b"x", &[fd]);
        }
        assert!(recv_line(b.as_raw_fd(), Duration::from_secs(1)).is_err());
        // À la limite : accepté.
        let (a, b) = UnixStream::pair().unwrap();
        send_fds(a.as_raw_fd(), b"{}\n", &[fd; MAX_FDS]);
        let (_, fds) = recv_line(b.as_raw_fd(), Duration::from_secs(1)).unwrap();
        assert_eq!(fds.len(), MAX_FDS);
    }

    #[test]
    fn trop_long_et_delai() {
        let (a, b) = UnixStream::pair().unwrap();
        (&a).write_all(&vec![b'x'; MAX_LINE + 10]).unwrap();
        assert!(recv_line(b.as_raw_fd(), Duration::from_secs(1)).is_err());
        let (_a2, b2) = UnixStream::pair().unwrap();
        let e = recv_line(b2.as_raw_fd(), Duration::from_millis(100)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn identite_du_pair() {
        let (a, _b) = UnixStream::pair().unwrap();
        let (uid, _) = peer_ids(a.as_raw_fd()).unwrap();
        assert_eq!(uid, unsafe { libc::geteuid() });
        let pid = peer_pid(a.as_raw_fd()).unwrap();
        assert_eq!(pid as u32, std::process::id());
        assert!(exe_name_of(pid).is_some());
    }
}
