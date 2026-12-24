//! Bac à sable (Seatbelt) du moteur, appliqué juste avant le premier départ des vCPU. Il ne contient pas tout ce que le
//! moteur sait faire (il lit les disques et les dossiers que l'utilisateur choisit, où qu'ils soient) : il ferme ce dont
//! il n'a jamais besoin et qui servirait à qui s'échapperait d'une VM : lancer un programme, lire les clés et les
//! sessions de l'utilisateur, s'installer pour revenir au prochain démarrage.
//!
//! Les programmes lancés ensuite (`fv-smbd`) héritent du profil. Le serveur de rendu 3D est lancé avant, à la création de
//! la carte graphique : ses processus de travail ont leur propre profil, plus strict (`render_sandbox.c`).

use std::ffi::{c_char, c_int, CStr, CString};
use std::path::{Path, PathBuf};

extern "C" {
    fn sandbox_init_with_parameters(
        profile: *const c_char,
        flags: u64,
        parameters: *const *const c_char,
        errorbuf: *mut *mut c_char,
    ) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// Demande l'accord de l'utilisateur pour ouvrir un disque USB : programme privilégié, hors du bac à sable.
const AUTHOPEN: &str = "/usr/libexec/authopen";

/// Clés, mots de passe et sessions : ni lecture ni écriture (chemins relatifs au dossier personnel).
const SECRETS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".netrc",
    ".config/gh",
    ".config/gcloud",
    ".git-credentials",
    "Library/Keychains",
    "Library/Cookies",
    "Library/Mail",
    "Library/Messages",
    "Library/Safari",
    "Library/Containers/com.apple.Safari",
    "Library/Application Support/com.apple.TCC",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Firefox",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Arc",
];

/// Exécuté à l'ouverture de session ou par le terminal : pas d'écriture (relatif au dossier personnel).
const AUTOSTART: &[&str] = &[
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".gitconfig",
    ".config",
    ".local/bin",
    ".cargo/bin",
    ".ferrovisor",
    "Applications",
    "Library/LaunchAgents",
    "Library/Application Scripts",
    "Library/Services",
    "Library/Scripts",
];

/// Dossiers qui contiennent les précédents, dossier personnel compris : ni renommés ni supprimés, sinon un faux
/// prendrait leur place, ou un secret deviendrait lisible sous un autre chemin.
fn parents() -> Vec<&'static str> {
    let mut v: Vec<&str> = SECRETS
        .iter()
        .chain(AUTOSTART)
        .flat_map(|p| p.match_indices('/').map(|(i, _)| &p[..i]))
        .collect();
    v.push("");
    v.sort_unstable();
    v.dedup();
    v
}

/// Programmes du Mac : pas d'écriture.
const PROGRAMS: &[&str] = &["/Applications", "/Library", "/opt/homebrew", "/usr/local"];

/// Profil et ses paramètres. `programs` : les seuls programmes que le moteur peut encore lancer.
fn profile(home: &Path, programs: &[PathBuf]) -> (String, Vec<(String, PathBuf)>) {
    let mut params = Vec::new();
    let mut add = |prefix: &str, paths: Vec<PathBuf>, filter: &str| -> String {
        let mut rules = String::new();
        for (i, p) in paths.into_iter().enumerate() {
            rules.push_str(&format!(" ({filter} (param \"{prefix}{i}\"))"));
            params.push((format!("{prefix}{i}"), p));
        }
        rules
    };
    let in_home = |v: &[&str]| v.iter().map(|p| home.join(p)).collect::<Vec<_>>();
    // Un secret qui est un lien (dossier géré ailleurs) : sa cible est fermée aussi.
    let mut closed = in_home(SECRETS);
    let targets: Vec<PathBuf> = closed
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .filter(|t| !closed.contains(t) && t.as_path() != home)
        .collect();
    closed.extend(targets);
    let secrets = add("SECRET", closed, "subpath");
    let mut read_only = add("AUTO", in_home(AUTOSTART), "subpath");
    read_only += &add(
        "SYS",
        PROGRAMS.iter().map(PathBuf::from).collect(),
        "subpath",
    );
    let parents = add("PARENT", in_home(&parents()), "literal");
    let exec = add("EXEC", programs.to_vec(), "literal");
    let mut p = format!(
        "(version 1)\n(allow default)\n(deny process-exec*)\n(deny lsopen)\n(deny appleevent-send)\n\
         (deny job-creation)\n(deny mach-lookup (global-name-regex #\"^com\\.apple\\.pasteboard\"))\n\
         (deny file-read-data file-read-xattr file-write*{secrets})\n(deny file-write*{read_only})\n\
         (deny file-write-unlink{parents})\n\
         (allow process-exec* (literal \"{AUTHOPEN}\") (with no-sandbox))\n"
    );
    if !exec.is_empty() {
        p.push_str(&format!("(allow process-exec*{exec})\n"));
    }
    (p, params)
}

/// Applique le bac à sable au processus (irréversible).
pub fn enter(programs: &[PathBuf]) -> Result<(), String> {
    // Seatbelt compare des chemins réels.
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    let home = real(Path::new(&home.ok_or("HOME absent")?));
    let programs: Vec<PathBuf> = programs.iter().map(|p| real(p)).collect();
    let (text, params) = profile(&home, &programs);
    apply(&text, &params)
}

/// Profil du processus du moteur OpenGL ([`crate::glproc`]) : le même que celui des processus de rendu
/// (`render_sandbox.c`). Il lui faut la carte graphique, ses bibliothèques et le cache de shaders de Metal, rien d'autre.
const GL_PROFILE: &str = r#"(version 1)
(allow default)
(deny process-exec*)
(deny process-fork)
(deny network*)
(deny lsopen)
(deny appleevent-send)
(deny job-creation)
(deny mach-register)
(deny mach-priv-task-port)
(deny signal (target others))
(deny mach-lookup
   (global-name-regex #"^com\.apple\.pasteboard")
   (global-name-regex #"^com\.apple\.(SecurityServer|securityd|secd|tccd|accountsd)")
   (global-name-regex #"^com\.apple\.(replayd|screencapture|coreservices\.appleevents)"))
(deny file-read-data
   (subpath "/Users")
   (subpath "/Volumes")
   (subpath "/private/var/folders")
   (subpath (param "HOME")))
(deny file-read-xattr (subpath (param "HOME")))
(allow file-read-data file-read-xattr (subpath (param "PREFIX")))
(deny file-write*)
(allow file-read-data file-read-xattr file-write*
   (literal "/dev/null")
   (subpath (param "METAL")))
"#;

/// Bac à sable du moteur OpenGL (irréversible). `prefix` : dossier de la pile 3D.
pub fn enter_gl(prefix: &Path) -> Result<(), String> {
    let real = |p: &Path| std::fs::canonicalize(p).map_err(|e| format!("{} : {e}", p.display()));
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    let metal = crate::virgl::user_cache().ok_or("dossier de cache inconnu")?;
    let metal = metal.join("com.apple.metal");
    std::fs::create_dir_all(&metal).map_err(|e| e.to_string())?;
    apply(
        GL_PROFILE,
        &[
            ("HOME".into(), real(Path::new(&home.ok_or("HOME absent")?))?),
            ("PREFIX".into(), real(prefix)?),
            ("METAL".into(), real(&metal)?),
        ],
    )
}

fn apply(text: &str, params: &[(String, PathBuf)]) -> Result<(), String> {
    let c = |s: &[u8]| CString::new(s).map_err(|e| e.to_string());
    let text = c(text.as_bytes())?;
    let mut strings = Vec::new();
    for (k, v) in params {
        strings.push(c(k.as_bytes())?);
        strings.push(c(v.as_os_str().as_encoded_bytes())?);
    }
    let mut list: Vec<*const c_char> = strings.iter().map(|s| s.as_ptr()).collect();
    list.push(std::ptr::null());
    let mut err: *mut c_char = std::ptr::null_mut();
    // SAFETY: chaînes C valides pendant l'appel, liste terminée par un pointeur nul.
    let rc = unsafe { sandbox_init_with_parameters(text.as_ptr(), 0, list.as_ptr(), &mut err) };
    if rc == 0 {
        return Ok(());
    }
    if err.is_null() {
        return Err("erreur inconnue".into());
    }
    // SAFETY: chaîne C allouée par le système, libérée une fois copiée.
    unsafe {
        let m = CStr::from_ptr(err).to_string_lossy().into_owned();
        sandbox_free_error(err);
        Err(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const CHILD: &str = "FV_TEST_BAC_A_SABLE";

    /// Le profil est irréversible : l'essai se fait dans un second processus de test.
    #[test]
    fn ferme_programmes_secrets_et_demarrage_automatique() {
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            for d in [
                ".ssh",
                "Library/LaunchAgents",
                "Library/Application Support/Google/Chrome",
                ".local",
                "VMs/cles",
            ] {
                std::fs::create_dir_all(home.path().join(d)).unwrap();
            }
            std::os::unix::fs::symlink("VMs/cles", home.path().join(".aws")).unwrap();
            std::fs::write(home.path().join("VMs/cles/c"), "x").unwrap();
            for f in [".ssh/cle", "VMs/disque", "Library/LaunchAgents/a"] {
                std::fs::write(home.path().join(f), "x").unwrap();
            }
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("sandbox::tests::ferme_programmes_secrets_et_demarrage_automatique")
                .env(CHILD, "1")
                .env("HOME", home.path())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{text}");
            assert!(text.contains("bac à sable vérifié"), "{text}");
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        enter(&["/bin/cat".into()]).unwrap();
        assert!(Command::new("/bin/ls").output().is_err());
        assert!(Command::new("/bin/cat").arg("/dev/null").output().is_ok());
        let help = Command::new(AUTHOPEN).arg("-h").output();
        assert!(help.is_ok(), "{help:?}");
        assert!(std::fs::read(home.join(".ssh/cle")).is_err());
        // Un programme lancé hérite des interdictions.
        let cat = Command::new("/bin/cat").arg(home.join(".ssh/cle")).output();
        assert!(cat.unwrap().stdout.is_empty());
        assert_eq!(std::fs::read(home.join("VMs/disque")).unwrap(), b"x");
        std::fs::write(home.join("VMs/disque"), "y").unwrap();
        assert!(std::fs::read(home.join("Library/LaunchAgents/a")).is_ok());
        assert!(std::fs::write(home.join("Library/LaunchAgents/b"), "x").is_err());
        assert!(std::fs::write(home.join(".zshrc"), "x").is_err());
        assert!(std::fs::rename(home.join("Library"), home.join("VMs/l")).is_err());
        assert!(std::fs::rename(home.join(".local"), home.join("l")).is_err());
        let support = home.join("Library/Application Support");
        assert!(std::fs::rename(support.join("Google"), support.join("G")).is_err());
        assert!(std::fs::read(home.join("VMs/cles/c")).is_err());
        std::fs::rename(home.join("VMs"), home.join("autre")).unwrap();
        println!("bac à sable vérifié");
    }

    #[test]
    fn le_moteur_opengl_ne_lit_ni_n_ecrit_rien() {
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(home.path().join("3d")).unwrap();
            for f in ["document", "3d/lib"] {
                std::fs::write(home.path().join(f), "x").unwrap();
            }
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("sandbox::tests::le_moteur_opengl_ne_lit_ni_n_ecrit_rien")
                .env(CHILD, "1")
                .env("HOME", home.path())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{text}");
            assert!(text.contains("bac à sable vérifié"), "{text}");
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        enter_gl(&home.join("3d")).unwrap();
        assert!(Command::new("/bin/cat").arg("/dev/null").output().is_err());
        assert!(std::fs::read(home.join("document")).is_err());
        assert!(std::fs::write(home.join("document"), "y").is_err());
        assert!(std::fs::write(home.join("3d/lib"), "y").is_err());
        assert!(std::fs::write("/tmp/fv-essai-gl", "y").is_err());
        assert_eq!(std::fs::read(home.join("3d/lib")).unwrap(), b"x");
        assert!(std::net::TcpStream::connect(addr).is_err());
        // Ce dont il a besoin : de la mémoire partagée.
        crate::mem::HostRegion::shared(crate::mem::PAGE).unwrap();
        println!("bac à sable vérifié");
    }
}
