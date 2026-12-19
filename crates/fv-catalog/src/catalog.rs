//! Catalogue épinglé des images cloud officielles (ARM64) : pour chaque entrée, l'URL HTTPS du
//! projet, la version, la taille et la somme du fichier (SHA-256 ou SHA-512) recopiées après
//! vérification contre le fichier de sommes publié (et sa signature quand il y en a une).
//!
//! La somme épinglée est la racine de confiance du téléchargement : un fichier dont la somme
//! diffère est refusé, quel que soit le miroir. Une entrée « roulante » (Debian `latest`) change
//! à chaque publication du projet : le catalogue doit alors être mis à jour (voir
//! [`Entry::rolling`]).

use fv_config::LinuxDistro;

/// Somme épinglée d'un fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checksum<'a> {
    Sha256(&'a str),
    Sha512(&'a str),
}

impl<'a> Checksum<'a> {
    pub fn algorithm(self) -> &'static str {
        match self {
            Self::Sha256(_) => "SHA-256",
            Self::Sha512(_) => "SHA-512",
        }
    }

    pub fn hex(self) -> &'a str {
        match self {
            Self::Sha256(h) | Self::Sha512(h) => h,
        }
    }
}

/// Un fichier à télécharger : nom dans le cache, taille et somme épinglées. [`Entry::target`] en
/// dérive un pour le catalogue ; d'autres médias (ISO virtio-win) en fabriquent un directement.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub file_name: &'a str,
    pub size: u64,
    pub checksum: Checksum<'a>,
    /// Précision ajoutée au message d'une somme fausse (entrée « roulante »), sinon vide.
    pub hint: &'a str,
}

/// Forme du fichier téléchargé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Image disque qcow2 (convertie en brut à la création).
    Qcow2,
    /// Archive `tar.xz` contenant une image disque brute (éventuellement creuse au format GNU) :
    /// `member` est le nom du fichier dans l'archive.
    TarXzRaw { member: &'static str },
}

/// Signature OpenPGP publiée par le projet, pour un contrôle manuel ou une mise à jour du
/// catalogue. Ferrovisor ne la vérifie pas à l'exécution (voir `docs/phase-16b.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signature {
    pub url: &'static str,
    /// Empreinte de la clé officielle (40 hexadécimaux majuscules).
    pub fingerprint: &'static str,
    /// Le fichier de sommes est lui-même signé en clair (Fedora) au lieu d'avoir une signature
    /// détachée.
    pub clear_signed: bool,
}

/// Une image du catalogue.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    /// Identifiant stable : `ubuntu-26.04`.
    pub id: &'static str,
    pub distro: LinuxDistro,
    pub name: &'static str,
    pub version: &'static str,
    /// Nom du fichier dans le cache (`images/<file_name>`).
    pub file_name: &'static str,
    /// URL officielles, dans l'ordre d'essai (la première est celle du projet).
    pub urls: &'static [&'static str],
    pub size: u64,
    pub checksum: Checksum<'static>,
    /// Fichier de sommes publié par le projet (pour mettre le catalogue à jour).
    pub sums_url: &'static str,
    pub signature: Option<Signature>,
    pub format: Format,
    /// Groupes du compte créé (administrateur : `sudo` ou `wheel`).
    pub admin_groups: &'static [&'static str],
    /// Compte créé par défaut par l'image : à ne pas réutiliser comme nom de compte.
    pub default_user: &'static str,
    /// Le shim de l'image est signé : Secure Boot possible.
    pub secure_boot: bool,
    /// Taille virtuelle du disque de l'image, arrondie au Gio supérieur (le disque de la VM ne
    /// peut pas être plus petit).
    pub min_disk_gib: u64,
    /// L'URL désigne « la dernière image » : le fichier change sans changer d'adresse.
    pub rolling: bool,
    /// Particularité à signaler à l'utilisateur.
    pub note: &'static str,
}

impl Entry {
    /// Ce que le téléchargement a besoin de connaître de l'entrée.
    pub fn target(&self) -> Target<'_> {
        Target {
            file_name: self.file_name,
            size: self.size,
            checksum: self.checksum,
            hint: if self.rolling { self.note } else { "" },
        }
    }

    /// Le fichier est une archive à extraire (et non une image directement convertible).
    pub fn is_archive(&self) -> bool {
        matches!(self.format, Format::TarXzRaw { .. })
    }
}

/// Le catalogue, dans l'ordre d'affichage.
pub static ENTRIES: &[Entry] = &[
    Entry {
        id: "ubuntu-26.04",
        distro: LinuxDistro::Ubuntu,
        name: "Ubuntu Server 26.04 LTS",
        version: "26.04",
        file_name: "ubuntu-26.04-server-cloudimg-arm64.img",
        urls: &["https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-arm64.img"],
        size: 929_249_792,
        checksum: Checksum::Sha256("7fd0f52ad740e2ab1b174b3019eded655ed9334a5815098eb0e8c0056b9ee950"),
        sums_url: "https://cloud-images.ubuntu.com/releases/26.04/release/SHA256SUMS",
        signature: Some(Signature {
            url: "https://cloud-images.ubuntu.com/releases/26.04/release/SHA256SUMS.gpg",
            fingerprint: "D2EB44626FDDC30B513D5BB71A5D6C4C7DB87C81",
            clear_signed: false,
        }),
        format: Format::Qcow2,
        admin_groups: &["sudo", "adm"],
        default_user: "ubuntu",
        secure_boot: true,
        min_disk_gib: 4,
        rolling: false,
        note: "",
    },
    Entry {
        id: "debian-13",
        distro: LinuxDistro::Debian,
        name: "Debian 13 « trixie » (genericcloud)",
        version: "13",
        file_name: "debian-13-genericcloud-arm64.qcow2",
        urls: &["https://cdimage.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2"],
        size: 339_214_336,
        checksum: Checksum::Sha512("d9edec26f04bb196caa6d49e351be5b2b1e34db01cfb954b4a70da605b4c64e2128b7520c8ca25e226da2c504ca56c35df186c3ee62368aa62b5a615c283135c"),
        sums_url: "https://cdimage.debian.org/images/cloud/trixie/latest/SHA512SUMS",
        signature: None,
        format: Format::Qcow2,
        admin_groups: &["sudo", "adm"],
        default_user: "debian",
        secure_boot: true,
        min_disk_gib: 3,
        rolling: true,
        note: "L'adresse « latest » change à chaque publication : si la somme ne correspond plus, \
               le catalogue de Ferrovisor doit être mis à jour.",
    },
    Entry {
        id: "fedora-45",
        distro: LinuxDistro::Fedora,
        name: "Fedora Cloud Base 45",
        version: "45",
        file_name: "Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2",
        // dl.fedoraproject.org peut refuser les clients automatiques (Anubis) : miroirs ensuite.
        urls: &[
            "https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2",
            "https://mirror.in2p3.fr/pub/fedora/linux/releases/45/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2",
            "https://download.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2",
        ],
        size: 596_705_280,
        checksum: Checksum::Sha256("1632acc8bc14d45b6c9596a0acc71b070d3748d1abdcf1a519be5c983bb0286c"),
        sums_url: "https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/aarch64/images/Fedora-Cloud-45-1.4-aarch64-CHECKSUM",
        signature: Some(Signature {
            url: "https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/aarch64/images/Fedora-Cloud-45-1.4-aarch64-CHECKSUM",
            fingerprint: "4F50A6114CD5C6976A7F1179655A4B02F577861E",
            clear_signed: true,
        }),
        format: Format::Qcow2,
        admin_groups: &["wheel"],
        default_user: "fedora",
        secure_boot: true,
        min_disk_gib: 5,
        rolling: false,
        note: "",
    },
    Entry {
        id: "kali-2026.3",
        distro: LinuxDistro::Kali,
        name: "Kali Linux 2026.3 (cloud genericcloud)",
        version: "2026.3",
        file_name: "kali-linux-2026.3-cloud-genericcloud-arm64.tar.xz",
        urls: &["https://kali.download/cloud-images/kali-2026.3/kali-linux-2026.3-cloud-genericcloud-arm64.tar.xz"],
        size: 227_998_904,
        checksum: Checksum::Sha256("99710b573bf64fb6d995fac564923c1d24881cad6a2002ea9c88f4fb48cf78af"),
        sums_url: "https://kali.download/cloud-images/kali-2026.3/SHA256SUMS",
        signature: None,
        format: Format::TarXzRaw { member: "disk.raw" },
        admin_groups: &["sudo", "adm"],
        default_user: "kali",
        // Essai réel (16b) : le chargeur de l'image n'est pas signé par une clé de notre `db`
        // (« Access Denied » du firmware) ; l'image démarre sans Secure Boot.
        secure_boot: false,
        min_disk_gib: 25,
        rolling: false,
        note: "Archive tar.xz : l'image (25 Gio, creuse) est extraite à la création. Secure Boot \
               désactivé (chargeur non signé). La console série de l'image ouvre un shell root \
               sans mot de passe.",
    },
];

/// Toutes les entrées.
pub fn entries() -> &'static [Entry] {
    ENTRIES
}

/// Entrée par identifiant (`ubuntu-26.04`).
pub fn find(id: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.id.eq_ignore_ascii_case(id))
}

/// Entrée d'une distribution : la version demandée (`26.04`) ou, à défaut, la première du
/// catalogue pour cette distribution (la plus récente).
pub fn find_distro(distro: LinuxDistro, version: Option<&str>) -> Option<&'static Entry> {
    ENTRIES
        .iter()
        .filter(|e| e.distro == distro)
        .find(|e| version.is_none_or(|v| e.version == v))
}

/// Contrôles de cohérence du catalogue lui-même (testés).
pub fn check_catalog() -> Result<(), String> {
    let mut ids = std::collections::HashSet::new();
    for e in ENTRIES {
        if !ids.insert(e.id) {
            return Err(format!("identifiant en double : {}", e.id));
        }
        if e.urls.is_empty() || e.urls.iter().any(|u| !u.starts_with("https://")) {
            return Err(format!("{} : URL HTTPS exigées", e.id));
        }
        let want = match e.checksum {
            Checksum::Sha256(_) => 64,
            Checksum::Sha512(_) => 128,
        };
        let h = e.checksum.hex();
        if h.len() != want
            || !h
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!("{} : somme mal formée", e.id));
        }
        for u in e.urls {
            if !u.ends_with(&format!("/{}", e.file_name)) {
                return Err(format!("{} : l'URL ne finit pas par {}", e.id, e.file_name));
            }
        }
        if e.file_name.contains('/') || e.file_name.starts_with('.') {
            return Err(format!("{} : nom de fichier suspect", e.id));
        }
        if let Some(s) = e.signature {
            let f = s.fingerprint;
            if f.len() != 40
                || !f
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
            {
                return Err(format!("{} : empreinte de clé invalide", e.id));
            }
        }
        if e.admin_groups.is_empty() || e.size == 0 || e.min_disk_gib == 0 {
            return Err(format!("{} : champ manquant", e.id));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_coherent() {
        check_catalog().unwrap();
        assert_eq!(entries().len(), 4);
    }

    #[test]
    fn recherches() {
        assert_eq!(find("UBUNTU-26.04").unwrap().distro, LinuxDistro::Ubuntu);
        assert!(find("windows").is_none());
        assert_eq!(
            find_distro(LinuxDistro::Kali, None).unwrap().id,
            "kali-2026.3"
        );
        assert!(find_distro(LinuxDistro::Kali, Some("2025.1")).is_none());
        assert!(find_distro(LinuxDistro::Alpine, None).is_none());
        // Chaque distribution du catalogue crée un compte administrateur adapté.
        assert_eq!(find("fedora-45").unwrap().admin_groups, &["wheel"]);
        assert!(find("debian-13").unwrap().rolling);
        assert!(find("kali-2026.3").unwrap().is_archive());
    }
}
