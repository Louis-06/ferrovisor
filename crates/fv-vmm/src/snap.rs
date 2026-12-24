//! Instantanés à chaud (phase 10, jalon 10j) : format de fichier versionné, sérialisation binaire
//! des périphériques et portail global de mise au calme.
//!
//! ## Format (`<étiquette>.vmstate`)
//!
//! ```text
//! "FVSNAP\0\1"            magic (8 octets)
//! u32 format              version du conteneur (FORMAT_VERSION)
//! u32 vmm                 version du fv-vmm qui a écrit (informatif)
//! u64 ram_size            taille de la RAM invitée
//! u32 cpus                nombre de vCPU
//! str config              description du matériel (voir `VmSpec::fingerprint`)
//! u32 n                   nombre de sections, puis pour chacune :
//!   str nom, u32 version, u64 longueur, octets
//! u64 somme               FNV-1a 64 bits de tout ce qui précède
//! ```
//!
//! Chaque périphérique écrit sa propre section avec sa propre version : changer la disposition
//! d'un seul appareil n'invalide pas le conteneur mais l'instantané est refusé net au chargement
//! (version d'une section différente, section manquante ou en trop, matériel différent). La RAM
//! est dans un fichier creux à côté (`<étiquette>.ram`, voir `vm.rs`).
//!
//! Tous les entiers sont petit-boutistes ; les chaînes sont préfixées par leur longueur (u32).

use std::sync::{Condvar, Mutex};

/// Version du conteneur (incrémentée si l'en-tête ou la disposition des sections change).
pub const FORMAT_VERSION: u32 = 1;
/// Version du VMM écrite dans l'en-tête (informatif).
pub const VMM_VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"FVSNAP\0\x01";
/// Plafond d'une chaîne ou d'un tableau lu (garde-fou contre un fichier corrompu).
const MAX_BLOB: usize = 1 << 31;

/// Erreur de (dé)sérialisation, déjà formulée en français.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapError(pub String);

impl std::fmt::Display for SnapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SnapError {}

impl From<SnapError> for String {
    fn from(e: SnapError) -> String {
        e.0
    }
}

pub type SnapResult<T> = Result<T, SnapError>;

pub fn err<T>(msg: impl Into<String>) -> SnapResult<T> {
    Err(SnapError(msg.into()))
}

/// FNV-1a 64 bits (somme de contrôle et empreinte ; pas cryptographique).
pub fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Écrivain binaire.
#[derive(Default)]
pub struct SnapWriter {
    buf: Vec<u8>,
}

impl SnapWriter {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Octets bruts de longueur connue du lecteur (taille fixe : pas de préfixe).
    pub fn raw(&mut self, v: &[u8]) {
        self.buf.extend_from_slice(v);
    }
    /// Octets préfixés par leur longueur (u64).
    pub fn bytes(&mut self, v: &[u8]) {
        self.u64(v.len() as u64);
        self.buf.extend_from_slice(v);
    }
    pub fn str(&mut self, v: &str) {
        self.u32(v.len() as u32);
        self.buf.extend_from_slice(v.as_bytes());
    }
    pub fn opt_u64(&mut self, v: Option<u64>) {
        self.bool(v.is_some());
        self.u64(v.unwrap_or(0));
    }
    /// Tampon volumineux et surtout nul (images d'écran) : blocs de 64 Kio, les blocs nuls ne
    /// sont écrits que par leur présence.
    pub fn sparse(&mut self, v: &[u8]) {
        const B: usize = 64 * 1024;
        self.u64(v.len() as u64);
        for chunk in v.chunks(B) {
            if chunk.iter().all(|&b| b == 0) {
                self.u8(0);
            } else {
                self.u8(1);
                self.buf.extend_from_slice(chunk);
            }
        }
    }
}

/// Lecteur binaire (toutes les lectures vérifient les bornes).
pub struct SnapReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> SnapReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }
    fn take(&mut self, n: usize) -> SnapResult<&'a [u8]> {
        if n > self.remaining() {
            return err("état tronqué ou corrompu (lecture au-delà de la fin)");
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> SnapResult<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn bool(&mut self) -> SnapResult<bool> {
        Ok(self.u8()? != 0)
    }
    pub fn u16(&mut self) -> SnapResult<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> SnapResult<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn i32(&mut self) -> SnapResult<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> SnapResult<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn raw(&mut self, n: usize) -> SnapResult<&'a [u8]> {
        self.take(n)
    }
    pub fn raw_into(&mut self, out: &mut [u8]) -> SnapResult<()> {
        let n = out.len();
        out.copy_from_slice(self.take(n)?);
        Ok(())
    }
    pub fn bytes(&mut self) -> SnapResult<&'a [u8]> {
        let n = self.u64()? as usize;
        if n > MAX_BLOB {
            return err("tableau d'octets trop grand dans l'état");
        }
        self.take(n)
    }
    pub fn str(&mut self) -> SnapResult<String> {
        let n = self.u32()? as usize;
        if n > MAX_BLOB {
            return err("chaîne trop grande dans l'état");
        }
        String::from_utf8(self.take(n)?.to_vec())
            .map_err(|_| SnapError("chaîne invalide dans l'état".into()))
    }
    pub fn opt_u64(&mut self) -> SnapResult<Option<u64>> {
        let some = self.bool()?;
        let v = self.u64()?;
        Ok(some.then_some(v))
    }
    /// Relit un tampon écrit par [`SnapWriter::sparse`] (`max` : garde-fou sur la taille).
    pub fn sparse(&mut self, max: usize) -> SnapResult<Vec<u8>> {
        const B: usize = 64 * 1024;
        let n = self.u64()? as usize;
        if n > max {
            return err("tampon d'image trop grand dans l'état");
        }
        let mut out = vec![0u8; n];
        let mut at = 0;
        while at < n {
            let l = B.min(n - at);
            if self.u8()? != 0 {
                self.raw_into(&mut out[at..at + l])?;
            }
            at += l;
        }
        Ok(out)
    }
    /// Échoue s'il reste des octets non lus (disposition inattendue).
    pub fn finish(&self, what: &str) -> SnapResult<()> {
        if self.remaining() != 0 {
            return err(format!(
                "{what} : {} octets inattendus en fin de section",
                self.remaining()
            ));
        }
        Ok(())
    }
}

/// Une section : état sérialisé d'un composant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub version: u32,
    pub data: Vec<u8>,
}

/// En-tête du conteneur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub format: u32,
    pub vmm: u32,
    pub ram_size: u64,
    pub cpus: u32,
    /// Description du matériel (comparée telle quelle au chargement).
    pub config: String,
}

/// Fichier d'état complet (en-tête + sections).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateFile {
    pub header: Header,
    pub sections: Vec<Section>,
}

impl StateFile {
    pub fn new(ram_size: u64, cpus: u32, config: String) -> Self {
        Self {
            header: Header {
                format: FORMAT_VERSION,
                vmm: VMM_VERSION,
                ram_size,
                cpus,
                config,
            },
            sections: Vec::new(),
        }
    }

    pub fn add(&mut self, name: impl Into<String>, version: u32, w: SnapWriter) {
        self.sections.push(Section {
            name: name.into(),
            version,
            data: w.into_bytes(),
        });
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = SnapWriter::new();
        w.raw(MAGIC);
        w.u32(self.header.format);
        w.u32(self.header.vmm);
        w.u64(self.header.ram_size);
        w.u32(self.header.cpus);
        w.str(&self.header.config);
        w.u32(self.sections.len() as u32);
        for s in &self.sections {
            w.str(&s.name);
            w.u32(s.version);
            w.bytes(&s.data);
        }
        let mut out = w.into_bytes();
        let sum = fnv1a(&out);
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    /// Décode et vérifie (magic, version du conteneur, somme de contrôle).
    pub fn from_bytes(data: &[u8]) -> SnapResult<Self> {
        if data.len() < MAGIC.len() + 8 || &data[..MAGIC.len()] != MAGIC {
            return err("ce fichier n'est pas un instantané à chaud de Ferrovisor (magic absent)");
        }
        let (body, sum) = data.split_at(data.len() - 8);
        if fnv1a(body) != u64::from_le_bytes(sum.try_into().unwrap()) {
            return err("l'état de l'instantané est corrompu (somme de contrôle invalide)");
        }
        let mut r = SnapReader::new(&body[MAGIC.len()..]);
        let format = r.u32()?;
        if format != FORMAT_VERSION {
            return err(format!(
                "format d'instantané {format} non pris en charge (ce fv-vmm lit le format \
                 {FORMAT_VERSION})"
            ));
        }
        let header = Header {
            format,
            vmm: r.u32()?,
            ram_size: r.u64()?,
            cpus: r.u32()?,
            config: r.str()?,
        };
        let n = r.u32()? as usize;
        let mut sections = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            sections.push(Section {
                name: r.str()?,
                version: r.u32()?,
                data: r.bytes()?.to_vec(),
            });
        }
        r.finish("conteneur")?;
        Ok(Self { header, sections })
    }

    /// Compare au matériel courant : refus net, message en français, au premier écart.
    /// `expected` : `(nom, version)` de chaque section que la machine courante sait relire.
    pub fn check_compatible(
        &self,
        ram_size: u64,
        cpus: u32,
        config: &str,
        expected: &[(String, u32)],
    ) -> SnapResult<()> {
        if self.header.ram_size != ram_size {
            return err(format!(
                "la taille de RAM diffère (instantané : {} Mio, VM : {} Mio)",
                self.header.ram_size >> 20,
                ram_size >> 20
            ));
        }
        if self.header.cpus != cpus {
            return err(format!(
                "le nombre de processeurs diffère (instantané : {}, VM : {})",
                self.header.cpus, cpus
            ));
        }
        if self.header.config != config {
            return err(format!(
                "le matériel de la VM a changé depuis l'instantané (instantané : « {} » ; \
                 VM : « {config} »)",
                self.header.config
            ));
        }
        for (name, version) in expected {
            match self.section(name) {
                None => {
                    return err(format!(
                        "l'instantané ne contient pas l'état du périphérique « {name} »"
                    ))
                }
                Some(s) if s.version != *version => {
                    return err(format!(
                        "l'état du périphérique « {name} » est en version {} (ce fv-vmm lit la \
                         version {version})",
                        s.version
                    ))
                }
                _ => {}
            }
        }
        for s in &self.sections {
            if !expected.iter().any(|(n, _)| *n == s.name) {
                return err(format!(
                    "l'instantané contient un périphérique inconnu de cette VM : « {} »",
                    s.name
                ));
            }
        }
        Ok(())
    }
}

/// Sous-ensemble utile des sections pour les périphériques : un état sérialisable.
pub trait Stateful {
    /// Version de la disposition de l'état de ce périphérique (à incrémenter si elle change).
    fn state_version(&self) -> u32 {
        1
    }
    fn save_state(&self, _w: &mut SnapWriter) {}
    /// Relit l'état écrit par `save_state` (même version) dans un périphérique fraîchement créé.
    fn load_state(&mut self, _r: &mut SnapReader) -> SnapResult<()> {
        Ok(())
    }
    /// Après la restauration du GIC : ré-affirme les lignes d'interruption selon l'état relu.
    fn restore_irq(&mut self) {}
}

// -------------------------------------------------------------------------------------------
// Portail global
// -------------------------------------------------------------------------------------------

/// Portail de mise au calme : les acteurs asynchrones (fil d'E/S NVMe, NAT, console, entrées VNC,
/// TPM…) y entrent le temps d'un travail qui touche la RAM ou l'état d'un périphérique ; le
/// coordinateur d'instantané le ferme (`pause`) et attend que plus aucun travail ne soit en vol.
///
/// Un `RwLock` n'est pas utilisé : son équité n'est pas garantie, et les vCPU ne doivent jamais
/// bloquer à l'entrée (ils se garent eux-mêmes, `try_enter`).
#[derive(Default)]
pub struct Gate {
    state: Mutex<GateState>,
    cv: Condvar,
}

#[derive(Default)]
struct GateState {
    paused: bool,
    active: usize,
}

thread_local! {
    /// Profondeur de portail du fil courant (entrée réentrante : jamais de blocage sur soi-même).
    static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Témoin d'entrée dans le portail (relâché à la destruction).
pub struct GateGuard<'a> {
    gate: Option<&'a Gate>,
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        if let Some(g) = self.gate {
            let mut st = g.state.lock().unwrap();
            st.active -= 1;
            if st.active == 0 {
                g.cv.notify_all();
            }
        }
    }
}

/// Travail en vol confié à un autre fil : le portail attend aussi sa fin (relâché à la destruction).
pub struct GateHold(&'static Gate);

impl Drop for GateHold {
    fn drop(&mut self) {
        let mut st = self.0.state.lock().unwrap();
        st.active -= 1;
        if st.active == 0 {
            self.0.cv.notify_all();
        }
    }
}

impl Gate {
    /// Prolonge le travail du fil courant, qui doit déjà être dans le portail.
    pub fn hold(&'static self) -> GateHold {
        let mut st = self.state.lock().unwrap();
        debug_assert!(st.active > 0);
        st.active += 1;
        GateHold(self)
    }

    pub const fn new() -> Self {
        Self {
            state: Mutex::new(GateState {
                paused: false,
                active: 0,
            }),
            cv: Condvar::new(),
        }
    }

    /// Entre (bloque tant que le portail est fermé). Réentrant dans un même fil.
    pub fn enter(&self) -> GateGuard<'_> {
        if DEPTH.with(|d| d.get()) > 0 {
            DEPTH.with(|d| d.set(d.get() + 1));
            return GateGuard { gate: None };
        }
        let mut st = self.state.lock().unwrap();
        while st.paused {
            st = self.cv.wait(st).unwrap();
        }
        st.active += 1;
        DEPTH.with(|d| d.set(1));
        GateGuard { gate: Some(self) }
    }

    /// Entre si le portail est ouvert ; `None` s'il est fermé (le vCPU se gare puis réessaie).
    pub fn try_enter(&self) -> Option<GateGuard<'_>> {
        if DEPTH.with(|d| d.get()) > 0 {
            DEPTH.with(|d| d.set(d.get() + 1));
            return Some(GateGuard { gate: None });
        }
        let mut st = self.state.lock().unwrap();
        if st.paused {
            return None;
        }
        st.active += 1;
        DEPTH.with(|d| d.set(1));
        Some(GateGuard { gate: Some(self) })
    }

    /// Le fil courant (coordinateur d'un instantané, portail déjà fermé) peut appeler du code de
    /// périphérique qui entre dans le portail sans se bloquer lui-même.
    pub fn bypass(&self) -> GateGuard<'_> {
        DEPTH.with(|d| d.set(d.get() + 1));
        GateGuard { gate: None }
    }

    pub fn is_paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    /// Ferme le portail (plus aucune entrée) et attend la fin des travaux en vol. Un échec
    /// (délai) rouvre le portail.
    pub fn pause(&self, timeout: std::time::Duration) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.paused = true;
        let start = std::time::Instant::now();
        while st.active > 0 {
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                st.paused = false;
                self.cv.notify_all();
                return Err(format!(
                    "{} travaux asynchrones ne se terminent pas (portail)",
                    st.active
                ));
            }
            st = self.cv.wait_timeout(st, left).unwrap().0;
        }
        Ok(())
    }

    /// Rouvre le portail.
    pub fn resume(&self) {
        let mut st = self.state.lock().unwrap();
        st.paused = false;
        self.cv.notify_all();
    }
}

/// Portail unique du processus (un seul `fv-vmm` = une seule machine à la fois).
static GATE: Gate = Gate::new();

pub fn gate() -> &'static Gate {
    &GATE
}

// -------------------------------------------------------------------------------------------
// Fichier de RAM creux
// -------------------------------------------------------------------------------------------

/// Taille de bloc de la RAM sauvegardée (granule de l'hôte : une page de 16 Kio).
pub const RAM_BLOCK: usize = 16 * 1024;

/// Écrit `ram` dans `file` en sautant les blocs entièrement nuls (fichier creux). Renvoie le
/// nombre d'octets réellement écrits.
pub fn write_sparse(file: &std::fs::File, ram: &[u8]) -> std::io::Result<u64> {
    use std::os::unix::fs::FileExt;
    file.set_len(ram.len() as u64)?;
    let mut written = 0u64;
    // Regroupe les blocs non nuls contigus (écritures plus grosses).
    let mut i = 0;
    let n = ram.len();
    while i < n {
        let end = (i + RAM_BLOCK).min(n);
        if ram[i..end].iter().all(|&b| b == 0) {
            i = end;
            continue;
        }
        let start = i;
        let mut stop = end;
        while stop < n {
            let e = (stop + RAM_BLOCK).min(n);
            if ram[stop..e].iter().all(|&b| b == 0) || stop - start >= (8 << 20) {
                break;
            }
            stop = e;
        }
        file.write_all_at(&ram[start..stop], start as u64)?;
        written += (stop - start) as u64;
        i = stop;
    }
    Ok(written)
}

/// Relit un fichier creux dans `ram` (déjà à zéro : seuls les blocs de données sont lus).
pub fn read_sparse(file: &std::fs::File, ram: &mut [u8]) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;
    let len = file.metadata()?.len() as usize;
    if len != ram.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "fichier de RAM de {len} octets pour une RAM de {} octets",
                ram.len()
            ),
        ));
    }
    let fd = file.as_raw_fd();
    let mut pos: i64 = 0;
    loop {
        // SAFETY: lseek sur un descripteur valide.
        let data = unsafe { libc::lseek(fd, pos, libc::SEEK_DATA) };
        if data < 0 {
            break; // ENXIO : plus de données
        }
        // SAFETY: idem.
        let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
        let hole = if hole < 0 { len as i64 } else { hole };
        file.read_exact_at(&mut ram[data as usize..hole as usize], data as u64)?;
        pos = hole;
        if pos as usize >= len {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour_des_types_de_base() {
        let mut w = SnapWriter::new();
        w.u8(7);
        w.bool(true);
        w.u16(0xbeef);
        w.u32(0xdead_beef);
        w.i32(-5);
        w.u64(u64::MAX - 3);
        w.str("ça marche");
        w.bytes(&[1, 2, 3]);
        w.opt_u64(Some(9));
        w.opt_u64(None);
        w.raw(&[4, 5]);
        let mut big = vec![0u8; 200_000];
        big[70_000] = 7;
        w.sparse(&big);
        let b = w.into_bytes();
        assert!(b.len() < 100_000, "blocs nuls non écrits ({})", b.len());
        let mut r = SnapReader::new(&b);
        assert_eq!(r.u8().unwrap(), 7);
        assert!(r.bool().unwrap());
        assert_eq!(r.u16().unwrap(), 0xbeef);
        assert_eq!(r.u32().unwrap(), 0xdead_beef);
        assert_eq!(r.i32().unwrap(), -5);
        assert_eq!(r.u64().unwrap(), u64::MAX - 3);
        assert_eq!(r.str().unwrap(), "ça marche");
        assert_eq!(r.bytes().unwrap(), &[1, 2, 3]);
        assert_eq!(r.opt_u64().unwrap(), Some(9));
        assert_eq!(r.opt_u64().unwrap(), None);
        assert_eq!(r.raw(2).unwrap(), &[4, 5]);
        assert_eq!(r.sparse(1 << 20).unwrap(), big);
        r.finish("test").unwrap();
        assert!(r.u8().is_err(), "lecture au-delà de la fin refusée");
    }

    fn sample() -> StateFile {
        let mut f = StateFile::new(4 << 30, 2, "cpus=2;ram=4096".into());
        let mut w = SnapWriter::new();
        w.u32(42);
        f.add("pl011", 1, w);
        f.add("vcpu0", 3, SnapWriter::new());
        f
    }

    #[test]
    fn conteneur_aller_retour_et_somme() {
        let f = sample();
        let b = f.to_bytes();
        assert_eq!(StateFile::from_bytes(&b).unwrap(), f);
        // Un seul bit changé : somme invalide.
        let mut bad = b.clone();
        bad[20] ^= 1;
        assert!(StateFile::from_bytes(&bad)
            .unwrap_err()
            .0
            .contains("corrompu"));
        // Fichier tronqué ou étranger.
        assert!(StateFile::from_bytes(&b[..10]).is_err());
        assert!(StateFile::from_bytes(b"pas un instantane du tout")
            .unwrap_err()
            .0
            .contains("magic"));
    }

    #[test]
    fn format_inconnu_refuse() {
        let mut f = sample();
        f.header.format = 99;
        let e = StateFile::from_bytes(&f.to_bytes()).unwrap_err();
        assert!(e.0.contains("format d'instantané 99"), "{e}");
    }

    #[test]
    fn compatibilite_refus_nets() {
        let f = sample();
        let exp = vec![("pl011".to_string(), 1), ("vcpu0".to_string(), 3)];
        f.check_compatible(4 << 30, 2, "cpus=2;ram=4096", &exp)
            .unwrap();
        let e = f
            .check_compatible(2 << 30, 2, "cpus=2;ram=4096", &exp)
            .unwrap_err();
        assert!(e.0.contains("RAM"), "{e}");
        let e = f
            .check_compatible(4 << 30, 4, "cpus=2;ram=4096", &exp)
            .unwrap_err();
        assert!(e.0.contains("processeurs"), "{e}");
        let e = f
            .check_compatible(4 << 30, 2, "cpus=2;ram=4096;3d", &exp)
            .unwrap_err();
        assert!(e.0.contains("matériel"), "{e}");
        let mut exp2 = exp.clone();
        exp2[0].1 = 2;
        let e = f
            .check_compatible(4 << 30, 2, "cpus=2;ram=4096", &exp2)
            .unwrap_err();
        assert!(e.0.contains("version 1") && e.0.contains("pl011"), "{e}");
        exp2 = exp.clone();
        exp2.push(("nvme".into(), 1));
        let e = f
            .check_compatible(4 << 30, 2, "cpus=2;ram=4096", &exp2)
            .unwrap_err();
        assert!(e.0.contains("nvme"), "{e}");
        let e = f
            .check_compatible(4 << 30, 2, "cpus=2;ram=4096", &exp[..1])
            .unwrap_err();
        assert!(e.0.contains("inconnu") && e.0.contains("vcpu0"), "{e}");
    }

    #[test]
    fn portail_attend_les_travaux_et_bloque_les_entrees() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let g: &'static Gate = Box::leak(Box::new(Gate::new()));
        let work_done = Arc::new(AtomicBool::new(false));
        let wd = work_done.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let guard = g.enter();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            wd.store(true, Ordering::SeqCst);
            drop(guard);
        });
        rx.recv().unwrap();
        g.pause(std::time::Duration::from_secs(5)).unwrap();
        assert!(
            work_done.load(Ordering::SeqCst),
            "pause attend la fin du travail"
        );
        assert!(g.try_enter().is_none(), "fermé");
        // Un fil qui entre reste bloqué jusqu'à la réouverture.
        let entered = Arc::new(AtomicBool::new(false));
        let e2 = entered.clone();
        let t2 = std::thread::spawn(move || {
            let _g = g.enter();
            e2.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!entered.load(Ordering::SeqCst));
        g.resume();
        t2.join().unwrap();
        t.join().unwrap();
        assert!(entered.load(Ordering::SeqCst));
        assert!(g.try_enter().is_some());
    }

    #[test]
    fn portail_reentrant_et_delai() {
        let g: &'static Gate = Box::leak(Box::new(Gate::new()));
        let a = g.enter();
        let b = g.enter(); // même fil : pas d'auto-blocage même si fermé plus tard
        drop(b);
        let e = g.pause(std::time::Duration::from_millis(30)).unwrap_err();
        assert!(e.contains("portail"), "{e}");
        assert!(!g.is_paused(), "un échec rouvre le portail");
        drop(a);
        g.pause(std::time::Duration::from_millis(30)).unwrap();
        g.resume();
    }

    #[test]
    fn ram_creuse_aller_retour() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ram");
        let mut ram = vec![0u8; 8 * RAM_BLOCK + 123];
        ram[3] = 1;
        ram[5 * RAM_BLOCK + 7] = 9;
        let last = ram.len() - 1;
        ram[last] = 2;
        let f = std::fs::File::create(&p).unwrap();
        let w = write_sparse(&f, &ram).unwrap();
        assert!(w < ram.len() as u64, "blocs nuls sautés ({w})");
        drop(f);
        let f = std::fs::File::open(&p).unwrap();
        let mut back = vec![0u8; ram.len()];
        read_sparse(&f, &mut back).unwrap();
        assert_eq!(back, ram);
        let mut short = vec![0u8; 10];
        assert!(read_sparse(&f, &mut short).is_err());
    }
}
