//! Définition des réseaux virtuels (`FV_HOME/networks.json`) et adressage dérivé.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::pkt::{mac_to_string, parse_mac, Mac};

/// Nom du réseau par défaut (Partagé, NAT), non supprimable.
pub const DEFAULT_NETWORK: &str = "partage";
/// Suffixe DNS local.
pub const DOMAIN: &str = "ferrovisor";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetKind {
    /// Internet par le Mac (NAT), DHCP, DNS.
    Shared,
    /// VM entre elles, sans Internet ; DHCP et DNS.
    Internal,
    /// VM entre elles seulement ; DHCP optionnel.
    Isolated,
    /// Pont sur une interface physique du Mac (Wi-Fi, Ethernet, Ethernet USB) : les VM sont sur le
    /// réseau réel et en reçoivent leur adresse. Ni DHCP ni NAT côté Ferrovisor. Assistant privilégié.
    Bridge,
    /// Interface réelle côté Mac (vmnet, mode hôte) : le Mac joint les VM directement ; DHCP de
    /// vmnet, pas d'Internet. Assistant privilégié.
    HostOnly,
}

impl NetKind {
    pub fn label(self) -> &'static str {
        match self {
            NetKind::Shared => "partagé (NAT)",
            NetKind::Internal => "interne",
            NetKind::Isolated => "isolé",
            NetKind::Bridge => "pont",
            NetKind::HostOnly => "hôte seul",
        }
    }
    /// Réseau relié à une interface réelle du Mac par l'assistant privilégié : pas de passerelle
    /// ni de DHCP ni de DNS côté Ferrovisor.
    pub fn is_passive(self) -> bool {
        matches!(self, NetKind::Bridge | NetKind::HostOnly)
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "shared" | "partage" | "partagé" | "nat" => Some(NetKind::Shared),
            "internal" | "interne" => Some(NetKind::Internal),
            "isolated" | "isole" | "isolé" => Some(NetKind::Isolated),
            "bridge" | "pont" => Some(NetKind::Bridge),
            "host-only" | "hostonly" | "host_only" | "hote-seul" | "hôte-seul" | "hote_seul" => {
                Some(NetKind::HostOnly)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkDef {
    pub name: String,
    pub kind: NetKind,
    /// Sous-réseau `a.b.c.0/24` (seul /24 pris en charge). Pont : vide (le réseau réel décide).
    /// Hôte seul : vide = choisi par vmnet.
    pub subnet: String,
    pub dhcp: bool,
    /// Réservations DHCP : MAC (`aa:bb:..`) -> adresse.
    #[serde(default)]
    pub reservations: BTreeMap<String, Ipv4Addr>,
    /// Redirections de ports du Mac vers des VM du réseau (étape 15b).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwards: Vec<PortForward>,
    /// Pont : interface physique du Mac (`en7`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Pont : si vmnet échoue, essayer BPF (Ethernet filaire seulement ; voir `docs/phase-15e.md`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bpf_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FwdProto {
    Tcp,
    Udp,
}

impl FwdProto {
    pub fn label(self) -> &'static str {
        match self {
            FwdProto::Tcp => "tcp",
            FwdProto::Udp => "udp",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "tcp" => Some(FwdProto::Tcp),
            "udp" => Some(FwdProto::Udp),
            _ => None,
        }
    }
}

fn loopback() -> Ipv4Addr {
    Ipv4Addr::LOCALHOST
}

/// Redirection : `listen:port` du Mac vers `target:target_port` dans le réseau. Persistée dans la
/// définition du **réseau** (et non dans la VM) : le démon, qui n'a pas accès aux VM, la lit
/// directement ; l'unicité des ports du Mac se vérifie en un seul endroit ; elle suit le nom de
/// la VM ou une adresse, même si la VM change de carte.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PortForward {
    pub proto: FwdProto,
    /// 127.0.0.1 (défaut) ou 0.0.0.0 (exposé au réseau local du Mac, explicite).
    #[serde(default = "loopback")]
    pub listen: Ipv4Addr,
    /// Port sur le Mac.
    pub port: u16,
    /// Nom de VM (résolu par le bail, le DNS local du réseau) ou adresse IPv4.
    pub target: String,
    /// Port dans la VM.
    pub target_port: u16,
    /// Propriétaire quand la redirection est créée par Ferrovisor pour un tunnel (`tunnel:<id>`,
    /// étape 15f) : elle disparaît avec le tunnel et n'est pas retirée à la main.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl PortForward {
    pub fn new(proto: FwdProto, port: u16, target: &str, target_port: u16) -> Self {
        Self {
            proto,
            listen: Ipv4Addr::LOCALHOST,
            port,
            target: target.into(),
            target_port,
            label: None,
        }
    }

    /// Adresse IP si la cible en est une.
    pub fn target_ip(&self) -> Option<Ipv4Addr> {
        self.target.parse().ok()
    }

    /// Deux redirections se disputent-elles le même port du Mac ?
    pub fn conflicts_with(&self, o: &PortForward) -> bool {
        self.proto == o.proto
            && self.port == o.port
            && (self.listen == o.listen
                || self.listen.is_unspecified()
                || o.listen.is_unspecified())
    }

    /// Texte `127.0.0.1:8080 -> win:80 (tcp)`.
    pub fn describe(&self) -> String {
        format!(
            "{}:{} -> {}:{} ({})",
            self.listen,
            self.port,
            self.target,
            self.target_port,
            self.proto.label()
        )
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.port == 0 || self.target_port == 0 {
            return Err("les ports vont de 1 à 65535".into());
        }
        if self.listen != Ipv4Addr::LOCALHOST && !self.listen.is_unspecified() {
            return Err(format!(
                "adresse d'écoute {} refusée : 127.0.0.1 ou 0.0.0.0 seulement",
                self.listen
            ));
        }
        if self.target.trim().is_empty() || self.target.len() > 64 {
            return Err("cible : nom de VM ou adresse IPv4 attendu".into());
        }
        Ok(())
    }
}

/// Adressage dérivé d'un `/24` : passerelle .2, DNS .3, Samba .4, pool .100-.199.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Addressing {
    pub base: [u8; 3],
}

impl Addressing {
    pub fn ip(&self, last: u8) -> Ipv4Addr {
        Ipv4Addr::new(self.base[0], self.base[1], self.base[2], last)
    }
    pub fn gateway(&self) -> Ipv4Addr {
        self.ip(2)
    }
    pub fn dns(&self) -> Ipv4Addr {
        self.ip(3)
    }
    pub fn smb(&self) -> Ipv4Addr {
        self.ip(4)
    }
    pub fn broadcast(&self) -> Ipv4Addr {
        self.ip(255)
    }
    pub fn pool(&self) -> (u8, u8) {
        (100, 199)
    }
    pub fn gateway_mac(&self) -> Mac {
        [0x52, 0x55, self.base[0], self.base[1], self.base[2], 2]
    }
    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        ip.octets()[..3] == self.base
    }
}

impl NetworkDef {
    pub fn new(name: &str, kind: NetKind, subnet: &str, dhcp: bool) -> Self {
        Self {
            name: name.into(),
            kind,
            subnet: subnet.into(),
            dhcp,
            reservations: BTreeMap::new(),
            forwards: Vec::new(),
            interface: None,
            bpf_fallback: false,
        }
    }

    /// Pont sur une interface physique du Mac.
    pub fn bridge(name: &str, interface: &str) -> Self {
        let mut d = Self::new(name, NetKind::Bridge, "", false);
        d.interface = Some(interface.to_string());
        d
    }

    /// Hôte seul ; `subnet` vide : vmnet choisit.
    pub fn host_only(name: &str, subnet: &str) -> Self {
        Self::new(name, NetKind::HostOnly, subnet, true)
    }

    pub fn addressing(&self) -> Result<Addressing, String> {
        let s = self
            .subnet
            .strip_suffix("/24")
            .ok_or("sous-réseau : seul a.b.c.0/24 est pris en charge")?;
        let ip: Ipv4Addr = s
            .parse()
            .map_err(|_| format!("sous-réseau invalide : {}", self.subnet))?;
        let o = ip.octets();
        if o[3] != 0 || o[0] == 0 || o[0] >= 224 || o[0] == 127 {
            return Err(format!("sous-réseau invalide : {}", self.subnet));
        }
        Ok(Addressing {
            base: [o[0], o[1], o[2]],
        })
    }

    fn validate_passive(&self) -> Result<(), String> {
        validate_net_name(&self.name)?;
        if !self.reservations.is_empty() {
            return Err(
                "les réservations DHCP ne servent que sur les réseaux Partagé, Interne et Isolé \
                 (ici, c'est le réseau réel ou vmnet qui attribue les adresses)"
                    .into(),
            );
        }
        if !self.forwards.is_empty() {
            return Err(
                "les redirections de ports ne servent que sur les réseaux Partagé et Interne"
                    .into(),
            );
        }
        match self.kind {
            NetKind::Bridge => {
                let i = self.interface.as_deref().unwrap_or("");
                if !fv_net_proto::policy::valid_interface_name(i) {
                    return Err(format!(
                        "pont : interface physique attendue (en0, en7…), reçu « {i} »"
                    ));
                }
                if !self.subnet.is_empty() {
                    return Err("pont : pas de sous-réseau (c'est le réseau réel)".into());
                }
                if self.dhcp {
                    return Err("pont : le DHCP est celui du réseau réel".into());
                }
            }
            _ => {
                if self.interface.is_some() || self.bpf_fallback {
                    return Err("hôte seul : pas d'interface physique".into());
                }
                if !self.subnet.is_empty()
                    && fv_net_proto::policy::parse_subnet24(&self.subnet).is_none()
                {
                    return Err(format!(
                        "sous-réseau invalide : {} (attendu a.b.c.0/24)",
                        self.subnet
                    ));
                }
            }
        }
        if self.kind == NetKind::HostOnly && !self.subnet.is_empty() {
            self.addressing()?;
        }
        if self.kind == NetKind::Bridge && self.bpf_fallback && self.interface.is_none() {
            return Err("repli BPF : interface requise".into());
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.kind.is_passive() {
            return self.validate_passive();
        }
        if self.interface.is_some() || self.bpf_fallback {
            return Err("l'interface physique ne sert qu'aux réseaux en pont".into());
        }
        validate_net_name(&self.name)?;
        let a = self.addressing()?;
        for (m, ip) in &self.reservations {
            parse_mac(m).ok_or_else(|| format!("MAC invalide : {m}"))?;
            if !a.contains(*ip) || !(5..=254).contains(&ip.octets()[3]) {
                return Err(format!(
                    "réservation {ip} hors du sous-réseau {} (ou réservée)",
                    self.subnet
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for ip in self.reservations.values() {
            if !seen.insert(*ip) {
                return Err(format!("adresse {ip} réservée deux fois"));
            }
        }
        if !self.forwards.is_empty() && !matches!(self.kind, NetKind::Shared | NetKind::Internal) {
            return Err(
                "les redirections de ports ne servent que sur les réseaux Partagé et Interne"
                    .into(),
            );
        }
        for (i, f) in self.forwards.iter().enumerate() {
            f.validate()?;
            if let Some(ip) = f.target_ip() {
                if !a.contains(ip) {
                    return Err(format!("cible {ip} hors du sous-réseau {}", self.subnet));
                }
            }
            if self.forwards[..i].iter().any(|o| o.conflicts_with(f)) {
                return Err(format!("redirection en double : {}", f.describe()));
            }
        }
        Ok(())
    }

    /// Passerelle avec NAT.
    pub fn has_nat(&self) -> bool {
        self.kind == NetKind::Shared
    }
}

pub fn validate_net_name(n: &str) -> Result<(), String> {
    let ok = !n.is_empty()
        && n.len() <= 32
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "nom de réseau invalide : « {n} » (lettres, chiffres, - et _)"
        ))
    }
}

/// Étiquette DNS à partir d'un nom de VM ou d'un nom d'hôte DHCP.
pub fn dns_label(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    s = s.trim_matches('-').to_string();
    s.truncate(63);
    s
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStore {
    pub networks: Vec<NetworkDef>,
}

impl Default for NetworkStore {
    fn default() -> Self {
        Self {
            networks: vec![NetworkDef::new(
                DEFAULT_NETWORK,
                NetKind::Shared,
                "10.0.2.0/24",
                true,
            )],
        }
    }
}

impl NetworkStore {
    pub fn path(home: &Path) -> PathBuf {
        home.join("networks.json")
    }

    /// Lit `networks.json` (défaut si absent) ; « partage » est toujours présent.
    pub fn load(home: &Path) -> Result<Self, String> {
        let mut s = match std::fs::read_to_string(Self::path(home)) {
            Ok(t) => {
                serde_json::from_str::<Self>(&t).map_err(|e| format!("networks.json : {e}"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("networks.json : {e}")),
        };
        if !s.networks.iter().any(|n| n.name == DEFAULT_NETWORK) {
            s.networks.insert(
                0,
                NetworkDef::new(DEFAULT_NETWORK, NetKind::Shared, "10.0.2.0/24", true),
            );
        }
        Ok(s)
    }

    /// Écriture atomique.
    pub fn save(&self, home: &Path) -> Result<(), String> {
        std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
        let tmp = home.join("networks.json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, Self::path(home)).map_err(|e| e.to_string())
    }

    pub fn get(&self, name: &str) -> Option<&NetworkDef> {
        self.networks.iter().find(|n| n.name == name)
    }

    pub fn create(&mut self, def: NetworkDef) -> Result<(), String> {
        def.validate()?;
        if self.get(&def.name).is_some() {
            return Err(format!("le réseau « {} » existe déjà", def.name));
        }
        if let Some(o) = self
            .networks
            .iter()
            .find(|n| !def.subnet.is_empty() && n.subnet == def.subnet)
        {
            return Err(format!(
                "le sous-réseau {} est déjà utilisé par « {} »",
                def.subnet, o.name
            ));
        }
        if let Some(i) = def.interface.as_deref() {
            if let Some(o) = self
                .networks
                .iter()
                .find(|n| n.interface.as_deref() == Some(i))
            {
                return Err(format!(
                    "l'interface {i} est déjà utilisée par le pont « {} »",
                    o.name
                ));
            }
        }
        self.networks.push(def);
        Ok(())
    }

    pub fn delete(&mut self, name: &str) -> Result<(), String> {
        if name == DEFAULT_NETWORK {
            return Err("le réseau « partage » ne peut pas être supprimé".into());
        }
        let n = self.networks.len();
        self.networks.retain(|d| d.name != name);
        if self.networks.len() == n {
            return Err(format!("réseau « {name} » inconnu"));
        }
        Ok(())
    }

    pub fn reserve(&mut self, name: &str, mac: &Mac, ip: Ipv4Addr) -> Result<(), String> {
        let idx = self
            .networks
            .iter()
            .position(|d| d.name == name)
            .ok_or_else(|| format!("réseau « {name} » inconnu"))?;
        let mut d = self.networks[idx].clone();
        let key = mac_to_string(mac);
        d.reservations.retain(|m, i| *m != key && *i != ip);
        d.reservations.insert(key, ip);
        d.validate()?;
        self.networks[idx] = d;
        Ok(())
    }

    /// Ajoute une redirection ; refuse un port du Mac déjà redirigé (par n'importe quel réseau).
    pub fn add_forward(&mut self, name: &str, f: PortForward) -> Result<(), String> {
        f.validate()?;
        for d in &self.networks {
            if let Some(o) = d.forwards.iter().find(|o| o.conflicts_with(&f)) {
                return Err(format!(
                    "le port {} ({}) du Mac est déjà redirigé : {} (réseau « {} »)",
                    f.port,
                    f.proto.label(),
                    o.describe(),
                    d.name
                ));
            }
        }
        let idx = self
            .networks
            .iter()
            .position(|d| d.name == name)
            .ok_or_else(|| format!("réseau « {name} » inconnu"))?;
        let mut d = self.networks[idx].clone();
        d.forwards.push(f);
        d.validate()?;
        self.networks[idx] = d;
        Ok(())
    }

    /// Retire la redirection du port `port` du Mac (`proto`) ; renvoie celle qui a été retirée.
    pub fn remove_forward(&mut self, proto: FwdProto, port: u16) -> Result<PortForward, String> {
        for d in &mut self.networks {
            if let Some(i) = d
                .forwards
                .iter()
                .position(|f| f.proto == proto && f.port == port)
            {
                return Ok(d.forwards.remove(i));
            }
        }
        Err(format!(
            "aucune redirection du port {port} ({})",
            proto.label()
        ))
    }

    pub fn unreserve(&mut self, name: &str, mac: &Mac) -> Result<(), String> {
        let d = self
            .networks
            .iter_mut()
            .find(|d| d.name == name)
            .ok_or_else(|| format!("réseau « {name} » inconnu"))?;
        d.reservations.remove(&mac_to_string(mac));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaut_et_persistance() {
        let d = tempfile::tempdir().unwrap();
        let mut s = NetworkStore::load(d.path()).unwrap();
        assert_eq!(s.networks.len(), 1);
        s.create(NetworkDef::new(
            "lab",
            NetKind::Internal,
            "10.0.5.0/24",
            true,
        ))
        .unwrap();
        s.save(d.path()).unwrap();
        let s2 = NetworkStore::load(d.path()).unwrap();
        assert_eq!(s, s2);
    }

    #[test]
    fn refus() {
        let mut s = NetworkStore::default();
        assert!(s
            .create(NetworkDef::new(
                "partage",
                NetKind::Isolated,
                "10.0.9.0/24",
                false
            ))
            .is_err());
        assert!(
            s.create(NetworkDef::new(
                "x",
                NetKind::Isolated,
                "10.0.2.0/24",
                false
            ))
            .is_err(),
            "sous-réseau pris"
        );
        assert!(s
            .create(NetworkDef::new(
                "x y",
                NetKind::Isolated,
                "10.0.9.0/24",
                false
            ))
            .is_err());
        assert!(s
            .create(NetworkDef::new(
                "x",
                NetKind::Isolated,
                "10.0.9.0/16",
                false
            ))
            .is_err());
        assert!(s.delete("partage").is_err());
        assert!(s.delete("zzz").is_err());
    }

    #[test]
    fn ponts_et_hote_seul() {
        let mut s = NetworkStore::default();
        s.create(NetworkDef::bridge("usb", "en7")).unwrap();
        // même interface deux fois : refusé
        assert!(s
            .create(NetworkDef::bridge("autre", "en7"))
            .unwrap_err()
            .contains("déjà utilisée"));
        // interfaces qui ne sont pas physiques : refusées
        for bad in ["lo0", "utun3", "bridge100", "en", "en1234", "en7; id", ""] {
            assert!(NetworkDef::bridge("x", bad).validate().is_err(), "{bad:?}");
        }
        // hôte seul : sous-réseau facultatif, /24 seulement ; deux fois « vide » est permis
        s.create(NetworkDef::host_only("h1", "")).unwrap();
        s.create(NetworkDef::host_only("h2", "")).unwrap();
        s.create(NetworkDef::host_only("h3", "10.77.0.0/24"))
            .unwrap();
        assert!(s
            .create(NetworkDef::host_only("h4", "10.77.0.0/24"))
            .is_err());
        assert!(NetworkDef::host_only("h5", "10.77.0.0/16")
            .validate()
            .is_err());
        assert!(NetworkDef::host_only("h5", "pas-un-reseau")
            .validate()
            .is_err());
        // un pont n'a ni sous-réseau, ni DHCP, ni réservation, ni redirection
        let mut b = NetworkDef::bridge("b", "en0");
        b.subnet = "10.0.0.0/24".into();
        assert!(b.validate().is_err());
        let mut b = NetworkDef::bridge("b", "en0");
        b.dhcp = true;
        assert!(b.validate().is_err());
        assert!(s
            .reserve("usb", &[0x52, 0x54, 0, 0, 0, 1], Ipv4Addr::new(10, 0, 0, 9))
            .is_err());
        let f = PortForward::new(FwdProto::Tcp, 8080, "10.0.0.9", 80);
        assert!(s.add_forward("usb", f).is_err());
        // interface physique sur un réseau qui n'est pas un pont : refusé
        let mut d = NetworkDef::new("x", NetKind::Internal, "10.0.9.0/24", true);
        d.interface = Some("en7".into());
        assert!(d.validate().is_err());
        // persistance
        s.save(&std::env::temp_dir().join(format!("fvdef{}", std::process::id())))
            .unwrap();
        let t = serde_json::to_string(&s).unwrap();
        let back: NetworkStore = serde_json::from_str(&t).unwrap();
        assert_eq!(s, back);
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("fvdef{}", std::process::id())),
        );
        assert_eq!(NetKind::parse("pont"), Some(NetKind::Bridge));
        assert_eq!(NetKind::parse("host-only"), Some(NetKind::HostOnly));
        assert!(NetKind::Bridge.is_passive() && !NetKind::Shared.is_passive());
    }

    #[test]
    fn anciennes_definitions_sans_champs_de_pont() {
        // un networks.json d'avant l'étape 15e se relit tel quel
        let old = r#"{"networks":[{"name":"partage","kind":"shared","subnet":"10.0.2.0/24","dhcp":true}]}"#;
        let s: NetworkStore = serde_json::from_str(old).unwrap();
        assert_eq!(s.networks[0].interface, None);
        assert!(!s.networks[0].bpf_fallback);
        // et ces champs ne sont pas écrits quand ils ne servent pas
        assert!(!serde_json::to_string(&s).unwrap().contains("interface"));
    }

    #[test]
    fn reservations() {
        let mut s = NetworkStore::default();
        let m = [0x52, 0x54, 0, 1, 2, 3];
        s.reserve("partage", &m, Ipv4Addr::new(10, 0, 2, 50))
            .unwrap();
        assert!(s
            .reserve("partage", &[1; 6], Ipv4Addr::new(10, 0, 3, 50))
            .is_err());
        assert!(s
            .reserve("partage", &[1; 6], Ipv4Addr::new(10, 0, 2, 3))
            .is_err());
        // Nouvelle adresse pour la même MAC : remplace.
        s.reserve("partage", &m, Ipv4Addr::new(10, 0, 2, 51))
            .unwrap();
        assert_eq!(s.get("partage").unwrap().reservations.len(), 1);
        s.unreserve("partage", &m).unwrap();
        assert!(s.get("partage").unwrap().reservations.is_empty());
    }

    #[test]
    fn adressage_et_etiquettes() {
        let d = NetworkDef::new("a", NetKind::Shared, "10.0.2.0/24", true);
        let a = d.addressing().unwrap();
        assert_eq!(
            (a.gateway(), a.dns(), a.smb()),
            (
                Ipv4Addr::new(10, 0, 2, 2),
                Ipv4Addr::new(10, 0, 2, 3),
                Ipv4Addr::new(10, 0, 2, 4)
            )
        );
        assert_eq!(a.gateway_mac(), [0x52, 0x55, 10, 0, 2, 2]);
        assert_eq!(dns_label("Win 11_Test"), "win-11-test");
    }
}
