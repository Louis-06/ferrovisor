//! Lecteur minimal de listes de propriétés XML (sortie de `ioreg -a`).
//!
//! Suffisant pour le format produit par `ioreg` : `dict`, `array`, `string`, `integer`, `real`,
//! `true`, `false`, `data`, `date`. Pas de dépendance externe.

/// Valeur d'une liste de propriétés.
#[derive(Debug, Clone, PartialEq)]
pub enum Plist {
    Dict(Vec<(String, Plist)>),
    Array(Vec<Plist>),
    Str(String),
    Int(i128),
    Real(f64),
    Bool(bool),
    /// `data` ou `date` : contenu brut, non interprété.
    Other(String),
}

impl Plist {
    pub fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Plist::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i128> {
        match self {
            Plist::Int(i) => Some(*i),
            Plist::Bool(b) => Some(i128::from(*b)),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Plist]> {
        match self {
            Plist::Array(a) => Some(a),
            _ => None,
        }
    }
}

struct Parser<'a> {
    s: &'a str,
    pos: usize,
}

type Res<T> = Result<T, String>;

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    /// Avance jusqu'à la prochaine balise et la renvoie (nom, autofermante, fermante).
    fn next_tag(&mut self) -> Res<Option<(&'a str, bool, bool)>> {
        loop {
            let Some(lt) = self.rest().find('<') else {
                return Ok(None);
            };
            self.pos += lt;
            let r = self.rest();
            if r.starts_with("<?") {
                let end = r.find("?>").ok_or("prologue XML non terminé")?;
                self.pos += end + 2;
            } else if r.starts_with("<!--") {
                let end = r.find("-->").ok_or("commentaire non terminé")?;
                self.pos += end + 3;
            } else if r.starts_with("<!") {
                let end = r.find('>').ok_or("DOCTYPE non terminé")?;
                self.pos += end + 1;
            } else {
                let end = r.find('>').ok_or("balise non terminée")?;
                let inner = &r[1..end];
                self.pos += end + 1;
                let closing = inner.starts_with('/');
                let selfclosing = inner.ends_with('/');
                let name = inner
                    .trim_start_matches('/')
                    .trim_end_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                return Ok(Some((name, selfclosing, closing)));
            }
        }
    }

    /// Texte jusqu'à la balise fermante `</name>`.
    fn text_until_close(&mut self, name: &str) -> Res<String> {
        let close = format!("</{name}>");
        let end = self
            .rest()
            .find(&close)
            .ok_or_else(|| format!("balise </{name}> manquante"))?;
        let raw = &self.rest()[..end];
        self.pos += end + close.len();
        Ok(unescape(raw))
    }

    fn value_from(&mut self, name: &str, selfclosing: bool) -> Res<Plist> {
        match name {
            "true" => Ok(Plist::Bool(true)),
            "false" => Ok(Plist::Bool(false)),
            "dict" => {
                let mut items = Vec::new();
                if selfclosing {
                    return Ok(Plist::Dict(items));
                }
                loop {
                    match self.next_tag()? {
                        Some(("key", false, false)) => {
                            let key = self.text_until_close("key")?;
                            let v = self.value()?;
                            items.push((key, v));
                        }
                        Some(("dict", _, true)) => return Ok(Plist::Dict(items)),
                        other => return Err(format!("dict : balise inattendue {other:?}")),
                    }
                }
            }
            "array" => {
                let mut items = Vec::new();
                if selfclosing {
                    return Ok(Plist::Array(items));
                }
                loop {
                    match self.next_tag()? {
                        Some(("array", _, true)) => return Ok(Plist::Array(items)),
                        Some((n, sc, false)) => items.push(self.value_from(n, sc)?),
                        other => return Err(format!("array : balise inattendue {other:?}")),
                    }
                }
            }
            "string" | "data" | "date" | "integer" | "real" => {
                let text = if selfclosing {
                    String::new()
                } else {
                    self.text_until_close(name)?
                };
                Ok(match name {
                    "string" => Plist::Str(text),
                    "integer" => Plist::Int(
                        text.trim()
                            .parse::<i128>()
                            .map_err(|e| format!("entier invalide « {text} » : {e}"))?,
                    ),
                    "real" => Plist::Real(
                        text.trim()
                            .parse::<f64>()
                            .map_err(|e| format!("réel invalide « {text} » : {e}"))?,
                    ),
                    _ => Plist::Other(text),
                })
            }
            other => Err(format!("type de valeur inconnu : <{other}>")),
        }
    }

    fn value(&mut self) -> Res<Plist> {
        match self.next_tag()? {
            Some((n, sc, false)) => self.value_from(n, sc),
            other => Err(format!("valeur attendue, trouvé {other:?}")),
        }
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';') else {
            break;
        };
        let ent = &rest[1..semi];
        let rep = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match rep {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=semi]),
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Analyse un document plist XML. Un document vide (sortie vide d'`ioreg`) donne une liste vide.
pub fn parse(xml: &str) -> Result<Plist, String> {
    let mut p = Parser { s: xml, pos: 0 };
    if xml.trim().is_empty() {
        return Ok(Plist::Array(Vec::new()));
    }
    match p.next_tag()? {
        Some(("plist", false, false)) => p.value(),
        other => Err(format!("balise <plist> attendue, trouvé {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_complet() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<array>
	<dict>
		<key>USB Product Name</key>
		<string>Cl&#233; &amp; Cie &lt;1&gt;</string>
		<key>idVendor</key>
		<integer>1452</integer>
		<key>big</key>
		<integer>18446744073709551615</integer>
		<key>flag</key>
		<true/>
		<key>no</key>
		<false/>
		<key>vide</key>
		<string></string>
		<key>vide2</key>
		<string/>
		<key>d</key>
		<dict/>
		<key>raw</key>
		<data>AAEC</data>
		<key>kids</key>
		<array><dict><key>x</key><real>1.5</real></dict></array>
	</dict>
</array>
</plist>"#;
        let v = parse(xml).unwrap();
        let d = &v.as_array().unwrap()[0];
        assert_eq!(
            d.get("USB Product Name").and_then(Plist::as_str),
            Some("Clé & Cie <1>")
        );
        assert_eq!(d.get("idVendor").and_then(Plist::as_int), Some(1452));
        assert_eq!(
            d.get("big").and_then(Plist::as_int),
            Some(18_446_744_073_709_551_615)
        );
        assert_eq!(d.get("flag"), Some(&Plist::Bool(true)));
        assert_eq!(d.get("vide").and_then(Plist::as_str), Some(""));
        assert_eq!(d.get("vide2").and_then(Plist::as_str), Some(""));
        assert_eq!(d.get("d"), Some(&Plist::Dict(vec![])));
        assert_eq!(d.get("raw"), Some(&Plist::Other("AAEC".into())));
        let kids = d.get("kids").and_then(Plist::as_array).unwrap();
        assert_eq!(kids[0].get("x"), Some(&Plist::Real(1.5)));
    }

    #[test]
    fn sortie_vide_et_erreurs() {
        assert_eq!(parse("").unwrap(), Plist::Array(vec![]));
        assert_eq!(parse("  \n").unwrap(), Plist::Array(vec![]));
        assert!(parse("<plist><dict><key>a</key>").is_err());
        assert!(parse("pas du xml").is_err());
        assert!(parse("<plist><array><integer>x</integer></array></plist>").is_err());
    }
}
