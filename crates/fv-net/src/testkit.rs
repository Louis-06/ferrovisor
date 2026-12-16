//! Aides de test partagées (fv-net, fv-vmm) : segments TCP, extraction, attente d'événements.
//! Compilées toujours (petites) pour servir aux tests des autres crates.

use std::time::{Duration, Instant};

use crate::nat::FrameQueue;
use crate::pkt::*;

/// Segment TCP sans option, fenêtre 65535.
pub fn tcp_seg(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut s = vec![0u8; 20];
    s[0..2].copy_from_slice(&sport.to_be_bytes());
    s[2..4].copy_from_slice(&dport.to_be_bytes());
    s[4..8].copy_from_slice(&seq.to_be_bytes());
    s[8..12].copy_from_slice(&ack.to_be_bytes());
    s[12] = 5 << 4;
    s[13] = flags;
    s[14..16].copy_from_slice(&65535u16.to_be_bytes());
    s.extend_from_slice(data);
    s
}

/// `(seq, ack, flags, données)` d'une trame TCP.
pub fn tcp_of(f: &[u8]) -> (u32, u32, u8, Vec<u8>) {
    let ip = parse_ip(f).expect("trame IPv4");
    assert_eq!(ip.proto, PROTO_TCP);
    let t = ip.payload;
    let doff = usize::from(t[12] >> 4) * 4;
    (be32(t, 4), be32(t, 8), t[13], t[doff..].to_vec())
}

/// Vide la file de trames.
pub fn take(q: &FrameQueue) -> Vec<Vec<u8>> {
    q.lock().unwrap().drain(..).collect()
}

/// Appelle `step` (une itération de poll) jusqu'à ce que `until` soit vrai (5 s au plus).
pub fn pump(
    mut step: impl FnMut(),
    q: &FrameQueue,
    mut until: impl FnMut(&[Vec<u8>]) -> bool,
) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        step();
        all.extend(take(q));
        if until(&all) {
            return all;
        }
    }
    panic!("événement attendu absent ({} trames)", all.len());
}
