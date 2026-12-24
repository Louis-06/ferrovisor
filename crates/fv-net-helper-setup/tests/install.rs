//! Essais de l'installateur dans un dossier temporaire, avec l'identité de l'utilisateur courant
//! et un faux `launchctl` : on ne peut pas (et on ne doit pas) installer en root ici.

use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fv_net_helper_setup::fsops::mode_and_owner;
use fv_net_helper_setup::macho::forge::{good_helper, macho};
use fv_net_helper_setup::plan::Layout;
use fv_net_helper_setup::run::{install, uninstall, InstallOpts, Sys};

struct Fake {
    calls: Vec<String>,
    version: String,
    old_version: Option<String>,
    sock: PathBuf,
    listener: Option<UnixListener>,
    bootstrap_ok: bool,
    selftest_ok: bool,
    selftest_args: Option<(u32, u32)>,
    bin_dst: PathBuf,
}

impl Sys for Fake {
    fn launchctl(&mut self, args: &[&str]) -> std::io::Result<bool> {
        self.calls.push(format!("launchctl {}", args.join(" ")));
        if args[0] == "bootstrap" {
            if !self.bootstrap_ok {
                return Ok(false);
            }
            std::fs::create_dir_all(self.sock.parent().unwrap())?;
            self.listener = Some(UnixListener::bind(&self.sock)?);
        }
        Ok(true)
    }
    fn codesign_adhoc(&mut self, path: &Path) -> bool {
        self.calls.push(format!(
            "codesign {}",
            path.file_name().unwrap().to_string_lossy()
        ));
        true
    }
    fn exec_capture(&mut self, path: &Path, args: &[&str]) -> std::io::Result<(bool, String)> {
        self.calls.push(format!(
            "exec {} {}",
            path.file_name().unwrap().to_string_lossy(),
            args.join(" ")
        ));
        if path == self.bin_dst {
            return Ok(match &self.old_version {
                Some(v) => (true, v.clone()),
                None => (false, String::new()),
            });
        }
        Ok((true, self.version.clone()))
    }
    fn selftest(&mut self, _path: &Path, uid: u32, gid: u32) -> std::io::Result<(bool, String)> {
        self.selftest_args = Some((uid, gid));
        self.calls.push("selftest".into());
        Ok((
            self.selftest_ok,
            "assistant réseau prêt : version 0.1.0, bac à sable actif".into(),
        ))
    }
    fn sleep(&mut self, _d: Duration) {}
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    layout: Layout,
    owner: (u32, u32),
    uid: u32,
    src: PathBuf,
}

fn env() -> Env {
    // Chemin court : un socket Unix est limité à 104 octets.
    let dir = tempfile::Builder::new()
        .prefix("fvs")
        .tempdir_in("/tmp")
        .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for d in [
        "Library",
        "Library/Logs",
        "var",
        "var/run",
        "var/root",
        "src",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let layout = Layout {
        label: "io.github.ferrovisor.net-helper".into(),
        bin_dst: root.join("Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper"),
        plist_dst: root.join("Library/LaunchDaemons/io.github.ferrovisor.net-helper.plist"),
        tools_dir: root.join("Library/PrivilegedHelperTools"),
        log_dir: root.join("Library/Logs/Ferrovisor"),
        sock_dir: root.join("var/run/ferrovisor-net"),
        sock: root.join("var/run/ferrovisor-net/net-helper.sock"),
        stage_parent: root.join("var/root"),
    };
    std::fs::create_dir_all(&layout.tools_dir).unwrap();
    std::fs::create_dir_all(root.join("Library/LaunchDaemons")).unwrap();
    // SAFETY: lectures sans effet de bord.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let src = root.join("src/fv-net-helper");
    std::fs::write(&src, good_helper()).unwrap();
    Env {
        _dir: dir,
        root,
        layout,
        owner: (uid, gid),
        uid,
        src,
    }
}

fn fake(e: &Env) -> Fake {
    Fake {
        calls: Vec::new(),
        version: "0.1.0".into(),
        old_version: None,
        sock: e.layout.sock.clone(),
        listener: None,
        bootstrap_ok: true,
        selftest_ok: true,
        selftest_args: None,
        bin_dst: e.layout.bin_dst.clone(),
    }
}

/// Un programme signé avec la protection renforcée, comme le `fv-netd` de l'app.
fn signed_netd(root: &std::path::Path) -> PathBuf {
    let p = root.join("src/fv-netd");
    if !p.exists() {
        for (tool, args) in [
            (
                "/usr/bin/lipo",
                vec!["/bin/echo", "-thin", "arm64e", "-output"],
            ),
            (
                "/usr/bin/codesign",
                vec!["--force", "--options", "runtime", "-s", "-"],
            ),
        ] {
            let o = std::process::Command::new(tool)
                .args(args)
                .arg(&p)
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
        }
    }
    p
}

fn opts(e: &Env) -> InstallOpts {
    InstallOpts {
        binary: e.src.clone(),
        client: signed_netd(&e.root),
        uid: e.uid,
        no_sandbox: false,
        dry_run: false,
    }
}

fn run_install(e: &Env, f: &mut Fake, o: &InstallOpts) -> (Result<(), String>, String) {
    let mut out = Vec::new();
    let r = install(&e.layout, e.owner, o, f, &mut out, false);
    (r, String::from_utf8(out).unwrap())
}

fn stage_leftovers(e: &Env) -> usize {
    std::fs::read_dir(&e.layout.stage_parent).unwrap().count()
}

#[test]
fn installation_complete() {
    let e = env();
    let mut f = fake(&e);
    let (r, out) = run_install(&e, &mut f, &opts(&e));
    r.unwrap();
    // Binaire identique à la source, mode 755 ; plist en 644 ; propriétaire = celui demandé.
    assert_eq!(std::fs::read(&e.layout.bin_dst).unwrap(), good_helper());
    let (m, u, g) = mode_and_owner(&e.layout.bin_dst).unwrap();
    assert_eq!((m, u, g), (0o755, e.owner.0, e.owner.1));
    let (m, _, _) = mode_and_owner(&e.layout.plist_dst).unwrap();
    assert_eq!(m, 0o644);
    let plist = std::fs::read_to_string(&e.layout.plist_dst).unwrap();
    assert!(plist.contains(&format!("<string>{}</string>", e.layout.bin_dst.display())));
    assert!(plist.contains(&format!("<string>{}</string>", e.uid)));
    assert!(!plist.contains("--no-sandbox"));
    let netd = std::fs::read(signed_netd(&e.root)).unwrap();
    let hash = fv_net_proto::codeid::cdhash_of_macho(&netd).unwrap();
    assert!(plist.contains(&format!(
        "<string>--client</string>\n        <string>{hash}</string>"
    )));
    let (m, _, _) = mode_and_owner(&e.layout.log_dir).unwrap();
    assert_eq!(m, 0o755);
    // Aucun reste : dossier de travail supprimé, pas de fichier temporaire.
    assert_eq!(stage_leftovers(&e), 0);
    let tools: Vec<_> = std::fs::read_dir(&e.layout.tools_dir).unwrap().collect();
    assert_eq!(tools.len(), 1);
    // Ordre des appels : version de la copie, signature, arrêt de l'ancien, démarrage, essai.
    let ordre: Vec<&str> = f.calls.iter().map(String::as_str).collect();
    let pos = |p: &str| {
        ordre
            .iter()
            .position(|c| c.starts_with(p))
            .unwrap_or_else(|| panic!("{p} absent : {ordre:?}"))
    };
    assert!(pos("exec helper --version") < pos("codesign"));
    assert!(pos("codesign") < pos("launchctl bootout"));
    assert!(pos("launchctl bootout") < pos("launchctl bootstrap system"));
    assert!(pos("launchctl bootstrap system") < pos("launchctl kickstart -k system/io.github"));
    assert!(pos("launchctl kickstart") < pos("selftest"));
    assert_eq!(f.selftest_args, Some((e.uid, e.owner.1)));
    assert!(
        out.contains("Assistant réseau installé : version 0.1.0"),
        "{out}"
    );
    assert!(out.contains("assistant réseau prêt"));
    assert!(out.contains("Journal : "));
}

#[test]
fn mise_a_jour_annonce_les_deux_versions_et_no_sandbox() {
    let e = env();
    let mut f = fake(&e);
    // Installation initiale, puis mise à jour.
    run_install(&e, &mut f, &opts(&e)).0.unwrap();
    drop(f.listener.take());
    let _ = std::fs::remove_file(&e.layout.sock);
    f.old_version = Some("0.0.9".into());
    let mut o = opts(&e);
    o.no_sandbox = true;
    let (r, out) = run_install(&e, &mut f, &o);
    r.unwrap();
    assert!(out.contains("mis à jour : 0.0.9 -> 0.1.0"), "{out}");
    assert!(out.contains("SANS bac à sable"));
    assert!(std::fs::read_to_string(&e.layout.plist_dst)
        .unwrap()
        .contains("--no-sandbox"));
}

#[test]
fn les_journaux_existants_passent_en_644() {
    let e = env();
    std::fs::create_dir_all(&e.layout.log_dir).unwrap();
    for n in ["net-helper.log", "net-helper.log.1"] {
        let p = e.layout.log_dir.join(n);
        std::fs::write(&p, "x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut f = fake(&e);
    run_install(&e, &mut f, &opts(&e)).0.unwrap();
    for n in ["net-helper.log", "net-helper.log.1"] {
        assert_eq!(mode_and_owner(&e.layout.log_dir.join(n)).unwrap().0, 0o644);
    }
}

#[test]
fn binaire_invalide_refuse_sans_rien_modifier() {
    let e = env();
    let mauvais: Vec<(&str, Vec<u8>)> = vec![
        ("script", b"#!/bin/sh\necho hi\n".to_vec()),
        (
            "x86_64",
            macho(
                0x0100_0007,
                2,
                &[
                    "/usr/lib/libSystem.B.dylib",
                    "/System/Library/Frameworks/vmnet.framework/vmnet",
                ],
                &["_vmnet_start_interface"],
            ),
        ),
        (
            "dylib tierce",
            macho(
                0x0100_000c,
                2,
                &[
                    "/opt/homebrew/lib/libx.dylib",
                    "/System/Library/Frameworks/vmnet.framework/vmnet",
                ],
                &["_vmnet_start_interface"],
            ),
        ),
        (
            "sans appel à vmnet",
            macho(
                0x0100_000c,
                2,
                &["/System/Library/Frameworks/vmnet.framework/vmnet"],
                &["_main"],
            ),
        ),
    ];
    for (nom, bytes) in mauvais {
        std::fs::write(&e.src, bytes).unwrap();
        let mut f = fake(&e);
        let (r, _) = run_install(&e, &mut f, &opts(&e));
        assert!(r.is_err(), "{nom}");
        assert!(f.calls.is_empty(), "{nom} : {:?}", f.calls);
        assert!(
            !e.layout.bin_dst.exists() && !e.layout.plist_dst.exists(),
            "{nom}"
        );
        assert_eq!(stage_leftovers(&e), 0);
    }
}

#[test]
fn source_lien_symbolique_ou_absente_refusee() {
    let e = env();
    let real = e.root.join("src/reel");
    std::fs::write(&real, good_helper()).unwrap();
    let lien = e.root.join("src/lien");
    symlink(&real, &lien).unwrap();
    let mut o = opts(&e);
    o.binary = lien;
    let (r, _) = run_install(&e, &mut fake(&e), &o);
    assert!(r.unwrap_err().contains("binaire illisible"));
    o.binary = e.root.join("src/absent");
    assert!(run_install(&e, &mut fake(&e), &o).0.is_err());
    // Un dossier ou un tube ne sont pas des fichiers ordinaires.
    o.binary = e.root.join("src");
    assert!(run_install(&e, &mut fake(&e), &o).0.is_err());
}

#[test]
fn uid_inconnu_ou_root_refuse() {
    let e = env();
    let mut o = opts(&e);
    o.uid = 0;
    assert!(run_install(&e, &mut fake(&e), &o).0.is_err());
    o.uid = 4_000_000_000;
    let (r, _) = run_install(&e, &mut fake(&e), &o);
    assert!(r.unwrap_err().contains("aucun utilisateur"));
}

#[test]
fn version_illisible_abandonne_et_nettoie() {
    let e = env();
    for v in [
        "",
        "abc",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "../../1.2.3",
        "1.2.3\n4",
    ] {
        let mut f = fake(&e);
        f.version = v.into();
        let (r, _) = run_install(&e, &mut f, &opts(&e));
        assert!(r.is_err(), "{v:?}");
        assert!(!f.calls.iter().any(|c| c.starts_with("launchctl")), "{v:?}");
        assert!(!e.layout.bin_dst.exists());
        assert_eq!(stage_leftovers(&e), 0);
    }
}

#[test]
fn echec_de_bootstrap_ou_sans_socket_est_une_erreur() {
    let e = env();
    let mut f = fake(&e);
    f.bootstrap_ok = false;
    let (r, _) = run_install(&e, &mut f, &opts(&e));
    assert!(r.unwrap_err().contains("bootstrap"));
    assert_eq!(stage_leftovers(&e), 0);
    // Démarrage « réussi » mais aucun socket : erreur explicite.
    struct Muet(Fake);
    impl Sys for Muet {
        fn launchctl(&mut self, a: &[&str]) -> std::io::Result<bool> {
            self.0.calls.push(a.join(" "));
            Ok(true)
        }
        fn codesign_adhoc(&mut self, p: &Path) -> bool {
            self.0.codesign_adhoc(p)
        }
        fn exec_capture(&mut self, p: &Path, a: &[&str]) -> std::io::Result<(bool, String)> {
            self.0.exec_capture(p, a)
        }
        fn selftest(&mut self, p: &Path, u: u32, g: u32) -> std::io::Result<(bool, String)> {
            self.0.selftest(p, u, g)
        }
        fn sleep(&mut self, _: Duration) {}
    }
    let mut m = Muet(fake(&e));
    let mut out = Vec::new();
    let r = install(&e.layout, e.owner, &opts(&e), &mut m, &mut out, false);
    assert!(r.unwrap_err().contains("n'a pas créé son socket"));
}

#[test]
fn selftest_en_echec_est_une_erreur() {
    let e = env();
    let mut f = fake(&e);
    f.selftest_ok = false;
    let (r, _) = run_install(&e, &mut f, &opts(&e));
    assert!(r.unwrap_err().contains("ne répond pas correctement"));
}

#[test]
fn destination_lien_symbolique_remplacee_sans_suivre_le_lien() {
    let e = env();
    // Un lien à la place du binaire : la cible ne doit jamais être écrite.
    let cible = e.root.join("cible-sensible");
    std::fs::write(&cible, "intact").unwrap();
    symlink(&cible, &e.layout.bin_dst).unwrap();
    let mut f = fake(&e);
    run_install(&e, &mut f, &opts(&e)).0.unwrap();
    assert_eq!(std::fs::read_to_string(&cible).unwrap(), "intact");
    assert!(!std::fs::symlink_metadata(&e.layout.bin_dst)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read(&e.layout.bin_dst).unwrap(), good_helper());
}

#[test]
fn dossiers_de_destination_lien_symbolique_refuses() {
    let e = env();
    // /Library/PrivilegedHelperTools remplacé par un lien vers un autre dossier.
    let ailleurs = e.root.join("ailleurs");
    std::fs::create_dir_all(&ailleurs).unwrap();
    std::fs::remove_dir(&e.layout.tools_dir).unwrap();
    symlink(&ailleurs, &e.layout.tools_dir).unwrap();
    let (r, _) = run_install(&e, &mut fake(&e), &opts(&e));
    assert!(r.is_err());
    assert_eq!(std::fs::read_dir(&ailleurs).unwrap().count(), 0);
    assert_eq!(stage_leftovers(&e), 0);
    // Journal : un lien à la place du fichier de journal est refusé.
    std::fs::remove_file(&e.layout.tools_dir).unwrap();
    std::fs::create_dir_all(&e.layout.tools_dir).unwrap();
    std::fs::create_dir_all(&e.layout.log_dir).unwrap();
    let secret = e.root.join("secret");
    std::fs::write(&secret, "s").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&secret, e.layout.log_dir.join("net-helper.log")).unwrap();
    let (r, _) = run_install(&e, &mut fake(&e), &opts(&e));
    assert!(r.is_err());
    assert_eq!(mode_and_owner(&secret).unwrap().0, 0o600);
}

#[test]
fn essai_a_blanc_ne_modifie_rien() {
    let e = env();
    let avant = std::fs::read_dir(&e.root).unwrap().count();
    let mut f = fake(&e);
    let mut o = opts(&e);
    o.dry_run = true;
    let (r, out) = run_install(&e, &mut f, &o);
    r.unwrap();
    assert!(
        f.calls.is_empty(),
        "aucun appel système en essai à blanc : {:?}",
        f.calls
    );
    assert!(
        !e.layout.bin_dst.exists() && !e.layout.plist_dst.exists() && !e.layout.log_dir.exists()
    );
    assert_eq!(std::fs::read_dir(&e.root).unwrap().count(), avant);
    assert_eq!(stage_leftovers(&e), 0);
    for attendu in [
        "launchctl bootout",
        "launchctl bootstrap",
        "kickstart -k",
        "install -d",
        "contenu du plist",
        "<key>Label</key>",
        "mktemp -d",
        "--selftest",
    ] {
        assert!(out.contains(attendu), "{attendu} absent :\n{out}");
    }
    // L'essai à blanc contrôle quand même le binaire.
    std::fs::write(&e.src, b"pas un binaire").unwrap();
    assert!(run_install(&e, &mut fake(&e), &o).0.is_err());
}

#[test]
fn desinstallation() {
    let e = env();
    let mut f = fake(&e);
    run_install(&e, &mut f, &opts(&e)).0.unwrap();
    std::fs::create_dir_all(&e.layout.sock_dir).unwrap();
    std::fs::write(e.layout.sock_dir.join("autre"), "x").unwrap();
    std::fs::write(e.layout.log(), "journal").unwrap();
    std::fs::write(e.layout.log_old(), "ancien").unwrap();
    drop(f.listener.take());
    let mut out = Vec::new();
    uninstall(&e.layout, e.owner, false, false, &mut f, &mut out, false).unwrap();
    assert!(
        !e.layout.bin_dst.exists() && !e.layout.plist_dst.exists() && !e.layout.sock_dir.exists()
    );
    // Le journal est conservé sans --purge-logs.
    assert!(e.layout.log().exists() && e.layout.log_old().exists());
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("Assistant réseau retiré."));
    assert!(f
        .calls
        .iter()
        .any(|c| c == "launchctl bootout system/io.github.ferrovisor.net-helper"));
    // Avec --purge-logs : journaux et dossier vide supprimés ; relancer ne casse rien.
    uninstall(
        &e.layout,
        e.owner,
        true,
        false,
        &mut f,
        &mut Vec::new(),
        false,
    )
    .unwrap();
    assert!(!e.layout.log_dir.exists());
    uninstall(
        &e.layout,
        e.owner,
        true,
        false,
        &mut f,
        &mut Vec::new(),
        false,
    )
    .unwrap();
}

#[test]
fn desinstallation_retire_un_lien_sans_le_suivre() {
    let e = env();
    let cible = e.root.join("precieux");
    std::fs::create_dir_all(&cible).unwrap();
    std::fs::write(cible.join("f"), "intact").unwrap();
    symlink(&cible, &e.layout.sock_dir).unwrap();
    let autre = e.root.join("autre-fichier");
    std::fs::write(&autre, "intact").unwrap();
    symlink(&autre, &e.layout.bin_dst).unwrap();
    let mut f = fake(&e);
    uninstall(
        &e.layout,
        e.owner,
        false,
        false,
        &mut f,
        &mut Vec::new(),
        false,
    )
    .unwrap();
    assert!(!e.layout.sock_dir.exists() && std::fs::symlink_metadata(&e.layout.sock_dir).is_err());
    assert!(std::fs::symlink_metadata(&e.layout.bin_dst).is_err());
    assert_eq!(std::fs::read_to_string(cible.join("f")).unwrap(), "intact");
    assert_eq!(std::fs::read_to_string(&autre).unwrap(), "intact");
}

#[test]
fn desinstallation_a_blanc() {
    let e = env();
    let mut f = fake(&e);
    run_install(&e, &mut f, &opts(&e)).0.unwrap();
    let mut out = Vec::new();
    f.calls.clear();
    uninstall(&e.layout, e.owner, true, true, &mut f, &mut out, false).unwrap();
    assert!(f.calls.is_empty());
    assert!(e.layout.bin_dst.exists() && e.layout.plist_dst.exists());
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("rm -rf") && out.contains("rmdir") && out.contains("bootout"));
}
