//! Essais croisés avec un client SMB indépendant (`smbclient` de Samba, s'il est installé) : il
//! sert d'oracle pour la négociation 3.x, NTLMv2, la signature (AES-CMAC et AES-GMAC) et les
//! commandes de fichiers. Ignoré proprement quand `smbclient` est absent.

use std::fs;
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PW: &str = "Zyxwvu9876543210abcdefgh";

fn smbclient() -> Option<PathBuf> {
    ["/opt/homebrew/bin/smbclient", "/usr/local/bin/smbclient"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

struct Inetd {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Inetd {
    /// Écoute sur la boucle locale ; chaque connexion lance `fv-smbd` avec la socket pour entrée et sortie.
    fn start(conf: &Path, gmac: bool) -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        let conf = conf.to_path_buf();
        let handle = std::thread::spawn(move || {
            let mut kids = Vec::new();
            while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                match l.accept() {
                    Ok((c, _)) => {
                        c.set_nonblocking(false).unwrap();
                        let fd: OwnedFd = c.into();
                        let fd2 = fd.try_clone().unwrap();
                        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fv-smbd"));
                        cmd.arg("--config")
                            .arg(&conf)
                            .stdin(Stdio::from(fd))
                            .stdout(Stdio::from(fd2));
                        if gmac {
                            cmd.env("FV_SMBD_SIGNING", "gmac");
                        }
                        kids.push(cmd.spawn().unwrap());
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                }
            }
            for mut k in kids {
                let _ = k.kill();
                let _ = k.wait();
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for Inetd {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run(
    port: u16,
    share: &str,
    user: &str,
    pw: &str,
    extra: &[&str],
    cmds: &str,
    cwd: &Path,
) -> (bool, String) {
    let out = Command::new(smbclient().unwrap())
        .current_dir(cwd)
        .args(["-s", "/dev/null", "-p", &port.to_string()])
        .arg(format!("//127.0.0.1/{share}"))
        .args(["-U", &format!("{user}%{pw}")])
        .args(extra)
        .args(["-c", cmds])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn setup() -> Option<(tempfile::TempDir, PathBuf, PathBuf)> {
    smbclient()?;
    let d = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(d.path()).unwrap();
    let share = root.join("share");
    let transfer = root.join("transfer");
    fs::create_dir_all(&share).unwrap();
    fs::create_dir_all(&transfer).unwrap();
    fs::write(root.join("pw"), PW).unwrap();
    let conf = root.join("conf.json");
    fs::write(
        &conf,
        format!(
            r#"{{"user":"louis","password_file":"{}","shares":[{{"name":"Mac","path":"{}"}},{{"name":"FerrovisorTransfer","path":"{}","read_only":true,"hidden":true}}]}}"#,
            root.join("pw").display(),
            share.display(),
            transfer.display()
        ),
    )
    .unwrap();
    Some((d, root, conf))
}

fn sha(p: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(fs::read(p).unwrap());
    format!("{:x}", h.finalize())
}

fn scenario(gmac: bool, extra: &[&str]) {
    let Some((_d, root, conf)) = setup() else {
        eprintln!("smbclient absent : essai ignoré");
        return;
    };
    let inetd = Inetd::start(&conf, gmac);
    let share = root.join("share");
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let mut data = vec![0u8; 24 * 1024 * 1024 + 17];
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for b in data.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    fs::write(work.join("grand.bin"), &data).unwrap();
    fs::write(work.join("petit.txt"), "bonjour é").unwrap();
    let (ok, out) = run(
        inetd.port,
        "Mac",
        "louis",
        PW,
        extra,
        "put grand.bin grand.bin; put petit.txt petit.txt; mkdir dos; put petit.txt dos\\p.txt; rename petit.txt autre.txt; \
         ls; get grand.bin retour.bin; rm dos\\p.txt; rmdir dos; ls",
        &work,
    );
    assert!(ok, "smbclient a échoué :\n{out}");
    assert_eq!(sha(&work.join("retour.bin")), sha(&work.join("grand.bin")));
    assert_eq!(sha(&share.join("grand.bin")), sha(&work.join("grand.bin")));
    assert!(share.join("autre.txt").exists());
    assert!(!share.join("petit.txt").exists());
    assert!(!share.join("dos").exists(), "{out}");
}

#[test]
fn smbclient_3_1_1_cmac() {
    scenario(false, &[]);
}

#[test]
fn smbclient_3_1_1_gmac() {
    scenario(true, &[]);
}

#[test]
fn smbclient_3_0_2() {
    scenario(false, &["--option=client max protocol=SMB3_02"]);
}

#[test]
fn smbclient_3_0() {
    scenario(false, &["--option=client max protocol=SMB3_00"]);
}

#[test]
fn smbclient_refus_et_liste() {
    let Some((_d, root, conf)) = setup() else {
        return;
    };
    let inetd = Inetd::start(&conf, false);
    let (ok, out) = run(inetd.port, "Mac", "louis", "mauvais", &[], "ls", &root);
    assert!(!ok && out.contains("LOGON_FAILURE"), "{out}");
    let (ok, out) = run(inetd.port, "Mac", "inconnu", PW, &[], "ls", &root);
    assert!(!ok && out.contains("LOGON_FAILURE"), "{out}");
    // Anonyme.
    let o = Command::new(smbclient().unwrap())
        .args([
            "-s",
            "/dev/null",
            "-p",
            &inetd.port.to_string(),
            "-N",
            "//127.0.0.1/Mac",
            "-c",
            "ls",
        ])
        .output()
        .unwrap();
    assert!(!o.status.success());
    // Liste des partages (srvsvc) : « Mac » visible, le partage de transfert caché.
    let o = Command::new(smbclient().unwrap())
        .args([
            "-s",
            "/dev/null",
            "-p",
            &inetd.port.to_string(),
            "-L",
            "127.0.0.1",
            "-U",
            &format!("louis%{PW}"),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("Mac") && text.contains("IPC$"), "{text}");
    assert!(!text.contains("FerrovisorTransfer"), "{text}");
    // Partage de transfert en lecture seule.
    fs::write(root.join("transfer/t.txt"), "t").unwrap();
    let (ok, out) = run(
        inetd.port,
        "FerrovisorTransfer",
        "louis",
        PW,
        &[],
        "put pw n.txt; mkdir d",
        &root,
    );
    assert!(!ok || out.contains("ACCESS_DENIED"), "{out}");
    assert!(!root.join("transfer/n.txt").exists());
    assert!(!root.join("transfer/d").exists());
}
