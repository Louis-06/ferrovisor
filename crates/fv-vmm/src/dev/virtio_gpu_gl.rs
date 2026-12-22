//! Partie pure (sans appel à la bibliothèque) du moteur OpenGL du GPU 3D Linux (étape 20c) :
//! décodage et **bornage** des commandes de contrôle virtio-gpu que l'invité envoie pour le
//! capset virgl, table des ressources `vrend`, et journal de commandes borné (diagnostic).
//!
//! Tout ce que l'invité écrit est hostile par hypothèse : le décodage des commandes 3D elles-mêmes
//! (le flux `SUBMIT_3D`) se fait dans `virglrenderer` (C, dans ce processus) ; ici, on ne laisse
//! passer vers la bibliothèque que des identifiants, des tailles et des boîtes déjà vérifiés, et
//! on ne panique jamais sur une commande mal formée (réponse d'erreur virtio à la place).

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use super::virtio_gpu::{
    RESP_ERR_INVALID_PARAMETER, RESP_ERR_INVALID_RESOURCE_ID, RESP_ERR_OUT_OF_MEMORY,
};
use crate::virgl::{CreateArgs, VBox};

/// Contextes 3D simultanés par machine.
pub const MAX_CTX: usize = 64;
/// Plus grand identifiant de contexte accepté (l'invité les numérote depuis 1).
pub const MAX_CTX_ID: u32 = 1 << 16;
/// Ressources `vrend` simultanées par machine.
pub const MAX_RESOURCES: usize = 16384;
/// Dimension maximale d'une texture (largeur, hauteur).
pub const MAX_DIM: u32 = 16384;
/// Profondeur ou nombre de couches maximal.
pub const MAX_DEPTH: u32 = 2048;
/// Taille estimée maximale d'une ressource.
pub const MAX_RES_BYTES: u64 = 1 << 30;
/// Total estimé de la mémoire hôte des ressources `vrend` d'une machine.
pub const MAX_TOTAL_BYTES: u64 = 3 << 30;
/// Morceaux de support (`ATTACH_BACKING`) par ressource.
pub const MAX_BACKING_ENTRIES: usize = 1 << 20;
/// Taille totale du support d'une ressource.
pub const MAX_BACKING_BYTES: u64 = 4 << 30;
/// Numéro de format virgl maximal accepté (au-delà : refus avant la bibliothèque).
pub const MAX_FORMAT: u32 = 400;
/// Cibles (`PIPE_TEXTURE_*`) : 0 = tampon … 8 = tableau de cubes.
pub const MAX_TARGET: u32 = 8;

/// Boîte de transfert décodée de `TRANSFER_{TO,FROM}_HOST_3D`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub vbox: VBox,
    pub offset: u64,
    pub resource: u32,
    pub level: u32,
    pub stride: u32,
    pub layer_stride: u32,
}

/// Décalage d'un champ de 32 bits (octets en petit boutisme) ; `None` si le corps est trop court.
pub fn le32(b: &[u8], i: usize) -> Option<u32> {
    b.get(i..i.checked_add(4)?)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

pub fn le64(b: &[u8], i: usize) -> Option<u64> {
    b.get(i..i.checked_add(8)?)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Cible ordinaire de plusieurs couches ?
fn is_array(target: u32) -> bool {
    matches!(target, 6..=8)
}

/// Octets par pixel supposés pour estimer la mémoire (majorant raisonnable : formats 32 bits ;
/// les formats plus larges ne dépassent pas 4x).
const EST_BPP: u64 = 4;

/// Décode `RESOURCE_CREATE_3D` (corps sans l'en-tête) et vérifie les bornes.
/// Renvoie les arguments pour la bibliothèque et la mémoire hôte estimée.
pub fn parse_create_3d(b: &[u8]) -> Result<(CreateArgs, u64), u32> {
    let g = |i| le32(b, i).ok_or(RESP_ERR_INVALID_PARAMETER);
    let a = CreateArgs {
        handle: g(0)?,
        target: g(4)?,
        format: g(8)?,
        bind: g(12)?,
        width: g(16)?,
        height: g(20)?,
        depth: g(24)?,
        array_size: g(28)?,
        last_level: g(32)?,
        nr_samples: g(36)?,
        flags: g(40)?,
    };
    if a.handle == 0 {
        return Err(RESP_ERR_INVALID_RESOURCE_ID);
    }
    if a.target > MAX_TARGET || a.format == 0 || a.format > MAX_FORMAT {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    if a.width == 0 || a.height == 0 || a.depth == 0 || a.array_size == 0 {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    if a.last_level > 15 || a.nr_samples > 16 {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    let is_buffer = a.target == 0;
    // Un tampon ne porte que sa taille en octets dans `width`.
    if is_buffer {
        if u64::from(a.width) > MAX_RES_BYTES || a.height != 1 || a.depth != 1 {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
    } else if a.width > MAX_DIM
        || a.height > MAX_DIM
        || a.depth > MAX_DEPTH
        || a.array_size > MAX_DEPTH
    {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    let layers = u64::from(a.depth.max(a.array_size));
    let mut est = if is_buffer {
        u64::from(a.width)
    } else {
        u64::from(a.width) * u64::from(a.height) * layers * EST_BPP * u64::from(a.nr_samples.max(1))
    };
    if a.last_level > 0 && !is_buffer {
        est += est / 3; // niveaux de mip : 1/4 + 1/16 + … < 1/3
    }
    if est > MAX_RES_BYTES {
        return Err(RESP_ERR_OUT_OF_MEMORY);
    }
    Ok((a, est))
}

/// Décode `TRANSFER_{TO,FROM}_HOST_3D` (corps sans l'en-tête).
pub fn parse_transfer(b: &[u8]) -> Result<Transfer, u32> {
    let g = |i| le32(b, i).ok_or(RESP_ERR_INVALID_PARAMETER);
    Ok(Transfer {
        vbox: VBox {
            x: g(0)?,
            y: g(4)?,
            z: g(8)?,
            w: g(12)?,
            h: g(16)?,
            d: g(20)?,
        },
        offset: le64(b, 24).ok_or(RESP_ERR_INVALID_PARAMETER)?,
        resource: g(32)?,
        level: g(36)?,
        stride: g(40)?,
        layer_stride: g(44)?,
    })
}

/// Décode `RESOURCE_ATTACH_BACKING` : `(ressource, [(adresse invité, longueur)])`, borné.
pub fn parse_attach_backing(b: &[u8]) -> Result<(u32, Vec<(u64, u32)>), u32> {
    let (Some(rid), Some(n)) = (le32(b, 0), le32(b, 4)) else {
        return Err(RESP_ERR_INVALID_PARAMETER);
    };
    let n = n as usize;
    // Le corps porte réellement `n` entrées de 16 octets : le nombre annoncé est borné par la taille
    // de la commande (aucune allocation proportionnelle à un champ non vérifié).
    if n == 0 || n > MAX_BACKING_ENTRIES || b.len() < 8 + n.saturating_mul(16) {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    let mut total = 0u64;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let o = 8 + i * 16;
        let addr = le64(b, o).ok_or(RESP_ERR_INVALID_PARAMETER)?;
        let len = le32(b, o + 8).ok_or(RESP_ERR_INVALID_PARAMETER)?;
        if len == 0 {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
        total += u64::from(len);
        if total > MAX_BACKING_BYTES {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
        v.push((addr, len));
    }
    Ok((rid, v))
}

/// `(x, y, largeur, hauteur, scanout, ressource)` de `SET_SCANOUT`.
pub fn parse_set_scanout(b: &[u8]) -> Result<(u32, u32, u32, u32, u32, u32), u32> {
    let g = |i| le32(b, i).ok_or(RESP_ERR_INVALID_PARAMETER);
    Ok((g(0)?, g(4)?, g(8)?, g(12)?, g(16)?, g(20)?))
}

/// Ressource `vrend` connue de la machine.
pub struct GlRes {
    pub args: CreateArgs,
    pub est_bytes: u64,
    /// Longueur du support attaché (0 : aucun).
    pub backing_len: u64,
}

impl GlRes {
    /// Dimension d'un niveau de mip (au moins 1).
    fn level_dim(v: u32, level: u32) -> u32 {
        (v >> level.min(31)).max(1)
    }

    /// Vérifie qu'un transfert reste dans la ressource (niveau, boîte, support attaché).
    pub fn check_transfer(&self, t: &Transfer) -> Result<(), u32> {
        let a = &self.args;
        if t.level > a.last_level {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
        let b = &t.vbox;
        let end = |p: u32, n: u32| u64::from(p) + u64::from(n);
        if a.target == 0 {
            // Tampon : x et largeur en octets.
            if end(b.x, b.w) > u64::from(a.width) || b.y != 0 || b.z != 0 || b.h > 1 || b.d > 1 {
                return Err(RESP_ERR_INVALID_PARAMETER);
            }
        } else {
            let (w, h) = (
                Self::level_dim(a.width, t.level),
                Self::level_dim(a.height, t.level),
            );
            let layers = if is_array(a.target) || a.target == 4 {
                a.array_size.max(a.depth)
            } else if a.target == 3 {
                Self::level_dim(a.depth, t.level)
            } else {
                1
            };
            if end(b.x, b.w) > u64::from(w)
                || end(b.y, b.h) > u64::from(h)
                || end(b.z, b.d) > u64::from(layers)
            {
                return Err(RESP_ERR_INVALID_PARAMETER);
            }
        }
        if self.backing_len == 0 || t.offset > self.backing_len {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
        Ok(())
    }
}

/// Table des ressources `vrend` et de leurs bornes.
#[derive(Default)]
pub struct GlTable {
    res: HashMap<u32, GlRes>,
    total: u64,
}

impl GlTable {
    pub fn len(&self) -> usize {
        self.res.len()
    }

    pub fn is_empty(&self) -> bool {
        self.res.is_empty()
    }

    pub fn total_bytes(&self) -> u64 {
        self.total
    }

    pub fn contains(&self, id: u32) -> bool {
        self.res.contains_key(&id)
    }

    pub fn get(&self, id: u32) -> Option<&GlRes> {
        self.res.get(&id)
    }

    pub fn ids(&self) -> Vec<u32> {
        self.res.keys().copied().collect()
    }

    /// Inscrit une ressource (après sa création réussie côté bibliothèque ; `can_create` avant).
    pub fn insert(&mut self, args: CreateArgs, est: u64) {
        self.total += est;
        self.res.insert(
            args.handle,
            GlRes {
                args,
                est_bytes: est,
                backing_len: 0,
            },
        );
    }

    /// Vérifie, avant tout appel à la bibliothèque, qu'une ressource peut être ajoutée.
    pub fn can_create(&self, id: u32, est: u64) -> Result<(), u32> {
        if self.res.contains_key(&id) {
            return Err(RESP_ERR_INVALID_RESOURCE_ID);
        }
        if self.res.len() >= MAX_RESOURCES || self.total.saturating_add(est) > MAX_TOTAL_BYTES {
            return Err(RESP_ERR_OUT_OF_MEMORY);
        }
        Ok(())
    }

    pub fn remove(&mut self, id: u32) -> Option<GlRes> {
        let r = self.res.remove(&id)?;
        self.total -= r.est_bytes;
        Some(r)
    }

    pub fn set_backing_len(&mut self, id: u32, len: u64) -> bool {
        match self.res.get_mut(&id) {
            Some(r) => {
                r.backing_len = len;
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.res.clear();
        self.total = 0;
    }
}

/// Identifiant de contexte acceptable pour une création (les contextes existants sont comptés
/// par l'appelant).
pub fn ctx_id_valid(id: u32, existing: usize) -> bool {
    (1..=MAX_CTX_ID).contains(&id) && existing < MAX_CTX
}

/// La clôture globale (32 bits) `e` retire-t-elle la clôture `p` (64 bits) ? Comparaison modulo
/// 2^32 : la bibliothèque ne rend que les 32 bits bas de l'identifiant.
pub fn global_fence_retires(p: u64, e: u32) -> bool {
    (e.wrapping_sub(p as u32) as i32) >= 0
}

/// Enregistrement du journal de commandes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdRec {
    /// Microsecondes depuis la création du journal.
    pub t_us: u64,
    pub tag: &'static str,
    pub kind: u32,
    pub ctx: u32,
    pub ring: u32,
    pub fence: u64,
    /// Taille de la commande, ou code de réponse.
    pub aux: u64,
}

/// Anneau borné en mémoire des dernières commandes de contrôle et clôtures (diagnostic du blocage
/// intermittent de Venus). Désactivé (capacité 0) sauf `FV_VMM_3D_CMDLOG=N`.
pub struct CmdRing {
    cap: usize,
    start: Instant,
    buf: VecDeque<CmdRec>,
    /// Enregistrements écrasés depuis le début.
    dropped: u64,
}

/// Capacité maximale d'un journal (garde-fou : ~64 Mio).
pub const MAX_RING: usize = 1 << 20;
/// Capacité par défaut quand la variable vaut autre chose qu'un nombre (`1`, `on`…).
pub const DEFAULT_RING: usize = 4096;

impl CmdRing {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.min(MAX_RING),
            start: Instant::now(),
            buf: VecDeque::new(),
            dropped: 0,
        }
    }

    /// Lit `FV_VMM_3D_CMDLOG` : absent, vide ou `0` : désactivé ; nombre : capacité ; sinon 4096.
    pub fn from_env() -> Self {
        Self::new(Self::cap_from(
            std::env::var("FV_VMM_3D_CMDLOG").ok().as_deref(),
        ))
    }

    pub fn cap_from(v: Option<&str>) -> usize {
        match v.map(str::trim) {
            None | Some("") | Some("0") => 0,
            Some(s) => s.parse::<usize>().map_or(DEFAULT_RING, |n| n.min(MAX_RING)),
        }
    }

    pub fn enabled(&self) -> bool {
        self.cap > 0
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn record(
        &mut self,
        tag: &'static str,
        kind: u32,
        ctx: u32,
        ring: u32,
        fence: u64,
        aux: u64,
    ) {
        if self.cap == 0 {
            return;
        }
        if self.buf.len() == self.cap {
            self.buf.pop_front();
            self.dropped += 1;
        }
        self.buf.push_back(CmdRec {
            t_us: self.start.elapsed().as_micros() as u64,
            tag,
            kind,
            ctx,
            ring,
            fence,
            aux,
        });
    }

    /// Les `last` derniers enregistrements, du plus ancien au plus récent, en lignes de texte.
    pub fn dump(&self, last: usize) -> Vec<String> {
        let skip = self.buf.len().saturating_sub(last);
        let mut out = vec![format!(
            "journal 3D : {} enregistrements gardés ({} écrasés)",
            self.buf.len(),
            self.dropped
        )];
        out.extend(self.buf.iter().skip(skip).map(|r| {
            format!(
                "{:>10.3} ms {:<7} type {:#x} ctx {} anneau {} clôture {} aux {}",
                r.t_us as f64 / 1000.0,
                r.tag,
                r.kind,
                r.ctx,
                r.ring,
                r.fence,
                r.aux
            )
        }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_body(vals: [u32; 11]) -> Vec<u8> {
        let mut v = Vec::new();
        for x in vals {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(&[0u8; 4]);
        v
    }

    // handle, target, format, bind, w, h, depth, array, last_level, samples, flags
    fn tex(id: u32) -> [u32; 11] {
        [id, 2, 1, 0x10, 1920, 1080, 1, 1, 0, 0, 0]
    }

    #[test]
    fn creation_ordinaire_decodee() {
        let (a, est) = parse_create_3d(&create_body(tex(7))).unwrap();
        assert_eq!(a.handle, 7);
        assert_eq!((a.width, a.height), (1920, 1080));
        assert_eq!(est, 1920 * 1080 * 4);
    }

    #[test]
    fn creation_corps_trop_court_ou_hostile() {
        assert_eq!(parse_create_3d(&[]), Err(RESP_ERR_INVALID_PARAMETER));
        assert_eq!(parse_create_3d(&[0u8; 43]), Err(RESP_ERR_INVALID_PARAMETER));
        let mut t = tex(0);
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_RESOURCE_ID)
        );
        t = tex(1);
        t[1] = 99; // cible
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        t = tex(1);
        t[2] = 0xffff_ffff; // format
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        t = tex(1);
        t[4] = 0; // largeur
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        t = tex(1);
        t[4] = u32::MAX;
        t[5] = u32::MAX;
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        t = tex(1);
        t[8] = 40; // niveaux
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        t = tex(1);
        t[9] = 1000; // échantillons
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn creation_trop_grosse_refusee_sans_debordement() {
        // 16384 x 16384 x 2048 couches : l'estimation ne déborde pas et dépasse le plafond.
        let t = [1, 7, 1, 0, 16384, 16384, 1, 2048, 0, 0, 0];
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_OUT_OF_MEMORY)
        );
        // Multi-échantillons : 16384 x 16384 x 4 x 16 : refusé aussi.
        let t = [1, 2, 1, 0, 16384, 16384, 1, 1, 0, 16, 0];
        assert_eq!(
            parse_create_3d(&create_body(t)),
            Err(RESP_ERR_OUT_OF_MEMORY)
        );
    }

    #[test]
    fn tampon_borne_en_octets() {
        let ok = [3, 0, 1, 0x1, 65536, 1, 1, 1, 0, 0, 0];
        let (a, est) = parse_create_3d(&create_body(ok)).unwrap();
        assert_eq!((a.target, est), (0, 65536));
        let mauvais = [3, 0, 1, 0x1, 65536, 4, 1, 1, 0, 0, 0];
        assert_eq!(
            parse_create_3d(&create_body(mauvais)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        let enorme = [3, 0, 1, 0x1, u32::MAX, 1, 1, 1, 0, 0, 0];
        assert_eq!(
            parse_create_3d(&create_body(enorme)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn mip_compte_un_tiers_de_plus() {
        let mut t = tex(1);
        t[8] = 5;
        let (_, est) = parse_create_3d(&create_body(t)).unwrap();
        let base = 1920u64 * 1080 * 4;
        assert_eq!(est, base + base / 3);
    }

    #[test]
    fn cycle_de_vie_des_ressources() {
        let mut t = GlTable::default();
        let (a, est) = parse_create_3d(&create_body(tex(5))).unwrap();
        assert!(t.can_create(5, est).is_ok());
        t.insert(a, est);
        assert_eq!(t.len(), 1);
        assert_eq!(t.total_bytes(), est);
        // doublon refusé
        assert_eq!(t.can_create(5, est), Err(RESP_ERR_INVALID_RESOURCE_ID));
        assert!(t.contains(5));
        assert!(t.set_backing_len(5, 4096));
        assert!(!t.set_backing_len(6, 4096));
        assert_eq!(t.get(5).unwrap().backing_len, 4096);
        let r = t.remove(5).unwrap();
        assert_eq!(r.est_bytes, est);
        assert_eq!(t.total_bytes(), 0);
        assert!(t.remove(5).is_none());
        assert!(t.is_empty());
    }

    #[test]
    fn plafonds_de_nombre_et_de_memoire() {
        let mut t = GlTable::default();
        let a = CreateArgs {
            target: 0,
            format: 1,
            width: 16,
            height: 1,
            depth: 1,
            array_size: 1,
            ..Default::default()
        };
        for i in 1..=MAX_RESOURCES as u32 {
            assert!(t.can_create(i, 16).is_ok());
            t.insert(CreateArgs { handle: i, ..a }, 16);
        }
        assert_eq!(t.can_create(u32::MAX, 16), Err(RESP_ERR_OUT_OF_MEMORY));
        t.clear();
        assert_eq!(t.total_bytes(), 0);
        t.insert(CreateArgs { handle: 1, ..a }, MAX_TOTAL_BYTES - 1);
        assert_eq!(t.can_create(2, 2), Err(RESP_ERR_OUT_OF_MEMORY));
        assert!(t.can_create(2, 1).is_ok());
        // Somme saturante : pas de débordement.
        assert_eq!(t.can_create(3, u64::MAX), Err(RESP_ERR_OUT_OF_MEMORY));
    }

    fn transfer_body(b: [u32; 6], off: u64, res: u32, level: u32, stride: u32, ls: u32) -> Vec<u8> {
        let mut v = Vec::new();
        for x in b {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(&off.to_le_bytes());
        for x in [res, level, stride, ls] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    }

    fn res_2d() -> GlRes {
        let (a, est) = parse_create_3d(&create_body({
            let mut t = tex(1);
            t[4] = 256;
            t[5] = 128;
            t[8] = 2;
            t
        }))
        .unwrap();
        GlRes {
            args: a,
            est_bytes: est,
            backing_len: 256 * 128 * 4,
        }
    }

    #[test]
    fn transfert_decode_et_borne() {
        let t = parse_transfer(&transfer_body([0, 0, 0, 256, 128, 1], 0, 1, 0, 1024, 0)).unwrap();
        assert_eq!((t.resource, t.level, t.stride), (1, 0, 1024));
        assert_eq!(parse_transfer(&[0u8; 47]), Err(RESP_ERR_INVALID_PARAMETER));
        let r = res_2d();
        assert!(r.check_transfer(&t).is_ok());
        // niveau 1 : 128 x 64
        let t1 = parse_transfer(&transfer_body([0, 0, 0, 128, 64, 1], 0, 1, 1, 0, 0)).unwrap();
        assert!(r.check_transfer(&t1).is_ok());
        let t1b = parse_transfer(&transfer_body([0, 0, 0, 129, 64, 1], 0, 1, 1, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&t1b), Err(RESP_ERR_INVALID_PARAMETER));
        // niveau inexistant
        let t3 = parse_transfer(&transfer_body([0, 0, 0, 1, 1, 1], 0, 1, 3, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&t3), Err(RESP_ERR_INVALID_PARAMETER));
        // débordement de x + largeur
        let tw = parse_transfer(&transfer_body(
            [u32::MAX, 0, 0, u32::MAX, 1, 1],
            0,
            1,
            0,
            0,
            0,
        ))
        .unwrap();
        assert_eq!(r.check_transfer(&tw), Err(RESP_ERR_INVALID_PARAMETER));
        // profondeur z hors d'une texture 2D
        let tz = parse_transfer(&transfer_body([0, 0, 1, 1, 1, 1], 0, 1, 0, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&tz), Err(RESP_ERR_INVALID_PARAMETER));
        // décalage hors du support
        let to = parse_transfer(&transfer_body([0, 0, 0, 1, 1, 1], u64::MAX, 1, 0, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&to), Err(RESP_ERR_INVALID_PARAMETER));
    }

    #[test]
    fn transfert_sans_support_refuse() {
        let mut r = res_2d();
        r.backing_len = 0;
        let t = parse_transfer(&transfer_body([0, 0, 0, 1, 1, 1], 0, 1, 0, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&t), Err(RESP_ERR_INVALID_PARAMETER));
    }

    #[test]
    fn transfert_de_tampon_en_octets() {
        let (a, est) = parse_create_3d(&create_body([9, 0, 1, 1, 4096, 1, 1, 1, 0, 0, 0])).unwrap();
        let r = GlRes {
            args: a,
            est_bytes: est,
            backing_len: 4096,
        };
        let ok = parse_transfer(&transfer_body([100, 0, 0, 3996, 1, 1], 0, 9, 0, 0, 0)).unwrap();
        assert!(r.check_transfer(&ok).is_ok());
        let mauvais =
            parse_transfer(&transfer_body([100, 0, 0, 3997, 1, 1], 0, 9, 0, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&mauvais), Err(RESP_ERR_INVALID_PARAMETER));
        let haut = parse_transfer(&transfer_body([0, 1, 0, 1, 1, 1], 0, 9, 0, 0, 0)).unwrap();
        assert_eq!(r.check_transfer(&haut), Err(RESP_ERR_INVALID_PARAMETER));
    }

    fn attach_body(rid: u32, n: u32, entries: &[(u64, u32)]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&rid.to_le_bytes());
        v.extend_from_slice(&n.to_le_bytes());
        for (a, l) in entries {
            v.extend_from_slice(&a.to_le_bytes());
            v.extend_from_slice(&l.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
        }
        v
    }

    #[test]
    fn support_decode_et_borne() {
        let (rid, e) =
            parse_attach_backing(&attach_body(4, 2, &[(0x1000, 4096), (0x9000, 8192)])).unwrap();
        assert_eq!((rid, e.len()), (4, 2));
        assert_eq!(e[1], (0x9000, 8192));
        // nombre annoncé supérieur au contenu : refus, sans allocation géante
        assert_eq!(
            parse_attach_backing(&attach_body(4, u32::MAX, &[(0, 1)])),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        assert_eq!(
            parse_attach_backing(&attach_body(4, 0, &[])),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        assert_eq!(
            parse_attach_backing(&[1, 2, 3]),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        // entrée de longueur nulle
        assert_eq!(
            parse_attach_backing(&attach_body(4, 1, &[(0x1000, 0)])),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
        // total hors plafond
        let un = [(0u64, u32::MAX)];
        assert!(parse_attach_backing(&attach_body(4, 1, &un)).is_ok());
        let deux = [(0u64, u32::MAX), (0, 1 << 20)];
        assert_eq!(
            parse_attach_backing(&attach_body(4, 2, &deux)),
            Err(RESP_ERR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn scanout_decode() {
        let mut v = Vec::new();
        for x in [0u32, 0, 1920, 1080, 0, 7] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        assert_eq!(parse_set_scanout(&v), Ok((0, 0, 1920, 1080, 0, 7)));
        assert_eq!(parse_set_scanout(&v[..20]), Err(RESP_ERR_INVALID_PARAMETER));
    }

    #[test]
    fn identifiants_de_contexte() {
        assert!(!ctx_id_valid(0, 0));
        assert!(ctx_id_valid(1, 0));
        assert!(ctx_id_valid(MAX_CTX_ID, 0));
        assert!(!ctx_id_valid(MAX_CTX_ID + 1, 0));
        assert!(!ctx_id_valid(1, MAX_CTX));
        assert!(ctx_id_valid(1, MAX_CTX - 1));
    }

    #[test]
    fn cloture_globale_modulo_2_32() {
        assert!(global_fence_retires(10, 10));
        assert!(global_fence_retires(9, 10));
        assert!(!global_fence_retires(11, 10));
        // passage du compteur 32 bits : 0xffff_fffe est avant 3 (donc retiré par 3)
        assert!(global_fence_retires(0xffff_fffe, 3));
        assert!(!global_fence_retires(5, 0xffff_fff0));
        // identifiants 64 bits : seuls les 32 bits bas comptent
        assert!(global_fence_retires(0x1_0000_0005, 5));
    }

    /// Générateur pseudo-aléatoire déterministe (xorshift64*).
    fn rng(state: &mut u64) -> u64 {
        *state ^= *state >> 12;
        *state ^= *state << 25;
        *state ^= *state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    #[test]
    fn commandes_hostiles_aleatoires_sans_panique() {
        let mut st = 0x1234_5678_9abc_def0u64;
        let mut res = GlTable::default();
        for i in 0..40_000u32 {
            let len = (rng(&mut st) % 220) as usize;
            let mut b: Vec<u8> = (0..len).map(|_| rng(&mut st) as u8).collect();
            // La moitié des cas : champs de taille extrêmes (0, 1, u32::MAX) pour toucher les bornes.
            if i % 2 == 0 {
                for c in b.chunks_exact_mut(4) {
                    match rng(&mut st) % 6 {
                        0 => c.copy_from_slice(&0u32.to_le_bytes()),
                        1 => c.copy_from_slice(&1u32.to_le_bytes()),
                        2 => c.copy_from_slice(&u32::MAX.to_le_bytes()),
                        _ => {}
                    }
                }
            }
            if let Ok((a, est)) = parse_create_3d(&b) {
                assert!(est <= MAX_RES_BYTES);
                if res.can_create(a.handle, est).is_ok() {
                    res.insert(a, est);
                }
            }
            if let Ok(t) = parse_transfer(&b) {
                if let Some(r) = res.get(t.resource) {
                    let _ = r.check_transfer(&t);
                }
                // Contre une ressource connue : jamais de panique non plus.
                let r = res_2d();
                let _ = r.check_transfer(&t);
            }
            if let Ok((_, e)) = parse_attach_backing(&b) {
                assert!(!e.is_empty() && e.len() <= MAX_BACKING_ENTRIES);
            }
            let _ = parse_set_scanout(&b);
            let _ = global_fence_retires(rng(&mut st), rng(&mut st) as u32);
        }
        assert!(res.total_bytes() <= MAX_TOTAL_BYTES);
        assert!(res.len() <= MAX_RESOURCES);
    }

    #[test]
    fn journal_borne_et_ordonne() {
        let mut r = CmdRing::new(3);
        assert!(r.enabled());
        for i in 0..5u32 {
            r.record("cmd", 0x207, 1, 0, u64::from(i), 0);
        }
        assert_eq!(r.len(), 3);
        let d = r.dump(10);
        assert!(d[0].contains("3 enregistrements") && d[0].contains("2 écrasés"));
        assert_eq!(d.len(), 4);
        assert!(d[1].contains("clôture 2") && d[3].contains("clôture 4"));
        // dump(last) borne aussi la sortie
        assert_eq!(r.dump(1).len(), 2);
    }

    #[test]
    fn journal_desactive_par_defaut() {
        let mut r = CmdRing::new(0);
        assert!(!r.enabled());
        r.record("cmd", 1, 1, 0, 0, 0);
        assert!(r.is_empty());
        assert_eq!(CmdRing::cap_from(None), 0);
        assert_eq!(CmdRing::cap_from(Some("")), 0);
        assert_eq!(CmdRing::cap_from(Some("0")), 0);
        assert_eq!(CmdRing::cap_from(Some("on")), DEFAULT_RING);
        assert_eq!(CmdRing::cap_from(Some("100")), 100);
        assert_eq!(CmdRing::cap_from(Some("99999999999")), MAX_RING);
        assert_eq!(CmdRing::new(usize::MAX).cap, MAX_RING);
    }
}
