//! Formats de nombres et de durées des textes de l'app et de la CLI (virgule décimale, indépendants
//! des réglages du Mac). Descendus de Swift à l'étape 19h (lot 1) : une seule règle pour tous.

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * MIB;

/// Remplace le point décimal par une virgule en français (« 1.2 » devient « 1,2 »).
fn comma(s: String, en: bool) -> String {
    if en {
        s
    } else {
        s.replace('.', ",")
    }
}

/// Unités binaires : « Mio » en français, « MiB » en anglais.
fn unit(prefix: &str, en: bool) -> String {
    format!("{prefix}i{}", if en { "B" } else { "o" })
}

/// « 886 Mio », « 1,2 Gio » (catalogue d'images, progression des téléchargements).
pub fn size_text(bytes: u64) -> String {
    size_in(bytes, fv_i18n::english())
}

fn size_in(bytes: u64, en: bool) -> String {
    let b = bytes as f64;
    if b < GIB {
        return format!("{} {}", (b / MIB).round() as i64, unit("M", en));
    }
    comma(format!("{:.1} {}", b / GIB, unit("G", en)), en)
}

/// « 45 s », « 1 min 3 s », « 1 h 5 min » (une durée négative vaut zéro).
pub fn duration_text(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as i64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

/// « 102 Mio », « 1,5 Gio » ; « — » pour 0 (instantané à froid, pas de mémoire).
pub fn snapshot_size_text(bytes: u64) -> String {
    snapshot_size_in(bytes, fv_i18n::english())
}

fn snapshot_size_in(bytes: u64, en: bool) -> String {
    if bytes == 0 {
        return "—".into();
    }
    let mib = bytes as f64 / MIB;
    if mib < 1024.0 {
        return format!("{} {}", mib.round() as i64, unit("M", en));
    }
    comma(format!("{:.1} {}", mib / 1024.0, unit("G", en)), en)
}

/// Octets reçus ou émis : « 512 o », « 3 Kio », « 12 Mio », « 1,5 Gio ».
pub fn bytes_text(bytes: u64) -> String {
    bytes_in(bytes, fv_i18n::english())
}

fn bytes_in(bytes: u64, en: bool) -> String {
    let kib = bytes as f64 / 1024.0;
    if kib < 1.0 {
        return format!("{bytes} {}", if en { "B" } else { "o" });
    }
    if kib < 1024.0 {
        return format!("{} {}", kib.round() as i64, unit("K", en));
    }
    let mib = kib / 1024.0;
    if mib < 1024.0 {
        return format!("{} {}", mib.round() as i64, unit("M", en));
    }
    comma(format!("{:.1} {}", mib / 1024.0, unit("G", en)), en)
}

/// Taille de la fiche « Moteur » : « 1.5 Gio » (point décimal, historique) ou « 340 Mio ».
pub fn engine_byte_text(bytes: u64) -> String {
    let en = fv_i18n::english();
    let gib = bytes as f64 / GIB;
    if gib >= 1.0 {
        format!("{gib:.1} {}", unit("G", en))
    } else {
        format!("{:.0} {}", bytes as f64 / MIB, unit("M", en))
    }
}

/// « 12,3 Mbit/s », « 850 kbit/s », « 0 bit/s ».
pub fn rate_text(bps: u64) -> String {
    rate_in(bps, fv_i18n::english())
}

fn rate_in(bps: u64, en: bool) -> String {
    let v = bps as f64;
    let f = |x: f64, unit: &str| {
        let t = if x >= 100.0 {
            format!("{x:.0}")
        } else {
            format!("{x:.1}")
        };
        format!("{} {unit}", comma(t, en))
    };
    if v >= 1e9 {
        f(v / 1e9, "Gbit/s")
    } else if v >= 1e6 {
        f(v / 1e6, "Mbit/s")
    } else if v >= 1e3 {
        f(v / 1e3, "kbit/s")
    } else {
        format!("{bps} bit/s")
    }
}

/// « 5 % », « 0,5 % », « 1,25 % » (zéros inutiles retirés).
pub fn percent_text(v: f32) -> String {
    percent_in(v, fv_i18n::english())
}

fn percent_in(v: f32, en: bool) -> String {
    let v = f64::from(v);
    let mut s = if v == v.round() {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    };
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if en {
        format!("{s}%")
    } else {
        format!("{} %", comma(s, false))
    }
}

/// Fin d'un bail : « dans 23 h 59 min », « expiré ».
pub fn expiry_text(expires: u64, now: u64) -> String {
    if expires <= now {
        return "expiré".into();
    }
    let minutes = (expires - now) / 60;
    if minutes < 1 {
        "dans moins d'une minute".into()
    } else if minutes < 60 {
        format!("dans {minutes} min")
    } else {
        format!("dans {} h {} min", minutes / 60, minutes % 60)
    }
}

/// Retire les espaces et tabulations autour (pas les sauts de ligne) : le `.whitespaces` de Swift.
pub fn trim_blank(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c == '\t'
            || matches!(
                c,
                ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                    ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
            )
    })
}

/// Nombre entier tel qu'un champ de formulaire le donne (`Int(...)` de Swift) : signe facultatif,
/// chiffres seulement.
pub fn parse_int(s: &str) -> Option<i64> {
    s.parse().ok()
}

/// Port saisi (`UInt16(...)` de Swift) : entier de 0 à 65535.
pub fn parse_u16(s: &str) -> Option<u16> {
    s.parse().ok()
}

/// « s » du pluriel (« 1 règle », « 2 règles ») : vrai au-delà de un.
pub fn plural(n: u64) -> &'static str {
    if n > 1 {
        "s"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_anglais() {
        let gib = 3 * 1024 * 1024 * 1024 / 2;
        assert_eq!(size_in(gib, true), "1.5 GiB");
        assert_eq!(size_in(gib, false), "1,5 Gio");
        assert_eq!(snapshot_size_in(5 * 1024 * 1024, true), "5 MiB");
        assert_eq!(bytes_in(512, true), "512 B");
        assert_eq!(bytes_in(3072, true), "3 KiB");
        assert_eq!(rate_in(12_300_000, true), "12.3 Mbit/s");
        assert_eq!(percent_in(0.5, true), "0.5%");
        assert_eq!(percent_in(0.5, false), "0,5 %");
    }

    #[test]
    fn tailles_et_durees() {
        assert_eq!(size_text(929_249_792), "886 Mio");
        assert_eq!(size_text(1_288_490_189), "1,2 Gio");
        assert_eq!(size_text(0), "0 Mio");
        assert_eq!(duration_text(45.0), "45 s");
        assert_eq!(duration_text(63.0), "1 min 3 s");
        assert_eq!(duration_text(3900.0), "1 h 5 min");
        assert_eq!(duration_text(-3.0), "0 s");
    }

    #[test]
    fn tailles_des_instantanes() {
        assert_eq!(snapshot_size_text(0), "—");
        assert_eq!(snapshot_size_text(106_954_752), "102 Mio");
        assert_eq!(snapshot_size_text(1_610_612_736), "1,5 Gio");
    }

    #[test]
    fn octets_du_reseau() {
        assert_eq!(bytes_text(0), "0 o");
        assert_eq!(bytes_text(512), "512 o");
        assert_eq!(bytes_text(2048), "2 Kio");
        assert_eq!(bytes_text(5 * 1024 * 1024), "5 Mio");
        assert_eq!(bytes_text(1_610_612_736), "1,5 Gio");
    }

    #[test]
    fn taille_de_la_fiche_moteur() {
        // Point décimal conservé : c'est le texte de la fiche « Moteur ».
        assert_eq!(engine_byte_text(40 * 1_073_741_824), "40.0 Gio");
        assert_eq!(engine_byte_text(340 * 1_048_576), "340 Mio");
    }

    #[test]
    fn debits_et_pourcentages() {
        assert_eq!(rate_text(0), "0 bit/s");
        assert_eq!(rate_text(850_000), "850 kbit/s");
        assert_eq!(rate_text(12_300_000), "12,3 Mbit/s");
        assert_eq!(rate_text(1_500_000_000), "1,5 Gbit/s");
        assert_eq!(percent_text(5.0), "5 %");
        assert_eq!(percent_text(0.5), "0,5 %");
        assert_eq!(percent_text(1.25), "1,25 %");
        assert_eq!(percent_text(10.0), "10 %");
    }

    #[test]
    fn fin_de_bail() {
        assert_eq!(expiry_text(100, 200), "expiré");
        assert_eq!(expiry_text(230, 200), "dans moins d'une minute");
        assert_eq!(expiry_text(200 + 600, 200), "dans 10 min");
        assert_eq!(expiry_text(200 + 86_340, 200), "dans 23 h 59 min");
    }
}
