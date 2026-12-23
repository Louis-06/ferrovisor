//! Appareils du Mac branchés à la VM : ce que commandent `fv-usb-attach`, `fv-usb-detach` et
//! `fv-usb-list`. Ils survivent à un redémarrage de l'invité, qui recrée le contrôleur.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use fv_usb::UsbDevice;

use crate::dev::xhci::Hub;

struct Item {
    id: String,
    dev: Arc<dyn UsbDevice>,
    port: Option<usize>,
}

#[derive(Default)]
struct Registry {
    hub: Option<Hub>,
    items: Vec<Item>,
    watching: bool,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    hub: None,
    items: Vec::new(),
    watching: false,
});

/// Nouveau contrôleur (démarrage ou redémarrage de la machine) : on y rebranche tout.
pub fn set_hub(hub: Hub) {
    let mut r = REGISTRY.lock().unwrap();
    for i in &mut r.items {
        i.port = hub.attach(i.dev.clone());
    }
    r.hub = Some(hub);
}

pub fn attached() -> Vec<String> {
    let r = REGISTRY.lock().unwrap();
    r.items.iter().map(|i| i.id.clone()).collect()
}

/// Ouvre l'appareil et le branche. Peut attendre l'accord de l'utilisateur.
pub fn attach(id: &str) -> Result<(), String> {
    {
        let r = REGISTRY.lock().unwrap();
        if r.hub.is_none() {
            return Err("cette VM n'a pas de prises USB".into());
        }
        if r.items.iter().any(|i| i.id == id) {
            return Err("cet appareil est déjà branché à la VM".into());
        }
    }
    // Essais sans matériel : `fvctl usb attach <vm> essai` branche la manette simulée.
    let dev: Arc<dyn UsbDevice> = if id == "essai" && std::env::var_os("FV_VMM_USB_PAD").is_some() {
        Arc::new(fv_usb::hid::Gamepad::simulated())
    } else {
        fv_usb::open(id)?
    };
    plug(id, dev)
}

fn plug(id: &str, dev: Arc<dyn UsbDevice>) -> Result<(), String> {
    let mut r = REGISTRY.lock().unwrap();
    if r.items.iter().any(|i| i.id == id) {
        return Err("cet appareil est déjà branché à la VM".into());
    }
    let hub = r.hub.clone().ok_or("cette VM n'a pas de prises USB")?;
    let port = hub
        .attach(dev.clone())
        .ok_or("toutes les prises USB de la VM sont occupées")?;
    r.items.push(Item {
        id: id.into(),
        dev,
        port: Some(port),
    });
    if !r.watching {
        r.watching = true;
        let _ = std::thread::Builder::new()
            .name("usb-veille".into())
            .spawn(watch);
    }
    Ok(())
}

pub fn detach(id: &str) -> Result<(), String> {
    let (hub, item) = {
        let mut r = REGISTRY.lock().unwrap();
        let at = r
            .items
            .iter()
            .position(|i| i.id == id)
            .ok_or("cet appareil n'est pas branché à la VM")?;
        (r.hub.clone(), r.items.remove(at))
    };
    if let (Some(h), Some(p)) = (hub, item.port) {
        h.detach(p);
    }
    Ok(())
}

/// Retire de la VM les appareils débranchés du Mac.
fn watch() {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let gone: Vec<String> = {
            let mut r = REGISTRY.lock().unwrap();
            if r.items.is_empty() {
                r.watching = false;
                return;
            }
            r.items
                .iter()
                .filter(|i| i.dev.gone())
                .map(|i| i.id.clone())
                .collect()
        };
        for id in gone {
            let _ = detach(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::xhci::Xhci;
    use fv_usb::{Speed, UsbError};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Toy(AtomicBool);
    impl UsbDevice for Toy {
        fn speed(&self) -> Speed {
            Speed::High
        }
        fn control(&self, _: [u8; 8], _: &mut [u8]) -> Result<usize, UsbError> {
            Err(UsbError::Stall)
        }
        fn transfer(&self, _: u8, _: &mut [u8]) -> Result<usize, UsbError> {
            Err(UsbError::Stall)
        }
        fn abort(&self, _: u8) {}
        fn gone(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }
    struct Irq;
    impl crate::bus::IrqLine for Irq {
        fn set_level(&self, _: bool) {}
    }
    fn controller() -> Xhci {
        let mem = Arc::new(crate::mem::GuestMemory::new(0x4000_0000, 1 << 20).unwrap());
        Xhci::new(mem, Arc::new(Irq), Arc::new(crate::msi::NullMsi))
    }

    /// Un seul test : le registre est commun au processus.
    #[test]
    fn branchement_redemarrage_et_depart() {
        assert!(attach("hid:1").unwrap_err().contains("prises"));
        let a = controller();
        set_hub(a.hub());
        assert!(attach("hid:1").is_err());
        let toy = Arc::new(Toy(AtomicBool::new(false)));
        plug("x", toy.clone()).unwrap();
        assert!(plug("x", toy.clone()).unwrap_err().contains("déjà"));
        assert_eq!(
            (attached(), a.hub().attached().len()),
            (vec!["x".into()], 1)
        );
        // L'invité redémarre : nouveau contrôleur, même appareil.
        drop(a);
        let b = controller();
        set_hub(b.hub());
        assert_eq!(b.hub().attached().len(), 1);
        for i in 0..3 {
            plug(&i.to_string(), toy.clone()).unwrap();
        }
        assert!(plug("y", toy.clone()).unwrap_err().contains("occupées"));
        detach("0").unwrap();
        assert!(detach("0").is_err());
        toy.0.store(true, Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        while !attached().is_empty() {
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(b.hub().attached().is_empty());
    }
}
