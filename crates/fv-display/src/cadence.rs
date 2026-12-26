//! Moment où lire l'image de la carte 3D (étape 31e).
//!
//! L'horloge de Windows et celle de l'écran du Mac ne sont pas accordées. Quand les images arrivent juste au moment où
//! l'app les lit, la moindre variation fait sauter une image puis en répète une autre : jusqu'à 27 % de sautées, alors
//! que l'invité tient ses 120 images par seconde. L'app lit alors un demi-rafraîchissement plus tard, toujours avant
//! l'affichage suivant.

/// Arrivées retenues : un quart de seconde à 120 images par seconde.
const RETENUES: usize = 32;
/// Arrivées nécessaires avant de décider.
const MINIMUM: usize = 16;

#[derive(Default)]
pub struct Cadence {
    /// Âge des dernières arrivées au rafraîchissement suivant, ramené à une période.
    phases: Vec<u64>,
    derniere: u64,
    decale: bool,
}

impl Cadence {
    /// Attente avant de lire l'image, à un rafraîchissement : `maintenant` et `arrivee` (0 : inconnue) en nanosecondes
    /// sur la même horloge, `periode` entre deux rafraîchissements.
    pub fn attente(&mut self, maintenant: u64, arrivee: u64, periode: u64) -> u64 {
        // Horloge de l'invité hors de cause, ou écran trop lent pour que l'attente passe inaperçue.
        if arrivee == 0 || !(4_000_000..=17_000_000).contains(&periode) {
            *self = Self::default();
            return 0;
        }
        if arrivee != self.derniere {
            self.derniere = arrivee;
            let phase = maintenant.saturating_sub(arrivee) % periode;
            if self.phases.len() == RETENUES {
                self.phases.remove(0);
            }
            self.phases.push(phase);
        }
        // Arrivées à moins d'un huitième de période de l'instant de lecture `t` : celles qui risquent de basculer.
        let risque = |t: u64| {
            let ecart = |p: u64| (p + t) % periode;
            let proche = |p: &&u64| ecart(**p).min(periode - ecart(**p)) < periode / 8;
            self.phases.iter().filter(proche).count()
        };
        // Changer d'instant coûte une image : il faut un gain net.
        let (ici, ailleurs) = if self.decale {
            (risque(periode / 2), risque(0))
        } else {
            (risque(0), risque(periode / 2))
        };
        if self.phases.len() >= MINIMUM && ici > ailleurs + self.phases.len() / 8 {
            self.decale = !self.decale;
        }
        if self.decale {
            periode / 2
        } else {
            0
        }
    }
}

/// Horloge commune au moteur et à l'app, en nanosecondes.
pub fn horloge() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY : structure locale.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = 8_333_333;

    /// Images sautées sur 1200, pour des arrivées à `phase` après chaque rafraîchissement, à plus ou moins 1,8 ms.
    fn sautees(phase: u64, corrige: bool) -> usize {
        let (mut c, mut alea) = (Cadence::default(), 1u64);
        let arrivees: Vec<u64> = (1..=1200)
            .map(|i| {
                alea = alea.wrapping_mul(6364136223846793005).wrapping_add(1442695);
                i * P + phase + (alea >> 33) % 3_600_000 - 1_800_000
            })
            .collect();
        let vue = |t: u64| arrivees.partition_point(|a| *a <= t);
        let (mut avant, mut n) = (0, 0);
        for i in 2..1200 {
            let t = i * P;
            let d = match vue(t) {
                0 => 0,
                k => c.attente(t, arrivees[k - 1], P),
            };
            let k = vue(t + if corrige { d } else { 0 });
            n += (k - avant).saturating_sub(1);
            avant = k;
        }
        n
    }

    #[test]
    fn toutes_les_horloges_donnent_une_image_reguliere() {
        assert!(sautees(100_000, false) > 150);
        for k in 0..16 {
            let n = sautees(k * P / 16 + 1, true);
            assert!(n <= 12, "décalage {k}/16 : {n} sautées");
        }
    }

    #[test]
    fn sans_horloge_ni_ecran_rapide_pas_d_attente() {
        let mut c = Cadence::default();
        for i in 1..100 {
            assert_eq!(c.attente(i * P, 0, P), 0);
            assert_eq!(c.attente(i * 33_000_000, i * 33_000_000, 33_000_000), 0);
        }
        // Image immobile : une seule arrivée ne suffit pas.
        assert!((1..100).all(|i| c.attente(i * P, 5, P) == 0));
    }
}
