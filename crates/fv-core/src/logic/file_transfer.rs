//! Fichiers de Windows vers le Mac (phase 4b) : seuils, textes et petites machines à états du
//! copier-coller et du glisser. Descendu de Swift (étape 19h, lot 3).

/// En dessous de cette taille totale, les fichiers du presse-papiers de Windows sont copiés en
/// avance dès l'annonce (le collage est alors instantané) ; au-delà, à la demande.
pub const PRECOPY_LIMIT: u64 = 256 * 1024 * 1024;
/// Au-delà de ce délai d'attente d'un export (secondes), abandon (le Finder n'attend pas
/// indéfiniment).
pub const EXPORT_TIMEOUT: f64 = 15.0 * 60.0;
/// Délai (secondes) avant d'afficher la fenêtre de progression.
pub const PROGRESS_DELAY: f64 = 1.0;

pub fn should_precopy(total_size: u64) -> bool {
    total_size < PRECOPY_LIMIT
}

/// Taille lisible : « 512 octets », « 1,5 Ko », « 40 Mo », « 2,3 Go » (unités décimales, comme
/// le Finder).
pub fn size_text(bytes: u64) -> String {
    size_in(bytes, fv_i18n::english())
}

fn size_in(bytes: u64, en: bool) -> String {
    if bytes < 1000 {
        return format!("{bytes} {}", if en { "bytes" } else { "octets" });
    }
    let mut value = bytes as f64;
    let mut unit = "";
    let units = if en {
        ["KB", "MB", "GB", "TB"]
    } else {
        ["Ko", "Mo", "Go", "To"]
    };
    for u in units {
        value /= 1000.0;
        unit = u;
        if value < 1000.0 {
            break;
        }
    }
    let text = if value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    let text = if en { text } else { text.replace('.', ",") };
    format!("{text} {unit}")
}

/// « 12 Mo sur 40 Mo (30 %) » ; sans total connu, la quantité copiée seule.
pub fn progress_text(done: u64, total: u64) -> String {
    if total == 0 {
        return size_text(done);
    }
    let d = done.min(total);
    format!(
        "{} sur {} ({} %)",
        size_text(d),
        size_text(total),
        (d as f64 / total as f64 * 100.0) as i64
    )
}

/// Fraction 0…1 de la progression (`None` si le total est inconnu).
pub fn fraction(done: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| (done as f64 / total as f64).min(1.0))
}

/// Texte de l'alerte affichée quand un export de fichiers de Windows échoue (`message` : celui de
/// l'agent). `None` si l'utilisateur a lui-même annulé : rien à signaler. Renvoie (titre, texte).
pub fn failure_alert(message: &str) -> Option<(String, String)> {
    let reason = message.trim();
    // Le message peut arriver déjà traduit (`fv-ffi`).
    if reason == "annulé" || reason == fv_i18n::tr("annulé") {
        return None;
    }
    let detail = if reason.is_empty() {
        "L'agent de Windows n'a donné aucune explication."
    } else {
        reason
    };
    Some((
        "Impossible de copier les fichiers depuis Windows".to_string(),
        format!(
            "{detail}\n\nLes fichiers n'ont pas été copiés sur le Mac. Si le Finder signale que \
             les éléments du presse-papiers ne peuvent pas être collés, c'est la conséquence de \
             cet échec."
        ),
    ))
}

/// Titre de la fenêtre de progression.
pub fn progress_title(count: u64) -> String {
    if count == 1 {
        "Copie d'un élément depuis Windows…".to_string()
    } else {
        format!("Copie de {count} éléments depuis Windows…")
    }
}

/// Ce que le presse-papiers du Mac contient de nouveau, à transmettre à Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalClipboard {
    Text(String),
    Files(Vec<String>),
}

/// Logique pure de la synchronisation Mac → Windows du presse-papiers : décide quoi envoyer
/// d'après le compteur `NSPasteboard.changeCount`, sans renvoyer ce que Windows a écrit.
#[derive(Debug, Clone)]
pub struct ClipboardSyncState {
    last_seen: i64,
    own_write: Option<i64>,
}

impl ClipboardSyncState {
    /// `initial_change_count` : le contenu déjà présent au démarrage n'est pas envoyé.
    pub fn new(initial_change_count: i64) -> Self {
        Self {
            last_seen: initial_change_count,
            own_write: None,
        }
    }

    /// À appeler à chaque sondage, avec le texte et les fichiers du presse-papiers : des fichiers
    /// copiés dans le Finder l'emportent sur leur nom (que le Finder place aussi en texte).
    pub fn local_change(
        &mut self,
        change_count: i64,
        text: Option<&str>,
        files: &[String],
    ) -> Option<LocalClipboard> {
        if change_count == self.last_seen {
            return None;
        }
        self.last_seen = change_count;
        if self.own_write == Some(change_count) {
            self.own_write = None;
            return None;
        }
        self.own_write = None;
        if !files.is_empty() {
            return Some(LocalClipboard::Files(files.to_vec()));
        }
        match text {
            Some(t) if !t.is_empty() => Some(LocalClipboard::Text(t.to_string())),
            _ => None,
        }
    }

    /// À appeler après avoir écrit le texte venu de Windows, avec le nouveau `changeCount`.
    pub fn record_own_write(&mut self, change_count: i64) {
        self.own_write = Some(change_count);
    }
}

/// Ce que la vue doit faire après la réponse de l'agent à une sonde de glisser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragAnswer {
    /// Démarrer la session de glisser Mac (le bouton est toujours enfoncé).
    BeginSession,
    /// Rien à faire (aucun fichier, bouton relâché entre-temps, réponse périmée).
    Ignore,
}

/// Détection du glisser « hors de la vue » : l'utilisateur tient le bouton gauche enfoncé dans la
/// vue de Windows et sort le pointeur. Une seule sonde par sortie ; après un refus (pas de glisser
/// de fichiers dans Windows) une nouvelle sonde n'est possible qu'après être rentré dans la vue.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DragOutState {
    pressed: bool,
    /// Séquence de la sonde en attente de réponse.
    probing: Option<u64>,
    probed_this_exit: bool,
    /// Cohérence : instant de la sortie en cours, et de la dernière sonde décidée.
    outside_since: Option<f64>,
    probed_at: f64,
}

/// Cohérence : durée minimale hors des fenêtres Windows avant de sonder. Une fenêtre que l'on
/// déplace suit le pointeur avec un léger retard : il en sort un instant sans que ce soit un glisser.
pub const EXIT_DWELL: f64 = 0.08;
/// Cohérence : durée maximale pendant laquelle le pointeur de Windows reste sur la sonde. L'agent
/// répond bien plus vite s'il y a des fichiers ; au-delà, c'est une sélection ou une barre de
/// défilement, qui doit continuer à suivre la souris.
pub const PROBE_HOLD: f64 = 0.35;

impl DragOutState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pressed(&self) -> bool {
        self.pressed
    }

    pub fn probing(&self) -> Option<u64> {
        self.probing
    }

    pub fn mouse_down(&mut self) {
        self.pressed = true;
        self.probed_this_exit = false;
        self.outside_since = None;
    }

    /// Faut-il envoyer une sonde maintenant ? (`inside` : le pointeur est dans la vue.)
    pub fn mouse_dragged(&mut self, inside: bool) -> bool {
        if !self.pressed {
            return false;
        }
        if inside {
            self.probed_this_exit = false;
            return false;
        }
        if self.probed_this_exit || self.probing.is_some() {
            return false;
        }
        self.probed_this_exit = true;
        true
    }

    /// Comme [`Self::mouse_dragged`] pour la Cohérence, où « dehors » est tout le reste de l'écran
    /// du Mac : la sonde attend [`EXIT_DWELL`] hors des fenêtres.
    pub fn mouse_dragged_at(&mut self, inside: bool, now: f64) -> bool {
        if inside || !self.pressed {
            self.outside_since = None;
            return self.mouse_dragged(inside);
        }
        if now - *self.outside_since.get_or_insert(now) < EXIT_DWELL {
            return false;
        }
        let probe = self.mouse_dragged(false);
        if probe {
            self.probed_at = now;
        }
        probe
    }

    /// Cohérence : le pointeur de Windows doit-il rester sur la sonde ? (voir [`PROBE_HOLD`])
    pub fn holds_pointer(&self, now: f64) -> bool {
        self.probing.is_some() && now - self.probed_at < PROBE_HOLD
    }

    pub fn probe_sent(&mut self, seq: u64) {
        self.probing = Some(seq);
    }

    /// Réponse de l'agent. Renvoie ce que la vue doit faire.
    pub fn answered(&mut self, seq: u64, has_files: bool) -> DragAnswer {
        if self.probing != Some(seq) {
            return DragAnswer::Ignore;
        }
        self.probing = None;
        if has_files && self.pressed {
            DragAnswer::BeginSession
        } else {
            DragAnswer::Ignore
        }
    }

    /// Bouton relâché. Renvoie la sonde à annuler (`drag_finish` non déposé), s'il y en a une.
    pub fn mouse_up(&mut self) -> Option<u64> {
        self.pressed = false;
        self.probed_this_exit = false;
        self.probing.take()
    }

    /// La session de glisser Mac a pris le relais : la vue ne verra plus le relâchement.
    pub fn session_started(&mut self) {
        self.pressed = false;
        self.probing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailles_anglaises() {
        assert_eq!(size_in(999, true), "999 bytes");
        assert_eq!(size_in(1_500_000, true), "1.5 MB");
        assert_eq!(size_in(1_500_000, false), "1,5 Mo");
    }

    #[test]
    fn coherence_la_sonde_attend_une_vraie_sortie() {
        let mut s = DragOutState::new();
        assert!(!s.mouse_dragged_at(false, 0.0), "bouton relevé");
        s.mouse_down();
        assert!(!s.mouse_dragged_at(true, 1.0));
        // Sortie d'un instant (fenêtre déplacée en retard), puis retour : pas de sonde.
        assert!(!s.mouse_dragged_at(false, 1.01));
        assert!(!s.mouse_dragged_at(false, 1.05));
        assert!(!s.mouse_dragged_at(true, 1.06));
        assert!(!s.mouse_dragged_at(false, 1.10), "le délai repart de zéro");
        assert!(s.mouse_dragged_at(false, 1.20));
        assert!(!s.holds_pointer(1.20), "sonde pas encore envoyée");
        s.probe_sent(4);
        assert!(s.holds_pointer(1.25));
        assert!(
            !s.mouse_dragged_at(false, 1.30),
            "une seule sonde par sortie"
        );
        // Pas de réponse : le pointeur de Windows est rendu, la réponse tardive reste valable.
        assert!(!s.holds_pointer(1.60));
        assert_eq!(s.answered(4, true), DragAnswer::BeginSession);
        s.session_started();
        assert!(!s.mouse_dragged_at(false, 2.0));
    }

    #[test]
    fn alerte_d_echec_d_export() {
        let (titre, texte) =
            failure_alert("copie de « a.txt » impossible (code Windows 87)").unwrap();
        assert_eq!(titre, "Impossible de copier les fichiers depuis Windows");
        assert!(texte.contains("code Windows 87"));
        assert!(failure_alert("annulé").is_none());
        assert!(failure_alert("  ")
            .unwrap()
            .1
            .contains("aucune explication"));
    }

    #[test]
    fn taille_lisible() {
        assert_eq!(size_text(0), "0 octets");
        assert_eq!(size_text(999), "999 octets");
        assert_eq!(size_text(1500), "1,5 Ko");
        assert_eq!(size_text(40_000_000), "40 Mo");
        assert_eq!(size_text(2_300_000_000), "2,3 Go");
        assert_eq!(size_text(5_000_000_000_000), "5,0 To");
    }

    #[test]
    fn progression() {
        assert_eq!(
            progress_text(12_000_000, 40_000_000),
            "12 Mo sur 40 Mo (30 %)"
        );
        assert_eq!(progress_text(50, 0), "50 octets");
        // Jamais plus de 100 %.
        assert!(progress_text(90, 10).ends_with("(100 %)"));
        assert_eq!(fraction(5, 10), Some(0.5));
        assert_eq!(fraction(5, 0), None);
        assert_eq!(fraction(50, 10), Some(1.0));
    }

    #[test]
    fn copie_anticipee_sous_le_seuil() {
        assert!(should_precopy(0));
        assert!(should_precopy(256 * 1024 * 1024 - 1));
        assert!(!should_precopy(256 * 1024 * 1024));
        assert!(!should_precopy(10_000_000_000));
    }

    #[test]
    fn titres_de_progression() {
        assert!(progress_title(1).contains("un élément"));
        assert!(progress_title(3).contains("3 éléments"));
    }

    #[test]
    fn sonde_unique_a_la_sortie() {
        let mut s = DragOutState::new();
        // Bouton non enfoncé : jamais de sonde.
        assert!(!s.mouse_dragged(false));
        s.mouse_down();
        assert!(!s.mouse_dragged(true));
        assert!(s.mouse_dragged(false));
        s.probe_sent(1);
        // Pas de seconde sonde tant que la première est sans réponse, ni pendant la même sortie.
        assert!(!s.mouse_dragged(false));
        assert_eq!(s.answered(1, false), DragAnswer::Ignore);
        assert!(!s.mouse_dragged(false));
        // Rentrée dans la vue puis nouvelle sortie : nouvelle sonde.
        assert!(!s.mouse_dragged(true));
        assert!(s.mouse_dragged(false));
    }

    #[test]
    fn reponse_avec_fichiers_demarre_la_session() {
        let mut s = DragOutState::new();
        s.mouse_down();
        s.mouse_dragged(false);
        s.probe_sent(7);
        assert_eq!(s.answered(8, true), DragAnswer::Ignore); // séquence périmée
        assert_eq!(s.probing(), Some(7));
        assert_eq!(s.answered(7, true), DragAnswer::BeginSession);
        s.session_started();
        assert!(!s.pressed() && s.probing().is_none());
    }

    #[test]
    fn bouton_relache_avant_la_reponse() {
        let mut s = DragOutState::new();
        s.mouse_down();
        s.mouse_dragged(false);
        s.probe_sent(3);
        // Relâché : la sonde en attente est à annuler (DragFinish non déposé).
        assert_eq!(s.mouse_up(), Some(3));
        // La réponse tardive est ignorée.
        assert_eq!(s.answered(3, true), DragAnswer::Ignore);
        // Relâchement sans sonde : rien à annuler.
        s.mouse_down();
        assert_eq!(s.mouse_up(), None);
    }

    #[test]
    fn reponse_apres_relachement_ignoree() {
        let mut s = DragOutState::new();
        s.mouse_down();
        s.mouse_dragged(false);
        s.probe_sent(4);
        // L'état « bouton enfoncé » est faux (mouseUp manqué) : pas de session.
        s.mouse_up();
        s.mouse_down();
        assert_eq!(s.answered(4, true), DragAnswer::Ignore);
    }

    #[test]
    fn contenu_initial_non_envoye() {
        let mut s = ClipboardSyncState::new(5);
        assert_eq!(s.local_change(5, Some("déjà là"), &[]), None);
    }

    #[test]
    fn changement_local_envoye() {
        let mut s = ClipboardSyncState::new(5);
        let t = |s: &str| Some(LocalClipboard::Text(s.into()));
        assert_eq!(s.local_change(6, Some("bonjour"), &[]), t("bonjour"));
        assert_eq!(s.local_change(6, Some("bonjour"), &[]), None);
        assert_eq!(s.local_change(7, Some("salut"), &[]), t("salut"));
    }

    #[test]
    fn ecriture_venant_de_windows_ignoree() {
        let mut s = ClipboardSyncState::new(1);
        s.record_own_write(2);
        assert_eq!(s.local_change(2, Some("de windows"), &[]), None);
        // Le changement suivant de l'utilisateur repart normalement.
        assert_eq!(
            s.local_change(3, Some("du mac"), &[]),
            Some(LocalClipboard::Text("du mac".into()))
        );
    }

    #[test]
    fn contenu_non_texte_ou_vide() {
        let mut s = ClipboardSyncState::new(1);
        assert_eq!(s.local_change(2, None, &[]), None);
        assert_eq!(s.local_change(3, Some(""), &[]), None);
    }

    #[test]
    fn fichiers_copies_dans_le_finder() {
        let f = vec!["/tmp/a.txt".to_string()];
        let mut s = ClipboardSyncState::new(1);
        // Les fichiers l'emportent sur leur nom placé aussi en texte.
        assert_eq!(
            s.local_change(2, Some("a.txt"), &f),
            Some(LocalClipboard::Files(f.clone()))
        );
        assert_eq!(s.local_change(2, Some("a.txt"), &f), None);
        assert_eq!(
            s.local_change(3, Some("texte"), &[]),
            Some(LocalClipboard::Text("texte".into()))
        );
        assert_eq!(s.local_change(4, None, &[]), None);
        assert_eq!(s.local_change(5, Some(""), &[]), None);
    }

    #[test]
    fn fichiers_venant_de_windows_ignores() {
        // L'élément paresseux que l'app place elle-même (fichiers de Windows) ne repart pas.
        let f = vec!["/tmp/x".to_string()];
        let mut s = ClipboardSyncState::new(1);
        s.record_own_write(2);
        assert_eq!(s.local_change(2, None, &f), None);
        assert_eq!(
            s.local_change(3, None, &f),
            Some(LocalClipboard::Files(f.clone()))
        );
    }
}
