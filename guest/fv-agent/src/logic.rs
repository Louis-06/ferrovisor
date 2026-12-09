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

#[cfg(test)]
mod tests {
    use super::*;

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
