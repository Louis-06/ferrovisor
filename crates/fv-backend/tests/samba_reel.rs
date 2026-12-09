//! Test réel du partage Samba : relais TCP local → `smbd` en mode inetd (comme `guestfwd`),
//! puis `smbclient` avec signature. Ignoré (avec un message) si Samba n'est pas installé.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use fv_backend::sharing::{self, SambaTools, ShareLayout};
use fv_config::{SharedFolder, VmBundle};

const SMBCLIENT: &str = "/opt/homebrew/bin/smbclient";

/// Relaie chaque connexion vers un `smbd` dont stdin/stdout est la socket, dans sa propre
/// session (comme libslirp : `setsid`).
fn serve(listener: TcpListener, smbd_cmd: Vec<String>) {
    for conn in listener.incoming() {
        let Ok(conn): Result<TcpStream, _> = conn else {
            return;
        };
        let fd: OwnedFd = conn.into();
        let out = fd.try_clone().expect("dup");
        let mut cmd = Command::new(&smbd_cmd[0]);
        cmd.args(&smbd_cmd[1..])
            .stdin(Stdio::from(fd))
            .stdout(Stdio::from(out))
            .stderr(Stdio::null());
        // SAFETY: setsid est async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        if let Ok(mut child) = cmd.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

fn smbclient(port: u16, conf: &Path, user_pw: &str, cmd: &str, extra: &[&str]) -> (bool, String) {
    let out = Command::new(SMBCLIENT)
        .current_dir(conf.parent().unwrap())
        .args(["//127.0.0.1/Mac", "-p", &port.to_string(), "-s"])
        .arg(conf)
        .args(extra)
        .args(["-U", user_pw, "-c", cmd])
        .output()
        .expect("smbclient");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn smbd_via_relais_avec_signature() {
    let Some(tools) = SambaTools::locate() else {
        eprintln!("Samba absent : test réel ignoré");
        return;
    };
    if !Path::new(SMBCLIENT).is_file() {
        eprintln!("smbclient absent : test réel ignoré");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bundle = VmBundle::at(dir.path().join("vm test.fvm"));
    // Dossier de test (jamais le dossier personnel), avec espace et virgule.
    let shared = dir.path().join("dossier partagé, test");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("bonjour.txt"), "salut\n").unwrap();
    let folder = SharedFolder {
        name: "Mac".into(),
        path: shared.clone(),
        read_only: false,
    };
    let (launch, creds) = sharing::prepare(&bundle, &folder, &tools).expect("prepare");
    let layout = ShareLayout::new(&bundle);
    assert!(
        launch.smbd_command.contains("-s"),
        "{}",
        launch.smbd_command
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let argv = vec![
        tools.smbd.to_string_lossy().into_owned(),
        "-l".into(),
        layout.logs().to_string_lossy().into_owned(),
        "-s".into(),
        layout.conf().to_string_lossy().into_owned(),
    ];
    std::thread::spawn(move || serve(listener, argv));

    let client_conf = dir.path().join("client.conf");
    fs::write(&client_conf, "[global]\nclient min protocol = SMB2\n").unwrap();
    let ok = format!("{}%{}", creds.user, creds.password);

    // Liste + lecture + écriture + dossier (régression « mkdir refusé » de Samba 4.25/macOS).
    let (success, text) = smbclient(
        port,
        &client_conf,
        &ok,
        "ls; get bonjour.txt dl.txt; mkdir sous; put dl.txt sous/copie.txt; ls sous",
        &["--client-protection=sign"],
    );
    assert!(success, "{text}");
    assert!(text.contains("bonjour.txt"), "{text}");
    assert!(shared.join("sous/copie.txt").is_file(), "{text}");

    // Signature effective même si le client ne l'exige pas (le serveur l'impose).
    let out = Command::new(SMBCLIENT)
        .args(["//127.0.0.1/Mac", "-p", &port.to_string(), "-s"])
        .arg(&client_conf)
        .args([
            "--option=client signing=off",
            "-d",
            "10",
            "-U",
            &ok,
            "-c",
            "ls",
        ])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{all}");
    assert!(all.contains("signed SMB2 message"), "signature absente");

    // Mauvais mot de passe et accès invité refusés.
    let (success, text) = smbclient(
        port,
        &client_conf,
        &format!("{}%faux", creds.user),
        "ls",
        &[],
    );
    assert!(!success && text.contains("LOGON_FAILURE"), "{text}");
    let out = Command::new(SMBCLIENT)
        .args(["//127.0.0.1/Mac", "-p", &port.to_string(), "-N", "-s"])
        .arg(&client_conf)
        .args(["-c", "ls"])
        .output()
        .unwrap();
    assert!(!out.status.success());

    // Lecture seule : régénérer smb.conf suffit (smbd relit la config à chaque connexion).
    let ro = SharedFolder {
        read_only: true,
        ..folder
    };
    sharing::write_conf(&bundle, &ro, &creds.user).unwrap();
    let (success, text) = smbclient(port, &client_conf, &ok, "put dl.txt interdit.txt", &[]);
    assert!(!success || text.contains("ACCESS_DENIED"), "{text}");
    assert!(!shared.join("interdit.txt").exists());
}
