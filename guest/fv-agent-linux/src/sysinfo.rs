//! Informations de l'invité Linux : distribution, noyau, nom d'hôte, cartes réseau.

use std::ffi::CStr;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};

use fv_agent_proto::{GuestInfo, NetInterface};

/// Champs utiles de `/etc/os-release`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OsRelease {
    pub pretty_name: String,
    pub id: String,
    pub version_id: String,
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    let v = v
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(v);
    v.to_string()
}

pub fn parse_os_release(text: &str) -> OsRelease {
    let mut r = OsRelease::default();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "PRETTY_NAME" => r.pretty_name = unquote(v),
            "ID" => r.id = unquote(v),
            "VERSION_ID" => r.version_id = unquote(v),
            _ => {}
        }
    }
    r
}

pub fn os_release() -> OsRelease {
    let text = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    parse_os_release(&text)
}

fn uname_field(f: impl Fn(&libc::utsname) -> &[libc::c_char]) -> String {
    // SAFETY: `utsname` est une structure de tableaux d'octets, `uname` la remplit.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return String::new();
    }
    let field = f(&u);
    // SAFETY: les champs de `utsname` sont des chaînes C terminées par 0.
    unsafe { CStr::from_ptr(field.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub fn kernel() -> String {
    uname_field(|u| &u.release)
}

pub fn arch() -> String {
    uname_field(|u| &u.machine)
}

pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| uname_field(|u| &u.nodename))
}

/// Secondes depuis le démarrage (`/proc/uptime`).
pub fn uptime_s() -> u64 {
    parse_uptime(&fs::read_to_string("/proc/uptime").unwrap_or_default())
}

pub fn parse_uptime(text: &str) -> u64 {
    text.split_whitespace()
        .next()
        .and_then(|v| v.split('.').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Mémoire résidente de l'agent en Kio (`VmRSS` de `/proc/self/status`).
pub fn rss_kib() -> u64 {
    parse_vmrss(&fs::read_to_string("/proc/self/status").unwrap_or_default())
}

pub fn parse_vmrss(text: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Utilisateur propriétaire du processus (toujours root pour le service).
pub fn user_name() -> String {
    // SAFETY: getuid n'échoue pas.
    let uid = unsafe { libc::getuid() };
    if uid == 0 {
        "root".into()
    } else {
        name_of_uid(&fs::read_to_string("/etc/passwd").unwrap_or_default(), uid)
            .unwrap_or_else(|| format!("uid{uid}"))
    }
}

/// Nom du compte `uid` d'après le contenu de `/etc/passwd`.
pub fn name_of_uid(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.get(2)?.parse::<u32>().ok()? == uid).then(|| f[0].to_string())
    })
}

/// Cartes réseau (hors bouclage), adresses IPv4 et IPv6 (hors adresses de lien pour IPv4),
/// triées par nom. `getifaddrs` fournit les adresses ; l'adresse MAC vient de `/sys/class/net`.
pub fn interfaces() -> Vec<NetInterface> {
    let mut map: std::collections::BTreeMap<String, NetInterface> = Default::default();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` reçoit une liste chaînée allouée par la libc, libérée par `freeifaddrs`.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` désigne un élément valide de la liste jusqu'à `freeifaddrs`.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        // SAFETY: `ifa_name` est une chaîne C valide.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        if ifa.ifa_flags & (libc::IFF_LOOPBACK as libc::c_uint) != 0 {
            continue;
        }
        let entry = map.entry(name.clone()).or_insert_with(|| NetInterface {
            mac: read_mac(&name),
            name,
            up: false,
            ipv4: Vec::new(),
            ipv6: Vec::new(),
        });
        entry.up = ifa.ifa_flags & (libc::IFF_UP as libc::c_uint) != 0;
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` non nul pointe une `sockaddr` dont `sa_family` dit la variante.
        let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
        if family == libc::AF_INET {
            let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            entry.ipv4.push(ip.to_string());
        } else if family == libc::AF_INET6 {
            let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
            entry
                .ipv6
                .push(Ipv6Addr::from(sin6.sin6_addr.s6_addr).to_string());
        }
    }
    // SAFETY: `head` vient de `getifaddrs` et n'est plus utilisé.
    unsafe { libc::freeifaddrs(head) };
    map.into_values().collect()
}

fn read_mac(name: &str) -> String {
    if name.contains('/') {
        return String::new();
    }
    fs::read_to_string(format!("/sys/class/net/{name}/address"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn guest_info() -> GuestInfo {
    let os = os_release();
    GuestInfo {
        os: "linux".into(),
        distro: os.pretty_name,
        distro_id: os.id,
        kernel: kernel(),
        arch: arch(),
        hostname: hostname(),
        uptime_s: uptime_s(),
        agent_rss_kib: rss_kib(),
        interfaces: interfaces(),
        session: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nom_du_compte_d_apres_passwd() {
        let p = "root:x:0:0:root:/root:/bin/bash\nlouis:x:1000:1000:Louis,,,:/home/louis:/bin/bash\n# x\n";
        assert_eq!(name_of_uid(p, 1000).as_deref(), Some("louis"));
        assert_eq!(name_of_uid(p, 0).as_deref(), Some("root"));
        assert_eq!(name_of_uid(p, 4242), None);
    }

    #[test]
    fn os_release_guillemets_et_commentaires() {
        let r = parse_os_release(
            "# commentaire\nPRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nNAME=\"Debian\"\nID=debian\nVERSION_ID='13'\n",
        );
        assert_eq!(r.pretty_name, "Debian GNU/Linux 13 (trixie)");
        assert_eq!(r.id, "debian");
        assert_eq!(r.version_id, "13");
        assert_eq!(parse_os_release(""), OsRelease::default());
    }

    #[test]
    fn uptime_et_rss() {
        assert_eq!(parse_uptime("1234.56 9999.00\n"), 1234);
        assert_eq!(parse_uptime("n'importe quoi"), 0);
        assert_eq!(parse_vmrss("Name:\tx\nVmRSS:\t    1532 kB\n"), 1532);
        assert_eq!(parse_vmrss(""), 0);
    }

    #[test]
    fn les_interfaces_sont_lisibles_et_sans_bouclage() {
        for i in interfaces() {
            assert!(!i.name.is_empty());
            assert!(i.name != "lo");
        }
        assert!(!hostname().is_empty());
        assert!(!arch().is_empty());
    }
}
