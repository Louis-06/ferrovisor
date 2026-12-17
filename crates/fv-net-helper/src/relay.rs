//! Relais de trames entre une interface privilégiée et un socket `SOCK_DGRAM` (une trame par
//! datagramme), jusqu'à ce que le client ferme son bout, qu'on demande l'arrêt, ou que
//! l'interface échoue. Aucune interprétation des trames : le démon ne les lit pas, il les passe.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use fv_net_proto::MAX_FRAME;

use crate::link::Link;

#[derive(Debug, Default)]
pub struct Counters {
    /// Trames de l'interface vers fv-netd.
    pub to_guest: AtomicU64,
    /// Trames de fv-netd vers l'interface.
    pub from_guest: AtomicU64,
    /// Trames perdues (tampon plein, trop grandes, refusées).
    pub dropped: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// Arrêt demandé (`Close`, arrêt du démon).
    Stopped,
    /// Le client a fermé son bout du socket.
    PeerClosed,
    /// L'interface a échoué.
    LinkError(String),
}

/// Lecture bornée par tour : laisse la main au contrôle d'arrêt même sous débit soutenu.
const BURST: usize = 256;
const IDLE_MS: i32 = 100;

fn full(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock || e.raw_os_error() == Some(libc::ENOBUFS)
}

fn closed(e: &std::io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(
            libc::ECONNRESET
                | libc::ENOTCONN
                | libc::EPIPE
                | libc::EDESTADDRREQ
                | libc::ECONNREFUSED
                | libc::EBADF
        )
    )
}

/// Relaie jusqu'à la fin. `sock` est mis en mode non bloquant.
pub fn run(link: &mut dyn Link, sock: &UnixDatagram, stop: &AtomicBool, c: &Counters) -> End {
    if let Err(e) = sock.set_nonblocking(true) {
        return End::LinkError(format!("socket : {e}"));
    }
    let mut buf = vec![0u8; MAX_FRAME];
    let mut busy = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            return End::Stopped;
        }
        let mut fds = [
            libc::pollfd {
                fd: link.wake_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: tableau de deux pollfd valides.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, if busy { 0 } else { IDLE_MS }) };
        link.drain_wake();
        busy = false;

        // Interface -> fv-netd.
        for i in 0..BURST {
            match link.read_frame(&mut buf) {
                Ok(Some(n)) => {
                    match sock.send(&buf[..n]) {
                        Ok(_) => {
                            c.to_guest.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if full(&e) => {
                            c.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if closed(&e) => return End::PeerClosed,
                        Err(_) => {
                            c.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if i + 1 == BURST {
                        busy = true;
                    }
                }
                Ok(None) => break,
                Err(e) => return End::LinkError(format!("lecture : {e}")),
            }
        }

        // fv-netd -> interface.
        let max = link.max_packet();
        for i in 0..BURST {
            match sock.recv(&mut buf) {
                Ok(n) => {
                    // Une trame vide, ou plus grande que ce que l'interface accepte, est perdue :
                    // jamais transmise (vmnet renverrait « paquet trop grand »).
                    if n == 0 || n > max {
                        c.dropped.fetch_add(1, Ordering::Relaxed);
                    } else {
                        match link.write_frame(&buf[..n]) {
                            Ok(true) => {
                                c.from_guest.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(false) => {
                                c.dropped.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => return End::LinkError(format!("écriture : {e}")),
                        }
                    }
                    if i + 1 == BURST {
                        busy = true;
                    }
                }
                Err(e) if full(&e) => break,
                Err(e) if closed(&e) => return End::PeerClosed,
                Err(e) => return End::LinkError(format!("socket : {e}")),
            }
        }
    }
}

/// Durée maximale d'attente de l'arrêt d'un relais (boucle `IDLE_MS` + fermeture de vmnet).
pub const STOP_WAIT: Duration = Duration::from_secs(8);
