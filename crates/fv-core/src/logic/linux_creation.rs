//! Création d'une VM Linux depuis l'assistant (étape 16a) : validation et valeurs par défaut.
//! Descendu de Swift (`LinuxCreation` et les règles de bureau de `LinuxDesktopLogic`, étape 19h
//! lot 1). Le nom d'utilisateur et le mot de passe suivent la règle de `fv-image` (celle du cœur
//! à la création), le nom de VM celle de `fv-config`.

use fv_config::{LinuxDesktop, LinuxDistro, DESKTOP_MIN_DISK_GIB, DESKTOP_MIN_MEMORY_MIB};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use super::catalog::{account_problem, needs_removal, ImageFacts};

/// D'où vient le système de la VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Image officielle du catalogue : téléchargée et vérifiée par Ferrovisor (étape 16b).
    Catalog,
    /// Image disque cloud préinstallée : compte créé au premier démarrage (rapide).
    CloudImage,
    /// Installateur d'une ISO (la distribution se pilote soi-même).
    Iso,
}

impl Source {
    pub fn title(self) -> &'static str {
        match self {
            Self::Catalog => "Image officielle (téléchargée)",
            Self::CloudImage => "Image disque cloud (fichier)",
            Self::Iso => "Image ISO (installateur)",
        }
    }
}

/// Distributions proposées, dans l'ordre d'affichage : (identifiant du cœur, nom).
pub const DISTROS: [(&str, &str); 6] = [
    ("ubuntu", "Ubuntu"),
    ("debian", "Debian"),
    ("fedora", "Fedora"),
    ("kali", "Kali Linux"),
    ("alpine", "Alpine"),
    ("other", "Autre"),
];

/// Devine la distribution d'après le nom du fichier (`ubuntu-26.04-…img`, `kali-linux-…`).
pub fn guess_distro(file_name: &str) -> &'static str {
    let n = file_name.to_lowercase();
    DISTROS
        .iter()
        .map(|(id, _)| *id)
        .find(|id| *id != "other" && n.contains(id))
        .unwrap_or("other")
}

/// Nom d'utilisateur Linux valide : `[a-z_][a-z0-9_-]{0,31}`, pas `root`.
pub fn is_valid_username(u: &str) -> bool {
    fv_image::cloudinit::validate_username(u).is_ok()
}

/// Mot de passe acceptable : non vide, sans caractère de contrôle (saut de ligne compris).
pub fn is_valid_password(p: &str) -> bool {
    fv_image::cloudinit::validate_password(p).is_ok()
}

/// Propose un compte d'après le nom de session du Mac (minuscules, sans accents ni espaces).
pub fn suggested_username(mac_user: &str) -> String {
    let folded: String = mac_user
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase();
    let mut out = String::new();
    for c in folded.chars() {
        // Chiffres et « - » ne peuvent pas ouvrir le nom.
        let inner = !out.is_empty() && (c.is_ascii_digit() || c == '-');
        if c.is_ascii_lowercase() || c == '_' || inner {
            out.push(c);
        }
    }
    let name: String = out.chars().take(32).collect();
    if is_valid_username(&name) {
        name
    } else {
        "linux".into()
    }
}

const BAD_USERNAME: &str =
    "Nom de compte invalide : minuscules, chiffres, « - » et « _ », sans « root ».";
const NEED_PASSWORD: &str = "Choisissez un mot de passe.";

/// Bureau installé par défaut pour une distribution : GNOME (Ubuntu, Debian, Fedora), Xfce
/// (Kali) ; `None` : aucun bureau proposé (Alpine, autre).
pub fn default_desktop_name(distro: &str) -> Option<&'static str> {
    if distro.chars().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    match LinuxDistro::parse(distro)?.default_desktop() {
        LinuxDesktop::None => None,
        d => Some(d.label()),
    }
}

/// Le bureau s'installe depuis une image cloud (cloud-init) ou par l'installation automatique
/// d'une ISO (agent, première configuration) ; pas avec l'installateur assisté.
pub fn desktop_offered(source: Source, distro: &str, unattended: bool) -> bool {
    (source != Source::Iso || unattended) && default_desktop_name(distro).is_some()
}

/// Valeur de `LinuxCreateRequest.desktop` : `default` (bureau de la distribution) ou `none`.
pub fn desktop_request_value(
    wanted: bool,
    source: Source,
    distro: &str,
    unattended: bool,
) -> &'static str {
    if wanted && desktop_offered(source, distro, unattended) {
        "default"
    } else {
        "none"
    }
}

/// Ce qui empêche de créer la VM avec un bureau (`None` : rien).
pub fn desktop_problem(distro: &str, disk_gib: u64, memory_mib: u64) -> Option<String> {
    let name = default_desktop_name(distro).unwrap_or("Le bureau");
    if disk_gib < DESKTOP_MIN_DISK_GIB {
        return Some(format!(
            "{name} demande un disque d'au moins {DESKTOP_MIN_DISK_GIB} Gio."
        ));
    }
    if memory_mib < DESKTOP_MIN_MEMORY_MIB {
        return Some(format!(
            "{name} demande au moins {} Gio de mémoire (4 Gio conseillés).",
            DESKTOP_MIN_MEMORY_MIB / 1024
        ));
    }
    None
}

/// Ce que l'assistant a saisi pour la création d'une VM Linux.
pub struct Input<'a> {
    pub source: Source,
    pub file_path: Option<&'a str>,
    pub username: &'a str,
    pub password: &'a str,
    pub catalog_image: Option<&'a ImageFacts>,
    pub desktop: bool,
    pub disk_gib: u64,
    pub memory_mib: u64,
    pub unattended: bool,
    pub distro: Option<&'a str>,
}

/// Un bureau est demandé : disque et mémoire suffisants (avec une taille nulle : non vérifié).
fn desktop_check(i: &Input) -> Option<String> {
    let counts = i.source != Source::Iso || i.unattended;
    if !counts || i.disk_gib == 0 || i.memory_mib == 0 {
        return None;
    }
    let distro = i.catalog_image.map(|c| c.distro.as_str()).or(i.distro);
    desktop_problem(distro.unwrap_or("other"), i.disk_gib, i.memory_mib)
}

/// Ce qui empêche de créer la VM (`None` : tout est prêt).
pub fn problem(i: &Input) -> Option<String> {
    if i.desktop {
        if let Some(p) = desktop_check(i) {
            return Some(p);
        }
    }
    let account = |need_password: bool| -> Option<String> {
        if !is_valid_username(i.username) {
            return Some(BAD_USERNAME.into());
        }
        if need_password && !is_valid_password(i.password) {
            return Some(NEED_PASSWORD.into());
        }
        None
    };
    match i.source {
        Source::Catalog => {
            let Some(image) = i.catalog_image else {
                return Some("Choisissez une image du catalogue.".into());
            };
            if needs_removal(image) {
                return Some(format!(
                    "Le fichier de « {} » dans le cache est inutilisable : supprimez-le puis retéléchargez-le.",
                    image.name
                ));
            }
            if !is_valid_username(i.username) {
                return Some(BAD_USERNAME.into());
            }
            if let Some(p) = account_problem(i.username, Some(image)) {
                return Some(p);
            }
            if !is_valid_password(i.password) {
                return Some(NEED_PASSWORD.into());
            }
            None
        }
        Source::Iso => {
            if i.file_path.is_none() {
                return Some("Choisissez une image ISO.".into());
            }
            if i.unattended {
                return account(true);
            }
            None
        }
        Source::CloudImage => {
            if i.file_path.is_none() {
                return Some("Choisissez une image disque cloud (.img, .qcow2).".into());
            }
            account(true)
        }
    }
}

/// Paramètres de la requête de création Linux (l'enregistrement UniFFI est fabriqué par `fv-ffi`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub iso_path: Option<String>,
    pub disk_gib: u64,
    pub unattended: bool,
    pub distro: String,
    pub image_path: Option<String>,
    pub catalog_id: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub desktop: String,
    pub no_autologin: bool,
    pub no_regional: bool,
}

/// Ce que l'assistant choisit en plus de la saisie.
pub struct Options<'a> {
    pub distro: &'a str,
    pub autologin: bool,
    /// Langue, fuseau et clavier du Mac (image cloud ou catalogue) ; sinon ceux de l'image.
    pub mac_regional: bool,
}

/// Requête de création Linux (`None` : [`problem`] n'est pas vide, aucun identifiant ne sort).
/// L'installation automatique n'existe qu'avec une ISO (mode avancé).
pub fn plan(input: &Input, opt: &Options) -> Option<Plan> {
    let auto = input.unattended && input.source == Source::Iso;
    let checked = Input {
        unattended: auto,
        distro: Some(opt.distro),
        ..*input
    };
    if problem(&checked).is_some() {
        return None;
    }
    let effective = input
        .catalog_image
        .map(|c| c.distro.as_str())
        .unwrap_or(opt.distro);
    let desktop = desktop_request_value(input.desktop, input.source, effective, auto).to_string();
    if let (Source::Catalog, Some(image)) = (input.source, input.catalog_image) {
        return Some(Plan {
            iso_path: None,
            disk_gib: input.disk_gib.max(image.min_disk_gib),
            unattended: false,
            distro: image.distro.clone(),
            image_path: None,
            catalog_id: Some(image.id.clone()),
            username: Some(input.username.to_string()),
            password: Some(input.password.to_string()),
            desktop,
            no_autologin: !opt.autologin,
            no_regional: !opt.mac_regional,
        });
    }
    let cloud = input.source == Source::CloudImage;
    let account = cloud || auto;
    let own = |s: &str| account.then(|| s.to_string());
    Some(Plan {
        iso_path: if cloud {
            None
        } else {
            input.file_path.map(String::from)
        },
        disk_gib: input.disk_gib,
        unattended: auto,
        distro: opt.distro.to_string(),
        image_path: if cloud {
            input.file_path.map(String::from)
        } else {
            None
        },
        catalog_id: None,
        username: own(input.username),
        password: own(input.password),
        desktop,
        no_autologin: !opt.autologin,
        no_regional: !(account && opt.mac_regional),
    })
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{ImageFacts, ImageState};
    use super::*;

    fn image(state: ImageState, min_disk: u64) -> ImageFacts {
        ImageFacts {
            id: "ubuntu-26.04".into(),
            distro: "ubuntu".into(),
            name: "Ubuntu Server 26.04 LTS".into(),
            size_bytes: 929_249_792,
            state,
            cached_bytes: 0,
            min_disk_gib: min_disk,
            default_user: "ubuntu".into(),
            admin_group: "sudo".into(),
            secure_boot: true,
            rolling: false,
            archive: false,
        }
    }

    fn input<'a>(source: Source, file: Option<&'a str>, user: &'a str, pw: &'a str) -> Input<'a> {
        Input {
            source,
            file_path: file,
            username: user,
            password: pw,
            catalog_image: None,
            desktop: false,
            disk_gib: 0,
            memory_mib: 0,
            unattended: false,
            distro: None,
        }
    }

    fn opts(distro: &str) -> Options<'_> {
        Options {
            distro,
            autologin: true,
            mac_regional: true,
        }
    }

    #[test]
    fn distribution_devinee_depuis_le_nom_du_fichier() {
        assert_eq!(
            guess_distro("ubuntu-26.04-server-cloudimg-arm64.img"),
            "ubuntu"
        );
        assert_eq!(
            guess_distro("kali-linux-2026.4-installer-arm64.iso"),
            "kali"
        );
        assert_eq!(guess_distro("Fedora-Cloud-Base.qcow2"), "fedora");
        assert_eq!(guess_distro("machin.img"), "other");
    }

    #[test]
    fn noms_d_utilisateur() {
        for ok in ["louis", "_a", "a-b_1", "x"] {
            assert!(is_valid_username(ok), "{ok}");
        }
        for bad in ["", "root", "Louis", "1a", "-a", "a b", "é", &"x".repeat(33)] {
            assert!(!is_valid_username(bad), "{bad}");
        }
    }

    #[test]
    fn compte_propose_depuis_la_session_du_mac() {
        assert_eq!(suggested_username("Jean DUPONT"), "jeandupont");
        assert_eq!(suggested_username("Élodie"), "elodie");
        assert_eq!(suggested_username("007"), "linux");
        assert_eq!(suggested_username("root"), "linux");
    }

    #[test]
    fn mots_de_passe() {
        assert!(is_valid_password("é à-ç 'x'"));
        assert!(!is_valid_password(""));
        assert!(!is_valid_password("a\nb"));
    }

    #[test]
    fn problemes_avant_creation() {
        assert!(problem(&input(Source::Iso, None, "", "")).is_some());
        // ISO : ni compte ni mot de passe requis (l'installateur les demande).
        assert!(problem(&input(Source::Iso, Some("/a.iso"), "", "")).is_none());
        assert!(problem(&input(Source::CloudImage, None, "louis", "x")).is_some());
        assert!(problem(&input(Source::CloudImage, Some("/c.img"), "root", "x")).is_some());
        assert!(problem(&input(Source::CloudImage, Some("/c.img"), "louis", "")).is_some());
        assert!(problem(&input(Source::CloudImage, Some("/c.img"), "louis", "x")).is_none());
    }

    fn cloud_input<'a>() -> Input<'a> {
        Input {
            disk_gib: 64,
            memory_mib: 4096,
            ..input(Source::CloudImage, Some("/c.img"), "louis", "mdp")
        }
    }

    #[test]
    fn requete_image_cloud() {
        let r = plan(&cloud_input(), &opts("ubuntu")).unwrap();
        assert!(r.iso_path.is_none() && !r.unattended);
        assert_eq!(r.image_path.as_deref(), Some("/c.img"));
        assert_eq!(r.username.as_deref(), Some("louis"));
        assert_eq!(r.password.as_deref(), Some("mdp"));
        assert_eq!(r.distro, "ubuntu");
    }

    #[test]
    fn requete_iso_sans_compte() {
        let i = Input {
            disk_gib: 64,
            memory_mib: 4096,
            ..input(Source::Iso, Some("/k.iso"), "x", "y")
        };
        let r = plan(&i, &opts("kali")).unwrap();
        assert_eq!(r.iso_path.as_deref(), Some("/k.iso"));
        assert!(r.image_path.is_none() && r.username.is_none() && r.password.is_none());
        // Jamais d'identifiants dans une requête invalide.
        let bad = Input {
            disk_gib: 8,
            memory_mib: 1024,
            ..input(Source::CloudImage, None, "louis", "x")
        };
        assert!(plan(&bad, &opts("kali")).is_none());
    }

    #[test]
    fn langue_fuseau_clavier_du_mac_par_defaut() {
        let cloud = plan(&cloud_input(), &opts("ubuntu")).unwrap();
        assert!(!cloud.no_regional, "réglages du Mac repris par défaut");
        let off = plan(
            &cloud_input(),
            &Options {
                mac_regional: false,
                ..opts("ubuntu")
            },
        )
        .unwrap();
        assert!(off.no_regional);
        // Une ISO n'a pas de cloud-init : rien à régler.
        let iso = Input {
            disk_gib: 64,
            memory_mib: 4096,
            ..input(Source::Iso, Some("/k.iso"), "x", "y")
        };
        assert!(plan(&iso, &opts("kali")).unwrap().no_regional);
    }

    #[test]
    fn requete_depuis_le_catalogue() {
        let u = image(ImageState::Cached, 4);
        let i = Input {
            catalog_image: Some(&u),
            disk_gib: 2,
            memory_mib: 2048,
            ..input(Source::Catalog, None, "louis", "mdp")
        };
        let r = plan(&i, &opts("ignorée")).unwrap();
        assert!(r.iso_path.is_none() && !r.unattended);
        assert_eq!(r.catalog_id.as_deref(), Some("ubuntu-26.04"));
        assert!(r.image_path.is_none());
        assert_eq!(r.distro, "ubuntu");
        assert_eq!(r.username.as_deref(), Some("louis"));
        // Disque relevé au minimum de l'image.
        assert_eq!(r.disk_gib, 4);
    }

    #[test]
    fn problemes_avec_le_catalogue() {
        let u = image(ImageState::Absent, 4);
        let p = |user: &str, pw: &str, img: Option<&ImageFacts>| {
            problem(&Input {
                catalog_image: img,
                ..input(Source::Catalog, None, user, pw)
            })
        };
        assert!(p("louis", "x", None).is_some());
        assert!(
            p("louis", "x", Some(&u)).is_none(),
            "le téléchargement se fait à la création"
        );
        assert!(p("root", "x", Some(&u)).is_some());
        assert!(p("ubuntu", "x", Some(&u))
            .unwrap()
            .contains("crée elle-même"));
        assert!(p("louis", "", Some(&u)).is_some());
        assert!(p("louis", "x", Some(&image(ImageState::WrongSize, 4))).is_some());
        let i = Input {
            catalog_image: Some(&u),
            disk_gib: 64,
            memory_mib: 2048,
            ..input(Source::Catalog, None, "root", "x")
        };
        assert!(plan(&i, &opts("ubuntu")).is_none());
    }

    #[test]
    fn bureau_par_defaut_selon_la_distribution() {
        assert_eq!(default_desktop_name("ubuntu"), Some("GNOME"));
        assert_eq!(default_desktop_name("fedora"), Some("GNOME"));
        assert_eq!(default_desktop_name("kali"), Some("Xfce"));
        assert_eq!(default_desktop_name("alpine"), None);
        assert_eq!(default_desktop_name("other"), None);
    }

    #[test]
    fn bureau_seulement_avec_une_image_cloud() {
        assert!(desktop_offered(Source::Catalog, "ubuntu", false));
        assert!(desktop_offered(Source::CloudImage, "kali", false));
        assert!(!desktop_offered(Source::Iso, "ubuntu", false));
        assert!(!desktop_offered(Source::Catalog, "alpine", false));
        assert_eq!(
            desktop_request_value(true, Source::Catalog, "kali", false),
            "default"
        );
        assert_eq!(
            desktop_request_value(false, Source::Catalog, "kali", false),
            "none"
        );
        assert_eq!(
            desktop_request_value(true, Source::Iso, "kali", false),
            "none"
        );
    }

    #[test]
    fn disque_et_memoire_minimaux() {
        assert_eq!(desktop_problem("ubuntu", 32, 4096), None);
        assert_eq!(desktop_problem("ubuntu", 20, 2048), None);
        assert!(desktop_problem("ubuntu", 16, 4096)
            .unwrap()
            .contains("20 Gio"));
        assert!(desktop_problem("kali", 32, 1024).unwrap().contains("Xfce"));
    }

    #[test]
    fn requete_de_creation_porte_le_bureau() {
        let mut img = image(ImageState::Absent, 8);
        img.id = "ubuntu-26.04".into();
        let base = Input {
            catalog_image: Some(&img),
            disk_gib: 32,
            memory_mib: 4096,
            ..input(Source::Catalog, None, "louis", "x")
        };
        let r = plan(
            &Input {
                desktop: true,
                ..base
            },
            &Options {
                autologin: false,
                ..opts("ubuntu")
            },
        )
        .unwrap();
        assert_eq!(r.desktop, "default");
        assert!(r.no_autologin);
        let sans = plan(&base, &opts("ubuntu")).unwrap();
        assert_eq!(sans.desktop, "none");
        assert!(!sans.no_autologin);
    }

    #[test]
    fn requete_iso_automatique() {
        let base = Input {
            disk_gib: 32,
            memory_mib: 4096,
            desktop: true,
            unattended: true,
            ..input(Source::Iso, Some("/x.iso"), "louis", "pw")
        };
        let r = plan(&base, &opts("debian")).unwrap();
        assert!(r.unattended);
        assert_eq!(r.username.as_deref(), Some("louis"));
        assert_eq!(r.desktop, "default");
        // Sans mot de passe : refusé ; assisté : aucun compte transmis.
        assert!(plan(
            &Input {
                password: "",
                ..base
            },
            &opts("debian")
        )
        .is_none());
        let m = plan(
            &Input {
                unattended: false,
                ..base
            },
            &opts("debian"),
        )
        .unwrap();
        assert!(!m.unattended);
        assert_eq!(m.username, None);
        assert_eq!(m.desktop, "none");
    }
}
