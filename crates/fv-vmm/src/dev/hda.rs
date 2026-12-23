//! Carte son « Intel High Definition Audio » (contrôleur PCI et codec) : haut-parleurs et, sur demande, micro.
//!
//! Choisie parce que Windows (`hdaudbus`/`hdaudio`) et Linux (`snd-hda-intel`) ont déjà le pilote :
//! rien à installer dans l'invité. Écrite d'après la spécification publique Intel HD Audio 1.0a.
//!
//! - Contrôleur : anneaux de commandes CORB/RIRB (et commandes immédiates), 4 flux d'entrée
//!   et 4 de sortie, MSI ou INTx.
//! - Codec : une fonction audio, un convertisseur (volume, sourdine) et une broche haut-parleur ;
//!   avec le micro, un convertisseur et une broche d'entrée de plus.
//! - Un fil lit la RAM de l'invité au rythme de l'horloge du Mac et pousse les échantillons vers
//!   [`AudioSink`], ou y écrit ceux d'[`AudioSource`]. Il dort tant qu'aucun flux ne tourne, et le
//!   micro du Mac n'est ouvert que pendant que l'invité enregistre.
//!
//! Tout ce que l'invité écrit est hostile : la quantité lue par tour est bornée par le temps
//! écoulé, le nombre de descripteurs par tour aussi, et une adresse hors de la RAM lit du silence.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::audio::{AudioSink, AudioSource, TARGET_MS};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::pci::{ConfigSpace, PciDevice, CMD_INTX_DISABLE};
use crate::snap::{self, SnapReader, SnapResult, SnapWriter};

const BAR_SIZE: u64 = 0x4000;
/// Les registres sont aussi visibles à partir de 0x2000 (alias de l'horloge et des positions).
const ALIAS: u64 = 0x2000;

const GCTL_CRST: u32 = 1;
const INT_GLOBAL: u32 = 1 << 31;
const INT_CTRL: u32 = 1 << 30;
const RING_RUN: u8 = 1 << 1;
const RINGS_256: u8 = 0x42;

const STREAMS: usize = 8;
/// Les flux 0 à 3 sont des entrées, 4 à 7 des sorties (ordre imposé par la spécification).
const FIRST_OUT: usize = 4;
const SD_SRST: u32 = 1;
const SD_RUN: u32 = 1 << 1;
const SD_CTL_MASK: u32 = 0x00ff_001f;
const SDSTS_BCIS: u8 = 1 << 2;
const SDSTS_FIFORDY: u8 = 1 << 5;
/// Bits d'état effacés par l'écriture d'un 1.
const SDSTS_W1C: u8 = 0x1c;

/// Période du fil quand un flux tourne.
const TICK: Duration = Duration::from_millis(2);
/// Temps rattrapé au plus en un tour (pause de la machine, Mac en veille).
const MAX_CATCH_UP: Duration = Duration::from_millis(100);
/// Silence après lequel la carte son du Mac est rendue.
const IDLE_AFTER: Duration = Duration::from_secs(3);
/// Descripteurs parcourus au plus par flux et par tour.
const MAX_BDL_STEPS: usize = 512;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Stream {
    ctl: u32,
    sts: u8,
    lpib: u32,
    cbl: u32,
    lvi: u16,
    fmt: u16,
    bdpl: u32,
    bdpu: u32,
    /// Descripteur courant et position dedans.
    entry: u16,
    offset: u32,
    /// Fraction d'octet due, reportée d'un tour à l'autre (non sauvegardée).
    owed: f64,
}

impl Stream {
    fn runs(&self) -> bool {
        self.ctl & (SD_RUN | SD_SRST) == SD_RUN
    }
    fn tag(&self) -> u8 {
        (self.ctl >> 20 & 0xf) as u8
    }
}

/// Format d'un flux (registre `SDnFMT`, même codage que le convertisseur).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Format {
    rate: u32,
    channels: usize,
    /// Octets par échantillon dans la mémoire de l'invité.
    container: usize,
}

impl Format {
    fn parse(f: u16) -> Self {
        let base = if f & 0x4000 != 0 { 44_100 } else { 48_000 };
        let mult = u32::from(f >> 11 & 7).min(3) + 1;
        let div = u32::from(f >> 8 & 7) + 1;
        Self {
            rate: base * mult / div,
            channels: usize::from(f & 0xf) + 1,
            container: match f >> 4 & 7 {
                0 => 1,
                1 => 2,
                _ => 4,
            },
        }
    }
    fn frame(&self) -> usize {
        self.channels * self.container
    }
}

/// Codec : nœud 1 (fonction audio), 2 (convertisseur), 3 (broche haut-parleur) ; avec le micro,
/// 4 (convertisseur d'entrée) et 5 (broche micro).
#[derive(Debug, Clone, PartialEq)]
struct Codec {
    /// Le micro existe : fixé à la création de la machine.
    mic: bool,
    power: [u8; 6],
    /// `(flux << 4) | canal` du convertisseur.
    stream: u8,
    fmt: u16,
    /// Volume gauche/droite : bit 7 sourdine, bits 6:0 pas de 1 dB.
    amp: [u8; 2],
    pin_ctl: u8,
    eapd: u8,
    pin_config: u32,
    subsystem: u32,
    /// Convertisseur et broche d'entrée : mêmes champs que pour la sortie.
    in_stream: u8,
    in_fmt: u16,
    in_amp: [u8; 2],
    mic_ctl: u8,
    mic_config: u32,
}

const NODE_AFG: u8 = 1;
const NODE_DAC: u8 = 2;
const NODE_PIN: u8 = 3;
const NODE_ADC: u8 = 4;
const NODE_MIC: u8 = 5;
const CODEC_ID: u32 = 0x1af4_0012;
/// Pas de volume qui vaut 0 dB (le dernier) ; chaque pas vaut 1 dB.
const AMP_STEPS: u8 = 74;
const AMP_CAPS: u32 = 1 << 31 | 3 << 16 | (AMP_STEPS as u32) << 8 | AMP_STEPS as u32;
/// 16 bits ; 44,1, 48 et 96 kHz.
const PCM_CAPS: u32 = 1 << 17 | 1 << 8 | 1 << 6 | 1 << 5;

impl Default for Codec {
    fn default() -> Self {
        Self {
            mic: false,
            power: [0; 6],
            stream: 0,
            fmt: 0x0011,
            amp: [AMP_STEPS; 2],
            pin_ctl: 0x40,
            eapd: 2,
            // Haut-parleur intégré, seul de son groupe.
            pin_config: 2 << 30 | 0x10 << 24 | 1 << 20 | 0x10,
            subsystem: CODEC_ID,
            in_stream: 0,
            in_fmt: 0x0011,
            in_amp: [AMP_STEPS; 2],
            mic_ctl: 0x20,
            // Micro intégré, seul de son groupe.
            mic_config: 2 << 30 | 0x10 << 24 | 0xa << 20 | 0x20,
        }
    }
}

impl Codec {
    /// Exécute une commande ; `None` : aucun codec à cette adresse.
    fn command(&mut self, cmd: u32) -> Option<u32> {
        if cmd >> 28 != 0 {
            return None;
        }
        let node = (cmd >> 20) as u8;
        // Sans micro, ses nœuds n'existent pas.
        if node > NODE_PIN && !self.mic {
            return Some(0);
        }
        // Commandes longues : 4 bits de code et 16 de données ; les autres : 12 et 8.
        let short = cmd >> 16 & 0xf;
        let data = cmd as u16;
        Some(match short {
            0x2 if node == NODE_DAC => {
                self.fmt = data;
                0
            }
            0x3 if node == NODE_DAC => {
                if data & 0x8000 != 0 {
                    let v = (data & 0x80) as u8 | ((data & 0x7f) as u8).min(AMP_STEPS);
                    if data & 0x2000 != 0 {
                        self.amp[0] = v;
                    }
                    if data & 0x1000 != 0 {
                        self.amp[1] = v;
                    }
                }
                0
            }
            0x2 if node == NODE_ADC => {
                self.in_fmt = data;
                0
            }
            // Amplificateur d'entrée : bit 14 au lieu du bit 15.
            0x3 if node == NODE_ADC => {
                if data & 0x4000 != 0 {
                    let v = (data & 0x80) as u8 | ((data & 0x7f) as u8).min(AMP_STEPS);
                    if data & 0x2000 != 0 {
                        self.in_amp[0] = v;
                    }
                    if data & 0x1000 != 0 {
                        self.in_amp[1] = v;
                    }
                }
                0
            }
            0xa if node == NODE_ADC => self.in_fmt.into(),
            0xb if node == NODE_ADC && data & 0x8000 == 0 => {
                self.in_amp[usize::from(data & 0x2000 == 0)].into()
            }
            0xa if node == NODE_DAC => self.fmt.into(),
            0xb if node == NODE_DAC && data & 0x8000 != 0 => {
                self.amp[usize::from(data & 0x2000 == 0)].into()
            }
            0x7 | 0xf => self.long_command(node, cmd >> 8 & 0xfff, cmd as u8),
            _ => 0,
        })
    }

    fn long_command(&mut self, node: u8, verb: u32, data: u8) -> u32 {
        match (verb, node) {
            (0xf00, _) => self.parameter(node, data),
            // Entrée 0 de la liste de connexions de la broche : le convertisseur.
            (0xf02, NODE_PIN) if data == 0 => NODE_DAC.into(),
            (0xf02, NODE_ADC) if data == 0 => NODE_MIC.into(),
            (0x706, NODE_ADC) => {
                self.in_stream = data;
                0
            }
            (0xf06, NODE_ADC) => self.in_stream.into(),
            (0x707, NODE_MIC) => {
                self.mic_ctl = data;
                0
            }
            (0xf07, NODE_MIC) => self.mic_ctl.into(),
            (0x71c..=0x71f, NODE_MIC) => {
                set_byte(&mut self.mic_config, verb - 0x71c, data);
                0
            }
            (0xf1c, NODE_MIC) => self.mic_config,
            (0x705, 1..=5) => {
                self.power[usize::from(node)] = data & 0xf;
                0
            }
            (0xf05, 1..=5) => {
                let p = u32::from(self.power[usize::from(node)]);
                p | p << 4
            }
            (0x706, NODE_DAC) => {
                self.stream = data;
                0
            }
            (0xf06, NODE_DAC) => self.stream.into(),
            (0x707, NODE_PIN) => {
                self.pin_ctl = data;
                0
            }
            (0xf07, NODE_PIN) => self.pin_ctl.into(),
            (0x70c, NODE_PIN) => {
                self.eapd = data;
                0
            }
            (0xf0c, NODE_PIN) => self.eapd.into(),
            (0x71c..=0x71f, NODE_PIN) => {
                set_byte(&mut self.pin_config, verb - 0x71c, data);
                0
            }
            (0xf1c, NODE_PIN) => self.pin_config,
            (0x720..=0x723, NODE_AFG) => {
                set_byte(&mut self.subsystem, verb - 0x720, data);
                0
            }
            (0xf20, NODE_AFG) => self.subsystem,
            (0x7ff, NODE_AFG) => {
                // La configuration de la broche survit à une remise à zéro de la fonction.
                *self = Self {
                    mic: self.mic,
                    mic_config: self.mic_config,
                    pin_config: self.pin_config,
                    subsystem: self.subsystem,
                    ..Self::default()
                };
                0
            }
            _ => 0,
        }
    }

    fn parameter(&self, node: u8, param: u8) -> u32 {
        const OUT_CONVERTER: u32 = 0x1 | 1 << 2 | 1 << 3 | 1 << 4;
        const PIN: u32 = 4 << 20 | 1 << 8 | 0x1;
        const IN_CONVERTER: u32 = 1 << 20 | 1 << 8 | 1 << 4 | 1 << 3 | 1 << 1 | 0x1;
        const MIC_PIN: u32 = 4 << 20 | 0x1;
        match (node, param) {
            (0, 0x00) => CODEC_ID,
            (0, 0x02) => 0x0010_0101,
            (0, 0x04) => u32::from(NODE_AFG) << 16 | 1,
            (NODE_AFG, 0x04) => u32::from(NODE_DAC) << 16 | if self.mic { 4 } else { 2 },
            (NODE_AFG, 0x05) => 1,
            (NODE_AFG, 0x08) => 0x0808,
            (NODE_DAC, 0x09) => OUT_CONVERTER,
            (NODE_PIN, 0x09) => PIN,
            (NODE_ADC, 0x09) => IN_CONVERTER,
            (NODE_MIC, 0x09) => MIC_PIN,
            (NODE_MIC, 0x0c) => 1 << 5,
            (NODE_ADC, 0x0d) => AMP_CAPS,
            (NODE_ADC, 0x0e) => 1,
            (NODE_AFG | NODE_DAC | NODE_ADC, 0x0a) => PCM_CAPS,
            (NODE_AFG | NODE_DAC | NODE_ADC, 0x0b) => 1,
            (NODE_PIN, 0x0c) => 1 << 4,
            (NODE_PIN, 0x0e) => 1,
            (NODE_DAC, 0x12) => AMP_CAPS,
            _ => 0,
        }
    }

    /// Gains linéaires gauche/droite.
    fn gains(amp: [u8; 2]) -> [f32; 2] {
        amp.map(|a| {
            if a & 0x80 != 0 || a == 0 {
                0.0
            } else {
                10f32.powf((f32::from(a) - f32::from(AMP_STEPS)) / 20.0)
            }
        })
    }
}

fn set_byte(v: &mut u32, i: u32, b: u8) {
    let shift = 8 * i;
    *v = *v & !(0xff << shift) | u32::from(b) << shift;
}

/// Registre lu/écrit : seuls les octets de `mask` changent.
fn rw(reg: &mut u32, value: u32, mask: u32) {
    *reg = *reg & !mask | value & mask;
}

/// Demande MSI programmée par l'invité.
#[derive(Debug, Clone, Copy, Default)]
struct Msi {
    enabled: bool,
    address: u64,
    data: u32,
}

/// Registres du contrôleur et codec : partagés par les vCPU et le fil audio.
struct Core {
    gctl: u32,
    wakeen: u16,
    statests: u16,
    intctl: u32,
    corb_base: [u32; 2],
    corb_wp: u8,
    corb_rp: u16,
    corb_ctl: u8,
    rirb_base: [u32; 2],
    rirb_wp: u8,
    rint_cnt: u16,
    rirb_ctl: u8,
    rirb_sts: u8,
    imm_cmd: u32,
    imm_resp: u32,
    imm_valid: bool,
    dp_base: [u32; 2],
    streams: [Stream; STREAMS],
    codec: Codec,
    /// Origine de l'horloge de 24 MHz.
    clock: Instant,
    msi: Msi,
    intx_disabled: bool,
    line: bool,
    stop: bool,
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi_sink: Arc<dyn MsiSink>,
}

/// Ce qu'un tour du fil a lu : fréquence et échantillons stéréo prêts à jouer.
struct Chunk {
    rate: u32,
    samples: Vec<i16>,
}

impl Core {
    fn reset(&mut self) {
        self.wakeen = 0;
        self.statests = 0;
        self.intctl = 0;
        self.corb_base = [0; 2];
        self.corb_wp = 0;
        self.corb_rp = 0;
        self.corb_ctl = 0;
        self.rirb_base = [0; 2];
        self.rirb_wp = 0;
        self.rint_cnt = 0;
        self.rirb_ctl = 0;
        self.rirb_sts = 0;
        self.imm_cmd = 0;
        self.imm_resp = 0;
        self.imm_valid = false;
        self.dp_base = [0; 2];
        self.streams = [Stream::default(); STREAMS];
        self.codec = Codec {
            mic: self.codec.mic,
            ..Codec::default()
        };
        self.clock = Instant::now();
    }

    fn wall_clock(&self) -> u32 {
        (self.clock.elapsed().as_nanos() * 24 / 1000) as u32
    }

    fn intsts(&self) -> u32 {
        let mut s = 0;
        for (i, sd) in self.streams.iter().enumerate() {
            // Les bits d'activation (IOCE, FEIE, DEIE) ont le même rang que les bits d'état.
            if u32::from(sd.sts) & sd.ctl & u32::from(SDSTS_W1C) != 0 {
                s |= 1 << i;
            }
        }
        if self.rirb_sts & self.rirb_ctl & 0x5 != 0 || self.statests & self.wakeen != 0 {
            s |= INT_CTRL;
        }
        if s & self.intctl != 0 {
            s |= INT_GLOBAL;
        }
        s
    }

    /// Met la ligne (ou envoie le message) en accord avec les états.
    fn update_irq(&mut self) {
        let pending = self.intctl & INT_GLOBAL != 0 && self.intsts() & INT_GLOBAL != 0;
        if self.msi.enabled && pending {
            self.msi_sink.send(self.msi.address, self.msi.data);
        }
        let level = pending && !self.msi.enabled && !self.intx_disabled;
        if level || self.line {
            self.line = level;
            self.irq.set_level(level);
        }
    }

    fn running_out(&self) -> bool {
        self.streams[FIRST_OUT..].iter().any(Stream::runs)
    }

    fn running_in(&self) -> bool {
        self.streams[..FIRST_OUT].iter().any(Stream::runs)
    }

    fn run_corb(&mut self) {
        if self.corb_ctl & RING_RUN == 0 || self.rirb_ctl & RING_RUN == 0 {
            return;
        }
        let corb = u64::from(self.corb_base[1]) << 32 | u64::from(self.corb_base[0]);
        let rirb = u64::from(self.rirb_base[1]) << 32 | u64::from(self.rirb_base[0]);
        // Au plus un tour d'anneau : les index sont sur 8 bits.
        while self.corb_rp & 0x8000 == 0 && self.corb_rp as u8 != self.corb_wp {
            let rp = (self.corb_rp as u8).wrapping_add(1);
            self.corb_rp = rp.into();
            let cmd = self
                .mem
                .read_u32(corb.wrapping_add(u64::from(rp) * 4))
                .unwrap_or(0);
            if let Some(resp) = self.codec.command(cmd) {
                self.rirb_wp = self.rirb_wp.wrapping_add(1);
                let at = rirb.wrapping_add(u64::from(self.rirb_wp) * 8);
                self.mem.write_u32(at, resp);
                self.mem.write_u32(at.wrapping_add(4), 0);
                self.rirb_sts |= 1;
            }
        }
    }

    fn read32(&self, off: u64) -> u32 {
        match off {
            // GCAP : 4 sorties, 4 entrées, adresses 64 bits ; version 1.0.
            0x00 => 0x4401 | 0x0100 << 16,
            0x04 => 0x3c | 0x1d << 16,
            0x08 => self.gctl,
            0x0c => u32::from(self.wakeen) | u32::from(self.statests) << 16,
            0x20 => self.intctl,
            0x24 => self.intsts(),
            0x30 => self.wall_clock(),
            0x40 => self.corb_base[0],
            0x44 => self.corb_base[1],
            0x48 => u32::from(self.corb_wp) | u32::from(self.corb_rp) << 16,
            0x4c => u32::from(self.corb_ctl) | u32::from(RINGS_256) << 16,
            0x50 => self.rirb_base[0],
            0x54 => self.rirb_base[1],
            0x58 => u32::from(self.rirb_wp) | u32::from(self.rint_cnt) << 16,
            0x5c => {
                u32::from(self.rirb_ctl)
                    | u32::from(self.rirb_sts) << 8
                    | u32::from(RINGS_256) << 16
            }
            0x60 => self.imm_cmd,
            0x64 => self.imm_resp,
            0x68 => u32::from(self.imm_valid) << 1,
            0x70 => self.dp_base[0],
            0x74 => self.dp_base[1],
            0x80..0x180 => {
                let s = &self.streams[(off as usize - 0x80) / 0x20];
                match (off - 0x80) % 0x20 {
                    0x00 => s.ctl | u32::from(s.sts) << 24,
                    0x04 => s.lpib,
                    0x08 => s.cbl,
                    0x0c => s.lvi.into(),
                    0x10 => 0x100 | u32::from(s.fmt) << 16,
                    0x18 => s.bdpl,
                    0x1c => s.bdpu,
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    /// Écrit les octets `m` du mot `off` (`v` est nul en dehors). Renvoie vrai si un flux démarre.
    fn write32(&mut self, off: u64, v: u32, m: u32) -> bool {
        let mut started = false;
        match off {
            0x08 => {
                let was = self.gctl & GCTL_CRST;
                rw(&mut self.gctl, v, m & 0x103);
                match (was, self.gctl & GCTL_CRST) {
                    (1, 0) => self.reset(),
                    // Sortie de remise à zéro : le codec 0 s'annonce.
                    (0, 1) => self.statests |= 1,
                    _ => {}
                }
                // Vidage (FCNTRL) : immédiat.
                self.gctl &= !2;
            }
            0x0c => {
                self.wakeen = self.wakeen & !(m as u16) | (v & m & 1) as u16;
                self.statests &= !((v >> 16) as u16);
            }
            0x20 => rw(&mut self.intctl, v, m & 0xc000_00ff),
            0x40 => rw(&mut self.corb_base[0], v, m & !0x7f),
            0x44 => rw(&mut self.corb_base[1], v, m),
            0x48 => {
                if m & 0xff != 0 {
                    self.corb_wp = v as u8;
                }
                if m >> 31 != 0 {
                    // Remise à zéro de l'index de lecture : le bit reste lisible jusqu'à ce que
                    // l'invité l'efface.
                    self.corb_rp = if v >> 31 != 0 { 0x8000 } else { 0 };
                }
                self.run_corb();
            }
            0x4c => {
                if m & 0xff != 0 {
                    self.corb_ctl = v as u8 & 3;
                    self.run_corb();
                }
            }
            0x50 => rw(&mut self.rirb_base[0], v, m & !0x7f),
            0x54 => rw(&mut self.rirb_base[1], v, m),
            0x58 => {
                if m & 0x8000 != 0 && v & 0x8000 != 0 {
                    self.rirb_wp = 0;
                }
                let mut cnt = u32::from(self.rint_cnt);
                rw(&mut cnt, v >> 16, m >> 16 & 0xff);
                self.rint_cnt = cnt as u16;
            }
            0x5c => {
                if m & 0xff != 0 {
                    self.rirb_ctl = v as u8 & 7;
                }
                self.rirb_sts &= !((v >> 8) as u8 & 5);
                self.run_corb();
            }
            0x60 => rw(&mut self.imm_cmd, v, m),
            0x68 => {
                if v & 2 != 0 {
                    self.imm_valid = false;
                }
                if v & 1 != 0 {
                    if let Some(r) = self.codec.command(self.imm_cmd) {
                        self.imm_resp = r;
                        self.imm_valid = true;
                    }
                }
            }
            0x70 => rw(&mut self.dp_base[0], v, m & !0x7e),
            0x74 => rw(&mut self.dp_base[1], v, m),
            0x80..0x180 => {
                let s = &mut self.streams[(off as usize - 0x80) / 0x20];
                match (off - 0x80) % 0x20 {
                    0x00 => {
                        let before = s.ctl;
                        rw(&mut s.ctl, v, m & SD_CTL_MASK);
                        s.sts &= !((v >> 24) as u8 & SDSTS_W1C);
                        if s.ctl & SD_SRST != 0 {
                            *s = Stream {
                                ctl: SD_SRST,
                                ..Stream::default()
                            };
                        } else if s.ctl & SD_RUN != 0 {
                            s.sts |= SDSTS_FIFORDY;
                            if before & SD_RUN == 0 {
                                s.owed = 0.0;
                                started = true;
                            }
                        } else {
                            s.sts &= !SDSTS_FIFORDY;
                        }
                    }
                    0x08 => rw(&mut s.cbl, v, m),
                    0x0c => {
                        let mut lvi = u32::from(s.lvi);
                        rw(&mut lvi, v, m & 0xff);
                        s.lvi = lvi as u16;
                    }
                    0x10 => {
                        let mut fmt = u32::from(s.fmt);
                        rw(&mut fmt, v >> 16, m >> 16 & 0x7fff);
                        s.fmt = fmt as u16;
                    }
                    0x18 => rw(&mut s.bdpl, v, m & !0x7f),
                    0x1c => rw(&mut s.bdpu, v, m),
                    _ => {}
                }
            }
            _ => {}
        }
        self.update_irq();
        started
    }

    /// Avance les flux de sortie de `dt` ; `speed` corrige l'écart avec l'horloge de la carte son.
    /// Renvoie les échantillons du flux relié au convertisseur.
    fn advance(&mut self, dt: Duration, speed: f64) -> Option<Chunk> {
        let mut out = None;
        for i in FIRST_OUT..STREAMS {
            let Some((f, frames)) = self.due(i, dt, speed) else {
                continue;
            };
            let mut bytes = vec![0u8; frames * f.frame()];
            self.transfer(i, &mut bytes, false);
            let s = &self.streams[i];
            if s.tag() != 0 && s.tag() == self.codec.stream >> 4 && f.container == 2 {
                out = Some(Chunk {
                    rate: f.rate,
                    samples: mix(&bytes, f.channels, Codec::gains(self.codec.amp)),
                });
            }
        }
        self.update_irq();
        out
    }

    /// Trames dues par le flux `i` après `dt` ; `None` s'il est arrêté.
    fn due(&mut self, i: usize, dt: Duration, speed: f64) -> Option<(Format, usize)> {
        let s = &mut self.streams[i];
        if !s.runs() {
            return None;
        }
        let f = Format::parse(s.fmt);
        s.owed += dt.as_secs_f64() * speed * f64::from(f.rate);
        let frames = s.owed as usize;
        s.owed -= frames as f64;
        Some((f, frames))
    }

    /// Avance les flux d'entrée de `dt` : celui relié au convertisseur reçoit le micro (échantillons
    /// stéréo donnés par `source`), les autres du silence.
    fn capture(&mut self, dt: Duration, speed: f64, source: &mut dyn AudioSource) {
        for i in 0..FIRST_OUT {
            let Some((f, frames)) = self.due(i, dt, speed) else {
                continue;
            };
            let mut bytes = vec![0u8; frames * f.frame()];
            let tag = self.streams[i].tag();
            if self.codec.mic && tag != 0 && tag == self.codec.in_stream >> 4 && f.container == 2 {
                let mut samples = vec![0i16; frames * 2];
                source.pull(f.rate, &mut samples);
                spread(
                    &samples,
                    &mut bytes,
                    f.channels,
                    Codec::gains(self.codec.in_amp),
                );
            }
            self.transfer(i, &mut bytes, true);
        }
        self.update_irq();
    }

    /// Fait passer `data` entre le flux `i` et la RAM en suivant sa liste de descripteurs :
    /// écrit la RAM si `capture`, la lit sinon.
    fn transfer(&mut self, i: usize, data: &mut [u8], capture: bool) {
        let s = &mut self.streams[i];
        let list = u64::from(s.bdpu) << 32 | u64::from(s.bdpl);
        let want = data.len();
        let mut done = 0;
        for _ in 0..MAX_BDL_STEPS {
            if done == want {
                break;
            }
            let at = list.wrapping_add(u64::from(s.entry) * 16);
            let (Some(addr), Some(len), Some(flags)) = (
                self.mem.read_u64(at),
                self.mem.read_u32(at.wrapping_add(8)),
                self.mem.read_u32(at.wrapping_add(12)),
            ) else {
                break;
            };
            let n = (want - done).min(len.saturating_sub(s.offset) as usize);
            let (at, part) = (
                addr.wrapping_add(u64::from(s.offset)),
                &mut data[done..done + n],
            );
            // Hors de la RAM : silence en lecture (le tampon est déjà à zéro), rien en écriture.
            if capture {
                self.mem.write(at, part);
            } else {
                self.mem.read(at, part);
            }
            done += n;
            s.offset += n as u32;
            s.lpib = s.lpib.wrapping_add(n as u32);
            if s.cbl != 0 && s.lpib >= s.cbl {
                s.lpib %= s.cbl;
            }
            if s.offset >= len {
                s.offset = 0;
                s.entry = if s.entry >= s.lvi { 0 } else { s.entry + 1 };
                if flags & 1 != 0 {
                    s.sts |= SDSTS_BCIS;
                }
            }
        }
        // Tampon de positions en mémoire, si l'invité l'a activé.
        if self.dp_base[0] & 1 != 0 {
            let base = u64::from(self.dp_base[1]) << 32 | u64::from(self.dp_base[0] & !0x7f);
            self.mem.write_u32(base.wrapping_add(i as u64 * 8), s.lpib);
        }
    }
}

/// Convertit en stéréo 16 bits (mono doublé, canaux au-delà de deux ignorés) et applique le volume.
fn mix(bytes: &[u8], channels: usize, gains: [f32; 2]) -> Vec<i16> {
    let sample = |b: &[u8], g: f32| (f32::from(i16::from_le_bytes([b[0], b[1]])) * g) as i16;
    let right = if channels > 1 { 2 } else { 0 };
    bytes
        .chunks_exact(channels * 2)
        .flat_map(|f| [sample(f, gains[0]), sample(&f[right..], gains[1])])
        .collect()
}

/// Range des échantillons stéréo dans des trames de `channels` canaux 16 bits (mono : moyenne ;
/// au-delà de deux : silence) et applique le volume d'entrée.
fn spread(samples: &[i16], bytes: &mut [u8], channels: usize, gains: [f32; 2]) {
    for (frame, s) in bytes
        .chunks_exact_mut(channels * 2)
        .zip(samples.chunks_exact(2))
    {
        let [l, r] = [f32::from(s[0]) * gains[0], f32::from(s[1]) * gains[1]];
        if channels == 1 {
            frame.copy_from_slice(&(((l + r) / 2.0) as i16).to_le_bytes());
        } else {
            frame[..2].copy_from_slice(&(l as i16).to_le_bytes());
            frame[2..4].copy_from_slice(&(r as i16).to_le_bytes());
        }
    }
}

struct Shared {
    core: Mutex<Core>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap()
    }
}

/// Écart de vitesse (au plus 0,5 %) qui ramène le tampon de sortie à son avance normale.
fn speed_for(fill_ms: Option<f64>) -> f64 {
    fill_ms.map_or(1.0, |f| {
        1.0 + ((TARGET_MS - f) / TARGET_MS * 0.005).clamp(-0.005, 0.005)
    })
}

fn worker(sh: &Shared, mut sink: Box<dyn AudioSink>, mut mic: Box<dyn AudioSource>) {
    let mut last = Instant::now();
    let mut heard = None::<Instant>;
    let mut recording = false;
    loop {
        let (playing, capturing) = {
            let c = sh.lock();
            if c.stop {
                return;
            }
            (c.running_out(), c.codec.mic && c.running_in())
        };
        // Ouvrir ou fermer un appareil du Mac peut prendre du temps : jamais sous le verrou.
        if recording && !capturing {
            // Tout de suite : le témoin du micro de macOS doit s'éteindre avec l'enregistrement.
            mic.idle();
            recording = false;
        }
        if !playing && heard.is_some_and(|t| t.elapsed() >= IDLE_AFTER) {
            sink.idle();
            heard = None;
        }
        {
            let c = sh.lock();
            if !c.stop && !c.running_out() && !c.running_in() {
                if recording {
                    continue;
                }
                drop(match heard {
                    Some(_) => sh.wake.wait_timeout(c, IDLE_AFTER / 4).unwrap().0,
                    None => sh.wake.wait(c).unwrap(),
                });
                last = Instant::now();
                continue;
            }
        }
        std::thread::sleep(TICK);
        let speed = speed_for(sink.fill_ms());
        // Entrée : trop d'avance dans le tampon se rattrape en lisant plus vite.
        let mic_speed = 2.0 - speed_for(mic.fill_ms());
        let chunk = {
            let _gate = snap::gate().enter();
            let mut c = sh.lock();
            let now = Instant::now();
            let dt = now.duration_since(last).min(MAX_CATCH_UP);
            last = now;
            recording |= c.codec.mic && c.running_in();
            c.capture(dt, mic_speed, &mut *mic);
            c.advance(dt, speed)
        };
        if let Some(k) = chunk {
            heard = Some(Instant::now());
            sink.push(k.rate, &k.samples);
        }
    }
}

/// Le périphérique PCI.
pub struct Hda {
    cfg: ConfigSpace,
    msi_cap: usize,
    sh: Arc<Shared>,
}

impl Hda {
    pub fn new(
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
        msi_sink: Arc<dyn MsiSink>,
        sink: Box<dyn AudioSink>,
        mic: Option<Box<dyn AudioSource>>,
    ) -> Self {
        let dev = Self::without_thread(mem, irq, msi_sink, mic.is_some());
        let mic = mic.unwrap_or_else(|| Box::new(crate::audio::NoMic));
        let sh = dev.sh.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("hda".into())
            .spawn(move || worker(&sh, sink, mic))
        {
            eprintln!("fv-vmm : fil audio : {e}");
        }
        dev
    }

    fn without_thread(
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
        msi_sink: Arc<dyn MsiSink>,
        mic: bool,
    ) -> Self {
        // Identité d'un contrôleur ICH6 : reconnu tel quel par tous les pilotes.
        let mut cfg = ConfigSpace::new(0x8086, 0x2668, 0x04_03_00, 1, (0x1af4, 0x1100));
        cfg.add_mem_bar(0, BAR_SIZE, false, false);
        // MSI, un message, adresse 64 bits.
        let mut cap = [0u8; 14];
        cap[0] = 0x05;
        cap[2] = 0x80;
        let at = cfg.add_capability(&cap);
        cfg.add_writable(at + 2, 0x01);
        cfg.add_writable(at + 4, 0xfc);
        for o in at + 5..at + 14 {
            cfg.add_writable(o, 0xff);
        }
        let core = Core {
            gctl: 0,
            wakeen: 0,
            statests: 0,
            intctl: 0,
            corb_base: [0; 2],
            corb_wp: 0,
            corb_rp: 0,
            corb_ctl: 0,
            rirb_base: [0; 2],
            rirb_wp: 0,
            rint_cnt: 0,
            rirb_ctl: 0,
            rirb_sts: 0,
            imm_cmd: 0,
            imm_resp: 0,
            imm_valid: false,
            dp_base: [0; 2],
            streams: [Stream::default(); STREAMS],
            codec: Codec {
                mic,
                ..Codec::default()
            },
            clock: Instant::now(),
            msi: Msi::default(),
            intx_disabled: false,
            line: false,
            stop: false,
            mem,
            irq,
            msi_sink,
        };
        Self {
            cfg,
            msi_cap: at,
            sh: Arc::new(Shared {
                core: Mutex::new(core),
                wake: Condvar::new(),
            }),
        }
    }

    /// Recopie dans le cœur ce que l'invité a mis dans l'espace de configuration.
    fn sync_config(&self, c: &mut Core) {
        let b = |o: usize| u64::from(self.cfg.raw_byte(self.msi_cap + o));
        let word = |o: usize, n: usize| (0..n).fold(0, |v, k| v | b(o + k) << (8 * k));
        c.msi = Msi {
            enabled: b(2) & 1 != 0,
            address: word(4, 8),
            data: word(12, 2) as u32,
        };
        c.intx_disabled = self.cfg.command() & CMD_INTX_DISABLE != 0;
    }
}

impl Drop for Hda {
    fn drop(&mut self) {
        if let Ok(mut c) = self.sh.core.lock() {
            c.stop = true;
        }
        self.sh.wake.notify_all();
    }
}

impl PciDevice for Hda {
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }
    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }

    fn config_written(&mut self) {
        let mut c = self.sh.lock();
        let before = (c.msi.enabled, c.intx_disabled);
        self.sync_config(&mut c);
        if before != (c.msi.enabled, c.intx_disabled) {
            c.update_irq();
        }
    }

    fn bar_read(&mut self, bar: usize, off: u64, size: usize) -> u64 {
        if bar != 0 || off >= BAR_SIZE {
            return 0;
        }
        let off = off % ALIAS;
        let base = off & !3;
        let c = self.sh.lock();
        let v = u64::from(c.read32(base)) | u64::from(c.read32(base + 4)) << 32;
        let v = v >> (8 * (off & 3));
        if size >= 8 {
            v
        } else {
            v & ((1 << (size * 8)) - 1)
        }
    }

    fn bar_write(&mut self, bar: usize, off: u64, size: usize, value: u64) {
        if bar != 0 || off >= BAR_SIZE {
            return;
        }
        let off = off % ALIAS;
        let base = off & !3;
        let shift = 8 * (off & 3);
        let mask = if size >= 8 {
            u64::MAX
        } else {
            (1 << (size * 8)) - 1
        };
        // Masque d'octets : une écriture partielle ne doit pas effacer un bit d'état voisin.
        let (v, m) = ((value & mask) << shift, mask << shift);
        let mut c = self.sh.lock();
        let mut started = false;
        for (k, half) in [(0, 0), (4, 32)] {
            if (m >> half) as u32 != 0 {
                started |= c.write32(base + k, (v >> half) as u32, (m >> half) as u32);
            }
        }
        drop(c);
        if started {
            self.sh.wake.notify_all();
        }
    }

    fn state_name(&self) -> &'static str {
        "hda"
    }

    fn save_state(&self, w: &mut SnapWriter) {
        let c = self.sh.lock();
        for v in [
            c.gctl,
            c.intctl,
            c.corb_base[0],
            c.corb_base[1],
            c.rirb_base[0],
            c.rirb_base[1],
            c.imm_cmd,
            c.imm_resp,
            c.dp_base[0],
            c.dp_base[1],
            c.wall_clock(),
            c.codec.pin_config,
            c.codec.subsystem,
        ] {
            w.u32(v);
        }
        for v in [c.wakeen, c.statests, c.corb_rp, c.rint_cnt, c.codec.fmt] {
            w.u16(v);
        }
        for v in [
            c.corb_wp,
            c.corb_ctl,
            c.rirb_wp,
            c.rirb_ctl,
            c.rirb_sts,
            c.codec.stream,
            c.codec.amp[0],
            c.codec.amp[1],
            c.codec.pin_ctl,
            c.codec.eapd,
        ] {
            w.u8(v);
        }
        w.raw(&c.codec.power[..4]);
        w.bool(c.imm_valid);
        for s in &c.streams {
            for v in [s.ctl, s.lpib, s.cbl, s.bdpl, s.bdpu, s.offset] {
                w.u32(v);
            }
            for v in [s.lvi, s.fmt, s.entry] {
                w.u16(v);
            }
            w.u8(s.sts);
        }
        // Présence du micro déjà garantie par la description de la machine.
        if c.codec.mic {
            w.u32(c.codec.mic_config);
            w.u16(c.codec.in_fmt);
            for v in [c.codec.in_stream, c.codec.mic_ctl] {
                w.u8(v);
            }
            w.raw(&c.codec.in_amp);
            w.raw(&c.codec.power[4..]);
        }
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        // Tout est lu avant d'être appliqué.
        let mut d = [0u32; 13];
        for v in &mut d {
            *v = r.u32()?;
        }
        let mut h = [0u16; 5];
        for v in &mut h {
            *v = r.u16()?;
        }
        let mut b = [0u8; 10];
        r.raw_into(&mut b)?;
        let mut power = [0u8; 6];
        r.raw_into(&mut power[..4])?;
        let imm_valid = r.bool()?;
        let mut streams = [Stream::default(); STREAMS];
        for s in &mut streams {
            for v in [
                &mut s.ctl,
                &mut s.lpib,
                &mut s.cbl,
                &mut s.bdpl,
                &mut s.bdpu,
                &mut s.offset,
            ] {
                *v = r.u32()?;
            }
            for v in [&mut s.lvi, &mut s.fmt, &mut s.entry] {
                *v = r.u16()?;
            }
            s.sts = r.u8()?;
        }
        let mut input = Codec {
            mic: self.sh.lock().codec.mic,
            ..Codec::default()
        };
        if input.mic {
            input.mic_config = r.u32()?;
            input.in_fmt = r.u16()?;
            input.in_stream = r.u8()?;
            input.mic_ctl = r.u8()?;
            r.raw_into(&mut input.in_amp)?;
            r.raw_into(&mut power[4..])?;
        }
        let mut c = self.sh.lock();
        [
            c.gctl,
            c.intctl,
            c.corb_base[0],
            c.corb_base[1],
            c.rirb_base[0],
            c.rirb_base[1],
            c.imm_cmd,
            c.imm_resp,
            c.dp_base[0],
            c.dp_base[1],
        ] = d[..10].try_into().unwrap();
        // L'horloge reprend là où elle en était.
        let elapsed = Duration::from_nanos(u64::from(d[10]) * 1000 / 24);
        c.clock = Instant::now()
            .checked_sub(elapsed)
            .unwrap_or_else(Instant::now);
        [c.wakeen, c.statests, c.corb_rp, c.rint_cnt, _] = h;
        [
            c.corb_wp,
            c.corb_ctl,
            c.rirb_wp,
            c.rirb_ctl,
            c.rirb_sts,
            _,
            _,
            _,
            _,
            _,
        ] = b;
        c.codec = Codec {
            power,
            stream: b[5],
            fmt: h[4],
            amp: [b[6], b[7]],
            pin_ctl: b[8],
            eapd: b[9],
            pin_config: d[11],
            subsystem: d[12],
            ..input
        };
        c.imm_valid = imm_valid;
        c.streams = streams;
        self.sync_config(&mut c);
        Ok(())
    }

    fn restore_irq(&mut self) {
        let mut c = self.sh.lock();
        c.update_irq();
        let running = c.running_out() || c.running_in();
        drop(c);
        if running {
            self.sh.wake.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const RAM: u64 = 0x4000_0000;
    const CORB: u64 = RAM + 0x1000;
    const RIRB: u64 = RAM + 0x2000;
    const BDL: u64 = RAM + 0x3000;
    const POS: u64 = RAM + 0x3800;
    const PCM: u64 = RAM + 0x1_0000;
    const SD_IOCE: u32 = 1 << 2;
    /// Registres du premier flux de sortie.
    const SD: u64 = 0x80 + 0x20 * FIRST_OUT as u64;

    #[derive(Default)]
    struct Line(AtomicBool);
    impl IrqLine for Line {
        fn set_level(&self, level: bool) {
            self.0.store(level, Ordering::SeqCst);
        }
    }
    #[derive(Default)]
    struct Messages(AtomicUsize);
    impl MsiSink for Messages {
        fn send(&self, address: u64, data: u32) {
            assert_eq!((address, data), (0x802_0040, 0x55));
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Rig {
        dev: Hda,
        mem: Arc<GuestMemory>,
        line: Arc<Line>,
        msi: Arc<Messages>,
        wp: u8,
    }

    impl Rig {
        fn new() -> Self {
            Self::with_mic(false)
        }
        fn with_mic(mic: bool) -> Self {
            let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
            let (line, msi) = (Arc::new(Line::default()), Arc::new(Messages::default()));
            let dev = Hda::without_thread(mem.clone(), line.clone(), msi.clone(), mic);
            let mut r = Self {
                dev,
                mem,
                line,
                msi,
                wp: 0,
            };
            r.w(0x08, 4, 1);
            assert_eq!(r.r(0x0e, 2), 1, "le codec 0 s'annonce");
            r.w(0x0e, 2, 1);
            r.w(0x40, 4, CORB);
            r.w(0x50, 4, RIRB);
            r.w(0x5a, 2, 1);
            r.w(0x4c, 1, 2);
            r.w(0x5c, 1, 3);
            r.w(0x20, 4, 0xc000_00ff);
            r
        }
        fn r(&mut self, off: u64, size: usize) -> u64 {
            self.dev.bar_read(0, off, size)
        }
        fn w(&mut self, off: u64, size: usize, v: u64) {
            self.dev.bar_write(0, off, size, v);
        }
        /// Commande par les anneaux, comme un pilote.
        fn cmd(&mut self, node: u32, verb: u32) -> u32 {
            self.wp = self.wp.wrapping_add(1);
            let at = u64::from(self.wp);
            self.mem.write_u32(CORB + at * 4, node << 20 | verb);
            self.w(0x48, 2, at);
            assert!(self.line.0.load(Ordering::SeqCst), "réponse signalée");
            assert_eq!(self.r(0x58, 2), at);
            self.w(0x5d, 1, 1);
            assert!(!self.line.0.load(Ordering::SeqCst), "réponse acquittée");
            self.mem.read_u32(RIRB + at * 8).unwrap()
        }
        /// Deux tampons de 960 octets (5 ms à 48 kHz), le second signalé.
        fn play(&mut self) {
            for i in 0..960u64 {
                self.mem
                    .write_u16(PCM + i * 2, (i % 2 * 1000 + 1000) as u16);
            }
            for (i, flag) in [(0u64, 0u32), (1, 1)] {
                self.mem.write_u32(BDL + i * 16, (PCM + i * 960) as u32);
                self.mem.write_u32(BDL + i * 16 + 4, 0);
                self.mem.write_u32(BDL + i * 16 + 8, 960);
                self.mem.write_u32(BDL + i * 16 + 12, flag);
            }
            self.cmd(2, 0x2_0011);
            self.cmd(2, 0x7_0650);
            self.w(0x70, 4, POS | 1);
            self.w(SD + 0x08, 4, 1920);
            self.w(SD + 0x0c, 2, 1);
            self.w(SD + 0x12, 2, 0x0011);
            self.w(SD + 0x18, 4, BDL);
            self.w(SD + 2, 1, 0x50);
            self.w(SD, 1, u64::from(SD_RUN | SD_IOCE));
        }
        fn advance(&mut self, ms: u64) -> Option<Chunk> {
            self.dev
                .sh
                .lock()
                .advance(Duration::from_micros(ms * 1000 + 1), 1.0)
        }
    }

    /// Rampe : l'échantillon n vaut n (gauche) et -n (droite).
    struct Ramp(i16);
    impl AudioSource for Ramp {
        fn pull(&mut self, rate: u32, out: &mut [i16]) {
            assert_eq!(rate, 48_000);
            for f in out.chunks_exact_mut(2) {
                self.0 += 1;
                (f[0], f[1]) = (self.0, -self.0);
            }
        }
        fn fill_ms(&self) -> Option<f64> {
            None
        }
        fn idle(&mut self) {}
    }

    #[test]
    fn micro_decouvert_et_enregistre_en_memoire() {
        let mut r = Rig::with_mic(true);
        assert_eq!(r.cmd(1, 0xf_0004), 0x0002_0004);
        assert_eq!(r.cmd(4, 0xf_0009) >> 20, 1, "convertisseur d'entrée");
        assert_eq!(r.cmd(4, 0xf_0200), 5);
        assert_eq!(r.cmd(5, 0xf_1c00) >> 20 & 0xf, 0xa, "micro");
        assert_eq!(r.cmd(5, 0xf_000c), 1 << 5, "broche d'entrée");
        // Volume : gauche plein, droite coupée.
        r.cmd(4, 0x3_6000 | u32::from(AMP_STEPS));
        r.cmd(4, 0x3_5080);
        assert_eq!(r.cmd(4, 0xb_2000), u32::from(AMP_STEPS));
        assert_eq!(r.cmd(4, 0xb_0000), 0x80);
        for i in 0..2u64 {
            r.mem.write_u32(BDL + i * 16, (PCM + i * 960) as u32);
            r.mem.write_u32(BDL + i * 16 + 4, 0);
            r.mem.write_u32(BDL + i * 16 + 8, 960);
            r.mem.write_u32(BDL + i * 16 + 12, i as u32);
        }
        r.cmd(4, 0x2_0011);
        r.cmd(4, 0x7_0630);
        r.w(0x88, 4, 1920);
        r.w(0x8c, 2, 1);
        r.w(0x92, 2, 0x0011);
        r.w(0x98, 4, BDL);
        r.w(0x82, 1, 0x30);
        r.w(0x80, 1, u64::from(SD_RUN | SD_IOCE));
        let mut ramp = Ramp(0);
        let ms = Duration::from_micros(5001);
        r.dev.sh.lock().capture(ms, 1.0, &mut ramp);
        assert_eq!(r.mem.read_u32(PCM), Some(1), "gauche 1, droite muette");
        assert_eq!(r.mem.read_u32(PCM + 239 * 4), Some(240));
        assert_eq!(r.mem.read_u32(PCM + 240 * 4), Some(0), "pas encore dû");
        assert!(!r.line.0.load(Ordering::SeqCst));
        r.dev.sh.lock().capture(ms, 1.0, &mut ramp);
        assert_eq!(r.mem.read_u32(PCM + 479 * 4), Some(480));
        assert!(r.line.0.load(Ordering::SeqCst), "second tampon signalé");
        // L'état du micro suit la sauvegarde.
        let mut w = SnapWriter::new();
        r.dev.save_state(&mut w);
        let bytes = w.into_bytes();
        let mut other = Rig::with_mic(true);
        other.dev.load_state(&mut SnapReader::new(&bytes)).unwrap();
        assert!(other.dev.sh.lock().codec == r.dev.sh.lock().codec);
    }

    #[test]
    fn sans_micro_rien_n_est_annonce_ni_capte() {
        let mut r = Rig::new();
        assert_eq!(r.cmd(4, 0xf_0009), 0);
        r.w(0x92, 2, 0x0011);
        r.w(0x82, 1, 0x30);
        r.w(0x80, 1, u64::from(SD_RUN));
        r.dev
            .sh
            .lock()
            .capture(Duration::from_millis(5), 1.0, &mut Ramp(i16::MAX));
    }

    #[test]
    fn micro_en_mono() {
        let mut b = [0u8; 4];
        spread(&[100, 300, -4, -4], &mut b, 1, [1.0; 2]);
        assert_eq!(b, [200, 0, 252, 255]);
    }

    #[test]
    fn decouverte_du_codec() {
        let mut r = Rig::new();
        assert_eq!(r.cmd(0, 0xf_0000), CODEC_ID);
        assert_eq!(r.cmd(0, 0xf_0004), 0x0001_0001);
        assert_eq!(r.cmd(1, 0xf_0005), 1);
        assert_eq!(r.cmd(1, 0xf_0004), 0x0002_0002);
        assert_eq!(r.cmd(2, 0xf_0009) >> 20, 0, "convertisseur de sortie");
        assert_eq!(r.cmd(3, 0xf_0009) >> 20, 4, "broche");
        assert_eq!(r.cmd(3, 0xf_0200), 2);
        assert_eq!(r.cmd(3, 0xf_1c00) >> 20 & 0xf, 1, "haut-parleur");
        // Codec absent : pas de réponse.
        r.mem.write_u32(CORB + 9 * 4, 1 << 28 | 0xf_0000);
        r.w(0x48, 2, 9);
        assert_eq!(r.r(0x58, 2), 8);
        assert_eq!(r.r(0x4a, 2), 9);
    }

    #[test]
    fn commande_immediate() {
        let mut r = Rig::new();
        r.w(0x60, 4, 0xf_0000);
        r.w(0x68, 2, 1);
        assert_eq!(r.r(0x68, 2), 2);
        assert_eq!(r.r(0x64, 4) as u32, CODEC_ID);
    }

    #[test]
    fn lecture_position_et_interruption() {
        let mut r = Rig::new();
        r.play();
        let k = r.advance(5).unwrap();
        assert_eq!((k.rate, k.samples.len()), (48_000, 480));
        assert_eq!(&k.samples[..4], &[1000, 2000, 1000, 2000]);
        assert_eq!(r.r(SD + 4, 4), 960);
        assert_eq!(r.r(ALIAS + SD + 4, 4), 960);
        assert_eq!(r.mem.read_u32(POS + 8 * FIRST_OUT as u64), Some(960));
        assert!(
            !r.line.0.load(Ordering::SeqCst),
            "premier tampon non signalé"
        );
        r.advance(5);
        assert_eq!(r.r(SD + 4, 4), 0, "retour au début");
        assert!(r.line.0.load(Ordering::SeqCst));
        assert_eq!(r.r(0x24, 4) as u32, INT_GLOBAL | 1 << FIRST_OUT);
        // Modifier CTL octet par octet n'acquitte pas l'état voisin…
        r.w(SD, 1, u64::from(SD_RUN | SD_IOCE));
        assert!(r.line.0.load(Ordering::SeqCst));
        // … l'écriture d'un 1 dans l'état, si.
        r.w(SD + 3, 1, u64::from(SDSTS_BCIS));
        assert!(!r.line.0.load(Ordering::SeqCst));
        r.w(SD, 1, 0);
        assert!(r.advance(5).is_none());
    }

    #[test]
    fn msi_a_la_place_de_la_ligne() {
        let mut r = Rig::new();
        r.play();
        let at = r.dev.msi_cap;
        r.dev.cfg.write(at + 4, 4, 0x802_0040);
        r.dev.cfg.write(at + 12, 2, 0x55);
        r.dev.cfg.write(at + 2, 2, 1);
        r.dev.config_written();
        r.advance(10);
        assert_eq!(r.msi.0.load(Ordering::SeqCst), 1);
        assert!(!r.line.0.load(Ordering::SeqCst));
    }

    #[test]
    fn volume_et_sourdine() {
        let mut r = Rig::new();
        r.play();
        // Gauche en sourdine, droite à -20 dB.
        r.cmd(2, 0x3_0000 | 0xa000 | 0x80 | 74);
        r.cmd(2, 0x3_0000 | 0x9000 | 54);
        assert_eq!(r.cmd(2, 0xb_8000), 54);
        let k = r.advance(5).unwrap();
        assert_eq!(&k.samples[..2], &[0, 200]);
        // Convertisseur relié à un autre flux : rien n'est joué, la position avance quand même.
        r.cmd(2, 0x7_0610);
        assert!(r.advance(2).is_none());
        assert_ne!(r.r(SD + 4, 4), 960);
    }

    #[test]
    fn formats() {
        let f = Format::parse(0x4011);
        assert_eq!((f.rate, f.channels, f.container), (44_100, 2, 2));
        assert_eq!(Format::parse(0x0811).rate, 96_000);
        assert_eq!(Format::parse(0x0140).rate, 24_000);
        assert_eq!(mix(&[1, 0, 2, 0], 1, [1.0; 2]), [1, 1, 2, 2]);
    }

    #[test]
    fn listes_hostiles_sans_blocage() {
        let mut r = Rig::new();
        r.play();
        // Descripteurs vides : nombre de pas borné.
        for i in 0..2 {
            r.mem.write_u32(BDL + i * 16 + 8, 0);
        }
        assert_eq!(r.advance(100).unwrap().samples.len(), 9600);
        // Données puis liste hors de la RAM : silence.
        r.mem.write_u32(BDL + 8, u32::MAX);
        r.mem.write_u32(BDL + 4, u32::MAX);
        r.mem.write_u32(BDL + 24, 4);
        assert!(r.advance(5).unwrap().samples.iter().all(|s| *s == 0));
        r.w(SD + 0x1c, 4, 0xffff_ffff);
        assert!(r.advance(5).unwrap().samples.iter().all(|s| *s == 0));
        for off in (0..BAR_SIZE).step_by(4) {
            r.w(off, 8, u64::MAX);
            r.r(off, 8);
        }
    }

    #[test]
    fn etat_sauvegarde_et_relu() {
        let mut a = Rig::new();
        a.play();
        a.advance(7);
        a.cmd(2, 0x3_0000 | 0x9000 | 54);
        let save = |d: &Hda| {
            let mut w = SnapWriter::new();
            d.save_state(&mut w);
            w.into_bytes()
        };
        let bytes = save(&a.dev);
        let mut b = Rig::new();
        let mut rd = SnapReader::new(&bytes);
        b.dev.load_state(&mut rd).unwrap();
        rd.finish("hda").unwrap();
        assert!(b.dev.sh.lock().running_out());
        let clear = |s: [Stream; STREAMS]| s.map(|s| Stream { owed: 0.0, ..s });
        let (ca, cb) = (a.dev.sh.lock(), b.dev.sh.lock());
        assert_eq!(clear(ca.streams), clear(cb.streams));
        assert_eq!(ca.codec, cb.codec);
        drop((ca, cb));
        assert!(b
            .dev
            .load_state(&mut SnapReader::new(&bytes[..40]))
            .is_err());
    }

    #[test]
    fn vitesse_corrigee_dans_des_bornes() {
        assert_eq!(speed_for(None), 1.0);
        assert_eq!(speed_for(Some(TARGET_MS)), 1.0);
        assert_eq!(speed_for(Some(0.0)), 1.005);
        assert_eq!(speed_for(Some(1000.0)), 0.995);
    }

    /// Vraie carte son du Mac, en silence : après le départ, l'avance reste entre deux bornes
    /// (ni manque, ni retard qui s'accumule). Ignoré par défaut : dépend de la machine.
    #[test]
    #[ignore = "ouvre la vraie sortie audio (silence)"]
    fn rythme_tenu_sur_la_vraie_sortie() {
        let mut r = Rig::new();
        r.play();
        for i in 0..960 {
            r.mem.write_u16(PCM + i * 2, 0);
        }
        let mut sink = crate::audio::MacSpeakers::default();
        let (mut last, start) = (Instant::now(), Instant::now());
        let (mut min, mut max) = (f64::MAX, 0f64);
        while start.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(TICK);
            let now = Instant::now();
            let speed = speed_for(sink.fill_ms());
            let k = r.dev.sh.lock().advance(now - last, speed).unwrap();
            last = now;
            sink.push(k.rate, &k.samples);
            if start.elapsed() > Duration::from_secs(2) {
                let f = sink.fill_ms().unwrap();
                (min, max) = (min.min(f), max.max(f));
            }
        }
        eprintln!("avance : {min:.1} à {max:.1} ms");
        assert!(min > 5.0 && max < 80.0);
    }

    #[test]
    fn le_fil_joue_puis_s_arrete_avec_la_carte() {
        struct Count(Arc<AtomicUsize>, Arc<AtomicBool>);
        impl AudioSink for Count {
            fn push(&mut self, _: u32, s: &[i16]) {
                self.0.fetch_add(s.len(), Ordering::SeqCst);
            }
            fn fill_ms(&self) -> Option<f64> {
                None
            }
            fn idle(&mut self) {}
        }
        impl Drop for Count {
            fn drop(&mut self) {
                self.1.store(true, Ordering::SeqCst);
            }
        }
        let (n, gone) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let mut r = Rig::new();
        r.dev = Hda::new(
            r.mem.clone(),
            r.line.clone(),
            r.msi.clone(),
            Box::new(Count(n.clone(), gone.clone())),
            None,
        );
        r.wp = 0;
        r.w(0x08, 4, 1);
        r.w(0x40, 4, CORB);
        r.w(0x50, 4, RIRB);
        r.w(0x4c, 1, 2);
        r.w(0x5c, 1, 3);
        r.w(0x20, 4, 0xc000_00ff);
        r.play();
        let wait = |ok: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !ok() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(ok());
        };
        wait(&|| n.load(Ordering::SeqCst) > 9600);
        drop(r);
        wait(&|| gone.load(Ordering::SeqCst));
    }
}
