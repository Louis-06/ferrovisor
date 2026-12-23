//! Compare les API directes aux outils système qu'elles remplacent (lecture seule, macOS, ignoré
//! si l'outil manque ou si la valeur n'existe pas sur la machine). Les outils ne servent qu'ici,
//! jamais dans le code livré.
#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn preferences_comme_defaults() {
    for (domain, key) in [
        (None, "AppleLocale"),
        (None, "AppleLanguages_inexistante"),
        (
            Some("com.apple.HIToolbox"),
            "AppleCurrentKeyboardLayoutInputSourceID",
        ),
    ] {
        let tool = run("/usr/bin/defaults", &["read", domain.unwrap_or("-g"), key])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        // `defaults` ne lit que le compte ; l'API voit aussi les réglages de tout le Mac (comptes neufs, comme en CI).
        if tool.is_none() && domain.is_some() {
            continue;
        }
        assert_eq!(
            fv_macos::prefs::string(domain, key),
            tool,
            "{domain:?} {key}"
        );
    }
}

#[test]
fn noms_materiels_comme_networksetup() {
    let Some(text) = run("/usr/sbin/networksetup", &["-listallhardwareports"]) else {
        return;
    };
    let mut want = Vec::new();
    let mut port = String::new();
    for l in text.lines() {
        if let Some(p) = l.strip_prefix("Hardware Port:") {
            port = p.trim().to_string();
        } else if let Some(d) = l.strip_prefix("Device:") {
            if !d.trim().is_empty() {
                want.push((d.trim().to_string(), port.clone()));
            }
        }
    }
    assert_eq!(fv_macos::netif::hardware_ports(), want);
}

#[test]
fn route_par_defaut_comme_route() {
    let Some(text) = run("/sbin/route", &["-n", "get", "default"]) else {
        return;
    };
    let tool = text.lines().find_map(|l| {
        l.trim()
            .strip_prefix("interface:")
            .map(|s| s.trim().to_string())
    });
    assert_eq!(fv_macos::netif::default_route_interface(), tool);
}

#[test]
fn arguments_comme_ps() {
    let mut child = Command::new("/bin/sleep").arg("31").spawn().unwrap();
    let pids = [std::process::id() as i32, child.id() as i32, 1];
    for pid in pids {
        let tool = run("/bin/ps", &["-p", &pid.to_string(), "-o", "args="])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let api = fv_macos::proc::process_args(pid);
        // Un processus d'un autre utilisateur (launchd, pid 1) est lisible par `ps` seulement.
        if pid == 1 {
            continue;
        }
        assert_eq!(api, tool, "pid {pid}");
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn entitlements_comme_codesign() {
    const KEYS: [&str; 3] = [
        "com.apple.security.hypervisor",
        "com.apple.security.network.client",
        "com.apple.security.cs.allow-jit",
    ];
    for bin in [
        "/sbin/ping",
        "/usr/bin/nc",
        "/bin/ls",
        "/usr/bin/hdiutil",
        "/usr/bin/ssh",
    ] {
        if !Path::new(bin).is_file() {
            continue;
        }
        let Ok(out) = Command::new("/usr/bin/codesign")
            .args(["-d", "--entitlements", "-", bin])
            .output()
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        for key in KEYS {
            // `codesign` affiche `[Key] <clé>` puis `[Bool] true|false` : on y lit la valeur.
            let tool = text
                .lines()
                .position(|l| l.trim() == format!("[Key] {key}"))
                .and_then(|i| text.lines().nth(i + 2))
                .is_some_and(|v| v.trim() == "[Bool] true");
            assert_eq!(
                fv_macos::codesign::has_entitlement(Path::new(bin), key),
                tool,
                "{bin} {key}"
            );
        }
    }
}
