//! Disposition du graphe de topologie (étape 15g, descendue de Swift à l'étape 19h, lot 2) :
//! colonnes Internet/Mac → réseaux → VM → tunnels, lignes ordonnées pour limiter les croisements ;
//! positions déplacées par l'utilisateur superposées (centres des nœuds). Fonctions pures.

use std::cmp::Ordering;
use std::collections::HashMap;

use fv_net::def::NetKind;

use super::topology::{Graph, Kind, Node, State};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn max_x(&self) -> f64 {
        self.x + self.width
    }
    pub fn max_y(&self) -> f64 {
        self.y + self.height
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x <= self.max_x() && p.y >= self.y && p.y <= self.max_y()
    }
}

pub type Positions = HashMap<String, Point>;

pub const NODE_WIDTH: f64 = 196.0;
pub const NODE_HEIGHT: f64 = 64.0;
pub const COLUMN_GAP: f64 = 130.0;
pub const ROW_GAP: f64 = 26.0;
pub const MARGIN: f64 = 60.0;
pub const ZOOM_MIN: f64 = 0.4;
pub const ZOOM_MAX: f64 = 2.0;

const COLUMN_PITCH: f64 = NODE_WIDTH + COLUMN_GAP;
pub const ROW_PITCH: f64 = NODE_HEIGHT + ROW_GAP;

/// Taille d'un nœud.
pub fn node_size() -> Size {
    Size {
        width: NODE_WIDTH,
        height: NODE_HEIGHT,
    }
}

fn kind_rank(k: NetKind) -> u8 {
    match k {
        NetKind::Shared => 0,
        NetKind::Bridge => 1,
        NetKind::HostOnly => 2,
        NetKind::Internal => 3,
        NetKind::Isolated => 4,
    }
}

fn center_x(col: u32) -> f64 {
    MARGIN + NODE_WIDTH / 2.0 + f64::from(col) * COLUMN_PITCH
}

/// Colonne 0 : Internet, puis les interfaces (route par défaut d'abord) et les proxys, puis le Mac.
fn ordered_column0(g: &Graph) -> Vec<&Node> {
    let of = |k: Kind| g.nodes.iter().filter(move |n| n.kind == k);
    let rank = |n: &Node| -> u8 {
        let default_route = fv_i18n::tr("route par défaut");
        if n.badges.contains(&default_route) {
            0
        } else if n.state == State::On {
            1
        } else {
            2
        }
    };
    let mut ifaces: Vec<&Node> = of(Kind::Iface).collect();
    ifaces.sort_by(|a, b| (rank(a), &a.title).cmp(&(rank(b), &b.title)));
    let mut proxies: Vec<&Node> = of(Kind::Proxy).collect();
    proxies.sort_by(|a, b| a.title.cmp(&b.title));
    of(Kind::Internet)
        .chain(ifaces)
        .chain(proxies)
        .chain(of(Kind::Mac))
        .collect()
}

fn neighbours(id: &str, g: &Graph, placed: &Positions) -> Vec<Point> {
    g.edges
        .iter()
        .filter_map(|e| {
            if e.from == id {
                placed.get(&e.to).copied()
            } else if e.to == id {
                placed.get(&e.from).copied()
            } else {
                None
            }
        })
        .collect()
}

/// Positions automatiques (centre de chaque nœud). Déterministe : même graphe, même disposition.
pub fn automatic(g: &Graph) -> Positions {
    let mut pos = Positions::new();
    // Colonne 0 : Internet, puis les interfaces et proxys (voisins d'Internet), puis le Mac.
    for (i, n) in ordered_column0(g).iter().enumerate() {
        pos.insert(
            n.id.clone(),
            Point {
                x: center_x(0),
                y: MARGIN + NODE_HEIGHT / 2.0 + i as f64 * ROW_PITCH,
            },
        );
    }
    // Colonnes suivantes : placées au plus près de la moyenne de leurs voisins déjà placés.
    for col in 1..=3 {
        struct Row<'a> {
            id: &'a str,
            want: Option<f64>,
            name: String,
            rank: u8,
        }
        let mut rows: Vec<Row> = g
            .nodes
            .iter()
            .filter(|n| n.column == col)
            .map(|n| {
                let ys: Vec<f64> = neighbours(&n.id, g, &pos).iter().map(|p| p.y).collect();
                Row {
                    id: &n.id,
                    want: if ys.is_empty() {
                        None
                    } else {
                        Some(ys.iter().sum::<f64>() / ys.len() as f64)
                    },
                    name: n.title.to_lowercase(),
                    rank: n.network_kind.map_or(0, kind_rank),
                }
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        rows.sort_by(|a, b| {
            let by_name = || (a.rank, &a.name).cmp(&(b.rank, &b.name));
            match (a.want, b.want) {
                (Some(x), Some(y)) => x
                    .partial_cmp(&y)
                    .unwrap_or(Ordering::Equal)
                    .then_with(by_name),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => by_name(),
            }
        });
        let mut min_y = MARGIN + NODE_HEIGHT / 2.0;
        for r in rows {
            let y = r.want.unwrap_or(min_y).max(min_y);
            pos.insert(
                r.id.to_string(),
                Point {
                    x: center_x(col),
                    y,
                },
            );
            min_y = y + ROW_PITCH;
        }
    }
    pos
}

/// Positions finales : l'automatique, sauf pour les nœuds que l'utilisateur a déplacés (et qui
/// existent encore).
pub fn merged(auto: &Positions, moved: &Positions) -> Positions {
    let mut out = auto.clone();
    for (id, p) in moved {
        if auto.contains_key(id) {
            out.insert(id.clone(), *p);
        }
    }
    out
}

pub fn frame_of(c: Point) -> Rect {
    Rect {
        x: c.x - NODE_WIDTH / 2.0,
        y: c.y - NODE_HEIGHT / 2.0,
        width: NODE_WIDTH,
        height: NODE_HEIGHT,
    }
}

/// Étendue du canevas : tous les nœuds plus la marge.
pub fn canvas_size(pos: &Positions) -> Size {
    if pos.is_empty() {
        return Size {
            width: 480.0,
            height: 320.0,
        };
    }
    let max = |f: fn(&Point) -> f64| pos.values().map(f).fold(f64::NEG_INFINITY, f64::max);
    let w = max(|p| p.x) + NODE_WIDTH / 2.0 + MARGIN;
    let h = max(|p| p.y) + NODE_HEIGHT / 2.0 + MARGIN;
    Size {
        width: w.max(480.0),
        height: h.max(320.0),
    }
}

/// Nœud sous le point (le dernier de la liste gagne : dessiné au-dessus), en excluant
/// éventuellement un nœud.
pub fn node_at<'a>(
    p: Point,
    g: &'a Graph,
    positions: &Positions,
    excluding: Option<&str>,
) -> Option<&'a Node> {
    g.nodes.iter().rev().find(|n| {
        Some(n.id.as_str()) != excluding
            && positions
                .get(&n.id)
                .is_some_and(|c| frame_of(*c).contains(p))
    })
}

/// Point d'attache d'un lien : bord gauche ou droit du nœud selon la position de l'autre bout,
/// avec un léger décalage vertical quand plusieurs liens partent du même côté (`slot` sur `count`).
pub fn anchor(
    id: &str,
    toward: Point,
    positions: &Positions,
    slot: usize,
    count: usize,
) -> Option<Point> {
    let c = positions.get(id)?;
    let right = toward.x >= c.x;
    let spread = 10.0;
    let dy = (slot as f64 - (count as f64 - 1.0) / 2.0) * spread;
    Some(Point {
        x: c.x + if right { 1.0 } else { -1.0 } * NODE_WIDTH / 2.0,
        y: c.y + dy,
    })
}

/// Rang d'un lien parmi ceux d'un même côté d'un nœud : (rang, total) à chaque bout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slots {
    pub from: (usize, usize),
    pub to: (usize, usize),
}

/// Rang de chaque lien parmi ceux d'un même côté d'un nœud (pour `anchor`), par identifiant de lien.
pub fn slots(g: &Graph, positions: &Positions) -> HashMap<String, Slots> {
    let side = |id: &str, other: &str| -> u8 {
        match (positions.get(id), positions.get(other)) {
            (Some(a), Some(b)) => u8::from(b.x >= a.x),
            _ => 1,
        }
    };
    // « nœud|côté » → ids de liens, dans l'ordre du graphe.
    let mut groups: HashMap<String, Vec<&str>> = HashMap::new();
    for e in &g.edges {
        groups
            .entry(format!("{}|{}", e.from, side(&e.from, &e.to)))
            .or_default()
            .push(&e.id);
        groups
            .entry(format!("{}|{}", e.to, side(&e.to, &e.from)))
            .or_default()
            .push(&e.id);
    }
    let rank = |key: &str, id: &str| -> (usize, usize) {
        let list = groups.get(key).map(Vec::as_slice).unwrap_or(&[]);
        (
            list.iter().position(|x| *x == id).unwrap_or(0),
            list.len().max(1),
        )
    };
    g.edges
        .iter()
        .map(|e| {
            let kf = format!("{}|{}", e.from, side(&e.from, &e.to));
            let kt = format!("{}|{}", e.to, side(&e.to, &e.from));
            (
                e.id.clone(),
                Slots {
                    from: rank(&kf, &e.id),
                    to: rank(&kt, &e.id),
                },
            )
        })
        .collect()
}

/// Les deux bouts d'un lien dessiné et son milieu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeEnds {
    pub from: Point,
    pub to: Point,
    pub mid: Point,
}

/// Bouts et milieu de chaque lien dont les deux nœuds ont une position (calculés d'un coup, pour
/// que la vue ne fasse qu'un appel par rendu).
pub fn edge_ends(g: &Graph, positions: &Positions) -> HashMap<String, EdgeEnds> {
    let slots = slots(g, positions);
    g.edges
        .iter()
        .filter_map(|e| {
            let pa = positions.get(&e.from)?;
            let pb = positions.get(&e.to)?;
            let s = slots.get(&e.id)?;
            let a = anchor(&e.from, *pb, positions, s.from.0, s.from.1)?;
            let b = anchor(&e.to, *pa, positions, s.to.0, s.to.1)?;
            Some((
                e.id.clone(),
                EdgeEnds {
                    from: a,
                    to: b,
                    mid: Point {
                        x: (a.x + b.x) / 2.0,
                        y: (a.y + b.y) / 2.0,
                    },
                },
            ))
        })
        .collect()
}

/// Centre d'un nœud en cours de déplacement : jamais au-delà du bord haut ou gauche du canevas.
pub fn clamp_node_center(p: Point) -> Point {
    Point {
        x: p.x.max(NODE_WIDTH / 2.0),
        y: p.y.max(NODE_HEIGHT / 2.0),
    }
}

/// Poignée « + » d'une VM (ajouter une carte) : sous son coin bas gauche.
pub fn add_handle_point(center: Point) -> Point {
    Point {
        x: center.x - NODE_WIDTH / 2.0 + 14.0,
        y: center.y + NODE_HEIGHT / 2.0 + 2.0,
    }
}

// ------------------------------------------------------------------ Zoom

pub fn clamp_zoom(z: f64) -> f64 {
    z.clamp(ZOOM_MIN, ZOOM_MAX)
}

/// Zoom qui fait tenir tout le graphe dans une fenêtre de `viewport` (jamais au-dessus de 1).
pub fn fit_zoom(canvas: Size, viewport: Size) -> f64 {
    if !(canvas.width > 0.0 && canvas.height > 0.0) {
        return 1.0;
    }
    clamp_zoom(
        1.0f64
            .min(viewport.width / canvas.width)
            .min(viewport.height / canvas.height),
    )
}

#[cfg(test)]
mod tests {
    use super::super::topology::fixtures::*;
    use super::super::topology::{build, Graph};
    use super::*;
    use std::collections::BTreeSet;

    fn graph() -> Graph {
        build(&layout_input())
    }

    fn xs(g: &Graph, p: &Positions, k: Kind) -> BTreeSet<u64> {
        g.nodes
            .iter()
            .filter(|n| n.kind == k)
            .map(|n| p[&n.id].x.to_bits())
            .collect()
    }

    #[test]
    fn colonnes_de_gauche_a_droite() {
        let g = graph();
        let p = automatic(&g);
        assert_eq!(p.len(), g.nodes.len());
        assert!(
            xs(&g, &p, Kind::Network).len() == 1
                && xs(&g, &p, Kind::Vm).len() == 1
                && xs(&g, &p, Kind::Tunnel).len() == 1
        );
        let x = |k| p[&g.nodes.iter().find(|n| n.kind == k).unwrap().id].x;
        let (x0, x1, x2, x3) = (
            x(Kind::Internet),
            x(Kind::Network),
            x(Kind::Vm),
            x(Kind::Tunnel),
        );
        assert!(x0 < x1 && x1 < x2 && x2 < x3);
        assert!(xs(&g, &p, Kind::Mac) == xs(&g, &p, Kind::Internet));
        assert!(xs(&g, &p, Kind::Iface) == xs(&g, &p, Kind::Internet));
    }

    #[test]
    fn aucun_chevauchement() {
        let g = graph();
        let p = automatic(&g);
        let frames: Vec<Rect> = g.nodes.iter().map(|n| frame_of(p[&n.id])).collect();
        for i in 0..frames.len() {
            for j in (i + 1)..frames.len() {
                let (a, b) = (frames[i], frames[j]);
                let overlap =
                    a.x < b.max_x() && b.x < a.max_x() && a.y < b.max_y() && b.y < a.max_y();
                assert!(!overlap, "{} chevauche {}", g.nodes[i].id, g.nodes[j].id);
            }
        }
        assert!(frames.iter().all(|f| f.x >= 0.0 && f.y >= 0.0));
    }

    #[test]
    fn deterministe_et_lisible() {
        let g = graph();
        assert_eq!(automatic(&g), automatic(&g));
        let p = automatic(&g);
        // Une VM est alignée sur son réseau quand c'est possible : « a » (seulement sur partage)
        // au niveau de partage.
        assert!((p["vm:a"].y - p["net:partage"].y).abs() < ROW_PITCH);
        // Le tunnel est au niveau de sa VM.
        assert_eq!(p["tun:t1"].y, p["vm:a"].y);
        // Internet est en haut de la première colonne ; le Mac en bas.
        assert!(p["internet"].y < p["if:en0"].y && p["if:en0"].y < p["mac"].y);
    }

    #[test]
    fn positions_memorisees_superposees() {
        let g = graph();
        let auto = automatic(&g);
        let moved: Positions = [
            ("vm:a".to_string(), Point { x: 900.0, y: 40.0 }),
            ("vm:disparue".to_string(), Point { x: 1.0, y: 1.0 }),
        ]
        .into();
        let m = merged(&auto, &moved);
        assert_eq!(m["vm:a"], Point { x: 900.0, y: 40.0 });
        assert_eq!(m["vm:b"], auto["vm:b"]);
        assert!(!m.contains_key("vm:disparue"));
    }

    #[test]
    fn clic_sur_un_noeud() {
        let g = graph();
        let p = automatic(&g);
        let c = p["net:lab"];
        let id = |q: Point, ex: Option<&str>| node_at(q, &g, &p, ex).map(|n| n.id.as_str());
        assert_eq!(id(c, None), Some("net:lab"));
        assert_eq!(id(c, Some("net:lab")), None);
        assert_eq!(
            id(
                Point {
                    x: -500.0,
                    y: -500.0
                },
                None
            ),
            None
        );
        let edge = Point {
            x: c.x + NODE_WIDTH / 2.0 - 1.0,
            y: c.y + NODE_HEIGHT / 2.0 - 1.0,
        };
        assert_eq!(id(edge, None), Some("net:lab"));
        let out = Point {
            x: c.x + NODE_WIDTH / 2.0 + 5.0,
            y: c.y,
        };
        assert_eq!(id(out, None), None);
    }

    #[test]
    fn attaches_et_etendue() {
        let g = graph();
        let p = automatic(&g);
        let s = slots(&g, &p);
        assert_eq!(s.len(), g.edges.len());
        // Les deux liens de « b » partent du même côté : décalés l'un de l'autre.
        let (s0, s1) = (s["nic:b#0"].from, s["nic:b#1"].from);
        assert!(s0.1 == 2 && s1.1 == 2 && s0.0 != s1.0);
        let a0 = anchor("vm:b", p["net:lab"], &p, s0.0, s0.1).unwrap();
        let a1 = anchor("vm:b", p["net:partage"], &p, s1.0, s1.1).unwrap();
        assert_ne!(a0, a1);
        assert!(
            a0.x < p["vm:b"].x,
            "le lien vers un réseau (à gauche) part du bord gauche"
        );
        let size = canvas_size(&p);
        let max = |f: fn(&Point) -> f64| p.values().map(f).fold(f64::MIN, f64::max);
        assert!(size.width > max(|q| q.x) && size.height > max(|q| q.y));
        assert!(canvas_size(&Positions::new()).width >= 480.0);
    }

    #[test]
    fn bouts_des_liens() {
        let g = graph();
        let p = automatic(&g);
        let ends = edge_ends(&g, &p);
        assert_eq!(ends.len(), g.edges.len());
        let e = ends["nic:a#0"];
        assert_eq!(e.mid.x, (e.from.x + e.to.x) / 2.0);
        // Un lien dont un nœud n'a pas de position n'a pas de bouts.
        let mut q = p.clone();
        q.remove("vm:a");
        assert!(!edge_ends(&g, &q).contains_key("nic:a#0"));
    }

    #[test]
    fn zoom() {
        assert!(clamp_zoom(0.1) == 0.4 && clamp_zoom(9.0) == 2.0 && clamp_zoom(1.2) == 1.2);
        let sz = |w, h| Size {
            width: w,
            height: h,
        };
        assert_eq!(fit_zoom(sz(2000.0, 1000.0), sz(1000.0, 1000.0)), 0.5);
        assert_eq!(fit_zoom(sz(500.0, 400.0), sz(1000.0, 1000.0)), 1.0);
        assert_eq!(fit_zoom(sz(9000.0, 9000.0), sz(100.0, 100.0)), 0.4);
        assert_eq!(fit_zoom(sz(0.0, 10.0), sz(100.0, 100.0)), 1.0);
    }

    #[test]
    fn deplacement_et_poignee() {
        let c = clamp_node_center(Point { x: -5.0, y: 10.0 });
        assert_eq!(c, Point { x: 98.0, y: 32.0 });
        let h = add_handle_point(Point { x: 200.0, y: 100.0 });
        assert_eq!(h, Point { x: 116.0, y: 134.0 });
    }

    #[test]
    fn graphe_presque_vide() {
        let g = build(&Default::default());
        assert_eq!(automatic(&g).len(), 2);
    }
}
