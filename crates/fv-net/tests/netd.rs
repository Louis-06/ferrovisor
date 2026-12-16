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
