//! Décodage du registre de syndrome d'exception (`ESR_EL2`) fourni par Hypervisor.framework.

pub const EC_WFX: u64 = 0x01;
pub const EC_HVC64: u64 = 0x16;
pub const EC_SMC64: u64 = 0x17;
pub const EC_SYSREG: u64 = 0x18;
pub const EC_IABT_LOWER: u64 = 0x20;
pub const EC_DABT_LOWER: u64 = 0x24;

/// Classe d'exception (bits 31:26).
pub fn exception_class(syndrome: u64) -> u64 {
    (syndrome >> 26) & 0x3f
}

/// Le défaut est-il une faute de traduction du stage 2 (DFSC 0b0001xx : page non mappée, niveaux
/// 0 à 3) ? Seul cas où un accès peut être rejoué après avoir (re)mappé la page.
pub fn is_translation_fault(syndrome: u64) -> bool {
    (syndrome & 0x3c) == 0x04
}

/// Accès mémoire décodé par le matériel (ISV = 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataAbort {
    /// Largeur en octets (1, 2, 4, 8).
    pub size: usize,
    /// Extension de signe de la valeur lue.
    pub sign_extend: bool,
    /// Registre `Xt` (31 = registre zéro).
    pub reg: u32,
    /// Le registre cible est sur 64 bits.
    pub is_64: bool,
    pub write: bool,
}

/// Décode un abandon de données ; `None` si le matériel n'a pas décodé l'instruction (ISV = 0).
pub fn decode_data_abort(syndrome: u64) -> Option<DataAbort> {
    if syndrome & (1 << 24) == 0 {
        return None;
    }
    Some(DataAbort {
        size: 1 << ((syndrome >> 22) & 3),
        sign_extend: syndrome & (1 << 21) != 0,
        reg: ((syndrome >> 16) & 0x1f) as u32,
        is_64: syndrome & (1 << 15) != 0,
        write: syndrome & (1 << 6) != 0,
    })
}

/// Valeur lue à écrire dans le registre cible : extension de signe puis troncature à 32 bits.
pub fn load_result(value: u64, a: &DataAbort) -> u64 {
    let bits = a.size * 8;
    let mut v = if bits < 64 {
        value & ((1u64 << bits) - 1)
    } else {
        value
    };
    if a.sign_extend && bits < 64 && v & (1 << (bits - 1)) != 0 {
        v |= !0u64 << bits;
    }
    if !a.is_64 {
        v &= 0xffff_ffff;
    }
    v
}

/// Accès à un registre système intercepté (classe 0x18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SysRegAccess {
    pub op0: u32,
    pub op1: u32,
    pub crn: u32,
    pub crm: u32,
    pub op2: u32,
    pub reg: u32,
    pub read: bool,
}

impl SysRegAccess {
    /// Désigne-t-il ce registre (`op0, op1, CRn, CRm, op2`) ?
    pub fn is(&self, op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> bool {
        (self.op0, self.op1, self.crn, self.crm, self.op2) == (op0, op1, crn, crm, op2)
    }
}

pub fn decode_sysreg(syndrome: u64) -> SysRegAccess {
    SysRegAccess {
        op0: ((syndrome >> 20) & 3) as u32,
        op2: ((syndrome >> 17) & 7) as u32,
        op1: ((syndrome >> 14) & 7) as u32,
        crn: ((syndrome >> 10) & 0xf) as u32,
        reg: ((syndrome >> 5) & 0x1f) as u32,
        crm: ((syndrome >> 1) & 0xf) as u32,
        read: syndrome & 1 != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classe() {
        assert_eq!(exception_class(0x5a00_0000), EC_HVC64);
        assert_eq!(exception_class(0x9000_0000), EC_DABT_LOWER);
        assert_eq!(exception_class(0x6000_0000), EC_SYSREG);
    }

    #[test]
    fn ecriture_32_bits_sur_x3() {
        // EC=0x24, IL, ISV, SAS=2 (4 octets), SRT=3, WnR=1.
        let s = 0x9000_0000 | 1 << 25 | 1 << 24 | 2 << 22 | 3 << 16 | 1 << 6;
        let a = decode_data_abort(s).unwrap();
        assert_eq!(
            a,
            DataAbort {
                size: 4,
                sign_extend: false,
                reg: 3,
                is_64: false,
                write: true
            }
        );
    }

    #[test]
    fn faute_de_traduction_reconnue() {
        // Cas réel (phase 14) : ESR 0x92000046 = DFSC 0x06, faute de traduction de niveau 2.
        assert!(is_translation_fault(0x9200_0046));
        assert!(is_translation_fault(0x04) && is_translation_fault(0x07));
        // Faute d'accès (0x09..) ou de permission (0x0d..) : pas une page à remapper.
        assert!(!is_translation_fault(0x9200_0049));
        assert!(!is_translation_fault(0x9200_004d));
        assert!(!is_translation_fault(0x9200_0010));
    }

    #[test]
    fn sans_isv_non_decode() {
        assert_eq!(decode_data_abort(0x9000_0000 | 1 << 25), None);
    }

    #[test]
    fn resultat_de_lecture() {
        let a = DataAbort {
            size: 1,
            sign_extend: true,
            reg: 0,
            is_64: true,
            write: false,
        };
        assert_eq!(load_result(0x80, &a), 0xffff_ffff_ffff_ff80);
        let b = DataAbort { is_64: false, ..a };
        assert_eq!(load_result(0x80, &b), 0xffff_ff80);
        let c = DataAbort {
            sign_extend: false,
            size: 2,
            ..a
        };
        assert_eq!(load_result(0x1_2345, &c), 0x2345);
        let d = DataAbort {
            size: 8,
            sign_extend: false,
            ..a
        };
        assert_eq!(load_result(u64::MAX, &d), u64::MAX);
    }

    #[test]
    fn registre_systeme() {
        // MRS x5, S3_0_C1_C2_4 (lecture)
        let s = (3 << 20) | (4 << 17) | (1 << 10) | (5 << 5) | (2 << 1) | 1;
        let r = decode_sysreg(s);
        assert_eq!(
            r,
            SysRegAccess {
                op0: 3,
                op1: 0,
                crn: 1,
                crm: 2,
                op2: 4,
                reg: 5,
                read: true
            }
        );
    }
}
