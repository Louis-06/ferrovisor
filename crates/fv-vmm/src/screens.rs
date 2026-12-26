//! Écrans supplémentaires d'une VM : une carte virtio-gpu 2D chacun, et la place de chacun sur le bureau de l'invité.
//!
//! Le pilote 3D de Windows ne connaît qu'un écran : une carte de plus par écran contourne cette limite, et sert aussi à Linux.

use std::sync::Mutex;

use crate::dev::virtio_input::ABS_MAX;

/// Écrans supplémentaires au plus.
pub const MAX_EXTRA: u32 = 2;
/// Identifiant de sous-système PCI des cartes supplémentaires : la première a celui-ci, la suivante un de plus.
pub const SUBSYSTEM: u16 = 0x1102;

/// Place d'un écran sur le bureau de l'invité, dans l'unité de celui-ci.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Disposition annoncée par l'agent de l'invité : écran principal d'abord.
static LAYOUT: Mutex<Vec<Rect>> = Mutex::new(Vec::new());

pub fn set_layout(rects: Vec<Rect>) -> Result<(), &'static str> {
    const LIMIT: u32 = 1 << 16;
    let fine = |r: &Rect| {
        (1..=LIMIT).contains(&r.width)
            && (1..=LIMIT).contains(&r.height)
            && r.x.unsigned_abs() <= LIMIT
            && r.y.unsigned_abs() <= LIMIT
    };
    if rects.len() > MAX_EXTRA as usize + 1 || !rects.iter().all(fine) {
        return Err("disposition d'écrans refusée");
    }
    *LAYOUT.lock().unwrap() = rects;
    Ok(())
}

pub fn layout() -> Vec<Rect> {
    LAYOUT.lock().unwrap().clone()
}

/// Position absolue (0 à [`ABS_MAX`]) sur le bureau entier du point `at` de l'écran `screen`, vu par le client à la taille
/// `view`. Sans disposition connue, les écrans (`sizes`) sont supposés côte à côte, comme le font les bureaux Linux.
pub fn place(
    layout: &[Rect],
    sizes: &[(u32, u32)],
    screen: usize,
    at: (u32, u32),
    view: (u32, u32),
) -> (i32, i32) {
    let guess: Vec<Rect>;
    let rects = if layout.len() == sizes.len() {
        layout
    } else {
        let mut x = 0;
        guess = sizes
            .iter()
            .map(|&(width, height)| {
                let r = Rect {
                    x,
                    y: 0,
                    width,
                    height,
                };
                x += width as i32;
                r
            })
            .collect();
        &guess
    };
    let Some(r) = rects.get(screen) else {
        return (0, 0);
    };
    let axis = |start: i32, len: u32, at: u32, view: u32, lo: i64, hi: i64| {
        let ratio = f64::from(at) / f64::from(view.max(2) - 1);
        // Le dernier pixel de l'écran, pas le premier du suivant.
        let v = f64::from(start) + ratio.min(1.0) * f64::from(len.max(1) - 1);
        let span = (hi - lo - 1).max(1) as f64;
        ((v - lo as f64) / span * f64::from(ABS_MAX))
            .round()
            .clamp(0.0, f64::from(ABS_MAX)) as i32
    };
    let bounds = |f: fn(&Rect) -> (i64, i64)| {
        let lo = rects.iter().map(|r| f(r).0).min().unwrap_or(0);
        let hi = rects.iter().map(|r| f(r).1).max().unwrap_or(1);
        (lo, hi)
    };
    let (x0, x1) = bounds(|r| (i64::from(r.x), i64::from(r.x) + i64::from(r.width)));
    let (y0, y1) = bounds(|r| (i64::from(r.y), i64::from(r.y) + i64::from(r.height)));
    (
        axis(r.x, r.width, at.0, view.0, x0, x1),
        axis(r.y, r.height, at.1, view.1, y0, y1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: i32 = ABS_MAX as i32;

    #[test]
    fn pointeur_sur_le_bureau_entier() {
        let sizes = [(1000, 500), (1000, 500)];
        // Disposition inconnue : côte à côte.
        assert_eq!(place(&[], &sizes, 0, (0, 0), (1000, 500)), (0, 0));
        assert_eq!(place(&[], &sizes, 1, (999, 499), (1000, 500)), (MAX, MAX));
        let (x, _) = place(&[], &sizes, 0, (999, 0), (1000, 500));
        let (y, _) = place(&[], &sizes, 1, (0, 0), (1000, 500));
        assert!(x < y && y - x < 40, "{x} {y}");
        // Le second à gauche et plus bas, vu réduit de moitié par le client.
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let l = [rect(0, 0, 1000, 500), rect(-1000, 500, 1000, 500)];
        assert_eq!(place(&l, &sizes, 1, (0, 249), (500, 250)), (0, MAX));
        assert_eq!(place(&l, &sizes, 0, (999, 0), (1000, 500)), (MAX, 0));
        // Point hors de la vue, vue vide ou écran inconnu : borné, sans panique.
        assert_eq!(place(&l, &sizes, 0, (5000, 0), (1, 0)), (MAX, 0));
        assert_eq!(place(&l, &sizes, 7, (0, 0), (10, 10)), (0, 0));
    }

    #[test]
    fn disposition_absurde_refusee() {
        let r = |x, width| Rect {
            x,
            y: 0,
            width,
            height: 10,
        };
        assert!(set_layout(vec![r(0, 0)]).is_err());
        assert!(set_layout(vec![r(i32::MIN, 10)]).is_err());
        assert!(set_layout(vec![r(0, u32::MAX)]).is_err());
        assert!(set_layout(vec![r(0, 10); 4]).is_err());
        assert!(layout().is_empty());
    }
}
