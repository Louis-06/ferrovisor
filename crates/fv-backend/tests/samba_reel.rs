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

/// À la fin du test (même en échec), arrête les assistants Samba (`samba-dcerpcd`, `rpcd_*`) que
/// `smbd` a lancés pour le dossier temporaire du test, puis vérifie qu'il n'en reste aucun : sans
/// cela ils survivent (parent 1) et s'accumulent à chaque `cargo test`. Déclaré après le dossier
/// temporaire, il est détruit avant lui.
struct ReapGuard(std::path::PathBuf);

impl ReapGuard {
    fn new(conf: std::path::PathBuf) -> Self {
        Self(conf)
    }
}

impl Drop for ReapGuard {
    fn drop(&mut self) {
        let r = fv_net::smbreap::reap_share_processes(&self.0, std::time::Duration::from_secs(5));
        eprintln!("processus Samba arrêtés en fin de test : {r:?}");
        let left = fv_net::smbreap::find_share_processes(&self.0);
        if !std::thread::panicking() {
            assert!(left.is_empty(), "processus Samba restants : {left:?}");
        }
    }
}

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
    smbclient_share("Mac", port, conf, user_pw, cmd, extra)
}

fn smbclient_share(
    share: &str,
    port: u16,
    conf: &Path,
    user_pw: &str,
    cmd: &str,
    extra: &[&str],
) -> (bool, String) {
    let out = Command::new(SMBCLIENT)
        .current_dir(conf.parent().unwrap())
        .args([
            &format!("//127.0.0.1/{share}"),
            "-p",
            &port.to_string(),
            "-s",
        ])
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
        letter: None,
    };
    let (launch, creds) =
        sharing::prepare(&bundle, std::slice::from_ref(&folder), &tools).expect("prepare");
    let layout = ShareLayout::new(&bundle);
    let _reap = ReapGuard::new(layout.conf());
    assert!(
        launch.smbd_command.contains("-s"),
        "{}",
        launch.smbd_command
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // Même découpage que le moteur (`fv_net::nat::split_command`, lancement direct sans shell) de la
    // ligne exacte du partage, chemins avec espaces et virgules compris.
    let argv = fv_net::nat::split_command(&launch.smbd_command).expect("ligne de commande");
    assert_eq!(
        argv,
        vec![
            tools.smbd.to_string_lossy().into_owned(),
            "-l".into(),
            layout.logs().to_string_lossy().into_owned(),
            "-s".into(),
            layout.conf().to_string_lossy().into_owned(),
        ]
    );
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
        letter: None,
        ..folder
    };
    sharing::write_conf(&bundle, std::slice::from_ref(&ro), &creds.user).unwrap();
    let (success, text) = smbclient(port, &client_conf, &ok, "put dl.txt interdit.txt", &[]);
    assert!(!success || text.contains("ACCESS_DENIED"), "{text}");
    assert!(!shared.join("interdit.txt").exists());
}

/// Partage de transfert (phase 4a) : présent sans dossier partagé, lisible avec le compte de la
/// VM, en lecture seule, invisible dans la liste des partages.
#[test]
fn partage_de_transfert_en_lecture_seule() {
    let Some(tools) = SambaTools::locate() else {
        eprintln!("Samba absent : test réel ignoré");
        return;
    };
    if !Path::new(SMBCLIENT).is_file() {
        eprintln!("smbclient absent : test réel ignoré");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bundle = VmBundle::at(dir.path().join("t.fvm"));
    // Aucun dossier partagé : le transfert existe quand même.
    let (_, creds) = sharing::prepare(&bundle, &[], &tools).expect("prepare");
    let layout = ShareLayout::new(&bundle);
    let _reap = ReapGuard::new(layout.conf());
    let conf = fs::read_to_string(layout.conf()).unwrap();
    assert!(conf.contains("[FerrovisorTransfer]") && !conf.contains("[Mac]"));

    // Un dépôt cloné : un fichier et un dossier.
    let src = dir.path().join("source");
    fs::create_dir_all(src.join("Dossier/sous")).unwrap();
    fs::write(src.join("note é.txt"), "contenu\n").unwrap();
    fs::write(src.join("Dossier/sous/b.txt"), "profond\n").unwrap();
    let ticket = fv_backend::transfer::prepare_drop(
        &bundle,
        &[
            format!("file://{}", src.join("note é.txt").display()),
            src.join("Dossier").display().to_string(),
        ],
    )
    .unwrap();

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
    let sign = ["--client-protection=sign"];
    let share = |cmd: &str, user: &str| {
        smbclient_share("FerrovisorTransfer", port, &client_conf, user, cmd, &sign)
    };

    // Lecture : liste du dépôt et téléchargement d'un fichier et d'un fichier de sous-dossier.
    let cmd = format!(
        "ls {id}\\*; get \"{id}\\note é.txt\" lu.txt; get {id}\\Dossier\\sous\\b.txt lu2.txt",
        id = ticket.id
    );
    let (success, text) = share(&cmd, &ok);
    assert!(success, "{text}");
    assert!(text.contains("Dossier") && text.contains("note"), "{text}");
    assert_eq!(
        fs::read_to_string(dir.path().join("lu.txt")).unwrap(),
        "contenu\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("lu2.txt")).unwrap(),
        "profond\n"
    );

    // Écriture, création de dossier, suppression et renommage : refusés, rien ne change.
    let transfer = layout.transfer_dir();
    let before: Vec<_> = fs::read_dir(&transfer)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    for cmd in [
        format!("put lu.txt {}\\intrus.txt", ticket.id),
        "put lu.txt racine.txt".to_string(),
        "mkdir nouveau".to_string(),
        format!("del \"{}\\note é.txt\"", ticket.id),
        format!("rename {id}\\Dossier {id}\\Autre", id = ticket.id),
    ] {
        let (success, text) = share(&cmd, &ok);
        assert!(
            !success || text.contains("ACCESS_DENIED") || text.contains("NT_STATUS"),
            "{cmd} : {text}"
        );
    }
    let after: Vec<_> = fs::read_dir(&transfer)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(before, after);
    assert!(!transfer.join("racine.txt").exists() && !transfer.join("nouveau").exists());
    assert!(!transfer.join(&ticket.id).join("intrus.txt").exists());
    assert!(transfer.join(&ticket.id).join("note é.txt").is_file());
    assert!(transfer.join(&ticket.id).join("Dossier").is_dir());

    // Mauvais mot de passe : refusé.
    let (success, text) = share("ls", &format!("{}%faux", creds.user));
    assert!(!success && text.contains("LOGON_FAILURE"), "{text}");

    // Invisible dans la liste des partages (browseable = no).
    let out = Command::new(SMBCLIENT)
        .args(["-L", "127.0.0.1", "-p", &port.to_string(), "-s"])
        .arg(&client_conf)
        .args(["-U", &ok])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{listing}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!listing.contains("FerrovisorTransfer"), "{listing}");
}

/// Boîte d'envoi (phase 4b) : écriture autorisée (fichier, dossier, noms Unicode) avec le compte de
/// la VM, livraison côté hôte par déplacement, partage invisible, transfert toujours en lecture
/// seule et partage [Mac] toujours fonctionnel.
#[test]
fn boite_d_envoi_en_ecriture() {
    let Some(tools) = SambaTools::locate() else {
        eprintln!("Samba absent : test réel ignoré");
        return;
    };
    if !Path::new(SMBCLIENT).is_file() {
        eprintln!("smbclient absent : test réel ignoré");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bundle = VmBundle::at(dir.path().join("o.fvm"));
    let shared = dir.path().join("partage");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("bonjour.txt"), "salut\n").unwrap();
    let folder = SharedFolder {
        name: "Mac".into(),
        path: shared.clone(),
        read_only: false,
        letter: None,
    };
    let (_, creds) =
        sharing::prepare(&bundle, std::slice::from_ref(&folder), &tools).expect("prepare");
    let layout = ShareLayout::new(&bundle);
    let _reap = ReapGuard::new(layout.conf());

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
    let sign = ["--client-protection=sign"];
    let on = |share: &str, cmd: &str, user: &str| {
        smbclient_share(share, port, &client_conf, user, cmd, &sign)
    };

    // L'agent crée `<id>\` puis y copie un fichier Unicode, un dossier et son contenu.
    let id = "0123456789abcdef";
    fs::write(dir.path().join("src.txt"), "contenu é\n").unwrap();
    fs::write(dir.path().join("src.bin"), vec![9u8; 300_000]).unwrap();
    let cmd = format!(
        "mkdir {id}; put src.txt \"{id}\\note été 日本.txt\"; mkdir {id}\\Dossier; \
         mkdir {id}\\Dossier\\sous; put src.bin {id}\\Dossier\\sous\\gros.bin"
    );
    let (success, text) = on("FerrovisorOutbox", &cmd, &ok);
    assert!(success, "{text}");
    let export = layout.outbox_dir().join(id);
    assert!(export.join("note été 日本.txt").is_file(), "{text}");
    assert_eq!(
        fs::read(export.join("Dossier/sous/gros.bin"))
            .unwrap()
            .len(),
        300_000
    );

    // L'hôte livre les éléments (déplacement) dans un dossier du Mac.
    let dest = dir.path().join("Bureau");
    let names = vec!["note été 日本.txt".to_string(), "Dossier".to_string()];
    let out = fv_backend::transfer::deliver_in(&layout.outbox_dir(), id, &names, &dest).unwrap();
    assert_eq!(fs::read_to_string(&out[0]).unwrap(), "contenu é\n");
    assert_eq!(
        fs::read(out[1].join("sous/gros.bin")).unwrap(),
        vec![9u8; 300_000]
    );
    fv_backend::transfer::remove_drop(&layout.outbox_dir(), id).unwrap();
    assert!(!export.exists());

    // Le partage est protégé : mauvais mot de passe refusé, invisible dans la liste.
    let (success, text) = on("FerrovisorOutbox", "ls", &format!("{}%faux", creds.user));
    assert!(!success && text.contains("LOGON_FAILURE"), "{text}");
    let out = Command::new(SMBCLIENT)
        .args(["-L", "127.0.0.1", "-p", &port.to_string(), "-s"])
        .arg(&client_conf)
        .args(["-U", &ok])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{listing}");
    assert!(!listing.contains("FerrovisorOutbox"), "{listing}");

    // Le transfert reste en lecture seule et le partage [Mac] (Z:) fonctionne toujours.
    let (success, text) = on("FerrovisorTransfer", "put src.txt interdit.txt", &ok);
    assert!(!success || text.contains("ACCESS_DENIED"), "{text}");
    assert!(!layout.transfer_dir().join("interdit.txt").exists());
    let (success, text) = on(
        "Mac",
        "ls; get bonjour.txt lu.txt; put src.txt ecrit.txt",
        &ok,
    );
    assert!(success && text.contains("bonjour.txt"), "{text}");
    assert!(shared.join("ecrit.txt").is_file());
    assert_eq!(
        fs::read_to_string(dir.path().join("lu.txt")).unwrap(),
        "salut\n"
    );
}
