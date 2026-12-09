//! État des voyants du clavier de l'invité (pseudo-encodage QEMU « LED State », -261).
//!
//! QEMU envoie, à la demande du client et à chaque changement, un rectangle de ce type suivi
//! d'un octet : bit 0 Scroll Lock, bit 1 Num Lock, bit 2 Caps Lock. Le client s'en sert pour
//! savoir si Verr. num. / Verr. maj. sont actifs dans l'invité avant d'envoyer des frappes
//! traduites.
//!
//! Quand le client bascule lui-même un verrou, l'état local est mis à jour tout de suite
//! (optimiste) ; un rapport serveur encore en transit qui porte l'**ancienne** valeur est ignoré
//! pendant une courte fenêtre, pour ne pas provoquer une seconde bascule à tort.

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const LED_SCROLL: u8 = 1;
pub const LED_NUM: u8 = 2;
pub const LED_CAPS: u8 = 4;

/// Durée pendant laquelle un rapport égal à l'ancienne valeur est considéré comme périmé.
const STALE_WINDOW: Duration = Duration::from_millis(400);

#[derive(Debug)]
struct Guard {
    bit: u8,
    /// Valeur du voyant avant notre bascule.
    stale: bool,
    until: Instant,
}

#[derive(Debug, Default)]
struct Inner {
    /// `None` : aucun rapport reçu (serveur sans LED State).
    bits: Option<u8>,
    guards: Vec<Guard>,
}

/// État des voyants de l'invité, partagé entre le thread de lecture et l'appelant.
#[derive(Debug, Default)]
pub struct LedTracker(Mutex<Inner>);

impl LedTracker {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Rapport du serveur.
    pub fn report(&self, bits: u8) {
        self.report_at(bits, Instant::now());
    }

    pub fn report_at(&self, bits: u8, now: Instant) {
        let mut g = self.lock();
        g.guards.retain(|x| x.until > now);
        let cur = g.bits.unwrap_or(0);
        let mut b = bits & 7;
        for gd in &g.guards {
            if ((b & gd.bit) != 0) == gd.stale {
                b = (b & !gd.bit) | (cur & gd.bit);
            }
        }
        g.bits = Some(b);
    }

    /// État brut des voyants, `None` si le serveur n'en a jamais envoyé.
    pub fn bits(&self) -> Option<u8> {
        self.lock().bits
    }

    /// Verrou actif ? Un état inconnu compte comme éteint.
    pub fn is_on(&self, bit: u8) -> bool {
        self.lock().bits.unwrap_or(0) & bit != 0
    }

    /// Note que le client vient d'appuyer sur la touche de verrouillage `bit`.
    pub fn toggled(&self, bit: u8) {
        self.toggled_at(bit, Instant::now());
    }

    pub fn toggled_at(&self, bit: u8, now: Instant) {
        let mut g = self.lock();
        g.guards.retain(|x| x.until > now && x.bit != bit);
        let cur = g.bits.unwrap_or(0);
        g.guards.push(Guard {
            bit,
            stale: cur & bit != 0,
            until: now + STALE_WINDOW,
        });
        g.bits = Some(cur ^ bit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inconnu_compte_comme_eteint() {
        let t = LedTracker::default();
        assert_eq!(t.bits(), None);
        assert!(!t.is_on(LED_NUM));
        assert!(!t.is_on(LED_CAPS));
    }

    #[test]
    fn rapport_serveur() {
        let t = LedTracker::default();
        t.report(LED_NUM | LED_CAPS);
        assert!(t.is_on(LED_NUM) && t.is_on(LED_CAPS) && !t.is_on(LED_SCROLL));
        t.report(0);
        assert_eq!(t.bits(), Some(0));
    }

    #[test]
    fn rapport_perime_ignore_apres_bascule() {
        let t = LedTracker::default();
        let t0 = Instant::now();
        t.report_at(LED_CAPS, t0);
        t.toggled_at(LED_CAPS, t0);
        assert!(!t.is_on(LED_CAPS));
        // Rapport en transit avec l'ancienne valeur : ignoré.
        t.report_at(LED_CAPS, t0 + Duration::from_millis(10));
        assert!(!t.is_on(LED_CAPS));
        // Confirmation : acceptée.
        t.report_at(0, t0 + Duration::from_millis(20));
        assert!(!t.is_on(LED_CAPS));
        // Après la fenêtre, le serveur fait foi.
        t.report_at(LED_CAPS, t0 + Duration::from_secs(2));
        assert!(t.is_on(LED_CAPS));
    }

    #[test]
    fn autres_voyants_non_affectes_par_la_garde() {
        let t = LedTracker::default();
        let t0 = Instant::now();
        t.report_at(0, t0);
        t.toggled_at(LED_NUM, t0);
        assert!(t.is_on(LED_NUM));
        // Caps Lock allumé côté invité entre-temps : pris en compte.
        t.report_at(LED_NUM | LED_CAPS, t0 + Duration::from_millis(5));
        assert!(t.is_on(LED_NUM) && t.is_on(LED_CAPS));
    }
}
