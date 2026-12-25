//! Téléchargement HTTPS d'une image du catalogue : reprise (`Range`), progression, annulation,
//! essai des miroirs dans l'ordre, vérification de la somme épinglée avant de rendre le fichier.
//!
//! Le client est `ureq` + `rustls` (certificats racine de Mozilla embarqués) : aucun programme
//! externe. Les redirections sont suivies mais jamais vers du HTTP en clair.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::cache::{verify_file, Cache};
use crate::catalog::{Entry, Target};
use crate::CatalogError;

/// Variable d'environnement RÉSERVÉE AUX TESTS : base `http://127.0.0.1:PORT/` qui remplace
/// toutes les URL du catalogue (`<base><nom du fichier>`). Refusée si l'hôte n'est pas local.
pub const TEST_BASE_ENV: &str = "FV_CATALOG_TEST_BASE_URL";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Downloading,
    Verifying,
    Extracting,
}

/// Avancement d'une opération (téléchargement, vérification, extraction).
#[derive(Debug, Clone)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub bytes_per_sec: f64,
    /// Hôte (ou URL) utilisé pour le téléchargement.
    pub source: String,
}

impl Progress {
    pub fn fraction(&self) -> Option<f64> {
        (self.total > 0).then(|| (self.done as f64 / self.total as f64).clamp(0.0, 1.0))
    }
}

pub struct FetchOptions<'a> {
    pub progress: &'a dyn Fn(&Progress),
    pub cancel: &'a AtomicBool,
    /// Base d'URL de test ; `None` : lit [`TEST_BASE_ENV`].
    pub test_base: Option<String>,
}

/// Valeur de [`TEST_BASE_ENV`] si elle est définie.
pub fn test_base_from_env() -> Option<String> {
    std::env::var(TEST_BASE_ENV).ok().filter(|s| !s.is_empty())
}

/// Hôte local : 127.0.0.1, localhost ou [::1].
pub(crate) fn is_local_http(base: &str) -> bool {
    let Some(rest) = base.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    host.starts_with("127.0.0.1:")
        || host == "127.0.0.1"
        || host.starts_with("localhost:")
        || host.starts_with("[::1]")
}

/// URL effectives d'une entrée (la base de test remplace les URL officielles).
pub fn effective_urls(e: &Entry, test_base: Option<&str>) -> Result<Vec<String>, CatalogError> {
    match test_base {
        Some(b) => {
            if !is_local_http(b) {
                return Err(CatalogError::Invalid(format!(
                    "{TEST_BASE_ENV} doit désigner un serveur local (http://127.0.0.1:port/), pas « {b} »"
                )));
            }
            let mut b = b.to_string();
            if !b.ends_with('/') {
                b.push('/');
            }
            Ok(vec![format!("{b}{}", e.file_name)])
        }
        None => Ok(e.urls.iter().map(|u| (*u).to_string()).collect()),
    }
}

fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
        .to_string()
}

/// Fournisseur TLS `ring` : sans cmake ni grosse bibliothèque C (aws-lc). rustls le déclare
/// obsolète faute d'échange de clés post-quantique ; sans effet ici : les images sont publiques et
/// leur intégrité repose sur la somme épinglée, pas sur la confidentialité du transport.
#[allow(deprecated)]
fn tls_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    std::sync::Arc::new(rustls::crypto::ring::default_provider())
}

pub(crate) fn agent(allow_http: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(!allow_http)
        .max_redirects(5)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .user_agent("Ferrovisor (+https://github.com/Louis-06/ferrovisor)")
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .unversioned_rustls_crypto_provider(tls_provider())
                .build(),
        )
        .build()
        .into()
}

/// Garantit la présence de l'image `e` dans le cache, vérifiée, et renvoie son chemin.
///
/// * fichier déjà présent : sa somme est vérifiée, aucun accès réseau ; somme fausse : erreur, le
///   fichier n'est PAS supprimé (c'est `Cache::remove` ou `fvctl images remove` qui s'en charge) ;
/// * sinon : téléchargement dans `<fichier>.part` (repris s'il existe), vérification de la taille
///   et de la somme, puis renommage. Une somme fausse supprime le `.part` (jamais de fichier non
///   vérifié dans le cache).
pub fn fetch(e: &Entry, cache: &Cache, opts: &FetchOptions<'_>) -> Result<PathBuf, CatalogError> {
    let base = opts.test_base.clone().or_else(test_base_from_env);
    let urls = effective_urls(e, base.as_deref())?;
    fetch_from(e, cache, opts, &urls, base.is_some())
}

/// [`fetch`] avec la liste d'URL explicite (testable sans variable d'environnement).
pub(crate) fn fetch_from(
    e: &Entry,
    cache: &Cache,
    opts: &FetchOptions<'_>,
    urls: &[String],
    allow_http: bool,
) -> Result<PathBuf, CatalogError> {
    fetch_target(&e.target(), cache, opts, urls, allow_http)
}

/// Télécharge un fichier quelconque épinglé (taille et somme connues) dans `cache` : même moteur
/// que [`fetch`] (reprise, miroirs, somme vérifiée avant renommage), sans passer par le
/// catalogue. Si `base_test` (ou [`TEST_BASE_ENV`]) est définie, elle remplace `urls` par
/// `<base><nom du fichier>` ; elle doit désigner 127.0.0.1.
pub fn fetch_file(
    t: &Target<'_>,
    cache: &Cache,
    opts: &FetchOptions<'_>,
    urls: &[String],
) -> Result<PathBuf, CatalogError> {
    let base = opts.test_base.clone().or_else(test_base_from_env);
    match base {
        Some(b) => {
            if !is_local_http(&b) {
                return Err(CatalogError::Invalid(format!(
                    "{TEST_BASE_ENV} doit désigner un serveur local (http://127.0.0.1:port/), pas « {b} »"
                )));
            }
            let sep = if b.ends_with('/') { "" } else { "/" };
            let urls = [format!("{b}{sep}{}", t.file_name)];
            fetch_target(t, cache, opts, &urls, true)
        }
        None => fetch_target(t, cache, opts, urls, false),
    }
}

/// Cœur commun de [`fetch`] et [`fetch_file`].
pub(crate) fn fetch_target(
    e: &Target<'_>,
    cache: &Cache,
    opts: &FetchOptions<'_>,
    urls: &[String],
    allow_http: bool,
) -> Result<PathBuf, CatalogError> {
    fs::create_dir_all(cache.dir())
        .map_err(|er| CatalogError::path_io("création de", cache.dir(), er))?;
    let dest = cache.dir().join(e.file_name);
    // En cache et intact : jamais de réseau, mais la somme est toujours relue. Abîmé (ou republié) : on
    // le retélécharge ; il n'est remplacé qu'à la fin, par un fichier vérifié.
    let intact = || match cache.verify_target(e, opts.cancel, opts.progress) {
        Ok(_) => Ok(true),
        Err(CatalogError::Checksum { .. } | CatalogError::Size { .. }) => Ok(false),
        Err(er) => Err(er),
    };
    if dest.is_file() && intact()? {
        return Ok(dest);
    }
    let part = cache.dir().join(format!("{}.part", e.file_name));
    // L'app et `fvctl` ne doivent pas écrire le même fichier en même temps ; tombe avec `_lock`.
    let lock_path = cache.dir().join(format!("{}.lock", e.file_name));
    let _lock = lock_download(&lock_path)
        .map_err(|er| CatalogError::path_io("verrou de", &lock_path, er))?
        .ok_or_else(|| {
            CatalogError::Network(format!(
                "{} est déjà en cours de téléchargement ailleurs (l'app ou fvctl)",
                e.file_name
            ))
        })?;
    if dest.is_file() && intact()? {
        // Fini par l'autre entre-temps.
        return Ok(dest);
    }
    let ag = agent(allow_http);
    let mut errors: Vec<String> = Vec::new();
    let mut complete = fs::metadata(&part).is_ok_and(|m| m.len() == e.size);
    if !complete {
        'mirrors: for url in urls {
            // Trois essais par miroir sans progrès (la reprise continue où l'on s'est arrêté) ; un
            // refus HTTP passe directement au miroir suivant. `timeout_recv_body` borne la durée de
            // chaque passage : sur une connexion lente, une grosse image en demande beaucoup.
            let len = || fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            let (mut attempt, mut best) = (0, len());
            while attempt < 3 {
                attempt += 1;
                if opts.cancel.load(Ordering::Relaxed) {
                    return Err(CatalogError::Cancelled);
                }
                match download_once(&ag, e, url, &part, opts) {
                    Ok(()) => {
                        complete = true;
                        break 'mirrors;
                    }
                    Err(DlError::Fatal(er)) => return Err(er),
                    Err(DlError::NextMirror(m)) => {
                        errors.push(format!("{} : {m}", host_of(url)));
                        continue 'mirrors;
                    }
                    Err(DlError::Retry(_)) if len() > best => (attempt, best) = (0, len()),
                    Err(DlError::Retry(m)) => {
                        errors.push(format!("{} (essai {attempt}) : {m}", host_of(url)));
                    }
                }
            }
        }
    }
    if !complete {
        return Err(CatalogError::Network(format!(
            "téléchargement de {} impossible : {}",
            e.file_name,
            errors.join(" ; ")
        )));
    }
    // Taille puis somme sur le `.part` ; jamais de renommage avant.
    let len = fs::metadata(&part)
        .map_err(|er| CatalogError::path_io("lecture de", &part, er))?
        .len();
    if len != e.size {
        let _ = fs::remove_file(&part);
        return Err(CatalogError::Size {
            file: e.file_name.into(),
            expected: e.size,
            actual: len,
        });
    }
    if let Err(er) = verify_file(e, &part, opts.cancel, opts.progress) {
        if !matches!(er, CatalogError::Cancelled) {
            let _ = fs::remove_file(&part);
        }
        return Err(er);
    }
    fs::File::open(&part)
        .and_then(|f| f.sync_all())
        .map_err(|er| CatalogError::path_io("synchronisation de", &part, er))?;
    fs::rename(&part, &dest).map_err(|er| CatalogError::path_io("renommage de", &part, er))?;
    Ok(dest)
}

/// Verrou d'un téléchargement ; `None` : un autre processus (ou fil) le tient.
fn lock_download(path: &std::path::Path) -> std::io::Result<Option<fs::File>> {
    use std::os::fd::AsRawFd;
    let f = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // SAFETY: descripteur ouvert, valide pendant l'appel.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(f));
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(e)
    }
}

enum DlError {
    /// Annulation, erreur locale : on s'arrête.
    Fatal(CatalogError),
    /// Refus ou réponse inadaptée de ce serveur : essayer le miroir suivant.
    NextMirror(String),
    /// Coupure : nouvel essai (reprise) sur le même serveur.
    Retry(String),
}

fn local<T>(r: Result<T, std::io::Error>, what: &str, p: &std::path::Path) -> Result<T, DlError> {
    r.map_err(|er| DlError::Fatal(CatalogError::path_io(what, p, er)))
}

/// Un passage de téléchargement depuis `url`, en reprenant le `.part` s'il existe.
fn download_once(
    ag: &ureq::Agent,
    e: &Target<'_>,
    url: &str,
    part: &std::path::Path,
    opts: &FetchOptions<'_>,
) -> Result<(), DlError> {
    let mut have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if have > e.size {
        local(fs::remove_file(part), "suppression de", part)?;
        have = 0;
    }
    let host = host_of(url);
    let report = |phase, done, bps: f64| {
        (opts.progress)(&Progress {
            phase,
            done,
            total: e.size,
            bytes_per_sec: bps,
            source: host.clone(),
        });
    };
    report(Phase::Connecting, have, 0.0);
    let mut req = ag.get(url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let resp = req
        .call()
        .map_err(|er| DlError::NextMirror(format!("connexion impossible ({er})")))?;
    let status = resp.status().as_u16();
    let content_length: Option<u64> = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    match status {
        200 => {
            // Le serveur ignore `Range` (ou rien à reprendre) : on repart de zéro.
            if let Some(cl) = content_length {
                if cl != e.size {
                    return Err(DlError::NextMirror(format!(
                        "taille annoncée {cl} au lieu de {} (page de blocage ou autre fichier ?)",
                        e.size
                    )));
                }
            }
            have = 0;
        }
        206 => {
            let start = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes "))
                .and_then(|v| v.split('-').next())
                .and_then(|v| v.parse::<u64>().ok());
            if start != Some(have) || have == 0 {
                return Err(DlError::NextMirror("réponse partielle incohérente".into()));
            }
        }
        416 => {
            // Plage refusée : le `.part` est inutilisable.
            local(fs::remove_file(part), "suppression de", part)?;
            return Err(DlError::Retry(
                "plage refusée, reprise depuis le début".into(),
            ));
        }
        s => return Err(DlError::NextMirror(format!("HTTP {s}"))),
    }
    let mut f = if have == 0 {
        local(
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part),
            "création de",
            part,
        )?
    } else {
        local(
            OpenOptions::new().append(true).open(part),
            "ouverture de",
            part,
        )?
    };
    let mut body = resp.into_body().into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let started = Instant::now();
    let base_have = have;
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut done = have;
    report(Phase::Downloading, done, 0.0);
    loop {
        if opts.cancel.load(Ordering::Relaxed) {
            let _ = f.flush();
            return Err(DlError::Fatal(CatalogError::Cancelled));
        }
        let n = match body.read(&mut buf) {
            Ok(n) => n,
            Err(er) => {
                let _ = f.flush();
                return Err(DlError::Retry(format!("connexion interrompue ({er})")));
            }
        };
        if n == 0 {
            break;
        }
        if done + n as u64 > e.size {
            return Err(DlError::NextMirror(
                "le serveur envoie plus que la taille épinglée".into(),
            ));
        }
        local(f.write_all(&buf[..n]), "écriture de", part)?;
        done += n as u64;
        if last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            let bps = (done - base_have) as f64 / started.elapsed().as_secs_f64().max(1e-3);
            report(Phase::Downloading, done, bps);
        }
    }
    local(f.flush(), "écriture de", part)?;
    let bps = (done - base_have) as f64 / started.elapsed().as_secs_f64().max(1e-3);
    report(Phase::Downloading, done, bps);
    if done != e.size {
        return Err(DlError::Retry(format!(
            "flux terminé trop tôt ({done} octets sur {})",
            e.size
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Checksum, Format};

    /// Essai réel (réseau) : poignée de main TLS avec le fournisseur `ring` et les racines webpki.
    /// `cargo test -p fv-catalog -- --ignored https_reel`
    #[test]
    #[ignore = "accède à Internet"]
    fn https_reel_avec_ring() {
        let mut r = agent(false)
            .get("https://cloud-images.ubuntu.com/releases/26.04/release/SHA256SUMS")
            .call()
            .expect("HTTPS");
        assert_eq!(r.status(), 200);
        let body = r.body_mut().read_to_string().unwrap();
        assert!(body.contains("server-cloudimg-arm64.img"));
        // HTTP refusé quand https_only.
        assert!(agent(false)
            .get("http://cloud-images.ubuntu.com/")
            .call()
            .is_err());
    }
    use crate::testserver::{Fault, TestServer};
    use fv_config::LinuxDistro;
    use sha2::{Digest, Sha256};
    use std::cell::RefCell;

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    fn entry(name: &str, data: &[u8]) -> Entry {
        let sum: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Entry {
            id: leak(format!("test-{name}")),
            distro: LinuxDistro::Other,
            name: "Essai",
            version: "1",
            file_name: leak(name.to_string()),
            urls: &["https://exemple.invalid/x"],
            size: data.len() as u64,
            checksum: Checksum::Sha256(leak(sum)),
            sums_url: "",
            signature: None,
            format: Format::Qcow2,
            admin_groups: &["sudo"],
            default_user: "x",
            secure_boot: false,
            min_disk_gib: 1,
            rolling: false,
            note: "",
        }
    }

    fn payload() -> Vec<u8> {
        (0..3_000_000u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect()
    }

    struct Env {
        srv_dir: tempfile::TempDir,
        cache_dir: tempfile::TempDir,
        server: TestServer,
        data: Vec<u8>,
        e: Entry,
    }

    fn env() -> Env {
        let srv_dir = tempfile::tempdir().unwrap();
        let data = payload();
        std::fs::write(srv_dir.path().join("img.qcow2"), &data).unwrap();
        let server = TestServer::start(srv_dir.path());
        let e = entry("img.qcow2", &data);
        Env {
            srv_dir,
            cache_dir: tempfile::tempdir().unwrap(),
            server,
            data,
            e,
        }
    }

    fn run(env: &Env, cancel: &AtomicBool) -> Result<PathBuf, CatalogError> {
        fetch(
            &env.e,
            &Cache::new(env.cache_dir.path()),
            &FetchOptions {
                progress: &|_| {},
                cancel,
                test_base: Some(env.server.base_url()),
            },
        )
    }

    #[test]
    fn telechargement_complet_verifie() {
        let env = env();
        let seen = RefCell::new(Vec::new());
        let p = fetch(
            &env.e,
            &Cache::new(env.cache_dir.path()),
            &FetchOptions {
                progress: &|p| seen.borrow_mut().push((p.phase, p.done)),
                cancel: &AtomicBool::new(false),
                test_base: Some(env.server.base_url()),
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), env.data);
        assert!(!env.cache_dir.path().join("img.qcow2.part").exists());
        let seen = seen.into_inner();
        assert!(seen.iter().any(|(ph, _)| *ph == Phase::Downloading));
        assert!(seen
            .iter()
            .any(|(ph, d)| *ph == Phase::Verifying && *d == env.e.size));
        // Deuxième appel : en cache, vérifié, aucune requête de plus.
        let n = env.server.requests().len();
        run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(env.server.requests().len(), n);
    }

    #[test]
    fn reprise_avec_range() {
        let env = env();
        let half = env.data.len() / 3;
        std::fs::write(
            env.cache_dir.path().join("img.qcow2.part"),
            &env.data[..half],
        )
        .unwrap();
        let p = run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), env.data);
        assert_eq!(
            env.server.requests(),
            vec![("img.qcow2".to_string(), Some(half as u64))]
        );
    }

    #[test]
    fn serveur_qui_ignore_range_repart_de_zero() {
        let env = env();
        env.server.set_fault("img.qcow2", Fault::IgnoreRange);
        std::fs::write(
            env.cache_dir.path().join("img.qcow2.part"),
            &env.data[..1000],
        )
        .unwrap();
        let p = run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), env.data);
    }

    #[test]
    fn coupure_puis_reprise_automatique() {
        let env = env();
        env.server.set_fault("img.qcow2", Fault::CutOnce(1_000_000));
        let p = run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), env.data);
        let r = env.server.requests();
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(r[0].1, None);
        assert!(r[1].1.is_some_and(|s| s > 0 && s <= 1_000_000));
    }

    /// Connexion lente : bien plus de trois passages, chacun avance.
    #[test]
    fn beaucoup_de_passages_qui_avancent() {
        let env = env();
        let step = env.data.len() as u64 / 10 + 1;
        env.server.set_fault("img.qcow2", Fault::CutAlways(step));
        let p = run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), env.data);
        assert!(env.server.requests().len() >= 10);
        // Sans progrès, trois essais seulement.
        let env = self::env();
        env.server.set_fault("img.qcow2", Fault::CutAlways(0));
        assert!(run(&env, &AtomicBool::new(false)).is_err());
        assert_eq!(env.server.requests().len(), 3);
    }

    #[test]
    fn somme_fausse_refusee_sans_fichier_final() {
        let mut env = env();
        let mut bad = env.data.clone();
        bad[12345] ^= 0xff;
        std::fs::write(env.srv_dir.path().join("img.qcow2"), &bad).unwrap();
        let e = run(&env, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(e, CatalogError::Checksum { .. }), "{e}");
        assert!(e.to_string().contains("refusé"));
        assert!(!env.cache_dir.path().join("img.qcow2").exists());
        assert!(!env.cache_dir.path().join("img.qcow2.part").exists());
        env.data = bad;
    }

    #[test]
    fn fichier_abime_du_cache_retelecharge_et_garde_si_le_reseau_manque() {
        let env = env();
        let mut bad = env.data.clone();
        bad[7] ^= 1;
        let path = env.cache_dir.path().join("img.qcow2");
        for abime in [bad.as_slice(), b"court"] {
            std::fs::write(&path, abime).unwrap();
            // Serveur en panne : erreur, et le fichier n'est pas touché.
            env.server.set_fault("img.qcow2", Fault::Status(500));
            assert!(run(&env, &AtomicBool::new(false)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), abime);
            env.server.clear_faults();
            assert_eq!(run(&env, &AtomicBool::new(false)).unwrap(), path);
            assert_eq!(std::fs::read(&path).unwrap(), env.data);
        }
        // Intact : plus aucune requête.
        let n = env.server.requests().len();
        run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(env.server.requests().len(), n);
    }

    #[test]
    fn erreurs_http_et_page_de_blocage() {
        let env = env();
        for f in [
            Fault::Status(404),
            Fault::Status(403),
            Fault::Status(500),
            Fault::Html,
        ] {
            env.server.set_fault("img.qcow2", f);
            let e = run(&env, &AtomicBool::new(false)).unwrap_err();
            assert!(matches!(e, CatalogError::Network(_)), "{f:?} : {e}");
            assert!(!env.cache_dir.path().join("img.qcow2").exists());
        }
        let msg = {
            env.server.set_fault("img.qcow2", Fault::Status(403));
            run(&env, &AtomicBool::new(false)).unwrap_err().to_string()
        };
        assert!(
            msg.contains("HTTP 403") && msg.contains("127.0.0.1"),
            "{msg}"
        );
        // Une fois la panne levée, le téléchargement réussit.
        env.server.clear_faults();
        run(&env, &AtomicBool::new(false)).unwrap();
    }

    #[test]
    fn miroir_suivant_apres_refus() {
        let env = env();
        env.server.set_fault("bloque", Fault::Status(403));
        let base = env.server.base_url();
        let urls = vec![format!("{base}bloque"), format!("{base}img.qcow2")];
        let p = fetch_from(
            &env.e,
            &Cache::new(env.cache_dir.path()),
            &FetchOptions {
                progress: &|_| {},
                cancel: &AtomicBool::new(false),
                test_base: None,
            },
            &urls,
            true,
        )
        .unwrap();
        assert_eq!(std::fs::read(p).unwrap(), env.data);
        let names: Vec<_> = env.server.requests().into_iter().map(|r| r.0).collect();
        assert_eq!(names, ["bloque", "img.qcow2"]);
    }

    #[test]
    fn annulation_garde_le_part_reprenable() {
        let env = env();
        let cancel = AtomicBool::new(false);
        let cache = Cache::new(env.cache_dir.path());
        let r = fetch(
            &env.e,
            &cache,
            &FetchOptions {
                progress: &|p| {
                    if p.phase == Phase::Downloading && p.done > 0 {
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
                cancel: &cancel,
                test_base: Some(env.server.base_url()),
            },
        );
        assert!(matches!(r, Err(CatalogError::Cancelled)), "{r:?}");
        let part = std::fs::metadata(env.cache_dir.path().join("img.qcow2.part"))
            .unwrap()
            .len();
        assert!(part > 0 && part < env.e.size);
        assert!(!env.cache_dir.path().join("img.qcow2").exists());
        assert!(matches!(
            cache.state(&env.e),
            crate::cache::CacheState::Partial { .. }
        ));
        // Reprise après annulation.
        let p = run(&env, &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), env.data);
    }

    #[test]
    fn base_de_test_non_locale_refusee() {
        let e = entry("a", b"x");
        for b in [
            "https://exemple.org/",
            "http://192.168.1.2:80/",
            "http://127.0.0.1.evil.org/",
        ] {
            assert!(effective_urls(&e, Some(b)).is_err(), "{b}");
        }
        assert_eq!(
            effective_urls(&e, Some("http://127.0.0.1:8080")).unwrap(),
            ["http://127.0.0.1:8080/a"]
        );
        assert_eq!(
            effective_urls(&e, None).unwrap(),
            ["https://exemple.invalid/x"]
        );
    }

    #[test]
    fn redirections_https_seulement() {
        // Hors base de test, `https_only` est actif : un lien http:// est refusé par le client.
        let ag = agent(false);
        let r = ag.get("http://127.0.0.1:9/x").call();
        assert!(r.is_err());
    }
}
