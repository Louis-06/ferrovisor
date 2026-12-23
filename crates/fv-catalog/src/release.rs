//! Recherche d'une version plus récente de l'app sur la page GitHub du projet.
//!
//! Une seule requête HTTPS anonyme, sans version installée, identifiant ni donnée du Mac. Rien
//! n'est téléchargé ni installé : l'app affiche un lien. La réponse n'est pas digne de confiance :
//! taille bornée, étiquette validée, adresse de la page reconstruite ici (jamais lue).

use std::cmp::Ordering;

use crate::{fetch, CatalogError};

const API: &str = "https://api.github.com/repos/Louis-06/ferrovisor/releases?per_page=20";
const PAGE: &str = "https://github.com/Louis-06/ferrovisor/releases/tag/";
const MAX_BODY: u64 = 2 << 20;

/// Version publiée plus récente que celle qui tourne.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRelease {
    pub version: String,
    pub url: String,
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
    let mut best: Option<(Version<'_>, &str)> = None;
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
        if best.as_ref().is_none_or(|(b, _)| v > *b) {
            best = Some((v, tag));
        }
    }
    Ok(best.map(|(_, tag)| NewRelease {
        version: tag.strip_prefix('v').unwrap_or(tag).to_string(),
        url: format!("{PAGE}{tag}"),
    }))
}

/// Interroge GitHub (bloquant : jamais sur le fil de l'interface).
pub fn check(current: &str) -> Result<Option<NewRelease>, CatalogError> {
    let net = |e: ureq::Error| CatalogError::Network(e.to_string());
    let mut r = fetch::agent(false)
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(net)?;
    if r.status().as_u16() != 200 {
        return Err(CatalogError::Network(format!(
            "GitHub a répondu {}",
            r.status().as_u16()
        )));
    }
    let body = r
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_vec()
        .map_err(net)?;
    newest(&body, current)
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
}
