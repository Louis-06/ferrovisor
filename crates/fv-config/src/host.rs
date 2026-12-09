/// Ressources de la machine hôte, utilisées pour valider une configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostInfo {
    /// Nombre de cœurs logiques.
    pub cpus: u32,
    /// RAM totale en Mio (`None` si indéterminée : la vérification est alors ignorée).
    pub memory_mib: Option<u64>,
}

impl HostInfo {
    /// Détecte les ressources de l'hôte.
    pub fn detect() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
            .unwrap_or(1);
        Self {
            cpus,
            memory_mib: total_memory_bytes().map(|b| b / (1024 * 1024)),
        }
    }
}

#[cfg(target_os = "macos")]
fn total_memory_bytes() -> Option<u64> {
    let mut value: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: le nom est une chaîne C terminée par NUL, `value` et `len` sont valides
    // pour la durée de l'appel et `len` correspond bien à la taille de `value`.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut value as *mut u64).cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && value > 0).then_some(value)
}

#[cfg(not(target_os = "macos"))]
fn total_memory_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_donne_au_moins_un_coeur() {
        assert!(HostInfo::detect().cpus >= 1);
    }
}
