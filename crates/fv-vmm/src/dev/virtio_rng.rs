//! Générateur aléatoire virtio-rng (type 4, étape 16a), comme le `virtio-rng-pci` de QEMU : une
//! file `requestq` dont l'invité poste des tampons inscriptibles que l'hôte remplit d'octets
//! aléatoires. Les octets viennent du noyau de macOS (`getentropy`). Linux l'expose comme
//! `/dev/hwrng` et s'en sert pour alimenter son réservoir d'entropie dès le démarrage.

use std::sync::Arc;

use super::virtio::{Io, VirtioBackend, VirtioCore, VirtioPci};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;

/// Type de périphérique virtio pour l'entropie.
pub const DEVICE_TYPE_RNG: u16 = 4;

/// Octets servis par tampon au plus (le noyau en demande 64 à 4096).
const MAX_PER_BUFFER: usize = 64 * 1024;

/// Source d'octets aléatoires.
pub type EntropySource = Box<dyn FnMut(&mut [u8]) + Send>;

pub struct VirtioRng {
    source: EntropySource,
}

/// Remplit `buf` depuis le générateur du système (`getentropy`, 256 octets au plus par appel).
fn system_entropy(buf: &mut [u8]) {
    for chunk in buf.chunks_mut(256) {
        // SAFETY: `chunk` est un tampon valide de 256 octets au plus.
        let r = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
        assert_eq!(r, 0, "getentropy");
    }
}

impl VirtioBackend for VirtioRng {
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> usize {
        1
    }
    fn config_read(&self, _off: u64, _size: usize) -> u64 {
        0
    }
    fn notify(&mut self, io: &mut Io, q: usize) {
        if q != 0 {
            return;
        }
        while let Some(chain) = io.pop(0) {
            let n = chain.writable_len().min(MAX_PER_BUFFER);
            let mut data = vec![0u8; n];
            (self.source)(&mut data);
            let written = io.write_chain(&chain, &data);
            io.complete(0, &chain, written as u32);
        }
    }
}

/// Construit un périphérique PCI virtio-rng alimenté par le système.
pub fn new_rng(mem: Arc<GuestMemory>, irq: Arc<dyn IrqLine>, msi: Arc<dyn MsiSink>) -> VirtioPci {
    new_rng_with(mem, irq, msi, Box::new(system_entropy))
}

/// Comme [`new_rng`], avec une source donnée (tests).
pub fn new_rng_with(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    source: EntropySource,
) -> VirtioPci {
    let (pci, _core) = VirtioPci::new(
        DEVICE_TYPE_RNG,
        0x00_ff00,
        VirtioCore::new(mem, irq, Box::new(VirtioRng { source })).with_msix(msi),
    );
    pci
}

#[cfg(test)]
mod tests {
    use super::super::virtio::testutil::*;
    use super::*;

    #[test]
    fn remplit_les_tampons_de_l_invite() {
        let mut rig = Rig::new(Box::new(VirtioRng {
            source: Box::new(|b| b.iter_mut().enumerate().for_each(|(i, x)| *x = i as u8 + 1)),
        }));
        let d = q_data(0);
        rig.post(0, &[(d, 16, true)], 0);
        rig.post(0, &[(d + 64, 8, true)], 1);
        rig.kick(0);
        let used = rig.take_used(0);
        assert_eq!(used, vec![(0, 16), (1, 8)]);
        let mut b = [0u8; 16];
        assert!(rig.mem.read(d, &mut b));
        assert_eq!(b[0], 1);
        assert_eq!(b[15], 16);
    }

    #[test]
    fn source_systeme_non_constante() {
        let (mut a, mut b) = ([0u8; 600], [0u8; 600]);
        system_entropy(&mut a);
        system_entropy(&mut b);
        assert_ne!(a, b);
        assert!(a.iter().any(|x| *x != 0));
    }
}
