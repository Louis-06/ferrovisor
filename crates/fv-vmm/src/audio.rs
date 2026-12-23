//! Sortie audio du Mac : file d'attente AudioToolbox (`AudioQueue`) alimentée par un tampon
//! circulaire. Le micro ([`MacMic`]) suit le chemin inverse, seulement si la VM en a un et si
//! macOS l'a autorisé.
//!
//! La carte son émulée ([`crate::dev::hda`]) avance à l'horloge du Mac ; la carte réelle a la
//! sienne. L'écart est absorbé par le remplissage du tampon ([`AudioSink::fill_ms`]) que
//! l'émulation surveille pour ralentir ou accélérer très légèrement.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Destination des échantillons : stéréo, 16 bits signés, entrelacés.
pub trait AudioSink: Send {
    /// Ajoute des échantillons à la fréquence `rate` (ouvre ou rouvre la sortie si besoin).
    fn push(&mut self, rate: u32, samples: &[i16]);
    /// Durée en attente dans le tampon, en ms ; `None` : la sortie n'impose aucun rythme.
    fn fill_ms(&self) -> Option<f64>;
    /// Plus rien à jouer depuis un moment : libère la carte son du Mac.
    fn idle(&mut self);
}

/// Origine des échantillons du micro : stéréo, 16 bits signés, entrelacés.
pub trait AudioSource: Send {
    /// Remplit `out` à la fréquence `rate`, avec du silence tant que rien n'arrive. Appelée sous le
    /// verrou de la carte : ne doit jamais attendre.
    fn pull(&mut self, rate: u32, out: &mut [i16]);
    /// Durée en attente, en ms ; `None` : la source n'impose aucun rythme.
    fn fill_ms(&self) -> Option<f64>;
    /// L'invité n'enregistre plus : libère le micro du Mac.
    fn idle(&mut self);
}

/// Machine sans micro.
pub struct NoMic;

impl AudioSource for NoMic {
    fn pull(&mut self, _rate: u32, out: &mut [i16]) {
        out.fill(0);
    }
    fn fill_ms(&self) -> Option<f64> {
        None
    }
    fn idle(&mut self) {}
}

/// Avance gardée dans le tampon avant de jouer (absorbe les retards du planificateur).
pub const TARGET_MS: f64 = 40.0;
/// Au-delà, le plus ancien est jeté : le son ne prend jamais plus de retard que cela.
const MAX_MS: usize = 200;

/// Tampon partagé avec le fil d'AudioToolbox.
struct Ring {
    data: VecDeque<i16>,
    rate: u32,
    /// Attend [`TARGET_MS`] avant de jouer (départ, ou reprise après un manque).
    priming: bool,
}

impl Ring {
    fn new(rate: u32) -> Self {
        Self {
            data: VecDeque::new(),
            rate,
            priming: true,
        }
    }

    fn samples_for(&self, ms: usize) -> usize {
        self.rate as usize * ms / 1000 * 2
    }

    fn push(&mut self, s: &[i16]) {
        self.data.extend(s);
        let max = self.samples_for(MAX_MS);
        if self.data.len() > max {
            let extra = self.data.len() - self.samples_for(TARGET_MS as usize);
            self.data.drain(..extra);
        }
    }

    /// Remplit `out` ; complète par du silence s'il manque des échantillons.
    fn pull(&mut self, out: &mut [i16]) {
        if self.priming && self.data.len() >= self.samples_for(TARGET_MS as usize) {
            self.priming = false;
        }
        let n = if self.priming {
            0
        } else {
            out.len().min(self.data.len())
        };
        for (o, s) in out.iter_mut().zip(self.data.drain(..n)) {
            *o = s;
        }
        if n < out.len() {
            out[n..].fill(0);
            self.priming = true;
        }
    }

    fn fill_ms(&self) -> f64 {
        self.data.len() as f64 / 2.0 * 1000.0 / f64::from(self.rate)
    }
}

// ---------------------------------------------------------------------------------------------
// AudioToolbox
// ---------------------------------------------------------------------------------------------

type AudioQueueRef = *mut c_void;

/// `AudioStreamBasicDescription`.
#[repr(C)]
struct StreamDesc {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

/// Début de `AudioQueueBuffer` (les champs suivants ne servent pas ici).
#[repr(C)]
struct QueueBuffer {
    capacity: u32,
    data: *mut c_void,
    byte_size: u32,
}

type InputCallback = unsafe extern "C" fn(
    *mut c_void,
    AudioQueueRef,
    *mut QueueBuffer,
    *const c_void,
    u32,
    *const c_void,
);
type OutputCallback = unsafe extern "C" fn(*mut c_void, AudioQueueRef, *mut QueueBuffer);

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewOutput(
        format: *const StreamDesc,
        callback: OutputCallback,
        user: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        out: *mut AudioQueueRef,
    ) -> i32;
    fn AudioQueueNewInput(
        format: *const StreamDesc,
        callback: InputCallback,
        user: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        out: *mut AudioQueueRef,
    ) -> i32;
    fn AudioQueueAllocateBuffer(q: AudioQueueRef, size: u32, out: *mut *mut QueueBuffer) -> i32;
    fn AudioQueueEnqueueBuffer(
        q: AudioQueueRef,
        buffer: *mut QueueBuffer,
        packets: u32,
        descs: *const c_void,
    ) -> i32;
    fn AudioQueueStart(q: AudioQueueRef, at: *const c_void) -> i32;
    fn AudioQueueDispose(q: AudioQueueRef, immediate: u8) -> i32;
}

const FORMAT_LINEAR_PCM: u32 = 0x6c70_636d; // 'lpcm'
const FLAGS_S16_PACKED: u32 = 0x4 | 0x8;
const BUFFERS: usize = 3;
const BUFFER_MS: u32 = 10;

/// Fil d'AudioToolbox : `buffer` vient d'être joué, on le remplit et on le remet en file.
unsafe extern "C" fn refill(user: *mut c_void, q: AudioQueueRef, buffer: *mut QueueBuffer) {
    // SAFETY: `user` est le `Mutex<Ring>` gardé en vie par `Queue::ring` jusqu'après
    // `AudioQueueDispose` ; `buffer` vient d'`AudioQueueAllocateBuffer` (`capacity` octets,
    // alignés) et n'appartient qu'à ce rappel jusqu'à sa remise en file.
    unsafe {
        let ring = &*(user as *const Mutex<Ring>);
        let b = &mut *buffer;
        let out = std::slice::from_raw_parts_mut(b.data.cast::<i16>(), b.capacity as usize / 2);
        match ring.lock() {
            Ok(mut r) => r.pull(out),
            Err(_) => out.fill(0),
        }
        b.byte_size = b.capacity;
        AudioQueueEnqueueBuffer(q, buffer, 0, std::ptr::null());
    }
}

/// Fil d'AudioToolbox : `buffer` contient du son mono capté, on le range et on le remet en file.
unsafe extern "C" fn captured(
    user: *mut c_void,
    q: AudioQueueRef,
    buffer: *mut QueueBuffer,
    _start: *const c_void,
    _packets: u32,
    _descs: *const c_void,
) {
    // SAFETY: mêmes garanties que `refill` ; AudioToolbox a rempli `byte_size` octets.
    unsafe {
        let ring = &*(user as *const Mutex<Ring>);
        let b = &*buffer;
        let n = b.byte_size.min(b.capacity) as usize / 2;
        let mono = std::slice::from_raw_parts(b.data.cast::<i16>(), n);
        let stereo: Vec<i16> = mono.iter().flat_map(|s| [*s; 2]).collect();
        if let Ok(mut r) = ring.lock() {
            r.push(&stereo);
        }
        AudioQueueEnqueueBuffer(q, buffer, 0, std::ptr::null());
    }
}

/// Une file d'attente ouverte à une fréquence donnée.
struct Queue {
    q: AudioQueueRef,
    ring: Arc<Mutex<Ring>>,
    rate: u32,
}

// SAFETY: les fonctions AudioQueue s'appellent de n'importe quel fil ; l'accès est exclusif
// (`&mut self` du propriétaire), le tampon partagé est protégé par son verrou.
unsafe impl Send for Queue {}

impl Queue {
    /// Haut-parleurs, ou micro si `input` (mono : tous les micros savent le faire).
    fn open(rate: u32, input: bool) -> Result<Self, i32> {
        let channels = if input { 1 } else { 2 };
        let desc = StreamDesc {
            sample_rate: f64::from(rate),
            format_id: FORMAT_LINEAR_PCM,
            format_flags: FLAGS_S16_PACKED,
            bytes_per_packet: 2 * channels,
            frames_per_packet: 1,
            bytes_per_frame: 2 * channels,
            channels_per_frame: channels,
            bits_per_channel: 16,
            reserved: 0,
        };
        let ring = Arc::new(Mutex::new(Ring::new(rate)));
        let user = Arc::as_ptr(&ring) as *mut c_void;
        let mut q: AudioQueueRef = std::ptr::null_mut();
        let check = |r: i32| if r == 0 { Ok(()) } else { Err(r) };
        // SAFETY: description valide ; `user` vit aussi longtemps que la file (voir `Drop`) ; sans
        // boucle d'exécution, le rappel tourne sur un fil d'AudioToolbox.
        let null = std::ptr::null();
        check(unsafe {
            if input {
                AudioQueueNewInput(&desc, captured, user, null, null, 0, &mut q)
            } else {
                AudioQueueNewOutput(&desc, refill, user, null, null, 0, &mut q)
            }
        })?;
        // À partir d'ici, `Drop` libère la file (et ses tampons) sur tous les chemins.
        let queue = Self { q, ring, rate };
        for _ in 0..BUFFERS {
            let mut b: *mut QueueBuffer = std::ptr::null_mut();
            // SAFETY: file valide ; le premier remplissage donne du silence, un tampon de capture
            // part vide.
            unsafe {
                check(AudioQueueAllocateBuffer(
                    q,
                    rate * BUFFER_MS / 1000 * 2 * channels,
                    &mut b,
                ))?;
                if input {
                    check(AudioQueueEnqueueBuffer(q, b, 0, null))?;
                } else {
                    refill(user, q, b);
                }
            }
        }
        // SAFETY: file valide, tampons en place.
        check(unsafe { AudioQueueStart(q, std::ptr::null()) })?;
        Ok(queue)
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: file créée par `open` et libérée une seule fois. L'arrêt immédiat est synchrone :
        // plus aucun rappel ensuite, le tampon partagé peut alors être détruit.
        unsafe { AudioQueueDispose(self.q, 1) };
    }
}

/// Haut-parleurs du Mac (sortie par défaut ; macOS suit seul un changement de sortie).
#[derive(Default)]
pub struct MacSpeakers {
    queue: Option<Queue>,
    /// Ouverture refusée : on ne réessaie qu'au prochain son (après [`AudioSink::idle`]).
    failed: bool,
}

impl AudioSink for MacSpeakers {
    fn push(&mut self, rate: u32, samples: &[i16]) {
        if self.queue.as_ref().is_some_and(|q| q.rate != rate) {
            self.queue = None;
        }
        if self.queue.is_none() && !self.failed {
            match Queue::open(rate, false) {
                Ok(q) => self.queue = Some(q),
                Err(e) => {
                    self.failed = true;
                    eprintln!("fv-vmm : sortie audio du Mac indisponible (code {e})");
                }
            }
        }
        if let Some(q) = &self.queue {
            if let Ok(mut r) = q.ring.lock() {
                r.push(samples);
            }
        }
    }

    fn fill_ms(&self) -> Option<f64> {
        let q = self.queue.as_ref()?;
        q.ring.lock().ok().map(|r| r.fill_ms())
    }

    fn idle(&mut self) {
        self.queue = None;
        self.failed = false;
    }
}

/// Accord de macOS pour le micro, sans jamais le demander : c'est l'app qui le demande, quand
/// l'utilisateur active le micro. Ouvrir le micro sans accord afficherait une demande au nom du
/// programme qui a lancé la VM, et macOS tuerait la VM si ce programme n'est pas prévu pour.
fn mic_allowed() -> bool {
    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {
        static AVMediaTypeAudio: *const c_void;
    }
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
        fn sel_registerName(name: *const std::ffi::c_char) -> *const c_void;
        fn objc_msgSend();
    }
    const AUTHORIZED: isize = 3;
    // SAFETY: `+[AVCaptureDevice authorizationStatusForMediaType:]` prend un NSString et rend un
    // NSInteger ; `objc_msgSend` s'appelle avec la signature de la méthode visée.
    unsafe {
        let class = objc_getClass(c"AVCaptureDevice".as_ptr());
        if class.is_null() {
            return false;
        }
        let send: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> isize =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let sel = sel_registerName(c"authorizationStatusForMediaType:".as_ptr());
        send(class, sel, AVMediaTypeAudio) == AUTHORIZED
    }
}

/// Micro du Mac (entrée par défaut). Ouvert sur un fil à part : l'ouverture peut durer.
#[derive(Default)]
pub struct MacMic {
    state: Arc<Mutex<MicState>>,
}

#[derive(Default)]
struct MicState {
    queue: Option<Queue>,
    /// Fréquence voulue ; 0 : fermé.
    rate: u32,
    busy: bool,
    failed: bool,
}

impl AudioSource for MacMic {
    fn pull(&mut self, rate: u32, out: &mut [i16]) {
        out.fill(0);
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        st.rate = rate;
        if let Some(q) = st.queue.as_ref().filter(|q| q.rate == rate) {
            if let Ok(mut r) = q.ring.lock() {
                r.pull(out);
            }
            return;
        }
        if st.busy || st.failed {
            return;
        }
        st.busy = true;
        let state = self.state.clone();
        let spawned = std::thread::Builder::new()
            .name("micro".into())
            .spawn(move || {
                let r = if mic_allowed() {
                    Queue::open(rate, true).map_err(|e| format!("code {e}"))
                } else {
                    Err("non autorisé dans Réglages Système › Confidentialité".into())
                };
                let Ok(mut st) = state.lock() else { return };
                st.busy = false;
                // L'enregistrement a pu s'arrêter pendant l'ouverture.
                let old = match r {
                    Ok(q) if st.rate == rate => st.queue.replace(q),
                    Ok(q) => Some(q),
                    Err(e) => {
                        eprintln!("fv-vmm : micro du Mac indisponible ({e})");
                        st.failed = true;
                        None
                    }
                };
                drop(st);
                drop(old);
            });
        if spawned.is_err() {
            st.busy = false;
            st.failed = true;
        }
    }

    fn fill_ms(&self) -> Option<f64> {
        let st = self.state.lock().ok()?;
        let r = st.queue.as_ref()?.ring.lock().ok()?;
        (!r.priming).then(|| r.fill_ms())
    }

    fn idle(&mut self) {
        let old = self.state.lock().ok().and_then(|mut st| {
            st.rate = 0;
            st.failed = false;
            st.queue.take()
        });
        // Fermeture hors du verrou.
        drop(old);
    }
}

/// Essais : lit en boucle des échantillons bruts (s16le, stéréo) au lieu du micro.
pub struct FileSource {
    samples: Vec<i16>,
    at: usize,
}

impl AudioSource for FileSource {
    fn pull(&mut self, _rate: u32, out: &mut [i16]) {
        for o in out {
            *o = self.samples.get(self.at).copied().unwrap_or(0);
            self.at = (self.at + 1) % self.samples.len().max(1);
        }
    }
    fn fill_ms(&self) -> Option<f64> {
        None
    }
    fn idle(&mut self) {
        self.at = 0;
    }
}

/// Micro de cette machine : celui du Mac, ou le fichier `FV_VMM_MIC_FILE` (essais).
pub fn default_source() -> Box<dyn AudioSource> {
    if let Some(p) = std::env::var_os("FV_VMM_MIC_FILE") {
        match std::fs::read(&p) {
            Ok(b) => {
                let samples = b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]));
                return Box::new(FileSource {
                    samples: samples.collect(),
                    at: 0,
                });
            }
            Err(e) => eprintln!("fv-vmm : FV_VMM_MIC_FILE : {e}"),
        }
    }
    Box::<MacMic>::default()
}

/// Essais : écrit les échantillons bruts (s16le, stéréo) dans un fichier, sans rien jouer.
pub struct FileSink(pub std::fs::File);

impl AudioSink for FileSink {
    fn push(&mut self, _rate: u32, samples: &[i16]) {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let _ = self.0.write_all(&bytes);
    }
    fn fill_ms(&self) -> Option<f64> {
        None
    }
    fn idle(&mut self) {}
}

/// Sortie de cette machine : les haut-parleurs, ou le fichier `FV_VMM_AUDIO_DUMP` (essais).
pub fn default_sink() -> Box<dyn AudioSink> {
    if let Some(p) = std::env::var_os("FV_VMM_AUDIO_DUMP") {
        match std::fs::File::create(&p) {
            Ok(f) => return Box::new(FileSink(f)),
            Err(e) => eprintln!("fv-vmm : FV_VMM_AUDIO_DUMP : {e}"),
        }
    }
    Box::<MacSpeakers>::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attend_l_avance_puis_joue_et_se_rearme_apres_un_manque() {
        let mut r = Ring::new(48_000);
        r.push(&vec![7; 48 * 2 * 20]);
        let mut out = vec![1i16; 960];
        r.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0), "20 ms : pas assez d'avance");
        r.push(&vec![7; 48 * 2 * 20]);
        for _ in 0..4 {
            r.pull(&mut out);
            assert!(out.iter().all(|s| *s == 7));
        }
        r.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0) && r.priming);
    }

    #[test]
    fn le_retard_est_borne() {
        let mut r = Ring::new(48_000);
        r.push(&vec![1; 48 * 2 * 1000]);
        assert!((r.fill_ms() - TARGET_MS).abs() < 0.1);
    }

    /// Vraie file AudioToolbox, silencieuse : le tampon se vide au rythme de la carte son.
    /// Ignoré par défaut : dépend de la sortie audio de la machine.
    #[test]
    #[ignore = "ouvre la vraie sortie audio (silence)"]
    fn la_vraie_sortie_consomme() {
        let mut s = MacSpeakers::default();
        s.push(48_000, &vec![0; 48 * 2 * 150]);
        assert!(!s.failed, "ouverture refusée");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(s.fill_ms().unwrap() < 20.0);
        s.idle();
        assert!(s.fill_ms().is_none());
    }
}
