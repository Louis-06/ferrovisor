//! USB (phase 9) : brancher un appareil USB du Mac dans une VM, à chaud, et règles « toujours
//! connecter ». Voir `docs/phase-9.md`.

use std::path::Path;
use std::time::{Duration, Instant};

use fv_backend::usb::{
    self, CaptureSupport, Eligibility, UsbAttachSpec, UsbAttached, UsbHostDevice, UsbSelector,
};
use fv_backend::VmState;
use fv_config::{UsbRule, VmBundle, DEFAULT_XHCI_PORTS, MAX_XHCI_PORTS};
use serde::Serialize;
use tracing::{info, warn};

use crate::{CoreError, Manager, VmInfo};

/// Nom de VM acceptable par l'assistant USB (étiquette de journal : `[A-Za-z0-9._-]`, 64 max).
fn helper_label(vm: &str) -> String {
    let s: String = vm
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(fv_usb_proto::MAX_VM_NAME)
        .collect();
    if s.is_empty() {
        "vm".into()
    } else {
        s
    }
}

/// Un appareil doit-il passer par l'assistant privilégié ? Oui si l'assistant est utilisable pour
/// cette VM et que macOS a un pilote sur une de ses interfaces. Les autres restent en `usb-host`
/// (sans privilège, sans détour).
fn needs_redir(caps: &CaptureSupport, dev: &UsbHostDevice) -> bool {
    caps.via_helper && dev.interfaces.iter().any(|i| i.has_driver)
}

/// Délai laissé à QEMU pour ouvrir l'appareil du Mac après `device_add`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);

/// Un appareil du Mac, son verdict de sécurité et son état par rapport à une VM.
#[derive(Debug, Clone, Serialize)]
pub struct UsbHostEntry {
    pub device: UsbHostDevice,
    pub eligibility: Eligibility,
    /// Volumes montés sur le Mac (stockage) : à démonter avant de connecter.
    pub mounted: Vec<String>,
    /// Connecté à la VM demandée (appareil pris par QEMU).
    pub attached: bool,
    /// Une règle « toujours connecter » de la VM demandée le désigne.
    pub rule: bool,
}

/// Options de `usb_attach`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UsbAttachOptions {
    /// Démonte les volumes macOS d'un stockage avant de le connecter.
    pub unmount: bool,
    /// Autorise les appareils Apple (iPhone, iPad) ; jamais les claviers ni les souris.
    pub allow_apple: bool,
    /// Tente quand même la connexion d'un appareil sur lequel macOS a un pilote (sans capture
    /// possible) : libusb réussit parfois (appareil sans vrai pilote exclusif, ex. Billboard) ;
    /// si QEMU ne peut pas réserver l'interface, l'appareil est retiré. Jamais pour les appareils
    /// refusés (clavier, souris, hub, réseau, Apple).
    pub force: bool,
}

/// État USB d'une VM.
#[derive(Debug, Clone, Serialize)]
pub struct UsbStatus {
    pub running: bool,
    pub ports: u8,
    pub rules: Vec<UsbRule>,
    /// La VM démarre avec le QEMU usbredir (`fvctl usb <vm> redir on`).
    pub redir: bool,
    /// Appareils de Ferrovisor sur le xHCI (VM en marche).
    pub attached: Vec<UsbAttached>,
    pub capture: CaptureSupport,
}

/// Résultat d'un branchement.
#[derive(Debug, Clone, Serialize)]
pub struct UsbAttachResult {
    pub id: String,
    pub device: Option<UsbHostDevice>,
}

impl Manager {
    fn running_bundle(&self, name: &str) -> Result<VmBundle, CoreError> {
        let bundle = self.existing_bundle(name)?;
        if self.backend.status(&bundle) != VmState::Running {
            return Err(CoreError::Backend(fv_backend::BackendError::NotRunning));
        }
        Ok(bundle)
    }

    /// Appareils USB du Mac avec leur verdict de sécurité. Avec `vm`, indique ceux qui sont
    /// connectés à cette VM ou désignés par ses règles.
    pub fn usb_host_report(
        &self,
        vm: Option<&str>,
        allow_apple: bool,
    ) -> Result<Vec<UsbHostEntry>, CoreError> {
        let devices = self.backend.usb_host_devices()?;
        let (caps, rules, attached) = match vm {
            Some(n) => {
                let b = self.existing_bundle(n)?;
                let cfg = b.load()?;
                let att = if self.backend.status(&b) == VmState::Running {
                    self.backend.usb_list(&b).unwrap_or_default()
                } else {
                    Vec::new()
                };
                (self.backend.usb_capture_support(&b), cfg.usb.rules, att)
            }
            None => (usb::default_capture_support(), Vec::new(), Vec::new()),
        };
        Ok(devices
            .into_iter()
            .map(|d| {
                let eligibility = usb::eligibility(&d, &caps, allow_apple);
                let mounted = if d.is_storage() {
                    self.backend.usb_mounted_volumes(&d.bsd_names)
                } else {
                    Vec::new()
                };
                let is_attached = attached.iter().any(|a| {
                    a.connected
                        && a.vendor_id == Some(d.vendor_id)
                        && a.product_id == Some(d.product_id)
                });
                let rule = rules
                    .iter()
                    .any(|r| r.vendor_id == d.vendor_id && r.product_id == d.product_id);
                UsbHostEntry {
                    device: d,
                    eligibility,
                    mounted,
                    attached: is_attached,
                    rule,
                }
            })
            .collect())
    }

    /// Ports, règles et appareils branchés d'une VM.
    pub fn usb_status(&self, name: &str) -> Result<UsbStatus, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let cfg = bundle.load()?;
        let running = self.backend.status(&bundle) == VmState::Running;
        Ok(UsbStatus {
            running,
            ports: cfg.usb.ports,
            rules: cfg.usb.rules,
            redir: cfg.usb.redir,
            attached: if running {
                self.backend.usb_list(&bundle)?
            } else {
                Vec::new()
            },
            capture: self.backend.usb_capture_support(&bundle),
        })
    }

    /// Connecte un appareil du Mac à une VM en marche (branchement à chaud sur le xHCI).
    pub fn usb_attach(
        &self,
        name: &str,
        selector: &UsbSelector,
        opts: UsbAttachOptions,
    ) -> Result<UsbAttachResult, CoreError> {
        let bundle = self.running_bundle(name)?;
        let devices = self.backend.usb_host_devices()?;
        let dev = selector.resolve(&devices)?.clone();
        let caps = self.backend.usb_capture_support(&bundle);
        match usb::eligibility(&dev, &caps, opts.allow_apple) {
            Eligibility::Ok => {}
            Eligibility::NeedsCapture(_) if opts.force => {}
            Eligibility::Refused(r) => {
                return Err(CoreError::Usb(format!("{} : {r}", dev.display_name())))
            }
            Eligibility::NeedsCapture(r) => {
                return Err(CoreError::Usb(format!(
                    "{} : {r} (--force tente quand même ; QEMU retire l'appareil s'il ne peut pas \
                     le réserver)",
                    dev.display_name()
                )))
            }
        }
        if dev.is_storage() {
            let mounted = self.backend.usb_mounted_volumes(&dev.bsd_names);
            if !mounted.is_empty() {
                if !opts.unmount {
                    return Err(CoreError::Usb(format!(
                        "{} a des volumes montés sur le Mac ({}) : démontez-les d'abord \
                         (--unmount le fait pour vous ; rien n'est écrit tant qu'ils sont montés)",
                        dev.display_name(),
                        mounted.join(", ")
                    )));
                }
                self.backend.usb_unmount(&dev.bsd_names)?;
            }
        }
        let spec = if needs_redir(&caps, &dev) {
            UsbAttachSpec::Redir {
                vendor_id: dev.vendor_id,
                product_id: dev.product_id,
                bus: dev.bus(),
                ports: dev.port_path(),
                vm: helper_label(name),
            }
        } else {
            UsbAttachSpec::Host {
                vendor_id: dev.vendor_id,
                product_id: dev.product_id,
                location: Some((dev.bus(), dev.port_path())),
                rule: false,
            }
        };
        let id = self.backend.usb_attach(&bundle, &spec)?;
        // `device_add` réussit même si QEMU ne peut pas ouvrir l'appareil (pilote macOS) :
        // on vérifie qu'il est vraiment pris, sinon on le retire pour ne rien laisser en suspens.
        if !self.wait_connected(&bundle, &id) {
            let _ = self.backend.usb_detach(&bundle, &id);
            let why = if id.starts_with("fvusb-x-") {
                "l'appareil capturé par l'assistant USB n'a pas répondu en usbredir (voir \
                 /Library/Logs/Ferrovisor/usb-helper.log et logs/qemu.log de la VM)"
            } else {
                "le journal de la VM, logs/qemu.log, donne la raison de libusb ; typiquement un \
                 pilote macOS déjà actif sur l'appareil"
            };
            return Err(CoreError::Usb(format!(
                "QEMU n'a pas pu prendre {} ({why})",
                dev.display_name()
            )));
        }
        info!(vm = name, id, "appareil USB connecté");
        Ok(UsbAttachResult {
            id,
            device: Some(dev),
        })
    }

    fn wait_connected(&self, bundle: &VmBundle, id: &str) -> bool {
        let start = Instant::now();
        loop {
            let ok = self
                .backend
                .usb_list(bundle)
                .map(|l| l.iter().any(|a| a.id == id && a.connected))
                .unwrap_or(false);
            if ok {
                return true;
            }
            if start.elapsed() >= CONNECT_TIMEOUT {
                return false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Connecte une image disque jetable comme clé USB virtuelle (`usb-storage`) : appareil de
    /// test passant par le même chemin de branchement à chaud.
    pub fn usb_attach_test_image(
        &self,
        name: &str,
        image: &Path,
    ) -> Result<UsbAttachResult, CoreError> {
        let bundle = self.running_bundle(name)?;
        let path = std::fs::canonicalize(image).map_err(|e| CoreError::Io {
            context: format!("image {}", image.display()),
            source: e,
        })?;
        if !path.is_file() {
            return Err(CoreError::Usb(format!(
                "{} n'est pas un fichier",
                path.display()
            )));
        }
        let id = self
            .backend
            .usb_attach(&bundle, &UsbAttachSpec::TestImage { path })?;
        Ok(UsbAttachResult { id, device: None })
    }

    /// Rend un appareil au Mac. `target` : `vvvv:pppp`, `bus-ports`, un identifiant `fvusb-…`,
    /// ou `all`. Renvoie les identifiants retirés.
    pub fn usb_detach(&self, name: &str, target: &str) -> Result<Vec<String>, CoreError> {
        let bundle = self.running_bundle(name)?;
        let attached = self.backend.usb_list(&bundle)?;
        let ids: Vec<String> = if target == "all" {
            attached.iter().map(|a| a.id.clone()).collect()
        } else if target.starts_with(usb::USB_ID_PREFIX) {
            attached
                .iter()
                .filter(|a| a.id == target)
                .map(|a| a.id.clone())
                .collect()
        } else {
            match UsbSelector::parse(target)? {
                UsbSelector::VidPid(v, p) => attached
                    .iter()
                    .filter(|a| a.vendor_id == Some(v) && a.product_id == Some(p))
                    .map(|a| a.id.clone())
                    .collect(),
                UsbSelector::Location { bus, ports } => {
                    // Un seul appareil du Mac peut avoir cet emplacement : on retrouve son vid:pid.
                    let host = self.backend.usb_host_devices()?;
                    let dev = host
                        .iter()
                        .find(|d| d.bus() == bus && d.port_path() == ports);
                    let id = dev.map(|d| {
                        usb::manual_id(d.vendor_id, d.product_id, &Some((bus, ports.clone())))
                    });
                    attached
                        .iter()
                        .filter(|a| Some(&a.id) == id.as_ref())
                        .map(|a| a.id.clone())
                        .collect()
                }
            }
        };
        if ids.is_empty() {
            return Err(CoreError::Usb(format!(
                "aucun appareil « {target} » n'est connecté à {name} (`fvctl usb {name} status`)"
            )));
        }
        for id in &ids {
            self.backend.usb_detach(&bundle, id)?;
        }
        Ok(ids)
    }

    /// Ajoute la règle « toujours connecter cet appareil à cette VM » (persistée ; effective tout
    /// de suite si la VM tourne).
    pub fn usb_rule_add(
        &self,
        name: &str,
        selector: &UsbSelector,
        allow_apple: bool,
        force: bool,
    ) -> Result<UsbRule, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        let host = self.backend.usb_host_devices().unwrap_or_default();
        let present = host.iter().find(|d| selector.matches(d)).cloned();
        let (vendor_id, product_id, label) = match (&present, selector) {
            (Some(d), _) => (d.vendor_id, d.product_id, d.display_name()),
            (None, UsbSelector::VidPid(v, p)) => (*v, *p, String::new()),
            (None, UsbSelector::Location { .. }) => {
                return Err(CoreError::Usb(
                    "aucun appareil à cet emplacement : désignez l'appareil par vvvv:pppp ou \
                     branchez-le d'abord"
                        .into(),
                ))
            }
        };
        if let Some(d) = &present {
            let caps = self.backend.usb_capture_support(&bundle);
            match usb::eligibility(d, &caps, allow_apple) {
                Eligibility::Ok => {}
                Eligibility::NeedsCapture(_) if force => {}
                Eligibility::Refused(r) | Eligibility::NeedsCapture(r) => {
                    return Err(CoreError::Usb(format!("{} : {r}", d.display_name())))
                }
            }
        } else if vendor_id == usb::APPLE_VENDOR_ID && !allow_apple {
            return Err(CoreError::Usb(
                "appareil Apple : refusé par prudence (--allow-apple)".into(),
            ));
        }
        if config
            .usb
            .rules
            .iter()
            .any(|r| r.vendor_id == vendor_id && r.product_id == product_id)
        {
            return Err(CoreError::Usb(format!(
                "une règle existe déjà pour {vendor_id:04x}:{product_id:04x}"
            )));
        }
        let rule = UsbRule {
            vendor_id,
            product_id,
            name: label,
        };
        config.usb.rules.push(rule.clone());
        bundle.save(&config)?;
        if self.backend.status(&bundle) == VmState::Running {
            let caps = self.backend.usb_capture_support(&bundle);
            match present.as_ref().filter(|d| needs_redir(&caps, d)) {
                // Appareil avec pilote macOS : capturé tout de suite par l'assistant.
                Some(d) => {
                    let spec = UsbAttachSpec::Redir {
                        vendor_id,
                        product_id,
                        bus: d.bus(),
                        ports: d.port_path(),
                        vm: helper_label(name),
                    };
                    self.backend.usb_attach(&bundle, &spec)?;
                }
                None => {
                    let spec = UsbAttachSpec::Host {
                        vendor_id,
                        product_id,
                        location: None,
                        rule: true,
                    };
                    self.backend.usb_attach(&bundle, &spec)?;
                }
            }
        }
        Ok(rule)
    }

    /// Applique les règles « toujours connecter » aux appareils **avec pilote macOS** présents
    /// (phase 9b : ceux-ci ne passent pas par le `usb-host` des règles mais par l'assistant
    /// privilégié). À appeler au démarrage de la VM et quand un appareil est branché. Renvoie
    /// les identifiants connectés ; les échecs sont journalisés (un appareil refusé ou déjà pris
    /// n'est pas une erreur).
    pub fn usb_apply_rules(&self, name: &str) -> Result<Vec<String>, CoreError> {
        let bundle = self.running_bundle(name)?;
        let cfg = bundle.load()?;
        if cfg.usb.rules.is_empty() || !cfg.usb.redir {
            return Ok(Vec::new());
        }
        let caps = self.backend.usb_capture_support(&bundle);
        if !caps.via_helper {
            return Ok(Vec::new());
        }
        let attached = self.backend.usb_list(&bundle).unwrap_or_default();
        let mut done = Vec::new();
        for dev in self.backend.usb_host_devices()? {
            let is_rule = cfg
                .usb
                .rules
                .iter()
                .any(|r| r.vendor_id == dev.vendor_id && r.product_id == dev.product_id);
            let id = usb::redir_id(dev.vendor_id, dev.product_id, dev.bus(), &dev.port_path());
            if !is_rule || !needs_redir(&caps, &dev) || attached.iter().any(|a| a.id == id) {
                continue;
            }
            if !matches!(usb::eligibility(&dev, &caps, false), Eligibility::Ok) {
                warn!(device = %dev.display_name(), "règle USB : appareil refusé");
                continue;
            }
            if dev.is_storage() && !self.backend.usb_mounted_volumes(&dev.bsd_names).is_empty() {
                // Jamais de démontage automatique : l'utilisateur doit le demander.
                warn!(device = %dev.display_name(), "règle USB : volumes montés, démontez-les");
                continue;
            }
            let spec = UsbAttachSpec::Redir {
                vendor_id: dev.vendor_id,
                product_id: dev.product_id,
                bus: dev.bus(),
                ports: dev.port_path(),
                vm: helper_label(name),
            };
            match self.backend.usb_attach(&bundle, &spec) {
                Ok(id) => {
                    info!(vm = name, id, "règle USB : appareil capturé");
                    done.push(id);
                }
                Err(e) => warn!(device = %dev.display_name(), %e, "règle USB : capture impossible"),
            }
        }
        Ok(done)
    }

    /// Active ou désactive l'USB capturé (VM arrêtée) : la VM démarre alors avec le QEMU
    /// usbredir et peut recevoir des appareils avec pilote macOS par l'assistant privilégié.
    pub fn set_usb_redir(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        let mut config = bundle.load()?;
        if config.usb.redir != on {
            config.usb.redir = on;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Retire une règle (et l'appareil de la règle de la VM en marche, qui revient au Mac).
    pub fn usb_rule_remove(
        &self,
        name: &str,
        selector: &UsbSelector,
    ) -> Result<UsbRule, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        let host = self.backend.usb_host_devices().unwrap_or_default();
        let hit = |r: &UsbRule| match selector {
            UsbSelector::VidPid(v, p) => r.vendor_id == *v && r.product_id == *p,
            UsbSelector::Location { .. } => host.iter().any(|d| {
                selector.matches(d) && d.vendor_id == r.vendor_id && d.product_id == r.product_id
            }),
        };
        let Some(pos) = config.usb.rules.iter().position(hit) else {
            return Err(CoreError::Usb("aucune règle ne correspond".into()));
        };
        let rule = config.usb.rules.remove(pos);
        bundle.save(&config)?;
        if self.backend.status(&bundle) == VmState::Running {
            let id = usb::rule_id(rule.vendor_id, rule.product_id);
            if self
                .backend
                .usb_list(&bundle)
                .map(|l| l.iter().any(|a| a.id == id))
                .unwrap_or(false)
            {
                self.backend.usb_detach(&bundle, &id)?;
            }
        }
        Ok(rule)
    }

    /// Nombre de ports du xHCI (VM arrêtée) : 4 à 15. Change le matériel (les instantanés à
    /// chaud existants ne se rechargeront plus).
    pub fn set_usb_ports(&self, name: &str, ports: u8) -> Result<VmInfo, CoreError> {
        if !(DEFAULT_XHCI_PORTS..=MAX_XHCI_PORTS).contains(&ports) {
            return Err(CoreError::Usb(format!(
                "nombre de ports invalide : {ports} ({DEFAULT_XHCI_PORTS} à {MAX_XHCI_PORTS})"
            )));
        }
        let bundle = self.existing_bundle(name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        let mut config = bundle.load()?;
        if config.usb.ports != ports {
            config.usb.ports = ports;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req};
    use fv_backend::usb::UsbInterface;

    fn dev(vid: u16, pid: u16, loc: u32, ifaces: &[(u8, u8, u8, bool)]) -> UsbHostDevice {
        UsbHostDevice {
            vendor_id: vid,
            product_id: pid,
            vendor_name: "Fab".into(),
            product_name: format!("Appareil {pid:x}"),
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

    fn serie() -> UsbHostDevice {
        dev(0x1234, 0x0001, 0x1410_0000, &[(0xff, 0, 0, false)])
    }

    fn cle() -> UsbHostDevice {
        let mut d = dev(0x0781, 0x5575, 0x1420_0000, &[(8, 6, 0x50, true)]);
        d.bsd_names = vec!["disk4".into(), "disk4s1".into()];
        d
    }

    fn setup() -> (tempfile::TempDir, Manager, crate::testutil::FakeBackend) {
        let dir = tempfile::tempdir().unwrap();
        let (m, fake) = manager(dir.path());
        m.create(req("v")).unwrap();
        fake.set_usb_host(vec![serie(), cle()]);
        (dir, m, fake)
    }

    fn sel(s: &str) -> UsbSelector {
        UsbSelector::parse(s).unwrap()
    }

    #[test]
    fn les_nouvelles_vm_ont_8_ports() {
        let (_d, m, _f) = setup();
        assert_eq!(m.get("v").unwrap().config.usb.ports, 8);
        // Un ancien config.json (sans section usb) garde les 4 ports d'origine.
        let old: fv_config::VmConfig = serde_json::from_str(
            &serde_json::to_string(&m.get("v").unwrap().config)
                .unwrap()
                .replace(r#""usb":{"ports":8,"rules":[],"redir":false},"#, ""),
        )
        .unwrap();
        assert_eq!(old.usb.ports, 4);
    }

    #[test]
    fn attache_et_detache_un_appareil_sans_pilote() {
        let (_d, m, fake) = setup();
        m.start("v").unwrap();
        let r = m
            .usb_attach("v", &sel("1234:0001"), Default::default())
            .unwrap();
        assert_eq!(r.id, "fvusb-1234-0001-20-1");
        let st = m.usb_status("v").unwrap();
        assert_eq!(st.attached.len(), 1);
        let rep = m.usb_host_report(Some("v"), false).unwrap();
        assert!(
            rep.iter()
                .find(|e| e.device.product_id == 1)
                .unwrap()
                .attached
        );
        assert!(m
            .usb_attach("v", &sel("20-1"), Default::default())
            .unwrap_err()
            .to_string()
            .contains("déjà"));
        assert_eq!(
            m.usb_detach("v", "20-1").unwrap(),
            vec!["fvusb-1234-0001-20-1"]
        );
        assert!(fake.usb_attached_ids().is_empty());
        assert!(m.usb_detach("v", "20-1").is_err());
    }

    #[test]
    fn appareil_avec_pilote_par_l_assistant() {
        let (_d, m, fake) = setup();
        m.start("v").unwrap();
        // Sans assistant : la clé (pilote macOS) est indisponible, comme avant.
        assert!(m
            .usb_attach("v", &sel("0781:5575"), Default::default())
            .is_err());
        // Assistant prêt : la clé passe par usbredir (démontage demandé), la carte série non.
        fake.set_usb_helper(true);
        fake.set_usb_mounted(&["/Volumes/X"]);
        let opts = UsbAttachOptions {
            unmount: true,
            ..Default::default()
        };
        let r = m.usb_attach("v", &sel("0781:5575"), opts).unwrap();
        assert_eq!(r.id, "fvusb-x-0781-5575-20-2");
        let r2 = m
            .usb_attach("v", &sel("1234:0001"), Default::default())
            .unwrap();
        assert_eq!(r2.id, "fvusb-1234-0001-20-1");
        let specs = fake.usb_specs();
        assert!(matches!(specs.last().unwrap(), UsbAttachSpec::Host { .. }));
        assert!(specs.iter().any(|s| matches!(
            s,
            UsbAttachSpec::Redir { bus: 20, ports, vm, .. } if ports == "2" && vm == "v"
        )));
        // statut et détachement par vid:pid
        let st = m.usb_status("v").unwrap();
        assert!(st
            .attached
            .iter()
            .any(|a| a.kind == fv_backend::usb::UsbAttachedKind::Redir));
        assert_eq!(
            m.usb_detach("v", "0781:5575").unwrap(),
            vec!["fvusb-x-0781-5575-20-2"]
        );
    }

    #[test]
    fn regles_des_appareils_avec_pilote() {
        let (_d, m, fake) = setup();
        fake.set_usb_helper(true);
        // VM non configurée « usb capturé » : rien à appliquer.
        m.start("v").unwrap();
        m.usb_rule_add("v", &sel("0781:5575"), false, false)
            .unwrap();
        // la règle d'un appareil avec pilote est capturée tout de suite par l'assistant
        assert!(fake
            .usb_attached_ids()
            .contains(&"fvusb-x-0781-5575-20-2".to_string()));
        assert!(m.usb_apply_rules("v").unwrap().is_empty());
        m.stop("v", false).unwrap();
        m.set_usb_redir("v", true).unwrap();
        assert!(m.get("v").unwrap().config.usb.redir);
        m.start("v").unwrap();
        // au démarrage, la règle est appliquée (le faux backend oublie tout à l'arrêt)
        assert!(fake
            .usb_attached_ids()
            .contains(&"fvusb-x-0781-5575-20-2".to_string()));
        // idempotent
        assert!(m.usb_apply_rules("v").unwrap().is_empty());
        // le réglage ne change pas VM en marche
        assert!(m.set_usb_redir("v", false).is_err());
    }

    #[test]
    fn refus_de_securite() {
        let (_d, m, fake) = setup();
        m.start("v").unwrap();
        fake.set_usb_host(vec![
            dev(0x046d, 1, 0x1410_0000, &[(3, 1, 1, true)]),
            dev(0x05ac, 2, 0x1420_0000, &[(0xff, 0, 0, false)]),
            cle(),
        ]);
        let e = m
            .usb_attach("v", &sel("046d:0001"), Default::default())
            .unwrap_err();
        assert!(e.to_string().contains("clavier"), "{e}");
        let e = m
            .usb_attach("v", &sel("05ac:0002"), Default::default())
            .unwrap_err();
        assert!(e.to_string().contains("Apple"), "{e}");
        // Autorisé explicitement : un iPhone/iPad.
        m.usb_attach(
            "v",
            &sel("05ac:0002"),
            UsbAttachOptions {
                allow_apple: true,
                ..Default::default()
            },
        )
        .unwrap();
        // Stockage : macOS a un pilote et la capture n'est pas possible.
        let e = m
            .usb_attach("v", &sel("0781:5575"), Default::default())
            .unwrap_err();
        assert!(e.to_string().contains("pilote"), "{e}");
        assert_eq!(fake.usb_attached_ids().len(), 1);
    }

    #[test]
    fn stockage_demonte_avant_connexion() {
        let (_d, m, fake) = setup();
        m.start("v").unwrap();
        fake.set_usb_capture(true);
        fake.set_usb_mounted(&["/Volumes/CLE"]);
        let e = m
            .usb_attach("v", &sel("0781:5575"), Default::default())
            .unwrap_err();
        assert!(e.to_string().contains("/Volumes/CLE"), "{e}");
        assert!(fake.usb_attached_ids().is_empty());
        // Démontage refusé (fichier ouvert) : rien n'est connecté.
        fake.fail("usb_unmount");
        let opts = UsbAttachOptions {
            unmount: true,
            ..Default::default()
        };
        assert!(m.usb_attach("v", &sel("0781:5575"), opts).is_err());
        assert!(fake.usb_attached_ids().is_empty());
        fake.clear_failures();
        m.usb_attach("v", &sel("0781:5575"), opts).unwrap();
        assert_eq!(fake.usb_attached_ids(), vec!["fvusb-0781-5575-20-2"]);
    }

    #[test]
    fn appareil_que_qemu_n_a_pas_pu_ouvrir_est_retire() {
        let (_d, m, fake) = setup();
        m.start("v").unwrap();
        fake.fail("usb_open");
        let e = m
            .usb_attach("v", &sel("1234:0001"), Default::default())
            .unwrap_err();
        assert!(e.to_string().contains("n'a pas pu prendre"), "{e}");
        assert!(fake.usb_attached_ids().is_empty());
    }

    #[test]
    fn exige_une_vm_en_marche() {
        let (_d, m, _f) = setup();
        assert!(matches!(
            m.usb_attach("v", &sel("1234:0001"), Default::default()),
            Err(CoreError::Backend(fv_backend::BackendError::NotRunning))
        ));
        assert!(m.usb_detach("v", "all").is_err());
        let st = m.usb_status("v").unwrap();
        assert!(!st.running && st.attached.is_empty());
    }

    #[test]
    fn regles_persistantes() {
        let (_d, m, fake) = setup();
        let r = m
            .usb_rule_add("v", &sel("1234:0001"), false, false)
            .unwrap();
        assert_eq!((r.vendor_id, r.product_id), (0x1234, 1));
        assert_eq!(r.name, "Appareil 1");
        assert_eq!(m.usb_status("v").unwrap().rules.len(), 1);
        assert!(m
            .usb_rule_add("v", &sel("1234:0001"), false, false)
            .is_err());
        // Appareil absent : règle acceptée par vid:pid, pas par emplacement.
        m.usb_rule_add("v", &sel("abcd:0002"), false, false)
            .unwrap();
        assert!(m.usb_rule_add("v", &sel("30-9"), false, false).is_err());
        // Refus de sécurité aussi pour une règle.
        fake.set_usb_host(vec![dev(0x046d, 1, 0x1410_0000, &[(3, 1, 2, true)])]);
        assert!(m
            .usb_rule_add("v", &sel("046d:0001"), false, false)
            .is_err());
        assert!(m
            .usb_rule_add("v", &sel("05ac:9999"), false, false)
            .is_err());
        // Règle ajoutée VM en marche : appareil de règle créé tout de suite ; retiré avec la règle.
        m.start("v").unwrap();
        m.usb_rule_add("v", &sel("beef:0003"), false, false)
            .unwrap();
        assert_eq!(fake.usb_attached_ids(), vec!["fvusb-r-beef-0003"]);
        m.usb_rule_remove("v", &sel("beef:0003")).unwrap();
        assert!(fake.usb_attached_ids().is_empty());
        assert_eq!(m.usb_status("v").unwrap().rules.len(), 2);
        assert!(m.usb_rule_remove("v", &sel("beef:0003")).is_err());
    }

    #[test]
    fn image_de_test() {
        let (d, m, fake) = setup();
        let img = d.path().join("usb.img");
        std::fs::write(&img, vec![0u8; 4096]).unwrap();
        assert!(m.usb_attach_test_image("v", &img).is_err()); // VM arrêtée
        m.start("v").unwrap();
        let r = m.usb_attach_test_image("v", &img).unwrap();
        assert!(r.id.starts_with("fvusb-img-"));
        assert!(m
            .usb_attach_test_image("v", &d.path().join("absent.img"))
            .is_err());
        assert_eq!(m.usb_detach("v", "all").unwrap(), vec![r.id]);
        assert!(fake.usb_attached_ids().is_empty());
    }

    #[test]
    fn ports_du_xhci() {
        let (_d, m, _f) = setup();
        assert_eq!(m.set_usb_ports("v", 12).unwrap().config.usb.ports, 12);
        assert!(m.set_usb_ports("v", 3).is_err());
        assert!(m.set_usb_ports("v", 16).is_err());
        m.start("v").unwrap();
        assert!(matches!(
            m.set_usb_ports("v", 8),
            Err(CoreError::Running(_))
        ));
    }
}
