//! Identité d'un clone (étape 16h) : l'hôte envoie `SetIdentity` au premier démarrage d'un clone
//! (VM créée depuis une image cloud ou installée depuis une ISO : l'agent est le seul chemin qui
//! marche pour les deux). L'agent, qui tourne en root, applique :
//!
//! 1. le **nom d'hôte** du clone (`/etc/hostname` + nom du noyau) et `/etc/hosts` si l'ancien nom
//!    y figure ;
//! 2. un nouvel **identifiant de machine** (`/etc/machine-id`, lien `/var/lib/dbus/machine-id`) ;
//! 3. de nouvelles **clés d'hôte SSH** (`ssh-keygen -A`, service SSH relancé).
//!
//! Aucun mot de passe n'est lu, écrit ni journalisé : le compte reste celui de l'image clonée.
//! Tout est idempotent : un rejeu (message reçu deux fois, hôte qui redemande après une
//! restauration) ne casse rien. La logique prend une racine (`/` en production) et un lanceur de
//! commandes, pour être testée sur un dossier temporaire.

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;

use fv_agent_proto::{GuestMessage, HostMessage};

use crate::log::log;

/// Résultat d'une application de l'identité.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub hostname: String,
    pub machine_id_changed: bool,
    pub ssh_keys_changed: bool,
    pub message: String,
}

/// Lanceur de commandes (programme, arguments) : `true` si le code de sortie est 0. Absent ou en
/// échec : `false`.
pub type Runner<'a> = &'a dyn Fn(&str, &[&str]) -> bool;

/// Nom d'hôte DNS accepté : 1 à 63 caractères `[a-z0-9-]`, ni tiret ni point aux bords.
pub fn valid_hostname(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 63
        && !h.starts_with('-')
        && !h.ends_with('-')
        && h.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Réécrit `/etc/hosts` : chaque champ (après l'adresse) égal à `old` devient `new`, de même pour
/// `old.domaine` -> `new.domaine`. Les commentaires, les espaces et les lignes sans `old` sont
/// conservés à l'identique. `None` : rien à changer.
pub fn rewrite_hosts(content: &str, old: &str, new: &str) -> Option<String> {
    if old.is_empty() || old.eq_ignore_ascii_case(new) {
        return None;
    }
    let old_dot = format!("{}.", old.to_ascii_lowercase());
    let mut changed = false;
    let mut out = String::with_capacity(content.len() + 16);
    for line in content.split_inclusive('\n') {
        let (body, comment) = match line.find('#') {
            Some(i) => line.split_at(i),
            None => (line, ""),
        };
        let mut first = true;
        let mut token = String::new();
        let flush = |token: &mut String, first: &mut bool, out: &mut String, changed: &mut bool| {
            if token.is_empty() {
                return;
            }
            let lower = token.to_ascii_lowercase();
            if !*first && lower == old.to_ascii_lowercase() {
                out.push_str(new);
                *changed = true;
            } else if !*first && lower.starts_with(&old_dot) {
                out.push_str(new);
                out.push_str(&token[old.len()..]);
                *changed = true;
            } else {
                out.push_str(token);
            }
            *first = false;
            token.clear();
        };
        for c in body.chars() {
            if c.is_whitespace() {
                flush(&mut token, &mut first, &mut out, &mut changed);
                out.push(c);
            } else {
                token.push(c);
            }
        }
        flush(&mut token, &mut first, &mut out, &mut changed);
        out.push_str(comment);
    }
    changed.then_some(out)
}

fn write_atomic(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".fv-new");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// 32 hexadécimaux minuscules tirés de `/dev/urandom` (jamais nuls).
pub fn new_machine_id() -> std::io::Result<String> {
    let mut raw = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
    if raw.iter().all(|b| *b == 0) {
        raw[0] = 1;
    }
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

fn under(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

/// Nom d'hôte statique actuel : `/etc/hostname`, sinon le nom du noyau.
fn current_hostname(root: &Path) -> String {
    fs::read_to_string(under(root, "/etc/hostname"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(crate::sysinfo::hostname)
}

fn set_kernel_hostname(name: &str) -> bool {
    // SAFETY: `name` est valide pour `name.len()` octets pendant l'appel.
    unsafe { libc::sethostname(name.as_ptr().cast(), name.len() as _) == 0 }
}

/// Applique l'identité sous `root`. `kernel` : met aussi le nom du noyau (faux en test).
pub fn apply(
    root: &Path,
    hostname: &str,
    machine_id: bool,
    ssh_keys: bool,
    kernel: bool,
    run: Runner<'_>,
) -> Outcome {
    let mut out = Outcome::default();
    if !valid_hostname(hostname) {
        out.message = format!("nom d'hôte refusé : « {hostname} »");
        out.hostname = current_hostname(root);
        return out;
    }
    let mut problems: Vec<String> = Vec::new();
    // 1. Nom d'hôte et /etc/hosts.
    let old = current_hostname(root);
    let hostname_file = under(root, "/etc/hostname");
    if let Err(e) = write_atomic(&hostname_file, format!("{hostname}\n").as_bytes(), 0o644) {
        problems.push(format!("/etc/hostname : {e}"));
    }
    if kernel && !set_kernel_hostname(hostname) {
        problems.push("nom d'hôte du noyau non appliqué".into());
    }
    let hosts = under(root, "/etc/hosts");
    if let Ok(text) = fs::read_to_string(&hosts) {
        if let Some(new_text) = rewrite_hosts(&text, &old, hostname) {
            let mode = fs::metadata(&hosts).map_or(0o644, |m| m.permissions().mode() & 0o7777);
            if let Err(e) = write_atomic(&hosts, new_text.as_bytes(), mode) {
                problems.push(format!("/etc/hosts : {e}"));
            }
        }
    }
    out.hostname = hostname.to_string();
    // 2. Identifiant de machine.
    if machine_id {
        let r = (|| -> std::io::Result<()> {
            let id = new_machine_id()?;
            write_atomic(
                &under(root, "/etc/machine-id"),
                format!("{id}\n").as_bytes(),
                0o444,
            )?;
            let dbus = under(root, "/var/lib/dbus");
            if dbus.is_dir() {
                let link = dbus.join("machine-id");
                let _ = fs::remove_file(&link);
                std::os::unix::fs::symlink("/etc/machine-id", &link)?;
            }
            Ok(())
        })();
        match r {
            Ok(()) => out.machine_id_changed = true,
            Err(e) => problems.push(format!("machine-id : {e}")),
        }
    }
    // 3. Clés d'hôte SSH : on retire les anciennes, `ssh-keygen -A` recrée celles qui manquent.
    if ssh_keys {
        let ssh = under(root, "/etc/ssh");
        let mut removed = 0;
        if let Ok(rd) = fs::read_dir(&ssh) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("ssh_host_") && fs::remove_file(e.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        if ssh.is_dir() {
            let generated = if root == Path::new("/") {
                run("ssh-keygen", &["-A"])
            } else {
                run("ssh-keygen", &["-A", "-f", &root.to_string_lossy()])
            };
            if generated {
                out.ssh_keys_changed = true;
                // SELinux (Fedora) : étiquettes des nouveaux fichiers ; services SSH relancés
                // pour servir les nouvelles clés (aucune session ouverte n'est coupée).
                let _ = run("restorecon", &["-R", "/etc/ssh"]);
                let _ = run("systemctl", &["try-restart", "ssh.service", "sshd.service"]);
            } else if removed > 0 {
                problems.push("ssh-keygen -A a échoué : clés d'hôte SSH absentes".into());
            } else {
                // Pas de serveur SSH installé : rien à régénérer.
                out.message.push_str("pas de serveur SSH ; ");
            }
        } else {
            out.message.push_str("pas de /etc/ssh ; ");
        }
    }
    out.ok = problems.is_empty();
    if out.ok {
        out.message.push_str("identité appliquée");
    } else {
        out.message.push_str(&problems.join(" ; "));
    }
    out
}

fn run_command(prog: &str, args: &[&str]) -> bool {
    for dir in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        let p = Path::new(dir).join(prog);
        if p.is_file() {
            return std::process::Command::new(&p)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        }
    }
    false
}

/// `SetIdentity` : traité dans un fil (la génération des clés prend une ou deux secondes).
pub fn handle(msg: &HostMessage, tx: &SyncSender<GuestMessage>) {
    let HostMessage::SetIdentity {
        hostname,
        machine_id,
        ssh_keys,
    } = msg
    else {
        return;
    };
    let (hostname, machine_id, ssh_keys, tx) =
        (hostname.clone(), *machine_id, *ssh_keys, tx.clone());
    log(
        "INFO",
        &format!("identité du clone : nom d'hôte {hostname}, machine-id {machine_id}, clés SSH {ssh_keys}"),
    );
    let _ = std::thread::Builder::new()
        .name("fv-identity".into())
        .spawn(move || {
            let o = apply(
                Path::new("/"),
                &hostname,
                machine_id,
                ssh_keys,
                true,
                &run_command,
            );
            log(
                if o.ok { "INFO" } else { "WARN" },
                &format!("identité du clone : {}", o.message),
            );
            let _ = tx.send(GuestMessage::IdentityResult {
                ok: o.ok,
                hostname: o.hostname,
                machine_id_changed: o.machine_id_changed,
                ssh_keys_changed: o.ssh_keys_changed,
                message: o.message,
            });
            // Le nom d'hôte a changé : l'hôte relit l'identité de l'agent.
            let _ = tx.send(crate::service::hello());
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn rootfs() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for p in ["etc/ssh", "var/lib/dbus"] {
            fs::create_dir_all(d.path().join(p)).unwrap();
        }
        fs::write(d.path().join("etc/hostname"), "ubuntu-orig\n").unwrap();
        fs::write(
            d.path().join("etc/hosts"),
            "127.0.0.1 localhost\n127.0.1.1 ubuntu-orig ubuntu-orig.local\n# ubuntu-orig reste ici\n::1 ip6-localhost\n",
        )
        .unwrap();
        fs::write(
            d.path().join("etc/machine-id"),
            "0123456789abcdef0123456789abcdef\n",
        )
        .unwrap();
        fs::write(d.path().join("etc/ssh/ssh_host_ed25519_key"), "ancienne").unwrap();
        fs::write(
            d.path().join("etc/ssh/ssh_host_ed25519_key.pub"),
            "ancienne",
        )
        .unwrap();
        fs::write(d.path().join("etc/ssh/sshd_config"), "Port 22\n").unwrap();
        d
    }

    #[test]
    fn noms_d_hote_valides() {
        for ok in ["a", "t16h-copie", "debian-13", "a1"] {
            assert!(valid_hostname(ok), "{ok}");
        }
        for ko in [
            "",
            "-a",
            "a-",
            "A",
            "a_b",
            "a b",
            "a.b",
            &"x".repeat(64),
            "é",
            "a\nb",
        ] {
            assert!(!valid_hostname(ko), "{ko:?}");
        }
    }

    #[test]
    fn hosts_remplace_les_champs_et_garde_le_reste() {
        let src = "127.0.0.1 localhost\n127.0.1.1\told  old.example.com\t# old ici\n10.0.0.1 oldie old2\n::1 ip6-localhost";
        let r = rewrite_hosts(src, "old", "neuf").unwrap();
        assert_eq!(
            r,
            "127.0.0.1 localhost\n127.0.1.1\tneuf  neuf.example.com\t# old ici\n10.0.0.1 oldie old2\n::1 ip6-localhost"
        );
        // Sensible à rien d'autre : casse ignorée, ancien nom absent ou identique : inchangé.
        assert!(rewrite_hosts("127.0.1.1 OLD\n", "old", "neuf")
            .unwrap()
            .contains("neuf"));
        assert_eq!(rewrite_hosts("127.0.0.1 localhost\n", "old", "neuf"), None);
        assert_eq!(rewrite_hosts("127.0.1.1 old\n", "old", "old"), None);
        assert_eq!(rewrite_hosts("127.0.1.1 old\n", "", "x"), None);
        // L'adresse (premier champ) n'est jamais touchée.
        assert_eq!(rewrite_hosts("old localhost\n", "old", "neuf"), None);
    }

    #[test]
    fn identite_complete_sur_un_faux_systeme() {
        let d = rootfs();
        let calls = RefCell::new(Vec::<String>::new());
        let run = |p: &str, a: &[&str]| {
            calls.borrow_mut().push(format!("{p} {}", a.join(" ")));
            if p == "ssh-keygen" {
                // Simule `ssh-keygen -A -f <racine>` : recrée les clés manquantes.
                fs::write(d.path().join("etc/ssh/ssh_host_ed25519_key"), "nouvelle").unwrap();
                fs::write(
                    d.path().join("etc/ssh/ssh_host_ed25519_key.pub"),
                    "nouvelle",
                )
                .unwrap();
            }
            true
        };
        let o = apply(d.path(), "t16h-copie", true, true, false, &run);
        assert!(o.ok, "{o:?}");
        assert!(o.machine_id_changed && o.ssh_keys_changed);
        assert_eq!(o.hostname, "t16h-copie");
        let p = |s: &str| d.path().join(s);
        assert_eq!(
            fs::read_to_string(p("etc/hostname")).unwrap(),
            "t16h-copie\n"
        );
        let hosts = fs::read_to_string(p("etc/hosts")).unwrap();
        assert!(
            hosts.contains("127.0.1.1 t16h-copie t16h-copie.local\n"),
            "{hosts}"
        );
        assert!(
            hosts.contains("# ubuntu-orig reste ici"),
            "commentaire intact"
        );
        let id = fs::read_to_string(p("etc/machine-id")).unwrap();
        assert_eq!(id.trim().len(), 32);
        assert_ne!(id.trim(), "0123456789abcdef0123456789abcdef");
        assert!(id
            .trim()
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()));
        assert_eq!(
            fs::read_link(p("var/lib/dbus/machine-id")).unwrap(),
            Path::new("/etc/machine-id")
        );
        assert_eq!(
            fs::read_to_string(p("etc/ssh/ssh_host_ed25519_key")).unwrap(),
            "nouvelle"
        );
        assert_eq!(
            fs::read_to_string(p("etc/ssh/sshd_config")).unwrap(),
            "Port 22\n",
            "config SSH intacte"
        );
        let calls = calls.borrow();
        assert!(calls[0].starts_with("ssh-keygen -A -f "), "{calls:?}");
        assert!(calls.iter().any(|c| c.starts_with("systemctl try-restart")));
        // Rejeu : même nom d'hôte, /etc/hosts inchangé, nouvel identifiant tout de même.
        let o2 = apply(d.path(), "t16h-copie", false, false, false, &run);
        assert!(o2.ok && !o2.machine_id_changed && !o2.ssh_keys_changed);
        assert_eq!(fs::read_to_string(p("etc/hosts")).unwrap(), hosts);
        assert_eq!(fs::read_to_string(p("etc/machine-id")).unwrap(), id);
    }

    #[test]
    fn refus_et_echecs_sont_signales_sans_toucher_au_reste() {
        let d = rootfs();
        let o = apply(d.path(), "Mauvais Nom", true, true, false, &|_, _| true);
        assert!(!o.ok && o.message.contains("refusé"));
        assert_eq!(
            fs::read_to_string(d.path().join("etc/hostname")).unwrap(),
            "ubuntu-orig\n"
        );
        assert_eq!(
            fs::read_to_string(d.path().join("etc/machine-id")).unwrap(),
            "0123456789abcdef0123456789abcdef\n"
        );
        // ssh-keygen en échec après suppression des anciennes clés : erreur claire.
        let o = apply(d.path(), "bon-nom", false, true, false, &|_, _| false);
        assert!(!o.ok && o.message.contains("ssh-keygen"), "{o:?}");
        assert!(!o.ssh_keys_changed);
        // Sans /etc/ssh ni dbus : ni erreur ni lien créé.
        let vide = tempfile::tempdir().unwrap();
        fs::create_dir_all(vide.path().join("etc")).unwrap();
        let o = apply(vide.path(), "bon-nom", true, true, false, &|_, _| true);
        assert!(o.ok && o.machine_id_changed && !o.ssh_keys_changed, "{o:?}");
        assert!(!vide.path().join("var/lib/dbus").exists());
    }

    #[test]
    fn identifiants_de_machine_differents() {
        let a = new_machine_id().unwrap();
        let b = new_machine_id().unwrap();
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
    }
}
