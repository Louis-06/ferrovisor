//! Émission TCP vers l'invité, commune au NAT ([`crate::nat`]) et aux redirections de ports
//! ([`crate::portfwd`]) : fenêtre de congestion, retransmission rapide (RFC 5681 / NewReno) et
//! délai de retransmission. Les appelants ne font que composer et émettre les segments.

use std::collections::VecDeque;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

use crate::nat::{F_FIN, F_RST, F_SYN};
use crate::pkt::seq_diff;

/// Octets non acquittés au plus vers l'invité : au-delà d'un flux de ce volume en vol, une rafale
/// perdue coûte trop cher à rattraper (la fenêtre de l'invité peut atteindre 16 Mio).
pub(crate) const SND_CAP: u32 = 1024 * 1024;
/// Segments renvoyés d'un coup au délai de retransmission.
const RECOVERY_SEGS: usize = 8;
const RTO: Duration = Duration::from_millis(300);

/// Flux établi sans trafic : 2 h 4 min au moins (RFC 5382), sinon les sessions calmes (SSH,
/// bases de données) sont perdues.
pub(crate) const IDLE_ESTABLISHED: Duration = Duration::from_secs(2 * 3600 + 4 * 60);
/// Flux à moitié fermé, ou le plus ancien inactif quand un plafond est atteint.
pub(crate) const IDLE_HALF: Duration = Duration::from_secs(600);

/// Sondes de maintien côté hôte : sans elles un pair disparu garderait le flux deux heures.
pub(crate) fn set_keepalive(fd: RawFd) {
    let one: libc::c_int = 1;
    // SAFETY: option entière sur un descripteur valide ; un échec (socket non TCP) est sans effet.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_KEEPALIVE,
            (&one as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as u32,
        );
    }
}

/// Octets à renvoyer à partir du numéro `start`, à découper en segments d'au plus `mss`.
pub(crate) struct Resend {
    pub start: u32,
    pub data: Vec<u8>,
}

/// État d'émission d'un flux vers l'invité.
pub(crate) struct SendState {
    pub snd_una: u32,
    pub snd_nxt: u32,
    /// Octets envoyés à l'invité et pas encore acquittés (à partir de `snd_una`).
    pub unacked: VecDeque<u8>,
    pub guest_wnd: u32,
    /// Échelle de fenêtre annoncée par l'invité (0 sans option).
    pub snd_shift: u8,
    pub mss: usize,
    pub last_tx: Instant,
    pub fin_sent: bool,
    pub fin_acked: bool,
    /// ACK en double consécutifs (retransmission rapide, RFC 5681).
    pub dup_acks: u32,
    /// Segments retransmis (statistiques et diagnostic).
    pub retx: u64,
    /// Récupération de perte : jusqu'à ce numéro de séquence (inclus), chaque ACK partiel renvoie
    /// la suite sans attendre le délai (NewReno).
    pub recover: Option<u32>,
    /// Prochain numéro de séquence à renvoyer pendant la récupération.
    pub rexmit_nxt: u32,
    /// Délais de retransmission consécutifs sans progrès (le délai double, au plus 8 fois).
    pub backoff: u32,
    /// Fenêtre de congestion et seuil de démarrage lent (étape 21a) : la fenêtre annoncée par
    /// Windows dépasse ce que sa pile absorbe vraiment (elle annonce 16 Mio puis ne peut plus
    /// rien accepter) ; sans limite apprise des pertes, chaque rafale était perdue et seul le
    /// délai de retransmission débloquait le flux.
    pub cwnd: u32,
    pub ssthresh: u32,
}

impl SendState {
    pub fn new(snd_una: u32, snd_nxt: u32, mss: usize, now: Instant) -> Self {
        Self {
            snd_una,
            snd_nxt,
            unacked: VecDeque::new(),
            guest_wnd: 0,
            snd_shift: 0,
            mss,
            last_tx: now,
            fin_sent: false,
            fin_acked: false,
            dup_acks: 0,
            retx: 0,
            recover: None,
            rexmit_nxt: 0,
            backoff: 0,
            cwnd: initial_cwnd(mss),
            ssthresh: SND_CAP,
        }
    }

    pub fn in_flight(&self) -> u32 {
        seq_diff(self.snd_nxt, self.snd_una).max(0) as u32
    }

    /// Octets au plus en vol vers l'invité : fenêtre de l'invité, plafond et fenêtre de congestion.
    pub fn send_limit(&self) -> u32 {
        self.guest_wnd.min(SND_CAP).min(self.cwnd)
    }

    /// Taille du prochain segment neuf (0 : rien à émettre).
    pub fn room(&self) -> usize {
        (self.send_limit() as usize)
            .saturating_sub(self.in_flight() as usize)
            .min(self.mss)
    }

    /// Enregistre des octets neufs émis ; renvoie leur numéro de séquence.
    pub fn record_sent(&mut self, data: &[u8]) -> u32 {
        let seq = self.snd_nxt;
        self.snd_nxt = self.snd_nxt.wrapping_add(data.len() as u32);
        self.unacked.extend(data);
        self.last_tx = Instant::now();
        seq
    }

    /// Perte constatée : le seuil passe à la moitié de ce qui est en vol (au moins 2 segments).
    fn on_loss(&mut self, timeout: bool) {
        let flight = self.in_flight();
        let mss = self.mss as u32;
        self.ssthresh = (flight / 2).max(2 * mss);
        self.cwnd = if timeout { 2 * mss } else { self.ssthresh };
    }

    /// Octets acquittés hors récupération : démarrage lent puis croissance linéaire.
    fn on_ack_progress(&mut self, acked: u32) {
        let mss = self.mss as u32;
        if self.cwnd < self.ssthresh {
            self.cwnd = self.cwnd.saturating_add(acked.min(mss));
        } else {
            self.cwnd = self
                .cwnd
                .saturating_add((mss * mss / self.cwnd.max(1)).max(1));
        }
        self.cwnd = self.cwnd.min(SND_CAP);
    }

    /// ACK de l'invité (`wnd` : fenêtre brute, non décalée). Renvoie ce qu'il faut retransmettre.
    pub fn on_ack(&mut self, ack: u32, wnd: u32, payload_empty: bool, flags: u8) -> Option<Resend> {
        // Octets acquittés (le SYN a déjà été compté dans snd_una).
        let acked = seq_diff(ack, self.snd_una);
        let outstanding = seq_diff(self.snd_nxt, self.snd_una);
        let mut resend = None;
        if acked > 0 && acked <= outstanding {
            let mut n = acked as usize;
            if self.fin_sent && ack == self.snd_nxt {
                self.fin_acked = true;
                n -= 1;
            }
            let n = n.min(self.unacked.len());
            self.unacked.drain(..n);
            self.snd_una = ack;
            self.last_tx = Instant::now();
            self.dup_acks = 0;
            self.backoff = 0;
            if self.recover.is_none() {
                self.on_ack_progress(acked as u32);
            }
            match self.recover {
                Some(r) if seq_diff(r, ack) > 0 && !self.unacked.is_empty() => {
                    // ACK partiel en récupération : la perte continue. On renvoie la suite au
                    // rythme des ACK (autant d'octets que d'acquittés, au moins 2 segments), jamais
                    // plus que ce qui était en vol au moment du délai : pas d'effet boule de neige.
                    if seq_diff(ack, self.rexmit_nxt) > 0 {
                        self.rexmit_nxt = ack;
                    }
                    let seg = self.mss;
                    let budget = (acked as usize).max(2 * seg);
                    let until = seq_diff(r, self.rexmit_nxt).max(0) as usize;
                    let off = seq_diff(self.rexmit_nxt, ack).max(0) as usize;
                    let n = budget
                        .min(until)
                        .min(self.unacked.len().saturating_sub(off));
                    if n > 0 {
                        let data: Vec<u8> =
                            self.unacked.iter().skip(off).take(n).copied().collect();
                        let start = self.rexmit_nxt;
                        self.rexmit_nxt = self.rexmit_nxt.wrapping_add(n as u32);
                        self.retx += data.chunks(seg).count() as u64;
                        resend = Some(Resend { start, data });
                    }
                }
                Some(r) if seq_diff(r, ack) <= 0 => self.recover = None,
                _ => {}
            }
        } else if acked == 0
            && payload_empty
            && flags & (F_SYN | F_FIN | F_RST) == 0
            && !self.unacked.is_empty()
        {
            // ACK en double : un segment manque côté invité. Dès le troisième, on retransmet les
            // premiers segments non acquittés sans attendre le délai (RFC 5681 §3.2).
            // Ne comptent pas (RFC 5681 §2) : un ACK qui change la fenêtre (mise à jour de
            // fenêtre), ni ceux reçus pendant une récupération déjà en cours (NewReno) : les
            // doublons renvoyés font répondre l'invité par d'autres ACK en double.
            let window_same = wnd << self.snd_shift == self.guest_wnd;
            if window_same && self.recover.is_none() {
                self.dup_acks += 1;
            }
            if window_same && self.recover.is_none() && self.dup_acks == 3 {
                let seg = self.mss;
                let n = self.unacked.len().min(seg * 4);
                let data: Vec<u8> = self.unacked.iter().take(n).copied().collect();
                let start = self.snd_una;
                self.last_tx = Instant::now();
                self.on_loss(false);
                self.recover = Some(self.snd_nxt);
                self.rexmit_nxt = self.snd_una.wrapping_add(n as u32);
                self.retx += data.chunks(seg).count() as u64;
                resend = Some(Resend { start, data });
            }
        }
        self.guest_wnd = wnd << self.snd_shift;
        resend
    }

    /// Le délai de retransmission (doublé à chaque échec, au plus 8 fois) est écoulé.
    pub fn rto_due(&self, now: Instant) -> bool {
        now.duration_since(self.last_tx) >= RTO * (1 << self.backoff.min(3))
    }

    /// Prochaine échéance de retransmission, s'il y a quelque chose à retransmettre.
    pub fn rto_deadline(&self) -> Option<Instant> {
        (!self.unacked.is_empty() || (self.fin_sent && !self.fin_acked))
            .then(|| self.last_tx + RTO * (1 << self.backoff.min(3)))
    }

    /// Délai écoulé sans progrès : on renvoie une petite fenêtre (jusqu'à 8 segments) plutôt qu'un
    /// seul, sinon chaque perte d'une rafale coûte un délai. `None` : rien en attente.
    pub fn on_timeout(&mut self, now: Instant) -> Option<Resend> {
        if self.unacked.is_empty() {
            return None;
        }
        let seg = self.mss;
        let n = self.unacked.len().min(seg * RECOVERY_SEGS);
        self.on_loss(true);
        self.recover = Some(self.snd_nxt);
        self.backoff += 1;
        self.rexmit_nxt = self.snd_una.wrapping_add(n as u32);
        let data: Vec<u8> = self.unacked.iter().take(n).copied().collect();
        self.last_tx = now;
        self.retx += data.chunks(seg).count() as u64;
        Some(Resend {
            start: self.snd_una,
            data,
        })
    }
}

/// Fenêtre initiale généreuse : le lien virtuel n'a ni délai ni file.
pub(crate) fn initial_cwnd(mss: usize) -> u32 {
    (10 * mss as u32).max(32 * 1024)
}
