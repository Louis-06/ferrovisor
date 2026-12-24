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
    /// Hachage `$6$…` (voir [`crate::crypt::hash_password`]). Vide : média **sans mot de passe**
    /// (clone, étape 16e) : le compte existe déjà dans l'image clonée, son mot de passe ne change pas
    /// et rien de secret ne figure dans le média.
    pub password_hash: &'a str,
    /// Groupes du compte (Ubuntu/Debian/Kali : `sudo` ; Fedora : `wheel`).
    pub groups: &'a [&'a str],
    /// Agent Ferrovisor (binaire statique AArch64) à poser dans le média : installé hors ligne au
    /// premier démarrage (voir [`AGENT_INSTALL`]). `None` : média sans agent.
    pub agent: Option<&'a [u8]>,
    /// Bureau graphique à installer au premier démarrage (exige l'agent : c'est lui qui installe).
    pub desktop: Option<DesktopSeed<'a>>,
    /// Langue, fuseau horaire et clavier de l'invité (étape 16e) : clés `locale`, `timezone` et
    /// `keyboard` de cloud-init, puis paquets de langue installés par l'agent quand le réseau est là.
    pub regional: Option<&'a fv_agent_proto::regional::Regional>,
}

/// Bureau graphique demandé à la création (étape 16d).
#[derive(Debug, Clone, Copy)]
pub struct DesktopSeed<'a> {
    /// `gnome` ou `xfce`.
    pub kind: &'a str,
    /// Disposition de clavier XKB (`fr`).
    pub keyboard: &'a str,
    /// Ouverture de session automatique du compte créé.
    pub autologin: bool,
}

impl DesktopSeed<'_> {
    /// Valeurs sûres pour une ligne de commande (jamais d'espace, de guillemet ni de contrôle).
    fn valid(&self) -> bool {
        matches!(self.kind, "gnome" | "xfce")
            && !self.keyboard.is_empty()
            && self.keyboard.len() <= 32
            && self
                .keyboard
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ','))
    }
}

/// Nom du fichier de l'agent dans le média `cidata`.
pub const AGENT_FILE: &str = "fv-agent";

/// Installation de l'agent au premier démarrage, sans réseau : le média `cidata` (déjà monté par
/// cloud-init, puis démonté) est remonté en lecture seule ; l'agent s'installe lui-même
/// (`fv-agent install` : copie dans /usr/local/sbin, unité systemd, restorecon, démarrage) puis
/// ferme la console série ouverte sans mot de passe (`secure-console`, Kali). Rejoué pour chaque
/// nouvelle instance (clone) : idempotent. Choix « fichier dans cidata » plutôt qu'un second média
/// monté : un seul lecteur, aucun ordre de périphériques à deviner, l'agent embarqué voyage avec
/// la configuration (clone compris), et le script reste une ligne de glue (la logique est dans le
/// binaire Rust).
pub const AGENT_INSTALL: &str = "d=/run/fv-seed; dev=; for l in cidata CIDATA; do [ -e /dev/disk/by-label/$l ] && dev=/dev/disk/by-label/$l; done; [ -n \"$dev\" ] && mkdir -p $d && mount -o ro $dev $d && { if [ -x $d/fv-agent ]; then $d/fv-agent install; $d/fv-agent secure-console; fi; umount $d; }; true";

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

/// Exécuté par cloud-init à chaque NOUVELLE instance (un clone reçoit un nouvel `instance-id`,
/// voir [`renew_instance_id`]) : au tout premier démarrage il ne fait que poser un témoin ;
/// ensuite il régénère `/etc/machine-id`, sinon le clone garde l'identité de la VM d'origine.
const MACHINE_ID_RESET: &str = "if [ -e /var/lib/ferrovisor-seen ]; then rm -f /etc/machine-id \
/var/lib/dbus/machine-id; systemd-machine-id-setup; if [ -d /var/lib/dbus ]; then ln -sf \
/etc/machine-id /var/lib/dbus/machine-id; fi; else touch /var/lib/ferrovisor-seen; fi";

/// Texte entre apostrophes YAML.
fn yaml_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Commande de runcmd : l'agent (média `cidata` monté) installe lui-même l'agent, ferme la console
/// série, puis (bureau demandé) prépare l'installation du bureau, qui se poursuit dans une unité
/// systemd à part : `cloud-final` n'attend donc pas des centaines de Mo de paquets.
pub fn agent_command(c: &CloudInit<'_>) -> String {
    let desktop = match &c.desktop {
        Some(d) if c.agent.is_some() && d.valid() => format!(
            " $d/fv-agent desktop setup {} --user {} --keyboard {}{};",
            d.kind,
            c.username,
            d.keyboard,
            if d.autologin { "" } else { " --no-autologin" }
        ),
        _ => String::new(),
    };
    let regional = match (&c.regional, c.agent.is_some()) {
        (Some(r), true) => {
            let kind = match &c.desktop {
                Some(d) if d.valid() => d.kind,
                _ => "none",
            };
            format!(
                " $d/fv-agent regional setup --locale {} --keyboard {}{} --desktop {kind};",
                r.locale,
                r.keyboard,
                if r.variant.is_empty() {
                    String::new()
                } else {
                    format!(" --variant {}", r.variant)
                }
            )
        }
        _ => String::new(),
    };
    AGENT_INSTALL.replace(
        "$d/fv-agent secure-console;",
        &format!("$d/fv-agent secure-console;{desktop}{regional}"),
    )
}

/// Clés cloud-init de la langue, du fuseau et du clavier (valeurs déjà validées par
/// [`fv_agent_proto::regional`] : jamais de texte libre).
///
/// Avec l'agent, cloud-init ne règle que le **fuseau** : ses modules `locale` et `keyboard`
/// échouent sur Debian 13 (locale non générée, `console-setup` absent), et une erreur de
/// cloud-init ferait conserver le média `cidata` pour toujours. L'agent fait le reste
/// (`fv-agent regional setup`). Sans agent, personne d'autre ne le ferait : tout est demandé à
/// cloud-init.
fn regional_keys(r: &fv_agent_proto::regional::Regional, with_agent: bool) -> String {
    let mut s = format!("timezone: {}\n", r.timezone);
    if !with_agent {
        s.push_str(&format!(
            "locale: {}\nkeyboard:\n  layout: {}\n",
            r.locale, r.keyboard
        ));
        if !r.variant.is_empty() {
            s.push_str(&format!("  variant: {}\n", r.variant));
        }
    }
    s
}

pub fn user_data(c: &CloudInit<'_>) -> String {
    let groups = c.groups.join(", ");
    let passwd = if c.password_hash.is_empty() {
        String::new()
    } else {
        format!("    passwd: {}\n", yaml_quote(c.password_hash))
    };
    let regional = c
        .regional
        .map(|r| regional_keys(r, c.agent.is_some()))
        .unwrap_or_default();
    format!(
        "#cloud-config\n\
         hostname: {host}\n\
         manage_etc_hosts: true\n\
         ssh_pwauth: true\n\
         {regional}\
         users:\n\
         \x20 - name: {user}\n\
         \x20   gecos: {user}\n\
         \x20   groups: [{groups}]\n\
         \x20   shell: /bin/bash\n\
         \x20   sudo: ALL=(ALL) NOPASSWD:ALL\n\
         \x20   lock_passwd: false\n\
         {passwd}\
         runcmd:\n\
         \x20 - [sh, -c, {reset}]\n{agent}",
        reset = yaml_quote(MACHINE_ID_RESET),
        agent = if c.agent.is_some() {
            format!("  - [sh, -c, {}]\n", yaml_quote(&agent_command(c)))
        } else {
            String::new()
        },
        // Entre guillemets : une VM peut s'appeler « 123 » ou « on ».
        host = yaml_quote(c.hostname),
        user = c.username,
        groups = groups,
    )
}

pub fn meta_data(c: &CloudInit<'_>) -> String {
    format!(
        "instance-id: {}\nlocal-hostname: {}\n",
        c.instance_id,
        yaml_quote(c.hostname)
    )
}

/// DHCP sur toute carte Ethernet (`en*` : noms prévisibles de systemd ; `eth*` : Kali garde les
/// anciens noms), sans lier la configuration à une adresse MAC (un clone reçoit une nouvelle MAC
/// et doit garder son réseau).
pub fn network_config() -> &'static str {
    "version: 2\nethernets:\n  nics:\n    match:\n      name: \"e*\"\n    dhcp4: true\n    dhcp-identifier: mac\n"
}

/// Image ISO `cidata` complète.
pub fn build_iso(c: &CloudInit<'_>) -> Result<Vec<u8>, ImageError> {
    validate_username(c.username)?;
    let hash_ok = c.password_hash.is_empty()
        || (c.password_hash.starts_with("$6$") && !c.password_hash.contains(['\n', '\'']));
    if !hash_ok {
        return Err(ImageError::Invalid(
            "hachage de mot de passe invalide".into(),
        ));
    }
    let (u, m) = (user_data(c), meta_data(c));
    let mut files = vec![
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
    ];
    if let Some(agent) = c.agent {
        files.push(IsoFile {
            name: AGENT_FILE,
            data: agent,
        });
    }
    iso9660::build("cidata", &files)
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

/// Remplace la valeur de la ligne `clé: …` (début de ligne) ; `None` si la clé est absente.
fn replace_line_value(text: &str, key: &str, value: &str) -> Option<String> {
    let prefix = format!("{key}: ");
    let mut found = false;
    let mut out = String::with_capacity(text.len() + value.len());
    for line in text.split_inclusive('\n') {
        if !found && line.starts_with(&prefix) {
            found = true;
            out.push_str(&prefix);
            out.push_str(value);
            out.push('\n');
        } else {
            out.push_str(line);
        }
    }
    found.then_some(out)
}

/// Média `cidata` d'un **clone** à partir de celui de l'original (encore présent) : nouvel
/// `instance-id` et nom d'hôte du clone (`hostname` de `user-data`, `local-hostname` de
/// `meta-data`) ; tout le reste (compte, hachage du mot de passe, agent, bureau, réseau) est
/// recopié tel quel. Sans cela cloud-init, qui rejoue les étapes « par instance » et rétablit le nom
/// d'hôte à chaque démarrage tant que le média est là (`update_hostname`), redonnerait au clone le
/// nom de l'original. `hostname` doit déjà être assaini ([`sanitize_hostname`]). Erreur si le média
/// n'a pas la forme produite par [`build_iso`] : l'appelant garde alors le remplacement de
/// l'identifiant seul.
pub fn rebrand_for_clone(iso: &[u8], hostname: &str) -> Result<Vec<u8>, ImageError> {
    if hostname.is_empty()
        || hostname.len() > 63
        || !hostname
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(ImageError::Invalid(format!(
            "nom d'hôte invalide : « {hostname} »"
        )));
    }
    let hostname = &yaml_quote(hostname);
    let (label, files) = crate::iso9660::read_flat(iso)?;
    let get = |n: &str| {
        files
            .iter()
            .find(|(name, _)| name == n)
            .map(|(_, d)| d.clone())
    };
    let missing = |n: &str| ImageError::Invalid(format!("média cidata inattendu : {n} absent"));
    let user = String::from_utf8(get("user-data").ok_or_else(|| missing("user-data"))?)
        .map_err(|_| ImageError::Invalid("user-data n'est pas de l'UTF-8".into()))?;
    let meta = String::from_utf8(get("meta-data").ok_or_else(|| missing("meta-data"))?)
        .map_err(|_| ImageError::Invalid("meta-data n'est pas de l'UTF-8".into()))?;
    let unexpected = |n: &str| ImageError::Invalid(format!("média cidata inattendu : {n}"));
    let user = replace_line_value(&user, "hostname", hostname)
        .ok_or_else(|| unexpected("pas de ligne hostname"))?;
    let meta = replace_line_value(&meta, "instance-id", &new_instance_id())
        .ok_or_else(|| unexpected("pas d'instance-id"))?;
    let meta = replace_line_value(&meta, "local-hostname", hostname)
        .ok_or_else(|| unexpected("pas de local-hostname"))?;
    let rest: Vec<(String, Vec<u8>)> = files
        .into_iter()
        .map(|(n, d)| match n.as_str() {
            "user-data" => (n, user.clone().into_bytes()),
            "meta-data" => (n, meta.clone().into_bytes()),
            _ => (n, d),
        })
        .collect();
    let list: Vec<IsoFile<'_>> = rest
        .iter()
        .map(|(n, d)| IsoFile {
            name: n.as_str(),
            data: d.as_slice(),
        })
        .collect();
    iso9660::build(&label, &list)
}

const IID_PREFIX: &[u8] = b"instance-id: iid-";

/// Donne un nouvel `instance-id` à un média `cidata` produit par [`build_iso`], en remplaçant sur
/// place les 16 hexadécimaux (même longueur : la disposition de l'ISO ne change pas). Renvoie le
/// nombre de remplacements (0 : média inconnu, laissé tel quel). Sert aux clones : cloud-init
/// rejoue alors les étapes « par instance » (clés SSH de l'hôte, nouvelle identité machine).
pub fn renew_instance_id(iso: &mut [u8]) -> usize {
    let fresh = new_instance_id();
    let hex = &fresh.as_bytes()[4..];
    let mut n = 0;
    let mut i = 0;
    while i + IID_PREFIX.len() + 16 <= iso.len() {
        if &iso[i..i + IID_PREFIX.len()] == IID_PREFIX {
            let at = i + IID_PREFIX.len();
            if iso[at..at + 16].iter().all(|b| b.is_ascii_hexdigit()) {
                iso[at..at + 16].copy_from_slice(hex);
                n += 1;
            }
            i = at + 16;
        } else {
            i += 1;
        }
    }
    n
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
            agent: None,
            desktop: None,
            regional: None,
        }
    }

    #[test]
    fn langue_fuseau_clavier_dans_le_user_data() {
        use fv_agent_proto::regional::Regional;
        let hash = crypt::hash_password("x");
        let r = Regional::new("fr_FR", "Europe/Paris", "fr", "").unwrap();
        let binaire = [0x7f, b'E', b'L', b'F'];
        let mut c = sample(&hash);
        assert!(!user_data(&c).contains("timezone:"));
        c.regional = Some(&r);
        let ud = user_data(&c);
        assert!(ud.contains(
            "timezone: Europe/Paris
locale: fr_FR.UTF-8
keyboard:
  layout: fr
"
        ));
        assert!(
            !ud.contains("regional setup"),
            "sans agent, pas de paquets de langue"
        );
        c.agent = Some(&binaire);
        let ud = user_data(&c);
        assert!(ud.contains("timezone: Europe/Paris") && !ud.contains("keyboard:"));
        assert!(ud.contains(
            "$d/fv-agent regional setup --locale fr_FR.UTF-8 --keyboard fr --desktop none;"
        ));
        c.desktop = Some(DesktopSeed {
            kind: "gnome",
            keyboard: "fr",
            autologin: true,
        });
        assert!(user_data(&c).contains("--desktop gnome;"));
        let v = Regional::new("fr_CH", "Europe/Zurich", "ch", "fr").unwrap();
        c.regional = Some(&v);
        assert!(user_data(&c).contains("--keyboard ch --variant fr --desktop"));
    }

    #[test]
    fn media_d_un_clone_nouveau_nom_et_nouvel_instance_id() {
        let hash = crypt::hash_password("secret-de-test");
        let agent = [0x7f, b'E', b'L', b'F', 1, 2, 3, 4];
        let mut c = sample(&hash);
        c.agent = Some(&agent);
        let orig = build_iso(&c).unwrap();
        let clone = rebrand_for_clone(&orig, "t16h-copie").unwrap();
        let (label, files) = crate::iso9660::read_flat(&clone).unwrap();
        assert_eq!(label, "cidata");
        let text = |n: &str| {
            String::from_utf8(files.iter().find(|f| f.0 == n).unwrap().1.clone()).unwrap()
        };
        let (u, m) = (text("user-data"), text("meta-data"));
        assert!(u.contains("\nhostname: 't16h-copie'\n") && !u.contains("ubuntu-test"));
        assert!(m.contains("local-hostname: 't16h-copie'\n"));
        assert!(!m.contains("iid-1\n") && m.starts_with("instance-id: iid-"));
        // Compte, hachage et agent inchangés ; le reste du user-data identique.
        assert!(u.contains(&format!("passwd: '{hash}'")) && u.contains("name: louis"));
        let (_, avant) = crate::iso9660::read_flat(&orig).unwrap();
        let fichier =
            |v: &[(String, Vec<u8>)], n: &str| v.iter().find(|f| f.0 == n).unwrap().1.clone();
        assert_eq!(fichier(&files, AGENT_FILE), fichier(&avant, AGENT_FILE));
        assert_eq!(
            fichier(&files, "network-config"),
            fichier(&avant, "network-config")
        );
        assert_eq!(
            u.replace("t16h-copie", "ubuntu-test").as_bytes(),
            fichier(&avant, "user-data")
        );
        // Deux clones : deux identifiants ; l'original n'est pas touché.
        assert_ne!(clone, rebrand_for_clone(&orig, "t16h-copie").unwrap());
        // Refus : nom d'hôte douteux, média étranger.
        for mauvais in ["", "A", "a b", "a;b"] {
            assert!(rebrand_for_clone(&orig, mauvais).is_err(), "{mauvais:?}");
        }
        let autre = iso9660::build(
            "cidata",
            &[IsoFile {
                name: "user-data",
                data: b"#cloud-config\nusers: []\n",
            }],
        )
        .unwrap();
        assert!(rebrand_for_clone(&autre, "x").is_err());
        assert!(rebrand_for_clone(b"nope", "x").is_err());
    }

    #[test]
    fn media_sans_mot_de_passe_pour_un_clone() {
        let mut c = sample("");
        c.hostname = "clone-1";
        let ud = user_data(&c);
        assert!(!ud.contains("\n    passwd:") && !ud.contains("$6$"), "{ud}");
        assert!(ud.contains("lock_passwd: false") && ud.contains("hostname: 'clone-1'"));
        let iso = build_iso(&c).unwrap();
        assert!(!iso.windows(3).any(|w| w == b"$6$"));
        assert!(build_iso(&sample("pas-un-hash")).is_err());
    }

    #[test]
    fn le_bureau_est_installe_par_l_agent_apres_son_installation() {
        let hash = crypt::hash_password("x");
        let binaire = [0x7f, b'E', b'L', b'F'];
        let mut c = sample(&hash);
        c.agent = Some(&binaire);
        assert!(!user_data(&c).contains("desktop setup"));
        c.desktop = Some(DesktopSeed {
            kind: "gnome",
            keyboard: "fr",
            autologin: true,
        });
        let ud = user_data(&c);
        assert!(ud.contains("$d/fv-agent desktop setup gnome --user louis --keyboard fr;"));
        // Après `install` et `secure-console`, avant le démontage du média.
        let (i, d, u) = (
            ud.find("fv-agent install").unwrap(),
            ud.find("desktop setup").unwrap(),
            ud.find("umount").unwrap(),
        );
        assert!(i < d && d < u);
        // Une seule ligne YAML entre apostrophes, sans apostrophe interne.
        let line = ud.lines().rfind(|l| l.contains("[sh, -c,")).unwrap();
        assert_eq!(line.matches('\'').count(), 2, "{line}");
        // Sans ouverture de session automatique.
        c.desktop = Some(DesktopSeed {
            kind: "xfce",
            keyboard: "fr",
            autologin: false,
        });
        assert!(user_data(&c).contains("--keyboard fr --no-autologin;"));
        // Valeurs douteuses ou pas d'agent : rien n'est écrit.
        c.desktop = Some(DesktopSeed {
            kind: "gnome",
            keyboard: "fr; rm -rf /",
            autologin: true,
        });
        assert!(!user_data(&c).contains("desktop setup"));
        c.desktop = Some(DesktopSeed {
            kind: "kde",
            keyboard: "fr",
            autologin: true,
        });
        assert!(!user_data(&c).contains("desktop setup"));
        c.agent = None;
        c.desktop = Some(DesktopSeed {
            kind: "gnome",
            keyboard: "fr",
            autologin: true,
        });
        assert!(!user_data(&c).contains("desktop setup"));
    }

    #[test]
    fn l_installation_de_l_agent_n_existe_qu_avec_l_agent() {
        let hash = crypt::hash_password("x");
        let sans = user_data(&sample(&hash));
        assert!(!sans.contains("fv-agent"));
        let binaire = [0x7f, b'E', b'L', b'F'];
        let mut c = sample(&hash);
        c.agent = Some(&binaire);
        let avec = user_data(&c);
        assert!(avec.contains("fv-agent install"));
        assert!(avec.contains("secure-console"));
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
            text.contains("instance-id: iid-1") && text.contains("local-hostname: 'ubuntu-test'")
        );
        assert!(text.contains("name: \"e*\"") && !text.contains("macaddress"));
    }

    #[test]
    fn nouvel_instance_id_sur_place_pour_un_clone() {
        let hash = crypt::hash_password("pw");
        let mut c = sample(&hash);
        let id = new_instance_id();
        c.instance_id = &id;
        let orig = build_iso(&c).unwrap();
        let mut clone = orig.clone();
        let n = renew_instance_id(&mut clone);
        assert!(n >= 1, "au moins une copie du meta-data");
        assert_eq!(clone.len(), orig.len());
        assert_ne!(clone, orig);
        let text = String::from_utf8_lossy(&clone);
        assert!(!text.contains(&id), "l'ancien identifiant a disparu");
        // Le reste (compte, hachage, réseau) est intact.
        assert!(text.contains(&format!("passwd: '{hash}'")) && text.contains("name: \"e*\""));
        // Média inconnu : rien n'est touché.
        let mut other = b"rien d'utile ici".to_vec();
        assert_eq!(renew_instance_id(&mut other), 0);
        assert_eq!(other, b"rien d'utile ici");
    }

    #[test]
    fn user_data_regenere_l_identite_machine_des_clones() {
        let ud = user_data(&sample("$6$s$h"));
        assert!(ud.contains("runcmd:") && ud.contains("systemd-machine-id-setup"));
        assert!(ud.contains("/var/lib/ferrovisor-seen"));
        // YAML : la commande est entre apostrophes, sans apostrophe interne.
        let line = ud.lines().find(|l| l.contains("[sh, -c,")).unwrap();
        assert_eq!(line.matches('\'').count(), 2, "{line}");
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
