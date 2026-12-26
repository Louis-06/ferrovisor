//! Montage du dossier partagé du Mac (phase 3a) : connexion SMB vers `\\10.0.2.4\Mac`
//! (relayée par le moteur vers le smbd de l'hôte) mappée sur une lettre de lecteur, dans la session
//! de l'utilisateur (non élevée). Le mot de passe n'est jamais écrit dans le journal.

use std::collections::BTreeMap;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fv_agent_proto::{GuestMessage, Secret};
use windows_sys::Win32::NetworkManagement::WNet::{
    WNetAddConnection2W, WNetCancelConnection2W, WNetGetConnectionW, NETRESOURCEW,
    RESOURCETYPE_DISK,
};
use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};

use crate::logic::{
    drive_spec, mount_points_key, normalize_drive_letter, parse_unc, same_unc, wnet_error_text,
    Coalesce, Dedup, MOUNT_COALESCE, TRANSFER_TIMEOUT,
};
use crate::win::{log, send, wide};

const NO_ERROR: u32 = 0;
const ERROR_NOT_CONNECTED: u32 = 2250;
const ERROR_SESSION_CREDENTIAL_CONFLICT: u32 = 1219;
/// Le réseau « user » peut mettre quelques secondes à relayer la première connexion.
const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Un seul montage ou démontage à la fois.
static BUSY: Mutex<()> = Mutex::new(());

/// Partage « transfert » de l'hôte (glisser-déposer, phase 4a) : connexion SMB sans lettre de
/// lecteur, identifiants conservés pour la rétablir si elle tombe (jamais journalisés).
struct TransferTarget {
    unc: String,
    user: String,
    password: Secret,
}

static TRANSFER: Mutex<Option<TransferTarget>> = Mutex::new(None);

/// Dernières demandes de montage et de connexion de transfert (rafales de `Hello` côté hôte :
/// une demande identique en moins de `MOUNT_COALESCE` n'est pas refaite).
/// Une par lecteur : chaque dossier partagé a le sien.
static MOUNT_DEDUP: Mutex<BTreeMap<String, Coalesce>> = Mutex::new(BTreeMap::new());
static TRANSFER_DEDUP: Mutex<Coalesce> = Mutex::new(Coalesce::new());

/// Chemin UNC du partage de transfert, une fois `MountTransfer` reçu.
pub fn transfer_unc() -> Option<String> {
    TRANSFER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|t| t.unc.clone())
}

/// Lance la connexion au partage de transfert dans un fil (voir `spawn_mount`).
pub fn spawn_mount_transfer(unc: String, user: String, password: Secret) {
    log(
        "INFO",
        &format!("transfert demandé : {unc} (utilisateur {user})"),
    );
    if parse_unc(&unc).is_none() {
        let message = format!("chemin réseau invalide : « {unc} »");
        log("WARN", &message);
        send(GuestMessage::TransferResult { ok: false, message });
        return;
    }
    let key = format!("{unc}|{user}|{}", password.expose());
    *TRANSFER.lock().unwrap_or_else(|e| e.into_inner()) = Some(TransferTarget {
        unc,
        user,
        password,
    });
    match TRANSFER_DEDUP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin(&key, Instant::now(), MOUNT_COALESCE)
    {
        Dedup::Run => {}
        Dedup::InFlight => {
            log(
                "INFO",
                "transfert : demande identique déjà en cours, ignorée",
            );
            return;
        }
        Dedup::Replay(ok, message) => {
            log(
                "INFO",
                "transfert : demande identique récente, résultat rejoué",
            );
            send(GuestMessage::TransferResult { ok, message });
            return;
        }
    }
    let spawned = std::thread::Builder::new()
        .name("fv-transfer".into())
        .spawn(move || {
            let _g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
            let (ok, message) = match connect_transfer() {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            };
            log(
                if ok { "INFO" } else { "WARN" },
                &format!("transfert : {message}"),
            );
            TRANSFER_DEDUP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finish(&key, ok, &message);
            send(GuestMessage::TransferResult { ok, message });
        });
    if let Err(e) = spawned {
        log("ERROR", &format!("fil de transfert impossible : {e}"));
    }
}

/// Vérifie que `probe` (un chemin du partage de transfert) est joignable ; sinon rétablit la
/// connexion avec les identifiants mémorisés. À appeler hors du fil de lecture.
///
/// **Ne bloque jamais plus de `TRANSFER_TIMEOUT`** : `GetFileAttributesW` sur un UNC mort et
/// `WNetAddConnection2W` n'ont pas de délai propre (des dizaines de secondes, voire plus) et le
/// verrou `BUSY` peut être tenu par un montage lent ; tout se fait donc sur un fil jetable dont
/// on n'attend que `TRANSFER_TIMEOUT` (le fil, s'il reste bloqué, est abandonné). La connexion
/// se fait sans fenêtre : `WNetAddConnection2W` avec `dwFlags` = 0 (ni `CONNECT_INTERACTIVE` ni
/// `CONNECT_PROMPT`), identifiants fournis explicitement.
pub fn ensure_transfer(probe: &str) -> Result<(), String> {
    ensure_share(probe, None)
}

/// Chemin UNC de la boîte d'envoi (même serveur que le transfert), une fois `MountTransfer` reçu.
pub fn outbox_unc() -> Option<String> {
    crate::logic::outbox_unc(&transfer_unc()?)
}

/// Comme [`ensure_transfer`], pour la boîte d'envoi (écriture) : renvoie son chemin UNC une fois
/// la connexion vérifiée (rétablie au besoin).
pub fn ensure_outbox() -> Result<String, String> {
    let unc = outbox_unc().ok_or("partage de transfert non connecté (MountTransfer non reçu)")?;
    ensure_share(&unc, Some(unc.clone()))?;
    Ok(unc)
}

/// `probe` : chemin dont l'accessibilité prouve la connexion ; `outbox` : UNC de la boîte
/// d'envoi à rétablir (sinon le partage de transfert).
fn ensure_share(probe: &str, outbox: Option<String>) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let probe = probe.to_string();
    std::thread::Builder::new()
        .name("fv-transfer-check".into())
        .spawn(move || {
            let _ = tx.send(ensure_transfer_blocking(&probe, outbox.as_deref()));
        })
        .map_err(|e| format!("fil de vérification impossible : {e}"))?;
    match rx.recv_timeout(TRANSFER_TIMEOUT) {
        Ok(r) => r,
        Err(_) => Err(format!(
            "délai dépassé ({} s) : partage de transfert injoignable ou connexion SMB bloquée",
            TRANSFER_TIMEOUT.as_secs()
        )),
    }
}

fn ensure_transfer_blocking(probe: &str, outbox: Option<&str>) -> Result<(), String> {
    if accessible_path(probe) {
        return Ok(());
    }
    let _g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    // Un montage concurrent a pu rétablir la connexion pendant l'attente du verrou.
    if accessible_path(probe) {
        return Ok(());
    }
    match outbox {
        Some(unc) => connect_unc(unc)?,
        None => connect_transfer()?,
    };
    if accessible_path(probe) {
        Ok(())
    } else {
        Err("dépôt introuvable dans le partage de transfert (nettoyé par l'hôte ?)".into())
    }
}

fn accessible_path(path: &str) -> bool {
    let w = wide(path);
    // SAFETY: chaîne terminée par NUL.
    unsafe { GetFileAttributesW(w.as_ptr()) != INVALID_FILE_ATTRIBUTES }
}

/// Connexion sans lettre (`lpLocalName` nul) au partage mémorisé. Idempotente : Windows rend
/// succès si la connexion existe déjà. Appelé avec `BUSY` tenu.
fn connect_transfer() -> Result<String, String> {
    let unc = transfer_unc().ok_or("partage de transfert non configuré")?;
    let result = connect_unc(&unc);
    // La boîte d'envoi (même serveur, mêmes identifiants) : au mieux, son échec n'empêche pas le
    // glisser-déposer Mac → Windows. Elle est de toute façon rétablie à chaque export.
    if result.is_ok() {
        if let Some(outbox) = crate::logic::outbox_unc(&unc) {
            match connect_unc(&outbox) {
                Ok(m) => log("INFO", &format!("boîte d'envoi : {m}")),
                Err(e) => log("INFO", &format!("boîte d'envoi non connectée : {e}")),
            }
        }
    }
    result
}

/// Connexion sans lettre (`lpLocalName` nul) à `unc` avec les identifiants du transfert.
fn connect_unc(unc: &str) -> Result<String, String> {
    let (user, password) = {
        let g = TRANSFER.lock().unwrap_or_else(|e| e.into_inner());
        let t = g.as_ref().ok_or("partage de transfert non configuré")?;
        (t.user.clone(), t.password.clone())
    };
    let unc = unc.to_string();
    let remote = wide(&unc);
    let mut wuser = wide(&user);
    let mut wpass = wide(password.expose());
    let mut result = Err(String::new());
    for attempt in 1..=ATTEMPTS {
        let mut nr: NETRESOURCEW = unsafe { std::mem::zeroed() };
        nr.dwType = RESOURCETYPE_DISK;
        nr.lpRemoteName = remote.as_ptr().cast_mut();
        // SAFETY: structure et chaînes (terminées par NUL) valides pendant l'appel ; pas de
        // lettre de lecteur, pas de CONNECT_UPDATE_PROFILE.
        let rc = unsafe { WNetAddConnection2W(&nr, wpass.as_ptr(), wuser.as_ptr(), 0) };
        if rc == NO_ERROR {
            result = Ok(format!("connecté à {unc}"));
            break;
        }
        log(
            "INFO",
            &format!(
                "WNetAddConnection2W (transfert) : code {rc} (essai {attempt}/{ATTEMPTS}) : {}",
                wnet_error_text(rc)
            ),
        );
        result = Err(wnet_error_text(rc));
        if matches!(rc, 5 | 85 | 86 | 1219 | 1326) || attempt == ATTEMPTS {
            break;
        }
        std::thread::sleep(RETRY_DELAY);
    }
    wpass.iter_mut().for_each(|c| *c = 0);
    wuser.iter_mut().for_each(|c| *c = 0);
    result
}

/// Lance le montage dans un fil (l'ouverture de session SMB peut durer des secondes : on ne
/// bloque pas la lecture du canal de l'hôte).
pub fn spawn_mount(unc: String, user: String, password: Secret, letter: String, label: String) {
    let key = format!("{unc}|{user}|{letter}|{label}|{}", password.expose());
    let step = MOUNT_DEDUP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(letter.clone())
        .or_insert_with(Coalesce::new)
        .begin(&key, Instant::now(), MOUNT_COALESCE);
    match step {
        Dedup::Run => {}
        Dedup::InFlight => {
            log("INFO", "montage : demande identique déjà en cours, ignorée");
            return;
        }
        Dedup::Replay(ok, message) => {
            log(
                "INFO",
                "montage : demande identique récente, résultat rejoué",
            );
            send(GuestMessage::MountResult {
                ok,
                letter,
                message,
            });
            return;
        }
    }
    log(
        "INFO",
        &format!("montage demandé : {unc} sur {letter} (utilisateur {user})"),
    );
    let spawned = std::thread::Builder::new()
        .name("fv-mount".into())
        .spawn(move || {
            let _g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
            let (ok, message) = match mount(&unc, &user, password.expose(), &letter, &label) {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            };
            log(
                if ok { "INFO" } else { "WARN" },
                &format!("montage de {unc} : {message}"),
            );
            MOUNT_DEDUP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(letter.clone())
                .or_insert_with(Coalesce::new)
                .finish(&key, ok, &message);
            send(GuestMessage::MountResult {
                ok,
                letter,
                message,
            });
        });
    if let Err(e) = spawned {
        log("ERROR", &format!("fil de montage impossible : {e}"));
    }
}

/// Lance le démontage dans un fil.
pub fn spawn_unmount(letter: String) {
    log("INFO", &format!("démontage demandé : {letter}"));
    // Un remontage juste après ne doit pas être pris pour un doublon.
    MOUNT_DEDUP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&letter);
    let _ = std::thread::Builder::new()
        .name("fv-unmount".into())
        .spawn(move || {
            let _g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
            let (ok, message) = match unmount(&letter) {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            };
            log(
                if ok { "INFO" } else { "WARN" },
                &format!("démontage de {letter} : {message}"),
            );
            send(GuestMessage::MountResult {
                ok,
                letter,
                message,
            });
        });
}

/// Chemin distant actuellement associé au lecteur, s'il y en a un.
fn connection_of(drive: &[u16]) -> Result<String, u32> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `drive` est terminé par NUL ; `buf` et `len` sont valides pour l'appel.
    let rc = unsafe { WNetGetConnectionW(drive.as_ptr(), buf.as_mut_ptr(), &mut len) };
    if rc != NO_ERROR {
        return Err(rc);
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(String::from_utf16_lossy(&buf[..n]))
}

fn accessible(letter: char) -> bool {
    let root = wide(&format!("{letter}:\\"));
    // SAFETY: chaîne terminée par NUL.
    unsafe { GetFileAttributesW(root.as_ptr()) != INVALID_FILE_ATTRIBUTES }
}

fn cancel(name: &[u16]) -> u32 {
    // SAFETY: `name` est terminé par NUL. Pas de CONNECT_UPDATE_PROFILE ; déconnexion forcée.
    unsafe { WNetCancelConnection2W(name.as_ptr(), 0, 1) }
}

fn mount(
    unc: &str,
    user: &str,
    password: &str,
    letter: &str,
    label: &str,
) -> Result<String, String> {
    let letter = normalize_drive_letter(letter)
        .ok_or_else(|| format!("lettre de lecteur refusée : « {letter} »"))?;
    parse_unc(unc).ok_or_else(|| format!("chemin réseau invalide : « {unc} »"))?;
    let drive = wide(&drive_spec(letter));
    let remote = wide(unc);

    // Déjà monté au bon endroit et joignable : rien à faire (idempotent, appelé à chaque Hello).
    match connection_of(&drive) {
        Ok(current) if same_unc(&current, unc) && accessible(letter) => {
            set_label(unc, label);
            return Ok(format!("déjà monté sur {letter}:"));
        }
        Ok(_) => {
            // Autre cible, ou connexion morte (VM restaurée, smbd relancé) : on la remplace.
            let rc = cancel(&drive);
            if rc != NO_ERROR && rc != ERROR_NOT_CONNECTED {
                return Err(format!(
                    "{letter}: occupé, déconnexion impossible : {}",
                    wnet_error_text(rc)
                ));
            }
        }
        Err(_) => {}
    }

    let mut wuser = wide(user);
    let mut wpass = wide(password);
    let mut result = Err(String::new());
    for attempt in 1..=ATTEMPTS {
        let mut nr: NETRESOURCEW = unsafe { std::mem::zeroed() };
        nr.dwType = RESOURCETYPE_DISK;
        nr.lpLocalName = drive.as_ptr().cast_mut();
        nr.lpRemoteName = remote.as_ptr().cast_mut();
        // SAFETY: structure et chaînes (terminées par NUL) valides pendant l'appel ; flags = 0 :
        // pas de CONNECT_UPDATE_PROFILE, la connexion n'est pas mémorisée entre les sessions
        // (l'agent la refait à chaque ouverture de session).
        let mut rc = unsafe { WNetAddConnection2W(&nr, wpass.as_ptr(), wuser.as_ptr(), 0) };
        if rc == ERROR_SESSION_CREDENTIAL_CONFLICT {
            // Une connexion existe déjà vers ce serveur avec d'autres identifiants.
            cancel(&remote);
            // SAFETY: idem.
            rc = unsafe { WNetAddConnection2W(&nr, wpass.as_ptr(), wuser.as_ptr(), 0) };
        }
        if rc == NO_ERROR {
            result = Ok(());
            break;
        }
        log(
            "INFO",
            &format!(
                "WNetAddConnection2W : code {rc} (essai {attempt}/{ATTEMPTS}) : {}",
                wnet_error_text(rc)
            ),
        );
        result = Err(wnet_error_text(rc));
        // Erreurs définitives : inutile de réessayer.
        if matches!(rc, 5 | 85 | 86 | 1326) || attempt == ATTEMPTS {
            break;
        }
        std::thread::sleep(RETRY_DELAY);
    }
    // Le mot de passe en clair ne doit pas survivre à l'appel.
    wpass.iter_mut().for_each(|c| *c = 0);
    wuser.iter_mut().for_each(|c| *c = 0);
    result?;
    set_label(unc, label);
    Ok(format!("monté sur {letter}:"))
}

fn unmount(letter: &str) -> Result<String, String> {
    let letter = normalize_drive_letter(letter)
        .ok_or_else(|| format!("lettre de lecteur refusée : « {letter} »"))?;
    let rc = cancel(&wide(&drive_spec(letter)));
    match rc {
        NO_ERROR => Ok(format!("{letter}: démonté")),
        ERROR_NOT_CONNECTED => Ok(format!("{letter}: n'était pas monté")),
        rc => Err(wnet_error_text(rc)),
    }
}

/// Étiquette du lecteur dans l'Explorateur : `_LabelFromReg` sous
/// `HKCU\…\Explorer\MountPoints2\##hôte#partage`. Meilleur effort.
fn set_label(unc: &str, label: &str) {
    let Some(key) = mount_points_key(unc) else {
        return;
    };
    let wkey = wide(&key);
    let mut hkey: HKEY = null_mut();
    // SAFETY: arguments valides ; la clé ouverte est fermée avant de sortir.
    unsafe {
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wkey.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut hkey,
            null_mut(),
        );
        if rc != NO_ERROR {
            log(
                "INFO",
                &format!("étiquette du lecteur non écrite (code {rc})"),
            );
            return;
        }
        let name = wide("_LabelFromReg");
        let value = wide(label);
        let rc = RegSetValueExW(
            hkey,
            name.as_ptr(),
            0,
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        );
        if rc != NO_ERROR {
            log(
                "INFO",
                &format!("étiquette du lecteur non écrite (code {rc})"),
            );
        }
        RegCloseKey(hkey);
    }
}
