//! Mise à jour de l'agent depuis l'hôte, traitée par le **service** (LocalSystem).
//!
//! 1. `UpdateAgentChunk { offset, data_b64 }` : les morceaux s'écrivent dans `fv-agent.new`, à
//!    côté de l'exécutable en cours ; l'offset doit suivre exactement le précédent, l'empreinte
//!    SHA-256 est calculée au fil de l'eau (`logic::UpdateAssembly`).
//! 2. `UpdateAgentCommit { sha256, size }` : taille et empreinte annoncées doivent correspondre à
//!    ce qui a été reçu, puis le fichier **écrit sur le disque** est relu et revérifié
//!    (taille, SHA-256, en-tête PE ARM64) avant tout remplacement.
//! 3. Remplacement : l'exécutable en cours est renommé en `fv-agent.old` (Windows autorise le
//!    renommage d'un exécutable en cours), `fv-agent.new` prend sa place ; au moindre échec le
//!    renommage est annulé et l'agent reste intact.
//! 4. `UpdateResult { ok: true }` est envoyé **avant** le redémarrage, puis : assistants terminés,
//!    commande détachée `cmd /c ping … & sc start FerrovisorAgent`, et sortie du processus sans
//!    passer par l'état « arrêté » (le gestionnaire de services y voit une défaillance et applique
//!    `sc failure` : relance après 5 s). Les deux mécanismes se doublent ; le second qui arrive
//!    trouve le service déjà démarré, sans conséquence.
//! 5. Au démarrage suivant, `fv-agent.old` (et un `fv-agent.new` orphelin) sont supprimés.

use std::fs::File;
use std::io::{Read, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use fv_agent_proto::{base64_decode, GuestMessage, HostMessage};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, TerminateProcess, PROCESS_TERMINATE,
};

use crate::logic::{
    check_arm64_pe, hex, restart_command, update_paths, UpdateAssembly, UPDATE_NEW_NAME,
    UPDATE_OLD_NAME,
};
use crate::win::log;

/// Réception en cours : fichier de destination et empreinte au fil de l'eau.
struct Staging {
    asm: UpdateAssembly,
    file: File,
    path: PathBuf,
}

static STAGING: Mutex<Option<Staging>> = Mutex::new(None);

/// Une seule application de mise à jour à la fois.
static APPLYING: Mutex<bool> = Mutex::new(false);

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("chemin de l'exécutable illisible : {e}"))
}

fn fail(message: String) -> GuestMessage {
    log("WARN", &format!("mise à jour de l'agent : {message}"));
    GuestMessage::UpdateResult { ok: false, message }
}

/// Traite `UpdateAgentChunk` / `UpdateAgentCommit` (appelé sur le fil de lecture du port : les
/// morceaux sont petits, seule la mise en place part sur son propre fil). `send` envoie un
/// message à l'hôte.
pub fn handle(msg: &HostMessage, send: fn(GuestMessage)) {
    // Étape 23b : l'exécutable reçu est en cours de mise en place. Un second envoi (autre programme
    // du Mac) rouvrirait et viderait ce fichier : il est ignoré, le résultat en cours vaut pour tous.
    if *lock(&APPLYING)
        && matches!(
            msg,
            HostMessage::UpdateAgentChunk { .. } | HostMessage::UpdateAgentCommit { .. }
        )
    {
        return;
    }
    match msg {
        HostMessage::UpdateAgentChunk { offset, data_b64 } => {
            if let Err(m) = on_chunk(*offset, data_b64) {
                *lock(&STAGING) = None;
                remove_staged();
                send(fail(m));
            }
        }
        HostMessage::UpdateAgentCommit { sha256, size } => {
            let staging = lock(&STAGING).take();
            let Some(staging) = staging else {
                send(fail("aucun morceau reçu avant la validation".into()));
                return;
            };
            {
                let mut busy = lock(&APPLYING);
                if *busy {
                    send(fail(
                        "une mise à jour est déjà en cours d'application".into(),
                    ));
                    return;
                }
                *busy = true;
            }
            let (sha256, size) = (sha256.clone(), *size);
            let spawned = std::thread::Builder::new()
                .name("fv-update".into())
                .spawn(move || {
                    // `commit` ne rend la main qu'en cas d'échec : en cas de succès, le
                    // processus s'arrête.
                    let m = commit(staging, &sha256, size, send);
                    remove_staged();
                    *lock(&APPLYING) = false;
                    send(fail(m));
                });
            if let Err(e) = spawned {
                *lock(&APPLYING) = false;
                send(fail(format!("fil de mise à jour impossible : {e}")));
            }
        }
        _ => {}
    }
}

fn on_chunk(offset: u64, data_b64: &str) -> Result<(), String> {
    let data = base64_decode(data_b64).map_err(|e| e.to_string())?;
    let mut guard = lock(&STAGING);
    if offset == 0 {
        let exe = current_exe()?;
        let (path, _) = update_paths(&exe);
        let file = File::create(&path)
            .map_err(|e| format!("création de {} impossible : {e}", path.display()))?;
        log(
            "INFO",
            &format!("mise à jour de l'agent : réception vers {}", path.display()),
        );
        *guard = Some(Staging {
            asm: UpdateAssembly::new(),
            file,
            path,
        });
    }
    let st = guard
        .as_mut()
        .ok_or("morceau reçu sans début (offset 0 manquant) : mise à jour abandonnée")?;
    st.asm.push(offset, &data)?;
    st.file
        .write_all(&data)
        .map_err(|e| format!("écriture de {} impossible : {e}", st.path.display()))?;
    Ok(())
}

fn remove_staged() {
    if let Ok(exe) = current_exe() {
        let _ = std::fs::remove_file(update_paths(&exe).0);
    }
}

/// Relit le fichier écrit : taille, empreinte SHA-256, en-tête PE ARM64.
fn verify_on_disk(path: &PathBuf, sha256: &str, size: u64) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("relecture de {} : {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    let mut head = Vec::new();
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("relecture de {} : {e}", path.display()))?;
        if n == 0 {
            break;
        }
        if head.len() < 4096 {
            head.extend_from_slice(&buf[..n.min(4096 - head.len())]);
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    if total != size {
        return Err(format!("fichier écrit : {total} octets au lieu de {size}"));
    }
    let got = hex(&hasher.finalize());
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(format!(
            "fichier écrit : empreinte {got} au lieu de {sha256}"
        ));
    }
    check_arm64_pe(&head)
}

/// Vérifie, remplace l'exécutable puis redémarre le service : ne revient que par une erreur.
fn commit(staging: Staging, sha256: &str, size: u64, send: fn(GuestMessage)) -> String {
    match try_commit(staging, sha256, size, send) {
        Err(m) => m,
        Ok(never) => match never {},
    }
}

fn try_commit(
    staging: Staging,
    sha256: &str,
    size: u64,
    send: fn(GuestMessage),
) -> Result<std::convert::Infallible, String> {
    let Staging { asm, file, path } = staging;
    let got = asm.finish(sha256, size)?;
    file.sync_all()
        .map_err(|e| format!("écriture de {} non terminée : {e}", path.display()))?;
    drop(file);
    verify_on_disk(&path, sha256, size)?;
    log(
        "INFO",
        &format!(
            "mise à jour de l'agent : {size} octets, SHA-256 {got} vérifiés (réseau et disque)"
        ),
    );

    let exe = current_exe()?;
    let (new, old) = update_paths(&exe);
    if new != path {
        return Err("fichier reçu inattendu".into());
    }
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| {
        format!(
            "renommage de {} en {UPDATE_OLD_NAME} impossible : {e}",
            exe.display()
        )
    })?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        // Retour arrière : l'agent actuel reste en place.
        let back = std::fs::rename(&old, &exe);
        return Err(format!(
            "mise en place de {UPDATE_NEW_NAME} impossible : {e} (retour arrière : {})",
            if back.is_ok() { "fait" } else { "ÉCHEC" }
        ));
    }
    log(
        "INFO",
        &format!(
            "mise à jour de l'agent : {} remplacé (ancien : {UPDATE_OLD_NAME}), redémarrage du service",
            exe.display()
        ),
    );
    send(GuestMessage::UpdateResult {
        ok: true,
        message: format!(
            "agent remplacé ({size} octets, SHA-256 {}…) ; le service redémarre",
            &got[..12]
        ),
    });
    // Laisse le temps à la réponse de quitter le port (la file d'écriture est asynchrone).
    std::thread::sleep(Duration::from_millis(1500));
    let killed = kill_other_instances();
    log(
        "INFO",
        &format!("mise à jour de l'agent : {killed} assistant(s) terminé(s)"),
    );
    restart_service()
}

/// Termine les autres `fv-agent.exe` (assistants de session, qui tournent encore avec l'ancien
/// code). Renvoie leur nombre.
fn kill_other_instances() -> u32 {
    let mut killed = 0;
    // SAFETY: instantané de processus ; structure initialisée avec sa taille ; handles refermés.
    unsafe {
        let me = GetCurrentProcessId();
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut pe: PROCESSENTRY32W = zeroed();
        pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe) != 0;
        while ok {
            let n = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&pe.szExeFile[..n]);
            if name.eq_ignore_ascii_case("fv-agent.exe") && pe.th32ProcessID != me {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pe.th32ProcessID);
                if !h.is_null() {
                    if TerminateProcess(h, 0) != 0 {
                        killed += 1;
                    }
                    CloseHandle(h);
                }
            }
            ok = Process32NextW(snap, &mut pe) != 0;
        }
        CloseHandle(snap);
    }
    killed
}

/// Lance la relance détachée du service puis quitte sans passer par l'état « arrêté ».
fn restart_service() -> ! {
    let spawned = std::process::Command::new("cmd.exe")
        .raw_arg(format!("/c \"{}\"", restart_command()))
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .spawn();
    match spawned {
        Ok(_) => log("INFO", "relance détachée programmée (sc start dans ~3 s)"),
        Err(e) => log(
            "WARN",
            &format!("relance détachée impossible ({e}) : reprise par « sc failure » (5 s)"),
        ),
    }
    // Sortie « défaillante » : le gestionnaire de services applique les actions de reprise.
    std::process::exit(1);
}

/// Au démarrage : supprime `fv-agent.old` (ancien exécutable, qui peut encore être verrouillé
/// quelques secondes par un assistant en train de se terminer) et un `fv-agent.new` orphelin.
pub fn cleanup_after_update() {
    let Ok(exe) = current_exe() else { return };
    let (new, old) = update_paths(&exe);
    std::thread::spawn(move || {
        for attempt in 0..10 {
            let mut left = false;
            for p in [&old, &new] {
                if p.exists() {
                    match std::fs::remove_file(p) {
                        Ok(()) => log("INFO", &format!("{} supprimé", p.display())),
                        Err(_) => left = true,
                    }
                }
            }
            if !left {
                return;
            }
            if attempt == 9 {
                log(
                    "WARN",
                    "fv-agent.old ou fv-agent.new n'a pas pu être supprimé",
                );
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}
