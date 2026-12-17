//! Liens dégradés par carte (étape 15d) : latence, gigue, perte, débit maximal, duplication et
//! réordonnancement, par sens. Appliqué au port du commutateur de la carte (donc VM ↔ VM aussi).
//!
//! Sens : « sortant » = de la VM vers le réseau, « entrant » = du réseau vers la VM (comme les
//! statistiques et le pare-feu).
//!
//! Mise en œuvre sans fil ni verrou supplémentaire : chaque sens a une file de trames datées
//! (tas) lue par le fil de données du réseau, qui règle son `poll` sur la prochaine échéance. Le
//! débit est un seau à jetons « horloge virtuelle » : chaque trame occupe le lien pendant
//! `octets × 8 / débit` ; si l'attente dépasse [`MAX_QUEUE_DELAY`], la trame est perdue (file
//! pleine, comme un vrai routeur). Une carte sans dégradation n'a **pas** de `Shaper` : coût nul.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Attente maximale dans la file d'un sens limité en débit ; au-delà, la trame est perdue.
pub const MAX_QUEUE_DELAY: Duration = Duration::from_millis(1000);
/// Trames en file au plus par sens (protège la mémoire quand seule la latence est réglée).
pub const MAX_QUEUE_FRAMES: usize = 16384;

/// Dégradation d'un sens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct DirShape {
    /// Délai ajouté (millisecondes).
    #[serde(default)]
    pub latency_ms: u32,
    /// Gigue : le délai varie uniformément de ± cette valeur (millisecondes).
    #[serde(default)]
    pub jitter_ms: u32,
    /// Trames perdues, en pourcentage (0 à 100).
    #[serde(default)]
    pub loss_pct: f32,
    /// Débit maximal en kbit/s (0 : illimité).
    #[serde(default)]
    pub rate_kbit: u32,
    /// Trames dupliquées, en pourcentage.
    #[serde(default)]
    pub duplicate_pct: f32,
    /// Trames qui doublent les autres (envoyées sans délai), en pourcentage ; exige une latence.
    #[serde(default)]
    pub reorder_pct: f32,
}

// Les pourcentages sont validés (jamais NaN) : l'égalité est bien réflexive.
impl Eq for DirShape {}

impl DirShape {
    pub fn is_none(&self) -> bool {
        *self == DirShape::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.latency_ms > 60_000 {
            return Err("latence : 60000 ms au plus".into());
        }
        if self.jitter_ms > 60_000 {
            return Err("gigue : 60000 ms au plus".into());
        }
        for (n, v) in [
            ("perte", self.loss_pct),
            ("duplication", self.duplicate_pct),
            ("réordonnancement", self.reorder_pct),
        ] {
            if !(0.0..=100.0).contains(&v) || v.is_nan() {
                return Err(format!("{n} : un pourcentage entre 0 et 100 est attendu"));
            }
        }
        if self.rate_kbit != 0 && self.rate_kbit < 8 {
            return Err("débit : 8 kbit/s au moins (0 : illimité)".into());
        }
        if self.reorder_pct > 0.0 && self.latency_ms == 0 {
            return Err("le réordonnancement exige une latence (les trames non retardées doublent les autres)".into());
        }
        Ok(())
    }
}

/// Qualité du lien d'une carte.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShapeConfig {
    /// Profil appliqué (`none`, `3g`, …, `custom`) ; `None` : aucun profil (équivaut à `custom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// De la VM vers le réseau.
    #[serde(default)]
    pub out: DirShape,
    /// Du réseau vers la VM.
    #[serde(default, rename = "in")]
    pub inn: DirShape,
}

impl ShapeConfig {
    pub fn is_none(&self) -> bool {
        self.out.is_none() && self.inn.is_none()
    }
    pub fn validate(&self) -> Result<(), String> {
        self.out
            .validate()
            .map_err(|e| format!("sens sortant : {e}"))?;
        self.inn
            .validate()
            .map_err(|e| format!("sens entrant : {e}"))
    }
    /// Profil reconnu ou `custom`.
    pub fn profile_id(&self) -> String {
        match &self.profile {
            Some(p) => p.clone(),
            None if self.is_none() => "none".into(),
            None => "custom".into(),
        }
    }
}

fn sym(d: DirShape) -> ShapeConfig {
    ShapeConfig {
        profile: None,
        out: d,
        inn: d,
    }
}

/// Profils prêts : (identifiant, libellé, description).
pub const PROFILES: &[(&str, &str, &str)] = &[
    ("none", "Aucun", "Lien sans dégradation"),
    (
        "3g",
        "3G",
        "100 ms par sens, gigue 20 ms, 0,5 % de perte, 1,5 Mbit/s en réception et 750 kbit/s en émission",
    ),
    (
        "4g",
        "4G",
        "30 ms par sens, gigue 10 ms, 0,1 % de perte, 20 Mbit/s en réception et 10 Mbit/s en émission",
    ),
    (
        "wifi_poor",
        "Wi-Fi médiocre",
        "15 ms par sens, gigue 40 ms, 5 % de perte, 8 Mbit/s dans les deux sens",
    ),
    (
        "satellite",
        "Satellite",
        "300 ms par sens (600 ms aller-retour), gigue 30 ms, 1 % de perte, 10 Mbit/s en réception et 2 Mbit/s en émission",
    ),
    (
        "lossy10",
        "Ligne perdue à 10 %",
        "5,13 % de perte par sens : environ 10 % de pings sans réponse (aller-retour)",
    ),
    ("custom", "Personnalisé", "Réglages libres, par sens"),
];

/// Configuration d'un profil prêt (`None` pour `custom` ou un nom inconnu).
pub fn profile(id: &str) -> Option<ShapeConfig> {
    let mut c = match id {
        "none" => ShapeConfig::default(),
        "3g" => ShapeConfig {
            profile: None,
            out: DirShape {
                latency_ms: 100,
                jitter_ms: 20,
                loss_pct: 0.5,
                rate_kbit: 750,
                ..Default::default()
            },
            inn: DirShape {
                latency_ms: 100,
                jitter_ms: 20,
                loss_pct: 0.5,
                rate_kbit: 1500,
                ..Default::default()
            },
        },
        "4g" => ShapeConfig {
            profile: None,
            out: DirShape {
                latency_ms: 30,
                jitter_ms: 10,
                loss_pct: 0.1,
                rate_kbit: 10_000,
                ..Default::default()
            },
            inn: DirShape {
                latency_ms: 30,
                jitter_ms: 10,
                loss_pct: 0.1,
                rate_kbit: 20_000,
                ..Default::default()
            },
        },
        "wifi_poor" => sym(DirShape {
            latency_ms: 15,
            jitter_ms: 40,
            loss_pct: 5.0,
            rate_kbit: 8000,
            ..Default::default()
        }),
        "satellite" => ShapeConfig {
            profile: None,
            out: DirShape {
                latency_ms: 300,
                jitter_ms: 30,
                loss_pct: 1.0,
                rate_kbit: 2000,
                ..Default::default()
            },
            inn: DirShape {
                latency_ms: 300,
                jitter_ms: 30,
                loss_pct: 1.0,
                rate_kbit: 10_000,
                ..Default::default()
            },
        },
        "lossy10" => sym(DirShape {
            loss_pct: 5.13,
            ..Default::default()
        }),
        _ => return None,
    };
    if id != "none" {
        c.profile = Some(id.to_string());
    }
    Some(c)
}

/// Libellé d'un identifiant de profil.
pub fn profile_label(id: &str) -> &'static str {
    PROFILES
        .iter()
        .find(|p| p.0 == id)
        .map_or("Personnalisé", |p| p.1)
}

/// Identifiant d'un profil à partir de son identifiant ou de son libellé (insensible à la casse).
pub fn parse_profile(s: &str) -> Option<&'static str> {
    let l = s.trim().to_lowercase().replace([' ', '-'], "_");
    PROFILES.iter().find_map(|(id, label, _)| {
        (*id == l || label.to_lowercase().replace([' ', '-'], "_") == l).then_some(*id)
    })
}

/// Sens d'une trame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// De la VM vers le réseau.
    Out,
    /// Du réseau vers la VM.
    In,
}

/// Compteurs d'un sens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneStats {
    /// Trames réellement retardées : sorties de la file après leur échéance (ni perdues, ni vidées, ni copies).
    pub delayed: u64,
    /// Trames perdues volontairement (perte simulée).
    pub lost: u64,
    /// Trames perdues parce que la file du débit maximal était pleine.
    pub lost_rate: u64,
    pub duplicated: u64,
    pub reordered: u64,
    /// Trames actuellement en file.
    pub queued: u32,
}

/// Statistiques de la dégradation d'une carte.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShapeStats {
    pub profile: String,
    pub config: ShapeConfig,
    pub out: LaneStats,
    pub inn: LaneStats,
}

struct Item {
    due: Instant,
    seq: u64,
    frame: Vec<u8>,
    /// Trame d'origine (pas une copie « dupliquée ») : comptée comme retardée quand elle sort.
    original: bool,
}
impl PartialEq for Item {
    fn eq(&self, o: &Self) -> bool {
        self.due == o.due && self.seq == o.seq
    }
}
impl Eq for Item {}
impl Ord for Item {
    // Tas minimal : l'échéance la plus proche en premier, puis l'ordre d'arrivée.
    fn cmp(&self, o: &Self) -> Ordering {
        (o.due, o.seq).cmp(&(self.due, self.seq))
    }
}
impl PartialOrd for Item {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

struct LaneState {
    cfg: DirShape,
    /// Horloge virtuelle du lien : fin d'émission de la dernière trame acceptée.
    next_free: Instant,
    /// Dernière échéance donnée à une trame non « doublante » (garde l'ordre malgré la gigue).
    last_release: Instant,
    heap: BinaryHeap<Item>,
    seq: u64,
    stats: LaneStats,
}

impl LaneState {
    fn new(cfg: DirShape, now: Instant) -> Self {
        Self {
            cfg,
            next_free: now,
            last_release: now,
            heap: BinaryHeap::new(),
            seq: 0,
            stats: LaneStats::default(),
        }
    }
}

/// Ce qu'il advient d'une trame soumise au dégradeur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// Remise tout de suite.
    Pass,
    /// Copiée dans la file : [`Shaper::pop_due`] la rendra à son heure.
    Queued,
    /// Perdue (perte simulée ou file pleine).
    Lost,
}

pub struct Shaper {
    cfg: ShapeConfig,
    out: LaneState,
    inn: LaneState,
    rng: u64,
}

impl Shaper {
    pub fn new(cfg: ShapeConfig, now: Instant) -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
            ^ (u64::from(std::process::id()) << 32);
        Self::with_seed(cfg, now, seed)
    }

    pub fn with_seed(cfg: ShapeConfig, now: Instant, seed: u64) -> Self {
        Self {
            out: LaneState::new(cfg.out, now),
            inn: LaneState::new(cfg.inn, now),
            cfg,
            rng: seed | 1,
        }
    }

    pub fn config(&self) -> &ShapeConfig {
        &self.cfg
    }

    /// Change les réglages à chaud ; les trames déjà en file gardent leur échéance.
    pub fn set_config(&mut self, cfg: ShapeConfig) {
        self.out.cfg = cfg.out;
        self.inn.cfg = cfg.inn;
        self.cfg = cfg;
    }

    /// Plus rien à faire : réglages vides et files vides (la carte peut perdre son dégradeur).
    pub fn is_idle(&self) -> bool {
        self.cfg.is_none() && self.out.heap.is_empty() && self.inn.heap.is_empty()
    }

    fn rand(&mut self) -> u64 {
        // xorshift64*.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Nombre uniforme dans [0, 1).
    fn unit(&mut self) -> f64 {
        (self.rand() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn chance(&mut self, pct: f32) -> bool {
        pct > 0.0 && self.unit() * 100.0 < f64::from(pct)
    }

    fn lane(&mut self, l: Lane) -> &mut LaneState {
        match l {
            Lane::Out => &mut self.out,
            Lane::In => &mut self.inn,
        }
    }

    /// Soumet une trame. `Queued` : une copie est gardée, l'appelant ne la remet pas.
    pub fn submit(&mut self, l: Lane, frame: &[u8], now: Instant) -> Fate {
        let cfg = self.lane(l).cfg;
        if cfg.is_none() {
            return Fate::Pass;
        }
        if self.chance(cfg.loss_pct) {
            self.lane(l).stats.lost += 1;
            return Fate::Lost;
        }
        // Débit : le lien est occupé jusqu'à `next_free`.
        let mut base = now;
        if cfg.rate_kbit > 0 {
            let ln = self.lane(l);
            let start = ln.next_free.max(now);
            if start - now > MAX_QUEUE_DELAY {
                ln.stats.lost_rate += 1;
                return Fate::Lost;
            }
            let tx = Duration::from_secs_f64(
                frame.len() as f64 * 8.0 / (f64::from(cfg.rate_kbit) * 1000.0),
            );
            ln.next_free = start + tx;
            base = ln.next_free;
        }
        if self.lane(l).heap.len() >= MAX_QUEUE_FRAMES {
            self.lane(l).stats.lost_rate += 1;
            return Fate::Lost;
        }
        // Délai : latence ± gigue (jamais négatif).
        let mut delay_ms = f64::from(cfg.latency_ms);
        if cfg.jitter_ms > 0 {
            delay_ms += (self.unit() * 2.0 - 1.0) * f64::from(cfg.jitter_ms);
        }
        let mut due = base + Duration::from_secs_f64(delay_ms.max(0.0) / 1000.0);
        let reordered = cfg.latency_ms > 0 && self.chance(cfg.reorder_pct);
        if reordered {
            due = base;
            self.lane(l).stats.reordered += 1;
        } else {
            let ln = self.lane(l);
            due = due.max(ln.last_release);
            ln.last_release = due;
        }
        let dup = self.chance(cfg.duplicate_pct);
        let ln = self.lane(l);
        if dup {
            ln.stats.duplicated += 1;
            ln.seq += 1;
            let seq = ln.seq;
            ln.heap.push(Item {
                due: due.max(now),
                seq,
                frame: frame.to_vec(),
                original: false,
            });
        }
        if due <= now {
            return Fate::Pass;
        }
        ln.seq += 1;
        let seq = ln.seq;
        ln.heap.push(Item {
            due,
            seq,
            frame: frame.to_vec(),
            original: true,
        });
        Fate::Queued
    }

    /// Prochaine trame échue du sens `l`.
    pub fn pop_due(&mut self, l: Lane, now: Instant) -> Option<Vec<u8>> {
        let ln = self.lane(l);
        if ln.heap.peek().is_some_and(|i| i.due <= now) {
            let item = ln.heap.pop()?;
            // « Retardée » : sortie réellement différée de la file (pas perdue ni vidée avant).
            if item.original {
                ln.stats.delayed += 1;
            }
            return Some(item.frame);
        }
        None
    }

    /// Prochaine échéance, tous sens confondus.
    pub fn next_due(&self) -> Option<Instant> {
        [self.out.heap.peek(), self.inn.heap.peek()]
            .into_iter()
            .flatten()
            .map(|i| i.due)
            .min()
    }

    /// Trames en file vers la VM, pondérées pour la contre-pression du NAT : avec un débit
    /// maximal, le NAT cesse de lire l'Internet quand la file est déjà longue (sinon la file
    /// pleine perdrait des segments que le NAT ne retransmet que lentement).
    pub fn backlog_in(&self) -> usize {
        if self.inn.cfg.rate_kbit > 0 {
            self.inn.heap.len() * 8
        } else {
            0
        }
    }

    pub fn stats(&self) -> ShapeStats {
        let mut s = ShapeStats {
            profile: self.cfg.profile_id(),
            config: self.cfg.clone(),
            out: self.out.stats,
            inn: self.inn.stats,
        };
        s.out.queued = self.out.heap.len() as u32;
        s.inn.queued = self.inn.heap.len() as u32;
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(d: DirShape) -> ShapeConfig {
        sym(d)
    }
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn sans_degradation_tout_passe() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(ShapeConfig::default(), t0, 7);
        assert!(s.is_idle());
        for _ in 0..100 {
            assert_eq!(s.submit(Lane::Out, &[0; 100], t0), Fate::Pass);
        }
        assert_eq!(s.next_due(), None);
    }

    #[test]
    fn retardee_seulement_a_la_sortie_de_la_file() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                duplicate_pct: 100.0,
                ..Default::default()
            }),
            t0,
            3,
        );
        assert_eq!(s.submit(Lane::Out, b"a", t0), Fate::Queued);
        // En file, pas encore sortie : pas comptée.
        assert_eq!(s.stats().out.delayed, 0);
        // L'original et sa copie sortent ; seul l'original compte comme « retardé ».
        assert!(s.pop_due(Lane::Out, t0 + ms(100)).is_some());
        assert!(s.pop_due(Lane::Out, t0 + ms(100)).is_some());
        assert_eq!(s.stats().out.delayed, 1);
        assert_eq!(s.stats().out.duplicated, 1);
    }

    #[test]
    fn latence_et_ordre() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 200,
                ..Default::default()
            }),
            t0,
            1,
        );
        assert_eq!(s.submit(Lane::Out, b"a", t0), Fate::Queued);
        assert_eq!(s.submit(Lane::Out, b"b", t0 + ms(10)), Fate::Queued);
        assert_eq!(s.pop_due(Lane::Out, t0 + ms(199)), None);
        assert_eq!(s.pop_due(Lane::Out, t0 + ms(200)).unwrap(), b"a");
        assert_eq!(s.pop_due(Lane::Out, t0 + ms(209)), None);
        assert_eq!(s.pop_due(Lane::Out, t0 + ms(210)).unwrap(), b"b");
        assert_eq!(s.next_due(), None);
        assert_eq!(s.stats().out.delayed, 2);
        // L'autre sens est indépendant mais ici symétrique.
        assert_eq!(s.submit(Lane::In, b"c", t0), Fate::Queued);
    }

    #[test]
    fn sens_independants() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            ShapeConfig {
                profile: None,
                out: DirShape {
                    latency_ms: 50,
                    ..Default::default()
                },
                inn: DirShape::default(),
            },
            t0,
            1,
        );
        assert_eq!(s.submit(Lane::Out, b"a", t0), Fate::Queued);
        assert_eq!(s.submit(Lane::In, b"a", t0), Fate::Pass);
    }

    #[test]
    fn gigue_bornee_et_ordre_conserve() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                jitter_ms: 50,
                ..Default::default()
            }),
            t0,
            42,
        );
        let mut dues = Vec::new();
        for i in 0..500u32 {
            assert_eq!(
                s.submit(Lane::Out, &i.to_be_bytes(), t0 + ms(u64::from(i))),
                Fate::Queued
            );
        }
        let mut last = 0u32;
        let mut order_ok = true;
        let end = t0 + ms(2000);
        while let Some(f) = s.pop_due(Lane::Out, end) {
            let n = u32::from_be_bytes(f.try_into().unwrap());
            order_ok &= n >= last;
            last = n;
            dues.push(n);
        }
        assert_eq!(dues.len(), 500);
        assert!(order_ok, "la gigue ne réordonne pas");
        // Les échéances restent dans [50, 150] ms après l'arrivée (+ ordre conservé).
        let mut s2 = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                jitter_ms: 50,
                ..Default::default()
            }),
            t0,
            5,
        );
        for _ in 0..200 {
            s2.submit(Lane::In, b"x", t0);
        }
        // Rien avant 50 ms, tout avant 150 ms (échéances croissantes bornées).
        assert!(s2.pop_due(Lane::In, t0 + ms(49)).is_none());
        let mut n = 0;
        while s2.pop_due(Lane::In, t0 + ms(150)).is_some() {
            n += 1;
        }
        assert_eq!(n, 200);
    }

    #[test]
    fn perte_proche_du_taux() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                loss_pct: 10.0,
                ..Default::default()
            }),
            t0,
            99,
        );
        let lost = (0..20000)
            .filter(|_| s.submit(Lane::Out, &[0; 60], t0) == Fate::Lost)
            .count();
        assert!((1800..2200).contains(&lost), "perdues : {lost}");
        assert_eq!(s.stats().out.lost, lost as u64);
        // Perte seule : aucune trame retardée.
        assert_eq!(s.stats().out.delayed, 0);
        // 0 % : jamais ; 100 % : toujours.
        let mut z = Shaper::with_seed(
            cfg(DirShape {
                loss_pct: 100.0,
                ..Default::default()
            }),
            t0,
            3,
        );
        assert_eq!(z.submit(Lane::In, b"x", t0), Fate::Lost);
    }

    #[test]
    fn debit_maximal_horloge_virtuelle_et_file_pleine() {
        let t0 = Instant::now();
        // 800 kbit/s : une trame de 1000 octets occupe le lien 10 ms.
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                rate_kbit: 800,
                ..Default::default()
            }),
            t0,
            1,
        );
        let f = vec![0u8; 1000];
        assert_eq!(s.submit(Lane::Out, &f, t0), Fate::Queued); // part à t0+10 ms
        assert_eq!(s.submit(Lane::Out, &f, t0), Fate::Queued); // t0+20
        assert!(s.pop_due(Lane::Out, t0 + ms(9)).is_none());
        assert!(s.pop_due(Lane::Out, t0 + ms(10)).is_some());
        assert!(s.pop_due(Lane::Out, t0 + ms(19)).is_none());
        assert!(s.pop_due(Lane::Out, t0 + ms(20)).is_some());
        // Lien au repos : la 3e trame (envoyée plus tard) n'attend que sa propre durée.
        assert_eq!(s.submit(Lane::Out, &f, t0 + ms(500)), Fate::Queued);
        assert!(s.pop_due(Lane::Out, t0 + ms(510)).is_some());
        // Saturation : plus d'une seconde d'attente, la trame est perdue.
        let mut n_ok = 0;
        let mut n_lost = 0;
        for _ in 0..200 {
            match s.submit(Lane::Out, &f, t0 + ms(600)) {
                Fate::Lost => n_lost += 1,
                _ => n_ok += 1,
            }
        }
        // 1 s à 100 trames/s : environ 100 acceptées.
        assert!((98..=102).contains(&n_ok), "acceptées : {n_ok}");
        assert_eq!(n_lost + n_ok, 200);
        assert_eq!(s.stats().out.lost_rate, n_lost);
        // Le débit mesuré sur la durée donne bien le débit réglé.
        let mut m = Shaper::with_seed(
            cfg(DirShape {
                rate_kbit: 5000,
                ..Default::default()
            }),
            t0,
            1,
        );
        let mut last = t0;
        for _ in 0..400 {
            m.submit(Lane::In, &[0; 1500], t0);
            last = m.inn.next_free;
        }
        let kbit = 400.0 * 1500.0 * 8.0 / (last - t0).as_secs_f64() / 1000.0;
        assert!((4990.0..5010.0).contains(&kbit), "{kbit}");
    }

    #[test]
    fn duplication_et_reordonnancement() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                duplicate_pct: 100.0,
                ..Default::default()
            }),
            t0,
            1,
        );
        s.submit(Lane::Out, b"a", t0);
        let mut n = 0;
        while s.pop_due(Lane::Out, t0 + ms(100)).is_some() {
            n += 1;
        }
        assert_eq!(n, 2);
        assert_eq!(s.stats().out.duplicated, 1);
        // Réordonnancement à 100 % : tout est envoyé sans délai.
        let mut r = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                reorder_pct: 100.0,
                ..Default::default()
            }),
            t0,
            1,
        );
        assert_eq!(r.submit(Lane::Out, b"a", t0), Fate::Pass);
        assert_eq!(r.stats().out.reordered, 1);
        // Une trame retardée puis une « doublante » : la seconde sort la première.
        let mut m = Shaper::with_seed(
            ShapeConfig {
                profile: None,
                out: DirShape {
                    latency_ms: 100,
                    reorder_pct: 50.0,
                    ..Default::default()
                },
                inn: DirShape::default(),
            },
            t0,
            11,
        );
        let mut passed = 0;
        let mut queued = 0;
        for _ in 0..400 {
            match m.submit(Lane::Out, b"x", t0) {
                Fate::Pass => passed += 1,
                Fate::Queued => queued += 1,
                Fate::Lost => unreachable!(),
            }
        }
        assert!(
            (150..250).contains(&passed),
            "doublantes : {passed} / {queued}"
        );
    }

    #[test]
    fn reglage_a_chaud_et_repos() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                ..Default::default()
            }),
            t0,
            1,
        );
        s.submit(Lane::Out, b"a", t0);
        s.set_config(ShapeConfig::default());
        assert!(!s.is_idle(), "une trame est encore en file");
        // La trame déjà en file garde son échéance ; les suivantes passent tout de suite.
        assert_eq!(s.submit(Lane::Out, b"b", t0), Fate::Pass);
        assert!(s.pop_due(Lane::Out, t0 + ms(100)).is_some());
        assert!(s.is_idle());
    }

    #[test]
    fn contre_pression_seulement_avec_debit() {
        let t0 = Instant::now();
        let mut s = Shaper::with_seed(
            cfg(DirShape {
                latency_ms: 100,
                ..Default::default()
            }),
            t0,
            1,
        );
        for _ in 0..10 {
            s.submit(Lane::In, &[0; 100], t0);
        }
        assert_eq!(s.backlog_in(), 0);
        let mut r = Shaper::with_seed(
            cfg(DirShape {
                rate_kbit: 1000,
                ..Default::default()
            }),
            t0,
            1,
        );
        for _ in 0..10 {
            r.submit(Lane::In, &[0; 100], t0);
        }
        assert_eq!(r.backlog_in(), 80);
    }

    #[test]
    fn validation_et_profils() {
        let bad = |d: DirShape| d.validate().is_err();
        assert!(bad(DirShape {
            loss_pct: 101.0,
            ..Default::default()
        }));
        assert!(bad(DirShape {
            loss_pct: -1.0,
            ..Default::default()
        }));
        assert!(bad(DirShape {
            loss_pct: f32::NAN,
            ..Default::default()
        }));
        assert!(bad(DirShape {
            rate_kbit: 3,
            ..Default::default()
        }));
        assert!(bad(DirShape {
            latency_ms: 70_000,
            ..Default::default()
        }));
        assert!(bad(DirShape {
            reorder_pct: 10.0,
            ..Default::default()
        }));
        assert!(DirShape {
            latency_ms: 10,
            reorder_pct: 10.0,
            ..Default::default()
        }
        .validate()
        .is_ok());
        for (id, _, _) in PROFILES {
            if *id == "custom" {
                assert!(profile(id).is_none());
                continue;
            }
            let p = profile(id).unwrap();
            p.validate().unwrap();
            assert_eq!(p.is_none(), *id == "none");
            assert_eq!(p.profile_id(), *id);
        }
        assert_eq!(parse_profile("3G"), Some("3g"));
        assert_eq!(parse_profile("Wi-Fi médiocre"), Some("wifi_poor"));
        assert_eq!(parse_profile("satellite"), Some("satellite"));
        assert_eq!(parse_profile("Ligne perdue à 10 %"), Some("lossy10"));
        assert_eq!(parse_profile("Aucun"), Some("none"));
        assert_eq!(parse_profile("x"), None);
        assert_eq!(profile_label("4g"), "4G");
        // JSON stable.
        let j = serde_json::to_string(&profile("4g").unwrap()).unwrap();
        assert!(j.contains("\"in\":") && j.contains("\"profile\":\"4g\""));
        let back: ShapeConfig = serde_json::from_str(&j).unwrap();
        assert_eq!(back, profile("4g").unwrap());
        assert_eq!(
            serde_json::from_str::<ShapeConfig>("{}").unwrap(),
            ShapeConfig::default()
        );
    }
}
