//! Emplacements et unité systemd de l'agent Linux, partagés entre l'agent (qui s'installe) et
//! l'hôte (qui écrit la même unité sur le média FVTOOLS-LINUX, pour qui veut la lire).

/// Répertoire d'installation de l'exécutable (`bin_t` par héritage sous SELinux).
pub const BIN_DIR: &str = "/usr/local/sbin";
/// Nom de l'exécutable installé dans l'invité.
pub const BIN_NAME: &str = "fv-agent";
/// Nom de l'unité systemd.
pub const UNIT_NAME: &str = "ferrovisor-agent.service";
/// Répertoire des unités ajoutées par l'administrateur.
pub const UNIT_DIR: &str = "/etc/systemd/system";

/// Unité du service : root, relancé en toute circonstance (la mise à jour par l'hôte et un arrêt
/// brutal passent par là) ; l'agent réessaie lui-même le port virtio-série.
pub fn systemd_unit() -> String {
    format!(
        "[Unit]\n\
         Description=Agent Ferrovisor (canal avec l'hote)\n\
         After=local-fs.target systemd-udevd.service\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={BIN_DIR}/{BIN_NAME} run\n\
         Restart=always\n\
         RestartSec=2\n\
         KillMode=control-group\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unite_systemd() {
        let u = systemd_unit();
        assert!(u.contains("ExecStart=/usr/local/sbin/fv-agent run"));
        assert!(u.contains("Restart=always") && u.contains("WantedBy=multi-user.target"));
        assert!(u.is_ascii());
    }
}
