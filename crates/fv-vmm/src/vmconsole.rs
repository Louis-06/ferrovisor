//! La [`Console`] d'une machine : image (ramfb ou virtio-gpu), entrées virtio et voyants.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use crate::console::{Console, CursorShape, FrameRef};
use crate::dev::ged::GedHandle;
use crate::dev::ramfb::Ramfb;
use crate::dev::virtio_gpu::GpuHandle;
use crate::dev::virtio_input::{
    InputEvent, InputHandle, ABS_MAX, ABS_X, ABS_Y, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, EV_ABS,
    EV_KEY, EV_REL, REL_HWHEEL, REL_WHEEL,
};

/// Entrées de la machine : clavier et tablette virtio (absentes sans `--input`).
#[derive(Default)]
pub struct Inputs {
    pub keyboard: Option<InputHandle>,
    pub tablet: Option<InputHandle>,
    /// Windows avec plusieurs écrans : clics et molette hors de l'écran principal (l'agent y place le curseur).
    pub mouse: Option<InputHandle>,
}

pub struct VmConsole {
    pub ramfb: Arc<Ramfb>,
    pub gpu: Option<GpuHandle>,
    /// Écrans supplémentaires.
    pub extra: Vec<GpuHandle>,
    pub inputs: Inputs,
    pub ged: GedHandle,
    leds: Arc<AtomicU8>,
    leds_known: Arc<AtomicBool>,
    buttons: Mutex<u8>,
    ramfb_frame: Mutex<Vec<u8>>,
}

impl VmConsole {
    pub fn new(
        ramfb: Arc<Ramfb>,
        gpu: Option<GpuHandle>,
        extra: Vec<GpuHandle>,
        inputs: Inputs,
        ged: GedHandle,
        leds: Arc<AtomicU8>,
        leds_known: Arc<AtomicBool>,
    ) -> Self {
        Self {
            ramfb,
            gpu,
            extra,
            inputs,
            ged,
            leds,
            leds_known,
            buttons: Mutex::new(0),
            ramfb_frame: Mutex::new(Vec::new()),
        }
    }

    /// Coordonnée absolue de la tablette (0 à `ABS_MAX`) pour un pixel `v` d'un écran de `size`.
    fn abs(v: u32, size: u32) -> i32 {
        if size <= 1 {
            return 0;
        }
        (u64::from(v.min(size - 1)) * u64::from(ABS_MAX) / u64::from(size - 1)) as i32
    }

    /// Pointeur sur l'écran `screen`, vu par le client à la taille `view`.
    fn pointer_on(&self, screen: usize, at: (u32, u32), buttons: u8, view: (u32, u32)) {
        // Windows : la tablette ne couvre que l'écran principal.
        let away = screen > 0 && self.inputs.mouse.is_some();
        let device = if away {
            &self.inputs.mouse
        } else {
            &self.inputs.tablet
        };
        let Some(device) = device else { return };
        let mut ev = Vec::new();
        if !away {
            let (x, y) = if self.extra.is_empty() || self.inputs.mouse.is_some() {
                (Self::abs(at.0, view.0), Self::abs(at.1, view.1))
            } else {
                let sizes: Vec<_> = self
                    .gpu
                    .iter()
                    .chain(&self.extra)
                    .map(GpuHandle::size)
                    .collect();
                crate::screens::place(&crate::screens::layout(), &sizes, screen, at, view)
            };
            ev.push(InputEvent::new(EV_ABS, ABS_X, x));
            ev.push(InputEvent::new(EV_ABS, ABS_Y, y));
        }
        let mut prev = self.buttons.lock().unwrap();
        let changed = *prev ^ buttons;
        // RFB : bit 0 gauche, 1 milieu, 2 droit, 3/4 molette haut/bas, 5/6 molette gauche/droite.
        for (bit, code) in [(0u8, BTN_LEFT), (1, BTN_MIDDLE), (2, BTN_RIGHT)] {
            if changed & (1 << bit) != 0 {
                ev.push(InputEvent::new(
                    EV_KEY,
                    code,
                    i32::from(buttons & (1 << bit) != 0),
                ));
            }
        }
        // La molette est un « bouton » dont seul l'appui compte (un cran par appui).
        let pressed = changed & buttons;
        for (bit, code, value) in [
            (3u8, REL_WHEEL, 1),
            (4, REL_WHEEL, -1),
            (5, REL_HWHEEL, -1),
            (6, REL_HWHEEL, 1),
        ] {
            if pressed & (1 << bit) != 0 {
                ev.push(InputEvent::new(EV_REL, code, value));
            }
        }
        *prev = buttons;
        drop(prev);
        if !ev.is_empty() {
            device.send(&ev);
        }
    }
}

impl Console for VmConsole {
    fn generation(&self) -> Option<u64> {
        // Sans écran virtio actif (firmware, démarrage), on retombe sur ramfb, sans compteur.
        self.gpu
            .as_ref()
            .filter(|g| g.has_frame())
            .map(GpuHandle::generation)
    }

    fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
        if let Some(g) = self.gpu.as_ref().filter(|g| g.has_frame()) {
            return g.with_frame(f);
        }
        let mut buf = self.ramfb_frame.lock().unwrap();
        match self.ramfb.snapshot_bgrx(&mut buf) {
            Some((width, height)) => {
                f(FrameRef {
                    width,
                    height,
                    pixels: &buf,
                });
                true
            }
            None => false,
        }
    }

    fn request_resize(&self, width: u32, height: u32) -> bool {
        self.gpu
            .as_ref()
            .is_some_and(|g| g.request_resize(width, height))
    }

    fn cursor(&self) -> (u64, Option<Arc<CursorShape>>) {
        self.gpu.as_ref().map_or((0, None), GpuHandle::cursor)
    }

    fn key(&self, evdev: u16, down: bool) {
        if let Some(k) = &self.inputs.keyboard {
            k.send(&[InputEvent::new(EV_KEY, evdev, i32::from(down))]);
        }
    }

    fn pointer(&self, x: u32, y: u32, buttons: u8, width: u32, height: u32) {
        self.pointer_on(0, (x, y), buttons, (width, height));
    }

    fn leds(&self) -> Option<u8> {
        self.leds_known
            .load(Ordering::Acquire)
            .then(|| self.leds.load(Ordering::Acquire))
    }
}

/// Écran supplémentaire : sa propre image, le clavier et la souris de la machine.
pub struct ExtraConsole {
    pub vm: Arc<VmConsole>,
    /// 1 pour le premier écran supplémentaire.
    pub screen: usize,
}

impl ExtraConsole {
    fn gpu(&self) -> &GpuHandle {
        &self.vm.extra[self.screen - 1]
    }
}

impl Console for ExtraConsole {
    fn generation(&self) -> Option<u64> {
        Some(self.gpu().generation())
    }
    fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
        self.gpu().with_frame(f)
    }
    fn request_resize(&self, width: u32, height: u32) -> bool {
        self.gpu().request_resize(width, height)
    }
    fn cursor(&self) -> (u64, Option<Arc<CursorShape>>) {
        self.gpu().cursor()
    }
    fn key(&self, evdev: u16, down: bool) {
        self.vm.key(evdev, down);
    }
    fn pointer(&self, x: u32, y: u32, buttons: u8, width: u32, height: u32) {
        self.vm
            .pointer_on(self.screen, (x, y), buttons, (width, height));
    }
    fn leds(&self) -> Option<u8> {
        self.vm.leds()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::TestIrq;
    use crate::dev::ged::Ged;
    use crate::dev::virtio_input::{new_input, InputKind, EV_SYN};
    use crate::mem::GuestMemory;

    fn console() -> (VmConsole, InputHandle, InputHandle, Arc<GuestMemory>) {
        let mem = Arc::new(GuestMemory::new(0x4000_0000, 1 << 20).unwrap());
        let irq = Arc::new(TestIrq::default());
        let (_p1, kbd) = new_input(
            InputKind::Keyboard,
            mem.clone(),
            irq.clone(),
            std::sync::Arc::new(crate::msi::NullMsi),
            None,
        );
        let (_p2, tab) = new_input(
            InputKind::Tablet,
            mem.clone(),
            irq.clone(),
            std::sync::Arc::new(crate::msi::NullMsi),
            None,
        );
        let ged = GedHandle(Arc::new(Mutex::new(Ged::new(irq))));
        let c = VmConsole::new(
            Ramfb::new(mem.clone()),
            None,
            Vec::new(),
            Inputs {
                keyboard: Some(kbd.clone()),
                tablet: Some(tab.clone()),
                mouse: None,
            },
            ged,
            Arc::new(AtomicU8::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        (c, kbd, tab, mem)
    }

    #[test]
    fn touches_vers_le_clavier() {
        let (c, kbd, _, _) = console();
        c.key(30, true);
        c.key(30, false);
        assert_eq!(
            kbd.pending_events(),
            vec![
                InputEvent::new(EV_KEY, 30, 1),
                InputEvent::SYNC,
                InputEvent::new(EV_KEY, 30, 0),
                InputEvent::SYNC
            ]
        );
    }

    #[test]
    fn ecrans_supplementaires() {
        use crate::dev::virtio_gpu::new_screen;
        let (mut c, _, tab, mem) = console();
        let irq = Arc::new(TestIrq::default());
        let msi = Arc::new(crate::msi::NullMsi);
        let screen = |n| {
            let (irq, msi) = (irq.clone(), msi.clone());
            new_screen(mem.clone(), irq, msi, (800, 600), false, n).1
        };
        c.gpu = Some(screen(0));
        c.extra = vec![screen(1)];
        let x = |t: &InputHandle| {
            let ev = t.pending_events();
            let last = ev.iter().rfind(|e| e.kind == EV_ABS && e.code == ABS_X);
            last.map(|e| e.value)
        };
        // Linux : la tablette couvre le bureau entier.
        c.pointer_on(0, (799, 0), 0, (800, 600));
        assert!((ABS_MAX as i32 / 2 - 40..=ABS_MAX as i32 / 2).contains(&x(&tab).unwrap()));
        c.pointer_on(1, (799, 0), 0, (800, 600));
        assert_eq!(x(&tab), Some(ABS_MAX as i32));
        // Windows : la tablette reste à l'écran principal, la souris ne donne que clics et molette.
        let (_p, mouse) = new_input(InputKind::Mouse, mem.clone(), irq.clone(), msi, None);
        c.inputs.mouse = Some(mouse.clone());
        c.pointer_on(0, (799, 0), 0, (800, 600));
        assert_eq!(x(&tab), Some(ABS_MAX as i32));
        c.pointer_on(1, (10, 10), 0, (800, 600));
        assert!(mouse.pending_events().is_empty());
        c.pointer_on(1, (10, 10), 1, (800, 600));
        assert_eq!(
            mouse.pending_events(),
            vec![InputEvent::new(EV_KEY, BTN_LEFT, 1), InputEvent::SYNC]
        );
        assert!(tab.pending_events().is_empty());
    }

    #[test]
    fn pointeur_absolu_boutons_et_molette() {
        let (c, _, tab, _) = console();
        // Coin bas-droit d'un écran 800x600 : valeurs maximales.
        c.pointer(799, 599, 0, 800, 600);
        assert_eq!(
            tab.pending_events()[..2],
            [
                InputEvent::new(EV_ABS, ABS_X, ABS_MAX as i32),
                InputEvent::new(EV_ABS, ABS_Y, ABS_MAX as i32)
            ]
        );
        // Milieu, appui bouton gauche puis relâchement.
        c.pointer(400, 300, 1, 801, 601);
        c.pointer(400, 300, 0, 801, 601);
        let ev = tab.pending_events();
        let btn: Vec<_> = ev
            .iter()
            .filter(|e| e.kind == EV_KEY)
            .map(|e| e.value)
            .collect();
        assert_eq!(btn, vec![1, 0]);
        assert!(ev
            .iter()
            .any(|e| e.kind == EV_ABS && e.code == ABS_X && e.value == 400 * 0x7fff / 800));
        // Droit + milieu en même temps, puis tout relâché.
        c.pointer(0, 0, 6, 800, 600);
        c.pointer(0, 0, 0, 800, 600);
        let ev = tab.pending_events();
        let btn: Vec<_> = ev
            .iter()
            .filter(|e| e.kind == EV_KEY)
            .map(|e| (e.code, e.value))
            .collect();
        assert_eq!(
            btn[btn.len() - 4..],
            [
                (BTN_MIDDLE, 1),
                (BTN_RIGHT, 1),
                (BTN_MIDDLE, 0),
                (BTN_RIGHT, 0)
            ]
        );
        // Molette : un cran par appui du « bouton » 4 (haut), 5 (bas), 6 (gauche), 7 (droite).
        for b in [8u8, 0, 16, 0, 32, 0, 64, 0] {
            c.pointer(5, 5, b, 800, 600);
        }
        let wheel: Vec<_> = tab
            .pending_events()
            .iter()
            .filter(|e| e.kind == EV_REL)
            .map(|e| (e.code, e.value))
            .collect();
        assert_eq!(
            wheel,
            vec![
                (REL_WHEEL, 1),
                (REL_WHEEL, -1),
                (REL_HWHEEL, -1),
                (REL_HWHEEL, 1)
            ]
        );
        // Chaque envoi se termine par un EV_SYN.
        c.pointer(1, 1, 0, 800, 600);
        assert_eq!(tab.pending_events().last().unwrap().kind, EV_SYN);
    }

    #[test]
    fn abscisse_bornee_et_ecran_minuscule() {
        assert_eq!(VmConsole::abs(0, 800), 0);
        assert_eq!(VmConsole::abs(5000, 800), ABS_MAX as i32);
        assert_eq!(VmConsole::abs(3, 1), 0);
        assert_eq!(VmConsole::abs(1, 3), (ABS_MAX / 2) as i32);
    }

    #[test]
    fn image_ramfb_voyants_et_pas_de_redimensionnement() {
        let (c, _, _, mem) = console();
        assert!(!c.with_frame(&mut |_| {}), "pas encore d'écran");
        assert_eq!(c.generation(), None);
        assert!(!c.request_resize(800, 600), "ramfb : taille fixe");
        mem.write(0x4000_1000, &[1, 2, 3, 0, 4, 5, 6, 0]);
        let mut cfg = Vec::new();
        cfg.extend_from_slice(&0x4000_1000u64.to_be_bytes());
        cfg.extend_from_slice(&u32::from_le_bytes(*b"XR24").to_be_bytes());
        cfg.extend_from_slice(&0u32.to_be_bytes());
        cfg.extend_from_slice(&2u32.to_be_bytes());
        cfg.extend_from_slice(&1u32.to_be_bytes());
        cfg.extend_from_slice(&8u32.to_be_bytes());
        c.ramfb.writer()(&cfg);
        let mut got = None;
        assert!(c.with_frame(&mut |f| got = Some((f.width, f.height, f.pixels.to_vec()))));
        assert_eq!(got.unwrap(), (2, 1, vec![1, 2, 3, 0, 4, 5, 6, 0]));
        assert_eq!(c.leds(), None);
        c.leds.store(5, Ordering::Release);
        c.leds_known.store(true, Ordering::Release);
        assert_eq!(c.leds(), Some(5));
    }
}
