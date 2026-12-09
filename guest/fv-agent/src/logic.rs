//! Logique de l'agent indépendante de Windows (testée sur l'hôte).

/// Texte Windows (CRLF) → protocole (LF).
pub fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Protocole (LF) → texte Windows (CRLF). Les `\r\n` déjà présents ne sont pas doublés.
pub fn to_crlf(text: &str) -> String {
    to_lf(text).replace('\n', "\r\n")
}

/// Anti-boucle du presse-papiers : mémorise le numéro de séquence produit par notre propre
/// écriture pour ignorer la notification `WM_CLIPBOARDUPDATE` qui en découle.
#[derive(Debug, Default)]
pub struct EchoGuard {
    own: Option<u32>,
}

impl EchoGuard {
    pub const fn new() -> Self {
        Self { own: None }
    }

    /// À appeler après notre écriture, avec `GetClipboardSequenceNumber()`.
    pub fn record_own_write(&mut self, seq: u32) {
        self.own = Some(seq);
    }

    /// Faut-il transmettre le changement de numéro `seq` à l'hôte ? Faux si c'est notre
    /// propre écriture ; toute autre séquence efface la mémoire.
    pub fn should_forward(&mut self, seq: u32) -> bool {
        match self.own {
            Some(own) if own == seq => false,
            _ => {
                self.own = None;
                true
            }
        }
    }
}

/// Faut-il faire tourner le journal (`size` octets) avant d'écrire `incoming` octets ?
pub fn needs_rotation(size: u64, incoming: usize, limit: u64) -> bool {
    size + incoming as u64 > limit
}

/// Crans de mise à l'échelle de Windows, en pourcentage (même table que les Paramètres).
pub const DPI_STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Indice du cran de [`DPI_STEPS`] le plus proche de `percent` (le plus bas en cas d'égalité).
pub fn dpi_index(percent: u32) -> usize {
    let mut best = 0;
    for (i, s) in DPI_STEPS.iter().enumerate() {
        if s.abs_diff(percent) < DPI_STEPS[best].abs_diff(percent) {
            best = i;
        }
    }
    best
}

/// Valeur relative à envoyer à `DisplayConfigSetDeviceInfo` (type -4) pour viser le cran `target`
/// quand l'échelle recommandée est au cran `recommended` ; bornée par les limites relatives
/// `[min_rel, max_rel]` rapportées par le type -3.
pub fn dpi_relative(target: usize, recommended: i32, min_rel: i32, max_rel: i32) -> i32 {
    (target as i32 - recommended).clamp(min_rel, max_rel.max(min_rel))
}

/// Pourcentage correspondant à l'échelle relative `rel` (recommandée au cran `recommended`).
pub fn dpi_percent(recommended: i32, rel: i32) -> u32 {
    let i = (recommended + rel).clamp(0, DPI_STEPS.len() as i32 - 1);
    DPI_STEPS[i as usize]
}

/// Échelle en vigueur lue par le type -3 : `(recommandée, courante, maximale)` en pourcentage,
/// à partir des valeurs relatives `(min_rel, cur_rel, max_rel)`. `min_rel` vaut l'opposé de
/// l'indice de l'échelle recommandée. `None` si les valeurs sont incohérentes (hors table).
pub fn dpi_triplet(min_rel: i32, cur_rel: i32, max_rel: i32) -> Option<(u32, u32, u32)> {
    let rec = -min_rel;
    let at = |rel: i32| {
        let i = rec.checked_add(rel)?;
        usize::try_from(i)
            .ok()
            .and_then(|i| DPI_STEPS.get(i))
            .copied()
    };
    Some((at(0)?, at(cur_rel)?, at(max_rel)?))
}

/// Les `n` dernières lignes non vides de `text` (ordre d'origine, sans fins de ligne).
pub fn tail_lines(text: &str, n: usize) -> Vec<&str> {
    let mut v: Vec<&str> = text
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .rev()
        .take(n)
        .collect();
    v.reverse();
    v
}

/// Modes `(largeur, hauteur)` dédupliqués, triés par largeur puis hauteur.
pub fn unique_modes(modes: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut v = modes.to_vec();
    v.sort_unstable();
    v.dedup();
    v
}

/// « 640×480, 800×600, … » (ou « aucun »).
pub fn format_modes(modes: &[(u32, u32)]) -> String {
    if modes.is_empty() {
        return "aucun".into();
    }
    modes
        .iter()
        .map(|(w, h)| format!("{w}×{h}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Nom lisible d'un type de démarrage de service (`dwStartType`).
pub fn start_type_name(t: u32) -> &'static str {
    match t {
        0 => "démarrage (pilote)",
        1 => "système (pilote)",
        2 => "automatique",
        3 => "manuel",
        4 => "désactivé",
        _ => "inconnu",
    }
}

/// Nom lisible d'un état de service (`dwCurrentState`).
pub fn service_state_name(s: u32) -> &'static str {
    match s {
        1 => "arrêté",
        2 => "démarrage en cours",
        3 => "arrêt en cours",
        4 => "en marche",
        5 => "reprise en cours",
        6 => "pause en cours",
        7 => "en pause",
        _ => "inconnu",
    }
}

/// Résolution `(x, y)` portée par le champ de données d'un `VIOGPU_ESCAPE` (deux `USHORT`
/// consécutifs, little-endian dans un `ULONG`).
pub fn escape_pack_resolution(x: u16, y: u16) -> u32 {
    u32::from(x) | (u32::from(y) << 16)
}

/// Inverse de [`escape_pack_resolution`].
pub fn escape_unpack_resolution(data: u32) -> (u16, u16) {
    ((data & 0xFFFF) as u16, (data >> 16) as u16)
}

/// Résolution qu'un `USHORT` du pilote peut porter (les escapes viogpu sont en 16 bits).
pub fn fits_escape(width: u32, height: u32) -> Option<(u16, u16)> {
    Some((u16::try_from(width).ok()?, u16::try_from(height).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echelle_crans() {
        assert_eq!(dpi_index(100), 0);
        assert_eq!(dpi_index(200), 4);
        assert_eq!(dpi_index(0), 0);
        assert_eq!(dpi_index(9999), 11);
        assert_eq!(dpi_index(140), 2); // 150 plus proche que 125
        assert_eq!(dpi_index(137), 1); // 125 plus proche que 150
        assert_eq!(dpi_index(137 + 1), 2);
        assert_eq!(dpi_index(112), 0, "égalité : le cran le plus bas");
        // Recommandé = 100 % (cran 0) : bornes relatives 0..=11 ; 200 % -> +4.
        assert_eq!(dpi_relative(4, 0, 0, 11), 4);
        // Recommandé = 200 % (cran 4) : 100 % -> -4 ; 500 % -> +7.
        assert_eq!(dpi_relative(0, 4, -4, 7), -4);
        assert_eq!(dpi_relative(11, 4, -4, 7), 7);
        // Borné quand le pilote limite le maximum.
        assert_eq!(dpi_relative(11, 0, 0, 3), 3);
        assert_eq!(dpi_percent(4, -4), 100);
        assert_eq!(dpi_percent(4, 0), 200);
        assert_eq!(dpi_percent(0, 99), 500);
        assert_eq!(dpi_percent(0, -99), 100);
    }

    #[test]
    fn echelle_triplet() {
        // Recommandée 100 % (cran 0), courante +4 (200 %), maximale +7 (300 %).
        assert_eq!(dpi_triplet(0, 4, 7), Some((100, 200, 300)));
        // Recommandée 200 % (cran 4) : min -4, courante 0, max +3 (300 %).
        assert_eq!(dpi_triplet(-4, 0, 3), Some((200, 200, 300)));
        assert_eq!(dpi_triplet(-4, -4, 3), Some((200, 100, 300)));
        // Hors table : incohérent.
        assert_eq!(dpi_triplet(-20, 0, 0), None);
        assert_eq!(dpi_triplet(0, 12, 0), None);
        assert_eq!(
            dpi_triplet(3, 0, 0),
            None,
            "recommandée avant le premier cran"
        );
    }

    #[test]
    fn fin_de_journal() {
        assert_eq!(tail_lines("a\nb\r\n\n c \nd\n", 2), vec![" c ", "d"]);
        assert_eq!(tail_lines("a\nb", 10), vec!["a", "b"]);
        assert!(tail_lines("", 5).is_empty());
        assert!(tail_lines("a\n\n  \n", 0).is_empty());
    }

    #[test]
    fn modes_dedupliques() {
        let m = unique_modes(&[(800, 600), (640, 480), (800, 600), (640, 480), (1280, 800)]);
        assert_eq!(m, vec![(640, 480), (800, 600), (1280, 800)]);
        assert_eq!(format_modes(&m), "640×480, 800×600, 1280×800");
        assert_eq!(format_modes(&[]), "aucun");
    }

    #[test]
    fn noms_de_service() {
        assert_eq!(start_type_name(2), "automatique");
        assert_eq!(start_type_name(99), "inconnu");
        assert_eq!(service_state_name(4), "en marche");
        assert_eq!(service_state_name(1), "arrêté");
    }

    #[test]
    fn escape_resolution() {
        let d = escape_pack_resolution(1600, 1000);
        assert_eq!(d.to_le_bytes(), [0x40, 0x06, 0xE8, 0x03]);
        assert_eq!(escape_unpack_resolution(d), (1600, 1000));
        assert_eq!(fits_escape(2560, 1600), Some((2560, 1600)));
        assert_eq!(fits_escape(70000, 1), None);
    }

    #[test]
    fn fins_de_ligne() {
        assert_eq!(to_lf("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(to_crlf("a\nb\r\nc\rd"), "a\r\nb\r\nc\r\nd");
        assert_eq!(to_crlf(&to_lf("x\r\ny\r\n")), "x\r\ny\r\n");
        assert_eq!(to_crlf(""), "");
        assert_eq!(to_crlf("é\n日"), "é\r\n日");
    }

    #[test]
    fn anti_boucle() {
        let mut g = EchoGuard::new();
        assert!(g.should_forward(10), "rien d'écrit : on transmet");
        g.record_own_write(11);
        assert!(!g.should_forward(11), "notre écriture est ignorée");
        assert!(!g.should_forward(11), "même notification répétée");
        assert!(g.should_forward(12), "changement de l'utilisateur");
        assert!(g.should_forward(11), "mémoire effacée");
        g.record_own_write(u32::MAX);
        assert!(!g.should_forward(u32::MAX));
        assert!(g.should_forward(0));
    }

    #[test]
    fn rotation() {
        assert!(!needs_rotation(100, 10, 1024));
        assert!(needs_rotation(1020, 10, 1024));
        assert!(!needs_rotation(1014, 10, 1024));
    }
}
