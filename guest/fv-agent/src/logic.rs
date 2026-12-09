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
