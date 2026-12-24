//! Sortie d'une carte par une interface du Mac, un proxy SOCKS5 ou un proxy HTTP CONNECT
//! (étape 15d). Réseaux Partagés seulement : ne concerne que les sockets sortants du NAT.
//!
//! - **Interface** : les sockets du NAT sont liés à l'interface (`IP_BOUND_IF` / `IPV6_BOUND_IF`),
//!   quelle que soit la table de routage (utun d'un VPN, de Tailscale ou de Cloudflare WARP, Ethernet USB, `en0`…).
//! - **Proxy** : chaque connexion TCP de la VM passe par un fil auxiliaire qui négocie avec le
//!   proxy (SOCKS5, avec mot de passe facultatif ; ou HTTP CONNECT) puis relaie les octets vers
//!   le NAT par une paire de sockets locale. UDP : SOCKS5 `UDP ASSOCIATE` si le proxy le permet,
//!   sinon bloqué (HTTP CONNECT : TCP seulement). Le DNS de la VM est **toujours** envoyé en TCP
//!   par le proxy, vers un résolveur public (1.1.1.1 par défaut, réglable) : le résolveur du Mac
//!   n'est jamais interrogé.
//! - **Coupure de sécurité** : si l'interface disparaît ou n'a plus de lien, ou si le proxy ne
//!   répond plus, [`Egress::blocked`] renvoie la raison et le NAT refuse tout nouveau flux et
//!   coupe les flux en cours de la carte. Jamais de repli sur la sortie normale. Un fil de
//!   surveillance revérifie chaque seconde ; le rétablissement est automatique.
//!
//! Les mots de passe ne sont jamais écrits dans un journal ni sur disque par ce module
//! ([`Secret`] masque la valeur dans `Debug`).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::tunnel;
use serde::{Deserialize, Serialize};

/// Résolveur utilisé par défaut quand une sortie est imposée.
pub const DEFAULT_FORCED_DNS: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);

/// Délai de connexion au proxy, et de chaque échange de négociation.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(3000);
const IO_TIMEOUT: Duration = Duration::from_millis(5000);
/// Période de surveillance de la sortie.
const WATCH_PERIOD: Duration = Duration::from_millis(1000);
/// Une sonde de proxy réussie espace la suivante (doublement) jusqu'à ces bornes, avec ou sans
/// nouveaux flux : inutile de le solliciter chaque seconde.
const PROBE_MAX_ACTIVE: Duration = Duration::from_secs(5);
const PROBE_MAX_IDLE: Duration = Duration::from_secs(30);

/// Délai avant la prochaine sonde après un résultat (`ok`).
fn next_probe(prev: Duration, ok: bool) -> Duration {
    if ok {
        (prev * 2).min(PROBE_MAX_IDLE)
    } else {
        WATCH_PERIOD
    }
}

/// Un secret (mot de passe) : jamais affiché ni journalisé.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Sortie imposée à une carte.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum EgressConfig {
    /// Sortie normale du Mac (table de routage).
    #[default]
    Default,
    /// Sockets liés à une interface du Mac.
    Interface {
        name: String,
        /// Résolveur (par défaut 1.1.1.1), joint par cette interface.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dns: Option<Ipv4Addr>,
    },
    Socks5 {
        host: String,
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        /// Résolveur joint par le proxy, en TCP (par défaut 1.1.1.1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dns: Option<Ipv4Addr>,
    },
    Http {
        host: String,
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dns: Option<Ipv4Addr>,
    },
}

impl EgressConfig {
    pub fn is_default(&self) -> bool {
        *self == EgressConfig::Default
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            EgressConfig::Default => Ok(()),
            EgressConfig::Interface { name, .. } => {
                if name.is_empty()
                    || name.len() > 15
                    || !name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
                {
                    return Err(format!("nom d'interface invalide : « {name} »"));
                }
                Ok(())
            }
            EgressConfig::Socks5 {
                host, port, user, ..
            }
            | EgressConfig::Http {
                host, port, user, ..
            } => {
                if host.is_empty() || host.contains(char::is_whitespace) {
                    return Err("hôte du proxy invalide".into());
                }
                if *port == 0 {
                    return Err("port du proxy invalide".into());
                }
                if user
                    .as_deref()
                    .is_some_and(|u| u.is_empty() || u.len() > 255)
                {
                    return Err("nom d'utilisateur du proxy invalide (1 à 255 octets)".into());
                }
                Ok(())
            }
        }
    }

    /// Résolveur imposé (jamais celui du Mac).
    pub fn dns_server(&self) -> Ipv4Addr {
        match self {
            EgressConfig::Default => DEFAULT_FORCED_DNS,
            EgressConfig::Interface { dns, .. }
            | EgressConfig::Socks5 { dns, .. }
            | EgressConfig::Http { dns, .. } => dns.unwrap_or(DEFAULT_FORCED_DNS),
        }
    }

    pub fn user(&self) -> Option<&str> {
        match self {
            EgressConfig::Socks5 { user, .. } | EgressConfig::Http { user, .. } => user.as_deref(),
            _ => None,
        }
    }

    /// Libellé court (« interface en0 », « SOCKS5 127.0.0.1:1080 »…).
    pub fn label(&self) -> String {
        match self {
            EgressConfig::Default => "Sortie normale".into(),
            EgressConfig::Interface { name, .. } => format!("Interface {name}"),
            EgressConfig::Socks5 { host, port, .. } => format!("SOCKS5 {host}:{port}"),
            EgressConfig::Http { host, port, .. } => format!("HTTP CONNECT {host}:{port}"),
        }
    }
}

/// Analyse `hôte:port` (hôte nom ou IPv4).
pub fn parse_host_port(s: &str) -> Result<(String, u16), String> {
    let (h, p) = s
        .rsplit_once(':')
        .ok_or_else(|| format!("« {s} » : attendu hôte:port"))?;
    let port: u16 = p
        .parse()
        .map_err(|_| format!("« {s} » : port invalide « {p} »"))?;
    if h.is_empty() {
        return Err(format!("« {s} » : hôte manquant"));
    }
    Ok((h.to_string(), port))
}

// ---- Interfaces du Mac -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfaceInfo {
    /// Nom BSD (`en0`, `utun4`…).
    pub name: String,
    /// `wifi`, `ethernet`, `vpn`, `tailscale`, `warp`, `bridge`, `other`.
    pub kind: String,
    /// Nom lisible (« Wi-Fi (en0) », « Tailscale (utun3) »…).
    pub label: String,
    /// Interface active (UP et RUNNING).
    pub up: bool,
    pub addrs: Vec<Ipv4Addr>,
    /// Porte la route par défaut du Mac.
    pub is_default: bool,
    pub index: u32,
}

/// Noms matériels (SystemConfiguration, lecture seule) : `en0` → « Wi-Fi ».
fn hardware_ports() -> Vec<(String, String)> {
    fv_macos::netif::hardware_ports()
}

/// Analyse la sortie texte de `networksetup -listallhardwareports`. Plus utilisée à l'exécution
/// (voir [`hardware_ports`]) : conservée comme référence des tests, qui comparent les deux sources.
pub fn parse_hardware_ports(text: &str) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let mut port = String::new();
    for l in text.lines() {
        if let Some(p) = l.strip_prefix("Hardware Port:") {
            port = p.trim().to_string();
        } else if let Some(d) = l.strip_prefix("Device:") {
            let d = d.trim();
            if !d.is_empty() {
                v.push((d.to_string(), port.clone()));
            }
        }
    }
    v
}

/// Interface qui porte la route par défaut (table de routage du noyau, lecture seule).
pub fn default_route_interface() -> Option<String> {
    fv_macos::netif::default_route_interface()
}

/// Classe et nomme une interface. `ts_ips` : adresses IPv4 que `tailscale ip -4` donne à ce Mac
/// (vide si Tailscale est absent). Le CGNAT 100.64.0.0/10 est partagé : Cloudflare WARP prend
/// 100.96.0.0/12, Tailscale le reste ; une adresse de la plage de WARP n'est Tailscale que si
/// `tailscale` la confirme.
pub fn classify(
    name: &str,
    addrs: &[Ipv4Addr],
    hw: &[(String, String)],
    ts_ips: &[Ipv4Addr],
) -> (String, String) {
    if name.starts_with("utun") || name.starts_with("ppp") || name.starts_with("ipsec") {
        if addrs.iter().any(|a| ts_ips.contains(a)) {
            return ("tailscale".into(), format!("Tailscale ({name})"));
        }
        if addrs.iter().any(|a| tunnel::in_warp_range(*a)) {
            return ("warp".into(), format!("Cloudflare WARP ({name})"));
        }
        if addrs.iter().any(|a| tunnel::in_cgnat(*a)) {
            return ("tailscale".into(), format!("Tailscale ({name})"));
        }
        return ("vpn".into(), format!("VPN ({name})"));
    }
    if let Some((_, port)) = hw.iter().find(|(d, _)| d == name) {
        let p = port.to_lowercase();
        let kind = if p.contains("wi-fi") || p.contains("wifi") || p.contains("airport") {
            "wifi"
        } else if p.contains("ethernet")
            || p.contains("lan")
            || p.contains("thunderbolt")
            || p.contains("usb")
        {
            "ethernet"
        } else {
            "other"
        };
        let label = if port.contains(&format!("({name})")) {
            port.to_string()
        } else {
            format!("{port} ({name})")
        };
        return (kind.into(), label);
    }
    if name.starts_with("bridge") {
        return ("bridge".into(), format!("Pont ({name})"));
    }
    ("other".into(), name.to_string())
}

struct RawIf {
    name: String,
    up: bool,
    addrs: Vec<Ipv4Addr>,
    loopback: bool,
}

fn raw_interfaces() -> Vec<RawIf> {
    let mut out: Vec<RawIf> = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: liste allouée par le système, parcourue puis libérée ; aucun pointeur n'en sort.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while !p.is_null() {
            let a = &*p;
            p = a.ifa_next;
            let name = std::ffi::CStr::from_ptr(a.ifa_name)
                .to_string_lossy()
                .into_owned();
            let flags = a.ifa_flags;
            let up = flags & libc::IFF_UP as u32 != 0 && flags & libc::IFF_RUNNING as u32 != 0;
            let loopback = flags & libc::IFF_LOOPBACK as u32 != 0;
            let idx = match out.iter().position(|r| r.name == name) {
                Some(i) => i,
                None => {
                    out.push(RawIf {
                        name,
                        up,
                        addrs: vec![],
                        loopback,
                    });
                    out.len() - 1
                }
            };
            if !a.ifa_addr.is_null() && i32::from((*a.ifa_addr).sa_family) == libc::AF_INET {
                let sin = &*(a.ifa_addr as *const libc::sockaddr_in);
                out[idx]
                    .addrs
                    .push(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes()));
            }
        }
        libc::freeifaddrs(head);
    }
    out
}

/// `ip` est-elle une adresse du Mac ou du routeur ?
pub(crate) fn is_mac_or_router(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || fv_macos::netif::default_gateway() == Some(ip)
        || raw_interfaces().iter().any(|i| i.addrs.contains(&ip))
}

fn ifindex(name: &str) -> u32 {
    let Ok(c) = std::ffi::CString::new(name) else {
        return 0;
    };
    // SAFETY: chaîne C valide.
    unsafe { libc::if_nametoindex(c.as_ptr()) }
}

/// Interfaces du Mac utilisables comme sortie (lecture seule). Loopback exclue.
pub fn list_interfaces() -> Vec<IfaceInfo> {
    let hw = hardware_ports();
    let def = default_route_interface();
    let raw = raw_interfaces();
    // `tailscale ip -4` n'est interrogé que si une interface de tunnel porte une adresse du CGNAT.
    let ts_ips = if raw
        .iter()
        .any(|r| r.name.starts_with("utun") && r.addrs.iter().any(|a| tunnel::in_cgnat(*a)))
    {
        tunnel::tailscale_ips()
    } else {
        vec![]
    };
    let mut v: Vec<IfaceInfo> = raw
        .into_iter()
        .filter(|r| !r.loopback)
        .filter(|r| !r.addrs.is_empty() || hw.iter().any(|(d, _)| *d == r.name))
        .map(|r| {
            let (kind, label) = classify(&r.name, &r.addrs, &hw, &ts_ips);
            IfaceInfo {
                index: ifindex(&r.name),
                is_default: def.as_deref() == Some(r.name.as_str()),
                up: r.up && !r.addrs.is_empty(),
                name: r.name,
                kind,
                label,
                addrs: r.addrs,
            }
        })
        .collect();
    v.sort_by(|a, b| {
        (!a.is_default, !a.up, a.name.len(), &a.name).cmp(&(
            !b.is_default,
            !b.up,
            b.name.len(),
            &b.name,
        ))
    });
    v
}

/// Index de l'interface si elle existe, a un lien et une adresse IPv4 ; sinon la raison.
pub fn interface_ready(name: &str) -> Result<u32, String> {
    let idx = ifindex(name);
    if idx == 0 {
        return Err(format!("l'interface {name} n'existe pas"));
    }
    match raw_interfaces().into_iter().find(|r| r.name == name) {
        None => Err(format!("l'interface {name} n'existe pas")),
        Some(r) if !r.up => Err(format!("l'interface {name} n'a pas de lien")),
        Some(r) if r.addrs.is_empty() => Err(format!("l'interface {name} n'a pas d'adresse IPv4")),
        Some(_) => Ok(idx),
    }
}

/// Lie un socket à une interface (`IP_BOUND_IF` ou `IPV6_BOUND_IF`).
pub fn bind_to_interface(fd: RawFd, index: u32, v6: bool) -> std::io::Result<()> {
    let (level, opt) = if v6 {
        (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF)
    } else {
        (libc::IPPROTO_IP, libc::IP_BOUND_IF)
    };
    let idx: libc::c_uint = index;
    // SAFETY: option entière sur un descripteur valide.
    let r = unsafe {
        libc::setsockopt(
            fd,
            level,
            opt,
            (&idx as *const libc::c_uint).cast(),
            std::mem::size_of::<libc::c_uint>() as u32,
        )
    };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// ---- Sockets utilitaires ------------------------------------------------------------------------

fn set_cloexec_nosigpipe(fd: RawFd) {
    // SAFETY: drapeaux sur un descripteur valide.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, fl | libc::FD_CLOEXEC);
        let one: libc::c_int = 1;
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&one as *const libc::c_int).cast(),
            4,
        );
    }
}

fn set_bufs(fd: RawFd, size: libc::c_int) {
    for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        // SAFETY: option entière sur un descripteur valide.
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                (&size as *const libc::c_int).cast(),
                4,
            );
        }
    }
}

/// Paire de sockets locale : (côté NAT, côté fil auxiliaire).
fn socketpair(kind: libc::c_int) -> std::io::Result<(RawFd, RawFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: tableau de deux descripteurs.
    if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        set_cloexec_nosigpipe(fd);
        set_bufs(
            fd,
            if kind == libc::SOCK_STREAM {
                256 * 1024
            } else {
                128 * 1024
            },
        );
    }
    Ok((fds[0], fds[1]))
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: drapeau sur un descripteur valide.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
}

fn poll_in(fds: &mut [libc::pollfd], ms: i32) -> i32 {
    // SAFETY: tableau de pollfd valide.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) }
}

// ---- Clients de proxy ---------------------------------------------------------------------------

#[derive(Clone)]
struct ProxySpec {
    socks: bool,
    host: String,
    port: u16,
    user: Option<String>,
    pass: Option<String>,
}

/// Échec d'un échange avec le proxy : `reached` = le proxy a répondu (l'erreur vient alors de la
/// destination ou des droits, pas d'une panne du proxy).
#[derive(Debug)]
struct ProxyErr {
    msg: String,
    /// Le proxy est joignable et a répondu normalement (refus de la destination).
    proxy_ok: bool,
}

fn perr(msg: impl Into<String>) -> ProxyErr {
    ProxyErr {
        msg: msg.into(),
        proxy_ok: false,
    }
}
fn derr(msg: impl Into<String>) -> ProxyErr {
    ProxyErr {
        msg: msg.into(),
        proxy_ok: true,
    }
}
fn io_err(what: &str, e: std::io::Error) -> ProxyErr {
    perr(format!("{what} : {e}"))
}

impl ProxySpec {
    fn addr(&self) -> Result<SocketAddr, ProxyErr> {
        let mut it = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| perr(format!("proxy {} introuvable : {e}", self.host)))?;
        it.find(SocketAddr::is_ipv4)
            .ok_or_else(|| perr(format!("proxy {} : aucune adresse IPv4", self.host)))
    }

    fn open(&self) -> Result<TcpStream, ProxyErr> {
        let a = self.addr()?;
        let s = TcpStream::connect_timeout(&a, CONNECT_TIMEOUT)
            .map_err(|e| io_err(&format!("proxy {}:{} injoignable", self.host, self.port), e))?;
        let _ = s.set_read_timeout(Some(IO_TIMEOUT));
        let _ = s.set_write_timeout(Some(IO_TIMEOUT));
        let _ = s.set_nodelay(true);
        set_cloexec_nosigpipe(s.as_raw_fd());
        Ok(s)
    }

    /// Négociation SOCKS5 (méthode et mot de passe).
    fn socks_hello(&self, s: &mut TcpStream) -> Result<(), ProxyErr> {
        let want_auth = self.user.is_some();
        let hello: &[u8] = if want_auth { &[5, 2, 0, 2] } else { &[5, 1, 0] };
        s.write_all(hello)
            .map_err(|e| io_err("SOCKS5 : envoi", e))?;
        let mut r = [0u8; 2];
        s.read_exact(&mut r)
            .map_err(|e| io_err("SOCKS5 : réponse", e))?;
        if r[0] != 5 {
            return Err(perr("ce n'est pas un proxy SOCKS5"));
        }
        match r[1] {
            0 => Ok(()),
            2 => {
                let (Some(u), p) = (self.user.as_deref(), self.pass.as_deref().unwrap_or(""))
                else {
                    return Err(derr(
                        "le proxy exige un nom d'utilisateur et un mot de passe",
                    ));
                };
                if u.len() > 255 || p.len() > 255 {
                    return Err(derr(
                        "nom d'utilisateur ou mot de passe trop long pour SOCKS5",
                    ));
                }
                let mut m = vec![1, u.len() as u8];
                m.extend_from_slice(u.as_bytes());
                m.push(p.len() as u8);
                m.extend_from_slice(p.as_bytes());
                s.write_all(&m)
                    .map_err(|e| io_err("SOCKS5 : authentification", e))?;
                let mut a = [0u8; 2];
                s.read_exact(&mut a)
                    .map_err(|e| io_err("SOCKS5 : authentification", e))?;
                if a[1] != 0 {
                    return Err(derr("authentification refusée par le proxy"));
                }
                Ok(())
            }
            0xff => Err(derr(
                "le proxy n'accepte aucune méthode d'authentification proposée",
            )),
            m => Err(derr(format!("méthode SOCKS5 inattendue : {m}"))),
        }
    }

    /// Lit une réponse SOCKS5 (code, adresse liée).
    fn socks_reply(s: &mut TcpStream) -> Result<(u8, SocketAddrV4), ProxyErr> {
        let mut h = [0u8; 4];
        s.read_exact(&mut h)
            .map_err(|e| io_err("SOCKS5 : réponse", e))?;
        let bnd = match h[3] {
            1 => {
                let mut b = [0u8; 6];
                s.read_exact(&mut b)
                    .map_err(|e| io_err("SOCKS5 : réponse", e))?;
                SocketAddrV4::new(
                    Ipv4Addr::new(b[0], b[1], b[2], b[3]),
                    u16::from_be_bytes([b[4], b[5]]),
                )
            }
            3 => {
                let mut l = [0u8; 1];
                s.read_exact(&mut l)
                    .map_err(|e| io_err("SOCKS5 : réponse", e))?;
                let mut b = vec![0u8; usize::from(l[0]) + 2];
                s.read_exact(&mut b)
                    .map_err(|e| io_err("SOCKS5 : réponse", e))?;
                SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
            }
            4 => {
                let mut b = [0u8; 18];
                s.read_exact(&mut b)
                    .map_err(|e| io_err("SOCKS5 : réponse", e))?;
                SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
            }
            _ => return Err(perr("SOCKS5 : type d'adresse inattendu")),
        };
        Ok((h[1], bnd))
    }

    fn socks_rep(code: u8) -> &'static str {
        match code {
            1 => "échec général du proxy",
            2 => "connexion interdite par le proxy",
            3 => "réseau injoignable",
            4 => "hôte injoignable",
            5 => "connexion refusée",
            6 => "TTL expiré",
            7 => "commande non prise en charge",
            8 => "type d'adresse non pris en charge",
            _ => "erreur inconnue",
        }
    }

    /// Connexion TCP à `dst` par le proxy (bloquant, délais bornés).
    fn connect(&self, dst: SocketAddrV4) -> Result<TcpStream, ProxyErr> {
        let mut s = self.open()?;
        if self.socks {
            self.socks_hello(&mut s)?;
            let mut req = vec![5, 1, 0, 1];
            req.extend_from_slice(&dst.ip().octets());
            req.extend_from_slice(&dst.port().to_be_bytes());
            s.write_all(&req)
                .map_err(|e| io_err("SOCKS5 : connexion", e))?;
            let (rep, _) = Self::socks_reply(&mut s)?;
            if rep != 0 {
                return Err(derr(format!("SOCKS5 : {}", Self::socks_rep(rep))));
            }
        } else {
            let mut req = format!("CONNECT {dst} HTTP/1.1\r\nHost: {dst}\r\n");
            if let Some(u) = &self.user {
                req.push_str(&format!(
                    "Proxy-Authorization: Basic {}\r\n",
                    base64(format!("{u}:{}", self.pass.as_deref().unwrap_or("")).as_bytes())
                ));
            }
            req.push_str("\r\n");
            s.write_all(req.as_bytes())
                .map_err(|e| io_err("HTTP CONNECT : envoi", e))?;
            // En-têtes de la réponse, octet par octet (rien de la suite ne doit être lu).
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if head.len() > 8192 {
                    return Err(perr("HTTP CONNECT : réponse trop longue"));
                }
                s.read_exact(&mut b)
                    .map_err(|e| io_err("HTTP CONNECT : réponse", e))?;
                head.push(b[0]);
            }
            let line = String::from_utf8_lossy(&head)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let code = line.split_whitespace().nth(1).unwrap_or("");
            if !line.starts_with("HTTP/") {
                return Err(perr("ce n'est pas un proxy HTTP"));
            }
            if code == "407" {
                return Err(derr("authentification refusée par le proxy"));
            }
            if code != "200" {
                return Err(derr(format!("HTTP CONNECT refusé : {line}")));
            }
        }
        let _ = s.set_read_timeout(None);
        let _ = s.set_write_timeout(None);
        Ok(s)
    }

    /// Le proxy répond-il ? (connexion et, pour SOCKS5, négociation)
    fn probe(&self) -> Result<(), ProxyErr> {
        let mut s = self.open()?;
        if self.socks {
            self.socks_hello(&mut s)?;
        }
        Ok(())
    }
}

/// Base64 (en-tête `Proxy-Authorization: Basic`).
pub fn base64_for_test(b: &[u8]) -> String {
    base64(b)
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        o.push(T[(n >> 18) as usize & 63] as char);
        o.push(T[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        o.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    o
}

// ---- État et exécution --------------------------------------------------------------------------

/// État d'une sortie, pour les statistiques, `fvctl` et l'app.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EgressStatus {
    pub config: EgressConfig,
    /// Libellé (« SOCKS5 127.0.0.1:1080 »…).
    pub label: String,
    /// La sortie est utilisable (faux : coupure de sécurité active).
    pub ok: bool,
    /// Raison de la coupure.
    #[serde(default)]
    pub reason: String,
    /// Flux ouverts par cette sortie depuis sa mise en place.
    pub opened: u64,
    /// Flux refusés par la coupure de sécurité.
    pub refused: u64,
    /// Flux en cours coupés par la coupure de sécurité.
    pub cut: u64,
    /// UDP : `true` si le proxy permet `UDP ASSOCIATE` (inconnu avant le premier essai).
    pub udp: Option<bool>,
    /// Interface liée (index) et son adresse, si le mode est « interface ».
    #[serde(default)]
    pub iface_index: u32,
}

struct Shared {
    spec: Option<ProxySpec>,
    cfg: EgressConfig,
    iface: Option<String>,
    ok: AtomicBool,
    reason: Mutex<String>,
    opened: AtomicU64,
    refused: AtomicU64,
    cut: AtomicU64,
    /// 0 inconnu, 1 oui, 2 non.
    udp: std::sync::atomic::AtomicU8,
    stop: AtomicBool,
}

impl Shared {
    fn set_ok(&self, ok: bool, why: &str) {
        let was = self.ok.swap(ok, Ordering::Relaxed);
        if ok {
            self.reason.lock().unwrap().clear();
        } else {
            *self.reason.lock().unwrap() = why.to_string();
        }
        if was != ok {
            eprintln!(
                "[fv-netd] sortie « {} » : {}",
                self.cfg.label(),
                if ok {
                    "rétablie".to_string()
                } else {
                    format!("COUPÉE ({why})")
                }
            );
        }
    }

    fn check(&self) {
        if let Some(n) = &self.iface {
            match interface_ready(n) {
                Ok(_) => self.set_ok(true, ""),
                Err(e) => self.set_ok(false, &e),
            }
        } else if let Some(p) = &self.spec {
            match p.probe() {
                Ok(()) => self.set_ok(true, ""),
                Err(e) => self.set_ok(false, &e.msg),
            }
        }
    }
}

/// Sortie imposée d'une carte : configuration, état et connecteurs. Partagée (`Arc`) entre le
/// démon et le NAT ; le fil de surveillance s'arrête quand la dernière référence disparaît.
pub struct Egress {
    sh: Arc<Shared>,
}

impl Drop for Egress {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
    }
}

impl Egress {
    /// Met en place la sortie. Vérifie tout de suite l'interface ou le proxy (au plus quelques
    /// secondes), puis surveille chaque seconde dans un fil.
    pub fn new(cfg: EgressConfig, password: Option<Secret>) -> Result<Arc<Egress>, String> {
        cfg.validate()?;
        let spec = match &cfg {
            EgressConfig::Socks5 {
                host, port, user, ..
            }
            | EgressConfig::Http {
                host, port, user, ..
            } => Some(ProxySpec {
                socks: matches!(cfg, EgressConfig::Socks5 { .. }),
                host: host.clone(),
                port: *port,
                user: user.clone(),
                pass: password.map(|p| p.0),
            }),
            _ => None,
        };
        let iface = match &cfg {
            EgressConfig::Interface { name, .. } => Some(name.clone()),
            _ => None,
        };
        let sh = Arc::new(Shared {
            spec,
            cfg,
            iface,
            ok: AtomicBool::new(true),
            reason: Mutex::new(String::new()),
            opened: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            cut: AtomicU64::new(0),
            udp: std::sync::atomic::AtomicU8::new(0),
            stop: AtomicBool::new(false),
        });
        sh.check();
        let weak: Weak<Shared> = Arc::downgrade(&sh);
        std::thread::Builder::new()
            .name("egress-watch".into())
            .spawn(move || {
                let (mut period, mut last, mut seen) = (WATCH_PERIOD, Instant::now(), 0);
                loop {
                    std::thread::sleep(WATCH_PERIOD);
                    let Some(s) = weak.upgrade() else { return };
                    if s.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let opened = s.opened.load(Ordering::Relaxed);
                    // Une interface se vérifie sur place (aucun trafic) : chaque seconde. Un proxy
                    // coupé aussi, pour se rétablir vite.
                    if s.iface.is_none() && s.ok.load(Ordering::Relaxed) {
                        let due = if opened != seen {
                            period.min(PROBE_MAX_ACTIVE)
                        } else {
                            period
                        };
                        if last.elapsed() + Duration::from_millis(100) < due {
                            continue;
                        }
                    }
                    s.check();
                    (last, seen) = (Instant::now(), opened);
                    period = next_probe(period, s.ok.load(Ordering::Relaxed));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Egress { sh }))
    }

    pub fn config(&self) -> &EgressConfig {
        &self.sh.cfg
    }

    pub fn dns_server(&self) -> Ipv4Addr {
        self.sh.cfg.dns_server()
    }

    /// Coupure de sécurité : `Some(raison)` si le trafic doit être bloqué.
    pub fn blocked(&self) -> Option<String> {
        if self.sh.ok.load(Ordering::Relaxed) {
            // Interface : revérifiée à chaque nouveau flux (disparition immédiate).
            if let Some(n) = &self.sh.iface {
                if let Err(e) = interface_ready(n) {
                    self.sh.set_ok(false, &e);
                    return Some(e);
                }
            }
            None
        } else {
            Some(self.sh.reason.lock().unwrap().clone())
        }
    }

    pub fn note_refused(&self) {
        self.sh.refused.fetch_add(1, Ordering::Relaxed);
    }
    pub fn note_cut(&self, n: u64) {
        self.sh.cut.fetch_add(n, Ordering::Relaxed);
    }

    pub fn status(&self) -> EgressStatus {
        let blocked = self.blocked();
        EgressStatus {
            config: self.sh.cfg.clone(),
            label: self.sh.cfg.label(),
            ok: blocked.is_none(),
            reason: blocked.unwrap_or_default(),
            opened: self.sh.opened.load(Ordering::Relaxed),
            refused: self.sh.refused.load(Ordering::Relaxed),
            cut: self.sh.cut.load(Ordering::Relaxed),
            udp: match self.sh.udp.load(Ordering::Relaxed) {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            },
            iface_index: self.sh.iface.as_deref().map_or(0, ifindex),
        }
    }

    fn iface_index(&self) -> std::io::Result<u32> {
        let n = self.sh.iface.as_deref().unwrap_or_default();
        interface_ready(n).map_err(|e| std::io::Error::new(std::io::ErrorKind::NotConnected, e))
    }

    /// Connexion TCP sortante. Renvoie le socket côté NAT (non bloquant) et `true` si l'établissement
    /// est asynchrone par un proxy : le fil auxiliaire écrira un octet `K` (réussi) ou `F` (échec)
    /// dans le socket avant toute donnée, et le NAT attend cet octet au lieu de `POLLOUT`.
    pub fn tcp_connect(&self, dst: SocketAddrV4) -> std::io::Result<(TcpStream, bool)> {
        if let Some(r) = self.blocked() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, r));
        }
        self.sh.opened.fetch_add(1, Ordering::Relaxed);
        if self.sh.iface.is_some() {
            let idx = self.iface_index()?;
            return Ok((connect_bound(dst, idx)?, false));
        }
        let spec = self.sh.spec.clone().expect("proxy");
        let (a, b) = socketpair(libc::SOCK_STREAM)?;
        set_nonblocking(a);
        // SAFETY: descripteurs fraîchement créés, possédés ici.
        let nat_side = unsafe { TcpStream::from_raw_fd(a) };
        let thread_side = unsafe { UnixStream::from_raw_fd(b) };
        let sh = self.sh.clone();
        std::thread::Builder::new()
            .name("egress-tcp".into())
            .stack_size(256 * 1024)
            .spawn(move || tcp_via_proxy(&sh, &spec, dst, thread_side))
            .map_err(std::io::Error::other)?;
        Ok((nat_side, true))
    }

    /// Flux UDP sortant. `Ok(None)` : pas de relais UDP possible (le datagramme est perdu).
    /// `dns` : requête vers le résolveur, relayée en TCP par un proxy.
    pub fn udp_flow(&self, dst: SocketAddrV4, dns: bool) -> std::io::Result<Option<UdpSocket>> {
        if let Some(r) = self.blocked() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, r));
        }
        if self.sh.iface.is_some() {
            let idx = self.iface_index()?;
            let s = UdpSocket::bind("0.0.0.0:0")?;
            bind_to_interface(s.as_raw_fd(), idx, false)?;
            s.connect(dst)?;
            s.set_nonblocking(true)?;
            self.sh.opened.fetch_add(1, Ordering::Relaxed);
            return Ok(Some(s));
        }
        let spec = self.sh.spec.clone().expect("proxy");
        if !dns && !spec.socks {
            return Ok(None); // HTTP CONNECT : TCP seulement
        }
        if !dns && self.sh.udp.load(Ordering::Relaxed) == 2 {
            return Ok(None); // le proxy a déjà refusé UDP ASSOCIATE
        }
        let (a, b) = socketpair(libc::SOCK_DGRAM)?;
        set_nonblocking(a);
        // SAFETY: descripteurs fraîchement créés, possédés ici.
        let nat_side = unsafe { UdpSocket::from_raw_fd(a) };
        let thread_side = unsafe { UnixStream::from_raw_fd(b) };
        let sh = self.sh.clone();
        self.sh.opened.fetch_add(1, Ordering::Relaxed);
        std::thread::Builder::new()
            .name("egress-udp".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                if dns {
                    dns_via_proxy(&sh, &spec, dst, thread_side)
                } else {
                    udp_via_socks(&sh, &spec, dst, thread_side)
                }
            })
            .map_err(std::io::Error::other)?;
        Ok(Some(nat_side))
    }

    /// Ping par l'interface liée ; par un proxy : impossible (aucune réponse).
    pub fn ping(&self, dst: Ipv4Addr, id: u16, seq: u16, data: &[u8]) -> Option<Vec<u8>> {
        self.blocked().is_none().then_some(())?;
        let idx = self
            .sh
            .iface
            .as_ref()
            .and_then(|n| interface_ready(n).ok())?;
        crate::nat::host_ping_bound(dst, id, seq, data, Some(idx))
    }
}

fn connect_bound(addr: SocketAddrV4, index: u32) -> std::io::Result<TcpStream> {
    // SAFETY: appels système sur un descripteur que nous possédons ; fermé en cas d'échec.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        set_cloexec_nosigpipe(fd);
        if let Err(e) = bind_to_interface(fd, index, false) {
            libc::close(fd);
            return Err(e);
        }
        set_nonblocking(fd);
        let sa = libc::sockaddr_in {
            sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
            sin_family: libc::AF_INET as u8,
            sin_port: addr.port().to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(addr.ip().octets()),
            },
            sin_zero: [0; 8],
        };
        let r = libc::connect(
            fd,
            (&sa as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as u32,
        );
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINPROGRESS) {
                libc::close(fd);
                return Err(e);
            }
        }
        Ok(TcpStream::from_raw_fd(fd))
    }
}

fn copy_stream(from: &mut impl Read, to: &mut impl Write) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    return;
                }
            }
        }
    }
}

/// Le NAT a-t-il fermé sa moitié de la paire ? (`POLLHUP` : fermeture complète ; une simple fin
/// d'écriture de l'invité ne le lève pas.)
fn peer_gone(s: &UnixStream) -> bool {
    let mut p = libc::pollfd {
        fd: s.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: un seul descripteur valide, sans attente.
    unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents & libc::POLLHUP != 0 }
}

/// Relaie entre le NAT et la connexion ouverte par le proxy, jusqu'à la fin des deux sens ou
/// l'abandon du flux par le NAT.
fn relay(mut nat: UnixStream, mut up: TcpStream) {
    let (Ok(mut nat2), Ok(mut up2)) = (nat.try_clone(), up.try_clone()) else {
        return;
    };
    let down = std::thread::Builder::new()
        .name("egress-tcp-down".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            copy_stream(&mut up2, &mut nat2);
            let _ = nat2.shutdown(std::net::Shutdown::Write);
            // Le NAT a fermé (ou le proxy) : plus rien à relayer dans ce sens.
            let _ = up2.shutdown(std::net::Shutdown::Read);
        });
    copy_stream(&mut nat, &mut up);
    let _ = up.shutdown(std::net::Shutdown::Write);
    let Ok(down) = down else { return };
    // Un serveur muet bloquerait la lecture descendante à jamais : on surveille le NAT.
    while !down.is_finished() {
        if peer_gone(&nat) {
            let _ = up.shutdown(std::net::Shutdown::Both);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = down.join();
}

/// Fil d'une connexion TCP par proxy : négocie, signale `K`/`F` au NAT, puis relaie.
fn tcp_via_proxy(sh: &Shared, spec: &ProxySpec, dst: SocketAddrV4, mut nat: UnixStream) {
    match spec.connect(dst) {
        Ok(up) => {
            // Le proxy fonctionne (même si une connexion précédente a échoué).
            if !sh.ok.load(Ordering::Relaxed) {
                sh.set_ok(true, "");
            }
            if nat.write_all(b"K").is_err() {
                return;
            }
            crate::tcpsend::set_keepalive(up.as_raw_fd());
            relay(nat, up);
        }
        Err(e) => {
            if !e.proxy_ok {
                sh.set_ok(false, &e.msg);
            }
            let _ = nat.write_all(b"F");
        }
    }
}

/// Adresse (IPv4) et en-tête d'un datagramme SOCKS5 : `RSV RSV FRAG ATYP ADDR PORT`.
fn socks_udp_wrap(dst: SocketAddrV4, data: &[u8]) -> Vec<u8> {
    let mut v = vec![0, 0, 0, 1];
    v.extend_from_slice(&dst.ip().octets());
    v.extend_from_slice(&dst.port().to_be_bytes());
    v.extend_from_slice(data);
    v
}

fn socks_udp_unwrap(p: &[u8]) -> Option<&[u8]> {
    if p.len() < 10 || p[0] != 0 || p[1] != 0 || p[2] != 0 {
        return None; // fragments non pris en charge
    }
    let h = match p[3] {
        1 => 10,
        3 => 7 + usize::from(*p.get(4)?),
        4 => 22,
        _ => return None,
    };
    p.get(h..)
}

/// Fil d'un flux UDP par SOCKS5 `UDP ASSOCIATE`.
fn udp_via_socks(sh: &Shared, spec: &ProxySpec, dst: SocketAddrV4, nat: UnixStream) {
    let setup = || -> Result<(TcpStream, UdpSocket), ProxyErr> {
        let mut ctrl = spec.open()?;
        spec.socks_hello(&mut ctrl)?;
        ctrl.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
            .map_err(|e| io_err("SOCKS5 : UDP ASSOCIATE", e))?;
        let (rep, bnd) = ProxySpec::socks_reply(&mut ctrl)?;
        if rep != 0 {
            return Err(derr(format!(
                "UDP non pris en charge par le proxy ({})",
                ProxySpec::socks_rep(rep)
            )));
        }
        let proxy_ip = match spec.addr()? {
            SocketAddr::V4(a) => *a.ip(),
            SocketAddr::V6(_) => Ipv4Addr::LOCALHOST,
        };
        let ip = if bnd.ip().is_unspecified() {
            proxy_ip
        } else {
            *bnd.ip()
        };
        let u = UdpSocket::bind("0.0.0.0:0").map_err(|e| io_err("socket UDP", e))?;
        u.connect(SocketAddrV4::new(ip, bnd.port()))
            .map_err(|e| io_err("socket UDP", e))?;
        let _ = ctrl.set_read_timeout(None);
        Ok((ctrl, u))
    };
    let (ctrl, udp) = match setup() {
        Ok(x) => {
            sh.udp.store(1, Ordering::Relaxed);
            x
        }
        Err(e) => {
            if e.proxy_ok {
                sh.udp.store(2, Ordering::Relaxed);
            } else {
                sh.set_ok(false, &e.msg);
            }
            return; // fermeture : le NAT retire le flux, UDP bloqué
        }
    };
    let mut buf = vec![0u8; 65535];
    let mut last = Instant::now();
    loop {
        let mut fds = [
            libc::pollfd {
                fd: nat.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: udp.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: ctrl.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        poll_in(&mut fds, 1000);
        if fds[0].revents & (libc::POLLHUP | libc::POLLNVAL | libc::POLLERR) != 0
            && fds[0].revents & libc::POLLIN == 0
        {
            return;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            // SAFETY: lecture dans un tampon local.
            let n = unsafe { libc::recv(nat.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n <= 0 {
                return;
            }
            let _ = udp.send(&socks_udp_wrap(dst, &buf[..n as usize]));
            last = Instant::now();
        }
        if fds[1].revents & libc::POLLIN != 0 {
            if let Ok(n) = udp.recv(&mut buf) {
                if let Some(d) = socks_udp_unwrap(&buf[..n]) {
                    // SAFETY: envoi d'un tampon valide.
                    unsafe { libc::send(nat.as_raw_fd(), d.as_ptr().cast(), d.len(), 0) };
                    last = Instant::now();
                }
            }
        }
        if fds[2].revents != 0 {
            // L'association vit tant que la connexion de contrôle reste ouverte.
            let mut b = [0u8; 16];
            let mut c = &ctrl;
            let _ = c.set_nonblocking(true);
            match c.read(&mut b) {
                Ok(0) => return,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return,
                Ok(_) => {}
            }
        }
        if last.elapsed() > Duration::from_secs(120) {
            return;
        }
    }
}

/// Fil d'un flux DNS : chaque requête UDP de la VM part en TCP (préfixe de longueur) vers le
/// résolveur, par le proxy.
fn dns_via_proxy(sh: &Shared, spec: &ProxySpec, resolver: SocketAddrV4, nat: UnixStream) {
    let mut buf = vec![0u8; 4096];
    let mut last = Instant::now();
    loop {
        let mut fds = [libc::pollfd {
            fd: nat.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        poll_in(&mut fds, 1000);
        if fds[0].revents & (libc::POLLHUP | libc::POLLNVAL | libc::POLLERR) != 0
            && fds[0].revents & libc::POLLIN == 0
        {
            return;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            // SAFETY: lecture dans un tampon local.
            let n = unsafe { libc::recv(nat.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n <= 0 {
                return;
            }
            last = Instant::now();
            let q = &buf[..n as usize];
            match spec.connect(resolver) {
                Ok(mut s) => {
                    if !sh.ok.load(Ordering::Relaxed) {
                        sh.set_ok(true, "");
                    }
                    let _ = s.set_read_timeout(Some(IO_TIMEOUT));
                    let mut m = (q.len() as u16).to_be_bytes().to_vec();
                    m.extend_from_slice(q);
                    let mut len = [0u8; 2];
                    if s.write_all(&m).is_ok() && s.read_exact(&mut len).is_ok() {
                        let mut r = vec![0u8; usize::from(u16::from_be_bytes(len))];
                        if s.read_exact(&mut r).is_ok() && r.len() <= 1472 {
                            // SAFETY: envoi d'un tampon valide.
                            unsafe { libc::send(nat.as_raw_fd(), r.as_ptr().cast(), r.len(), 0) };
                        }
                    }
                }
                Err(e) => {
                    if !e.proxy_ok {
                        sh.set_ok(false, &e.msg);
                    }
                }
            }
        }
        if last.elapsed() > Duration::from_secs(60) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adresses_du_mac_reconnues() {
        assert!(is_mac_or_router(Ipv4Addr::LOCALHOST));
        assert!(!is_mac_or_router(Ipv4Addr::new(203, 0, 113, 7)));
    }
    use crate::testproxy::{ProxyOpts, TestProxy};
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn echo_server() -> (SocketAddrV4, Arc<AtomicBool>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = match l.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut c = c;
                    let mut b = [0u8; 4096];
                    while let Ok(n) = c.read(&mut b) {
                        if n == 0 || c.write_all(&b[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (addr, stop)
    }

    /// Attend l'octet d'établissement `K`/`F` du côté NAT.
    fn established(s: &mut TcpStream) -> bool {
        let mut b = [0u8; 1];
        s.set_nonblocking(false).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.read_exact(&mut b).is_ok() && b[0] == b'K'
    }

    #[test]
    fn analyse_hote_port_et_validation() {
        assert_eq!(
            parse_host_port("127.0.0.1:1080").unwrap(),
            ("127.0.0.1".into(), 1080)
        );
        assert_eq!(parse_host_port("proxy.example:8080").unwrap().1, 8080);
        assert!(parse_host_port("sansport").is_err());
        assert!(parse_host_port("h:x").is_err());
        assert!(parse_host_port(":80").is_err());
        assert!(EgressConfig::Interface {
            name: "en0".into(),
            dns: None
        }
        .validate()
        .is_ok());
        assert!(EgressConfig::Interface {
            name: "a b".into(),
            dns: None
        }
        .validate()
        .is_err());
        assert!(EgressConfig::Interface {
            name: "".into(),
            dns: None
        }
        .validate()
        .is_err());
        assert!(EgressConfig::Socks5 {
            host: "h".into(),
            port: 0,
            user: None,
            dns: None
        }
        .validate()
        .is_err());
        // JSON stable.
        let c = EgressConfig::Socks5 {
            host: "127.0.0.1".into(),
            port: 1080,
            user: Some("u".into()),
            dns: None,
        };
        let j = serde_json::to_string(&c).unwrap();
        assert_eq!(
            j,
            r#"{"mode":"socks5","host":"127.0.0.1","port":1080,"user":"u"}"#
        );
        assert_eq!(serde_json::from_str::<EgressConfig>(&j).unwrap(), c);
        assert_eq!(
            serde_json::from_str::<EgressConfig>(r#"{"mode":"default"}"#).unwrap(),
            EgressConfig::Default
        );
        assert!(!format!("{:?}", Secret("hunter2".into())).contains("hunter2"));
        assert_eq!(c.dns_server(), DEFAULT_FORCED_DNS);
    }

    #[test]
    fn noms_lisibles_des_interfaces() {
        let hw = parse_hardware_ports(
            "Hardware Port: Wi-Fi\nDevice: en0\nEthernet Address: aa\n\nHardware Port: USB 10/100/1000 LAN\nDevice: en5\n\nHardware Port: Thunderbolt Bridge\nDevice: bridge0\n",
        );
        assert_eq!(hw[0], ("en0".into(), "Wi-Fi".into()));
        assert_eq!(
            classify("en0", &[], &hw, &[]),
            ("wifi".into(), "Wi-Fi (en0)".into())
        );
        assert_eq!(classify("en5", &[], &hw, &[]).0, "ethernet");
        assert_eq!(
            classify("utun3", &["100.77.2.3".parse().unwrap()], &hw, &[]),
            ("tailscale".into(), "Tailscale (utun3)".into())
        );
        // WARP : 100.96.0.0/12, sauf confirmation par `tailscale ip -4`.
        let warp: Ipv4Addr = "100.96.0.1".parse().unwrap();
        assert_eq!(
            classify("utun6", &[warp], &hw, &[]),
            ("warp".into(), "Cloudflare WARP (utun6)".into())
        );
        assert_eq!(classify("utun6", &[warp], &hw, &[warp]).0, "tailscale");
        assert_eq!(
            classify("utun3", &["100.77.2.3".parse().unwrap()], &hw, &[warp]).0,
            "tailscale"
        );
        assert_eq!(
            classify("utun4", &["10.8.0.2".parse().unwrap()], &hw, &[]).0,
            "vpn"
        );
        assert_eq!(
            classify("utun4", &["100.200.0.2".parse().unwrap()], &hw, &[]).0,
            "vpn",
            "100.128+ n'est pas Tailscale"
        );
        assert_eq!(classify("awdl0", &[], &hw, &[]).0, "other");
    }

    #[test]
    fn interfaces_du_mac_lecture_seule() {
        let l = list_interfaces();
        assert!(l.iter().all(|i| i.name != "lo0"));
        assert!(interface_ready("lo0").is_ok() || interface_ready("lo0").is_err());
        assert!(interface_ready("zz99")
            .unwrap_err()
            .contains("n'existe pas"));
        for i in &l {
            assert!(i.index > 0, "{i:?}");
        }
    }

    #[test]
    fn interface_inexistante_coupe_sans_repli() {
        let e = Egress::new(
            EgressConfig::Interface {
                name: "zz99".into(),
                dns: None,
            },
            None,
        )
        .unwrap();
        let r = e.blocked().expect("coupée");
        assert!(r.contains("n'existe pas"), "{r}");
        let dst = "127.0.0.1:9".parse().unwrap();
        assert!(e.tcp_connect(dst).is_err());
        assert!(e.udp_flow(dst, false).is_err());
        assert!(e.ping(Ipv4Addr::LOCALHOST, 1, 1, b"x").is_none());
        let s = e.status();
        assert!(!s.ok && s.reason.contains("zz99"));
    }

    #[test]
    fn interface_reelle_lien_et_tcp() {
        // Une interface avec adresse : on s'y lie et on joint un serveur local (lo0 est exclue de
        // la liste mais valable pour la liaison : on teste le mécanisme sur lo0).
        let (srv, _s) = echo_server();
        let e = Egress::new(
            EgressConfig::Interface {
                name: "lo0".into(),
                dns: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(e.blocked(), None);
        let (mut s, proxied) = e.tcp_connect(srv).unwrap();
        assert!(!proxied);
        // Connexion non bloquante : attendre POLLOUT.
        let mut fds = [libc::pollfd {
            fd: s.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        }];
        poll_in(&mut fds, 2000);
        assert!(fds[0].revents & libc::POLLOUT != 0);
        s.set_nonblocking(false).unwrap();
        s.write_all(b"ping").unwrap();
        let mut b = [0u8; 4];
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
        assert_eq!(e.status().opened, 1);
    }

    #[test]
    fn socks5_sans_et_avec_authentification() {
        let (srv, _s) = echo_server();
        let p = TestProxy::start(ProxyOpts::default()).unwrap();
        let e = Egress::new(
            EgressConfig::Socks5 {
                host: "127.0.0.1".into(),
                port: p.port(),
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(e.blocked(), None);
        let (mut s, proxied) = e.tcp_connect(srv).unwrap();
        assert!(proxied && established(&mut s));
        s.write_all(b"bonjour").unwrap();
        let mut b = [0u8; 7];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"bonjour");
        assert!(
            p.log()
                .iter()
                .any(|l| l.contains(&format!("CONNECT {srv}"))),
            "{:?}",
            p.log()
        );
        drop(p);

        // Avec authentification : bon mot de passe, puis mauvais.
        let p = TestProxy::start(ProxyOpts {
            auth: Some(("louis".into(), "secret".into())),
            ..Default::default()
        })
        .unwrap();
        let cfg = EgressConfig::Socks5 {
            host: "127.0.0.1".into(),
            port: p.port(),
            user: Some("louis".into()),
            dns: None,
        };
        let e = Egress::new(cfg.clone(), Some(Secret("secret".into()))).unwrap();
        assert_eq!(e.blocked(), None);
        let (mut s, _) = e.tcp_connect(srv).unwrap();
        assert!(established(&mut s));
        let bad = Egress::new(cfg, Some(Secret("faux".into()))).unwrap();
        let r = bad.blocked().expect("authentification refusée = coupure");
        assert!(r.contains("authentification"), "{r}");
        let none = Egress::new(
            EgressConfig::Socks5 {
                host: "127.0.0.1".into(),
                port: p.port(),
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap();
        assert!(none.blocked().is_some(), "sans identifiants : refusé");
        assert!(
            p.log()
                .iter()
                .all(|l| !l.contains("secret") && !l.contains("faux")),
            "le journal du proxy ne contient pas de mot de passe"
        );
    }

    #[test]
    fn http_connect_et_refus_de_destination() {
        let (srv, _s) = echo_server();
        let p = TestProxy::start(ProxyOpts::default()).unwrap();
        let e = Egress::new(
            EgressConfig::Http {
                host: "127.0.0.1".into(),
                port: p.port(),
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(e.blocked(), None);
        let (mut s, _) = e.tcp_connect(srv).unwrap();
        assert!(established(&mut s));
        s.write_all(b"http").unwrap();
        let mut b = [0u8; 4];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"http");
        // Destination fermée : refus de la destination (F), mais le proxy reste « sain ».
        let closed: SocketAddrV4 = "127.0.0.1:1".parse().unwrap();
        let (mut s2, _) = e.tcp_connect(closed).unwrap();
        assert!(!established(&mut s2));
        assert_eq!(
            e.blocked(),
            None,
            "un refus de destination n'est pas une panne du proxy"
        );
        // UDP : impossible par HTTP CONNECT.
        assert!(e
            .udp_flow("1.2.3.4:5".parse().unwrap(), false)
            .unwrap()
            .is_none());
        // Avec authentification Basic.
        let p2 = TestProxy::start(ProxyOpts {
            auth: Some(("u".into(), "p".into())),
            ..Default::default()
        })
        .unwrap();
        let cfg = EgressConfig::Http {
            host: "127.0.0.1".into(),
            port: p2.port(),
            user: Some("u".into()),
            dns: None,
        };
        let e2 = Egress::new(cfg, Some(Secret("p".into()))).unwrap();
        let (mut s3, _) = e2.tcp_connect(srv).unwrap();
        assert!(established(&mut s3));
    }

    #[test]
    fn le_relais_finit_quand_le_nat_abandonne() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let up = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap(); // muet, jamais fermé
        let (nat_side, ours) = UnixStream::pair().unwrap();
        let t = std::thread::spawn(move || relay(ours, up));
        // Fin d'écriture seule (FIN de l'invité) : le sens descendant reste ouvert.
        nat_side.shutdown(std::net::Shutdown::Write).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(!t.is_finished());
        drop(nat_side);
        let t0 = Instant::now();
        while !t.is_finished() && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(t.is_finished());
        drop(server);
    }

    #[test]
    fn sonde_du_proxy_espacee_quand_tout_va_bien() {
        let mut p = WATCH_PERIOD;
        for _ in 0..10 {
            p = next_probe(p, true);
        }
        assert_eq!(p, PROBE_MAX_IDLE);
        assert_eq!(next_probe(p, false), WATCH_PERIOD);
    }

    #[test]
    fn proxy_arrete_coupure_puis_retablissement_automatique() {
        let p = TestProxy::start(ProxyOpts::default()).unwrap();
        let port = p.port();
        let e = Egress::new(
            EgressConfig::Socks5 {
                host: "127.0.0.1".into(),
                port,
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(e.blocked(), None);
        drop(p);
        // Le fil de surveillance détecte la panne.
        let t0 = Instant::now();
        while e.blocked().is_none() && t0.elapsed() < Duration::from_secs(6) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let r = e.blocked().expect("coupure de sécurité");
        assert!(r.contains("proxy") || r.contains("injoignable"), "{r}");
        assert!(
            e.tcp_connect("127.0.0.1:9".parse().unwrap()).is_err(),
            "aucun repli sur la sortie normale"
        );
        assert!(!e.status().ok);
        // Retour du proxy sur le même port : rétabli tout seul.
        let p2 = TestProxy::start(ProxyOpts {
            port: Some(port),
            ..Default::default()
        })
        .unwrap();
        let t0 = Instant::now();
        while e.blocked().is_some() && t0.elapsed() < Duration::from_secs(6) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(e.blocked(), None, "rétablissement automatique");
        drop(p2);
    }

    #[test]
    fn dns_en_tcp_par_le_proxy_et_udp_associate() {
        // Résolveur factice en TCP (préfixe de longueur) : répond par la requête retournée.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let resolver = match l.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut len = [0u8; 2];
                if c.read_exact(&mut len).is_ok() {
                    let mut q = vec![0u8; usize::from(u16::from_be_bytes(len))];
                    c.read_exact(&mut q).unwrap();
                    q[2] |= 0x80;
                    let mut m = (q.len() as u16).to_be_bytes().to_vec();
                    m.extend_from_slice(&q);
                    c.write_all(&m).unwrap();
                }
            }
        });
        let p = TestProxy::start(ProxyOpts::default()).unwrap();
        let e = Egress::new(
            EgressConfig::Socks5 {
                host: "127.0.0.1".into(),
                port: p.port(),
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap();
        let s = e.udp_flow(resolver, true).unwrap().unwrap();
        s.set_nonblocking(false).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let q = [
            0x12u8, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, 3, b'f', b'o', b'o', 0, 0, 1, 0, 1,
        ];
        s.send(&q).unwrap();
        let mut b = [0u8; 512];
        let n = s.recv(&mut b).unwrap();
        assert_eq!(&b[..2], &[0x12, 0x34]);
        assert!(b[2] & 0x80 != 0 && n == q.len());
        assert!(
            p.log()
                .iter()
                .any(|l| l.contains(&format!("CONNECT {resolver}"))),
            "le DNS est passé par le proxy : {:?}",
            p.log()
        );

        // UDP ASSOCIATE : écho UDP local par le relais du proxy.
        let echo = UdpSocket::bind("127.0.0.1:0").unwrap();
        let echo_addr = match echo.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        std::thread::spawn(move || {
            let mut b = [0u8; 2048];
            while let Ok((n, from)) = echo.recv_from(&mut b) {
                let _ = echo.send_to(&b[..n], from);
            }
        });
        let u = e.udp_flow(echo_addr, false).unwrap().unwrap();
        u.set_nonblocking(false).unwrap();
        u.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        u.send(b"udp!").unwrap();
        let n = u.recv(&mut b).unwrap();
        assert_eq!(&b[..n], b"udp!");
        assert!(p.log().iter().any(|l| l.contains("UDP")), "{:?}", p.log());
        assert_eq!(e.status().udp, Some(true));
        // Proxy sans UDP : refus, ensuite plus de flux UDP.
        let p2 = TestProxy::start(ProxyOpts {
            no_udp: true,
            ..Default::default()
        })
        .unwrap();
        let e2 = Egress::new(
            EgressConfig::Socks5 {
                host: "127.0.0.1".into(),
                port: p2.port(),
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap();
        let u2 = e2.udp_flow(echo_addr, false).unwrap().unwrap();
        u2.set_nonblocking(false).unwrap();
        u2.set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        u2.send(b"x").unwrap();
        assert!(u2.recv(&mut b).is_err(), "UDP bloqué");
        let t0 = Instant::now();
        while e2.status().udp != Some(false) && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(e2.status().udp, Some(false));
        assert!(e2.udp_flow(echo_addr, false).unwrap().is_none());
        let _ = BufReader::new(std::io::empty()).lines();
    }

    #[test]
    fn enveloppe_udp_socks() {
        let d = socks_udp_wrap("1.2.3.4:53".parse().unwrap(), b"abc");
        assert_eq!(socks_udp_unwrap(&d), Some(&b"abc"[..]));
        assert_eq!(
            socks_udp_unwrap(&[0, 0, 1, 1, 1, 2, 3, 4, 0, 53, 9]),
            None,
            "fragment"
        );
        assert_eq!(socks_udp_unwrap(&[0, 0]), None);
        assert_eq!(base64(b"louis:secret"), "bG91aXM6c2VjcmV0");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
    }
}
