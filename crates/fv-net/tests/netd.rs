//! Essais de bout en bout du démon, en processus, avec des « cartes » qui sont de simples
//! sockets datagramme (comme QEMU et fv-vmm les voient).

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
