//! Recherche d'une version plus récente de l'app sur la page GitHub du projet.
//!
//! La recherche est une seule requête HTTPS anonyme, sans version installée, identifiant ni donnée
//! du Mac. L'image disque n'est téléchargée qu'à la demande, puis comparée à la somme publiée à
//! côté d'elle ; elle n'est jamais installée ici. La réponse de GitHub n'est pas digne de
//! confiance : taille bornée, étiquette validée, adresses reconstruites ici (jamais lues).
//!
//! La somme protège d'un fichier abîmé, pas d'une publication falsifiée : les deux viennent du
//! même endroit. macOS garde donc son contrôle habituel (l'app marque l'image « téléchargée »).

use std::cmp::Ordering;
use std::path::PathBuf;

use crate::{fetch, Cache, CatalogError, Checksum, FetchOptions, Target};

const API: &str = "https://api.github.com/repos/Louis-06/ferrovisor/releases?per_page=20";
const PAGE: &str = "https://github.com/Louis-06/ferrovisor/releases/tag/";
const FILES: &str = "https://github.com/Louis-06/ferrovisor/releases/download/";
const MAX_BODY: u64 = 2 << 20;
const MAX_NOTES: usize = 20_000;
const MAX_DMG: u64 = 2 << 30;

/// Version publiée plus récente que celle qui tourne.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRelease {
    pub version: String,
    pub url: String,
    /// Notes de version (Markdown), telles que publiées : à afficher comme du texte.
    pub notes: String,
    /// Taille de l'image disque ; `None` : pas (encore) publiée avec sa somme.
    pub dmg_size: Option<u64>,
}

/// Nom de l'image disque d'une version, comme `cargo xtask dmg` la produit.
fn dmg_name(version: &str) -> String {
    format!("Ferrovisor-{version}-arm64.dmg")
}

/// `1.2.3` ou `1.2.3-alpha.4` (précédence de SemVer ; métadonnées `+…` refusées).
#[derive(Debug, PartialEq, Eq)]
struct Version<'a> {
    core: [u64; 3],
    pre: Vec<&'a str>,
}

fn parse(s: &str) -> Option<Version<'_>> {
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, p.split('.').collect()),
        None => (s, Vec::new()),
    };
    let ident =
        |p: &&str| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_alphanumeric());
    if s.len() > 60 || !pre.iter().all(ident) {
        return None;
    }
    let mut n = [0; 3];
    let mut parts = core.split('.');
    for v in &mut n {
        let p = parts.next()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *v = p.parse().ok()?;
    }
    parts.next().is_none().then_some(Version { core: n, pre })
}

impl Ord for Version<'_> {
    fn cmp(&self, o: &Self) -> Ordering {
        self.core.cmp(&o.core).then_with(|| {
            // Sans suffixe, la version est finale : plus récente que ses préversions.
            match (self.pre.is_empty(), o.pre.is_empty()) {
                (true, true) => return Ordering::Equal,
                (true, false) => return Ordering::Greater,
                (false, true) => return Ordering::Less,
                (false, false) => {}
            }
            for (a, b) in self.pre.iter().zip(&o.pre) {
                let c = match (a.parse::<u64>(), b.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => a.cmp(b),
                };
                if c.is_ne() {
                    return c;
                }
            }
            self.pre.len().cmp(&o.pre.len())
        })
    }
}

impl PartialOrd for Version<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Choisit dans la réponse de GitHub la version la plus récente, si elle dépasse `current`.
/// Une version finale ne propose pas de préversion ; les brouillons sont ignorés.
fn newest(json: &[u8], current: &str) -> Result<Option<NewRelease>, CatalogError> {
    let list: Vec<serde_json::Value> = serde_json::from_slice(json)
        .map_err(|_| CatalogError::Network("réponse de GitHub illisible".into()))?;
    let Some(cur) = parse(current) else {
        return Ok(None);
    };
    let mut best: Option<(Version<'_>, &str, &serde_json::Value)> = None;
    for r in &list {
        if r["draft"].as_bool() == Some(true) {
            continue;
        }
        let Some(tag) = r["tag_name"].as_str() else {
            continue;
        };
        let Some(v) = parse(tag.strip_prefix('v').unwrap_or(tag)) else {
            continue;
        };
        let pre = r["prerelease"].as_bool() == Some(true) || !v.pre.is_empty();
        if (pre && cur.pre.is_empty()) || v <= cur {
            continue;
        }
        if best.as_ref().is_none_or(|(b, _, _)| v > *b) {
            best = Some((v, tag, r));
        }
    }
    Ok(best.map(|(_, tag, r)| {
        let version = tag.strip_prefix('v').unwrap_or(tag).to_string();
        let dmg = dmg_name(&version);
        let asset = |name: &str| {
            let a = r["assets"].as_array()?.iter().find(|a| a["name"] == name)?;
            a["size"].as_u64()
        };
        NewRelease {
            url: format!("{PAGE}{tag}"),
            notes: r["body"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(MAX_NOTES)
                .collect(),
            dmg_size: asset(&dmg)
                .filter(|s| (1..=MAX_DMG).contains(s))
                .filter(|_| asset(&format!("{dmg}.sha256")).is_some()),
            version,
        }
    }))
}

/// `<64 chiffres hexadécimaux>  <nom>`, le format de `shasum`.
fn parse_sum(text: &str, name: &str) -> Option<String> {
    let mut f = text.split_whitespace();
    let (sum, file) = (f.next()?, f.next()?);
    let ok = sum.len() == 64
        && sum.bytes().all(|b| b.is_ascii_hexdigit())
        && file.trim_start_matches('*') == name
        && f.next().is_none();
    ok.then(|| sum.to_ascii_lowercase())
}

/// Télécharge l'image disque de `release` dans `cache` et vérifie sa somme. Les images d'autres
/// versions déjà téléchargées là sont retirées.
pub fn download(
    release: &NewRelease,
    cache: &Cache,
    opts: &FetchOptions<'_>,
) -> Result<PathBuf, CatalogError> {
    let missing = || CatalogError::Network("cette version n'a pas d'image disque publiée".into());
    let v = &release.version;
    let size = release.dmg_size.ok_or_else(missing)?;
    if parse(v).is_none() {
        return Err(missing());
    }
    let name = dmg_name(v);
    let base = match opts.test_base.clone().or_else(fetch::test_base_from_env) {
        Some(b) if fetch::is_local_http(&b) => format!("{}/", b.trim_end_matches('/')),
        _ => format!("{FILES}v{v}/"),
    };
    let text = get(
        &format!("{base}{name}.sha256"),
        1024,
        base.starts_with("http://"),
    )?;
    let sum = parse_sum(&String::from_utf8_lossy(&text), &name)
        .ok_or_else(|| CatalogError::Network("somme de contrôle publiée illisible".into()))?;
    if let Ok(dir) = std::fs::read_dir(cache.dir()) {
        for e in dir.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("Ferrovisor-") && !n.starts_with(&name) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let target = Target {
        file_name: &name,
        size,
        checksum: Checksum::Sha256(&sum),
        hint: "",
    };
    let path = fetch::fetch_file(&target, cache, opts, &[format!("{base}{name}")])?;
    quarantine(&path).map_err(|source| CatalogError::Io {
        context: "marquage de l'image téléchargée".into(),
        source,
    })?;
    Ok(path)
}

/// Même marque qu'un fichier téléchargé par un navigateur : macOS contrôle l'app à l'ouverture.
fn quarantine(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let value = format!("0081;{now:08x};Ferrovisor;");
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: chemin, nom et valeur valides pendant l'appel.
    let r = unsafe {
        libc::setxattr(
            c.as_ptr(),
            QUARANTINE.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

const QUARANTINE: &std::ffi::CStr = c"com.apple.quarantine";

fn get(url: &str, limit: u64, allow_http: bool) -> Result<Vec<u8>, CatalogError> {
    let net = |e: ureq::Error| CatalogError::Network(e.to_string());
    let mut r = fetch::agent(allow_http)
        .get(url)
        .header("Accept", "application/vnd.github+json, */*")
        .call()
        .map_err(net)?;
    if r.status().as_u16() != 200 {
        return Err(CatalogError::Network(format!(
            "GitHub a répondu {}",
            r.status().as_u16()
        )));
    }
    r.body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(net)
}

/// Interroge GitHub (bloquant : jamais sur le fil de l'interface).
/// `FV_UPDATE_FROM` remplace la version installée (essais : proposer la version déjà publiée).
pub fn check(current: &str) -> Result<Option<NewRelease>, CatalogError> {
    let test = std::env::var("FV_UPDATE_FROM").ok();
    let current = test.as_deref().unwrap_or(current);
    newest(&get(API, MAX_BODY, false)?, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(json: &str, cur: &str) -> Option<String> {
        newest(json.as_bytes(), cur).unwrap().map(|r| r.version)
    }

    #[test]
    fn ordre_des_versions() {
        let l = [
            "1.0.0-alpha.1",
            "1.0.0-alpha.2",
            "1.0.0-alpha.10",
            "1.0.0-beta.1",
            "1.0.0",
            "1.0.1",
            "1.10.0",
            "2.0.0",
        ];
        for w in l.windows(2) {
            assert!(parse(w[0]) < parse(w[1]), "{w:?}");
        }
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "1.2.3-",
            "1.2.x",
            "1.2.3-a/../b",
            "1.2.3+x",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn choix_de_la_version() {
        let j = r#"[{"tag_name":"v1.0.0-alpha.3","prerelease":true},
            {"tag_name":"v9.0.0","draft":true},
            {"tag_name":"v1.0.0-alpha.2","prerelease":true},
            {"tag_name":"v2.0.0?x=<script>"},{"tag_name":null},{}]"#;
        assert_eq!(found(j, "1.0.0-alpha.1").as_deref(), Some("1.0.0-alpha.3"));
        assert_eq!(found(j, "1.0.0-alpha.3"), None);
        // Version finale : pas de préversion proposée.
        let k = r#"[{"tag_name":"v1.1.0-beta.1","prerelease":true},{"tag_name":"v1.0.1"}]"#;
        assert_eq!(found(k, "1.0.0").as_deref(), Some("1.0.1"));
        assert_eq!(found("[]", "1.0.0"), None);
    }

    #[test]
    fn adresse_reconstruite_et_reponse_illisible() {
        let j = r#"[{"tag_name":"v1.0.1","html_url":"https://exemple.invalid/"}]"#;
        let r = newest(j.as_bytes(), "1.0.0").unwrap().unwrap();
        assert_eq!(r.url, format!("{PAGE}v1.0.1"));
        assert!(newest(b"<html>", "1.0.0").is_err());
        assert!(newest(br#"{"message":"x"}"#, "1.0.0").is_err());
    }

    #[test]
    fn image_disque_proposee_seulement_avec_sa_somme() {
        let j = |assets: &str| format!(r#"[{{"tag_name":"v1.0.1","body":"é","assets":{assets}}}]"#);
        let size = |a: &str| newest(j(a).as_bytes(), "1.0.0").unwrap().unwrap().dmg_size;
        let dmg = r#"{"name":"Ferrovisor-1.0.1-arm64.dmg","size":5}"#;
        let sum = r#"{"name":"Ferrovisor-1.0.1-arm64.dmg.sha256","size":9}"#;
        assert_eq!(size(&format!("[{dmg},{sum}]")), Some(5));
        assert_eq!(size(&format!("[{dmg}]")), None);
        assert_eq!(size("null"), None);
    }

    #[test]
    fn telechargement_verifie() {
        use sha2::Digest;
        let (d, c) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let name = dmg_name("1.0.1");
        std::fs::write(d.path().join(&name), b"image").unwrap();
        let sum: String = sha2::Sha256::digest(b"image")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let put = |s: &str| {
            std::fs::write(
                d.path().join(format!("{name}.sha256")),
                format!("{s}  {name}\n"),
            )
            .unwrap()
        };
        let srv = crate::testserver::TestServer::start(d.path());
        let cache = Cache::new(c.path());
        let run = || {
            download(
                &NewRelease {
                    version: "1.0.1".into(),
                    url: String::new(),
                    notes: String::new(),
                    dmg_size: Some(5),
                },
                &cache,
                &FetchOptions {
                    progress: &|_| {},
                    cancel: &std::sync::atomic::AtomicBool::new(false),
                    test_base: Some(srv.base_url()),
                },
            )
        };
        put("illisible");
        assert!(run().is_err());
        put(&"0".repeat(64));
        assert!(run().is_err());
        assert!(
            !c.path().join(&name).exists(),
            "jamais d'image non vérifiée"
        );
        put(&sum);
        std::fs::write(c.path().join("Ferrovisor-0.9.0-arm64.dmg"), b"").unwrap();
        let got = run().unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), b"image");
        let c_got = std::ffi::CString::new(got.to_str().unwrap()).unwrap();
        // SAFETY: chaînes valides ; taille nulle, seule la longueur est demandée.
        let n = unsafe {
            libc::getxattr(
                c_got.as_ptr(),
                QUARANTINE.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        assert!(n > 0, "quarantaine posée");
        assert!(!c.path().join("Ferrovisor-0.9.0-arm64.dmg").exists());
    }
}
