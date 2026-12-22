//! Catalogue d'images dans l'assistant « Nouvelle VM Linux » (étape 16b) : état du cache, tailles
//! de disque proposées, mentions. Descendu de Swift (`ImageCatalogLogic`, étape 19h lot 1).

use super::text::size_text;

/// État d'une image dans le cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageState {
    Absent,
    Partial,
    Cached,
    WrongSize,
}

/// Ce que les règles de l'assistant lisent d'une image du catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageFacts {
    pub id: String,
    pub distro: String,
    pub name: String,
    pub size_bytes: u64,
    pub state: ImageState,
    pub cached_bytes: u64,
    pub min_disk_gib: u64,
    pub default_user: String,
    pub admin_group: String,
    pub secure_boot: bool,
    pub rolling: bool,
    pub archive: bool,
}

/// Symbole SF générique par distribution (pas de logo de marque déposée).
pub fn symbol_for_distro(id: &str) -> &'static str {
    match id {
        "ubuntu" => "circle.hexagongrid",
        "debian" => "swirl.circle.righthalf.filled",
        "fedora" => "f.cursive.circle",
        "kali" => "lock.shield",
        _ => "terminal",
    }
}

/// État du cache en une ligne.
pub fn status_line(image: &ImageFacts) -> String {
    match image.state {
        ImageState::Cached => format!("Dans le cache · {}", size_text(image.size_bytes)),
        ImageState::Partial => format!(
            "Téléchargement interrompu ({} sur {}) : reprise possible",
            size_text(image.cached_bytes),
            size_text(image.size_bytes)
        ),
        ImageState::WrongSize => {
            "Fichier du cache inutilisable (taille inattendue) : à supprimer".into()
        }
        ImageState::Absent => format!("À télécharger · {}", size_text(image.size_bytes)),
    }
}

/// Le fichier est à télécharger (ou à reprendre) avant la création.
pub fn needs_download(image: &ImageFacts) -> bool {
    matches!(image.state, ImageState::Absent | ImageState::Partial)
}

/// Une image au fichier de taille inattendue ne se télécharge plus : il faut d'abord la retirer.
pub fn needs_removal(image: &ImageFacts) -> bool {
    image.state == ImageState::WrongSize
}

/// Tailles de disque proposées : au moins le minimum de l'image (Kali : 25 Gio).
pub fn disk_choices(image: Option<&ImageFacts>) -> Vec<u32> {
    const BASE: [u32; 5] = [16, 32, 64, 128, 256];
    let minimum = image.map_or(32, |i| i.min_disk_gib);
    BASE.into_iter()
        .filter(|&b| u64::from(b) >= minimum)
        .collect()
}

/// Taille de disque à sélectionner : celle demandée si elle convient, sinon la plus petite
/// qui la dépasse (la plus grande à défaut).
pub fn clamped_disk(wanted: u32, image: Option<&ImageFacts>) -> u32 {
    let choices = disk_choices(image);
    if choices.contains(&wanted) {
        return wanted;
    }
    choices
        .iter()
        .copied()
        .find(|&c| c >= wanted)
        .or_else(|| choices.last().copied())
        .unwrap_or(wanted)
}

/// Compte refusé parce que l'image le crée elle-même (`ubuntu`, `kali`…).
pub fn account_problem(user: &str, image: Option<&ImageFacts>) -> Option<String> {
    let image = image?;
    if image.default_user.is_empty() || user != image.default_user {
        return None;
    }
    Some(format!(
        "« {user} » est le compte que l'image {} crée elle-même : choisissez un autre nom.",
        image.name
    ))
}

/// Mentions à afficher sous l'image choisie.
pub fn notes(image: &ImageFacts) -> Vec<String> {
    let mut out = Vec::new();
    if !image.secure_boot {
        out.push("Secure Boot sera désactivé pour cette image (chargeur non signé).".into());
    }
    if image.archive {
        out.push("Archive compressée : l'image est extraite à la création.".into());
    }
    if image.rolling {
        out.push("Adresse « latest » : si le fichier a été renouvelé, la somme épinglée ne correspondra plus et Ferrovisor devra être mis à jour.".into());
    }
    out.push(format!("Groupe administrateur : {}.", image.admin_group));
    out
}

/// Image du catalogue de cette distribution (la première, donc la plus récente).
pub fn image_for_distro<'a>(id: &str, list: &'a [ImageFacts]) -> Option<&'a ImageFacts> {
    list.iter().find(|i| i.distro == id)
}

/// Image par identifiant.
pub fn image_by_id<'a>(id: Option<&str>, list: &'a [ImageFacts]) -> Option<&'a ImageFacts> {
    let id = id?;
    list.iter().find(|i| i.id == id)
}

/// Phase d'un téléchargement d'image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Downloading,
    Verifying,
    Extracting,
}

/// Avancement d'un téléchargement : fraction (`None` : taille inconnue).
pub fn progress_fraction(done: u64, total: u64) -> Option<f64> {
    (total != 0).then(|| (done as f64 / total as f64).min(1.0))
}

/// Temps restant estimé, en secondes (téléchargement seulement, débit connu).
pub fn seconds_remaining(
    phase: Phase,
    done: u64,
    total: u64,
    bytes_per_second: f64,
) -> Option<f64> {
    (phase == Phase::Downloading && bytes_per_second > 1.0 && total > done)
        .then(|| (total - done) as f64 / bytes_per_second)
}

/// Ligne affichée sous la barre : « Téléchargement : 120 Mio sur 886 Mio (13 %) · 12 Mio/s · reste 1 min 4 s ».
pub fn progress_line(phase: Phase, done: u64, total: u64, bytes_per_second: f64) -> String {
    let what = match phase {
        Phase::Connecting => return "Connexion au serveur…".into(),
        Phase::Downloading => "Téléchargement",
        Phase::Verifying => "Vérification de la somme",
        Phase::Extracting => "Extraction",
    };
    let mut first = format!("{what} : {} sur {}", size_text(done), size_text(total));
    if let Some(f) = progress_fraction(done, total) {
        first.push_str(&format!(" ({} %)", (f * 100.0) as i64));
    }
    let mut parts = vec![first];
    if phase == Phase::Downloading && bytes_per_second > 1.0 {
        parts.push(format!("{}/s", size_text(bytes_per_second as u64)));
        if let Some(s) = seconds_remaining(phase, done, total, bytes_per_second) {
            parts.push(format!("reste {}", super::text::duration_text(s)));
        }
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn image(id: &str, distro: &str, state: ImageState) -> ImageFacts {
        ImageFacts {
            id: id.into(),
            distro: distro.into(),
            name: "Ubuntu Server 26.04 LTS".into(),
            size_bytes: 929_249_792,
            state,
            cached_bytes: 0,
            min_disk_gib: 4,
            default_user: "ubuntu".into(),
            admin_group: "sudo".into(),
            secure_boot: true,
            rolling: false,
            archive: false,
        }
    }

    fn ubuntu(state: ImageState) -> ImageFacts {
        image("ubuntu-26.04", "ubuntu", state)
    }

    #[test]
    fn progression_du_telechargement() {
        let (done, total, bps) = (120 * 1_048_576, 886 * 1_048_576, 12.0 * 1_048_576.0);
        let f = progress_fraction(done, total).unwrap();
        assert!((f - 120.0 / 886.0).abs() < 1e-9);
        assert_eq!(
            progress_line(Phase::Downloading, done, total, bps),
            "Téléchargement : 120 Mio sur 886 Mio (13 %) · 12 Mio/s · reste 1 min 4 s"
        );
        let r = seconds_remaining(Phase::Downloading, done, total, bps).unwrap();
        assert!((r - 766.0 / 12.0).abs() < 1e-6);
        // Sans débit connu : pas de « reste ».
        assert_eq!(
            progress_line(Phase::Downloading, 1_048_576, 10 * 1_048_576, 0.0),
            "Téléchargement : 1 Mio sur 10 Mio (10 %)"
        );
        assert_eq!(
            seconds_remaining(Phase::Downloading, 1_048_576, 10 * 1_048_576, 0.0),
            None
        );
        assert_eq!(
            progress_line(Phase::Connecting, 0, 0, 0.0),
            "Connexion au serveur…"
        );
        assert!(progress_line(Phase::Verifying, 5, 10, 0.0).starts_with("Vérification de la somme"));
        assert_eq!(progress_fraction(0, 0), None);
        // Au-delà du total : borné à 100 %.
        assert_eq!(progress_fraction(20, 10), Some(1.0));
    }

    #[test]
    fn etat_du_cache() {
        assert_eq!(
            status_line(&ubuntu(ImageState::Absent)),
            "À télécharger · 886 Mio"
        );
        let mut cached = ubuntu(ImageState::Cached);
        cached.cached_bytes = 929_249_792;
        assert_eq!(status_line(&cached), "Dans le cache · 886 Mio");
        let mut partial = ubuntu(ImageState::Partial);
        partial.cached_bytes = 100 * 1_048_576;
        let p = status_line(&partial);
        assert!(p.contains("100 Mio sur 886 Mio") && p.contains("reprise"));
        assert!(status_line(&ubuntu(ImageState::WrongSize)).contains("inutilisable"));
        assert!(needs_download(&ubuntu(ImageState::Absent)));
        assert!(needs_download(&ubuntu(ImageState::Partial)));
        assert!(!needs_download(&ubuntu(ImageState::Cached)));
        assert!(!needs_download(&ubuntu(ImageState::WrongSize)));
        assert!(needs_removal(&ubuntu(ImageState::WrongSize)));
    }

    #[test]
    fn taille_de_disque_minimale() {
        assert_eq!(disk_choices(None), [32, 64, 128, 256]);
        let mut u = ubuntu(ImageState::Absent);
        u.min_disk_gib = 4;
        assert_eq!(disk_choices(Some(&u)), [16, 32, 64, 128, 256]);
        // Kali : 25 Gio minimum, donc pas de choix de 16 Gio.
        let mut kali = image("kali-2026.3", "kali", ImageState::Absent);
        kali.min_disk_gib = 25;
        kali.default_user = "kali".into();
        assert_eq!(disk_choices(Some(&kali)), [32, 64, 128, 256]);
        assert_eq!(clamped_disk(16, Some(&kali)), 32);
        assert_eq!(clamped_disk(64, Some(&kali)), 64);
        assert_eq!(clamped_disk(100, Some(&kali)), 128);
        assert_eq!(clamped_disk(1000, Some(&kali)), 256);
    }

    #[test]
    fn compte_par_defaut_refuse() {
        let u = ubuntu(ImageState::Absent);
        assert!(account_problem("ubuntu", Some(&u)).is_some());
        assert_eq!(account_problem("louis", Some(&u)), None);
        assert_eq!(account_problem("ubuntu", None), None);
    }

    #[test]
    fn mentions() {
        let mut kali = image("ubuntu-26.04", "kali", ImageState::Absent);
        kali.secure_boot = false;
        kali.archive = true;
        let n = notes(&kali);
        assert!(n.iter().any(|t| t.contains("Secure Boot sera désactivé")));
        assert!(n.iter().any(|t| t.contains("extraite")));
        assert!(n.contains(&"Groupe administrateur : sudo.".to_string()));
        let mut debian = ubuntu(ImageState::Absent);
        debian.rolling = true;
        assert!(notes(&debian).iter().any(|t| t.contains("latest")));
        assert!(!notes(&ubuntu(ImageState::Absent))
            .iter()
            .any(|t| t.contains("Secure Boot")));
        let mut wheel = ubuntu(ImageState::Absent);
        wheel.admin_group = "wheel".into();
        assert!(notes(&wheel).contains(&"Groupe administrateur : wheel.".to_string()));
    }

    #[test]
    fn symboles_generiques() {
        for d in ["ubuntu", "debian", "fedora", "kali", "autre"] {
            assert!(!symbol_for_distro(d).is_empty());
        }
        assert_eq!(symbol_for_distro("autre"), "terminal");
    }

    #[test]
    fn recherche_dans_la_liste() {
        let list = [
            ubuntu(ImageState::Absent),
            image("kali-2026.3", "kali", ImageState::Absent),
        ];
        assert_eq!(image_for_distro("kali", &list).unwrap().id, "kali-2026.3");
        assert!(image_for_distro("fedora", &list).is_none());
        assert_eq!(
            image_by_id(Some("ubuntu-26.04"), &list).unwrap().distro,
            "ubuntu"
        );
        assert!(image_by_id(None, &list).is_none());
    }
}
