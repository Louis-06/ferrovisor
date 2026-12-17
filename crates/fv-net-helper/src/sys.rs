//! Accès au système : vmnet par le shim C (`csrc/shim.c`), interfaces du Mac (`getifaddrs`),
//! implémentation de [`LinkBackend`]. Seul module avec du code `unsafe` (avec `bpf.rs`).

use std::ffi::{c_char, c_int, CStr, CString};
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::RawFd;

use fv_net_proto::policy::{valid_interface_name, IfaceClass, LocalNet};
use fv_net_proto::Backend;

use crate::bpf::BpfLink;
use crate::link::{Link, LinkBackend, LinkMeta, Opened};

#[repr(C)]
struct Fvv {
    _private: [u8; 0],
}

const STR: usize = 64;

extern "C" {
    fn fvv_open(
        mode: c_int,
        iface: *const c_char,
        start: *const c_char,
        end: *const c_char,
        mask: *const c_char,
        timeout_s: c_int,
        out: *mut *mut Fvv,
        mac: *mut c_char,
        mtu: *mut u32,
        max_pkt: *mut u32,
        start_out: *mut c_char,
        end_out: *mut c_char,
        mask_out: *mut c_char,
    ) -> c_int;
    fn fvv_wake_fd(v: *mut Fvv) -> c_int;
    fn fvv_drain(v: *mut Fvv);
    fn fvv_read(v: *mut Fvv, buf: *mut u8, cap: usize, len: *mut usize) -> c_int;
    fn fvv_write(v: *mut Fvv, buf: *const u8, len: usize) -> c_int;
    fn fvv_close(v: *mut Fvv);
    fn fvv_iface_class(name: *const c_char) -> c_int;
    fn fvv_iface_mac(name: *const c_char, mac: *mut u8) -> c_int;
}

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

/// Interface vmnet ouverte (le shim gère la file d'événements et le tube de réveil).
pub struct VmnetLink {
    raw: *mut Fvv,
    max_packet: usize,
}

// SAFETY: l'objet n'est utilisé que par un fil à la fois (le fil de relais) ; vmnet accepte les
// appels depuis n'importe quel fil.
unsafe impl Send for VmnetLink {}

impl Drop for VmnetLink {
    fn drop(&mut self) {
        // SAFETY: `raw` vient de fvv_open et n'est refermé qu'ici.
        unsafe { fvv_close(self.raw) };
    }
}

fn cstr(buf: &[c_char]) -> String {
    // SAFETY: le shim écrit toujours une chaîne terminée par un zéro dans ces tampons.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn opt(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

impl VmnetLink {
    /// `mode` 0 : pont sur `iface` ; 1 : hôte seul (avec `range` = adresses de début, de fin, masque).
    fn open(
        mode: c_int,
        iface: Option<&str>,
        range: Option<(String, String, String)>,
    ) -> Result<Opened, String> {
        let ifc = iface.map(|i| CString::new(i).unwrap());
        let (s, e, m) = match &range {
            Some((s, e, m)) => (
                Some(CString::new(s.as_str()).unwrap()),
                Some(CString::new(e.as_str()).unwrap()),
                Some(CString::new(m.as_str()).unwrap()),
            ),
            None => (None, None, None),
        };
        let mut out: *mut Fvv = std::ptr::null_mut();
        let mut mac = [0 as c_char; STR];
        let (mut so, mut eo, mut mo) = ([0 as c_char; STR], [0 as c_char; STR], [0 as c_char; STR]);
        let (mut mtu, mut maxp) = (0u32, 0u32);
        let p = |c: &Option<CString>| c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        // SAFETY: tous les pointeurs viennent de tampons locaux valides ; le shim écrit des
        // chaînes terminées dans les tampons de STR octets.
        let rc = unsafe {
            fvv_open(
                mode,
                p(&ifc),
                p(&s),
                p(&e),
                p(&m),
                10,
                &mut out,
                mac.as_mut_ptr(),
                &mut mtu,
                &mut maxp,
                so.as_mut_ptr(),
                eo.as_mut_ptr(),
                mo.as_mut_ptr(),
            )
        };
        if rc != 1000 || out.is_null() {
            return Err(vmnet_error(rc));
        }
        // Un MTU nul ou une taille de paquet absurde : valeurs prudentes d'Ethernet.
        let max_packet = if (1500..=65_536).contains(&maxp) {
            maxp
        } else {
            1518
        };
        let link = VmnetLink {
            raw: out,
            max_packet: max_packet as usize,
        };
        let meta = LinkMeta {
            backend: Backend::Vmnet,
            mac: cstr(&mac),
            mtu: if mtu == 0 { 1500 } else { mtu },
            max_packet,
            start_address: opt(cstr(&so)),
            end_address: opt(cstr(&eo)),
            subnet_mask: opt(cstr(&mo)),
        };
        Ok((Box::new(link), meta))
    }
}

impl Link for VmnetLink {
    fn wake_fd(&self) -> RawFd {
        // SAFETY: `raw` valide tant que `self` existe.
        unsafe { fvv_wake_fd(self.raw) }
    }

    fn drain_wake(&mut self) {
        // SAFETY: idem.
        unsafe { fvv_drain(self.raw) };
    }

    fn max_packet(&self) -> usize {
        self.max_packet
    }

    fn read_frame(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let mut len = 0usize;
        // SAFETY: tampon valide de `buf.len()` octets ; `len` local.
        let r = unsafe { fvv_read(self.raw, buf.as_mut_ptr(), buf.len(), &mut len) };
        match r {
            1 => Ok(Some(len.min(buf.len()))),
            0 => Ok(None),
            // « buffer exhausted » ou « trop de paquets » : transitoire
            r if r == -1007 || r == -1008 => Ok(None),
            r => Err(io::Error::other(vmnet_error(-r))),
        }
    }

    fn write_frame(&mut self, frame: &[u8]) -> io::Result<bool> {
        // SAFETY: tampon valide en lecture.
        let r = unsafe { fvv_write(self.raw, frame.as_ptr(), frame.len()) };
        match r {
            1 => Ok(true),
            0 => Ok(false),
            r if r == -1006 || r == -1007 || r == -1008 => Ok(false),
            r => Err(io::Error::other(vmnet_error(-r))),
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

pub fn class_of(name: &str) -> IfaceClass {
    let Ok(c) = CString::new(name) else {
        return IfaceClass::Missing;
    };
    // SAFETY: chaîne C valide.
    match unsafe { fvv_iface_class(c.as_ptr()) } {
        1 => IfaceClass::Ethernet,
        2 => IfaceClass::Wifi,
        0 => IfaceClass::Other,
        _ => IfaceClass::Missing,
    }
}

fn mac_of(name: &str) -> Option<String> {
    let c = CString::new(name).ok()?;
    let mut m = [0u8; 6];
    // SAFETY: tampon de 6 octets.
    (unsafe { fvv_iface_mac(c.as_ptr(), m.as_mut_ptr()) } == 0).then(|| {
        m.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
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
        VmnetLink::open(0, Some(iface), None)
    }

    fn open_bpf(&self, iface: &str) -> Result<Opened, String> {
        let link = BpfLink::open(iface, 1518)?;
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
        let range = subnet.map(|b| {
            (
                format!("{}.{}.{}.1", b[0], b[1], b[2]),
                format!("{}.{}.{}.254", b[0], b[1], b[2]),
                "255.255.255.0".to_string(),
            )
        });
        VmnetLink::open(1, None, range)
    }
}
