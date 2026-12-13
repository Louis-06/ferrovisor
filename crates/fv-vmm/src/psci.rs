//! PSCI 1.1 (Power State Coordination Interface) émulé par le VMM, appelé par l'invité via `HVC`.

pub const PSCI_VERSION: u32 = 0x8400_0000;
pub const CPU_SUSPEND_32: u32 = 0x8400_0001;
pub const CPU_OFF: u32 = 0x8400_0002;
pub const CPU_ON_32: u32 = 0x8400_0003;
pub const AFFINITY_INFO_32: u32 = 0x8400_0004;
pub const MIGRATE_INFO_TYPE: u32 = 0x8400_0006;
pub const SYSTEM_OFF: u32 = 0x8400_0008;
pub const SYSTEM_RESET: u32 = 0x8400_0009;
pub const PSCI_FEATURES: u32 = 0x8400_000a;
pub const SYSTEM_RESET2_32: u32 = 0x8400_0012;
pub const CPU_SUSPEND_64: u32 = 0xc400_0001;
pub const CPU_ON_64: u32 = 0xc400_0003;
pub const AFFINITY_INFO_64: u32 = 0xc400_0004;
pub const SYSTEM_RESET2_64: u32 = 0xc400_0012;

pub const SUCCESS: i64 = 0;
pub const NOT_SUPPORTED: i64 = -1;
pub const INVALID_PARAMETERS: i64 = -2;
pub const ALREADY_ON: i64 = -4;

/// Version annoncée : 1.1.
pub const VERSION_1_1: i64 = 0x0001_0001;

/// Effet de bord demandé au VMM par un appel PSCI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    CpuOn {
        target: u32,
        entry: u64,
        context: u64,
    },
    CpuOff,
    SystemOff,
    SystemReset,
    /// `CPU_SUSPEND` : le VMM se contente de ne rien faire (WFI).
    Suspend,
}

/// État de la plate-forme consulté par PSCI.
pub trait PsciHost {
    fn cpu_count(&self) -> u32;
    fn cpu_is_on(&self, index: u32) -> bool;
}

/// Résultat d'un appel : valeur de retour dans `x0` et action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub ret: i64,
    pub action: Action,
}

impl Outcome {
    fn ret(ret: i64) -> Self {
        Self {
            ret,
            action: Action::None,
        }
    }
}

/// Convertit un MPIDR cible en index de processeur (seul Aff0 est utilisé).
pub fn target_index(mpidr: u64, host: &dyn PsciHost) -> Option<u32> {
    let aff = mpidr & 0xff_ffff_ffff & !0x8000_0000;
    let idx = u32::try_from(aff).ok()?;
    (idx < host.cpu_count()).then_some(idx)
}

/// Traite l'appel `args = [x0, x1, x2, x3]` du processeur `caller`.
pub fn handle(args: [u64; 4], _caller: u32, host: &dyn PsciHost) -> Outcome {
    let fid = args[0] as u32;
    match fid {
        PSCI_VERSION => Outcome::ret(VERSION_1_1),
        CPU_OFF => Outcome {
            ret: SUCCESS,
            action: Action::CpuOff,
        },
        CPU_ON_32 | CPU_ON_64 => {
            let Some(target) = target_index(args[1], host) else {
                return Outcome::ret(INVALID_PARAMETERS);
            };
            if host.cpu_is_on(target) {
                return Outcome::ret(ALREADY_ON);
            }
            let (entry, context) = if fid == CPU_ON_32 {
                (args[2] & 0xffff_ffff, args[3] & 0xffff_ffff)
            } else {
                (args[2], args[3])
            };
            if entry & 3 != 0 {
                return Outcome::ret(INVALID_PARAMETERS);
            }
            Outcome {
                ret: SUCCESS,
                action: Action::CpuOn {
                    target,
                    entry,
                    context,
                },
            }
        }
        AFFINITY_INFO_32 | AFFINITY_INFO_64 => match target_index(args[1], host) {
            // 0 = ON, 1 = OFF.
            Some(i) => Outcome::ret(if host.cpu_is_on(i) { 0 } else { 1 }),
            None => Outcome::ret(INVALID_PARAMETERS),
        },
        // 2 : pas de système d'exploitation de confiance à migrer.
        MIGRATE_INFO_TYPE => Outcome::ret(2),
        SYSTEM_OFF => Outcome {
            ret: SUCCESS,
            action: Action::SystemOff,
        },
        SYSTEM_RESET | SYSTEM_RESET2_32 | SYSTEM_RESET2_64 => Outcome {
            ret: SUCCESS,
            action: Action::SystemReset,
        },
        CPU_SUSPEND_32 | CPU_SUSPEND_64 => Outcome {
            ret: SUCCESS,
            action: Action::Suspend,
        },
        PSCI_FEATURES => {
            let f = args[1] as u32;
            let ok = matches!(
                f,
                PSCI_VERSION
                    | CPU_OFF
                    | CPU_ON_32
                    | CPU_ON_64
                    | AFFINITY_INFO_32
                    | AFFINITY_INFO_64
                    | MIGRATE_INFO_TYPE
                    | SYSTEM_OFF
                    | SYSTEM_RESET
                    | SYSTEM_RESET2_32
                    | SYSTEM_RESET2_64
                    | PSCI_FEATURES
                    | CPU_SUSPEND_32
                    | CPU_SUSPEND_64
            );
            Outcome::ret(if ok { 0 } else { NOT_SUPPORTED })
        }
        _ => Outcome::ret(NOT_SUPPORTED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Host(u32, Vec<bool>);
    impl PsciHost for Host {
        fn cpu_count(&self) -> u32 {
            self.0
        }
        fn cpu_is_on(&self, i: u32) -> bool {
            self.1[i as usize]
        }
    }

    fn host() -> Host {
        Host(4, vec![true, false, false, true])
    }

    #[test]
    fn version_et_fonctionnalites() {
        let h = host();
        assert_eq!(
            handle([u64::from(PSCI_VERSION), 0, 0, 0], 0, &h).ret,
            0x10001
        );
        assert_eq!(
            handle(
                [u64::from(PSCI_FEATURES), u64::from(CPU_ON_64), 0, 0],
                0,
                &h
            )
            .ret,
            0
        );
        assert_eq!(
            handle([u64::from(PSCI_FEATURES), 0x8400_00ff, 0, 0], 0, &h).ret,
            NOT_SUPPORTED
        );
        assert_eq!(handle([0x1234, 0, 0, 0], 0, &h).ret, NOT_SUPPORTED);
    }

    #[test]
    fn cpu_on() {
        let h = host();
        let o = handle([u64::from(CPU_ON_64), 0x8000_0001, 0x4008_0000, 7], 0, &h);
        assert_eq!(o.ret, SUCCESS);
        assert_eq!(
            o.action,
            Action::CpuOn {
                target: 1,
                entry: 0x4008_0000,
                context: 7
            }
        );
        // Déjà en marche, hors plage, adresse non alignée.
        assert_eq!(
            handle([u64::from(CPU_ON_64), 3, 0x1000, 0], 0, &h).ret,
            ALREADY_ON
        );
        assert_eq!(
            handle([u64::from(CPU_ON_64), 9, 0x1000, 0], 0, &h).ret,
            INVALID_PARAMETERS
        );
        assert_eq!(
            handle([u64::from(CPU_ON_64), 1, 0x1002, 0], 0, &h).ret,
            INVALID_PARAMETERS
        );
        // La variante 32 bits tronque l'adresse et le contexte.
        let o = handle(
            [
                u64::from(CPU_ON_32),
                2,
                0xffff_ffff_4000_0000,
                0x1_0000_0005,
            ],
            0,
            &h,
        );
        assert_eq!(
            o.action,
            Action::CpuOn {
                target: 2,
                entry: 0x4000_0000,
                context: 5
            }
        );
    }

    #[test]
    fn affinite_et_arrets() {
        let h = host();
        assert_eq!(handle([u64::from(AFFINITY_INFO_64), 0, 0, 0], 0, &h).ret, 0);
        assert_eq!(handle([u64::from(AFFINITY_INFO_64), 1, 0, 0], 0, &h).ret, 1);
        assert_eq!(
            handle([u64::from(AFFINITY_INFO_64), 8, 0, 0], 0, &h).ret,
            INVALID_PARAMETERS
        );
        assert_eq!(
            handle([u64::from(CPU_OFF), 0, 0, 0], 0, &h).action,
            Action::CpuOff
        );
        assert_eq!(
            handle([u64::from(SYSTEM_OFF), 0, 0, 0], 0, &h).action,
            Action::SystemOff
        );
        assert_eq!(
            handle([u64::from(SYSTEM_RESET), 0, 0, 0], 0, &h).action,
            Action::SystemReset
        );
        assert_eq!(
            handle([u64::from(MIGRATE_INFO_TYPE), 0, 0, 0], 0, &h).ret,
            2
        );
    }
}
