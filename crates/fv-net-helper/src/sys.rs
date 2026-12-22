//! Accès au système : vmnet (module `vmnet`, en Rust pur depuis l'étape 19i), interfaces du Mac
//! (`getifaddrs`), implémentation de [`LinkBackend`].

use std::ffi::{c_char, c_int, CStr};
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::RawFd;

use fv_net_proto::policy::{valid_interface_name, IfaceClass, LocalNet};
use fv_net_proto::Backend;

use crate::bpf::BpfLink;
use crate::link::{Link, LinkBackend, LinkMeta, Opened};
use crate::vmnet::{Mode, Session};

/// Texte d'un code `vmnet_return_t`.
pub fn vmnet_error(code: i32) -> String {
    let t = match code {
        1001 => "échec général (VMNET_FAILURE) : sans le droit d'utiliser vmnet, macOS répond 1001",
        1002 => "mémoire insuffisante",
        1003 => "argument invalide",
        1004 => "configuration incomplète",
        1005 => "accès refusé (VMNET_INVALID_ACCESS)",
        1006 => "paquet trop grand",
        1007 => "tampon épuisé",
        1008 => "trop de paquets",
        1009 => "service de partage occupé",
        1010 => "non autorisé (VMNET_NOT_AUTHORIZED)",
        -1 => "ressources insuffisantes",
        -2 => "pas de réponse de vmnet dans le délai",
        -3 => "démarrage refusé immédiatement",
        _ => "code inconnu",
    };
    format!("vmnet : {t} (code {code})")
}

/// Interface vmnet ouverte (la session gère la file d'événements et le tube de réveil).
pub struct VmnetLink {
    session: Session,
    max_packet: usize,
}

/// Délai d'attente de la réponse de vmnet au démarrage.
const START_TIMEOUT_S: u64 = 10;

fn opt(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

impl VmnetLink {
    fn open(mode: Mode) -> Result<Opened, String> {
        let (session, info) = Session::open(&mode, START_TIMEOUT_S).map_err(vmnet_error)?;
        // Un MTU nul ou une taille de paquet absurde : valeurs prudentes d'Ethernet.
        let max_packet = if (1500..=65_536).contains(&info.max_packet) {
            info.max_packet
        } else {
            1518
        };
        let link = VmnetLink {
            session,
            max_packet: max_packet as usize,
        };
        let meta = LinkMeta {
            backend: Backend::Vmnet,
            mac: info.mac,
            mtu: if info.mtu == 0 { 1500 } else { info.mtu },
            max_packet,
            start_address: opt(info.start),
            end_address: opt(info.end),
            subnet_mask: opt(info.mask),
        };
        Ok((Box::new(link), meta))
    }
}

impl Link for VmnetLink {
    fn wake_fd(&self) -> RawFd {
        self.session.wake_fd()
    }

    fn drain_wake(&mut self) {
        self.session.drain();
    }

    fn max_packet(&self) -> usize {
        self.max_packet
    }

    fn read_frame(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        match self.session.read(buf) {
            Ok(n) => Ok(n),
            // « buffer exhausted » ou « trop de paquets » : transitoire
            Err(1007) | Err(1008) => Ok(None),
            Err(c) => Err(io::Error::other(vmnet_error(c))),
        }
    }

    fn write_frame(&mut self, frame: &[u8]) -> io::Result<bool> {
        match self.session.write(frame) {
            Ok(b) => Ok(b),
            Err(1006) | Err(1007) | Err(1008) => Ok(false),
            Err(c) => Err(io::Error::other(vmnet_error(c))),
        }
    }
}

/// Adresses IPv4 et préfixes des interfaces du Mac.
fn getifaddrs_v4() -> Vec<LocalNet> {
    let mut v = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: liste allouée par le système, parcourue puis libérée ; aucun pointeur n'en sort.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return v;
        }
        let mut p = head;
        while !p.is_null() {
            let a = &*p;
            p = a.ifa_next;
            if a.ifa_addr.is_null() || a.ifa_netmask.is_null() {
                continue;
            }
            if i32::from((*a.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            let ip = &*(a.ifa_addr as *const libc::sockaddr_in);
            let mk = &*(a.ifa_netmask as *const libc::sockaddr_in);
            let addr = Ipv4Addr::from(ip.sin_addr.s_addr.to_ne_bytes());
            let mask = u32::from_ne_bytes(mk.sin_addr.s_addr.to_ne_bytes());
            let prefix = u32::from_be(mask).leading_ones() as u8;
            v.push((addr, prefix));
        }
        libc::freeifaddrs(head);
    }
    v
}

fn ifnames() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: voir `getifaddrs_v4`.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return v;
        }
        let mut p = head;
        while !p.is_null() {
            let a = &*p;
            p = a.ifa_next;
            let name = CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned();
            if !v.contains(&name) {
                v.push(name);
            }
        }
        libc::freeifaddrs(head);
    }
    v
}

/// `struct ifmediareq` de macOS (alignement 4 : 44 octets).
#[repr(C, packed(4))]
struct IfMediaReq {
    name: [c_char; libc::IFNAMSIZ],
    current: c_int,
    mask: c_int,
    status: c_int,
    active: c_int,
    count: c_int,
    ulist: *mut c_int,
}

/// `SIOCGIFMEDIA` = `_IOWR('i', 56, struct ifmediareq)`.
const SIOCGIFMEDIA: libc::c_ulong = 0xc000_0000
    | ((std::mem::size_of::<IfMediaReq>() as libc::c_ulong & 0x1fff) << 16)
    | ((b'i' as libc::c_ulong) << 8)
    | 56;
/// `IFM_NMASK`, `IFM_IEEE80211` (net/if_media.h) et `IFT_ETHER` (net/if_types.h).
const IFM_NMASK: c_int = 0xe0;
const IFM_IEEE80211: c_int = 0x80;
const IFT_ETHER: u8 = 6;

/// Parcourt les entrées `AF_LINK` de l'interface `name` : `None` si elle n'existe pas ; sinon
/// `(est Ethernet, adresse MAC de 6 octets si elle en a une)`.
fn link_info(name: &str) -> Option<(bool, Option<[u8; 6]>)> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    let mut found = false;
    let mut ether = false;
    let mut mac = None;
    // SAFETY: liste allouée par le système, parcourue puis libérée ; aucun pointeur n'en sort.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return None;
        }
        let mut p = head;
        while !p.is_null() {
            let a = &*p;
            p = a.ifa_next;
            if CStr::from_ptr(a.ifa_name).to_bytes() != name.as_bytes() {
                continue;
            }
            found = true;
            if a.ifa_addr.is_null() || i32::from((*a.ifa_addr).sa_family) != libc::AF_LINK {
                continue;
            }
            let d = a.ifa_addr as *const libc::sockaddr_dl;
            if (*d).sdl_type == IFT_ETHER {
                ether = true;
            }
            if (*d).sdl_alen == 6 {
                // LLADDR(d) : l'adresse suit le nom dans `sdl_data`.
                let base = std::ptr::addr_of!((*d).sdl_data) as *const u8;
                let mut m = [0u8; 6];
                std::ptr::copy_nonoverlapping(base.add((*d).sdl_nlen as usize), m.as_mut_ptr(), 6);
                mac = Some(m);
            }
        }
        libc::freeifaddrs(head);
    }
    found.then_some((ether, mac))
}

/// Classe d'une interface : absente, pas Ethernet (boucle locale, tunnel, pont…), Ethernet filaire
/// ou Wi-Fi. Lecture seule (`getifaddrs` + `SIOCGIFMEDIA`), sans privilège.
pub fn class_of(name: &str) -> IfaceClass {
    let Some((ether, _)) = link_info(name) else {
        return IfaceClass::Missing;
    };
    if !ether {
        return IfaceClass::Other;
    }
    if name.len() >= libc::IFNAMSIZ || name.contains('\0') {
        return IfaceClass::Ethernet;
    }
    // SAFETY: socket local fermé avant de sortir ; la structure est entièrement initialisée à zéro
    // et le nom tient dans son tampon (vérifié ci-dessus).
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if s < 0 {
            return IfaceClass::Ethernet;
        }
        let mut req: IfMediaReq = std::mem::zeroed();
        for (i, b) in name.bytes().enumerate() {
            req.name[i] = b as c_char;
        }
        let mut cls = IfaceClass::Ethernet;
        if libc::ioctl(s, SIOCGIFMEDIA, &mut req as *mut IfMediaReq) == 0 {
            let (cur, act) = (req.current, req.active);
            if cur & IFM_NMASK == IFM_IEEE80211 || act & IFM_NMASK == IFM_IEEE80211 {
                cls = IfaceClass::Wifi;
            }
        }
        libc::close(s);
        cls
    }
}

fn mac_of(name: &str) -> Option<String> {
    let (_, m) = link_info(name)?;
    m.map(|m| {
        m.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
    })
}

/// Plage donnée à vmnet en mode hôte seul : `.1` à `.254`, masque 255.255.255.0.
fn host_range(subnet: Option<[u8; 3]>) -> Option<(String, String, String)> {
    subnet.map(|b| {
        (
            format!("{}.{}.{}.1", b[0], b[1], b[2]),
            format!("{}.{}.{}.254", b[0], b[1], b[2]),
            "255.255.255.0".to_string(),
        )
    })
}

/// Accès réel : vmnet et BPF.
pub struct SystemBackend;

impl LinkBackend for SystemBackend {
    fn interfaces(&self) -> Vec<(String, IfaceClass)> {
        let mut v: Vec<(String, IfaceClass)> = ifnames()
            .into_iter()
            .filter(|n| valid_interface_name(n))
            .map(|n| {
                let c = class_of(&n);
                (n, c)
            })
            .collect();
        v.sort_by_key(|(n, _)| (n.len(), n.clone()));
        v
    }

    fn iface_class(&self, name: &str) -> IfaceClass {
        class_of(name)
    }

    fn local_nets(&self) -> Vec<LocalNet> {
        getifaddrs_v4()
    }

    fn open_vmnet_bridge(&self, iface: &str) -> Result<Opened, String> {
        VmnetLink::open(Mode::Bridged {
            iface: iface.to_string(),
        })
    }

    fn open_bpf(&self, iface: &str) -> Result<Opened, String> {
        let link = BpfLink::open(iface, link_info(iface).and_then(|(_, mac)| mac), 1518)?;
        let meta = LinkMeta {
            backend: Backend::Bpf,
            mac: mac_of(iface).unwrap_or_default(),
            mtu: 1500,
            max_packet: 1518,
            start_address: None,
            end_address: None,
            subnet_mask: None,
        };
        Ok((Box::new(link), meta))
    }

    fn open_host_only(&self, subnet: Option<[u8; 3]>) -> Result<Opened, String> {
        VmnetLink::open(Mode::HostOnly {
            range: host_range(subnet),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plage_hote_seul() {
        assert_eq!(host_range(None), None);
        assert_eq!(
            host_range(Some([192, 0, 2])),
            Some((
                "192.0.2.1".to_string(),
                "192.0.2.254".to_string(),
                "255.255.255.0".to_string()
            ))
        );
    }

    #[test]
    fn textes_d_erreur_vmnet() {
        assert!(vmnet_error(1001).contains("1001"));
        assert!(vmnet_error(1010).contains("non autorisé"));
        assert!(vmnet_error(-2).contains("délai"));
        assert!(vmnet_error(-3).contains("refusé"));
        assert!(vmnet_error(42).contains("code inconnu"));
    }

    #[test]
    fn classes_d_interface() {
        assert_eq!(class_of("lo0"), IfaceClass::Other);
        assert_eq!(class_of("interface-inexistante0"), IfaceClass::Missing);
        assert_eq!(class_of(""), IfaceClass::Missing);
        assert_eq!(class_of("a\0b"), IfaceClass::Missing);
        // La liste ne contient que des noms valides, jamais la boucle locale.
        let l = SystemBackend.interfaces();
        assert!(l.iter().all(|(n, _)| valid_interface_name(n)));
    }

    #[test]
    fn adresse_mac() {
        assert_eq!(mac_of("interface-inexistante0"), None);
        assert_eq!(mac_of("lo0"), None);
        // Toute interface Ethernet du Mac a une adresse de six octets bien écrite.
        for (n, c) in SystemBackend.interfaces() {
            if matches!(c, IfaceClass::Ethernet | IfaceClass::Wifi) {
                if let Some(m) = mac_of(&n) {
                    assert_eq!(m.split(':').count(), 6, "{n} : {m}");
                }
            }
        }
    }

    #[test]
    fn ioctl_media_correct() {
        // Valeurs relevées dans les en-têtes du SDK (sizeof = 44, SIOCGIFMEDIA = 0xc02c6938).
        assert_eq!(std::mem::size_of::<IfMediaReq>(), 44);
        assert_eq!(SIOCGIFMEDIA, 0xc02c_6938);
    }
}
