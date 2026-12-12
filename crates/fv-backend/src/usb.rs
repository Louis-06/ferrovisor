//! USB (phase 9) : appareils du Mac, règles de sécurité, et commandes QMP de branchement à chaud
//! sur le xHCI de la VM. Voir `docs/phase-9.md`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::plist::{self, Plist};
use crate::BackendError;

/// Préfixe de l'identifiant QEMU de tous les périphériques USB gérés par Ferrovisor.
pub const USB_ID_PREFIX: &str = "fvusb-";
/// Identifiant du contrôleur xHCI (`-device qemu-xhci,id=xhci`) et de son bus.
pub const XHCI_BUS: &str = "xhci.0";
/// Identifiant Apple (appareils internes : caméra, Touch ID, clavier, Bluetooth, iPhone…).
pub const APPLE_VENDOR_ID: u16 = 0x05ac;
/// Entitlement qui autorise à détacher le pilote noyau de macOS (restreint par Apple).
pub const CAPTURE_ENTITLEMENT: &str = "com.apple.vm.device-access";

/// Interface d'un appareil USB (descripteur) et présence d'un pilote macOS dessus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbInterface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    /// macOS a un pilote (noyau ou DriverKit) sur cette interface : il faudrait le détacher.
    pub has_driver: bool,
}

/// Appareil USB connecté au Mac (vu par IOKit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbHostDevice {
    pub vendor_id: u16,
    pub product_id: u16,
    pub vendor_name: String,
    pub product_name: String,
    pub serial: Option<String>,
    /// `locationID` d'IOKit : octet de poids fort = bus, puis un quartet par niveau de port.
    pub location_id: u32,
    pub device_class: u8,
    pub interfaces: Vec<UsbInterface>,
    /// Noms BSD des supports (`disk4`, `disk4s1`) si l'appareil est un stockage.
    pub bsd_names: Vec<String>,
    /// Interfaces réseau du Mac portées par l'appareil (`en7`) : carte Ethernet ou Wi-Fi USB.
    #[serde(default)]
    pub network_interfaces: Vec<String>,
}

impl UsbHostDevice {
    /// Numéro de bus vu par libusb (`locationID >> 24`).
    pub fn bus(&self) -> u8 {
        (self.location_id >> 24) as u8
    }

    /// Chemin de ports vu par libusb (`1.2.3`) : un quartet non nul par niveau.
    pub fn port_path(&self) -> String {
        port_path(self.location_id)
    }

    /// Identité « bus-ports » (`20-1.2`) acceptée par `fvctl usb`.
    pub fn location(&self) -> String {
        format!("{}-{}", self.bus(), self.port_path())
    }

    /// `vvvv:pppp` en hexadécimal.
    pub fn vid_pid(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.product_id)
    }

    /// Nom affichable.
    pub fn display_name(&self) -> String {
        let n = self.product_name.trim();
        if n.is_empty() {
            format!("Appareil USB {}", self.vid_pid())
        } else {
            n.to_string()
        }
    }

    pub fn is_storage(&self) -> bool {
        self.interfaces.iter().any(|i| i.class == 8) || !self.bsd_names.is_empty()
    }
}

/// Chemin de ports libusb d'un `locationID` macOS (`0x14100000` → `1`, `0x14120000` → `1.2`).
pub fn port_path(location_id: u32) -> String {
    let mut ports = Vec::new();
    for shift in [20u32, 16, 12, 8, 4, 0] {
        let p = (location_id >> shift) & 0xf;
        if p == 0 {
            break;
        }
        ports.push(p.to_string());
    }
    ports.join(".")
}

// ---------------------------------------------------------------------------------------------
// Énumération (IOKit via `ioreg -a`)

/// Appareils USB actuellement connectés au Mac (hors contrôleurs). Triés par emplacement.
pub fn list_host_devices() -> Result<Vec<UsbHostDevice>, BackendError> {
    let out = Command::new("/usr/sbin/ioreg")
        .args(["-a", "-r", "-c", "IOUSBHostDevice", "-l"])
        .output()
        .map_err(|e| BackendError::io("exécution d'ioreg", e))?;
    if !out.status.success() {
        return Err(BackendError::CommandFailed {
            program: "ioreg".into(),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    let mut devices = parse_ioreg(&String::from_utf8_lossy(&out.stdout))?;
    for d in &mut devices {
        d.vendor_name = d.vendor_name.trim().to_string();
    }
    Ok(devices)
}

/// Analyse la sortie XML de `ioreg -a -r -c IOUSBHostDevice -l`.
pub fn parse_ioreg(xml: &str) -> Result<Vec<UsbHostDevice>, BackendError> {
    let root = plist::parse(xml).map_err(|e| BackendError::Usb(format!("sortie d'ioreg : {e}")))?;
    let mut out = Vec::new();
    collect_devices(&root, &mut out);
    out.sort_by_key(|d| d.location_id);
    out.dedup_by_key(|d| (d.location_id, d.vendor_id, d.product_id));
    Ok(out)
}

fn int(v: &Plist, key: &str) -> Option<i128> {
    v.get(key).and_then(Plist::as_int)
}

fn text(v: &Plist, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(k).and_then(Plist::as_str))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn children(v: &Plist) -> &[Plist] {
    v.get("IORegistryEntryChildren")
        .and_then(Plist::as_array)
        .unwrap_or(&[])
}

/// Un noeud IOKit est un appareil s'il porte `bDeviceClass` : les interfaces et les noeuds de
/// pilotes (DEXT, CDC, médias…) recopient `idVendor`/`idProduct` mais pas `bDeviceClass`.
fn is_device(node: &Plist) -> bool {
    node.get("bDeviceClass").is_some() && node.get("bInterfaceClass").is_none()
}

fn is_interface(node: &Plist) -> bool {
    node.get("bInterfaceClass").is_some()
        && node
            .get("IOObjectClass")
            .and_then(Plist::as_str)
            .map_or(true, |c| c == "IOUSBHostInterface")
}

fn collect_devices(node: &Plist, out: &mut Vec<UsbHostDevice>) {
    match node {
        Plist::Array(a) => a.iter().for_each(|n| collect_devices(n, out)),
        Plist::Dict(_) => {
            if let (Some(vid), Some(pid), true) = (
                int(node, "idVendor"),
                int(node, "idProduct"),
                is_device(node),
            ) {
                let mut dev = UsbHostDevice {
                    vendor_id: vid as u16,
                    product_id: pid as u16,
                    vendor_name: text(node, &["USB Vendor Name", "kUSBVendorString"])
                        .unwrap_or_default(),
                    product_name: text(node, &["USB Product Name", "kUSBProductString"])
                        .unwrap_or_default(),
                    serial: text(node, &["USB Serial Number", "kUSBSerialNumberString"]),
                    location_id: int(node, "locationID").unwrap_or(0) as u32,
                    device_class: int(node, "bDeviceClass").unwrap_or(0) as u8,
                    interfaces: Vec::new(),
                    bsd_names: Vec::new(),
                    network_interfaces: Vec::new(),
                };
                collect_below(node, &mut dev, out);
                dev.bsd_names.sort();
                dev.bsd_names.dedup();
                dev.network_interfaces.sort();
                dev.network_interfaces.dedup();
                out.push(dev);
            } else {
                children(node).iter().for_each(|n| collect_devices(n, out));
            }
        }
        _ => {}
    }
}

/// Interfaces et supports sous un appareil ; les appareils en aval d'un concentrateur sont
/// ajoutés à `out` séparément. Sous une interface, seuls les supports (`BSD Name`) comptent : les
/// noeuds de pilotes en dessous recopient `bInterfaceClass`.
fn collect_below(node: &Plist, dev: &mut UsbHostDevice, out: &mut Vec<UsbHostDevice>) {
    for child in children(node) {
        if int(child, "idVendor").is_some() && is_device(child) {
            collect_devices(child, out);
            continue;
        }
        if is_interface(child) {
            dev.interfaces.push(UsbInterface {
                number: int(child, "bInterfaceNumber").unwrap_or(0) as u8,
                class: int(child, "bInterfaceClass").unwrap_or(0) as u8,
                subclass: int(child, "bInterfaceSubClass").unwrap_or(0) as u8,
                protocol: int(child, "bInterfaceProtocol").unwrap_or(0) as u8,
                has_driver: !children(child).is_empty(),
            });
            collect_bsd(child, dev);
            continue;
        }
        note_bsd(child, dev);
        collect_below(child, dev, out);
    }
}

/// Range un `BSD Name` : `diskN…` (support) ou `enN` (interface réseau).
fn note_bsd(node: &Plist, dev: &mut UsbHostDevice) {
    match node.get("BSD Name").and_then(Plist::as_str) {
        Some(n) if n.starts_with("disk") => dev.bsd_names.push(n.to_string()),
        Some(n) if n.starts_with("en") => dev.network_interfaces.push(n.to_string()),
        _ => {}
    }
}

fn collect_bsd(node: &Plist, dev: &mut UsbHostDevice) {
    for child in children(node) {
        note_bsd(child, dev);
        collect_bsd(child, dev);
    }
}

// ---------------------------------------------------------------------------------------------
// Règles de sécurité

/// Capacité à détacher le pilote macOS d'un appareil (« capture » USB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureSupport {
    pub available: bool,
    pub reason: String,
    /// La capture passe par l'assistant USB privilégié (phase 9b : usbredir) et non par QEMU
    /// lui-même (`usb-host`). Les appareils sans pilote macOS restent en `usb-host`.
    #[serde(default)]
    pub via_helper: bool,
}

/// libusb ne détache le pilote noyau que si le processus a l'entitlement `com.apple.vm.device-access`
/// ou s'il est root (voir `docs/phase-9.md`). La signature ad hoc ne peut pas porter cet
/// entitlement (restreint : AMFI tue le processus).
pub fn capture_support(qemu: &Path) -> CaptureSupport {
    // SAFETY: geteuid n'a aucun effet de bord.
    if unsafe { libc::geteuid() } == 0 {
        return CaptureSupport {
            available: true,
            reason: "processus root".into(),
            via_helper: false,
        };
    }
    let entitled = Command::new("/usr/bin/codesign")
        .args(["-d", "--entitlements", "-"])
        .arg(qemu)
        .output()
        .map(|o| {
            let all = [o.stdout, o.stderr].concat();
            String::from_utf8_lossy(&all).contains(CAPTURE_ENTITLEMENT)
        })
        .unwrap_or(false);
    if entitled {
        CaptureSupport {
            available: true,
            reason: format!(
                "{} porte l'entitlement {CAPTURE_ENTITLEMENT}",
                qemu.display()
            ),
            via_helper: false,
        }
    } else {
        CaptureSupport {
            available: false,
            reason: format!(
                "{} n'a ni l'entitlement {CAPTURE_ENTITLEMENT} (restreint par Apple) ni les droits root",
                qemu.display()
            ),
            via_helper: false,
        }
    }
}

/// Verdict de sécurité pour connecter un appareil à une VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", content = "reason", rename_all = "snake_case")]
pub enum Eligibility {
    /// Connectable.
    Ok,
    /// Refusé par sécurité (clavier, souris, concentrateur, appareil Apple).
    Refused(String),
    /// macOS a un pilote dessus et la capture n'est pas possible dans cette configuration.
    NeedsCapture(String),
}

impl Eligibility {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Ok => None,
            Self::Refused(r) | Self::NeedsCapture(r) => Some(r),
        }
    }
}

fn class_name(class: u8) -> &'static str {
    match class {
        1 => "audio",
        2 => "communication (CDC)",
        3 => "HID",
        6 => "image",
        7 => "imprimante",
        8 => "stockage",
        9 => "concentrateur",
        10 => "CDC données",
        11 => "carte à puce",
        13 => "sécurité",
        14 => "vidéo",
        17 => "Billboard (USB-C)",
        0xe0 => "sans fil (Bluetooth)",
        0xff => "spécifique au fabricant",
        _ => "autre",
    }
}

/// Évalue un appareil. `allow_apple` : autorise les appareils Apple (iPhone/iPad externes) ;
/// les appareils internes du Mac restent à éviter.
pub fn eligibility(dev: &UsbHostDevice, caps: &CaptureSupport, allow_apple: bool) -> Eligibility {
    if dev.device_class == 9 || dev.interfaces.iter().any(|i| i.class == 9) {
        return Eligibility::Refused(
            "concentrateur USB : il porte d'autres appareils du Mac (connectez ceux-ci un par un)"
                .into(),
        );
    }
    if dev
        .interfaces
        .iter()
        .any(|i| i.class == 3 && i.subclass == 1 && matches!(i.protocol, 1 | 2))
    {
        return Eligibility::Refused(
            "clavier ou souris : le Mac en perdrait l'usage (Windows reçoit déjà le clavier et le \
             pointeur de la fenêtre Écran)"
                .into(),
        );
    }
    if !dev.network_interfaces.is_empty() {
        return Eligibility::Refused(format!(
            "carte réseau du Mac ({}) : le Mac en perdrait la connexion",
            dev.network_interfaces.join(", ")
        ));
    }
    if dev.vendor_id == APPLE_VENDOR_ID && !allow_apple {
        return Eligibility::Refused(
            "appareil Apple (possiblement interne : caméra, Touch ID, Bluetooth, clavier) ; \
             refusé par prudence (--allow-apple pour un iPhone ou un iPad)"
                .into(),
        );
    }
    let driven: Vec<&str> = dev
        .interfaces
        .iter()
        .filter(|i| i.has_driver)
        .map(|i| class_name(i.class))
        .collect();
    if !driven.is_empty() && !caps.available {
        let mut classes = driven;
        classes.dedup();
        return Eligibility::NeedsCapture(format!(
            "macOS a déjà un pilote sur cet appareil ({}) et ne le laisse pas à QEMU sans \
             privilège : {}",
            classes.join(", "),
            caps.reason
        ));
    }
    Eligibility::Ok
}

/// `disk4` (disque entier) par opposition à `disk4s1` (tranche).
fn is_whole_disk(name: &str) -> bool {
    name.strip_prefix("disk")
        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
}

/// Volumes montés (`/Volumes/X`) pour des supports donnés (`disk4`, `disk4s1`), d'après `mount`.
pub fn mounted_volumes(bsd_names: &[String]) -> Vec<String> {
    let out = Command::new("/sbin/mount").output();
    let Ok(out) = out else { return Vec::new() };
    mounted_from(&String::from_utf8_lossy(&out.stdout), bsd_names)
}

fn mounted_from(mount_output: &str, bsd_names: &[String]) -> Vec<String> {
    let wholes: Vec<&str> = bsd_names
        .iter()
        .map(String::as_str)
        .filter(|n| is_whole_disk(n))
        .collect();
    mount_output
        .lines()
        .filter_map(|l| {
            let (dev, rest) = l.split_once(" on ")?;
            let dev = dev.strip_prefix("/dev/")?;
            let matches = bsd_names.iter().any(|b| b == dev)
                || wholes
                    .iter()
                    .any(|w| dev.strip_prefix(w).is_some_and(|r| r.starts_with('s')));
            let point = rest.rsplit_once(" (")?.0;
            matches.then(|| point.to_string())
        })
        .collect()
}

/// Démonte (`diskutil unmountDisk`) tous les disques entiers d'un appareil de stockage.
pub fn unmount_disks(bsd_names: &[String]) -> Result<(), BackendError> {
    let mut wholes: Vec<&String> = bsd_names.iter().filter(|n| is_whole_disk(n)).collect();
    wholes.dedup();
    for w in wholes {
        let out = Command::new("/usr/sbin/diskutil")
            .args(["unmountDisk", w])
            .output()
            .map_err(|e| BackendError::io("exécution de diskutil", e))?;
        if !out.status.success() {
            return Err(BackendError::Usb(format!(
                "démontage de {w} impossible (un fichier est peut-être ouvert) : {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Sélection d'un appareil

/// Désignation d'un appareil sur la ligne de commande.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbSelector {
    /// `vvvv:pppp` (hexadécimal).
    VidPid(u16, u16),
    /// `bus-ports` : `20-1.2`.
    Location { bus: u8, ports: String },
}

impl UsbSelector {
    pub fn parse(s: &str) -> Result<Self, BackendError> {
        let bad = || {
            BackendError::Usb(format!(
                "désignation d'appareil invalide « {s} » (attendu vvvv:pppp en hexadécimal, \
                 ou bus-ports comme 20-1.2)"
            ))
        };
        let hex = |t: &str| {
            u16::from_str_radix(t.trim_start_matches("0x"), 16)
                .ok()
                .filter(|_| !t.is_empty())
        };
        if let Some((v, p)) = s.split_once(':') {
            return Ok(Self::VidPid(
                hex(v).ok_or_else(bad)?,
                hex(p).ok_or_else(bad)?,
            ));
        }
        if let Some((b, ports)) = s.split_once('-') {
            let ok_ports = !ports.is_empty()
                && ports
                    .split('.')
                    .all(|p| p.parse::<u8>().is_ok_and(|n| (1..=15).contains(&n)));
            if let (Ok(bus), true) = (b.parse::<u8>(), ok_ports) {
                return Ok(Self::Location {
                    bus,
                    ports: ports.to_string(),
                });
            }
        }
        Err(bad())
    }

    pub fn matches(&self, d: &UsbHostDevice) -> bool {
        match self {
            Self::VidPid(v, p) => d.vendor_id == *v && d.product_id == *p,
            Self::Location { bus, ports } => d.bus() == *bus && d.port_path() == *ports,
        }
    }

    /// L'unique appareil correspondant, ou une erreur claire (absent / ambigu).
    pub fn resolve<'a>(
        &self,
        devices: &'a [UsbHostDevice],
    ) -> Result<&'a UsbHostDevice, BackendError> {
        let found: Vec<&UsbHostDevice> = devices.iter().filter(|d| self.matches(d)).collect();
        match found.as_slice() {
            [one] => Ok(one),
            [] => Err(BackendError::Usb(
                "aucun appareil USB correspondant n'est branché sur le Mac (`fvctl usb list`)"
                    .into(),
            )),
            many => Err(BackendError::Usb(format!(
                "plusieurs appareils identiques ({}) : désignez-en un par son emplacement bus-ports",
                many.iter().map(|d| d.location()).collect::<Vec<_>>().join(", ")
            ))),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Branchement à chaud (QMP)

/// Capacité de capture du QEMU découvert par défaut (sans VM précise).
pub fn default_capture_support() -> CaptureSupport {
    match crate::Tools::discover().qemu {
        Some(q) => capture_support(&q),
        None => CaptureSupport {
            available: false,
            reason: "QEMU introuvable".into(),
            via_helper: false,
        },
    }
}

/// Ce qu'on branche sur le xHCI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbAttachSpec {
    /// Appareil du Mac via `usb-host` (libusb). `location` : (bus, ports) pour distinguer deux
    /// appareils identiques.
    Host {
        vendor_id: u16,
        product_id: u16,
        location: Option<(u8, String)>,
        /// Règle « toujours connecter » (identifiant `fvusb-r-…`, sans emplacement).
        rule: bool,
    },
    /// Appareil du Mac capturé par l'assistant USB privilégié (phase 9b) et branché en
    /// `usb-redir` : détachement du pilote macOS fait par le démon root, protocole usbredir.
    /// `ports` : chemin de ports (`2.2`) ; `bus` : numéro de bus (octet fort du locationID).
    Redir {
        vendor_id: u16,
        product_id: u16,
        bus: u8,
        ports: String,
        /// Nom de la VM (étiquette de journal de l'assistant).
        vm: String,
    },
    /// Appareil virtuel de test : `usb-storage` sur une image disque jetable.
    TestImage { path: PathBuf },
}

/// Un périphérique USB de Ferrovisor présent sur le xHCI de la VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbAttached {
    /// Identifiant QEMU (`fvusb-…`).
    pub id: String,
    pub kind: UsbAttachedKind,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    /// L'appareil est réellement connecté à l'invité (pour une règle : appareil présent et pris).
    pub connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsbAttachedKind {
    /// Connecté à la demande (`attach`).
    Manual,
    /// Créé par une règle « toujours connecter ».
    Rule,
    /// Appareil capturé par l'assistant privilégié (`usb-redir`, phase 9b).
    Redir,
    /// Appareil virtuel de test.
    TestImage,
}

pub fn manual_id(vendor_id: u16, product_id: u16, location: &Option<(u8, String)>) -> String {
    match location {
        Some((bus, ports)) => format!(
            "{USB_ID_PREFIX}{vendor_id:04x}-{product_id:04x}-{bus}-{}",
            ports.replace('.', "_")
        ),
        None => format!("{USB_ID_PREFIX}{vendor_id:04x}-{product_id:04x}"),
    }
}

/// Identifiant d'un appareil capturé (`fvusb-x-VVVV-PPPP-BUS-PORTS`).
pub fn redir_id(vendor_id: u16, product_id: u16, bus: u8, ports: &str) -> String {
    format!(
        "{USB_ID_PREFIX}x-{vendor_id:04x}-{product_id:04x}-{bus}-{}",
        ports.replace('.', "_")
    )
}

/// `vid:pid` portés par un identifiant `fvusb-x-…` (un `usb-redir` n'a pas ces propriétés).
pub fn redir_ids_vid_pid(id: &str) -> Option<(u16, u16)> {
    let rest = id.strip_prefix(USB_ID_PREFIX)?.strip_prefix("x-")?;
    let mut it = rest.split('-');
    let v = u16::from_str_radix(it.next()?, 16).ok()?;
    let p = u16::from_str_radix(it.next()?, 16).ok()?;
    Some((v, p))
}

/// Identifiant du chardev d'un appareil capturé.
pub fn redir_chardev(id: &str) -> String {
    format!("fvredir-{id}")
}

pub fn rule_id(vendor_id: u16, product_id: u16) -> String {
    format!("{USB_ID_PREFIX}r-{vendor_id:04x}-{product_id:04x}")
}

pub fn test_image_id(path: &Path) -> String {
    let sum: u32 = path.to_string_lossy().bytes().fold(5381u32, |h, b| {
        h.wrapping_mul(33).wrapping_add(u32::from(b))
    });
    format!("{USB_ID_PREFIX}img-{sum:08x}")
}

/// Nom du noeud bloc d'un appareil de test.
pub fn test_node(id: &str) -> String {
    format!("{id}-blk")
}

/// Arguments de `-device` (ligne de commande) pour une règle « toujours connecter ».
pub fn rule_device_arg(vendor_id: u16, product_id: u16) -> String {
    format!(
        "usb-host,id={},vendorid=0x{vendor_id:04x},productid=0x{product_id:04x}",
        rule_id(vendor_id, product_id)
    )
}

/// Arguments QMP `device_add` pour un appareil du Mac.
pub fn host_device_add(
    id: &str,
    vendor_id: u16,
    product_id: u16,
    loc: &Option<(u8, String)>,
) -> Value {
    let mut v = json!({
        "driver": "usb-host",
        "id": id,
        "bus": XHCI_BUS,
        "vendorid": vendor_id,
        "productid": product_id,
    });
    if let Some((bus, ports)) = loc {
        v["hostbus"] = json!(bus);
        v["hostport"] = json!(ports);
    }
    v
}

/// Arguments QMP `device_add` d'un `usb-redir` branché sur le xHCI.
pub fn redir_device_add(id: &str, chardev: &str) -> Value {
    json!({
        "driver": "usb-redir",
        "id": id,
        "bus": XHCI_BUS,
        "chardev": chardev,
    })
}

/// Arguments QMP `chardev-add` d'un socket déjà connecté, fourni par `getfd` (`fdname`).
pub fn redir_chardev_add(chardev: &str, fdname: &str) -> Value {
    json!({
        "id": chardev,
        "backend": {
            "type": "socket",
            "data": {
                "addr": { "type": "fd", "data": { "str": fdname } },
                "server": false,
            },
        },
    })
}

/// Classe un identifiant QEMU.
pub fn kind_of_id(id: &str) -> Option<UsbAttachedKind> {
    let rest = id.strip_prefix(USB_ID_PREFIX)?;
    Some(if rest.starts_with("r-") {
        UsbAttachedKind::Rule
    } else if rest.starts_with("x-") {
        UsbAttachedKind::Redir
    } else if rest.starts_with("img-") {
        UsbAttachedKind::TestImage
    } else {
        UsbAttachedKind::Manual
    })
}

/// Les identifiants QEMU `fvusb-*` d'une réponse `qom-list /machine/peripheral`.
pub fn usb_ids(qom_list: &Value) -> Vec<String> {
    qom_list
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| n["name"].as_str())
                .filter(|n| n.starts_with(USB_ID_PREFIX))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(vid: u16, pid: u16, loc: u32, ifaces: &[(u8, u8, u8, bool)]) -> UsbHostDevice {
        UsbHostDevice {
            vendor_id: vid,
            product_id: pid,
            vendor_name: String::new(),
            product_name: "Test".into(),
            serial: None,
            location_id: loc,
            device_class: 0,
            interfaces: ifaces
                .iter()
                .enumerate()
                .map(|(n, (c, s, p, d))| UsbInterface {
                    number: n as u8,
                    class: *c,
                    subclass: *s,
                    protocol: *p,
                    has_driver: *d,
                })
                .collect(),
            bsd_names: vec![],
            network_interfaces: vec![],
        }
    }

    fn no_capture() -> CaptureSupport {
        CaptureSupport {
            available: false,
            reason: "pas d'entitlement".into(),
            via_helper: false,
        }
    }

    #[test]
    fn chemin_de_ports() {
        assert_eq!(port_path(0x1410_0000), "1");
        assert_eq!(port_path(0x1412_0000), "1.2");
        assert_eq!(port_path(0x0113_4500), "1.3.4.5");
        assert_eq!(port_path(0x0100_0000), "");
        let d = dev(1, 2, 0x1412_0000, &[]);
        assert_eq!((d.bus(), d.location().as_str()), (0x14, "20-1.2"));
    }

    #[test]
    fn selecteurs() {
        assert_eq!(
            UsbSelector::parse("05ac:12a8").unwrap(),
            UsbSelector::VidPid(0x05ac, 0x12a8)
        );
        assert_eq!(
            UsbSelector::parse("0x1234:0xabcd").unwrap(),
            UsbSelector::VidPid(0x1234, 0xabcd)
        );
        assert_eq!(
            UsbSelector::parse("20-1.2").unwrap(),
            UsbSelector::Location {
                bus: 20,
                ports: "1.2".into()
            }
        );
        for bad in [
            "", "abc", "12345:1", ":", "1:", "20-", "20-0", "20-1..2", "x-1", "1:zz",
        ] {
            assert!(UsbSelector::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolution() {
        let a = dev(1, 2, 0x1410_0000, &[]);
        let b = dev(1, 2, 0x1420_0000, &[]);
        let c = dev(3, 4, 0x1430_0000, &[]);
        let all = vec![a, b, c];
        let by_vp = UsbSelector::VidPid(1, 2).resolve(&all);
        assert!(by_vp.unwrap_err().to_string().contains("plusieurs"));
        assert_eq!(
            UsbSelector::VidPid(3, 4).resolve(&all).unwrap().product_id,
            4
        );
        let loc = UsbSelector::parse("20-2").unwrap();
        assert_eq!(loc.resolve(&all).unwrap().location_id, 0x1420_0000);
        assert!(UsbSelector::VidPid(9, 9)
            .resolve(&all)
            .unwrap_err()
            .to_string()
            .contains("aucun appareil"));
    }

    #[test]
    fn securite() {
        let caps = no_capture();
        let ok_caps = CaptureSupport {
            available: true,
            reason: String::new(),
            via_helper: false,
        };
        // Appareil sans pilote macOS : connectable sans privilège.
        let vendor = dev(0x1234, 1, 0x1410_0000, &[(0xff, 0, 0, false)]);
        assert!(eligibility(&vendor, &caps, false).is_ok());
        // Clé USB (pilote de stockage) : capture exigée.
        let key = dev(0x1234, 2, 0x1410_0000, &[(8, 6, 0x50, true)]);
        assert!(matches!(
            eligibility(&key, &caps, false),
            Eligibility::NeedsCapture(r) if r.contains("stockage") && r.contains("pas d'entitlement")
        ));
        assert!(eligibility(&key, &ok_caps, false).is_ok());
        // Clavier / souris : toujours refusés, même avec la capture.
        let kbd = dev(0x1234, 3, 0x1410_0000, &[(3, 1, 1, true)]);
        let mouse = dev(0x1234, 4, 0x1410_0000, &[(3, 1, 2, true)]);
        let combo = dev(0x1234, 5, 0x1410_0000, &[(3, 0, 0, true), (3, 1, 1, true)]);
        for d in [&kbd, &mouse, &combo] {
            assert!(matches!(
                eligibility(d, &ok_caps, true),
                Eligibility::Refused(_)
            ));
        }
        // Manette (HID non « boot ») : autorisée par la règle (capture exigée ailleurs).
        let pad = dev(0x1234, 6, 0x1410_0000, &[(3, 0, 0, false)]);
        assert!(eligibility(&pad, &caps, false).is_ok());
        // Carte réseau USB du Mac.
        let mut nic = dev(0x0b95, 0x1790, 0x1410_0000, &[(2, 0, 0, false)]);
        nic.network_interfaces = vec!["en7".into()];
        assert!(
            matches!(eligibility(&nic, &ok_caps, false), Eligibility::Refused(r) if r.contains("en7"))
        );
        // Concentrateur.
        let mut hub = dev(0x1234, 7, 0x1410_0000, &[]);
        hub.device_class = 9;
        assert!(matches!(
            eligibility(&hub, &ok_caps, false),
            Eligibility::Refused(_)
        ));
        // Apple.
        let apple = dev(APPLE_VENDOR_ID, 0x8600, 0x1410_0000, &[(0xff, 0, 0, false)]);
        assert!(
            matches!(eligibility(&apple, &ok_caps, false), Eligibility::Refused(r) if r.contains("Apple"))
        );
        assert!(eligibility(&apple, &ok_caps, true).is_ok());
    }

    #[test]
    fn volumes_montes() {
        let mount = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
/dev/disk4s1 on /Volumes/CLE USB (msdos, local, nodev, nosuid, noowners)\n\
/dev/disk4s2 on /Volumes/Autre (apfs, local, nodev)\n\
/dev/disk40s1 on /Volumes/Pas Lui (msdos, local)\n\
map auto_home on /System/Volumes/Data/home (autofs, automounted)\n";
        let names = vec![
            "disk4".to_string(),
            "disk4s1".to_string(),
            "disk4s2".to_string(),
        ];
        assert_eq!(
            mounted_from(mount, &names),
            vec!["/Volumes/CLE USB", "/Volumes/Autre"]
        );
        assert!(mounted_from(mount, &["disk9".to_string()]).is_empty());
        assert!(mounted_from(mount, &[]).is_empty());
    }

    const IOREG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><array>
<dict>
  <key>idVendor</key><integer>1921</integer>
  <key>idProduct</key><integer>21877</integer>
  <key>USB Vendor Name</key><string>SanDisk </string>
  <key>USB Product Name</key><string>Ultra</string>
  <key>USB Serial Number</key><string>ABC123</string>
  <key>locationID</key><integer>337641472</integer>
  <key>bDeviceClass</key><integer>0</integer>
  <key>IORegistryEntryChildren</key>
  <array>
    <dict>
      <key>bInterfaceNumber</key><integer>0</integer>
      <key>bInterfaceClass</key><integer>8</integer>
      <key>bInterfaceSubClass</key><integer>6</integer>
      <key>bInterfaceProtocol</key><integer>80</integer>
      <key>idVendor</key><integer>1921</integer><key>idProduct</key><integer>21877</integer>
      <key>IORegistryEntryChildren</key>
      <array><dict><key>IORegistryEntryName</key><string>IOUSBMassStorageDriver</string>
        <key>bInterfaceClass</key><integer>8</integer><key>idVendor</key><integer>1921</integer>
        <key>IORegistryEntryChildren</key><array>
          <dict><key>BSD Name</key><string>disk4</string>
            <key>IORegistryEntryChildren</key><array><dict><key>BSD Name</key><string>disk4s1</string></dict></array>
          </dict></array></dict></array>
    </dict>
  </array>
</dict>
<dict>
  <key>idVendor</key><integer>1452</integer>
  <key>idProduct</key><integer>4616</integer>
  <key>USB Product Name</key><string>Hub 4 ports</string>
  <key>locationID</key><integer>336592896</integer>
  <key>bDeviceClass</key><integer>9</integer>
  <key>IORegistryEntryChildren</key>
  <array>
    <dict>
      <key>bInterfaceClass</key><integer>9</integer>
      <key>IORegistryEntryChildren</key><array><dict/></array>
    </dict>
    <dict>
      <key>idVendor</key><integer>4660</integer>
      <key>idProduct</key><integer>22136</integer>
      <key>bDeviceClass</key><integer>0</integer>
      <key>USB Product Name</key><string>Carte série</string>
      <key>locationID</key><integer>336658432</integer>
      <key>IORegistryEntryChildren</key>
      <array><dict><key>bInterfaceClass</key><integer>255</integer></dict></array>
    </dict>
  </array>
</dict>
</array></plist>"#;

    #[test]
    fn lecture_d_ioreg() {
        let devs = parse_ioreg(IOREG).unwrap();
        assert_eq!(devs.len(), 3);
        // Triés par emplacement : hub (0x14000000 + …), appareil derrière le hub, clé.
        let hub = &devs[0];
        assert_eq!((hub.vendor_id, hub.device_class), (1452, 9));
        assert!(hub.interfaces[0].has_driver);
        let serie = &devs[1];
        assert_eq!(serie.product_name, "Carte série");
        assert_eq!(serie.interfaces.len(), 1);
        assert!(!serie.interfaces[0].has_driver);
        // L'appareil en aval n'est pas compté deux fois dans le hub.
        assert_eq!(hub.interfaces.len(), 1);
        let key = &devs[2];
        assert_eq!(key.vid_pid(), "0781:5575");
        assert_eq!(key.vendor_name, "SanDisk");
        assert_eq!(key.serial.as_deref(), Some("ABC123"));
        assert_eq!(key.bsd_names, vec!["disk4", "disk4s1"]);
        assert!(key.is_storage());
        assert!(key.interfaces[0].has_driver);
        assert_eq!(key.location(), "20-2");
        assert_eq!(serie.location(), "20-1.1");
    }

    #[test]
    fn ioreg_vide() {
        assert!(parse_ioreg("").unwrap().is_empty());
        assert!(parse_ioreg("<plist><array/></plist>").unwrap().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ioreg_reel_se_lit() {
        // Ne dépend d'aucun appareil : la commande doit réussir et s'analyser (liste possiblement vide).
        assert!(list_host_devices().is_ok());
    }

    #[test]
    fn identifiants_et_arguments() {
        assert_eq!(manual_id(0x1234, 0xabcd, &None), "fvusb-1234-abcd");
        assert_eq!(
            manual_id(0x1234, 0xabcd, &Some((20, "1.2".into()))),
            "fvusb-1234-abcd-20-1_2"
        );
        assert_eq!(rule_id(1, 2), "fvusb-r-0001-0002");
        assert_eq!(
            rule_device_arg(0x1234, 0xabcd),
            "usb-host,id=fvusb-r-1234-abcd,vendorid=0x1234,productid=0xabcd"
        );
        assert_eq!(kind_of_id("fvusb-r-1-2"), Some(UsbAttachedKind::Rule));
        assert_eq!(
            kind_of_id("fvusb-img-00ff"),
            Some(UsbAttachedKind::TestImage)
        );
        assert_eq!(kind_of_id("fvusb-1234-abcd"), Some(UsbAttachedKind::Manual));
        assert_eq!(kind_of_id("fvtools-dev"), None);
        let a = test_image_id(Path::new("/tmp/a.img"));
        assert_ne!(a, test_image_id(Path::new("/tmp/b.img")));
        let v = host_device_add("x", 1, 2, &Some((20, "1.2".into())));
        assert_eq!(v["hostbus"], 20);
        assert_eq!(v["hostport"], "1.2");
        assert_eq!(v["bus"], "xhci.0");
        assert!(host_device_add("x", 1, 2, &None).get("hostbus").is_none());
        let q = json!([{"name": "fvtools-dev"}, {"name": "fvusb-1-2"}, {"name": "fvusb-r-1-2"}]);
        assert_eq!(usb_ids(&q), vec!["fvusb-1-2", "fvusb-r-1-2"]);
    }

    #[test]
    fn appareils_captures_par_l_assistant() {
        let id = redir_id(0x0781, 0x5575, 20, "1.2");
        assert_eq!(id, "fvusb-x-0781-5575-20-1_2");
        assert_eq!(redir_ids_vid_pid(&id), Some((0x0781, 0x5575)));
        assert_eq!(redir_ids_vid_pid("fvusb-r-0781-5575"), None);
        assert_eq!(kind_of_id(&id), Some(UsbAttachedKind::Redir));
        assert_eq!(kind_of_id("fvusb-r-0781-5575"), Some(UsbAttachedKind::Rule));
        assert_eq!(
            kind_of_id("fvusb-0781-5575-20-1"),
            Some(UsbAttachedKind::Manual)
        );
        assert_eq!(redir_chardev(&id), "fvredir-fvusb-x-0781-5575-20-1_2");
        let add = redir_device_add(&id, &redir_chardev(&id));
        assert_eq!(add["driver"], "usb-redir");
        assert_eq!(add["bus"], XHCI_BUS);
        assert_eq!(add["chardev"], "fvredir-fvusb-x-0781-5575-20-1_2");
        let ch = redir_chardev_add("c", "fd1");
        assert_eq!(ch["backend"]["type"], "socket");
        assert_eq!(ch["backend"]["data"]["addr"]["type"], "fd");
        assert_eq!(ch["backend"]["data"]["addr"]["data"]["str"], "fd1");
        assert_eq!(ch["backend"]["data"]["server"], false);
        // `qom-list` : les périphériques capturés sont vus comme des fvusb-*
        let l = serde_json::json!([{ "name": id }, { "name": "autre" }]);
        assert_eq!(usb_ids(&l), vec![id]);
    }
}
