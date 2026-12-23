//! Installation du pilote graphique 3D (viogpu3d) demandée par l'hôte, traitée par le **service**
//! (LocalSystem). Phase 7a, intégration.
//!
//! 1. `GpuDriverFile { name, offset, data_b64 }` : les fichiers du paquet (liste fermée,
//!    `logic::GPU_DRIVER_FILES`) s'écrivent dans `%ProgramData%\Ferrovisor\viogpu3d`, dossier privé
//!    (`prive`), comme la sauvegarde 2D.
//! 2. `GpuDriver { action, files, testsigning }` :
//!    - `status` : lit l'état (mode test, Secure Boot, certificat, pilote publié, adaptateur) ;
//!    - `install` : vérifie taille et SHA-256 des fichiers, installe le certificat de test (Root +
//!      TrustedPublisher), active `bcdedit /set testsigning on` si demandé (refusé avec Secure
//!      Boot), sauvegarde le service de résolution 2D, puis `pnputil /add-driver /install` ;
//!    - `uninstall` : `pnputil /delete-driver … /uninstall /force` (Windows revient au pilote 2D
//!      du magasin), retire le certificat, remet le service de résolution 2D, et désactive le
//!      mode test si demandé.
//!      Le redémarrage de Windows est laissé à l'hôte (`reboot_required`).

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use fv_agent_proto::{
    base64_decode, GpuDriverAction, GpuDriverFileInfo, GpuDriverStatus, GuestMessage, HostMessage,
};
use sha2::{Digest, Sha256};

use crate::logic::{
    gpu_driver_file_allowed, hex, parse_published_name, parse_secure_boot, parse_testsigning,
};
use crate::prive::{self, fichier_sur, DOSSIER_2D, FICHIERS_2D};
use crate::win::log;
use fv_agent_proto::parse_ci_policies_checked;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CERT_CN: &str = "Ferrovisor Test Signing (phase 7a)";
const CERT_FILE: &str = "fv-test-signing.cer";
const INF: &str = "viogpu3d.inf";

/// Fichier en cours de réception : prochain offset attendu.
static RECEIVING: Mutex<Option<(String, u64, File)>> = Mutex::new(None);
/// Une seule opération à la fois.
static BUSY: Mutex<bool> = Mutex::new(false);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn pkg_dir() -> Result<PathBuf, String> {
    prive::sous_dossier("viogpu3d")
}

fn program_dir() -> PathBuf {
    let base = std::env::var_os("ProgramFiles")
        .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
    base.join("Ferrovisor")
}

fn result(
    id: u64,
    ok: bool,
    step: &str,
    message: String,
    reboot_required: bool,
    status: GpuDriverStatus,
) -> GuestMessage {
    log(
        if ok { "INFO" } else { "WARN" },
        &format!("pilote 3D {id} : ok={ok} étape={step} {message}"),
    );
    GuestMessage::GpuDriverResult {
        id,
        ok,
        step: step.to_string(),
        message,
        reboot_required,
        status,
    }
}

pub fn handle(msg: &HostMessage, send: fn(GuestMessage)) {
    match msg {
        HostMessage::GpuDriverFile {
            name,
            offset,
            data_b64,
        } => {
            if let Err(m) = on_chunk(name, *offset, data_b64) {
                *lock(&RECEIVING) = None;
                send(result(
                    0,
                    false,
                    "fichiers",
                    m,
                    false,
                    GpuDriverStatus::default(),
                ));
            }
        }
        HostMessage::GpuDriver {
            id,
            action,
            files,
            testsigning,
            remove_ci_policy,
        } => {
            // Le dernier fichier reçu doit être fermé (écrit) avant toute vérification.
            *lock(&RECEIVING) = None;
            // `status` ne modifie rien : il répond même pendant une installation (l'hôte le
            // lit toutes les 5 s pendant la vérification, et un `fvctl` en parallèle recevait
            // « occupé » avec un état vide). Il ne prend donc pas le verrou.
            if *action == GpuDriverAction::Status {
                let sid = *id;
                let spawned = std::thread::Builder::new()
                    .name("fv-gpudriver-status".into())
                    .spawn(move || send(run(sid, GpuDriverAction::Status, &[], false, false)));
                if let Err(e) = spawned {
                    send(result(
                        *id,
                        false,
                        "fil",
                        format!("fil de lecture impossible : {e}"),
                        false,
                        GpuDriverStatus::default(),
                    ));
                }
                return;
            }
            {
                let mut busy = lock(&BUSY);
                if *busy {
                    send(result(
                        *id,
                        false,
                        "occupé",
                        "une opération sur le pilote 3D est déjà en cours".into(),
                        false,
                        GpuDriverStatus::default(),
                    ));
                    return;
                }
                *busy = true;
            }
            let (id, action, files, testsigning, remove_ci) =
                (*id, *action, files.clone(), *testsigning, *remove_ci_policy);
            let spawned = std::thread::Builder::new()
                .name("fv-gpudriver".into())
                .spawn(move || {
                    let r = run(id, action, &files, testsigning, remove_ci);
                    *lock(&BUSY) = false;
                    send(r);
                });
            if let Err(e) = spawned {
                *lock(&BUSY) = false;
                send(result(
                    id,
                    false,
                    "fil",
                    format!("fil d'installation impossible : {e}"),
                    false,
                    GpuDriverStatus::default(),
                ));
            }
        }
        _ => {}
    }
}

fn on_chunk(name: &str, offset: u64, data_b64: &str) -> Result<(), String> {
    if !gpu_driver_file_allowed(name) {
        return Err(format!("fichier « {name} » hors du paquet du pilote 3D"));
    }
    let data = base64_decode(data_b64).map_err(|e| e.to_string())?;
    let mut guard = lock(&RECEIVING);
    if offset == 0 {
        let path = pkg_dir()?.join(name);
        // Toujours un fichier neuf (le précédent a pu être fermé par `RECEIVING`).
        *guard = None;
        let _ = std::fs::remove_file(&path);
        let f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("création de {name} impossible : {e}"))?;
        *guard = Some((name.to_string(), 0, f));
    }
    let (cur, next, f) = guard
        .as_mut()
        .ok_or_else(|| format!("morceau de {name} sans début (offset 0 manquant)"))?;
    if cur != name || *next != offset {
        return Err(format!(
            "morceau de {name} à l'offset {offset} : attendu {cur} à {next}"
        ));
    }
    f.write_all(&data)
        .map_err(|e| format!("écriture de {name} impossible : {e}"))?;
    *next += data.len() as u64;
    Ok(())
}

/// Exécute un programme (console masquée) et renvoie (code, sortie).
fn run_cmd(program: &str, args: &[&str]) -> (i32, String) {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) => {
            let mut text = decode(&o.stdout);
            let err = decode(&o.stderr);
            if !err.trim().is_empty() {
                text.push('\n');
                text.push_str(&err);
            }
            (o.status.code().unwrap_or(-1), text)
        }
        Err(e) => (-1, format!("lancement de {program} impossible : {e}")),
    }
}

/// Fichiers `*.cip` du dossier des politiques actives (indépendant de la langue de Windows).
/// Diagnostic seulement : le dossier contient aussi les politiques du système, et une politique
/// signée peut vivre sur la partition EFI sans y figurer.
fn list_cip_files() -> Vec<String> {
    let dir = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"System32\CodeIntegrity\CiPolicies\Active");
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.to_ascii_lowercase().ends_with(".cip"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn decode(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw.iter().map(|&b| char::from(b)).collect(),
    }
}

fn sha256_file(p: &Path) -> Result<(u64, String), String> {
    let mut f = File::open(p).map_err(|e| format!("{} : {e}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("{} : {e}", p.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex(&h.finalize())))
}

fn read_status() -> GpuDriverStatus {
    let (_, bcd) = run_cmd("bcdedit.exe", &["/enum", "{current}"]);
    let (_, sb) = run_cmd(
        "reg.exe",
        &[
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Control\SecureBoot\State",
            "/v",
            "UEFISecureBootEnabled",
        ],
    );
    let (_, store) = run_cmd("certutil.exe", &["-store", "Root"]);
    let (_, drivers) = run_cmd("pnputil.exe", &["/enum-drivers"]);
    let (_, adapter) = run_cmd(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_VideoController | Where-Object { $_.PNPDeviceID -like 'PCI\\VEN_1AF4*' } | ForEach-Object { $_.Name + ' | ' + $_.Status + ' | ' + $_.ConfigManagerErrorCode + ' | ' + $_.DriverVersion }",
        ],
    );
    // `--json` : les clés et les valeurs du JSON ne sont pas traduites (seul le texte sans
    // `--json` l'est). Sortie illisible : on ne conclut pas à « aucune politique » (`ci_read`).
    let (_, ci) = run_cmd("citool.exe", &["--list-policies", "--json"]);
    let ci_parsed = parse_ci_policies_checked(&ci);
    let ci_files = if ci_parsed.is_none() {
        list_cip_files()
    } else {
        Vec::new()
    };
    GpuDriverStatus {
        ci_read: ci_parsed.is_some(),
        ci_policies: ci_parsed.unwrap_or_default(),
        ci_files,
        testsigning: parse_testsigning(&bcd),
        secure_boot: parse_secure_boot(&sb),
        certificate: store.contains(CERT_CN),
        published_name: parse_published_name(&drivers, INF),
        adapter: adapter.trim().replace(['\r', '\n'], " ; "),
    }
}

fn run(
    id: u64,
    action: GpuDriverAction,
    files: &[GpuDriverFileInfo],
    testsigning: bool,
    remove_ci_policy: bool,
) -> GuestMessage {
    match action {
        GpuDriverAction::Status => result(id, true, "", "état lu".into(), false, read_status()),
        GpuDriverAction::Install => install(id, files, testsigning, remove_ci_policy),
        GpuDriverAction::Uninstall => uninstall(id, testsigning),
    }
}

fn fail(id: u64, step: &str, message: String) -> GuestMessage {
    result(id, false, step, message, false, read_status())
}

fn install(
    id: u64,
    files: &[GpuDriverFileInfo],
    testsigning: bool,
    remove_ci_policy: bool,
) -> GuestMessage {
    let dir = match pkg_dir() {
        Ok(d) => d,
        Err(m) => return fail(id, "fichiers", m),
    };
    // 1. Fichiers : tous présents, taille et empreinte conformes, les quatre indispensables compris.
    for needed in ["viogpu3d.sys", INF, "viogpu3d.cat", "neptune_umd.dll"] {
        if !files.iter().any(|f| f.name == needed) {
            return fail(
                id,
                "fichiers",
                format!("{needed} absent de la liste du paquet"),
            );
        }
    }
    for f in files {
        if !gpu_driver_file_allowed(&f.name) {
            return fail(
                id,
                "fichiers",
                format!("fichier « {} » non autorisé", f.name),
            );
        }
        match sha256_file(&dir.join(&f.name)) {
            Ok((size, sha)) if size == f.size && sha.eq_ignore_ascii_case(&f.sha256) => {}
            Ok((size, sha)) => {
                return fail(
                    id,
                    "fichiers",
                    format!(
                        "{} : reçu {size} octets, {sha} (attendu {} octets, {})",
                        f.name, f.size, f.sha256
                    ),
                )
            }
            Err(e) => return fail(id, "fichiers", e),
        }
    }
    // Pas de certificat de test dans le paquet : pilote signé par Microsoft. Rien à changer dans
    // Windows (ni mode test, ni certificat) ; un paquet non signé serait refusé par `pnputil`.
    let signed = !files.iter().any(|f| f.name == CERT_FILE);
    // 2. Mode test : impossible avec Secure Boot (bcdedit échoue, ou le mode test est ignoré).
    let status = read_status();
    if !signed && status.secure_boot == Some(true) {
        return result(
            id,
            false,
            "secureboot",
            "Secure Boot est actif : Windows refuse le mode test. Désactivez Secure Boot dans le \
             micrologiciel de la VM, ou n'activez pas la 3D."
                .into(),
            false,
            status,
        );
    }
    // 2 bis. Politique Code Integrity appliquée (images issues d'essais antérieurs) : elle refuse
    // le chargement de viogpu3d.sys (événements 3077 / 3004, erreur 39) même en mode test. Elle
    // n'est retirée que sur demande explicite de l'hôte, jamais en silence.
    let mut ci_notes = String::new();
    let mut ci_reboot_pending = false;
    if !status.ci_read {
        // Lecture de citool impossible : on n'affirme rien. Le retrait demandé ne peut pas
        // s'appuyer sur une liste ; sans demande, l'installation continue et la vérification
        // finale (événements Code Integrity) dira si une politique refuse le pilote.
        if remove_ci_policy {
            return result(
                id,
                false,
                "politique-ci",
                format!(
                    "impossible de lire les politiques Code Integrity (citool.exe --list-policies \
                     --json illisible ; fichiers .cip actifs : {}). Rien n'a été modifié.",
                    if status.ci_files.is_empty() {
                        "aucun lu".to_string()
                    } else {
                        status.ci_files.join(", ")
                    }
                ),
                false,
                status,
            );
        }
        ci_notes = " Politiques Code Integrity non lues (citool illisible) : non vérifiées avant \
                    l'installation."
            .to_string();
    }
    // Pilote signé par Microsoft : la politique n'est pas un refus certain (essai du 2026-12-23 : une
    // politique de drivers appliquée le laisse charger) ; la vérification finale tranche.
    if !status.ci_policies.is_empty() && (!signed || remove_ci_policy) {
        let list = status
            .ci_policies
            .iter()
            .map(|p| format!("« {} » ({})", p.name, p.id))
            .collect::<Vec<_>>()
            .join(", ");
        if !remove_ci_policy {
            return result(
                id,
                false,
                "politique-ci",
                format!(
                    "une politique Code Integrity est appliquée dans Windows : {list}. Elle \
                     empêche Windows de charger le pilote 3D (viogpu3d.sys : erreur 39, \
                     événements CodeIntegrity 3077 / 3004). Rien n'a été modifié. Pour la retirer \
                     explicitement : fvctl agent <vm> gpu-driver install --testsigning \
                     --remove-ci-policy (ou, dans Windows, citool --remove-policy <id> puis \
                     redémarrage). Sinon, n'activez pas la 3D sur cette VM."
                ),
                false,
                status,
            );
        }
        for p in &status.ci_policies {
            if !p.on_disk {
                // Déjà retirée (essai précédent) : toujours appliquée jusqu'au redémarrage, et
                // citool répondrait 0x80070490 « introuvable ».
                continue;
            }
            let (code, out) = run_cmd("citool.exe", &["--remove-policy", &format!("{{{}}}", p.id)]);
            if code != 0 {
                return fail(
                    id,
                    "politique-ci",
                    format!(
                        "citool --remove-policy {} : code {code} : {}",
                        p.id,
                        tail(&out)
                    ),
                );
            }
        }
        // Observé (Windows 11 26300, politique signée) : après `citool --remove-policy`, la
        // politique reste appliquée jusqu'au redémarrage et Windows refuse alors le catalogue du
        // pilote (« éditeur … non approuvé »). Installer maintenant échouerait : on prépare le
        // reste (mode test, certificats) puis on demande le redémarrage.
        ci_reboot_pending = true;
        ci_notes = format!(
            " Politique Code Integrity retirée à votre demande : {list} (effet complet au \
             redémarrage)."
        );
    }
    if !signed && !status.testsigning {
        if !testsigning {
            return result(
                id,
                false,
                "testsigning",
                "le mode test de Windows est inactif et n'a pas été autorisé".into(),
                false,
                status,
            );
        }
        let (code, out) = run_cmd("bcdedit.exe", &["/set", "testsigning", "on"]);
        if code != 0 {
            return fail(
                id,
                "testsigning",
                format!("bcdedit /set testsigning on : code {code} : {}", out.trim()),
            );
        }
    }
    // 3. Certificat de test : Root + TrustedPublisher.
    let cer = dir.join(CERT_FILE);
    let cer = cer.to_string_lossy().to_string();
    let stores: &[&str] = if signed {
        &[]
    } else {
        &["Root", "TrustedPublisher"]
    };
    for store in stores {
        let (code, out) = run_cmd("certutil.exe", &["-addstore", "-f", store, &cer]);
        if code != 0 {
            return fail(
                id,
                "certificat",
                format!("certutil -addstore {store} : code {code} : {}", out.trim()),
            );
        }
    }
    if ci_reboot_pending {
        return result(
            id,
            false,
            "politique-ci-redemarrage",
            format!(
                "la politique Code Integrity est retirée du disque mais reste appliquée jusqu'au \
                 redémarrage de Windows ; mode test et certificat sont prêts. Redémarrez Windows \
                 (--reboot), puis relancez la même commande pour installer le pilote.{ci_notes}"
            ),
            true,
            read_status(),
        );
    }
    // 4. Sauvegarde du service de résolution 2D (virtio-win), pour le retour au 2D.
    backup_2d_service();
    // 5. Pilote.
    let inf = dir.join(INF);
    let (code, out) = run_cmd(
        "pnputil.exe",
        &["/add-driver", &inf.to_string_lossy(), "/install"],
    );
    // 3010 : réussi, redémarrage requis ; 259 (aucun périphérique à mettre à jour) n'est pas une erreur ici.
    if code != 0 && code != 3010 && code != 259 {
        return fail(
            id,
            "pnputil",
            format!("pnputil /add-driver : code {code} : {}", tail(&out)),
        );
    }
    result(
        id,
        true,
        "",
        format!(
            "pilote 3D installé ; redémarrez Windows. {}{ci_notes}",
            tail(&out)
        ),
        true,
        read_status(),
    )
}

fn tail(s: &str) -> String {
    let t = s.trim();
    let n = t.chars().count();
    if n > 600 {
        t.chars().skip(n - 600).collect()
    } else {
        t.to_string()
    }
}

fn backup_2d_service() {
    let src = program_dir();
    let dst = match prive::sous_dossier(DOSSIER_2D) {
        Ok(d) => d,
        Err(m) => return log("WARN", &format!("sauvegarde 2D impossible : {m}")),
    };
    for name in FICHIERS_2D {
        let target = dst.join(name);
        // Ne jamais écraser une sauvegarde par un exécutable 3D : on ne sauvegarde qu'une fois.
        if !target.exists() && src.join(name).is_file() {
            let _ = std::fs::copy(src.join(name), &target);
        }
    }
}

fn uninstall(id: u64, testsigning: bool) -> GuestMessage {
    let status = read_status();
    let mut notes = Vec::new();
    if let Some(oem) = &status.published_name {
        let (code, out) = run_cmd(
            "pnputil.exe",
            &["/delete-driver", oem, "/uninstall", "/force"],
        );
        if code != 0 && code != 3010 {
            return fail(
                id,
                "pnputil",
                format!(
                    "pnputil /delete-driver {oem} : code {code} : {}",
                    tail(&out)
                ),
            );
        }
        notes.push(format!("pilote {oem} retiré"));
    } else {
        notes.push("pilote 3D absent du magasin".into());
    }
    let _ = run_cmd("certutil.exe", &["-delstore", "TrustedPublisher", CERT_CN]);
    let _ = run_cmd("certutil.exe", &["-delstore", "Root", CERT_CN]);
    // Service de résolution : retour aux exécutables 2D sauvegardés (chemin du service remis).
    restore_2d_service(&mut notes);
    if testsigning && status.testsigning {
        let (code, out) = run_cmd("bcdedit.exe", &["/set", "testsigning", "off"]);
        if code != 0 {
            return fail(
                id,
                "testsigning",
                format!(
                    "bcdedit /set testsigning off : code {code} : {}",
                    out.trim()
                ),
            );
        }
        notes.push("mode test désactivé".into());
    }
    if let Ok(dir) = pkg_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
    result(
        id,
        true,
        "",
        notes.join(" ; ") + " ; redémarrez Windows",
        true,
        read_status(),
    )
}

fn restore_2d_service(notes: &mut Vec<String>) {
    let dst = program_dir();
    let bak = match prive::sous_dossier(DOSSIER_2D) {
        Ok(d) => d,
        Err(m) => return notes.push(format!("sauvegarde 2D illisible : {m}")),
    };
    // Un fichier d'un autre propriétaire, ou modifiable par d'autres, n'est jamais exécuté.
    if !FICHIERS_2D
        .iter()
        .all(|n| fichier_sur(&bak.join(n)).is_some())
    {
        return;
    }
    let _ = run_cmd("sc.exe", &["stop", "vgpusrv"]);
    let _ = run_cmd("taskkill.exe", &["/IM", "viogpuap.exe", "/F"]);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let _ = std::fs::create_dir_all(&dst);
    for name in FICHIERS_2D {
        let _ = std::fs::copy(bak.join(name), dst.join(name));
    }
    let bin = format!("\"{}\"", dst.join("vgpusrv.exe").display());
    let (code, _) = run_cmd(
        "sc.exe",
        &["config", "vgpusrv", "binPath=", &bin, "start=", "auto"],
    );
    if code == 0 {
        let _ = run_cmd("sc.exe", &["start", "vgpusrv"]);
        notes.push("service de résolution 2D remis en place".into());
    }
}
