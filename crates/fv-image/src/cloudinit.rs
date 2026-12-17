//! Média NoCloud de cloud-init (`cidata`) : user-data (compte, nom d'hôte), meta-data (identité
//! de l'instance), network-config (DHCP sur toute interface `en*`).
//!
//! Le mot de passe n'est jamais écrit en clair : seul son hachage SHA-512 crypt entre dans le
//! user-data, et le média reste dans le bundle de la VM.

use crate::iso9660::{self, IsoFile};
use crate::ImageError;

/// Paramètres du premier démarrage.
pub struct CloudInit<'a> {
    pub instance_id: &'a str,
    pub hostname: &'a str,
    pub username: &'a str,
    /// Hachage `$6$…` (voir [`crate::crypt::hash_password`]).
    pub password_hash: &'a str,
    /// Groupes du compte (Ubuntu/Debian/Kali : `sudo` ; Fedora : `wheel`).
    pub groups: &'a [&'a str],
}

/// Nom d'hôte DNS valide dérivé du nom de la VM : minuscules, `[a-z0-9-]`, sans tiret aux bords,
/// 63 caractères au plus (`Mon Ubuntu_2` -> `mon-ubuntu-2`).
pub fn sanitize_hostname(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() {
                c
            } else {
                '-'
            }
        })
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let s = s.trim_matches('-');
    let s: String = s.chars().take(63).collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "linux".into()
    } else {
        s
    }
}

/// Nom d'utilisateur Linux valide (`[a-z_][a-z0-9_-]{0,31}`, pas `root`).
pub fn validate_username(u: &str) -> Result<(), ImageError> {
    let ok = !u.is_empty()
        && u.len() <= 32
        && u != "root"
        && u.chars().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || c == '_' || (i > 0 && (c.is_ascii_digit() || c == '-'))
        });
    if ok {
        Ok(())
    } else {
        Err(ImageError::Invalid(format!(
            "nom d'utilisateur Linux invalide : « {u} » (minuscules, chiffres, - et _ ; pas root)"
        )))
    }
}

/// Mot de passe acceptable (non vide, sans saut de ligne ni caractère de contrôle).
pub fn validate_password(p: &str) -> Result<(), ImageError> {
    if p.is_empty() || p.chars().any(|c| c.is_control()) {
        return Err(ImageError::Invalid(
            "mot de passe vide ou contenant un caractère de contrôle".into(),
        ));
    }
    Ok(())
}

/// Texte entre apostrophes YAML.
fn yaml_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub fn user_data(c: &CloudInit<'_>) -> String {
    let groups = c.groups.join(", ");
    format!(
        "#cloud-config\n\
         hostname: {host}\n\
         manage_etc_hosts: true\n\
         ssh_pwauth: true\n\
         users:\n\
         \x20 - name: {user}\n\
         \x20   gecos: {user}\n\
         \x20   groups: [{groups}]\n\
         \x20   shell: /bin/bash\n\
         \x20   sudo: ALL=(ALL) NOPASSWD:ALL\n\
         \x20   lock_passwd: false\n\
         \x20   passwd: {hash}\n",
        host = c.hostname,
        user = c.username,
        groups = groups,
        hash = yaml_quote(c.password_hash),
    )
}

pub fn meta_data(c: &CloudInit<'_>) -> String {
    format!(
        "instance-id: {}\nlocal-hostname: {}\n",
        c.instance_id, c.hostname
    )
}

/// DHCP sur toute carte `en*`, sans lier la configuration à une adresse MAC (un clone reçoit une
/// nouvelle MAC et doit garder son réseau).
pub fn network_config() -> &'static str {
    "version: 2\nethernets:\n  nics:\n    match:\n      name: \"en*\"\n    dhcp4: true\n    dhcp-identifier: mac\n"
}

/// Image ISO `cidata` complète.
pub fn build_iso(c: &CloudInit<'_>) -> Result<Vec<u8>, ImageError> {
    validate_username(c.username)?;
    if !c.password_hash.starts_with("$6$") || c.password_hash.contains(['\n', '\'']) {
        return Err(ImageError::Invalid(
            "hachage de mot de passe invalide".into(),
        ));
    }
    let (u, m) = (user_data(c), meta_data(c));
    iso9660::build(
        "cidata",
        &[
            IsoFile {
                name: "user-data",
                data: u.as_bytes(),
            },
            IsoFile {
                name: "meta-data",
                data: m.as_bytes(),
            },
            IsoFile {
                name: "network-config",
                data: network_config().as_bytes(),
            },
        ],
    )
}

/// Identifiant d'instance neuf (`iid-` + 16 hexadécimaux aléatoires).
pub fn new_instance_id() -> String {
    let mut raw = [0u8; 8];
    // SAFETY: tampon valide de 8 octets.
    let r = unsafe { libc::getentropy(raw.as_mut_ptr().cast(), raw.len()) };
    assert_eq!(r, 0, "getentropy");
    format!(
        "iid-{}",
        raw.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypt;

    fn sample<'a>(hash: &'a str) -> CloudInit<'a> {
        CloudInit {
            instance_id: "iid-1",
            hostname: "ubuntu-test",
            username: "louis",
            password_hash: hash,
            groups: &["sudo", "adm"],
        }
    }

    #[test]
    fn noms_d_hote() {
        assert_eq!(sanitize_hostname("Mon Ubuntu_2"), "mon-ubuntu-2");
        assert_eq!(sanitize_hostname("--a  b--"), "a-b");
        assert_eq!(sanitize_hostname("___"), "linux");
        assert_eq!(sanitize_hostname(&"x".repeat(80)).len(), 63);
    }

    #[test]
    fn utilisateurs_et_mots_de_passe() {
        for ok in ["louis", "_a", "a-b_1"] {
            assert!(validate_username(ok).is_ok(), "{ok}");
        }
        for bad in ["", "root", "Louis", "1a", "a b", "-a", &"x".repeat(33)] {
            assert!(validate_username(bad).is_err(), "{bad}");
        }
        assert!(validate_password("é à-ç 'x'").is_ok());
        assert!(validate_password("").is_err());
        assert!(validate_password("a\nb").is_err());
    }

    #[test]
    fn contenu_sans_mot_de_passe_en_clair() {
        let hash = crypt::hash_password("Tr3s-Secret!");
        let c = sample(&hash);
        let ud = user_data(&c);
        assert!(ud.starts_with("#cloud-config\n"));
        assert!(ud.contains("name: louis") && ud.contains("lock_passwd: false"));
        assert!(ud.contains(&format!("passwd: '{hash}'")));
        let iso = build_iso(&c).unwrap();
        let text = String::from_utf8_lossy(&iso);
        assert!(!text.contains("Tr3s-Secret!"), "jamais en clair");
        assert!(
            text.contains("instance-id: iid-1") && text.contains("local-hostname: ubuntu-test")
        );
        assert!(text.contains("name: \"en*\"") && !text.contains("macaddress"));
    }

    #[test]
    fn refuse_hachage_ou_utilisateur_invalide() {
        assert!(build_iso(&sample("motdepasse")).is_err());
        let mut c = sample("$6$s$h");
        c.username = "root";
        assert!(build_iso(&c).is_err());
        assert_ne!(new_instance_id(), new_instance_id());
    }
}
