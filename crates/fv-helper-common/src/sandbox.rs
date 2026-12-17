//! Bac à sable (Seatbelt) appliqué par un démon assistant une fois son socket créé : même compromis
//! (par une faille dans usbredir/libusb ou vmnet, exposés à des octets venus de l'invité Windows),
//! il ne peut ni lancer de programme, ni créer de processus, ni écrire ailleurs que dans son journal
//! et son dossier de socket (plus, au besoin, des chemins explicitement listés, par exemple
//! `/dev/bpf*`). Défense en profondeur : le reste (IOKit, USB, vmnet) reste autorisé, c'est ce dont
//! le démon vit.

use std::ffi::{c_char, c_int, CStr, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Le bac à sable a été appliqué à ce processus (rapporté par le diagnostic).
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

fn quote(p: &Path) -> Result<String, String> {
    // Seatbelt compare des chemins réels : /var/run est un lien vers /private/var/run.
    let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = real.to_str().ok_or("chemin non UTF-8")?;
    if s.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(format!("chemin refusé dans le profil : {s:?}"));
    }
    Ok(format!("\"{s}\""))
}

/// Profil SBPL : tout est permis sauf lancer/créer des processus et écrire hors de `log_dir`,
/// `socket_dir` et `/dev/null`.
pub fn profile(log_dir: &Path, socket_dir: &Path) -> Result<String, String> {
    profile_with(log_dir, socket_dir, &[])
}

/// Comme [`profile`], avec des expressions régulières SBPL de chemins supplémentaires où l'écriture
/// reste permise (`^/dev/bpf[0-9]+$`). Elles sont écrites par le code de l'assistant, jamais par
/// un client : seuls des caractères sûrs sont acceptés.
pub fn profile_with(
    log_dir: &Path,
    socket_dir: &Path,
    extra_write_regex: &[&str],
) -> Result<String, String> {
    let mut extra = String::new();
    for r in extra_write_regex {
        if r.is_empty()
            || !r
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "^$/[]+._-".contains(c))
        {
            return Err(format!("expression refusée dans le profil : {r:?}"));
        }
        extra.push_str(&format!("                 (regex #\"{r}\")\n"));
    }
    Ok(format!(
        "(version 1)\n\
         (allow default)\n\
         (deny process-exec*)\n\
         (deny process-fork)\n\
         (deny file-write*\n\
             (require-not (require-any\n\
                 (subpath {log})\n\
                 (subpath {sock})\n\
{extra}\
                 (literal \"/dev/null\"))))\n",
        log = quote(log_dir)?,
        sock = quote(socket_dir)?,
    ))
}

/// Applique le bac à sable au processus (irréversible).
pub fn enter(log_dir: &Path, socket_dir: &Path) -> Result<(), String> {
    enter_with(log_dir, socket_dir, &[])
}

/// Comme [`enter`], avec des chemins supplémentaires inscriptibles (voir [`profile_with`]).
pub fn enter_with(log_dir: &Path, socket_dir: &Path, extra: &[&str]) -> Result<(), String> {
    let prof =
        CString::new(profile_with(log_dir, socket_dir, extra)?).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    // SAFETY: profil C valide ; en cas d'erreur, `err` est une chaîne allouée par le système,
    // libérée par sandbox_free_error.
    let rc = unsafe { sandbox_init(prof.as_ptr(), 0, &mut err) };
    if rc == 0 {
        ACTIVE.store(true, Ordering::SeqCst);
        return Ok(());
    }
    let msg = if err.is_null() {
        "erreur inconnue".to_string()
    } else {
        // SAFETY: chaîne C renvoyée par sandbox_init.
        let m = unsafe { CStr::from_ptr(err) }
            .to_string_lossy()
            .into_owned();
        unsafe { sandbox_free_error(err) };
        m
    };
    Err(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profil_et_chemins_suspects() {
        let p = profile(
            Path::new("/Library/Logs/Ferrovisor"),
            Path::new("/var/run/ferrovisor-usb"),
        )
        .unwrap();
        assert!(p.contains("(subpath \"/Library/Logs/Ferrovisor\")"));
        assert!(
            p.contains("/private/var/run/ferrovisor-usb") || p.contains("/var/run/ferrovisor-usb")
        );
        assert!(p.contains("(deny process-exec*)"));
        assert!(profile(Path::new("/a\"b"), Path::new("/c")).is_err());
        assert!(profile(Path::new("/a"), Path::new("/c\n(allow default)")).is_err());
    }

    #[test]
    fn chemins_supplementaires() {
        let p = profile_with(Path::new("/a"), Path::new("/c"), &["^/dev/bpf[0-9]+$"]).unwrap();
        assert!(p.contains("(regex #\"^/dev/bpf[0-9]+$\")"));
        assert!(profile_with(Path::new("/a"), Path::new("/c"), &["\")(allow default"]).is_err());
        assert!(profile_with(Path::new("/a"), Path::new("/c"), &[""]).is_err());
    }

    #[test]
    fn le_profil_est_accepte_par_sandbox_exec() {
        // Valide la syntaxe et le comportement avec l'outil système (processus enfant : le bac à
        // sable du test lui-même n'est pas touché).
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let sock = dir.path().join("sock");
        std::fs::create_dir_all(&log).unwrap();
        std::fs::create_dir_all(&sock).unwrap();
        // sandbox-exec doit lui-même exécuter /bin/sh : seule exception ajoutée pour l'essai.
        let prof = format!(
            "{}(allow process-exec* (literal \"/bin/sh\") (literal \"/bin/bash\"))\n",
            profile(&log, &sock).unwrap()
        );
        let run = |script: &str| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &prof, "/bin/sh", "-c", script])
                .output()
        };
        let Ok(ok) = run(&format!("echo x > '{}/ok'", log.display())) else {
            return; // sandbox-exec absent : rien à vérifier
        };
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stderr)
        );
        assert!(log.join("ok").exists());
        // écriture hors des dossiers permis : refusée
        let ko = run(&format!("echo x > '{}/ko'", dir.path().display())).unwrap();
        assert!(!ko.status.success());
        assert!(!dir.path().join("ko").exists());
        // lancement d'un programme : refusé
        let ex = run("/usr/bin/id > /dev/null").unwrap();
        assert!(!ex.status.success());
    }
}
