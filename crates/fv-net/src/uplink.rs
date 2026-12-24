//! Réseaux reliés à une interface réelle du Mac (étape 15e) : **Pont** (Wi-Fi, Ethernet, Ethernet
//! USB) et **Hôte seul**. L'ouverture de l'interface exige un privilège (vmnet, BPF) : elle est
//! confiée à l'assistant `fv-net-helper` (démon root, voir `docs/phase-15e.md`), qui passe à
//! `fv-netd` un socket `SOCK_DGRAM` (une trame par datagramme). Ce module décrit le fournisseur
//! de cette interface (remplaçable dans les tests), l'état exposé, et la liste en lecture seule
//! des interfaces physiques (nom lisible, « Ethernet USB »).

use std::os::unix::net::UnixDatagram;

use fv_net_proto::client::{probe, ClientError, HelperClient};
use fv_net_proto::LinkInfo;
use serde::{Deserialize, Serialize};

use crate::def::{NetKind, NetworkDef};
use crate::egress::list_interfaces;

/// Ce qu'on demande à l'assistant pour un réseau.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UplinkSpec {
    pub kind: NetKind,
    /// Pont : interface physique.
    pub interface: Option<String>,
    /// Hôte seul : `a.b.c.0/24` ou absent.
    pub subnet: Option<String>,
    pub bpf_fallback: bool,
    /// Nom du réseau (étiquette de journal de l'assistant).
    pub label: String,
}

impl UplinkSpec {
    pub fn of(def: &NetworkDef) -> Self {
        Self {
            kind: def.kind,
            interface: def.interface.clone(),
            subnet: (!def.subnet.is_empty()).then(|| def.subnet.clone()),
            bpf_fallback: def.bpf_fallback,
            label: def.name.clone(),
        }
    }
}

/// Interface ouverte : le bout du socket de données et la description donnée par l'assistant.
#[derive(Debug)]
pub struct Uplink {
    pub sock: UnixDatagram,
    pub info: LinkInfo,
}

/// Fournit les interfaces privilégiées. Production : l'assistant système ; tests : un faux.
pub trait UplinkProvider: Send + Sync {
    fn open(&self, spec: &UplinkSpec) -> Result<Uplink, String>;
}

/// L'assistant réseau installé (`fv-net-helper`).
pub struct HelperUplinks;

/// État de l'assistant installé (lecture seule : un `hello`).
pub use fv_net_proto::client::HelperState;
pub fn helper_state() -> HelperState {
    let netd = crate::client::daemon_binary()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| fv_net_proto::codeid::cdhash_of_macho(&b).ok());
    probe(netd)
}

/// Phrase d'erreur quand l'assistant n'est pas là : dit quoi faire.
pub fn helper_unavailable(why: &str) -> String {
    let st = helper_state();
    format!(
        "{} : {why}. Installation : « Installer l'assistant réseau… » (fenêtre Réseaux de l'app) \
         ou `fvctl net-helper install-command`",
        st.describe()
    )
}

impl UplinkProvider for HelperUplinks {
    fn open(&self, spec: &UplinkSpec) -> Result<Uplink, String> {
        let c = HelperClient::system();
        let r = match spec.kind {
            NetKind::Bridge => c.open_bridge(
                spec.interface.as_deref().unwrap_or(""),
                spec.bpf_fallback,
                &spec.label,
            ),
            NetKind::HostOnly => c.open_host_only(spec.subnet.as_deref(), &spec.label),
            k => {
                return Err(format!(
                    "réseau {} : pas d'interface privilégiée",
                    k.label()
                ))
            }
        };
        match r {
            Ok(o) => Ok(Uplink {
                sock: o.sock,
                info: o.info,
            }),
            Err(e @ (ClientError::Unreachable(_) | ClientError::Untrusted(_))) => {
                Err(helper_unavailable(&e.to_string()))
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// État d'un réseau en pont ou hôte seul, vu de l'extérieur.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UplinkStatus {
    pub connected: bool,
    /// Interface physique (pont) ; absent pour l'hôte seul.
    #[serde(default)]
    pub interface: Option<String>,
    /// `vmnet` ou `BPF`.
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub mtu: u32,
    /// Hôte seul : plage donnée par vmnet.
    #[serde(default)]
    pub start_address: Option<String>,
    #[serde(default)]
    pub end_address: Option<String>,
    #[serde(default)]
    pub subnet_mask: Option<String>,
    /// Raison quand ce n'est pas connecté (assistant absent, déconnecté…), vide sinon.
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub rx_frames: u64,
    #[serde(default)]
    pub tx_frames: u64,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub dropped: u64,
}

// ---- Interfaces physiques (lecture seule) ------------------------------------------------------

/// Interface physique du Mac utilisable pour un pont.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeIface {
    pub name: String,
    /// Nom lisible (« Wi-Fi (en0) », « USB 10/100/1000 LAN (en7) »).
    pub label: String,
    /// `wifi` ou `ethernet`.
    pub kind: String,
    /// Adaptateur USB (IOKit : l'interface a un `IOUSBHostDevice` parmi ses parents ; sinon le nom
    /// matériel annonce « USB »).
    pub usb: bool,
    pub up: bool,
    pub addrs: Vec<std::net::Ipv4Addr>,
    /// Porte la route par défaut du Mac : un pont dessus est déconseillé (voir la doc).
    pub is_default: bool,
}

/// Interfaces Ethernet et Wi-Fi physiques (`enN`) : noms lisibles par `networksetup
/// -listallhardwareports`, USB par IOKit. Lecture seule.
pub fn bridgeable_interfaces() -> Vec<BridgeIface> {
    let usb = usb_interfaces();
    let mut v: Vec<BridgeIface> = list_interfaces()
        .into_iter()
        .filter(|i| fv_net_proto::policy::valid_interface_name(&i.name))
        .filter(|i| i.kind == "wifi" || i.kind == "ethernet")
        .map(|i| {
            let is_usb = usb.contains(&i.name) || i.label.to_lowercase().contains("usb");
            BridgeIface {
                usb: is_usb,
                name: i.name,
                label: i.label,
                kind: i.kind,
                up: i.up,
                addrs: i.addrs,
                is_default: i.is_default,
            }
        })
        .collect();
    v.sort_by_key(|i| (!i.usb, i.name.len(), i.name.clone()));
    v
}

pub use iokit::usb_interfaces;

mod iokit {
    use std::ffi::{c_char, c_void, CStr, CString};

    type IoObject = u32;
    type CfRef = *const c_void;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            master: u32,
            matching: *mut c_void,
            it: *mut IoObject,
        ) -> i32;
        fn IOIteratorNext(iterator: IoObject) -> IoObject;
        fn IOObjectRelease(object: IoObject) -> i32;
        fn IOObjectConformsTo(object: IoObject, class_name: *const c_char) -> u32;
        fn IORegistryEntryCreateCFProperty(
            entry: IoObject,
            key: CfRef,
            allocator: CfRef,
            options: u32,
        ) -> CfRef;
        fn IORegistryEntryGetParentEntry(
            entry: IoObject,
            plane: *const c_char,
            parent: *mut IoObject,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(alloc: CfRef, s: *const c_char, encoding: u32) -> CfRef;
        fn CFStringGetCString(s: CfRef, buf: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFGetTypeID(c: CfRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFRelease(c: CfRef);
    }

    const UTF8: u32 = 0x0800_0100;
    const MAX_DEPTH: usize = 24;

    fn bsd_name(entry: IoObject) -> Option<String> {
        let key = CString::new("BSD Name").ok()?;
        // SAFETY: appels CoreFoundation/IOKit avec des objets valides ; tout objet « Create » est
        // libéré.
        unsafe {
            let k = CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), UTF8);
            if k.is_null() {
                return None;
            }
            let v = IORegistryEntryCreateCFProperty(entry, k, std::ptr::null(), 0);
            CFRelease(k);
            if v.is_null() {
                return None;
            }
            let mut out = None;
            if CFGetTypeID(v) == CFStringGetTypeID() {
                let mut buf = [0 as c_char; 64];
                if CFStringGetCString(v, buf.as_mut_ptr(), 64, UTF8) != 0 {
                    out = Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
                }
            }
            CFRelease(v);
            out
        }
    }

    /// Une des ancêtres de `entry` (plan IOService) est-il un appareil USB ?
    fn has_usb_ancestor(entry: IoObject) -> bool {
        let mut cur = entry;
        let mut found = false;
        // `cur` n'est libéré que s'il n'est pas `entry` (appartenant à l'appelant).
        for depth in 0..MAX_DEPTH {
            let mut parent: IoObject = 0;
            // SAFETY: pointeur vers une variable locale ; plan C valide.
            let rc =
                unsafe { IORegistryEntryGetParentEntry(cur, c"IOService".as_ptr(), &mut parent) };
            if depth > 0 {
                // SAFETY: `cur` obtenu à l'itération précédente.
                unsafe { IOObjectRelease(cur) };
            }
            if rc != 0 || parent == 0 {
                return found;
            }
            // SAFETY: objet valide, nom de classe C valide.
            if unsafe { IOObjectConformsTo(parent, c"IOUSBHostDevice".as_ptr()) } != 0 {
                found = true;
                // SAFETY: objet obtenu ci-dessus.
                unsafe { IOObjectRelease(parent) };
                return found;
            }
            cur = parent;
        }
        // SAFETY: dernier parent obtenu.
        unsafe { IOObjectRelease(cur) };
        found
    }

    /// Noms BSD (`en7`) des interfaces réseau portées par un appareil USB (lecture d'IORegistry).
    pub fn usb_interfaces() -> Vec<String> {
        let mut out = Vec::new();
        // SAFETY: IOServiceMatching renvoie un dictionnaire consommé par IOServiceGetMatchingServices ;
        // tous les objets obtenus sont libérés.
        unsafe {
            let m = IOServiceMatching(c"IONetworkInterface".as_ptr());
            if m.is_null() {
                return out;
            }
            let mut it: IoObject = 0;
            if IOServiceGetMatchingServices(0, m, &mut it) != 0 {
                return out;
            }
            loop {
                let e = IOIteratorNext(it);
                if e == 0 {
                    break;
                }
                if let Some(n) = bsd_name(e) {
                    if has_usb_ancestor(e) {
                        out.push(n);
                    }
                }
                IOObjectRelease(e);
            }
            IOObjectRelease(it);
        }
        out.sort();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_depuis_la_definition() {
        let mut d = NetworkDef::bridge("usb", "en7");
        d.bpf_fallback = true;
        let s = UplinkSpec::of(&d);
        assert_eq!(s.interface.as_deref(), Some("en7"));
        assert!(s.bpf_fallback && s.subnet.is_none());
        let s = UplinkSpec::of(&NetworkDef::host_only("h", "10.9.0.0/24"));
        assert_eq!(s.subnet.as_deref(), Some("10.9.0.0/24"));
        assert_eq!(s.kind, NetKind::HostOnly);
    }

    #[test]
    fn lecture_des_interfaces_physiques() {
        // Lecture seule, sans privilège : ne doit jamais paniquer, et ne rend que des enN.
        for i in bridgeable_interfaces() {
            assert!(
                fv_net_proto::policy::valid_interface_name(&i.name),
                "{}",
                i.name
            );
            assert!(i.kind == "wifi" || i.kind == "ethernet");
        }
        for n in usb_interfaces() {
            assert!(n.starts_with("en"), "{n}");
        }
    }
}
