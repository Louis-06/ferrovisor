//! Ligne de commande d'un processus (`sysctl kern.procargs2`) : remplace `ps -p <pid> -o args=`.

/// Ligne de commande décodée d'un processus : chemin de l'exécutable (celui de l'`exec`, pas
/// `argv[0]`) et arguments séparés, `argv[0]` compris.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcCmd {
    pub exe: String,
    pub argv: Vec<String>,
}

/// Décode le tampon de `KERN_PROCARGS2` : `argc` (entier natif), chemin de l'exécutable, zéros de
/// remplissage, puis `argc` arguments terminés par un zéro (l'environnement qui suit est ignoré).
/// `None` si le tampon est incohérent ou vide.
pub fn parse_procargv(buf: &[u8]) -> Option<ProcCmd> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    if !(1..=4096).contains(&argc) {
        return None;
    }
    let rest = &buf[4..];
    // Chemin de l'exécutable, puis les NUL de remplissage.
    let exec_end = rest.iter().position(|&b| b == 0)?;
    let exe = String::from_utf8_lossy(&rest[..exec_end]).into_owned();
    let mut p = exec_end;
    while p < rest.len() && rest[p] == 0 {
        p += 1;
    }
    let mut args: Vec<String> = Vec::new();
    for _ in 0..argc {
        let tail = rest.get(p..).filter(|t| !t.is_empty());
        let Some(tail) = tail else { break };
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        args.push(String::from_utf8_lossy(&tail[..end]).into_owned());
        p += end + 1;
        if p > rest.len() {
            break;
        }
    }
    (!args.join(" ").trim().is_empty()).then_some(ProcCmd { exe, argv: args })
}

/// Comme [`parse_procargv`], arguments joints par une espace (comme `ps`).
pub fn parse_procargs(buf: &[u8]) -> Option<String> {
    parse_procargv(buf).map(|c| c.argv.join(" "))
}

/// Tampon brut `KERN_PROCARGS2` du processus `pid` (macOS seulement).
#[cfg(target_os = "macos")]
fn procargs_buffer(pid: i32) -> Option<Vec<u8>> {
    if pid <= 0 {
        return None;
    }
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: premier appel sans tampon : le noyau renvoie la taille nécessaire.
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 || size == 0 || size > (16 << 20) {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` fait `size` octets ; le noyau écrit au plus `size` et met à jour `size`.
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

/// Ligne de commande du processus `pid` (arguments séparés par des espaces). `None` s'il n'existe
/// plus ou n'est pas lisible (processus d'un autre utilisateur, par exemple).
pub fn process_args(pid: i32) -> Option<String> {
    process_cmd(pid).map(|c| c.argv.join(" "))
}

/// Exécutable et arguments séparés du processus `pid`. `None` s'il n'existe plus ou n'est pas
/// lisible.
pub fn process_cmd(pid: i32) -> Option<ProcCmd> {
    #[cfg(target_os = "macos")]
    {
        parse_procargv(&procargs_buffer(pid)?)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

/// Identifiants de tous les processus visibles (`proc_listallpids`). Vide hors macOS.
pub fn list_pids() -> Vec<i32> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: premier appel sans tampon : renvoie la taille nécessaire en octets.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Vec::new();
        }
        // Marge : de nouveaux processus peuvent apparaître entre les deux appels.
        let cap = n as usize + 64;
        let mut pids = vec![0i32; cap];
        // SAFETY: `pids` offre `cap * 4` octets ; le noyau écrit au plus cette taille.
        let got = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (cap * std::mem::size_of::<i32>()) as libc::c_int,
            )
        };
        if got <= 0 {
            return Vec::new();
        }
        pids.truncate((got as usize).min(cap));
        pids.retain(|&p| p > 0);
        pids
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forge(argc: i32, exec: &str, args: &[&str], env: &[&str]) -> Vec<u8> {
        let mut b = argc.to_ne_bytes().to_vec();
        b.extend(exec.as_bytes());
        b.extend([0, 0, 0]); // remplissage
        for a in args.iter().chain(env) {
            b.extend(a.as_bytes());
            b.push(0);
        }
        b
    }

    #[test]
    fn decode_les_arguments_sans_l_environnement() {
        let b = forge(
            3,
            "/bin/sh",
            &["/bin/sh", "-c", "sleep 30"],
            &["PATH=/usr/bin", "HOME=/x"],
        );
        assert_eq!(parse_procargs(&b).as_deref(), Some("/bin/sh -c sleep 30"));
        let b = forge(1, "/opt/cloudflared", &["cloudflared"], &["A=b"]);
        assert_eq!(parse_procargs(&b).as_deref(), Some("cloudflared"));
    }

    #[test]
    fn tampons_incoherents_sans_panique() {
        assert_eq!(parse_procargs(&[]), None);
        assert_eq!(parse_procargs(&[1, 0]), None);
        assert_eq!(parse_procargs(&forge(0, "/x", &[], &[])), None);
        assert_eq!(parse_procargs(&forge(-5, "/x", &["x"], &[])), None);
        assert_eq!(parse_procargs(&forge(99999, "/x", &["x"], &[])), None);
        // argc plus grand que les arguments présents : on rend ce qui existe.
        let b = forge(5, "/x", &["x", "y"], &[]);
        assert_eq!(parse_procargs(&b).as_deref(), Some("x y"));
        // Tronqué au milieu d'un argument.
        let mut b = forge(2, "/x", &["x", "argument"], &[]);
        b.truncate(b.len() - 4);
        assert!(parse_procargs(&b).is_some());
        // Sans NUL après le chemin.
        let mut b = 1i32.to_ne_bytes().to_vec();
        b.extend(b"/sans-nul");
        assert_eq!(parse_procargs(&b), None);
    }

    #[test]
    fn decode_structure_exe_et_arguments() {
        let b = forge(
            3,
            "/opt/x/samba-dcerpcd",
            &[
                "/opt/x/samba-dcerpcd",
                "--configfile=/a b/smb.conf",
                "--np-helper",
            ],
            &["PATH=/usr/bin"],
        );
        let c = parse_procargv(&b).unwrap();
        assert_eq!(c.exe, "/opt/x/samba-dcerpcd");
        assert_eq!(
            c.argv,
            [
                "/opt/x/samba-dcerpcd",
                "--configfile=/a b/smb.conf",
                "--np-helper"
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn liste_des_processus_contient_le_notre() {
        let me = std::process::id() as i32;
        assert!(list_pids().contains(&me));
        let c = process_cmd(me).unwrap();
        assert!(!c.exe.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn processus_courant_et_inexistant() {
        let me = std::process::id() as i32;
        let a = process_args(me).expect("notre propre ligne de commande");
        assert!(!a.is_empty());
        assert_eq!(process_args(0), None);
        assert_eq!(process_args(-1), None);
        // Un PID très improbable.
        assert_eq!(process_args(i32::MAX - 7), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn enfant_lance_avec_des_arguments() {
        let mut c = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let a = process_args(c.id() as i32);
        let _ = c.kill();
        let _ = c.wait();
        assert_eq!(a.as_deref(), Some("/bin/sleep 30"));
    }
}
