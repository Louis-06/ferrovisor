//! Squelette des bindings UniFFI. Le reste de l'API sera exposé en phase 0b.

uniffi::setup_scaffolding!();

/// Version de Ferrovisor (celle du workspace).
#[uniffi::export]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_non_vide() {
        assert!(!version().is_empty());
    }
}
