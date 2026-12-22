//! Éléments communs aux moteurs : nom du port de l'agent, relais d'agent, arguments de `swtpm`,
//! échappement shell et taille de la fenêtre mémoire 3D. Ils vivaient dans l'ancien moteur
//! (étape 17a du retrait) ; le moteur natif n'en importe plus rien.

use std::path::PathBuf;

use fv_config::VmBundle;

/// Nom du port virtio-série de l'agent invité.
pub const AGENT_PORT_NAME: &str = "io.github.ferrovisor.agent.0";

pub(crate) const RELAY_BINARY: &str = "fv-agent-relay";

/// Binaire du relais d'agent : `FV_AGENT_RELAY`, sinon à côté de l'exécutable courant (fvctl,
/// `Ferrovisor.app/Contents/MacOS`) ou un cran au-dessus (binaires de test dans `deps/`).
pub fn relay_binary() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exe = |p: &PathBuf| {
        p.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if let Some(p) = std::env::var_os("FV_AGENT_RELAY").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let found = [Some(dir), dir.parent()]
        .into_iter()
        .flatten()
        .map(|d| d.join(RELAY_BINARY))
        .find(is_exe);
    found
}

/// Ligne de commande du relais d'agent (fonction pure).
pub fn build_relay_args(bundle: &VmBundle) -> Vec<String> {
    vec![bundle.root().to_string_lossy().into_owned()]
}

/// Construit les arguments du TPM (fonction pure) : acceptés tels quels par `fv-tpmd` et par
/// l'ancien `swtpm socket`.
pub fn build_swtpm_args(bundle: &VmBundle) -> Vec<String> {
    let p = |p: PathBuf| p.to_string_lossy().into_owned();
    vec![
        "socket".into(),
        "--tpm2".into(),
        "--tpmstate".into(),
        format!("dir={}", p(bundle.tpm_dir())),
        "--ctrl".into(),
        format!("type=unixio,path={}", p(bundle.tpm_socket())),
        "--log".into(),
        format!("file={}", p(bundle.swtpm_log())),
        "--pid".into(),
        format!("file={}", p(bundle.swtpm_pid_file())),
        "--terminate".into(),
    ]
}

/// Met entre apostrophes un argument s'il contient des caractères spéciaux pour le shell.
pub fn shell_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@+%".contains(c));
    if safe {
        s.to_string()
    } else {
        shell_quote_always(s)
    }
}

/// Met toujours l'argument entre apostrophes (une apostrophe devient `'\''`) : commandes copiées
/// ou lancées avec les droits d'administrateur.
pub fn shell_quote_always(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Taille de la fenêtre mémoire des blobs 3D (`hostmem`, BAR de `virtio-gpu-gl`) pour une VM de
/// `memory_mib` Mio : toujours 4 Gio. 1 Gio et 2 Gio ne suffisent pas : l'écran de connexion à
/// 3840x2400 et DWM épuisent la fenêtre (RESOURCE_CREATE_BLOB refusé, erreur 0x1200, écran
/// inactif), mesuré sur win11-test (4 Gio de RAM). Ce n'est qu'un espace d'adressage : la mémoire
/// n'est consommée qu'à l'usage, indépendamment de la RAM de la VM.
pub fn hostmem_mib(_memory_mib: u64) -> u64 {
    4096
}
