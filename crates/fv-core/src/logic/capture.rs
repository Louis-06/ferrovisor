//! Logique pure (testable) de la fenêtre « Capture » : couleurs par protocole, arbre de détails,
//! vidage hexadécimal, flux TCP, textes d'état. Descendue de Swift (étape 19h, lot 3).

use std::path::Path;

use super::text::bytes_text;

/// Famille de couleur d'une ligne ; la vue en tire une teinte discrète.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Dns,
    Web,
    Secure,
    Local,
    Icmp,
    Windows,
    Blocked,
    Cable,
    Lost,
}

/// Teinte d'une ligne : un paquet coupé prime sur le protocole.
pub fn tone(verdict: &str, proto: &str) -> Tone {
    match verdict {
        "firewall" => return Tone::Blocked,
        "cable" => return Tone::Cable,
        "loss" => return Tone::Lost,
        _ => {}
    }
    match proto {
        "DNS" => Tone::Dns,
        "HTTP" => Tone::Web,
        "TLS" | "QUIC" => Tone::Secure,
        "ARP" | "DHCP" => Tone::Local,
        "ICMP" | "ICMPv6" => Tone::Icmp,
        "SMB" | "SMB2" => Tone::Windows,
        _ => Tone::Plain,
    }
}

/// Heure relative au premier paquet affiché : « 0,001234 » (secondes), comme Wireshark.
pub fn relative_time(ts: u64, origin: u64) -> String {
    relative_in(ts, origin, fv_i18n::english())
}

fn relative_in(ts: u64, origin: u64, en: bool) -> String {
    let d = ts.saturating_sub(origin);
    let sep = if en { '.' } else { ',' };
    format!(
        "{}{sep}{:06}",
        d / 1_000_000_000,
        (d % 1_000_000_000) / 1000
    )
}

/// Clé textuelle d'un verdict (celle qu'attendent `tone`, `verdict_text` et `verdict_explanation`).
pub fn verdict_key(v: crate::capture::CaptureVerdict) -> &'static str {
    use crate::capture::CaptureVerdict as Verdict;
    match v {
        Verdict::Pass => "pass",
        Verdict::Firewall => "firewall",
        Verdict::Cable => "cable",
        Verdict::Loss => "loss",
    }
}

pub fn direction_text(dir: &str) -> &'static str {
    match dir {
        "out" => "VM →",
        "in" => "→ VM",
        "network" => "réseau réel",
        _ => "passerelle",
    }
}

/// Mention des paquets coupés (`None` : paquet normal).
pub fn verdict_text(verdict: &str) -> Option<&'static str> {
    match verdict {
        "firewall" => Some("bloqué"),
        "cable" => Some("câble débranché"),
        "loss" => Some("perte simulée"),
        _ => None,
    }
}

pub fn verdict_explanation(verdict: &str) -> Option<&'static str> {
    match verdict {
        "firewall" => Some(
            "Ce paquet a été bloqué par le pare-feu de la carte : il n'a pas atteint sa destination.",
        ),
        "cable" => Some(
            "Ce paquet a été perdu parce que le câble virtuel de la carte est débranché.",
        ),
        "loss" => Some(
            "Ce paquet a été perdu volontairement par le lien dégradé de la carte (perte simulée, réglage « Qualité du lien »).",
        ),
        _ => None,
    }
}

/// Ce que la ligne d'état lit dans l'état d'une capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSummary {
    pub running: bool,
    pub seen: u64,
    pub matched: u64,
    pub blocked: u64,
    pub overwritten: u64,
    pub file: Option<String>,
    pub file_packets: u64,
    pub file_dropped: u64,
    pub file_error: Option<String>,
}

/// Ligne d'état sous la barre : « En cours · 1 234 vus · 1 200 retenus · 12 bloqués ».
pub fn status_text(s: &StatusSummary) -> String {
    let mut parts = vec![(if s.running { "En cours" } else { "Arrêtée" }).to_string()];
    parts.push(format!("{} vus", grouped(s.seen)));
    if s.matched != s.seen {
        parts.push(format!("{} retenus", grouped(s.matched)));
    }
    if s.blocked > 0 {
        parts.push(format!("{} bloqués ou perdus", grouped(s.blocked)));
    }
    if s.overwritten > 0 {
        parts.push(format!(
            "{} plus anciens écartés (tampon plein)",
            grouped(s.overwritten)
        ));
    }
    if let Some(f) = &s.file {
        let name = Path::new(f)
            .file_name()
            .map_or_else(|| f.clone(), |n| n.to_string_lossy().into_owned());
        parts.push(format!(
            "fichier : {name} ({} paquets)",
            grouped(s.file_packets)
        ));
    }
    if s.file_dropped > 0 {
        parts.push(format!(
            "{} paquets non écrits (disque trop lent)",
            grouped(s.file_dropped)
        ));
    }
    if let Some(e) = &s.file_error {
        parts.push(format!("erreur fichier : {e}"));
    }
    parts.join(" · ")
}

/// 1234567 → « 1 234 567 » (espace insécable fine).
pub fn grouped(n: u64) -> String {
    grouped_in(n, fv_i18n::english())
}

fn grouped_in(n: u64, en: bool) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3 * 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(if en { ',' } else { '\u{202F}' });
        }
        out.push(c);
    }
    out
}

/// Le bouton « Suivre le flux TCP » s'applique aux paquets TCP et aux protocoles portés par TCP.
pub fn is_tcp_flow(proto: &str) -> bool {
    matches!(proto, "TCP" | "TLS" | "HTTP" | "SMB" | "SMB2")
}

/// Nom de fichier proposé à l'export : « capture-app3d-carte-1.pcapng ».
pub fn export_name(target: &str) -> String {
    let cleaned: String = target
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphabetic() || c.is_numeric() {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut s = cleaned;
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let s = s.trim_matches('-');
    format!("capture-{}.pcapng", if s.is_empty() { "reseau" } else { s })
}

/// Message d'erreur du filtre (trois lignes), `None` si valide ou vide.
pub fn filter_problem(text: &str) -> Option<String> {
    let t = text.trim_matches([' ', '\t']);
    if t.is_empty() {
        return None;
    }
    crate::capture::check_filter(t).err()
}

/// Raison pour laquelle on ne peut pas démarrer (`None` : possible).
pub fn start_block(vm_running: bool, is_network_scope: bool) -> Option<&'static str> {
    if !is_network_scope && !vm_running {
        return Some("Démarrez la VM : une capture ne voit que le trafic de ses cartes en marche.");
    }
    None
}

// ------------------------------------------------------------------ Arbre de détails

/// Une ligne à plat de l'arbre de détails (profondeur par ligne).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeLine {
    pub label: String,
    pub offset: u32,
    pub len: u32,
    pub depth: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeItem {
    pub id: u32,
    pub label: String,
    pub offset: u32,
    pub length: u32,
    /// `None` pour une feuille (c'est ce que `OutlineGroup` attend).
    pub children: Option<Vec<TreeItem>>,
}

/// Rebâtit l'arbre à partir de la liste à plat (profondeur par ligne).
pub fn tree(lines: &[TreeLine]) -> Vec<TreeItem> {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); lines.len()];
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new(); // indices des ancêtres courants
    for (i, l) in lines.iter().enumerate() {
        let depth = (l.depth as usize).min(stack.len());
        stack.truncate(depth);
        match stack.last() {
            Some(&parent) => children[parent].push(i),
            None => roots.push(i),
        }
        stack.push(i);
    }
    fn build(i: usize, lines: &[TreeLine], children: &[Vec<usize>]) -> TreeItem {
        let l = &lines[i];
        TreeItem {
            id: i as u32,
            label: l.label.clone(),
            offset: l.offset,
            length: l.len,
            children: (!children[i].is_empty()).then(|| {
                children[i]
                    .iter()
                    .map(|&c| build(c, lines, children))
                    .collect()
            }),
        }
    }
    roots.iter().map(|&r| build(r, lines, &children)).collect()
}

// ------------------------------------------------------------------ Vidage hexadécimal

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexLine {
    pub id: u32,
    /// « 0010 ».
    pub offset: String,
    /// 16 cases de « 3a » ou blancs (au-delà de la fin), séparées par une espace, un blanc de
    /// plus au milieu.
    pub hex: String,
    /// Les octets imprimables, « . » sinon.
    pub ascii: String,
    /// Plage de colonnes (0 à 15, bornes comprises) en surbrillance.
    pub highlight: Option<(u32, u32)>,
}

/// Lignes de vidage ; `highlight` : plage d'octets `[début, fin[` à mettre en surbrillance.
pub fn hex_lines(bytes: &[u8], highlight: Option<(u32, u32)>) -> Vec<HexLine> {
    let mut out = Vec::with_capacity(bytes.len() / 16 + 1);
    for (n, chunk) in bytes.chunks(16).enumerate() {
        let start = n * 16;
        let mut hex = String::with_capacity(50);
        for i in 0..16 {
            if i == 8 {
                hex.push(' ');
            }
            match chunk.get(i) {
                Some(b) => hex.push_str(&format!("{b:02x}")),
                None => hex.push_str("  "),
            }
            if i < 15 {
                hex.push(' ');
            }
        }
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..=0x7e).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        let hl = highlight.and_then(|(from, to)| {
            if from >= to {
                return None;
            }
            let lo = (from as usize).max(start);
            let hi = (to as usize).min(start + chunk.len());
            (lo < hi).then(|| ((lo - start) as u32, (hi - start - 1) as u32))
        });
        out.push(HexLine {
            id: n as u32,
            offset: format!("{start:04x}"),
            hex,
            ascii,
            highlight: hl,
        });
    }
    out
}

// ------------------------------------------------------------------ Flux TCP

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamChunk {
    /// 0 : client vers serveur, 1 : serveur vers client.
    pub dir: u8,
    pub data: Vec<u8>,
    /// Octets manquants juste avant (retransmission perdue, paquet non capturé).
    pub gap_before: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamSummary {
    pub client: String,
    pub server: String,
    pub packets: u32,
    pub client_bytes: u64,
    pub server_bytes: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamBlock {
    pub id: u32,
    pub dir: u8,
    pub text: String,
    pub gap_before: u64,
}

/// Texte lisible d'un morceau : UTF-8 si valide, sinon les octets non imprimables deviennent « . ».
pub fn printable(data: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(data) {
        if !s
            .chars()
            .any(|c| (c as u32) < 0x20 && c != '\n' && c != '\r' && c != '\t')
        {
            return s.to_string();
        }
    }
    data.iter()
        .map(|&b| {
            if b == 0x0a || b == 0x09 || (0x20..=0x7e).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect()
}

/// Blocs affichables du flux ; `hex` : vidage hexadécimal au lieu du texte.
pub fn stream_blocks(chunks: &[StreamChunk], hex: bool) -> Vec<StreamBlock> {
    chunks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let text = if hex {
                hex_lines(&c.data, None)
                    .iter()
                    .map(|l| format!("{}  {}  {}", l.offset, l.hex, l.ascii))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                printable(&c.data)
            };
            StreamBlock {
                id: i as u32,
                dir: c.dir,
                text,
                gap_before: c.gap_before,
            }
        })
        .collect()
}

pub fn stream_title(s: &StreamSummary) -> String {
    format!(
        "{} ⇄ {} · {} paquets · {} vers le serveur, {} vers le client{}",
        s.client,
        s.server,
        s.packets,
        bytes_text(s.client_bytes),
        bytes_text(s.server_bytes),
        if s.truncated {
            " · flux tronqué (limite d'affichage)"
        } else {
            ""
        }
    )
}

/// Texte brut complet du flux (copie dans le presse-papiers).
pub fn stream_plain_text(chunks: &[StreamChunk]) -> String {
    stream_blocks(chunks, false)
        .into_iter()
        .map(|b| b.text)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nombres_anglais() {
        assert_eq!(relative_in(3_500_000_000, 1_000_000_000, true), "2.500000");
        assert_eq!(grouped_in(1_234_567, true), "1,234,567");
    }

    fn status(file: Option<&str>) -> StatusSummary {
        StatusSummary {
            running: true,
            seen: 1234,
            matched: 1200,
            blocked: 12,
            overwritten: 0,
            file: file.map(String::from),
            file_packets: 1100,
            file_dropped: 0,
            file_error: None,
        }
    }

    #[test]
    fn couleurs_par_protocole() {
        assert_eq!(tone("pass", "DNS"), Tone::Dns);
        assert_eq!(tone("pass", "TLS"), Tone::Secure);
        assert_eq!(tone("pass", "QUIC"), Tone::Secure);
        assert_eq!(tone("pass", "HTTP"), Tone::Web);
        assert_eq!(tone("pass", "ARP"), Tone::Local);
        assert_eq!(tone("pass", "ICMPv6"), Tone::Icmp);
        assert_eq!(tone("pass", "SMB2"), Tone::Windows);
        assert_eq!(tone("pass", "TCP"), Tone::Plain);
        // Un paquet coupé prime sur le protocole.
        assert_eq!(tone("firewall", "DNS"), Tone::Blocked);
        assert_eq!(tone("cable", "TCP"), Tone::Cable);
    }

    #[test]
    fn paquets_coupes_marques() {
        assert_eq!(verdict_text("pass"), None);
        assert_eq!(verdict_text("firewall"), Some("bloqué"));
        assert_eq!(verdict_text("cable"), Some("câble débranché"));
        assert!(verdict_explanation("firewall")
            .unwrap()
            .contains("pare-feu"));
        assert_eq!(verdict_explanation("pass"), None);
    }

    #[test]
    fn temps_relatif() {
        assert_eq!(relative_time(1_000_001_234, 1_000_000_000), "0,000001");
        assert_eq!(relative_time(3_500_000_000, 1_000_000_000), "2,500000");
        assert_eq!(relative_time(5, 10), "0,000000");
    }

    #[test]
    fn directions() {
        assert_eq!(direction_text("out"), "VM →");
        assert_eq!(direction_text("in"), "→ VM");
        assert_eq!(direction_text("network"), "réseau réel");
        assert_eq!(direction_text("autre"), "passerelle");
    }

    fn line(label: &str, offset: u32, len: u32, depth: u32) -> TreeLine {
        TreeLine {
            label: label.into(),
            offset,
            len,
            depth,
        }
    }

    #[test]
    fn arbre_depuis_la_liste_a_plat() {
        let t = tree(&[
            line("Ethernet II", 0, 14, 0),
            line("Destination", 0, 6, 1),
            line("Source", 6, 6, 1),
            line("IPv4", 14, 20, 0),
            line("Drapeaux", 20, 2, 1),
            line("DF", 20, 1, 2),
        ]);
        assert_eq!(t.len(), 2);
        let labels = |v: &Option<Vec<TreeItem>>| {
            v.as_ref()
                .map(|c| c.iter().map(|i| i.label.clone()).collect::<Vec<_>>())
        };
        assert_eq!(t[0].label, "Ethernet II");
        assert_eq!(
            labels(&t[0].children),
            Some(vec!["Destination".to_string(), "Source".to_string()])
        );
        assert!(t[0].children.as_ref().unwrap()[0].children.is_none());
        let df = &t[1].children.as_ref().unwrap()[0]
            .children
            .as_ref()
            .unwrap()[0];
        assert_eq!(df.label, "DF");
        assert_eq!(df.offset, 20);
        // Une profondeur incohérente (saut de niveau) ne plante pas.
        assert_eq!(tree(&[line("a", 0, 1, 3)]).len(), 1);
        assert!(tree(&[]).is_empty());
    }

    #[test]
    fn vidage_hexadecimal() {
        let l = hex_lines(b"GET / HTTP/1.1\r\nHost: x", None);
        assert_eq!(l.len(), 2);
        assert!(l[0].offset == "0000" && l[1].offset == "0010");
        assert!(l[0].hex.starts_with("47 45 54 20 2f 20 48 54  54 50"));
        assert_eq!(l[0].ascii, "GET / HTTP/1.1..");
        // Dernière ligne : complétée par des blancs pour garder les colonnes alignées.
        assert_eq!(l[0].hex.chars().count(), l[1].hex.chars().count());
        assert!(hex_lines(&[], None).is_empty());
    }

    #[test]
    fn surbrillance_hexadecimale() {
        let l = hex_lines(&[0x41; 40], Some((14, 20)));
        assert_eq!(l[0].highlight, Some((14, 15)));
        assert_eq!(l[1].highlight, Some((0, 3)));
        assert_eq!(l[2].highlight, None);
    }

    #[test]
    fn flux_tcp() {
        let chunks = vec![
            StreamChunk {
                dir: 0,
                data: b"GET / HTTP/1.1\r\n\r\n".to_vec(),
                gap_before: 0,
            },
            StreamChunk {
                dir: 1,
                data: vec![0x48, 0x54, 0x00, 0xff, 0x0a],
                gap_before: 7,
            },
        ];
        let t = stream_blocks(&chunks, false);
        assert!(t[0].dir == 0 && t[0].text == "GET / HTTP/1.1\r\n\r\n");
        assert!(t[1].dir == 1 && t[1].text == "HT..\n" && t[1].gap_before == 7);
        let h = stream_blocks(&chunks, true);
        assert!(h[0].text.starts_with("0000  47 45 54"));
        let s = StreamSummary {
            client: "10.0.2.15:5000".into(),
            server: "93.184.216.34:80".into(),
            packets: 6,
            client_bytes: 18,
            server_bytes: 5,
            truncated: false,
        };
        assert!(stream_title(&s).contains("6 paquets"));
        assert!(stream_plain_text(&chunks).starts_with("GET / HTTP/1.1"));
    }

    #[test]
    fn protocoles_portes_par_tcp() {
        for p in ["TCP", "TLS", "HTTP", "SMB2"] {
            assert!(is_tcp_flow(p));
        }
        for p in ["UDP", "DNS", "ARP", "ICMP"] {
            assert!(!is_tcp_flow(p));
        }
    }

    #[test]
    fn etat_de_la_capture() {
        let t = status_text(&status(Some("/tmp/x/c.pcapng")));
        assert!(t.starts_with("En cours"));
        assert!(t.contains("1\u{202F}234 vus"));
        assert!(t.contains("1\u{202F}200 retenus"));
        assert!(t.contains("12 bloqués ou perdus"));
        assert!(t.contains("c.pcapng"));
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1\u{202F}000");
    }

    #[test]
    fn nom_d_export() {
        assert_eq!(
            export_name("Capture · app3d"),
            "capture-capture-app3d.pcapng"
        );
        assert_eq!(export_name("···"), "capture-reseau.pcapng");
    }

    #[test]
    fn filtre_vide_ou_invalide() {
        assert_eq!(filter_problem(""), None);
        assert_eq!(filter_problem("   "), None);
        assert_eq!(filter_problem("port 53 and host 10.0.2.15"), None);
        let bad = filter_problem("host 10.0.2");
        assert!(bad.is_some_and(|b| b.contains("colonne")));
        assert!(filter_problem("tcp and (port 80").is_some());
    }

    #[test]
    fn demarrage_exige_une_vm_en_marche() {
        assert!(start_block(false, false).is_some());
        assert!(start_block(true, false).is_none());
        assert!(start_block(false, true).is_none());
    }

    #[test]
    fn capture_des_pertes_simulees() {
        // Les paquets perdus par le lien dégradé sont marqués dans l'analyseur de capture.
        assert_eq!(tone("loss", "ICMP"), Tone::Lost);
        assert_eq!(verdict_text("loss"), Some("perte simulée"));
        assert!(verdict_explanation("loss")
            .unwrap()
            .contains("lien dégradé"));
    }
}
