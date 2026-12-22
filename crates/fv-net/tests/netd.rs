//! Essais de bout en bout du démon, en processus, avec des « cartes » qui sont de simples
//! sockets datagramme (comme fv-vmm les voit).

use std::net::Ipv4Addr;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fv_net::daemon::Netd;
use fv_net::def::{NetKind, NetworkDef, NetworkStore};
use fv_net::dns::summarize;
use fv_net::pkt::*;
use fv_net::proto::*;

struct Nic {
    mac: Mac,
    sock: UnixDatagram,
    ip: Ipv4Addr,
}

fn attach(d: &Arc<Netd>, home: &Path, net: &str, vm: &str, n: u8, fwd: Vec<FwdSpec>) -> Nic {
    let mac = [0x52, 0x54, 0, 0, 0, n];
    let (dp, cp) = card_paths(home, &format!("{vm}{n}00000000"), 0);
    let r = AttachReq {
        network: net.into(),
        vm: vm.into(),
        nic: 0,
        mac: mac_to_string(&mac),
        daemon_path: dp.to_string_lossy().into(),
        client_path: cp.to_string_lossy().into(),
        pidfile: None,
        guestfwd: fwd,
        firewall: Default::default(),
        link_up: true,
        shaping: Default::default(),
        egress: Default::default(),
        egress_password: None,
    };
    d.attach(r).unwrap();
    let _ = std::fs::remove_file(&cp);
    let sock = UnixDatagram::bind(&cp).unwrap();
    sock.connect(&dp).unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    Nic {
        mac,
        sock,
        ip: Ipv4Addr::UNSPECIFIED,
    }
}

impl Nic {
    fn send(&self, f: &[u8]) {
        self.sock.send(f).unwrap();
    }
    fn recv_until(&self, mut pred: impl FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
        let t = Instant::now();
        let mut b = vec![0u8; 4096];
        while t.elapsed() < Duration::from_secs(3) {
            if let Ok(n) = self.sock.recv(&mut b) {
                if pred(&b[..n]) {
                    return Some(b[..n].to_vec());
                }
            }
        }
        None
    }
    fn dhcp(&mut self, host: Option<&str>) -> Ipv4Addr {
        let mk = |kind: u8, req: Option<Ipv4Addr>| {
            let mut b = vec![0u8; 240];
            b[0] = 1;
            b[1] = 1;
            b[2] = 6;
            b[4..8].copy_from_slice(&[1, 2, 3, 4]);
            b[28..34].copy_from_slice(&self.mac);
            b[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
            b.extend_from_slice(&[53, 1, kind]);
            if let Some(r) = req {
                b.extend_from_slice(&[50, 4]);
                b.extend_from_slice(&r.octets());
            }
            if let Some(h) = host {
                b.push(12);
                b.push(h.len() as u8);
                b.extend_from_slice(h.as_bytes());
            }
            b.push(255);
            let udp = build_udp(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, &b);
            build_ip_frame(
                BROADCAST_MAC,
                self.mac,
                1,
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::BROADCAST,
                PROTO_UDP,
                &udp,
            )
        };
        let is_bootp = |f: &[u8], kind: u8| {
            parse_ip(f)
                .and_then(|ip| parse_udp(&ip).map(|u| (u.1, u.2.to_vec())))
                .is_some_and(|(p, d)| {
                    p == 68 && d.len() > 242 && d[240..].windows(3).any(|w| w == [53, 1, kind])
                })
        };
        self.send(&mk(1, None));
        let offer = self.recv_until(|f| is_bootp(f, 2)).expect("OFFER");
        let d = parse_udp(&parse_ip(&offer).unwrap()).unwrap().2.to_vec();
        let ip = Ipv4Addr::new(d[16], d[17], d[18], d[19]);
        self.send(&mk(3, Some(ip)));
        self.recv_until(|f| is_bootp(f, 5)).expect("ACK");
        self.ip = ip;
        ip
    }
    fn ping(&self, dst_mac: Mac, dst: Ipv4Addr, seq: u16) -> bool {
        let mut icmp = vec![
            8u8,
            0,
            0,
            0,
            0xab,
            0xcd,
            (seq >> 8) as u8,
            seq as u8,
            1,
            2,
            3,
        ];
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        self.send(&build_ip_frame(
            dst_mac, self.mac, 9, self.ip, dst, PROTO_ICMP, &icmp,
        ));
        self.recv_until(|f| {
            parse_ip(f).is_some_and(|i| i.proto == PROTO_ICMP && i.payload[0] == 0 && i.src == dst)
        })
        .is_some()
    }
    fn arp(&self, target: Ipv4Addr) -> Option<Mac> {
        let mut f = Vec::new();
        f.extend_from_slice(&BROADCAST_MAC);
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(&ETH_ARP.to_be_bytes());
        f.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(&self.ip.octets());
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&target.octets());
        self.send(&f);
        let r = self.recv_until(|f| {
            f.len() >= 42
                && be16(f, 12) == ETH_ARP
                && f[20..22] == [0, 2]
                && f[28..32] == target.octets()
        })?;
        Some(r[22..28].try_into().unwrap())
    }
    /// Répond aux ARP (comme un invité) pendant `ms`.
    fn answer_arp_for(&self, ms: u64) {
        let t = Instant::now();
        let mut b = vec![0u8; 4096];
        while t.elapsed() < Duration::from_millis(ms) {
            if let Ok(n) = self.sock.recv(&mut b) {
                let f = &b[..n];
                if n >= 42
                    && be16(f, 12) == ETH_ARP
                    && f[20..22] == [0, 1]
                    && f[38..42] == self.ip.octets()
                {
                    self.send(&build_arp_reply(
                        self.mac,
                        self.ip,
                        f[22..28].try_into().unwrap(),
                        f[28..32].try_into().unwrap(),
                    ));
                }
            }
        }
    }
}

fn setup(defs: &[NetworkDef]) -> (tempfile::TempDir, Arc<Netd>) {
    let dir = tempfile::Builder::new()
        .prefix("fvn")
        .tempdir_in("/tmp")
        .unwrap();
    let mut s = NetworkStore::default();
    for d in defs {
        s.create(d.clone()).unwrap();
    }
    s.save(dir.path()).unwrap();
    std::fs::create_dir_all(run_dir(dir.path())).unwrap();
    let d = Netd::new(dir.path()).unwrap();
    (dir, d)
}

fn dns_query(
    nic: &Nic,
    gw_mac: Mac,
    dns: Ipv4Addr,
    name: &str,
) -> Option<(u8, Vec<Ipv4Addr>, Vec<String>)> {
    let qtype: u8 = if name.ends_with("in-addr.arpa") {
        12
    } else {
        1
    };
    let mut q = vec![0x55, 0x66, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in name.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, qtype, 0, 1]);
    let udp = build_udp(nic.ip, dns, 4444, 53, &q);
    nic.send(&build_ip_frame(
        gw_mac, nic.mac, 5, nic.ip, dns, PROTO_UDP, &udp,
    ));
    let r = nic.recv_until(|f| {
        parse_ip(f)
            .and_then(|i| parse_udp(&i))
            .is_some_and(|u| u.0 == 53)
    })?;
    let u = parse_ip(&r).and_then(|i| parse_udp(&i).map(|u| u.2.to_vec()))?;
    summarize(&u)
}

#[test]
fn deux_vm_dhcp_ping_dns_et_commutation() {
    let (dir, d) = setup(&[]);
    let mut a = attach(&d, dir.path(), "partage", "vm-alpha", 1, vec![]);
    let mut b = attach(&d, dir.path(), "partage", "vm-beta", 2, vec![]);
    let ia = a.dhcp(Some("ALPHA-PC"));
    let ib = b.dhcp(None);
    assert_eq!(ia, Ipv4Addr::new(10, 0, 2, 100));
    assert_eq!(ib, Ipv4Addr::new(10, 0, 2, 101));
    // ARP de A vers B : B répond (en direct à travers le commutateur).
    let t = std::thread::scope(|s| {
        let h = s.spawn(|| b.answer_arp_for(600));
        let m = a.arp(ib);
        h.join().unwrap();
        m
    });
    assert_eq!(t, Some(b.mac));
    // Ping A -> B : B doit répondre ; on joue B à la main.
    std::thread::scope(|s| {
        let h = s.spawn(|| {
            let f = b
                .recv_until(|f| parse_ip(f).is_some_and(|i| i.proto == PROTO_ICMP && i.dst == ib))
                .expect("echo request");
            let ip = parse_ip(&f).unwrap();
            let mut r = ip.payload.to_vec();
            r[0] = 0;
            r[2..4].copy_from_slice(&[0, 0]);
            let c = checksum(&r);
            r[2..4].copy_from_slice(&c.to_be_bytes());
            b.send(&build_ip_frame(a.mac, b.mac, 3, ib, ia, PROTO_ICMP, &r));
        });
        assert!(a.ping(b.mac, ib, 1), "A -> B");
        h.join().unwrap();
    });
    // Passerelle et DNS par nom.
    let gw = d.attach_gateway_mac_for_test("partage");
    assert!(
        a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 2),
        "ping de la passerelle"
    );
    let (rc, addrs, _) =
        dns_query(&a, gw, Ipv4Addr::new(10, 0, 2, 3), "vm-beta.ferrovisor").unwrap();
    assert_eq!((rc, addrs), (0, vec![ib]));
    let (_, addrs, _) =
        dns_query(&b, gw, Ipv4Addr::new(10, 0, 2, 3), "alpha-pc.ferrovisor").unwrap();
    assert_eq!(addrs, vec![ia], "nom d'hôte DHCP");
    let (_, _, names) = dns_query(
        &b,
        gw,
        Ipv4Addr::new(10, 0, 2, 3),
        "100.2.0.10.in-addr.arpa",
    )
    .unwrap();
    assert_eq!(names, vec!["vm-alpha.ferrovisor".to_string()]);
    // Contrôle : baux et cartes visibles.
    let Response { ok, data, .. } = d.handle(Request::Show {
        network: "partage".into(),
    });
    assert!(ok);
    let show: ShowInfo = serde_json::from_value(data).unwrap();
    assert_eq!(show.leases.len(), 2);
    assert_eq!(show.cards.len(), 2);
    assert!(show
        .cards
        .iter()
        .all(|c| c.rx_frames > 0 && c.tx_frames > 0));
    assert!(show
        .leases
        .iter()
        .any(|l| l.vm.as_deref() == Some("vm-alpha") && l.hostname.as_deref() == Some("alpha-pc")));
    d.shutdown();
}

#[test]
fn reseaux_isoles_les_uns_des_autres_et_sans_internet() {
    let lab = NetworkDef::new("lab", NetKind::Isolated, "10.0.7.0/24", true);
    let (dir, d) = setup(&[lab]);
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    let mut b = attach(&d, dir.path(), "lab", "b", 2, vec![]);
    let mut c = attach(&d, dir.path(), "lab", "c", 3, vec![]);
    a.dhcp(None);
    let ib = b.dhcp(None);
    c.dhcp(None);
    assert_eq!(ib.octets()[..3], [10, 0, 7]);
    // Une diffusion de A n'atteint ni B ni C.
    a.send(&{
        let udp = build_udp(a.ip, Ipv4Addr::BROADCAST, 1, 2, b"x");
        build_ip_frame(
            BROADCAST_MAC,
            a.mac,
            1,
            a.ip,
            Ipv4Addr::BROADCAST,
            PROTO_UDP,
            &udp,
        )
    });
    assert!(
        b.recv_until(|f| parse_ip(f).is_some_and(|i| i.src == a.ip))
            .is_none(),
        "isolation"
    );
    // Dans « lab », une diffusion de B atteint C seulement.
    b.send(&{
        let udp = build_udp(b.ip, Ipv4Addr::BROADCAST, 1, 2, b"y");
        build_ip_frame(
            BROADCAST_MAC,
            b.mac,
            1,
            b.ip,
            Ipv4Addr::BROADCAST,
            PROTO_UDP,
            &udp,
        )
    });
    assert!(c
        .recv_until(|f| parse_ip(f).is_some_and(|i| i.src == b.ip))
        .is_some());
    // Pas d'Internet : le DNS externe est REFUSED, un SYN reste sans réponse.
    let gw = d.attach_gateway_mac_for_test("lab");
    let (rc, _, _) = dns_query(&b, gw, Ipv4Addr::new(10, 0, 7, 3), "example.com").unwrap();
    assert_eq!(rc, 5);
    let syn = fv_net::testkit::tcp_seg(5000, 443, 1, 0, fv_net::nat::F_SYN, &[]);
    b.send(&build_ip_frame(
        gw,
        b.mac,
        4,
        b.ip,
        Ipv4Addr::new(1, 1, 1, 1),
        PROTO_TCP,
        &syn,
    ));
    assert!(b
        .recv_until(|f| parse_ip(f).is_some_and(|i| i.proto == PROTO_TCP))
        .is_none());
    d.shutdown();
}

#[test]
fn reservation_et_carte_unique_par_mac() {
    let (dir, d) = setup(&[]);
    let mut store = NetworkStore::load(dir.path()).unwrap();
    store
        .reserve(
            "partage",
            &[0x52, 0x54, 0, 0, 0, 2],
            Ipv4Addr::new(10, 0, 2, 42),
        )
        .unwrap();
    store.save(dir.path()).unwrap();
    d.reload().unwrap();
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    let mut b = attach(&d, dir.path(), "partage", "b", 2, vec![]);
    assert_eq!(b.dhcp(None), Ipv4Addr::new(10, 0, 2, 42));
    assert_eq!(a.dhcp(None), Ipv4Addr::new(10, 0, 2, 100));
    // Même MAC sur une autre VM : refusé.
    let (dp, cp) = card_paths(dir.path(), "zzzzzzzz", 0);
    let r = d.attach(AttachReq {
        network: "partage".into(),
        vm: "autre".into(),
        nic: 0,
        mac: mac_to_string(&b.mac),
        daemon_path: dp.to_string_lossy().into(),
        client_path: cp.to_string_lossy().into(),
        pidfile: None,
        guestfwd: vec![],
        firewall: Default::default(),
        link_up: true,
        shaping: Default::default(),
        egress: Default::default(),
        egress_password: None,
    });
    assert!(r.unwrap_err().contains("déjà connectée"));
    // Retrait : le démon voit 0 carte et le réseau reste.
    d.detach("a", 0).unwrap();
    d.detach("b", 0).unwrap();
    assert!(d.detach("b", 0).is_err());
    d.shutdown();
}

#[test]
fn samba_par_carte_guestfwd() {
    let (dir, d) = setup(&[]);
    let mut a = attach(
        &d,
        dir.path(),
        "partage",
        "a",
        1,
        vec![FwdSpec {
            ip: Ipv4Addr::new(10, 0, 2, 4),
            port: 445,
            command: "/bin/cat".into(),
        }],
    );
    let ia = a.dhcp(None);
    let gw = d.attach_gateway_mac_for_test("partage");
    assert_eq!(
        a.arp(Ipv4Addr::new(10, 0, 2, 4)),
        Some(gw),
        "10.0.2.4 répond"
    );
    let syn = fv_net::testkit::tcp_seg(6000, 445, 77, 0, fv_net::nat::F_SYN, &[]);
    a.send(&build_ip_frame(
        gw,
        a.mac,
        4,
        ia,
        Ipv4Addr::new(10, 0, 2, 4),
        PROTO_TCP,
        &syn,
    ));
    let r = a
        .recv_until(|f| parse_ip(f).is_some_and(|i| i.proto == PROTO_TCP))
        .expect("SYN-ACK");
    let (_, ack, flags, _) = fv_net::testkit::tcp_of(&r);
    assert_eq!((flags & 0x12, ack), (0x12, 78));
    d.shutdown();
}

#[test]
fn pare_feu_par_carte_modeles_et_compteurs() {
    use fv_net::firewall::*;
    let (dir, d) = setup(&[]);
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    let mut b = attach(&d, dir.path(), "partage", "b", 2, vec![]);
    a.dhcp(None);
    b.dhcp(None);
    let gw = d.attach_gateway_mac_for_test("partage");
    // Sans pare-feu : a joint b et la passerelle.
    assert!(a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 1));
    let b2 = Nic {
        mac: b.mac,
        sock: b.sock.try_clone().unwrap(),
        ip: b.ip,
    };
    // « Internet seulement » sur a : le ping de la passerelle reste permis, pas celui de b.
    let addr = NetworkDef::new("t", NetKind::Shared, "10.0.2.0/24", true)
        .addressing()
        .unwrap();
    d.set_firewall(
        "a",
        0,
        FirewallConfig::from_template("internet_only", &addr).unwrap(),
    )
    .unwrap();
    assert!(a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 2));
    // Le ping vers b part avec sa MAC (apprise) : le pare-feu sortant de a l'abandonne.
    let sent_before = d.stats(None, Some("b"))[0].out_frames;
    assert!(!a.ping(b2.mac, b2.ip, 3));
    let st = &d.stats(None, Some("a"))[0];
    assert!(st.drops_firewall >= 1, "{:?}", st.firewall);
    assert!(st
        .firewall
        .rules
        .iter()
        .any(|r| r.rule.action == Action::Block && r.hits >= 1));
    assert_eq!(d.stats(None, Some("b"))[0].out_frames, sent_before);
    // Pare-feu entrant de b : a (non filtrée) ne peut plus le joindre non plus.
    d.set_firewall("a", 0, FirewallConfig::default()).unwrap();
    d.set_firewall(
        "b",
        0,
        FirewallConfig::from_template("internet_only", &addr).unwrap(),
    )
    .unwrap();
    assert!(!a.ping(b2.mac, b2.ip, 4));
    // « Coupé » : plus rien, même la passerelle.
    d.set_firewall("a", 0, FirewallConfig::from_template("cut", &addr).unwrap())
        .unwrap();
    assert!(!a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 5));
    // Règle personnalisée invalide refusée ; retour à « tout autoriser ».
    let mut bad = FirewallConfig::default();
    bad.rules
        .push(Rule::new(Direction::In, Action::Block).net("pas-une-adresse"));
    assert!(d.set_firewall("a", 0, bad).is_err());
    d.set_firewall("a", 0, FirewallConfig::default()).unwrap();
    assert!(a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 6));
    assert!(d.set_firewall("zzz", 0, FirewallConfig::default()).is_err());
    d.shutdown();
}

#[test]
fn lien_debranche_statistiques_et_debits() {
    let (dir, d) = setup(&[]);
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    a.dhcp(None);
    let gw = d.attach_gateway_mac_for_test("partage");
    assert!(a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 1));
    let s = &d.stats(Some("partage"), Some("a"))[0];
    assert!(s.link_up && s.out_frames >= 3 && s.in_frames >= 3 && s.ip == Some(a.ip));
    assert!(s.out_bytes > 0 && s.in_bytes > 0);
    // Câble débranché : plus de réponse, les trames sont comptées comme perdues.
    d.set_link("a", 0, false).unwrap();
    assert!(!a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 2));
    let s = &d.stats(None, None)[0];
    assert!(!s.link_up && s.drops_link >= 1);
    assert!(!d.all_cards_for_test()[0].link_up);
    d.set_link("a", 0, true).unwrap();
    assert!(a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), 3));
    // Débit : un échantillon à la seconde.
    std::thread::sleep(Duration::from_millis(1100));
    d.sample_rates();
    let s = &d.stats(None, None)[0];
    assert_eq!(s.history.len(), 1);
    assert!(s.out_bps > 0, "{s:?}");
    assert!(d.set_link("inconnue", 0, true).is_err());
    d.shutdown();
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn redirection_de_ports_reseau_interne_tcp_et_udp() {
    use fv_net::def::{FwdProto, PortForward};
    use std::io::{Read, Write};
    let (dir, d) = setup(&[NetworkDef::new(
        "lab",
        NetKind::Internal,
        "10.0.7.0/24",
        true,
    )]);
    let (tp, up) = (free_port(), free_port());
    let mut store = NetworkStore::load(dir.path()).unwrap();
    store
        .add_forward("lab", PortForward::new(FwdProto::Tcp, tp, "web", 8080))
        .unwrap();
    store
        .add_forward("lab", PortForward::new(FwdProto::Udp, up, "web", 9000))
        .unwrap();
    // Doublon et mauvaise adresse d'écoute refusés.
    assert!(store
        .add_forward("lab", PortForward::new(FwdProto::Tcp, tp, "autre", 1))
        .is_err());
    let mut bad = PortForward::new(FwdProto::Tcp, 1, "web", 1);
    bad.listen = Ipv4Addr::new(192, 168, 1, 1);
    assert!(store.add_forward("lab", bad).is_err());
    store.save(dir.path()).unwrap();
    d.reload().unwrap();
    let show = |d: &Arc<Netd>| match d.handle(Request::Show {
        network: "lab".into(),
    }) {
        r if r.ok => serde_json::from_value::<ShowInfo>(r.data).unwrap(),
        r => panic!("{:?}", r.error),
    };
    // VM pas encore connectée : redirections inactives, port du Mac libre.
    let s = show(&d);
    assert!(s.forwards.iter().all(|f| !f.active));
    assert!(s.forwards[0].message.contains("n'est pas démarrée"));
    assert!(std::net::TcpListener::bind(("127.0.0.1", tp)).is_ok());
    // La VM « web » démarre : les ports s'ouvrent, mais elle n'a pas d'adresse.
    let mut web = attach(&d, dir.path(), "lab", "web", 7, vec![]);
    let s = show(&d);
    assert!(s.forwards.iter().all(|f| f.active), "{:?}", s.forwards);
    assert!(s.forwards[0].message.contains("pas encore d'adresse"));
    assert!(std::net::TcpListener::bind(("127.0.0.1", tp)).is_err());
    let ip = web.dhcp(None);
    // TCP : le Mac se connecte, la VM voit un SYN de la passerelle et répond.
    let mut mac_side = std::net::TcpStream::connect(("127.0.0.1", tp)).unwrap();
    mac_side
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let gw = d.attach_gateway_mac_for_test("lab");
    let gip = Ipv4Addr::new(10, 0, 7, 2);
    // La VM répond aux ARP (la passerelle demande sa MAC si elle ne la connaît pas).
    let syn = {
        web.recv_until(|f| {
            if f.len() >= 42 && be16(f, 12) == ETH_ARP && f[20..22] == [0, 1] {
                web.send(&build_arp_reply(
                    web.mac,
                    web.ip,
                    f[22..28].try_into().unwrap(),
                    f[28..32].try_into().unwrap(),
                ));
                return false;
            }
            parse_ip(f).is_some_and(|i| i.proto == PROTO_TCP)
        })
        .expect("SYN de la passerelle")
    };
    let ipk = parse_ip(&syn).unwrap();
    assert_eq!((ipk.src, ipk.dst), (gip, ip));
    assert_eq!(be16(ipk.payload, 2), 8080);
    let (iseq, _, fl, _) = fv_net::testkit::tcp_of(&syn);
    assert_eq!(fl, fv_net::nat::F_SYN);
    let eph = be16(ipk.payload, 0);
    let synack = fv_net::testkit::tcp_seg(
        8080,
        eph,
        9000,
        iseq + 1,
        fv_net::nat::F_SYN | fv_net::nat::F_ACK,
        &[],
    );
    web.send(&build_ip_frame(gw, web.mac, 7, ip, gip, PROTO_TCP, &synack));
    mac_side.write_all(b"GET / HTTP").unwrap();
    let mut got = Vec::new();
    web.recv_until(|f| {
        if parse_ip(f).is_some_and(|i| i.proto == PROTO_TCP) {
            got.extend(fv_net::testkit::tcp_of(f).3);
        }
        got.len() >= 10
    })
    .expect("données");
    assert_eq!(got, b"GET / HTTP");
    let reply = fv_net::testkit::tcp_seg(
        8080,
        eph,
        9001,
        iseq + 11,
        fv_net::nat::F_ACK | fv_net::nat::F_PSH,
        b"HTTP/1.0 200",
    );
    web.send(&build_ip_frame(gw, web.mac, 8, ip, gip, PROTO_TCP, &reply));
    let mut b = [0u8; 32];
    let n = mac_side.read(&mut b).unwrap();
    assert_eq!(&b[..n], b"HTTP/1.0 200");
    // UDP.
    let c = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    c.send_to(b"coucou", ("127.0.0.1", up)).unwrap();
    let f = web
        .recv_until(|f| {
            parse_ip(f)
                .and_then(|i| parse_udp(&i).map(|u| u.1))
                .is_some_and(|p| p == 9000)
        })
        .expect("UDP vers la VM");
    let ipu = parse_ip(&f).unwrap();
    let (sport, _, data) = parse_udp(&ipu).unwrap();
    assert_eq!(data, b"coucou");
    web.send(&build_ip_frame(
        gw,
        web.mac,
        9,
        ip,
        gip,
        PROTO_UDP,
        &build_udp(ip, gip, 9000, sport, b"echo"),
    ));
    let (n, _) = c.recv_from(&mut b).unwrap();
    assert_eq!(&b[..n], b"echo");
    let s = show(&d);
    assert_eq!(s.forwards[0].bytes_in, 10);
    assert!(s.forwards[1].bytes_in == 6 && s.forwards[1].bytes_out == 4);
    // La VM s'arrête : les ports du Mac sont libérés.
    d.detach("web", 0).unwrap();
    assert!(std::net::TcpListener::bind(("127.0.0.1", tp)).is_ok());
    d.shutdown();
}

// ---- Étape 15d : liens dégradés et sortie imposée ------------------------------------------

fn ping_gw_rtt(a: &Nic, gw: Mac, seq: u16) -> Option<Duration> {
    let t = Instant::now();
    a.ping(gw, Ipv4Addr::new(10, 0, 2, 2), seq)
        .then(|| t.elapsed())
}

#[test]
fn lien_degrade_latence_perte_debit_capture_et_cout_nul() {
    use fv_net::capture::{CaptureSpec, CaptureTarget, PacketPage, Verdict};
    use fv_net::shaping::{profile, DirShape, ShapeConfig};
    let (dir, d) = setup(&[]);
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    a.dhcp(None);
    let gw = d.attach_gateway_mac_for_test("partage");
    // Sans réglage : pas de dégradeur, aucune statistique de lien dégradé (coût nul).
    let base = ping_gw_rtt(&a, gw, 1).expect("ping");
    assert!(base < Duration::from_millis(100), "{base:?}");
    assert!(d.stats(None, Some("a"))[0].shaping.is_none());

    // Latence de 200 ms dans le sens sortant seulement : aller-retour d'environ 200 ms.
    let cfg = ShapeConfig {
        profile: None,
        out: DirShape {
            latency_ms: 200,
            ..Default::default()
        },
        inn: DirShape::default(),
    };
    d.set_shaping("a", 0, cfg).unwrap();
    let rtt = ping_gw_rtt(&a, gw, 2).expect("ping retardé");
    assert!(
        (Duration::from_millis(195)..Duration::from_millis(330)).contains(&rtt),
        "{rtt:?}"
    );
    let st = d.stats(None, Some("a"))[0].shaping.clone().unwrap();
    assert_eq!(st.profile, "custom");
    assert!(st.out.delayed >= 1 && st.inn.delayed == 0, "{st:?}");

    // Perte à 100 % dans le sens entrant, avec une capture : les paquets perdus sont marqués.
    d.set_shaping(
        "a",
        0,
        ShapeConfig {
            profile: None,
            out: DirShape::default(),
            inn: DirShape {
                loss_pct: 100.0,
                ..Default::default()
            },
        },
    )
    .unwrap();
    let cap: u32 = serde_json::from_value(
        d.handle(Request::CaptureStart(CaptureSpec::new(CaptureTarget::Vm {
            vm: "a".into(),
            nic: None,
        })))
        .data
        .get("id")
        .cloned()
        .unwrap(),
    )
    .unwrap();
    assert!(ping_gw_rtt(&a, gw, 3).is_none(), "réponse perdue");
    let page: PacketPage = serde_json::from_value(
        d.handle(Request::CaptureRead {
            id: cap,
            after: 0,
            max: 100,
            filter: "lost".into(),
        })
        .data,
    )
    .unwrap();
    assert!(
        !page.rows.is_empty(),
        "paquets perdus visibles dans la capture"
    );
    assert!(page.rows.iter().all(|r| r.verdict == Verdict::Loss));
    assert!(page.rows[0].proto.contains("ICMP"), "{:?}", page.rows[0]);
    let st = d.stats(None, Some("a"))[0].shaping.clone().unwrap();
    assert!(st.inn.lost >= 1, "{st:?}");

    // Débit maximal sortant de 800 kbit/s : 30 pings de 1000 octets mettent au moins 300 ms.
    d.set_shaping("a", 0, ShapeConfig::default()).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let cfg = ShapeConfig {
        profile: None,
        out: DirShape {
            rate_kbit: 800,
            ..Default::default()
        },
        inn: DirShape::default(),
    };
    d.set_shaping("a", 0, cfg).unwrap();
    let t0 = Instant::now();
    for seq in 0..30u16 {
        let mut icmp = vec![8u8, 0, 0, 0, 0xab, 0xcd, 0, seq as u8];
        icmp.extend_from_slice(&[7u8; 960]);
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        a.send(&build_ip_frame(
            gw,
            a.mac,
            9,
            a.ip,
            Ipv4Addr::new(10, 0, 2, 2),
            PROTO_ICMP,
            &icmp,
        ));
    }
    let mut got = 0;
    let mut buf = vec![0u8; 4096];
    while got < 30 && t0.elapsed() < Duration::from_secs(4) {
        if let Ok(n) = a.sock.recv(&mut buf) {
            if parse_ip(&buf[..n]).is_some_and(|i| i.proto == PROTO_ICMP && i.payload[0] == 0) {
                got += 1;
            }
        }
    }
    let el = t0.elapsed();
    assert_eq!(got, 30);
    assert!(
        el >= Duration::from_millis(290) && el < Duration::from_millis(900),
        "{el:?}"
    );

    // Profil prêt, puis retour à « Aucun » : plus de dégradeur une fois les files vides.
    d.set_shaping("a", 0, profile("3g").unwrap()).unwrap();
    assert_eq!(
        d.stats(None, Some("a"))[0].shaping.clone().unwrap().profile,
        "3g"
    );
    d.set_shaping("a", 0, ShapeConfig::default()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(d.stats(None, Some("a"))[0].shaping.is_none());
    let back = ping_gw_rtt(&a, gw, 9).expect("ping normal");
    assert!(back < Duration::from_millis(100), "{back:?}");
    // Réglage invalide refusé.
    let bad = ShapeConfig {
        profile: None,
        out: DirShape {
            loss_pct: 150.0,
            ..Default::default()
        },
        inn: DirShape::default(),
    };
    assert!(d.set_shaping("a", 0, bad).is_err());
    assert!(d.set_shaping("zzz", 0, ShapeConfig::default()).is_err());
    d.shutdown();
}

#[test]
fn lien_degrade_entre_deux_vm() {
    use fv_net::shaping::{DirShape, ShapeConfig};
    let (dir, d) = setup(&[]);
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    let mut b = attach(&d, dir.path(), "partage", "b", 2, vec![]);
    a.dhcp(None);
    b.dhcp(None);
    // Latence entrante de 150 ms sur b : une trame de a vers b arrive avec ce retard.
    d.set_shaping(
        "b",
        0,
        ShapeConfig {
            profile: None,
            out: DirShape::default(),
            inn: DirShape {
                latency_ms: 150,
                ..Default::default()
            },
        },
    )
    .unwrap();
    let t0 = Instant::now();
    let mut f = Vec::new();
    f.extend_from_slice(&b.mac);
    f.extend_from_slice(&a.mac);
    f.extend_from_slice(&[0x88, 0xb5, 1, 2, 3, 4]);
    a.send(&f);
    let got = b
        .recv_until(|x| x.len() == f.len() && x[12..14] == [0x88, 0xb5])
        .expect("trame");
    assert_eq!(got, f);
    let el = t0.elapsed();
    assert!(
        el >= Duration::from_millis(145) && el < Duration::from_millis(400),
        "{el:?}"
    );
    d.shutdown();
}

#[test]
fn sortie_imposee_proxy_dns_coupure_et_interface() {
    use fv_net::egress::{EgressConfig, Secret};
    use fv_net::testproxy::{ProxyOpts, TestProxy};
    let (dir, d) = setup(&[]);
    // Serveur d'écho local : joint par la VM « à travers » le NAT, donc par le proxy.
    let echo = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let eport = echo.local_addr().unwrap().port();
    // Adresse de documentation que le proxy de test mène à ce serveur.
    let echo_ip = Ipv4Addr::new(192, 0, 2, 7);
    let accepted = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let acc = accepted.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for c in echo.incoming().flatten() {
            acc.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::thread::spawn(move || {
                let mut c = c;
                let mut b = [0u8; 1024];
                while let Ok(n) = c.read(&mut b) {
                    if n == 0 || c.write_all(&b[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    let proxy = TestProxy::start(ProxyOpts {
        auth: Some(("louis".into(), "s3cret".into())),
        alias: Some(echo_ip),
        ..Default::default()
    })
    .unwrap();
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    let ia = a.dhcp(None);
    let gw = d.attach_gateway_mac_for_test("partage");
    let cfg = EgressConfig::Socks5 {
        host: "127.0.0.1".into(),
        port: proxy.port(),
        user: Some("louis".into()),
        dns: None,
    };
    d.set_egress("a", 0, cfg.clone(), Some(Secret("s3cret".into())))
        .unwrap();
    let st = d.stats(None, Some("a"))[0].egress.clone().unwrap();
    assert!(st.ok, "{st:?}");

    let handshake_to = |sport: u16, dst: Ipv4Addr| -> Option<(u32, u32)> {
        let syn = fv_net::testkit::tcp_seg(sport, eport, 1000, 0, fv_net::nat::F_SYN, &[]);
        a.send(&build_ip_frame(gw, a.mac, 4, ia, dst, PROTO_TCP, &syn));
        let r = a.recv_until(|f| {
            parse_ip(f).is_some_and(|i| {
                i.proto == PROTO_TCP
                    && i.payload.len() >= 14
                    && be16(i.payload, 0) == eport
                    && be16(i.payload, 2) == sport
            })
        })?;
        let (seq, ack, flags, _) = fv_net::testkit::tcp_of(&r);
        if flags & 0x12 == 0x12 && ack == 1001 {
            Some((seq, ack))
        } else {
            None // RST
        }
    };
    let handshake = |sport: u16| handshake_to(sport, echo_ip);
    // 1. Par le proxy : poignée de main, écho, journal du proxy.
    let (iss, _) = handshake(6001).expect("SYN-ACK par le proxy");
    let ack = fv_net::testkit::tcp_seg(
        6001,
        eport,
        1001,
        iss + 1,
        fv_net::nat::F_ACK | fv_net::nat::F_PSH,
        b"salut",
    );
    a.send(&build_ip_frame(gw, a.mac, 5, ia, echo_ip, PROTO_TCP, &ack));
    let r = a
        .recv_until(|f| {
            parse_ip(f)
                .is_some_and(|i| i.proto == PROTO_TCP && fv_net::testkit::tcp_of(f).3 == b"salut")
        })
        .expect("écho");
    assert_eq!(fv_net::testkit::tcp_of(&r).3, b"salut");
    assert!(
        proxy
            .log()
            .iter()
            .any(|l| l.contains("CONNECT 192.0.2.7") && l.contains("user=louis")),
        "{:?}",
        proxy.log()
    );
    assert!(proxy.log().iter().all(|l| !l.contains("s3cret")));
    assert!(accepted.load(std::sync::atomic::Ordering::Relaxed) >= 1);

    // 2. DNS de la VM : relayé en TCP par le proxy vers 1.1.1.1:53 (jamais le résolveur du Mac).
    let dnsq = |id: u16| {
        let mut q = vec![(id >> 8) as u8, id as u8, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for l in "example.com".split('.') {
            q.push(l.len() as u8);
            q.extend_from_slice(l.as_bytes());
        }
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        let udp = build_udp(ia, Ipv4Addr::new(10, 0, 2, 3), 5555, 53, &q);
        a.send(&build_ip_frame(
            gw,
            a.mac,
            6,
            ia,
            Ipv4Addr::new(10, 0, 2, 3),
            PROTO_UDP,
            &udp,
        ));
    };
    dnsq(0x1111);
    let t = Instant::now();
    while !proxy.log().iter().any(|l| l.contains("CONNECT 1.1.1.1:53"))
        && t.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        proxy.log().iter().any(|l| l.contains("CONNECT 1.1.1.1:53")),
        "DNS par le proxy : {:?}",
        proxy.log()
    );

    // 3. Proxy arrêté : coupure de sécurité, flux refusé (RST), rien n'atteint le serveur.
    let before = accepted.load(std::sync::atomic::Ordering::Relaxed);
    drop(proxy);
    let t = Instant::now();
    // La sortie passe d'abord « injoignable », puis le flux en cours est coupé : attendre les deux.
    while d.stats(None, Some("a"))[0]
        .egress
        .as_ref()
        .is_some_and(|e| e.ok || e.cut == 0)
        && t.elapsed() < Duration::from_secs(8)
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    let st = d.stats(None, Some("a"))[0].egress.clone().unwrap();
    assert!(!st.ok && st.reason.contains("proxy"), "{st:?}");
    assert!(st.cut >= 1, "le flux en cours a été coupé : {st:?}");
    assert!(handshake(6002).is_none(), "aucun SYN-ACK : trafic bloqué");
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::Relaxed),
        before,
        "rien n'est passé par la sortie normale"
    );
    let st = d.stats(None, Some("a"))[0].egress.clone().unwrap();
    assert!(st.refused >= 1, "{st:?}");

    // 4. Interface inexistante : même blocage ; retour à la sortie normale : le trafic reprend.
    d.set_egress(
        "a",
        0,
        EgressConfig::Interface {
            name: "zz99".into(),
            dns: None,
        },
        None,
    )
    .unwrap();
    let st = d.stats(None, Some("a"))[0].egress.clone().unwrap();
    assert!(!st.ok && st.reason.contains("zz99"), "{st:?}");
    assert!(handshake(6003).is_none());
    assert_eq!(accepted.load(std::sync::atomic::Ordering::Relaxed), before);
    d.set_egress("a", 0, EgressConfig::Default, None).unwrap();
    assert!(d.stats(None, Some("a"))[0].egress.is_none());
    // Sans sortie imposée, le service du Mac se joint par l'adresse de la passerelle.
    let mac_side = Ipv4Addr::new(10, 0, 2, 2);
    assert!(
        handshake_to(6004, mac_side).is_some(),
        "sortie normale rétablie"
    );
    d.shutdown();
}

#[test]
fn sortie_imposee_refusee_sans_nat() {
    use fv_net::egress::EgressConfig;
    let (dir, d) = setup(&[NetworkDef::new(
        "lab",
        NetKind::Isolated,
        "10.0.3.0/24",
        true,
    )]);
    let _a = attach(&d, dir.path(), "lab", "a", 1, vec![]);
    let cfg = EgressConfig::Socks5 {
        host: "127.0.0.1".into(),
        port: 1,
        user: None,
        dns: None,
    };
    let e = d.set_egress("a", 0, cfg, None).unwrap_err();
    assert!(e.contains("Partagés"), "{e}");
    assert!(d.set_egress("a", 0, EgressConfig::Default, None).is_ok());
    d.shutdown();
}

#[test]
fn mot_de_passe_du_proxy_jamais_sur_disque() {
    use fv_net::egress::{EgressConfig, Secret};
    let (dir, d) = setup(&[]);
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    a.dhcp(None);
    // Proxy injoignable : l'attache réussit (sortie coupée), le mot de passe reste en mémoire.
    d.set_egress(
        "a",
        0,
        EgressConfig::Socks5 {
            host: "127.0.0.1".into(),
            port: 9,
            user: Some("u".into()),
            dns: None,
        },
        Some(Secret("tres-secret-12345".into())),
    )
    .unwrap();
    let cards = std::fs::read_to_string(run_dir(dir.path()).join("netd-cards.json")).unwrap();
    assert!(cards.contains("socks5"), "{cards}");
    assert!(
        !cards.contains("tres-secret-12345"),
        "le mot de passe ne doit pas être écrit : {cards}"
    );
    d.shutdown();
}

#[test]
fn proxy_avec_mot_de_passe_renvoye_par_le_client_apres_redemarrage_du_demon() {
    use fv_net::egress::{EgressConfig, Secret};
    use fv_net::testproxy::{ProxyOpts, TestProxy};
    std::env::set_var("FV_SECRET_BACKEND", "memory");
    let proxy = TestProxy::start(ProxyOpts {
        auth: Some(("louis".into(), "s3cret".into())),
        ..Default::default()
    })
    .unwrap();
    let (dir, d) = setup(&[]);
    // Le « moteur » de la VM : un fichier pid vers ce processus (vivant).
    let pidfile = dir.path().join("vm.pid");
    std::fs::write(&pidfile, std::process::id().to_string()).unwrap();
    let mac = [0x52, 0x54, 0, 0, 0, 0x77];
    let (dp, cp) = card_paths(dir.path(), "r77000000000", 0);
    let req = AttachReq {
        network: "partage".into(),
        vm: "r".into(),
        nic: 0,
        mac: mac_to_string(&mac),
        daemon_path: dp.to_string_lossy().into(),
        client_path: cp.to_string_lossy().into(),
        pidfile: Some(pidfile.to_string_lossy().into()),
        guestfwd: vec![],
        firewall: Default::default(),
        link_up: true,
        shaping: Default::default(),
        egress: EgressConfig::Socks5 {
            host: "127.0.0.1".into(),
            port: proxy.port(),
            user: Some("louis".into()),
            dns: None,
        },
        egress_password: Some(Secret("s3cret".into())),
    };
    d.attach(req.clone()).unwrap();
    assert!(d.stats(None, Some("r"))[0].egress.clone().unwrap().ok);
    let cards = std::fs::read_to_string(run_dir(dir.path()).join("netd-cards.json")).unwrap();
    assert!(!cards.contains("s3cret"));
    d.shutdown();

    // Redémarrage du démon : il ne relit jamais le Trousseau (jamais de fenêtre) ; la sortie reste
    // coupée (aucune fuite) et il annonce le secret manquant ; un client le renvoie.
    let d2 = Netd::new(dir.path()).unwrap();
    d2.restore();
    let st = d2.stats(None, Some("r"))[0].egress.clone().unwrap();
    assert!(
        !st.ok,
        "sortie coupée tant que le mot de passe manque : {st:?}"
    );
    let p = d2.pending_secrets();
    assert_eq!(p.cards.len(), 1, "{p:?}");
    assert_eq!((p.cards[0].vm.as_str(), p.cards[0].nic), ("r", 0));
    assert_eq!(p.cards[0].mac, req.mac);
    assert!(p.tunnels.is_empty());
    // Le client lit le mot de passe au Trousseau et le renvoie (même requête que `resume_secrets`).
    fv_net::secret::set(&fv_net::secret::proxy_account(&p.cards[0].mac), "s3cret").unwrap();
    let pw = fv_net::secret::get(&fv_net::secret::proxy_account(&p.cards[0].mac))
        .unwrap()
        .unwrap();
    d2.set_egress("r", 0, p.cards[0].config.clone(), Some(Secret(pw)))
        .unwrap();
    assert!(d2.pending_secrets().cards.is_empty());
    let st = d2.stats(None, Some("r"))[0].egress.clone().unwrap();
    assert!(st.ok, "la sortie par proxy reprend : {st:?}");
    d2.shutdown();
    let _ = fv_net::secret::delete(&fv_net::secret::proxy_account(&req.mac));
}

// ---- Étape 15e : ponts et hôte seul (interface réelle fournie par un faux assistant) -----------

mod uplinks {
    use super::*;
    use fv_net::uplink::{Uplink, UplinkProvider, UplinkSpec};
    use fv_net_proto::{Backend, LinkInfo};
    use std::sync::Mutex;

    /// Faux assistant : chaque ouverture crée une paire de sockets ; le test garde le bout du
    /// « réseau physique ».
    #[derive(Default)]
    pub struct FakeUplinks {
        pub specs: Mutex<Vec<UplinkSpec>>,
        pub wires: Mutex<Vec<UnixDatagram>>,
        pub fail: Mutex<Option<String>>,
    }

    impl UplinkProvider for FakeUplinks {
        fn open(&self, spec: &UplinkSpec) -> Result<Uplink, String> {
            if let Some(e) = self.fail.lock().unwrap().clone() {
                return Err(e);
            }
            self.specs.lock().unwrap().push(spec.clone());
            let (a, b) = UnixDatagram::pair().unwrap();
            b.set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            self.wires.lock().unwrap().push(b);
            Ok(Uplink {
                sock: a,
                info: LinkInfo {
                    id: "l1".into(),
                    label: spec.label.clone(),
                    backend: Backend::Vmnet,
                    interface: spec.interface.clone(),
                    mac: "02:00:00:aa:bb:cc".into(),
                    mtu: 1500,
                    max_packet: 1518,
                    start_address: None,
                    end_address: None,
                    subnet_mask: None,
                    to_guest_frames: 0,
                    from_guest_frames: 0,
                    dropped_frames: 0,
                },
            })
        }
    }

    pub fn setup_with(defs: &[NetworkDef], up: Arc<FakeUplinks>) -> (tempfile::TempDir, Arc<Netd>) {
        let dir = tempfile::Builder::new()
            .prefix("fvn")
            .tempdir_in("/tmp")
            .unwrap();
        let mut s = NetworkStore::default();
        for d in defs {
            s.create(d.clone()).unwrap();
        }
        s.save(dir.path()).unwrap();
        std::fs::create_dir_all(run_dir(dir.path())).unwrap();
        let d = Netd::with_uplinks(dir.path(), up).unwrap();
        (dir, d)
    }

    pub fn eth(dst: Mac, src: Mac, n: u8) -> Vec<u8> {
        let mut f = dst.to_vec();
        f.extend_from_slice(&src);
        f.extend_from_slice(&[0x88, 0xb5, n, n, n, n, n, n, n, n, n, n, n, n, n, n]);
        f
    }

    pub fn recv_on(sock: &UnixDatagram) -> Option<Vec<u8>> {
        let mut b = vec![0u8; 4096];
        sock.recv(&mut b).ok().map(|n| b[..n].to_vec())
    }

    pub fn recv_nic(nic: &Nic, pred: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        nic.recv_until(|f| pred(f))
    }
}

#[test]
fn pont_les_vm_sont_sur_le_reseau_reel() {
    use uplinks::*;
    let up = Arc::new(FakeUplinks::default());
    let (dir, d) = setup_with(&[NetworkDef::bridge("br", "en7")], up.clone());
    // Sans assistant : la carte n'est pas connectée, le message dit quoi faire.
    *up.fail.lock().unwrap() =
        Some("assistant réseau non installé (sudo scripts/install-net-helper.sh)".into());
    let mac_a = [0x52, 0x54, 0, 0, 0, 1];
    let (dp, cp) = card_paths(dir.path(), "a100000000", 0);
    let req = |dp: &std::path::Path, cp: &std::path::Path, vm: &str, mac: Mac| AttachReq {
        network: "br".into(),
        vm: vm.into(),
        nic: 0,
        mac: mac_to_string(&mac),
        daemon_path: dp.to_string_lossy().into(),
        client_path: cp.to_string_lossy().into(),
        pidfile: None,
        guestfwd: vec![],
        firewall: Default::default(),
        link_up: true,
        shaping: Default::default(),
        egress: Default::default(),
        egress_password: None,
    };
    let e = d.attach(req(&dp, &cp, "a", mac_a)).unwrap_err();
    assert!(e.contains("non installé"), "{e}");
    assert!(d.all_cards_for_test().is_empty());
    let show = |d: &Arc<Netd>| -> ShowInfo {
        let r = d.handle(Request::Show {
            network: "br".into(),
        });
        assert!(r.ok, "{:?}", r.error);
        serde_json::from_value(r.data).unwrap()
    };
    let st = show(&d);
    assert!(!st.uplink.as_ref().unwrap().connected);
    assert!(st.uplink.unwrap().message.contains("non installé"));
    assert_eq!(st.gateway, Ipv4Addr::UNSPECIFIED);

    // L'assistant répond : deux VM sur le pont.
    *up.fail.lock().unwrap() = None;
    let a = attach(&d, dir.path(), "br", "a", 1, vec![]);
    let b = attach(&d, dir.path(), "br", "b", 2, vec![]);
    assert_eq!(
        up.specs.lock().unwrap().len(),
        1,
        "une seule interface par réseau"
    );
    {
        let sp = up.specs.lock().unwrap();
        assert_eq!(sp[0].interface.as_deref(), Some("en7"));
        assert_eq!(sp[0].label, "br");
    }
    let wire = up.wires.lock().unwrap().remove(0);
    let ext: Mac = [0x3c, 0x22, 0xfb, 1, 2, 3];

    // Pas de passerelle côté Ferrovisor : ni DHCP ni ARP ni DNS ne reçoivent de réponse du démon.
    let gw_like: Mac = [0x52, 0x55, 10, 0, 2, 2];
    a.send(&eth(gw_like, a.mac, 1));
    let bcast = eth([0xff; 6], a.mac, 2);
    a.send(&bcast);
    // La diffusion de a arrive sur le réseau réel et à b, pas à a.
    let mut seen_wire = false;
    for _ in 0..3 {
        if let Some(f) = recv_on(&wire) {
            if f == bcast {
                seen_wire = true;
                break;
            }
        }
    }
    assert!(seen_wire, "diffusion non vue sur le réseau réel");
    assert!(recv_nic(&b, |f| f == &bcast[..]).is_some());

    // Réseau réel -> a (unicast) : seule a le reçoit.
    let to_a = eth(a.mac, ext, 3);
    wire.send(&to_a).unwrap();
    assert!(recv_nic(&a, |f| f == &to_a[..]).is_some());
    assert!(
        recv_nic(&b, |f| f == &to_a[..]).is_none(),
        "unicast de a vu par b"
    );
    // Réseau réel -> diffusion : les deux.
    let bc_in = eth([0xff; 6], ext, 4);
    wire.send(&bc_in).unwrap();
    assert!(recv_nic(&a, |f| f == &bc_in[..]).is_some());
    assert!(recv_nic(&b, |f| f == &bc_in[..]).is_some());
    // a -> b (adresse connue) : reste local, le réseau réel ne le voit pas.
    let ab = eth(b.mac, a.mac, 5);
    a.send(&ab);
    assert!(recv_nic(&b, |f| f == &ab[..]).is_some());
    while let Some(f) = recv_on(&wire) {
        assert_ne!(f, ab, "trafic entre VM fuité sur le réseau réel");
    }
    // a -> hôte du réseau réel appris : va sur le réseau réel seulement.
    let a_ext = eth(ext, a.mac, 6);
    a.send(&a_ext);
    let mut got = false;
    while let Some(f) = recv_on(&wire) {
        got |= f == a_ext;
    }
    assert!(got);

    // Pare-feu « coupé » sur a : plus rien ne part vers le réseau réel, compté.
    let addr = NetworkDef::new("t", NetKind::Shared, "10.0.2.0/24", true)
        .addressing()
        .unwrap();
    d.set_firewall(
        "a",
        0,
        fv_net::firewall::FirewallConfig::from_template("cut", &addr).unwrap(),
    )
    .unwrap();
    let ip_frame = build_ip_frame(
        ext,
        a.mac,
        9,
        Ipv4Addr::new(10, 0, 2, 9),
        Ipv4Addr::new(10, 0, 2, 10),
        PROTO_ICMP,
        &[8, 0, 0, 0, 0, 1, 0, 1],
    );
    a.send(&ip_frame);
    std::thread::sleep(Duration::from_millis(100));
    while let Some(f) = recv_on(&wire) {
        assert_ne!(
            f, ip_frame,
            "le pare-feu de la carte doit s'appliquer au pont"
        );
    }
    assert!(d.stats(Some("br"), Some("a"))[0].drops_firewall >= 1);
    d.set_firewall("a", 0, Default::default()).unwrap();

    // Câble débranché : rien ne part.
    d.set_link("a", 0, false).unwrap();
    a.send(&a_ext);
    std::thread::sleep(Duration::from_millis(100));
    while let Some(f) = recv_on(&wire) {
        assert_ne!(f, a_ext, "câble débranché");
    }
    d.set_link("a", 0, true).unwrap();

    // Capture du réseau : voit le trafic entrant du réseau réel.
    use fv_net::capture::{CaptureSpec, CaptureTarget};
    let r = d.handle(Request::CaptureStart(CaptureSpec::new(
        CaptureTarget::Network {
            network: "br".into(),
        },
    )));
    assert!(r.ok, "{:?}", r.error);
    wire.send(&eth(a.mac, ext, 7)).unwrap();
    assert!(recv_nic(&a, |f| f.len() > 14 && f[14] == 7).is_some());
    let l = d.handle(Request::CaptureList);
    let infos: Vec<fv_net::capture::CaptureInfo> = serde_json::from_value(l.data).unwrap();
    assert!(infos[0].stored >= 1, "{:?}", infos[0]);

    // État : interface connectée, compteurs, aucune adresse de passerelle.
    let st = show(&d);
    let u = st.uplink.unwrap();
    assert!(u.connected && u.rx_frames >= 3 && u.tx_frames >= 2, "{u:?}");
    assert_eq!(u.interface.as_deref(), Some("en7"));
    assert_eq!(u.backend.as_deref(), Some("vmnet"));
    assert_eq!(st.cards.len(), 2);
    assert!(st.leases.is_empty());

    // L'assistant disparaît (interface fermée) : état « déconnecté », puis réouverture seule.
    drop(wire);
    up.wires.lock().unwrap().clear();
    let t = Instant::now();
    loop {
        let u = show(&d).uplink.unwrap();
        if !u.connected {
            assert!(u.message.contains("déconnecté"), "{u:?}");
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "perte non détectée");
        a.send(&eth(ext, a.mac, 8)); // une écriture révèle aussi la perte
        std::thread::sleep(Duration::from_millis(50));
    }
    let t = Instant::now();
    while up.wires.lock().unwrap().is_empty() {
        d.housekeeping();
        assert!(t.elapsed() < Duration::from_secs(8), "pas de réouverture");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(up.specs.lock().unwrap().len(), 2);
    let wire2 = up.wires.lock().unwrap().remove(0);
    let again = eth(a.mac, ext, 9);
    let t = Instant::now();
    loop {
        if wire2.send(&again).is_ok() && recv_nic(&a, |f| f == &again[..]).is_some() {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "trafic non rétabli");
    }
    d.shutdown();
}

#[test]
fn pont_adresse_de_la_vm_apprise_des_trames() {
    use uplinks::*;
    let up = Arc::new(FakeUplinks::default());
    let (dir, d) = setup_with(&[NetworkDef::bridge("br", "en7")], up.clone());
    let a = attach(&d, dir.path(), "br", "a", 1, vec![]);
    let ip = |d: &Arc<Netd>| d.all_cards_for_test()[0].ip;
    let wait_ip = |d: &Arc<Netd>, want: Option<Ipv4Addr>| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            if ip(d) == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };
    assert_eq!(ip(&d), None, "aucune trame vue : adresse inconnue");
    let arp_from = |mac: Mac, sender_mac: Mac, spa: Ipv4Addr| {
        let mut f = Vec::new();
        f.extend_from_slice(&BROADCAST_MAC);
        f.extend_from_slice(&mac);
        f.extend_from_slice(&ETH_ARP.to_be_bytes());
        f.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        f.extend_from_slice(&sender_mac);
        f.extend_from_slice(&spa.octets());
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&Ipv4Addr::new(192, 168, 1, 1).octets());
        f
    };
    // Sonde ARP (0.0.0.0), adresse lien-local de Windows sans DHCP : ignorées.
    a.send(&arp_from(a.mac, a.mac, Ipv4Addr::UNSPECIFIED));
    a.send(&arp_from(a.mac, a.mac, Ipv4Addr::new(169, 254, 7, 7)));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(ip(&d), None);
    // Une trame qui ne vient pas de la MAC de la carte n'apprend rien (MAC d'expéditeur ARP forgée).
    a.send(&arp_from(
        a.mac,
        [2, 2, 2, 2, 2, 2],
        Ipv4Addr::new(192, 168, 1, 99),
    ));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(ip(&d), None);
    // ARP normal : adresse apprise.
    a.send(&arp_from(a.mac, a.mac, Ipv4Addr::new(192, 168, 1, 77)));
    assert!(wait_ip(&d, Some(Ipv4Addr::new(192, 168, 1, 77))));
    // Un paquet IPv4 de la carte avec une autre source met l'adresse à jour (bail renouvelé ailleurs).
    let udp = build_udp(
        Ipv4Addr::new(192, 168, 1, 78),
        Ipv4Addr::new(192, 168, 1, 1),
        5000,
        53,
        b"x",
    );
    a.send(&build_ip_frame(
        [0x3c, 0x22, 0xfb, 1, 2, 3],
        a.mac,
        1,
        Ipv4Addr::new(192, 168, 1, 78),
        Ipv4Addr::new(192, 168, 1, 1),
        PROTO_UDP,
        &udp,
    ));
    assert!(wait_ip(&d, Some(Ipv4Addr::new(192, 168, 1, 78))));
    // Le statut du réseau l'affiche aussi (fvctl network show, app).
    let r = d.handle(Request::Show {
        network: "br".into(),
    });
    let st: ShowInfo = serde_json::from_value(r.data).unwrap();
    assert_eq!(st.cards[0].ip, Some(Ipv4Addr::new(192, 168, 1, 78)));
}

#[test]
fn tunnels_suivent_la_vie_de_la_carte_de_la_vm() {
    use fv_net::tunnel::{RunState, TunnelDef, TunnelKind, TunnelRuntime, TunnelStore};
    use std::os::unix::fs::PermissionsExt;
    let (dir, d) = setup(&[NetworkDef::new(
        "int",
        NetKind::Internal,
        "10.9.0.0/24",
        true,
    )]);
    let bin = dir.path().join("cloudflared");
    std::fs::write(
        &bin,
        "#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/args.log\"\n\
         echo 'INF |  https://fake-words-one.trycloudflare.com  |' >&2\n\
         echo 'INF Registered tunnel connection connIndex=0' >&2\n\
         exec sleep 60\n",
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut ts = TunnelStore::default();
    ts.tools.cloudflared = Some(bin.to_string_lossy().into());
    for (id, auto, port) in [("aaaaaa", true, 80u16), ("bbbbbb", false, 81)] {
        ts.add(TunnelDef {
            id: id.into(),
            vm: "web".into(),
            nic: 0,
            kind: TunnelKind::CloudflareQuick,
            port,
            https_backend: false,
            autostart: auto,
            local_port: Some(40000 + port),
        })
        .unwrap();
    }
    ts.save(dir.path()).unwrap();
    let statuses = |d: &Arc<Netd>| -> Vec<TunnelRuntime> {
        serde_json::from_value(d.handle(Request::TunnelStatuses).data).unwrap()
    };
    let wait = |f: &dyn Fn() -> bool| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        false
    };
    // Sans carte : pas de tunnel.
    let r = d.handle(Request::TunnelStart {
        id: "aaaaaa".into(),
        token: None,
    });
    assert!(!r.ok && r.error.unwrap().contains("pas démarrée"));
    let _web = attach(&d, dir.path(), "int", "web", 1, vec![]);
    d.handle(Request::TunnelsVmUp {
        vm: "web".into(),
        tokens: vec![],
    });
    assert!(wait(&|| {
        let s = statuses(&d);
        s.len() == 1 && s[0].state == RunState::Connected
    }));
    let s = statuses(&d);
    assert_eq!(s[0].id, "aaaaaa", "seul le tunnel « toujours » démarre");
    assert_eq!(
        s[0].url.as_deref(),
        Some("https://fake-words-one.trycloudflare.com")
    );
    assert_eq!(s[0].target.as_deref(), Some("127.0.0.1:40080"));
    // À la demande.
    assert!(
        d.handle(Request::TunnelStart {
            id: "bbbbbb".into(),
            token: None
        })
        .ok
    );
    assert!(wait(&|| statuses(&d).len() == 2));
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert!(
        args.contains("tunnel --no-autoupdate --url http://127.0.0.1:40080"),
        "{args}"
    );
    // Arrêt individuel.
    assert!(
        d.handle(Request::TunnelStop {
            id: "bbbbbb".into()
        })
        .ok
    );
    assert_eq!(statuses(&d).len(), 1);
    // La carte disparaît : le tunnel s'arrête avec elle.
    d.detach("web", 0).unwrap();
    assert!(statuses(&d).is_empty());
    d.shutdown();
}

#[test]
fn hote_seul_sous_reseau_et_pas_de_passerelle() {
    use uplinks::*;
    let up = Arc::new(FakeUplinks::default());
    let (dir, d) = setup_with(&[NetworkDef::host_only("h", "10.88.0.0/24")], up.clone());
    let a = attach(&d, dir.path(), "h", "a", 1, vec![]);
    {
        let sp = up.specs.lock().unwrap();
        assert_eq!(sp[0].kind, NetKind::HostOnly);
        assert_eq!(sp[0].subnet.as_deref(), Some("10.88.0.0/24"));
        assert!(sp[0].interface.is_none());
    }
    let wire = up.wires.lock().unwrap().remove(0);
    // Le Mac (côté vmnet) joint la VM.
    let mac_host: Mac = [0x02, 0, 0, 0xaa, 0xbb, 0xcc];
    let f = eth(a.mac, mac_host, 1);
    wire.send(&f).unwrap();
    assert!(recv_nic(&a, |x| x == &f[..]).is_some());
    // Aucune passerelle Ferrovisor : pas d'offre DHCP du démon.
    let r = d.handle(Request::Show {
        network: "h".into(),
    });
    let st: ShowInfo = serde_json::from_value(r.data).unwrap();
    assert!(st.uplink.unwrap().connected);
    assert!(st.def.kind.is_passive() && st.leases.is_empty());
    // Un autre type de carte (egress) est refusé sans NAT.
    let e = d
        .set_egress(
            "a",
            0,
            fv_net::egress::EgressConfig::Socks5 {
                host: "127.0.0.1".into(),
                port: 1,
                user: None,
                dns: None,
            },
            None,
        )
        .unwrap_err();
    assert!(e.contains("Partagés"), "{e}");
    d.shutdown();
}

#[test]
fn les_reseaux_sans_interface_privilegiee_n_appellent_jamais_l_assistant() {
    use uplinks::*;
    let up = Arc::new(FakeUplinks::default());
    *up.fail.lock().unwrap() = Some("ne doit pas être appelé".into());
    let (dir, d) = setup_with(&[], up.clone());
    let mut a = attach(&d, dir.path(), "partage", "a", 1, vec![]);
    a.dhcp(None);
    assert!(up.specs.lock().unwrap().is_empty());
    d.shutdown();
}
