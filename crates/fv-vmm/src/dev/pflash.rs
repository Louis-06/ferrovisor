//! Mémoire flash NOR CFI (jeu de commandes Intel/Sharp, 32 bits = deux puces 16 bits en
//! parallèle), telle que la voit `VirtNorFlashDxe` d'EDK2 sur la carte « virt » de QEMU.
//!
//! En mode « lecture de tableau » la flash est mappée en lecture seule dans l'espace de l'invité
//! (les lectures ne sortent pas du processeur) ; toute écriture sort vers [`Pflash::write`], qui
//! exécute la commande. Dès que la puce quitte le mode tableau (état, identifiant, CFI), le
//! mappage est retiré pour que les lectures soient émulées, et rétabli au retour en mode tableau.
//! Les écritures et effacements sont répercutés dans le fichier de variables (`pwrite`).

use std::fs::File;
use std::os::unix::fs::FileExt;

use crate::bus::MmioDevice;
use crate::mem::HostRegion;
use crate::snap::{fnv1a, SnapReader, SnapResult, SnapWriter};

/// Taille d'un bloc d'effacement (celle que suppose EDK2 sur la carte virt).
pub const BLOCK_SIZE: usize = 256 * 1024;

const SR_READY: u32 = 0x80;
const SR_ERASE_ERR: u32 = 0x20;
const SR_PROGRAM_ERR: u32 = 0x10;
const SR_BLOCK_LOCKED: u32 = 0x02;

/// Mode de lecture courant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Array,
    Status,
    Id,
    Cfi,
}

/// Fonction appelée pour mapper (`true`) ou retirer (`false`) la flash côté invité.
pub type Mapper = Box<dyn FnMut(bool) + Send>;

pub struct Pflash {
    data: HostRegion,
    size: usize,
    file: Option<File>,
    mode: Mode,
    wcycle: u8,
    cmd: u8,
    counter: u32,
    status: u32,
    locks: Vec<u8>,
    mapper: Mapper,
}

impl Pflash {
    /// `data` contient l'image (`size` octets) ; les modifications sont écrites dans `file`.
    pub fn new(data: HostRegion, size: usize, file: Option<File>, mut mapper: Mapper) -> Self {
        mapper(true);
        Self {
            data,
            size,
            file,
            mode: Mode::Array,
            wcycle: 0,
            cmd: 0,
            counter: 0,
            status: SR_READY,
            locks: vec![0; size / BLOCK_SIZE],
            mapper,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Octets de l'image (tests, diagnostic).
    pub fn contents(&self) -> &[u8] {
        &self.data.as_slice()[..self.size]
    }

    fn set_mode(&mut self, m: Mode) {
        let was_array = self.mode == Mode::Array;
        self.mode = m;
        if was_array != (m == Mode::Array) {
            (self.mapper)(m == Mode::Array);
        }
    }

    fn reset_cycle(&mut self) {
        self.wcycle = 0;
        self.cmd = 0;
    }

    /// Mot de 32 bits (deux demi-mots identiques) répliquant une valeur 16 bits.
    fn dual(v: u32) -> u32 {
        (v & 0xffff) * 0x0001_0001
    }

    fn word_in_mode(&self, offset: u64) -> u32 {
        let word = (offset as usize / 4) & 0xff;
        match self.mode {
            Mode::Status => Self::dual(self.status),
            Mode::Id => match word {
                0 => Self::dual(0x89),
                1 => Self::dual(0x18),
                2 => {
                    let blk = offset as usize / BLOCK_SIZE;
                    Self::dual(u32::from(self.locks.get(blk).copied().unwrap_or(0)))
                }
                _ => 0,
            },
            Mode::Cfi => match word {
                0x10 => Self::dual(u32::from(b'Q')),
                0x11 => Self::dual(u32::from(b'R')),
                0x12 => Self::dual(u32::from(b'Y')),
                0x13 => Self::dual(0x0001),
                0x27 => Self::dual(26), // 2^26 = 64 Mio
                _ => 0,
            },
            Mode::Array => 0,
        }
    }

    fn store(&mut self, offset: usize, bytes: &[u8]) {
        if offset + bytes.len() > self.size {
            return;
        }
        self.data.write(offset, bytes);
        if let Some(f) = &self.file {
            if let Err(e) = f.write_all_at(bytes, offset as u64) {
                eprintln!("fv-vmm: écriture du fichier de variables : {e}");
                self.status |= SR_PROGRAM_ERR;
            }
        }
    }

    fn erase(&mut self, offset: usize) {
        let start = offset / BLOCK_SIZE * BLOCK_SIZE;
        if start + BLOCK_SIZE > self.size {
            self.status |= SR_ERASE_ERR;
            return;
        }
        if self.locks[start / BLOCK_SIZE] & 1 != 0 {
            self.status |= SR_ERASE_ERR | SR_BLOCK_LOCKED;
            return;
        }
        self.store(start, &vec![0xff; BLOCK_SIZE]);
    }

    fn program(&mut self, offset: usize, size: usize, value: u64) {
        if self.locks.get(offset / BLOCK_SIZE).copied().unwrap_or(0) & 1 != 0 {
            self.status |= SR_PROGRAM_ERR | SR_BLOCK_LOCKED;
            return;
        }
        let bytes = value.to_le_bytes();
        self.store(offset, &bytes[..size.min(8)]);
    }

    fn command_cycle(&mut self, value: u64) {
        let cmd = (value & 0xff) as u8;
        match cmd {
            0x00 | 0xb0 | 0xd0 => {}
            0x10 | 0x40 | 0x20 | 0x60 | 0xe8 | 0xc0 | 0x80 => {
                self.cmd = cmd;
                self.wcycle = 1;
                if cmd == 0xe8 {
                    // Tampon prêt : l'invité l'attend par lecture de l'état.
                    self.status |= SR_READY;
                    self.set_mode(Mode::Status);
                }
            }
            0x50 => {
                self.status = SR_READY;
                self.reset_cycle();
                self.set_mode(Mode::Array);
            }
            0x70 => {
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
            0x90 => {
                self.reset_cycle();
                self.set_mode(Mode::Id);
            }
            0x98 => {
                self.reset_cycle();
                self.set_mode(Mode::Cfi);
            }
            0xff | 0xf0 => {
                self.reset_cycle();
                self.set_mode(Mode::Array);
            }
            _ => {
                self.status |= SR_ERASE_ERR | SR_PROGRAM_ERR;
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
        }
    }

    fn data_cycle(&mut self, offset: usize, size: usize, value: u64) {
        match (self.cmd, self.wcycle) {
            (0x10 | 0x40, 1) => {
                self.program(offset, size, value);
                self.status |= SR_READY;
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
            (0x20, 1) => {
                if value & 0xff == 0xd0 {
                    self.erase(offset);
                } else {
                    self.status |= SR_ERASE_ERR | SR_PROGRAM_ERR;
                }
                self.status |= SR_READY;
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
            (0x60, 1) => {
                let blk = offset / BLOCK_SIZE;
                if let Some(l) = self.locks.get_mut(blk) {
                    match value & 0xff {
                        0x01 => *l |= 1,
                        0xd0 => {
                            if *l & 2 == 0 {
                                *l &= !1;
                            }
                        }
                        0x2f => *l |= 3,
                        _ => {}
                    }
                }
                self.status |= SR_READY;
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
            (0xe8, 1) => {
                self.counter = (value & 0xffff) as u32 + 1;
                self.wcycle = 2;
            }
            (0xe8, 2) => {
                self.program(offset, size, value);
                self.counter -= 1;
                if self.counter == 0 {
                    self.wcycle = 3;
                }
            }
            (0xe8, 3) => {
                self.status |= SR_READY;
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
            _ => {
                self.status |= SR_ERASE_ERR | SR_PROGRAM_ERR;
                self.reset_cycle();
                self.set_mode(Mode::Status);
            }
        }
    }
}

impl MmioDevice for Pflash {
    fn save_state(&self, w: &mut SnapWriter) -> SnapResult<()> {
        w.u8(match self.mode {
            Mode::Array => 0,
            Mode::Status => 1,
            Mode::Id => 2,
            Mode::Cfi => 3,
        });
        w.u8(self.wcycle);
        w.u8(self.cmd);
        w.u32(self.counter);
        w.u32(self.status);
        w.bytes(&self.locks);
        // Le contenu est dans `efi-vars.fd` (restauré par fv-core avec l'instantané) : on n'en
        // garde que l'empreinte pour refuser un fichier qui ne correspond pas à l'état.
        w.u64(fnv1a(self.contents()));
        Ok(())
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let mode = match r.u8()? {
            0 => Mode::Array,
            1 => Mode::Status,
            2 => Mode::Id,
            3 => Mode::Cfi,
            n => return crate::snap::err(format!("flash : mode {n} inconnu")),
        };
        self.wcycle = r.u8()?;
        self.cmd = r.u8()?;
        self.counter = r.u32()?;
        self.status = r.u32()?;
        let locks = r.bytes()?;
        if locks.len() != self.locks.len() {
            return crate::snap::err("flash : nombre de blocs différent");
        }
        self.locks.copy_from_slice(locks);
        let sum = r.u64()?;
        r.finish("flash")?;
        if sum != fnv1a(self.contents()) {
            return crate::snap::err(
                "les variables UEFI de la VM ne correspondent pas à l'instantané (efi-vars.fd \
                 modifié depuis la prise de l'instantané)",
            );
        }
        // Le mappage de lecture directe suit le mode (la flash démarre mappée en mode tableau).
        if mode != Mode::Array {
            self.mode = mode;
            (self.mapper)(false);
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, size: usize) -> u64 {
        if self.mode == Mode::Array {
            let mut b = [0u8; 8];
            if self.data.read(offset as usize, &mut b[..size.min(8)]) {
                return u64::from_le_bytes(b);
            }
            return 0;
        }
        let w = self.word_in_mode(offset);
        let v = u64::from(w) >> ((offset % 4) * 8);
        match size {
            1 => v & 0xff,
            2 => v & 0xffff,
            _ => u64::from(w),
        }
    }

    fn write(&mut self, offset: u64, size: usize, value: u64) {
        if self.wcycle == 0 {
            self.command_cycle(value);
        } else {
            self.data_cycle(offset as usize, size, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const SIZE: usize = 2 * BLOCK_SIZE;

    type Fixture = (
        Pflash,
        Arc<Mutex<Vec<bool>>>,
        tempfile::TempDir,
        std::path::PathBuf,
    );

    fn flash(init: &[u8]) -> Fixture {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("vars.fd");
        let mut img = vec![0xffu8; SIZE];
        img[..init.len()].copy_from_slice(init);
        std::fs::write(&p, &img).unwrap();
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&p)
            .unwrap();
        let region = HostRegion::from_file(&f, SIZE, true).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let c = calls.clone();
        let fl = Pflash::new(
            region,
            SIZE,
            Some(f),
            Box::new(move |m| c.lock().unwrap().push(m)),
        );
        (fl, calls, d, p)
    }

    fn cmd(f: &mut Pflash, off: u64, c: u32) {
        f.write(off, 4, u64::from((c << 16) | c));
    }

    #[test]
    fn lecture_tableau_mappee() {
        let (mut f, calls, _d, _p) = flash(b"abcd");
        assert_eq!(*calls.lock().unwrap(), vec![true]);
        assert_eq!(f.read(0, 4), u64::from(u32::from_le_bytes(*b"abcd")));
        assert_eq!(f.read(4, 1), 0xff);
    }

    #[test]
    fn etat_demappe_puis_remappe() {
        let (mut f, calls, _d, _p) = flash(b"");
        cmd(&mut f, 0, 0x70);
        assert_eq!(f.mode(), Mode::Status);
        assert_eq!(f.read(0, 4), 0x0080_0080);
        cmd(&mut f, 0, 0xff);
        assert_eq!(f.mode(), Mode::Array);
        assert_eq!(*calls.lock().unwrap(), vec![true, false, true]);
    }

    #[test]
    fn identifiant_et_verrous() {
        let (mut f, _, _d, _p) = flash(b"");
        cmd(&mut f, 8, 0x90);
        assert_eq!(f.read(0, 4), 0x0089_0089);
        assert_eq!(f.read(4, 4), 0x0018_0018);
        assert_eq!(f.read(8, 4), 0, "bloc déverrouillé");
        let blk1 = BLOCK_SIZE as u64;
        cmd(&mut f, blk1, 0x60);
        cmd(&mut f, blk1, 0x01);
        cmd(&mut f, blk1 + 8, 0x90);
        assert_eq!(f.read(blk1 + 8, 4) & 0xffff, 1);
        cmd(&mut f, blk1, 0x60);
        cmd(&mut f, blk1, 0xd0);
        cmd(&mut f, blk1 + 8, 0x90);
        assert_eq!(f.read(blk1 + 8, 4) & 0xffff, 0);
    }

    #[test]
    fn effacement_et_programmation_persistants() {
        let (mut f, _, _d, p) = flash(&[0u8; 16]);
        cmd(&mut f, 0, 0x20);
        cmd(&mut f, 0, 0xd0);
        assert_eq!(f.read(0, 4), 0x0080_0080, "prêt");
        cmd(&mut f, 0, 0xff);
        assert_eq!(f.read(0, 4), 0xffff_ffff);
        cmd(&mut f, 0x10, 0x40);
        f.write(0x10, 4, 0x1122_3344);
        cmd(&mut f, 0, 0xff);
        assert_eq!(f.read(0x10, 4), 0x1122_3344);
        let on_disk = std::fs::read(&p).unwrap();
        assert_eq!(&on_disk[0x10..0x14], &0x1122_3344u32.to_le_bytes());
        assert_eq!(
            &on_disk[0x14..0x18],
            &[0xff; 4],
            "bloc effacé sur le disque"
        );
    }

    #[test]
    fn programmation_par_tampon() {
        let (mut f, _, _d, p) = flash(b"");
        cmd(&mut f, 0x100, 0xe8);
        assert_eq!(f.read(0x100, 4) & 0x0080_0080, 0x0080_0080, "tampon prêt");
        cmd(&mut f, 0x100, 2); // 3 mots
        for i in 0..3u64 {
            f.write(0x100 + i * 4, 4, 0xa0 + i);
        }
        cmd(&mut f, 0x100, 0xd0);
        assert_eq!(f.mode(), Mode::Status);
        cmd(&mut f, 0, 0xff);
        assert_eq!(f.read(0x104, 4), 0xa1);
        let d = std::fs::read(&p).unwrap();
        assert_eq!(&d[0x108..0x10c], &0xa2u32.to_le_bytes());
        assert_eq!(&d[0x10c..0x110], &[0xff; 4]);
    }

    #[test]
    fn bloc_verrouille_refuse_effacement() {
        let (mut f, _, _d, _p) = flash(&[0u8; 4]);
        cmd(&mut f, 0, 0x60);
        cmd(&mut f, 0, 0x01);
        cmd(&mut f, 0, 0x20);
        cmd(&mut f, 0, 0xd0);
        let sr = (f.read(0, 4) & 0xffff) as u32;
        assert_eq!(sr & SR_BLOCK_LOCKED, SR_BLOCK_LOCKED);
        assert_eq!(sr & SR_ERASE_ERR, SR_ERASE_ERR);
        cmd(&mut f, 0, 0x50); // effacement de l'état
        cmd(&mut f, 0, 0x70);
        assert_eq!((f.read(0, 4) & 0xffff) as u32, SR_READY);
        cmd(&mut f, 0, 0xff);
        assert_eq!(f.read(0, 4), 0, "données intactes");
    }

    #[test]
    fn sequence_invalide_signale_erreur() {
        let (mut f, _, _d, _p) = flash(b"");
        cmd(&mut f, 0, 0x20);
        cmd(&mut f, 0, 0x12); // ni 0xd0 ni commande valide : erreur de séquence
        assert_eq!(f.read(0, 4) & 0x30, 0x30);
    }

    #[test]
    fn cfi_qry() {
        let (mut f, _, _d, _p) = flash(b"");
        cmd(&mut f, 0, 0x98);
        let q: Vec<u64> = (0x10..0x13).map(|w| f.read(w * 4, 4) & 0xffff).collect();
        assert_eq!(q, [u64::from(b'Q'), u64::from(b'R'), u64::from(b'Y')]);
    }

    #[test]
    fn etat_aller_retour_mode_et_verrous() {
        let (mut a, _c, _d, _p) = flash(b"abcd");
        cmd(&mut a, 0, 0x70); // lecture d'état : démappe
        a.locks[1] = 1;
        let mut w = SnapWriter::new();
        a.save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        // Nouveau périphérique sur le même fichier : restauré en mode état, démappé.
        let (mut b, calls, _d2, _p2) = flash(b"abcd");
        b.load_state(&mut SnapReader::new(&bytes)).unwrap();
        assert_eq!(b.mode(), Mode::Status);
        assert_eq!(*calls.lock().unwrap(), vec![true, false]);
        assert_eq!(b.locks[1], 1);
        // Contenu différent : refus net.
        let (mut c, _c3, _d3, _p3) = flash(b"zzzz");
        let e = c.load_state(&mut SnapReader::new(&bytes)).unwrap_err();
        assert!(e.0.contains("variables UEFI"), "{e}");
    }
}
