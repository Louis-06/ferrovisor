//! Émulation des accès MMIO que le matériel ne décode pas (`ESR_EL2.ISV = 0`).
//!
//! Hypervisor.framework ne fournit le registre, la taille et le sens de l'accès que pour une
//! instruction mémoire simple (un seul registre, sans écriture de la base). Windows PE (build
//! 26300) accède aux registres du TPM CRB avec une paire `stp`/`ldp` : l'abandon arrive sans
//! décodage et le VMM s'arrêtait. Ce module relit l'instruction fautive (traduction de l'adresse
//! virtuelle du `pc` par les tables de pages de l'invité, 4 Kio), la décode et émule les accès.
//!
//! Instructions prises en charge (registres entiers) : `LDP`/`STP`/`LDPSW` (décalage, pré- et
//! post-indexé) et `LDR`/`STR`/`LDRS*` d'un seul registre avec écriture de la base (pré- et
//! post-indexé).
//!
//! Registres SIMD et virgule flottante (le matériel ne décode JAMAIS ces accès : `ISV = 0`) :
//! `LDR`/`STR`/`LDUR`/`STUR` d'un registre B, H, S, D ou Q (décalage immédiat non signé ou non
//! mis à l'échelle, pré- et post-indexé, registre décalé) et `LDP`/`STP`/`LDNP`/`STNP` de deux
//! registres S, D ou Q (décalage, pré- et post-indexé). Tout le reste (instructions exclusives ou
//! atomiques, structures `LD1`..., base = SP) n'est pas pris en charge : l'appelant décide.

/// Un accès élémentaire d'une instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elem {
    /// Registre `Xt` (31 = registre zéro).
    pub reg: u32,
    /// Décalage par rapport à l'adresse du premier élément.
    pub offset: i64,
    /// Largeur en octets.
    pub size: usize,
    pub write: bool,
    /// Extension de signe du chargement (vers 64 bits si `is_64`, sinon vers 32 bits).
    pub sign_extend: bool,
    pub is_64: bool,
    /// Registre SIMD/FP `Vt` (octets bas, jusqu'à 16) au lieu d'un registre entier.
    pub simd: bool,
}

/// Extension d'un registre d'index (`LDR Q0, [Xn, Xm, ...]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexExt {
    Uxtw,
    Sxtw,
    /// `LSL` ou `SXTX` : 64 bits.
    Full,
}

/// Registre d'index : numéro `Xm` (31 = zéro), extension et décalage à gauche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Index {
    pub reg: u32,
    pub ext: IndexExt,
    pub shift: u32,
}

/// Instruction décodée.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// Registre de base `Xn` (jamais 31 : voir `decode`).
    pub base: u32,
    /// Adresse du premier élément, relative à la base avant l'instruction.
    pub first: i64,
    /// Nouvelle valeur de base relative à l'ancienne, si écriture de la base.
    pub writeback: Option<i64>,
    /// Registre d'index ajouté à la base (forme « registre décalé »).
    pub index: Option<Index>,
    pub elems: Vec<Elem>,
}

fn sext(v: u32, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((u64::from(v) << shift) as i64) >> shift
}

/// Décode un mot d'instruction ; `None` si l'instruction n'est pas prise en charge.
pub fn decode(insn: u32) -> Option<Decoded> {
    let rt = insn & 0x1f;
    let rn = (insn >> 5) & 0x1f;
    if rn == 31 {
        return None; // base = SP : le pointeur de pile dépend du niveau d'exception
    }
    // Paire de registres : x x 1 0 1 V 0 type(2) L imm7 Rt2 Rn Rt
    if (insn >> 27) & 7 == 0b101 && (insn >> 25) & 1 == 0 {
        let opc = insn >> 30;
        let kind = (insn >> 23) & 3;
        let load = (insn >> 22) & 1 == 1;
        if (insn >> 26) & 1 == 1 {
            // Paire SIMD/FP : S, D ou Q ; LDNP/STNP (kind 0) se comporte comme un décalage.
            let size = match opc {
                0 => 4,
                1 => 8,
                2 => 16,
                _ => return None,
            };
            let rt2 = (insn >> 10) & 0x1f;
            let imm = sext((insn >> 15) & 0x7f, 7) * size as i64;
            let elem = |reg, offset| Elem {
                reg,
                offset,
                size,
                write: !load,
                sign_extend: false,
                is_64: true,
                simd: true,
            };
            let (first, writeback) = match kind {
                1 => (0, Some(imm)),
                0 | 2 => (imm, None),
                _ => (imm, Some(imm)),
            };
            return Some(Decoded {
                base: rn,
                first,
                writeback,
                index: None,
                elems: vec![elem(rt, 0), elem(rt2, size as i64)],
            });
        }
        if kind == 0 {
            return None; // LDNP/STNP (non temporel) : hors périmètre
        }
        let (size, sign, is_64) = match (opc, load) {
            (0, _) => (4, false, false),
            (2, _) => (8, false, true),
            (1, true) => (4, true, true), // LDPSW
            _ => return None,
        };
        let rt2 = (insn >> 10) & 0x1f;
        let imm = sext((insn >> 15) & 0x7f, 7) * size as i64;
        let elem = |reg, offset| Elem {
            reg,
            offset,
            size,
            write: !load,
            sign_extend: sign,
            is_64,
            simd: false,
        };
        let (first, writeback) = match kind {
            1 => (0, Some(imm)),   // post-indexé
            2 => (imm, None),      // décalage
            _ => (imm, Some(imm)), // pré-indexé
        };
        return Some(Decoded {
            base: rn,
            first,
            writeback,
            index: None,
            elems: vec![elem(rt, 0), elem(rt2, size as i64)],
        });
    }
    // Un registre SIMD/FP : size 1 1 1 1 0 0 type opc ... (V = 1)
    if (insn >> 27) & 7 == 0b111 && (insn >> 26) & 1 == 1 {
        return decode_simd_single(insn, rn, rt);
    }
    // Un registre, immédiat 9 bits avec écriture : size 1 1 1 0 0 0 opc 0 imm9 idx Rn Rt
    if (insn >> 27) & 7 == 0b111
        && (insn >> 26) & 1 == 0
        && (insn >> 24) & 3 == 0
        && (insn >> 21) & 1 == 0
    {
        let idx = (insn >> 10) & 3;
        if idx != 1 && idx != 3 {
            return None; // non indexé (ISV = 1 de toute façon) ou non privilégié
        }
        let sz = insn >> 30;
        let opc = (insn >> 22) & 3;
        let imm = sext((insn >> 12) & 0x1ff, 9);
        let size = 1usize << sz;
        let (write, sign, is_64) = match opc {
            0 => (true, false, sz == 3),
            1 => (false, false, sz == 3),
            2 if sz < 3 => (false, true, true),
            3 if sz < 2 => (false, true, false),
            _ => return None,
        };
        let (first, writeback) = if idx == 1 { (0, imm) } else { (imm, imm) };
        return Some(Decoded {
            base: rn,
            first,
            writeback: Some(writeback),
            index: None,
            elems: vec![Elem {
                reg: rt,
                offset: 0,
                size,
                write,
                sign_extend: sign,
                is_64,
                simd: false,
            }],
        });
    }
    None
}

/// `LDR`/`STR`/`LDUR`/`STUR` d'un registre SIMD/FP (B, H, S, D, Q).
fn decode_simd_single(insn: u32, rn: u32, rt: u32) -> Option<Decoded> {
    let sz = (insn >> 30) & 3;
    let opc = (insn >> 22) & 3;
    let lg = match (opc >> 1, sz) {
        (0, s) => s,
        (1, 0) => 4, // registre Q
        _ => return None,
    };
    let size = 1usize << lg;
    let load = opc & 1 == 1;
    let (first, writeback, index) = match (insn >> 24) & 3 {
        1 => (i64::from((insn >> 10) & 0xfff) << lg, None, None),
        0 if (insn >> 21) & 1 == 0 => {
            let imm = sext((insn >> 12) & 0x1ff, 9);
            match (insn >> 10) & 3 {
                0 => (imm, None, None),      // LDUR/STUR
                1 => (0, Some(imm), None),   // post-indexé
                3 => (imm, Some(imm), None), // pré-indexé
                _ => return None,
            }
        }
        0 if (insn >> 10) & 3 == 2 => {
            let ext = match (insn >> 13) & 7 {
                0b010 => IndexExt::Uxtw,
                0b110 => IndexExt::Sxtw,
                0b011 | 0b111 => IndexExt::Full,
                _ => return None,
            };
            let shift = if (insn >> 12) & 1 == 1 { lg } else { 0 };
            (
                0,
                None,
                Some(Index {
                    reg: (insn >> 16) & 0x1f,
                    ext,
                    shift,
                }),
            )
        }
        _ => return None,
    };
    Some(Decoded {
        base: rn,
        first,
        writeback,
        index,
        elems: vec![Elem {
            reg: rt,
            offset: 0,
            size,
            write: !load,
            sign_extend: false,
            is_64: true,
            simd: true,
        }],
    })
}

/// Accès aux registres et à la mémoire de la machine pour [`emulate`].
pub trait Env {
    fn x(&self, reg: u32) -> u64;
    fn set_x(&mut self, reg: u32, v: u64);
    /// Registre SIMD/FP `Vreg` (16 octets, petit-boutiste).
    fn v(&self, reg: u32) -> [u8; 16];
    fn set_v(&mut self, reg: u32, v: [u8; 16]);
    /// Lecture MMIO (ou RAM) à l'adresse physique `ipa`.
    fn read(&mut self, ipa: u64, size: usize) -> u64;
    fn write(&mut self, ipa: u64, size: usize, v: u64);
}

/// Exécute l'instruction décodée. `fault_va` est l'adresse virtuelle fautive (`FAR_EL2`) et
/// `fault_ipa` son adresse physique : les autres éléments sont à la même distance.
pub fn emulate(env: &mut dyn Env, d: &Decoded, fault_va: u64, fault_ipa: u64) {
    let base = env.x(d.base);
    let mut first = base.wrapping_add(d.first as u64);
    if let Some(ix) = d.index {
        let xm = if ix.reg == 31 { 0 } else { env.x(ix.reg) };
        let v = match ix.ext {
            IndexExt::Uxtw => u64::from(xm as u32),
            IndexExt::Sxtw => i64::from(xm as u32 as i32) as u64,
            IndexExt::Full => xm,
        };
        first = first.wrapping_add(v << ix.shift);
    }
    // Quel élément a fauté ? L'adresse fautive est celle d'un des éléments ; on prend
    // l'élément dont l'adresse virtuelle coïncide, sinon le premier.
    let anchor = d
        .elems
        .iter()
        .find(|e| first.wrapping_add(e.offset as u64) == fault_va)
        .map_or(0, |e| e.offset);
    // Les valeurs écrites sont lues avant tout chargement (`stp x0, x1, [x0]`).
    let values: Vec<[u8; 16]> = d
        .elems
        .iter()
        .map(|e| {
            if e.simd {
                env.v(e.reg)
            } else {
                let x = if e.reg == 31 { 0 } else { env.x(e.reg) };
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&x.to_le_bytes());
                b
            }
        })
        .collect();
    for (e, v) in d.elems.iter().zip(values) {
        let ipa = fault_ipa.wrapping_add((e.offset - anchor) as u64);
        if e.write {
            // Par morceaux d'au plus 8 octets (un registre Q fait deux écritures).
            let mut done = 0;
            while done < e.size {
                let n = (e.size - done).min(8);
                let mut w = [0u8; 8];
                w[..n].copy_from_slice(&v[done..done + n]);
                env.write(ipa.wrapping_add(done as u64), n, u64::from_le_bytes(w));
                done += n;
            }
        } else if e.simd {
            let mut out = [0u8; 16];
            let mut done = 0;
            while done < e.size {
                let n = (e.size - done).min(8);
                let raw = env.read(ipa.wrapping_add(done as u64), n);
                out[done..done + n].copy_from_slice(&raw.to_le_bytes()[..n]);
                done += n;
            }
            env.set_v(e.reg, out);
        } else {
            let raw = env.read(ipa, e.size);
            let bits = e.size * 8;
            let mut r = if bits < 64 {
                raw & ((1u64 << bits) - 1)
            } else {
                raw
            };
            if e.sign_extend && bits < 64 && r & (1 << (bits - 1)) != 0 {
                r |= !0u64 << bits;
            }
            if !e.is_64 {
                r &= 0xffff_ffff;
            }
            if e.reg != 31 {
                env.set_x(e.reg, r);
            }
        }
    }
    if let Some(wb) = d.writeback {
        env.set_x(d.base, base.wrapping_add(wb as u64));
    }
}

/// Paramètres de traduction (registres EL1 de l'invité).
#[derive(Debug, Clone, Copy)]
pub struct Stage1 {
    pub sctlr: u64,
    pub tcr: u64,
    pub ttbr0: u64,
    pub ttbr1: u64,
}

/// Traduction d'une adresse virtuelle de l'invité par ses tables de pages (granule de 4 Kio,
/// jusqu'à 4 niveaux). `read64` lit une entrée à une adresse physique. Sans MMU : identité.
pub fn translate(s: &Stage1, va: u64, read64: &dyn Fn(u64) -> Option<u64>) -> Option<u64> {
    if s.sctlr & 1 == 0 {
        return Some(va);
    }
    let high = (va >> 55) & 1 == 1;
    let (tsz, tg, ttbr) = if high {
        ((s.tcr >> 16) & 0x3f, (s.tcr >> 30) & 3, s.ttbr1)
    } else {
        (s.tcr & 0x3f, (s.tcr >> 14) & 3, s.ttbr0)
    };
    // Granule de 4 Kio : TG0 = 0b00, TG1 = 0b10.
    if (high && tg != 2) || (!high && tg != 0) {
        return None;
    }
    let va_bits = 64u64.checked_sub(tsz)?;
    if !(25..=48).contains(&va_bits) {
        return None;
    }
    // Niveau de départ : 4 niveaux pour 48 bits, un de moins par tranche de 9 bits.
    let mut level = 3 - (va_bits - 12 - 1) / 9;
    let mut table = ttbr & 0x0000_ffff_ffff_fff8;
    loop {
        let shift = (12 + 9 * (3 - level)) as u32;
        // Au niveau de départ la table peut avoir moins de 512 entrées (bits hauts = signe).
        let width = (va_bits - u64::from(shift)).min(9);
        let index = (va >> shift) & ((1u64 << width) - 1);
        let entry = read64(table + index * 8)?;
        if entry & 1 == 0 {
            return None;
        }
        let out = entry & 0x0000_ffff_ffff_f000;
        if level == 3 {
            return (entry & 2 != 0).then_some(out | (va & 0xfff));
        }
        if entry & 2 == 0 {
            // Bloc (niveaux 1 et 2).
            if level == 0 {
                return None;
            }
            let mask = (1u64 << shift) - 1;
            return Some((out & !mask) | (va & mask));
        }
        table = out;
        level += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        x: [u64; 32],
        v: [[u8; 16]; 32],
        mem: HashMap<u64, u64>,
        log: Vec<String>,
    }
    impl Env for Fake {
        fn x(&self, reg: u32) -> u64 {
            self.x[reg as usize]
        }
        fn set_x(&mut self, reg: u32, v: u64) {
            self.x[reg as usize] = v;
        }
        fn v(&self, reg: u32) -> [u8; 16] {
            self.v[reg as usize]
        }
        fn set_v(&mut self, reg: u32, v: [u8; 16]) {
            self.v[reg as usize] = v;
        }
        fn read(&mut self, ipa: u64, size: usize) -> u64 {
            self.log.push(format!("R {ipa:#x} {size}"));
            self.mem.get(&ipa).copied().unwrap_or(0)
        }
        fn write(&mut self, ipa: u64, size: usize, v: u64) {
            self.log.push(format!("W {ipa:#x} {size} {v:#x}"));
            self.mem.insert(ipa, v);
        }
    }

    // Encodages produits par llvm-mingw (clang -target aarch64) :
    //   stp w1, w2, [x0, #0x58]  = 0x290b0801   stp x1, x2, [x0, #0x58]  = 0xa9056001
    //   ldp w1, w2, [x0, #0x58]  = 0x294b0801   ldp x3, x4, [x0], #16    = 0xa8c10003+...
    // Les valeurs sont recalculées ici par des constructeurs plutôt que copiées.
    fn pair(opc: u32, kind: u32, load: bool, imm7: i32, rt2: u32, rn: u32, rt: u32) -> u32 {
        (opc << 30)
            | (0b101 << 27)
            | (kind << 23)
            | (u32::from(load) << 22)
            | (((imm7 as u32) & 0x7f) << 15)
            | (rt2 << 10)
            | (rn << 5)
            | rt
    }

    #[test]
    fn stp_32_bits_avec_decalage() {
        // stp w1, w2, [x0, #0x58]
        let i = pair(0, 2, false, 0x58 / 4, 2, 0, 1);
        assert_eq!(i, 0x290b_0801);
        let d = decode(i).unwrap();
        assert_eq!(d.first, 0x58);
        assert_eq!(d.writeback, None);
        let mut f = Fake::default();
        f.x[0] = 0xffff_fa09_873d_7000;
        f.x[1] = 0x1111_2222_3333_4444;
        f.x[2] = 0x55;
        // Le premier élément est à 0x...7058 : abandon sur lui.
        emulate(&mut f, &d, 0xffff_fa09_873d_7058, 0x0904_0058);
        assert_eq!(f.log, ["W 0x9040058 4 0x33334444", "W 0x904005c 4 0x55"]);
    }

    #[test]
    fn stp_abandon_sur_le_second_element() {
        let d = decode(pair(0, 2, false, 0x58 / 4, 2, 0, 1)).unwrap();
        let mut f = Fake::default();
        f.x[0] = 0x1000;
        // FAR = adresse du second (0x105c) : IPA du premier = 0x904_0058 si le second est à 5c.
        emulate(&mut f, &d, 0x105c, 0x0904_005c);
        assert_eq!(f.log, ["W 0x9040058 4 0x0", "W 0x904005c 4 0x0"]);
    }

    #[test]
    fn ldp_64_bits_post_indexe_ecrit_la_base() {
        // ldp x3, x4, [x5], #16
        let d = decode(pair(2, 1, true, 2, 4, 5, 3)).unwrap();
        assert_eq!(d.first, 0);
        assert_eq!(d.writeback, Some(16));
        let mut f = Fake::default();
        f.x[5] = 0x2000;
        f.mem.insert(0x9040060, 0xaaaa);
        f.mem.insert(0x9040068, 0xbbbb);
        emulate(&mut f, &d, 0x2000, 0x0904_0060);
        assert_eq!((f.x[3], f.x[4], f.x[5]), (0xaaaa, 0xbbbb, 0x2010));
    }

    #[test]
    fn ldpsw_etend_le_signe() {
        // ldpsw x1, x2, [x0]
        let d = decode(pair(1, 2, true, 0, 2, 0, 1)).unwrap();
        let mut f = Fake::default();
        f.mem.insert(0x100, 0xffff_fff0);
        f.mem.insert(0x104, 0x10);
        emulate(&mut f, &d, 0, 0x100);
        assert_eq!((f.x[1], f.x[2]), (0xffff_ffff_ffff_fff0, 0x10));
    }

    #[test]
    fn stp_prend_les_valeurs_avant_la_base() {
        // stp x0, x1, [x0, #-16]!  (la base est aussi la source)
        let d = decode(pair(2, 3, false, -2, 1, 0, 0)).unwrap();
        assert_eq!(d.first, -16);
        let mut f = Fake::default();
        f.x[0] = 0x1000;
        f.x[1] = 7;
        emulate(&mut f, &d, 0x1000 - 16, 0x500);
        assert_eq!(f.log, ["W 0x500 8 0x1000", "W 0x508 8 0x7"]);
        assert_eq!(f.x[0], 0x1000 - 16);
    }

    #[test]
    fn registre_unique_avec_ecriture_de_la_base() {
        // str w3, [x4, #8]!  : size=2 opc=0 imm9=8 idx=3
        let i = (2 << 30) | (0b111 << 27) | (8 << 12) | (3 << 10) | (4 << 5) | 3;
        let d = decode(i).unwrap();
        assert_eq!((d.first, d.writeback), (8, Some(8)));
        assert!(d.elems[0].write && d.elems[0].size == 4);
        // ldrsb x1, [x2], #-1 : size=0 opc=2 idx=1
        let i = (0b111 << 27) | (2 << 22) | (0x1ff << 12) | (1 << 10) | (2 << 5) | 1;
        let d = decode(i).unwrap();
        assert_eq!((d.first, d.writeback), (0, Some(-1)));
        assert!(d.elems[0].sign_extend && d.elems[0].is_64);
    }

    #[test]
    fn hors_perimetre() {
        // base = SP
        assert!(decode(pair(2, 2, false, 0, 2, 31, 1)).is_none());
        // SIMD : paire de registres de 16 octets valide, opc = 3 invalide
        assert!(decode(pair(2, 2, false, 0, 2, 0, 1) | (1 << 26)).is_some());
        assert!(decode(pair(3, 2, false, 0, 2, 0, 1) | (1 << 26)).is_none());
        // LD1 (structure) : hors périmètre
        assert!(decode(0x4c40_7000).is_none());
        // LDNP
        assert!(decode(pair(2, 0, true, 0, 2, 0, 1)).is_none());
        // ldr x0, [x1] (hors écriture de la base : ISV = 1, pas notre cas)
        assert!(decode(0xf940_0020).is_none());
    }

    #[test]
    fn stp_simd_32_bits_vu_dans_windows() {
        // Instruction du plantage observé (phase 14) : stp s16, s17, [x8]
        let d = decode(0x2d00_4510).unwrap();
        assert_eq!((d.base, d.first, d.writeback, d.index), (8, 0, None, None));
        assert_eq!(d.elems.len(), 2);
        assert!(d.elems.iter().all(|e| e.simd && e.write && e.size == 4));
        assert_eq!((d.elems[0].reg, d.elems[1].reg), (16, 17));
        let mut f = Fake::default();
        f.x[8] = 0x0153_f779_d100;
        f.v[16][..4].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        f.v[17][..4].copy_from_slice(&0x5566_7788u32.to_le_bytes());
        emulate(&mut f, &d, 0x0153_f779_d100, 0xbf_8227_1100);
        assert_eq!(
            f.log,
            ["W 0xbf82271100 4 0x11223344", "W 0xbf82271104 4 0x55667788"]
        );
    }

    #[test]
    fn simd_q_pre_et_post_indexe_et_paire() {
        // ldp q0, q1, [x2, #32]!  : opc=2 kind=3 imm7=2
        let d = decode(pair(2, 3, true, 2, 1, 2, 0) | (1 << 26)).unwrap();
        assert_eq!((d.first, d.writeback), (32, Some(32)));
        assert_eq!((d.elems[0].size, d.elems[1].offset), (16, 16));
        let mut f = Fake::default();
        f.x[2] = 0x1000;
        f.mem.insert(0x500, 0x0807_0605_0403_0201);
        f.mem.insert(0x508, 0x100f_0e0d_0c0b_0a09);
        f.mem.insert(0x510, 0xaa);
        emulate(&mut f, &d, 0x1020, 0x500);
        assert_eq!(f.v[0][0], 1);
        assert_eq!(f.v[0][15], 0x10);
        assert_eq!(f.v[1][0], 0xaa);
        assert_eq!(f.x[2], 0x1020);
        // str q3, [x4], #-16 : size=0 opc=2 idx=1
        let i = (0b111 << 27) | (1 << 26) | (2 << 22) | (0x1f0 << 12) | (1 << 10) | (4 << 5) | 3;
        let d = decode(i).unwrap();
        assert_eq!((d.first, d.writeback), (0, Some(-16)));
        let mut f = Fake::default();
        f.x[4] = 0x2000;
        f.v[3] = [7; 16];
        emulate(&mut f, &d, 0x2000, 0x700);
        assert_eq!(f.log.len(), 2);
        assert_eq!(f.x[4], 0x1ff0);
    }

    #[test]
    fn simd_registre_unique_decalage_et_registre_decale() {
        // ldr d1, [x0, #16] : size=3 opc=1 imm12=2 (échelle 8)
        let i = (3 << 30) | (0b111 << 27) | (1 << 26) | (1 << 24) | (1 << 22) | (2 << 10);
        let d = decode(i | 1).unwrap();
        assert_eq!((d.first, d.elems[0].size, d.elems[0].write), (16, 8, false));
        // ldur b5, [x1, #-3]
        let i = (0b111 << 27) | (1 << 26) | (1 << 22) | (0x1fd << 12) | (1 << 5) | 5;
        let d = decode(i).unwrap();
        assert_eq!((d.first, d.writeback, d.elems[0].size), (-3, None, 1));
        // str q0, [x1, x2, lsl #4] : size=0 opc=2 option=011 S=1
        let i = (0b111 << 27)
            | (1 << 26)
            | (2 << 22)
            | (1 << 21)
            | (2 << 16)
            | (3 << 13)
            | (1 << 12)
            | (2 << 10)
            | (1 << 5);
        let d = decode(i).unwrap();
        let ix = d.index.unwrap();
        assert_eq!((ix.reg, ix.shift, ix.ext), (2, 4, IndexExt::Full));
        let mut f = Fake::default();
        f.x[1] = 0x1000;
        f.x[2] = 3;
        emulate(&mut f, &d, 0x1030, 0x900);
        assert_eq!(f.log, ["W 0x900 8 0x0", "W 0x908 8 0x0"]);
        // size=1 opc=2 (H avec opc 2) : invalide
        assert!(decode(i | (1 << 30)).is_none());
    }

    #[test]
    fn traduction_4_kio_et_blocs() {
        // Trois niveaux (T0SZ = 25 -> 39 bits : départ niveau 1), page de 4 Kio.
        let mut m: HashMap<u64, u64> = HashMap::new();
        // L1 @0x1000 -> L2 @0x2000 -> L3 @0x3000 -> page 0x8_0000
        m.insert(0x1000, 0x2000 | 3);
        m.insert(0x2000, 0x3000 | 3);
        m.insert(0x3000 + 5 * 8, 0x8_0000 | 3);
        let s = Stage1 {
            sctlr: 1,
            tcr: 25,
            ttbr0: 0x1000,
            ttbr1: 0,
        };
        let r = |a: u64| m.get(&a).copied();
        assert_eq!(translate(&s, 0x5123, &r), Some(0x8_0123));
        assert_eq!(translate(&s, 0x6123, &r), None);
        // Sans MMU : identité.
        let off = Stage1 { sctlr: 0, ..s };
        assert_eq!(translate(&off, 0x1234, &r), Some(0x1234));
        // Bloc de 2 Mio au niveau 2.
        let mut m2: HashMap<u64, u64> = HashMap::new();
        m2.insert(0x1000, 0x2000 | 3);
        m2.insert(0x2000, 0x4000_0000 | 1);
        let r2 = |a: u64| m2.get(&a).copied();
        assert_eq!(translate(&s, 0x1_2345, &r2), Some(0x4001_2345));
    }

    #[test]
    fn traduction_47_bits_table_de_depart_reduite() {
        // T1SZ = 17 (Windows) : niveau 0 à 256 entrées, le bit 47 de l'adresse est du signe.
        let va: u64 = 0xffff_f800_4341_7520;
        let mut m: HashMap<u64, u64> = HashMap::new();
        let i0 = (va >> 39) & 0xff;
        assert_eq!(i0, 0xf0);
        m.insert(0x800 + i0 * 8, 0x2000 | 3);
        m.insert(0x2000 + ((va >> 30) & 0x1ff) * 8, 0x3000 | 3);
        m.insert(0x3000 + ((va >> 21) & 0x1ff) * 8, 0x4000 | 3);
        m.insert(0x4000 + ((va >> 12) & 0x1ff) * 8, 0x7_7000 | 3);
        let s = Stage1 {
            sctlr: 1,
            tcr: (2 << 30) | (17 << 16),
            ttbr0: 0,
            // Bits d'ASID en haut : ignorés.
            ttbr1: 0x0040_0000_0000_0800,
        };
        let r = |a: u64| m.get(&a).copied();
        assert_eq!(translate(&s, va, &r), Some(0x7_7520));
    }

    #[test]
    fn traduction_moitie_haute_ttbr1() {
        // 48 bits, quatre niveaux, TG1 = 4 Kio (0b10), T1SZ = 16.
        let mut m: HashMap<u64, u64> = HashMap::new();
        let va: u64 = 0xffff_f800_4341_7520;
        let idx = |shift: u32| (va >> shift) & 0x1ff;
        m.insert(0x1000 + idx(39) * 8, 0x2000 | 3);
        m.insert(0x2000 + idx(30) * 8, 0x3000 | 3);
        m.insert(0x3000 + idx(21) * 8, 0x4000 | 3);
        m.insert(0x4000 + idx(12) * 8, 0x9_9000 | 3);
        let s = Stage1 {
            sctlr: 1,
            tcr: (2 << 30) | (16 << 16),
            ttbr0: 0,
            ttbr1: 0x1000,
        };
        let r = |a: u64| m.get(&a).copied();
        assert_eq!(translate(&s, va, &r), Some(0x9_9520));
    }
}
