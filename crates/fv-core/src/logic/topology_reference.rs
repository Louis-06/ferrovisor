//! Références figées de la topologie (étape 19h, lot 2) : pour plusieurs topologies, le graphe
//! complet (nœuds, liens, pastilles, textes), les positions automatiques, l'étendue du canevas et
//! les rangs des liens. Les fichiers de `topology_reference/` ont été produits en exécutant
//! l'ancien code Swift (`TopologyLogic.build`, `TopologyLayout.automatic`, `slots`,
//! `canvasSize`) avant de le retirer ; ces tests vérifient que le code Rust donne exactement les
//! mêmes valeurs.

use fv_backend::VmState;
use fv_net::def::NetKind;

use super::topology::fixtures::*;
use super::topology::{build, EdgeKind, Egress, Input, Kind, Nic, Vm};
use super::topology_layout::{automatic, canvas_size, slots};

fn low(x: impl std::fmt::Debug) -> String {
    format!("{x:?}").to_lowercase()
}

fn edge_kind(k: &EdgeKind) -> String {
    match k {
        EdgeKind::Nic { vm, index } => format!("nic:{vm}#{index}"),
        EdgeKind::Uplink => "uplink".into(),
        EdgeKind::Nat => "nat".into(),
        EdgeKind::Bridge => "bridge".into(),
        EdgeKind::HostLink => "hostlink".into(),
        EdgeKind::Forwards => "forwards".into(),
        EdgeKind::Egress => "egress".into(),
        EdgeKind::Tunnel { id } => format!("tunnel:{id}"),
    }
}

/// Même format que le test Swift temporaire qui a produit les références.
fn dump(input: &Input) -> String {
    let g = build(input);
    let pos = automatic(&g);
    let mut s = String::new();
    let mut nodes = g.nodes.clone();
    let mut edges = g.edges.clone();
    // Les proxys et leurs liens vers Internet sortaient dans un ordre quelconque côté Swift
    // (parcours d'un dictionnaire) : comparés triés.
    let pi: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes[i].kind == Kind::Proxy)
        .collect();
    let mut ps: Vec<_> = pi.iter().map(|&i| nodes[i].clone()).collect();
    ps.sort_by(|a, b| a.id.cmp(&b.id));
    for (k, &i) in pi.iter().enumerate() {
        nodes[i] = ps[k].clone();
    }
    let ei: Vec<usize> = (0..edges.len())
        .filter(|&i| edges[i].id.starts_with("uplink:proxy:"))
        .collect();
    let mut es: Vec<_> = ei.iter().map(|&i| edges[i].clone()).collect();
    es.sort_by(|a, b| a.id.cmp(&b.id));
    for (k, &i) in ei.iter().enumerate() {
        edges[i] = es[k].clone();
    }
    for n in &nodes {
        s += &format!(
            "node|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            n.id,
            low(n.kind),
            n.title,
            n.subtitle,
            n.icon,
            low(n.tone),
            low(n.state),
            n.badges.join(";"),
            n.accessibility,
            n.column,
            n.network_kind.map_or("-".to_string(), low)
        );
    }
    for e in &edges {
        let chips: Vec<String> = e
            .chips
            .iter()
            .map(|c| format!("{}/{}/{}/{}", low(c.role), c.icon, c.text, low(c.tone)))
            .collect();
        s += &format!(
            "edge|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            e.id,
            e.from,
            e.to,
            edge_kind(&e.kind),
            low(e.tone),
            e.dashed,
            e.cable_up,
            e.label,
            chips.join(";"),
            e.rate_bps,
            e.rate_level,
            e.accessibility
        );
    }
    s += &format!("anim|{}\n", g.needs_animation());
    let mut ids: Vec<&String> = pos.keys().collect();
    ids.sort();
    for id in ids {
        s += &format!("pos|{id}|{:?}|{:?}\n", pos[id].x, pos[id].y);
    }
    let c = canvas_size(&pos);
    s += &format!("canvas|{:?}|{:?}\n", c.width, c.height);
    let sl = slots(&g, &pos);
    for e in &g.edges {
        let x = sl[&e.id];
        s += &format!(
            "slot|{}|{}/{}|{}/{}\n",
            e.id, x.from.0, x.from.1, x.to.0, x.to.1
        );
    }
    s
}

fn check(name: &str, input: &Input, expected: &str) {
    let got = dump(input);
    if got != expected {
        for (i, (a, b)) in got.lines().zip(expected.lines()).enumerate() {
            assert_eq!(a, b, "{name} : ligne {}", i + 1);
        }
        assert_eq!(
            got.lines().count(),
            expected.lines().count(),
            "{name} : nombre de lignes"
        );
    }
}

/// Complexe : six VM dans tous les états, ponts, proxy, interface absente, tunnels de tous les
/// états, redirections, assistant absent.
fn complexe() -> Input {
    let shape = |n: Nic| Nic {
        shaping_profile: "3g".into(),
        shaping_label: "3G".into(),
        ..n
    };
    let mut ifs = interfaces();
    ifs.push(up("en5", "ethernet", "Ethernet (en5)"));
    Input {
        networks: vec![
            shared("partage"),
            net("lab", NetKind::Internal, None),
            net("iso", NetKind::Isolated, None),
            net("hote", NetKind::HostOnly, None),
            net("pontwifi", NetKind::Bridge, Some("en0")),
            net("usb", NetKind::Bridge, Some("en9")),
            net("usb2", NetKind::Bridge, Some("en7")),
            shared("Été"),
        ],
        vms: vec![
            vm("web", VmState::Running),
            vm("db", VmState::Running),
            vm("vieux", VmState::Stopped),
            vm("panne", VmState::Error("boom".into())),
            vm("arret", VmState::Stopping),
            vm("demarre", VmState::Starting),
        ],
        nics: map(vec![
            (
                "web",
                vec![
                    Nic {
                        egress: egress("socks5", "127.0.0.1", 1080),
                        ..nic(0, "partage")
                    },
                    shape(Nic {
                        ip: Some("10.0.3.5".into()),
                        firewall_template: None,
                        firewall_rules: 2,
                        ..nic(1, "lab")
                    }),
                    nic(2, "disparu"),
                ],
            ),
            (
                "db",
                vec![
                    Nic {
                        link_down: true,
                        firewall_template: Some("cut".into()),
                        egress: egress("interface", "utun4", 0),
                        ..nic(0, "partage")
                    },
                    Nic {
                        ip: None,
                        firewall_template: Some("local_blocked".into()),
                        ..nic(1, "iso")
                    },
                ],
            ),
            ("vieux", vec![]),
            (
                "panne",
                vec![Nic {
                    ip: None,
                    firewall_template: None,
                    firewall_rules: 1,
                    ..nic(0, "usb")
                }],
            ),
            (
                "arret",
                vec![Nic {
                    egress: egress("interface", "utun6", 0),
                    ..nic(0, "Été")
                }],
            ),
            (
                "demarre",
                vec![Nic {
                    ip: Some(String::new()),
                    ..nic(0, "hote")
                }],
            ),
        ]),
        stats: map(vec![
            (
                "web",
                vec![stat(0, 500, 400), stat(1, 80_000_000, 40_000_000)],
            ),
            ("db", vec![stat(0, 9_000_000, 0)]),
        ]),
        interfaces: ifs,
        tunnels: map(vec![
            (
                "web",
                vec![
                    tunnel("web", 0, "t1", true, "connected"),
                    tunnel("web", 1, "t2", false, "error"),
                ],
            ),
            (
                "db",
                vec![
                    tunnel("db", 0, "t3", false, "stopped"),
                    tunnel("db", 0, "t4", true, "starting"),
                ],
            ),
        ]),
        forwards: vec!["lab".into(), "lab".into(), "partage".into()],
        helper_ready: false,
    }
}

/// Topologie synthétique de `n` VM (déterministe) : sert aussi aux mesures de temps.
pub(crate) fn generee(n: usize) -> Input {
    let kinds = [
        NetKind::Shared,
        NetKind::Internal,
        NetKind::Isolated,
        NetKind::HostOnly,
        NetKind::Bridge,
    ];
    let nnet = 1 + n / 4;
    let nets: Vec<_> = (0..nnet)
        .map(|i| {
            let k = if i == 0 {
                NetKind::Shared
            } else {
                kinds[i % 5]
            };
            let name = if i == 0 {
                "partage".to_string()
            } else {
                format!("res{i}")
            };
            net(&name, k, (k == NetKind::Bridge).then_some("en0"))
        })
        .collect();
    let mut input = Input {
        networks: nets.clone(),
        helper_ready: true,
        interfaces: vec![
            iface("en0", "wifi", "Wi-Fi (en0)", true, true),
            up("utun4", "tailscale", "Tailscale (utun4)"),
            up("utun6", "warp", "Cloudflare WARP (utun6)"),
        ],
        ..Input::default()
    };
    for i in 0..n {
        let name = format!("vm{i}");
        let running = i % 3 != 2;
        input.vms.push(Vm {
            name: name.clone(),
            state: if running {
                VmState::Running
            } else {
                VmState::Stopped
            },
        });
        let mut list = vec![Nic {
            ip: Some(format!("10.0.2.{}", 100 + i % 100)),
            ..nic(0, &nets[i % nnet].name)
        }];
        if i % 3 == 0 {
            list.push(Nic {
                ip: None,
                ..nic(1, &nets[(i / 3 + 1) % nnet].name)
            });
        }
        input.nics.insert(name.clone(), list);
        if running {
            input.stats.insert(
                name.clone(),
                vec![stat(0, i as u64 * 1_500, i as u64 * 700)],
            );
        }
        if i % 5 == 0 {
            input.tunnels.insert(
                name.clone(),
                vec![tunnel(&name, 0, &format!("t{i}"), i % 10 == 0, "connected")],
            );
        }
    }
    input.forwards = (0..(nnet / 3).max(1))
        .map(|k| nets[k * 2 % nnet].name.clone())
        .collect();
    input
}

#[test]
fn reference_echantillon() {
    check(
        "echantillon",
        &sample(true),
        include_str!("topology_reference/echantillon.txt"),
    );
}

#[test]
fn reference_echantillon_arrete() {
    check(
        "echantillon_arrete",
        &sample(false),
        include_str!("topology_reference/echantillon_arrete.txt"),
    );
}

#[test]
fn reference_disposition() {
    check(
        "disposition",
        &layout_input(),
        include_str!("topology_reference/disposition.txt"),
    );
}

#[test]
fn reference_complexe() {
    check(
        "complexe",
        &complexe(),
        include_str!("topology_reference/complexe.txt"),
    );
}

#[test]
fn reference_vide() {
    check(
        "vide",
        &Input::default(),
        include_str!("topology_reference/vide.txt"),
    );
}

#[test]
fn reference_generee_4_vm() {
    check(
        "genere4",
        &generee(4),
        include_str!("topology_reference/genere4.txt"),
    );
}

#[test]
fn reference_generee_30_vm() {
    check(
        "genere30",
        &generee(30),
        include_str!("topology_reference/genere30.txt"),
    );
}

#[test]
fn reference_generee_125_vm() {
    check(
        "genere125",
        &generee(125),
        include_str!("topology_reference/genere125.txt"),
    );
}

/// Deux proxys : l'ordre est maintenant déterministe (par nom de VM), les deux nœuds existent.
#[test]
fn deux_proxys_ordre_stable() {
    let mut input = sample(true);
    input.nics.insert(
        "web".into(),
        vec![Nic {
            egress: Egress {
                mode: "socks5".into(),
                host: "127.0.0.1".into(),
                port: 1080,
            },
            ..nic(0, "partage")
        }],
    );
    input.nics.insert(
        "vieux".into(),
        vec![Nic {
            egress: Egress {
                mode: "http".into(),
                host: "proxy.local".into(),
                port: 3128,
            },
            ..nic(0, "lab")
        }],
    );
    let ids = |g: &super::topology::Graph| -> Vec<String> {
        g.nodes
            .iter()
            .filter(|n| n.kind == Kind::Proxy)
            .map(|n| n.id.clone())
            .collect()
    };
    let g = build(&input);
    // Ordre des noms de VM : « vieux » avant « web ».
    assert_eq!(
        ids(&g),
        ["proxy:http:proxy.local:3128", "proxy:socks5:127.0.0.1:1080"]
    );
    for _ in 0..5 {
        assert_eq!(build(&input), g);
    }
}

/// Mesure (ignorée par défaut) : temps du calcul seul, sans la traversée de la liaison Swift.
/// `cargo test --release -p fv-core mesure_mise_en_page -- --ignored --nocapture`
#[test]
#[ignore]
fn mesure_mise_en_page() {
    use super::topology_layout::edge_ends;
    for n in [4, 30, 125] {
        let input = generee(n);
        let g0 = build(&input);
        let iters = 300u32;
        let (mut tb, mut tl, mut te) = (0.0, 0.0, 0.0);
        for _ in 0..iters {
            let t0 = std::time::Instant::now();
            let g = build(&input);
            let t1 = std::time::Instant::now();
            let p = automatic(&g);
            let t2 = std::time::Instant::now();
            let _ = edge_ends(&g, &p);
            let t3 = std::time::Instant::now();
            tb += (t1 - t0).as_secs_f64() * 1e6;
            tl += (t2 - t1).as_secs_f64() * 1e6;
            te += (t3 - t2).as_secs_f64() * 1e6;
        }
        let f = f64::from(iters);
        println!(
            "rust|vm={n}|noeuds={}|liens={}|build_us={:.1}|automatic_us={:.1}|edge_ends_us={:.1}",
            g0.nodes.len(),
            g0.edges.len(),
            tb / f,
            tl / f,
            te / f
        );
    }
}
