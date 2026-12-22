//! Mise à jour de l'agent depuis l'hôte (`UpdateAgentChunk` / `UpdateAgentCommit`), traitée par
//! le service root, sur le modèle de l'agent Windows :
//!
//! 1. les morceaux s'écrivent dans `<exécutable>.new`, à côté de l'exécutable en cours (même
//!    répertoire donc même contexte SELinux hérité) ; l'offset doit suivre exactement le
//!    précédent, l'empreinte SHA-256 est calculée au fil de l'eau ;
//! 2. à la validation, taille et empreinte annoncées sont comparées, puis le fichier **écrit sur
//!    le disque** est relu et revérifié (taille, SHA-256, en-tête ELF AArch64) ;
//! 3. `rename` remplace l'exécutable (Linux le permet pendant qu'il tourne) ; au moindre échec
//!    l'agent reste intact ; `UpdateResult { ok: true }` part **avant** le redémarrage ;
//! 4. l'agent se relance par `exec` sur le nouvel exécutable (même pid, même unité systemd) ; si
//!    `exec` échoue il sort en erreur et `Restart=always` le relance.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::SyncSender;
use std::sync::Mutex;
use std::time::Duration;

use fv_agent_core::hex;
use fv_agent_core::update::{check_arm64_elf, UpdateAssembly};
use fv_agent_proto::{base64_decode, GuestMessage, HostMessage};
use sha2::{Digest, Sha256};

use crate::log::log;

struct Staging {
    asm: UpdateAssembly,
    file: File,
    path: PathBuf,
}

static STAGING: Mutex<Option<Staging>> = Mutex::new(None);
static APPLYING: Mutex<bool> = Mutex::new(false);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Chemin de l'exécutable en cours.
fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("chemin de l'exécutable illisible : {e}"))
}

pub fn staged_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    exe.with_file_name(name)
}

fn fail(out: &SyncSender<GuestMessage>, message: String) {
    log("WARN", &format!("mise à jour de l'agent : {message}"));
    let _ = out.try_send(GuestMessage::UpdateResult { ok: false, message });
}

pub fn handle(msg: &HostMessage, out: &SyncSender<GuestMessage>) {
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
                if let Ok(exe) = current_exe() {
                    let _ = fs::remove_file(staged_path(&exe));
                }
                fail(out, m);
            }
        }
        HostMessage::UpdateAgentCommit { sha256, size } => {
            let Some(staging) = lock(&STAGING).take() else {
                fail(out, "aucun morceau reçu avant la validation".into());
                return;
            };
            {
                let mut busy = lock(&APPLYING);
                if *busy {
                    fail(
                        out,
                        "une mise à jour est déjà en cours d'application".into(),
                    );
                    return;
                }
                *busy = true;
            }
            let (sha256, size, out2) = (sha256.clone(), *size, out.clone());
            let spawned = std::thread::Builder::new()
                .name("fv-update".into())
                .spawn(move || {
                    // `commit` ne rend la main qu'en cas d'échec (sinon le processus est remplacé).
                    let m = commit(staging, &sha256, size, &out2);
                    *lock(&APPLYING) = false;
                    fail(&out2, m);
                });
            if let Err(e) = spawned {
                *lock(&APPLYING) = false;
                fail(out, format!("fil de mise à jour impossible : {e}"));
            }
        }
        _ => {}
    }
}

fn on_chunk(offset: u64, data_b64: &str) -> Result<(), String> {
    let data = base64_decode(data_b64).map_err(|e| format!("morceau illisible : {e}"))?;
    let mut guard = lock(&STAGING);
    let mut staging = match guard.take() {
        Some(s) => s,
        None => {
            if offset != 0 {
                return Err(format!(
                    "morceau hors séquence (offset {offset}, attendu 0) : mise à jour abandonnée"
                ));
            }
            let path = staged_path(&current_exe()?);
            let file = create(&path)?;
            Staging {
                asm: UpdateAssembly::new(),
                file,
                path,
            }
        }
    };
    let restart = staging.asm.push(offset, &data)?;
    if restart {
        staging.file = create(&staging.path)?;
    }
    staging
        .file
        .write_all(&data)
        .map_err(|e| format!("écriture de {} : {e}", staging.path.display()))?;
    *guard = Some(staging);
    Ok(())
}

fn create(path: &Path) -> Result<File, String> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(path)
        .map_err(|e| format!("création de {} : {e}", path.display()))
}

/// Relit le fichier écrit : taille, SHA-256 et en-tête ELF.
pub fn verify_file(path: &Path, sha256: &str, size: u64) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("relecture de {} : {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut head = Vec::new();
    let (mut total, mut buf) = (0u64, vec![0u8; 256 * 1024]);
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("relecture : {e}"))?;
        if n == 0 {
            break;
        }
        if head.len() < 64 {
            head.extend_from_slice(&buf[..n.min(64)]);
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    if total != size {
        return Err(format!("{total} octets sur le disque, {size} annoncés"));
    }
    let got = hex(&hasher.finalize());
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(format!("empreinte sur le disque {got}, annoncée {sha256}"));
    }
    check_arm64_elf(&head)?;
    Ok(got)
}

fn commit(mut s: Staging, sha256: &str, size: u64, out: &SyncSender<GuestMessage>) -> String {
    let exe = match current_exe() {
        Ok(e) => e,
        Err(m) => {
            let _ = fs::remove_file(&s.path);
            return m;
        }
    };
    let result = (|| -> Result<String, String> {
        s.file.flush().map_err(|e| format!("écriture : {e}"))?;
        s.file.sync_all().map_err(|e| format!("écriture : {e}"))?;
        drop(s.file);
        s.asm.finish(sha256, size)?;
        let got = verify_file(&s.path, sha256, size)?;
        fs::set_permissions(&s.path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("droits de {} : {e}", s.path.display()))?;
        fs::rename(&s.path, &exe)
            .map_err(|e| format!("remplacement de {} : {e}", exe.display()))?;
        Ok(got)
    })();
    match result {
        Err(m) => {
            let _ = fs::remove_file(&s.path);
            m
        }
        Ok(got) => {
            log(
                "INFO",
                &format!("mise à jour de l'agent : nouvel exécutable en place ({got}), relance"),
            );
            let _ = out.try_send(GuestMessage::UpdateResult {
                ok: true,
                message: format!("agent remplacé ({size} octets, {})", &got[..12]),
            });
            // Laisse partir la réponse (fil d'écriture) avant de relancer.
            std::thread::sleep(Duration::from_millis(1500));
            let err = Command::new(&exe).arg("run").exec();
            // `exec` ne revient qu'en cas d'échec : sortie en erreur, systemd relance l'unité.
            log("ERROR", &format!("relance impossible : {err}"));
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_elf(extra: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8; 64];
        v[..4].copy_from_slice(b"\x7fELF");
        v[4] = 2;
        v[5] = 1;
        v[18] = 183;
        v.extend_from_slice(extra);
        v
    }

    #[test]
    fn chemin_du_fichier_recu() {
        assert_eq!(
            staged_path(Path::new("/usr/local/sbin/fv-agent")),
            Path::new("/usr/local/sbin/fv-agent.new")
        );
    }

    #[test]
    fn verification_du_fichier_ecrit() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("agent.new");
        let data = fake_elf(b"contenu");
        fs::write(&p, &data).unwrap();
        let sha = hex(&Sha256::digest(&data));
        assert_eq!(verify_file(&p, &sha, data.len() as u64).unwrap(), sha);
        assert!(verify_file(&p, &sha, 3).unwrap_err().contains("annoncés"));
        assert!(verify_file(&p, &"0".repeat(64), data.len() as u64)
            .unwrap_err()
            .contains("empreinte"));
        // Fichier d'une autre architecture : jamais installé.
        let mut x86 = data.clone();
        x86[18] = 62;
        fs::write(&p, &x86).unwrap();
        let sha = hex(&Sha256::digest(&x86));
        assert!(verify_file(&p, &sha, x86.len() as u64)
            .unwrap_err()
            .contains("62"));
    }
}
