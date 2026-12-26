//! Appareils USB d'une VM en marche : commandes `fv-usb-…` du moteur.

use std::time::Duration;

use fv_config::VmBundle;
use serde_json::{json, Value};

use crate::BackendError;

fn ask(bundle: &VmBundle, cmd: &str, id: Option<&str>, wait: u64) -> Result<Value, BackendError> {
    let s = std::os::unix::net::UnixStream::connect(bundle.qmp_socket())
        .map_err(|e| BackendError::io("connexion QMP", e))?;
    s.set_read_timeout(Some(Duration::from_secs(wait)))
        .map_err(|e| BackendError::io("délai QMP", e))?;
    crate::qmp::qmp_execute_with(s, cmd, id.map(|i| json!({ "id": i })).as_ref())
}

/// Place des écrans sur le bureau de l'invité (x, y, largeur, hauteur), principal d'abord : le moteur y ajuste la tablette.
pub fn set_screens(
    bundle: &VmBundle,
    screens: &[(i32, i32, u32, u32)],
) -> Result<(), BackendError> {
    let s = std::os::unix::net::UnixStream::connect(bundle.qmp_socket())
        .map_err(|e| BackendError::io("connexion QMP", e))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| BackendError::io("délai QMP", e))?;
    crate::qmp::qmp_execute_with(s, "fv-screens", Some(&json!({ "screens": screens })))?;
    Ok(())
}

/// Identifiants des appareils branchés à la VM.
pub fn attached(bundle: &VmBundle) -> Result<Vec<String>, BackendError> {
    let v = ask(bundle, "fv-usb-list", None, 10)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// Texte de l'erreur du moteur, sans l'enveloppe du protocole.
fn reason(e: BackendError) -> String {
    if let BackendError::Qmp(m) = &e {
        let desc = serde_json::from_str::<Value>(m)
            .ok()
            .and_then(|v| v["desc"].as_str().map(str::to_string));
        if let Some(d) = desc {
            return d;
        }
    }
    e.to_string()
}

/// Branche `id`. macOS peut demander l'accord de l'utilisateur : le délai en tient compte.
pub fn attach(bundle: &VmBundle, id: &str) -> Result<(), String> {
    ask(bundle, "fv-usb-attach", Some(id), 180)
        .map(|_| ())
        .map_err(reason)
}

pub fn detach(bundle: &VmBundle, id: &str) -> Result<(), String> {
    ask(bundle, "fv-usb-detach", Some(id), 30)
        .map(|_| ())
        .map_err(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erreur_du_moteur_lisible() {
        let e =
            BackendError::Qmp(r#"{"class":"GenericError","desc":"accès au disque refusé"}"#.into());
        assert_eq!(reason(e), "accès au disque refusé");
        assert!(reason(BackendError::Qmp("coupé".into())).contains("coupé"));
    }
}
