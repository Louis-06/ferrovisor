//! Statistiques de cadence communes au banc de mesure (`bench_3d`) et au compteur d'images (`fv_frames`).

/// Résumé d'une suite de durées d'images, en millisecondes.
#[derive(Debug, Clone, PartialEq)]
pub struct Cadence {
    pub images: usize,
    pub moyenne_ips: f64,
    /// Images par seconde des 1 % d'images les plus lentes.
    pub bas_1: f64,
    pub mediane: f64,
    pub p95: f64,
    pub p99: f64,
    pub pire: f64,
    /// Images au moins 2,5 fois plus longues que la médiane et de plus de 8 ms : saccades visibles.
    pub saccades: usize,
}

/// Valeur au rang `q` (0 à 1) d'une suite déjà triée et non vide.
fn rang(triees: &[f64], q: f64) -> f64 {
    let i = (q * (triees.len() - 1) as f64).round() as usize;
    triees[i.min(triees.len() - 1)]
}

/// `None` sans aucune durée exploitable.
pub fn cadence(durees_ms: &[f64]) -> Option<Cadence> {
    let mut t: Vec<f64> = durees_ms
        .iter()
        .copied()
        .filter(|d| d.is_finite() && *d >= 0.0)
        .collect();
    if t.is_empty() {
        return None;
    }
    t.sort_by(f64::total_cmp);
    let total: f64 = t.iter().sum();
    let mediane = rang(&t, 0.5);
    let lentes = &t[t.len() - t.len().div_ceil(100)..];
    let ips = |n: usize, ms: f64| {
        if ms > 0.0 {
            n as f64 * 1000.0 / ms
        } else {
            0.0
        }
    };
    Some(Cadence {
        images: t.len(),
        moyenne_ips: ips(t.len(), total),
        bas_1: ips(lentes.len(), lentes.iter().sum()),
        mediane,
        p95: rang(&t, 0.95),
        p99: rang(&t, 0.99),
        pire: t[t.len() - 1],
        saccades: t
            .iter()
            .filter(|d| **d > 8.0 && **d > 2.5 * mediane)
            .count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suite_reguliere_sans_saccade() {
        let c = cadence(&[10.0; 200]).unwrap();
        assert_eq!((c.images, c.saccades), (200, 0));
        assert!((c.moyenne_ips - 100.0).abs() < 1e-6 && (c.bas_1 - 100.0).abs() < 1e-6);
    }

    #[test]
    fn une_image_longue_est_une_saccade() {
        let mut d = vec![10.0; 199];
        d.push(90.0);
        let c = cadence(&d).unwrap();
        assert_eq!((c.saccades, c.pire), (1, 90.0));
        // Deux images dans les 1 % : 90 et 10 ms.
        assert!((c.bas_1 - 20.0).abs() < 1e-6);
    }

    #[test]
    fn images_tres_rapides_et_valeurs_absurdes() {
        // 3 ms au milieu d'images de 1 ms : invisible, donc pas une saccade.
        assert_eq!(cadence(&[1.0, 1.0, 3.0]).unwrap().saccades, 0);
        assert_eq!(cadence(&[f64::NAN, -1.0]), None);
        assert_eq!(cadence(&[]), None);
    }
}
