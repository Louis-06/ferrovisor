//! Écran du Mac : sa fréquence, annoncée à l'invité avec la carte 3D pour des jeux à 120 images par seconde.

use std::ffi::c_void;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
    fn CGDisplayModeGetRefreshRate(mode: *mut c_void) -> f64;
    fn CGDisplayModeRelease(mode: *mut c_void);
}

/// Fréquence la plus haute des écrans branchés, même en veille, entre 60 et 120 Hz (`FV_VMM_REFRESH` l'impose).
pub fn refresh() -> u32 {
    let forced = std::env::var("FV_VMM_REFRESH").ok();
    choose(forced.as_deref(), &rates())
}

fn choose(forced: Option<&str>, rates: &[f64]) -> u32 {
    if let Some(v) = forced.and_then(|v| v.parse::<u32>().ok()) {
        return v.clamp(60, 120);
    }
    // 0 : fréquence inconnue ; 59,94 se dit 60.
    let best = rates.iter().copied().fold(60.0, f64::max);
    best.round().clamp(60.0, 120.0) as u32
}

fn rates() -> Vec<f64> {
    let mut ids = [0u32; 8];
    let mut n = 0;
    // SAFETY : tableau et compteur valides pendant l'appel ; chaque mode copié est rendu une fois.
    unsafe {
        if CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) != 0 {
            return Vec::new();
        }
        ids.iter()
            .take(n as usize)
            .filter_map(|&id| {
                let mode = CGDisplayCopyDisplayMode(id);
                if mode.is_null() {
                    return None;
                }
                let hz = CGDisplayModeGetRefreshRate(mode);
                CGDisplayModeRelease(mode);
                Some(hz)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequence_bornee() {
        assert_eq!(choose(None, &[]), 60);
        assert_eq!(choose(None, &[0.0]), 60);
        assert_eq!(choose(None, &[59.94, 120.0]), 120);
        assert_eq!(choose(None, &[240.0]), 120);
        assert_eq!(choose(Some("60"), &[120.0]), 60);
        assert_eq!(choose(Some("rien"), &[120.0]), 120);
        assert!((60..=120).contains(&refresh()));
    }
}
