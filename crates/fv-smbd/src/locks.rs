//! Modes de partage et verrous d'octets entre ouvertures d'un même fichier (dev, ino).
//!
//! La table est celle des ouvertures du processus (une connexion SMB par processus) : fermer un
//! descripteur ou la session libère donc ses verrous. Un verrou demandé sans
//! `FAIL_IMMEDIATELY` n'est pas mis en attente (le serveur n'a pas de réponse différée) : il
//! échoue tout de suite, comme s'il l'avait été. Les accès du Mac lui-même ne sont pas concernés.

/// Plage verrouillée par une ouverture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lock {
    pub start: u64,
    pub len: u64,
    pub exclusive: bool,
}

impl Lock {
    /// Les deux plages se recouvrent-elles ? (en 128 bits : la fin peut valoir 2^64).
    pub fn overlaps(&self, start: u64, len: u64) -> bool {
        let end = |s: u64, l: u64| u128::from(s) + u128::from(l);
        u128::from(self.start) < end(start, len) && u128::from(start) < end(self.start, self.len)
    }
}

const READ: u32 = 0x1 | 0x20 | 0x8000_0000 | 0x2000_0000 | 0x1000_0000;
const WRITE: u32 = 0x2 | 0x4 | 0x4000_0000 | 0x1000_0000;
const DELETE: u32 = 0x1_0000 | 0x1000_0000;

/// Deux ouvertures (droits, mode de partage) sont-elles incompatibles ? Les ouvertures sans accès
/// aux données ni suppression (attributs seuls, synchronisation) ne comptent pas, comme sous NTFS.
/// `MAXIMUM_ALLOWED` seul est traité de même : Windows réduit alors les droits au lieu d'échouer.
pub(crate) fn share_conflict(a: (u32, u32), b: (u32, u32)) -> bool {
    let touches = |x: u32| x & (READ | WRITE | DELETE) != 0;
    let denied = |access: u32, share: u32| {
        (access & READ != 0 && share & 1 == 0)
            || (access & WRITE != 0 && share & 2 == 0)
            || (access & DELETE != 0 && share & 4 == 0)
    };
    touches(a.0) && touches(b.0) && (denied(a.0, b.1) || denied(b.0, a.1))
}
