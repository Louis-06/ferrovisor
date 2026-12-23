//! Région de mémoire partagée hôte/invité du virtio-gpu 3D (« hostmem », identifiant de mémoire
//! partagée 1, comme `VIRTIO_GPU_SHM_ID_HOST_VISIBLE` de QEMU).
//!
//! C'est un BAR de l'invité dans lequel `RESOURCE_MAP_BLOB` fait apparaître la mémoire d'un blob
//! du moteur de rendu (mémoire unifiée : le GPU Metal et l'invité voient les mêmes octets). Comme
//! sous QEMU/HVF, chaque blob est mappé dans l'espace d'adresses de l'invité par `hv_vm_map`, ce
//! qui exige l'alignement sur la page hôte (16 Kio) de l'adresse hôte, du décalage et de la taille.
//!
//! Le fond du BAR est de la mémoire anonyme (zéros, comme `hostmem-background` de QEMU) : l'invité
//! peut donc toucher n'importe quel octet de la fenêtre avec n'importe quelle instruction (un
//! abandon de données sans décodage ISV serait fatal) ; un blob remplace sa plage, la démapper la
//! rend au fond.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::mem::HostRegion;

/// Mappage dans l'espace d'adresses de l'invité (HVF en production, simulé dans les tests).
pub trait Mapper: Send {
    /// # Safety
    /// `host` doit rester valide jusqu'au démappage correspondant.
    unsafe fn map(&mut self, host: *mut u8, ipa: u64, size: usize) -> Result<(), String>;
    fn unmap(&mut self, ipa: u64, size: usize) -> Result<(), String>;
}

/// Mappeur Hypervisor.framework (lecture et écriture).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct HvfMapper;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Mapper for HvfMapper {
    unsafe fn map(&mut self, host: *mut u8, ipa: u64, size: usize) -> Result<(), String> {
        crate::hvf::vm_map(
            host,
            ipa,
            size,
            crate::hvf::HV_MEMORY_READ | crate::hvf::HV_MEMORY_WRITE,
        )
        .map_err(|e| e.to_string())
    }
    fn unmap(&mut self, ipa: u64, size: usize) -> Result<(), String> {
        crate::hvf::vm_unmap(ipa, size).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy)]
struct Overlay {
    ptr: usize,
    len: u64,
}

struct Inner {
    size: u64,
    /// Granule de mappage.
    page: u64,
    background: HostRegion,
    base: Option<u64>,
    /// Plages occupées par un blob : décalage → pointeur hôte et taille.
    blobs: BTreeMap<u64, Overlay>,
    mapper: Box<dyn Mapper>,
}

/// Fenêtre de blobs (partagée entre le périphérique PCI, qui en relaie l'adresse, et le fil GPU).
#[derive(Clone)]
pub struct HostMem(Arc<Mutex<Inner>>);

/// Fenêtre du processus, pour réparer les fautes de traduction des vCPU (une seule par VM).
static ACTIVE: Mutex<Option<HostMem>> = Mutex::new(None);
/// Nombre de réparations journalisées (les premières seulement).
static HEALED_LOGGED: OnceLock<Mutex<u32>> = OnceLock::new();

/// Répare une faute de traduction de l'invité à `ipa` si elle tombe dans la fenêtre de blobs : voir
/// [`HostMem::heal`]. `false` : hors fenêtre (ou aucune fenêtre) ; l'appelant traite le défaut.
pub fn heal_fault(ipa: u64) -> bool {
    let hm = ACTIVE.lock().unwrap().clone();
    hm.is_some_and(|h| h.heal(ipa))
}

fn fmt_base(b: Option<u64>) -> String {
    b.map_or_else(|| "aucune".to_string(), |b| format!("{b:#x}"))
}

/// Description de la fenêtre du processus (base et taille) pour les messages d'erreur fatale.
pub fn describe_active() -> String {
    match ACTIVE.lock().unwrap().clone() {
        None => "fenêtre hostmem : aucune".to_string(),
        Some(h) => {
            let g = h.0.lock().unwrap();
            format!(
                "fenêtre hostmem : base {} taille {:#x}, {} blob(s)",
                fmt_base(g.base),
                g.size,
                g.blobs.len()
            )
        }
    }
}

/// Erreurs de mappage d'un blob.
#[derive(Debug, PartialEq, Eq)]
pub enum MapError {
    /// Le BAR n'est pas (encore) activé par l'invité.
    NoBase,
    /// Adresse hôte, décalage ou taille non alignés sur la page hôte.
    Unaligned,
    /// Hors de la fenêtre.
    Range,
    /// Chevauche un autre blob.
    Overlap,
    /// Refus du framework.
    Hv(String),
}

impl HostMem {
    /// `page` : granule accepté par `mapper` (16 Kio, ou 4 Kio avec [`crate::hvf::ipa_page`]).
    pub fn new(size: u64, mapper: Box<dyn Mapper>, page: u64) -> Result<Self, String> {
        let background = HostRegion::anonymous(size as usize).map_err(|e| e.to_string())?;
        Ok(Self(Arc::new(Mutex::new(Inner {
            size,
            page,
            background,
            base: None,
            blobs: BTreeMap::new(),
            mapper,
        }))))
    }

    pub fn size(&self) -> u64 {
        self.0.lock().unwrap().size
    }

    /// Fait de cette fenêtre celle que [`heal_fault`] répare (appelé par le périphérique GPU 3D).
    pub fn register_active(&self) {
        *ACTIVE.lock().unwrap() = Some(self.clone());
    }

    /// Faute de traduction (stage 2) de l'invité à `ipa`, dans la fenêtre : la page devrait être
    /// mappée (fond ou blob). Observé (phase 14) : pendant que le fil GPU démappe/remappe des
    /// blobs voisins, un vCPU qui écrit dans un blob déjà mappé prend une faute transitoire
    /// (instruction `stp` SIMD sans ISV : fatale). Prendre le verrou attend la fin de l'opération
    /// en cours ; on remappe ensuite la page fautive (blob ou fond ; « déjà mappé » est ignoré)
    /// et l'appelant rejoue l'instruction. `false` si `ipa` est hors de la fenêtre.
    pub fn heal(&self, ipa: u64) -> bool {
        let mut g = self.0.lock().unwrap();
        let Some(base) = g.base else { return false };
        if ipa < base || ipa >= base + g.size {
            return false;
        }
        let page = g.page;
        let off = (ipa - base) & !(page - 1);
        let blob = g
            .blobs
            .range(..=off)
            .next_back()
            .filter(|(o, b)| off < **o + b.len)
            .map(|(o, b)| (*o, *b));
        let (ptr, what) = match blob {
            Some((o, b)) => ((b.ptr + (off - o) as usize) as *mut u8, "blob"),
            None => (g.bg_ptr(off), "fond"),
        };
        // SAFETY: pointeur dans le blob (valide tant qu'il existe, verrou tenu) ou dans le fond.
        let r = unsafe { g.mapper.map(ptr, base + off, page as usize) };
        let n = {
            let mut n = HEALED_LOGGED.get_or_init(|| Mutex::new(0)).lock().unwrap();
            *n += 1;
            *n
        };
        if n <= 20 {
            eprintln!(
                "fv-vmm: hostmem : faute de traduction @{ipa:#x} (fenêtre +{off:#x}, {what}) : \
                 page remappée ({})",
                r.as_ref().map_or_else(|e| e.clone(), |()| "ok".to_string())
            );
        }
        true
    }

    /// Adresse du BAR dans l'espace de l'invité (ou `None` : mémoire désactivée). Remappe tout
    /// quand elle change.
    pub fn set_base(&self, base: Option<u64>) {
        let mut g = self.0.lock().unwrap();
        if g.base == base {
            return;
        }
        eprintln!(
            "fv-vmm: hostmem {} : base {} -> {} ({} blob(s) mappé(s))",
            crate::logguard::stamp(),
            fmt_base(g.base),
            fmt_base(base),
            g.blobs.len()
        );
        g.unmap_all();
        g.base = base;
        if base.is_some() {
            g.map_all();
        }
    }

    pub fn base(&self) -> Option<u64> {
        self.0.lock().unwrap().base
    }

    /// Fait apparaître `len` octets hôte à `offset` dans la fenêtre.
    ///
    /// L'adresse hôte et le décalage doivent être alignés sur le granule (16 Kio, ou 4 Kio). **La taille,
    /// non** : elle est arrondie à la page hôte supérieure (étape 16g). Le mappage d'un blob ne
    /// peut de toute façon pas être plus fin que la page hôte, la fin de la dernière page de
    /// l'objet mappé par `mmap` existe (page entière) et un invité dont la page est de 16 Kio ou
    /// plus réserve déjà cette plage ; avec des pages de 4 Kio la queue arrondie peut chevaucher
    /// le blob voisin : `Overlap`, comme avant, sans rien casser.
    ///
    /// Sécurité : la queue arrondie reste dans la projection `mmap` du blob (segment de mémoire
    /// partagée du serveur de rendu, découpé par pages de 16 Kio sous macOS arm64) ; l'invité n'y
    /// voit donc que des octets de ce même objet, jamais une autre allocation de `fv-vmm`.
    pub fn map_blob(&self, offset: u64, host: usize, len: u64) -> Result<(), MapError> {
        let mut g = self.0.lock().unwrap();
        let mask = g.page - 1;
        if (offset | host as u64) & mask != 0 || len == 0 {
            return Err(MapError::Unaligned);
        }
        let len = len.checked_add(mask).ok_or(MapError::Range)? & !mask;
        match offset.checked_add(len) {
            Some(e) if e <= g.size => {}
            _ => return Err(MapError::Range),
        }
        if g.overlaps(offset, len) {
            return Err(MapError::Overlap);
        }
        let base = g.base.ok_or(MapError::NoBase)?;
        g.carve_background(base, offset, len);
        // SAFETY: le pointeur hôte reste valide jusqu'à `unmap_blob` (garanti par l'appelant).
        let r = unsafe { g.mapper.map(host as *mut u8, base + offset, len as usize) };
        if let Err(e) = r {
            g.restore_background(base, offset, len);
            return Err(MapError::Hv(e));
        }
        g.blobs.insert(offset, Overlay { ptr: host, len });
        Ok(())
    }

    /// Retire le blob mappé à `offset` ; `false` s'il n'y en a pas.
    pub fn unmap_blob(&self, offset: u64) -> bool {
        let mut g = self.0.lock().unwrap();
        let Some(o) = g.blobs.remove(&offset) else {
            return false;
        };
        if let Some(base) = g.base {
            let _ = g.mapper.unmap(base + offset, o.len as usize);
            g.restore_background(base, offset, o.len);
        }
        true
    }

    /// Nombre de blobs mappés (diagnostic, tests).
    pub fn blob_count(&self) -> usize {
        self.0.lock().unwrap().blobs.len()
    }

    /// Retire tout (fin de machine, réinitialisation du périphérique).
    pub fn clear(&self) {
        let mut g = self.0.lock().unwrap();
        g.unmap_all();
        g.blobs.clear();
        if g.base.is_some() {
            g.map_background_all();
        }
    }
}

impl Inner {
    fn overlaps(&self, offset: u64, len: u64) -> bool {
        self.blobs
            .iter()
            .any(|(o, b)| offset < o + b.len && *o < offset + len)
    }

    fn bg_ptr(&self, offset: u64) -> *mut u8 {
        // SAFETY: décalage dans la région de fond (vérifié par l'appelant).
        unsafe { self.background.as_ptr().add(offset as usize) }
    }

    fn map_background_all(&mut self) {
        let Some(base) = self.base else { return };
        let (p, n) = (self.bg_ptr(0), self.size as usize);
        // SAFETY: la région de fond vit autant que `Inner`.
        if let Err(e) = unsafe { self.mapper.map(p, base, n) } {
            eprintln!("fv-vmm: hostmem : mappage du fond @{base:#x} : {e}");
        }
    }

    /// Mappe le fond puis chaque blob (ce qui libère d'abord leurs plages du fond).
    fn map_all(&mut self) {
        self.map_background_all();
        let Some(base) = self.base else { return };
        let blobs: Vec<(u64, Overlay)> = self.blobs.iter().map(|(k, v)| (*k, *v)).collect();
        for (off, o) in blobs {
            let _ = self.mapper.unmap(base + off, o.len as usize);
            // SAFETY: pointeur valide tant que le blob existe.
            if let Err(e) = unsafe {
                self.mapper
                    .map(o.ptr as *mut u8, base + off, o.len as usize)
            } {
                eprintln!("fv-vmm: hostmem : remappage du blob @{off:#x} : {e}");
            }
        }
    }

    fn unmap_all(&mut self) {
        if let Some(base) = self.base {
            // Un démappage de toute la fenêtre couvre aussi les blobs.
            let _ = self.mapper.unmap(base, self.size as usize);
        }
    }

    fn carve_background(&mut self, base: u64, offset: u64, len: u64) {
        let _ = self.mapper.unmap(base + offset, len as usize);
    }

    fn restore_background(&mut self, base: u64, offset: u64, len: u64) {
        let p = self.bg_ptr(offset);
        // SAFETY: plage du fond, valide tant que `Inner` vit.
        if let Err(e) = unsafe { self.mapper.map(p, base + offset, len as usize) } {
            eprintln!("fv-vmm: hostmem : fond @{offset:#x} : {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::PAGE;

    #[derive(Default)]
    struct Log(Vec<String>);

    struct Rec(Arc<Mutex<Log>>);
    impl Mapper for Rec {
        unsafe fn map(&mut self, _h: *mut u8, ipa: u64, size: usize) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .0
                .push(format!("map {ipa:#x}+{size:#x}"));
            Ok(())
        }
        fn unmap(&mut self, ipa: u64, size: usize) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .0
                .push(format!("unmap {ipa:#x}+{size:#x}"));
            Ok(())
        }
    }

    fn rig(size: u64) -> (HostMem, Arc<Mutex<Log>>, HostRegion) {
        let log = Arc::new(Mutex::new(Log::default()));
        let hm = HostMem::new(size, Box::new(Rec(log.clone())), PAGE as u64).unwrap();
        let blob = HostRegion::anonymous(4 * PAGE).unwrap();
        (hm, log, blob)
    }

    /// Pilote 3D signé de Windows : décalages multiples de 4 Kio seulement.
    #[test]
    fn granule_de_4_kio() {
        let log = Arc::new(Mutex::new(Log::default()));
        let hm = HostMem::new(16 * PAGE as u64, Box::new(Rec(log.clone())), 4096).unwrap();
        let blob = HostRegion::anonymous(4 * PAGE).unwrap();
        hm.set_base(Some(0x80_0000_0000));
        log.lock().unwrap().0.clear();
        hm.map_blob(0x1000, blob.as_ptr() as usize, 0x1800).unwrap();
        assert_eq!(
            log.lock().unwrap().0,
            ["unmap 0x8000001000+0x2000", "map 0x8000001000+0x2000"]
        );
        // Voisin immédiat : accepté ; à cheval : refusé.
        let p = blob.as_ptr() as usize;
        assert_eq!(hm.map_blob(0x2000, p, 0x1000), Err(MapError::Overlap));
        hm.map_blob(0x3000, p, 0x1000).unwrap();
        assert_eq!(hm.map_blob(0x4800, p, 0x1000), Err(MapError::Unaligned));
    }

    #[test]
    fn blob_sans_base_ni_alignement_refuse() {
        let (hm, _log, blob) = rig(16 * PAGE as u64);
        assert_eq!(
            hm.map_blob(0, blob.as_ptr() as usize, PAGE as u64),
            Err(MapError::NoBase)
        );
        hm.set_base(Some(0x80_0000_0000));
        assert_eq!(
            hm.map_blob(0x1000, blob.as_ptr() as usize, PAGE as u64),
            Err(MapError::Unaligned)
        );
        assert_eq!(
            hm.map_blob(0, blob.as_ptr() as usize, 0),
            Err(MapError::Unaligned)
        );
        assert_eq!(
            hm.map_blob(
                0,
                unsafe { blob.as_ptr().add(0x1000) as usize },
                PAGE as u64
            ),
            Err(MapError::Unaligned)
        );
        assert_eq!(
            hm.map_blob(15 * PAGE as u64, blob.as_ptr() as usize, 2 * PAGE as u64),
            Err(MapError::Range)
        );
    }

    #[test]
    fn taille_arrondie_a_la_page_hote() {
        let (hm, log, blob) = rig(16 * PAGE as u64);
        hm.set_base(Some(0x80_0000_0000));
        log.lock().unwrap().0.clear();
        // 0x21000 octets (anneau de Venus) : mappés sur 0x24000 (9 pages hôte).
        hm.map_blob(0, blob.as_ptr() as usize, 0x21000).unwrap();
        assert_eq!(
            log.lock().unwrap().0,
            ["unmap 0x8000000000+0x24000", "map 0x8000000000+0x24000"]
        );
        // Un voisin que l'invité (pages de 4 Kio) a posé dans la queue arrondie est refusé.
        assert_eq!(
            hm.map_blob(0x21000, blob.as_ptr() as usize, 0x1000),
            Err(MapError::Unaligned)
        );
        assert_eq!(hm.map_blob(0x24000, blob.as_ptr() as usize, 0x1000), Ok(()));
        assert!(hm.unmap_blob(0));
        assert_eq!(hm.blob_count(), 1);
    }

    #[test]
    fn fond_puis_blob_puis_retour_au_fond() {
        let (hm, log, blob) = rig(16 * PAGE as u64);
        hm.set_base(Some(0x80_0000_0000));
        assert_eq!(log.lock().unwrap().0, ["map 0x8000000000+0x40000"]);
        log.lock().unwrap().0.clear();
        hm.map_blob(4 * PAGE as u64, blob.as_ptr() as usize, 2 * PAGE as u64)
            .unwrap();
        assert_eq!(
            log.lock().unwrap().0,
            ["unmap 0x8000010000+0x8000", "map 0x8000010000+0x8000"]
        );
        // Chevauchement refusé.
        assert_eq!(
            hm.map_blob(5 * PAGE as u64, blob.as_ptr() as usize, PAGE as u64),
            Err(MapError::Overlap)
        );
        assert_eq!(hm.blob_count(), 1);
        log.lock().unwrap().0.clear();
        assert!(hm.unmap_blob(4 * PAGE as u64));
        assert!(!hm.unmap_blob(4 * PAGE as u64));
        assert_eq!(
            log.lock().unwrap().0,
            ["unmap 0x8000010000+0x8000", "map 0x8000010000+0x8000"]
        );
    }

    #[test]
    fn faute_de_traduction_remappe_la_page_fautive() {
        let (hm, log, blob) = rig(16 * PAGE as u64);
        // Hors fenêtre ou fenêtre désactivée : rien à réparer.
        assert!(!hm.heal(0x80_0000_0000));
        hm.set_base(Some(0x80_0000_0000));
        hm.map_blob(4 * PAGE as u64, blob.as_ptr() as usize, 2 * PAGE as u64)
            .unwrap();
        log.lock().unwrap().0.clear();
        assert!(!hm.heal(0x7f_ffff_ffff), "avant la fenêtre");
        assert!(
            !hm.heal(0x80_0000_0000 + 16 * PAGE as u64),
            "après la fenêtre"
        );
        assert!(log.lock().unwrap().0.is_empty());
        // Page de blob : remappée à elle seule (la deuxième page du blob).
        assert!(hm.heal(0x80_0000_0000 + 5 * PAGE as u64 + 0x123));
        // Page de fond.
        assert!(hm.heal(0x80_0000_0000 + 2 * PAGE as u64));
        assert_eq!(
            log.lock().unwrap().0,
            ["map 0x8000014000+0x4000", "map 0x8000008000+0x4000"]
        );
    }

    #[test]
    fn deplacement_du_bar_remappe_les_blobs() {
        let (hm, log, blob) = rig(16 * PAGE as u64);
        hm.set_base(Some(0x80_0000_0000));
        hm.map_blob(0, blob.as_ptr() as usize, PAGE as u64).unwrap();
        log.lock().unwrap().0.clear();
        hm.set_base(Some(0x90_0000_0000));
        let l = log.lock().unwrap().0.clone();
        assert_eq!(l[0], "unmap 0x8000000000+0x40000");
        assert_eq!(l[1], "map 0x9000000000+0x40000");
        assert!(l.contains(&"map 0x9000000000+0x4000".to_string()));
        hm.set_base(None);
        assert_eq!(hm.base(), None);
    }
}
