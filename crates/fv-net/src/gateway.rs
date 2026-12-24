//! Passerelle d'un réseau virtuel : ARP, ICMP, DHCP, DNS local et, pour un réseau Partagé, NAT
//! vers Internet par les sockets du Mac. Un réseau Interne ou Isolé n'a pas de NAT : rien ne sort.

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use crate::def::{dns_label, Addressing, NetworkDef, PortForward};
use crate::dhcp::{DhcpServer, Lease};
use crate::dns::{self, Answer, Names};
use crate::nat::{FlowInfo, FrameQueue, GuestFwd, Nat, NatConfig, NatTags};
use crate::pkt::*;
use crate::portfwd::{FTag, Forwarder, FwdStatus};

pub struct Gateway {
    addr: Addressing,
    mac: Mac,
    dhcp: Option<DhcpServer>,
    nat: Option<Nat>,
    out: FrameQueue,
    /// MAC de carte -> étiquette DNS du nom de VM.
    cards: HashMap<Mac, String>,
    now: u64,
    ip_id: u16,
    /// Redirections de ports du Mac vers les VM.
    fwd: Forwarder,
    forwards: Vec<PortForward>,
    /// Réseau en pont ou hôte seul : aucune fonction de passerelle.
    passive: bool,
}

/// Étiquettes des descripteurs de la passerelle : NAT puis redirections.
pub struct GwTags {
    nat: NatTags,
    fwd: Vec<FTag>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Noms que des systèmes cherchent d'eux-mêmes : jamais tirés du nom d'hôte annoncé par un invité.
const RESERVED_NAMES: &[&str] = &["wpad", "isatap", "localhost"];

/// Vue des noms pour le DNS (emprunte la passerelle).
struct View<'a> {
    gw: &'a Gateway,
}

impl Names for View<'_> {
    fn lookup(&self, label: &str) -> Vec<Ipv4Addr> {
        let Some(d) = &self.gw.dhcp else {
            return vec![];
        };
        let mut v = Vec::new();
        for l in d.active(self.gw.now) {
            let by_vm = parse_mac(&l.mac)
                .and_then(|m| self.gw.cards.get(&m))
                .is_some_and(|n| n == label);
            if by_vm && !v.contains(&l.ip) {
                v.push(l.ip);
            }
        }
        // Le nom de VM prime : le nom d'hôte demandé par un invité ne sert qu'à défaut, et jamais
        // s'il reprend le nom d'une VM connectée.
        // `wpad` et `isatap` donneraient à l'invité qui les prend le trafic des autres VM.
        if RESERVED_NAMES.contains(&label) {
            return v;
        }
        if v.is_empty() && !self.gw.cards.values().any(|n| n == label) {
            for l in d.active(self.gw.now) {
                if l.hostname.as_deref() == Some(label) && !v.contains(&l.ip) {
                    v.push(l.ip);
                }
            }
        }
        v.sort();
        v
    }
    fn reverse(&self, ip: Ipv4Addr) -> Option<String> {
        let d = self.gw.dhcp.as_ref()?;
        let l = d.active(self.gw.now).into_iter().find(|l| l.ip == ip)?;
        parse_mac(&l.mac)
            .and_then(|m| self.gw.cards.get(&m).cloned())
            .or_else(|| {
                l.hostname
                    .clone()
                    .filter(|h| !self.gw.cards.values().any(|n| n == h))
            })
    }
    fn owns(&self, ip: Ipv4Addr) -> bool {
        self.gw.addr.contains(ip)
    }
}

impl Gateway {
    /// Passerelle inerte des réseaux en pont et hôte seul : aucune réponse ARP, DHCP, DNS ni NAT
    /// (le réseau réel, ou vmnet, s'en charge) ; le commutateur n'y envoie jamais de trame.
    pub fn passive() -> Self {
        let addr = Addressing { base: [0, 0, 0] };
        Self {
            addr,
            mac: [0; 6],
            dhcp: None,
            nat: None,
            out: Arc::new(Mutex::new(VecDeque::new())),
            cards: HashMap::new(),
            now: 0,
            ip_id: 1,
            fwd: Forwarder::new(Ipv4Addr::UNSPECIFIED, [0; 6]),
            forwards: Vec::new(),
            passive: true,
        }
    }

    pub fn is_passive(&self) -> bool {
        self.passive
    }

    pub fn new(def: &NetworkDef, dns_upstream: Ipv4Addr) -> Result<Self, String> {
        def.validate()?;
        if def.kind.is_passive() {
            return Ok(Self::passive());
        }
        let addr = def.addressing()?;
        let out: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let nat = def.has_nat().then(|| {
            let cfg = NatConfig {
                gateway_ip: addr.gateway(),
                gateway_mac: addr.gateway_mac(),
                dns_ip: addr.dns(),
                broadcast: addr.broadcast(),
                extra_ips: vec![addr.smb()],
                arp_whole_subnet: None,
                only_src: None,
                subnet: Some((addr.ip(0), 24)),
                dns_upstream,
                fast: true,
            };
            Nat::new(cfg, out.clone(), Box::new(|| {}))
        });
        Ok(Self {
            addr,
            mac: addr.gateway_mac(),
            dhcp: if def.dhcp {
                Some(DhcpServer::new(def)?)
            } else {
                None
            },
            nat,
            out,
            cards: HashMap::new(),
            now: 0,
            ip_id: 1,
            fwd: Forwarder::new(addr.gateway(), addr.gateway_mac()),
            forwards: Vec::new(),
            passive: false,
        })
    }

    pub fn mac(&self) -> Mac {
        self.mac
    }
    pub fn addressing(&self) -> Addressing {
        self.addr
    }

    /// Met à jour les réservations (le reste de la définition ne change pas à chaud).
    pub fn update_def(&mut self, def: &NetworkDef) {
        if let Some(d) = &mut self.dhcp {
            d.set_reservations(def);
        }
    }

    pub fn add_card(&mut self, mac: Mac, vm_name: &str, guestfwd: Vec<GuestFwd>) {
        self.cards.insert(mac, dns_label(vm_name));
        if let Some(n) = &mut self.nat {
            for mut g in guestfwd {
                g.owner = Some(mac);
                n.add_guestfwd(g);
            }
        }
    }

    pub fn remove_card(&mut self, mac: &Mac) {
        self.cards.remove(mac);
        if let Some(n) = &mut self.nat {
            n.remove_guestfwd_of(mac);
            n.forget_card(mac);
        }
    }

    /// Sortie imposée d'une carte (étape 15d) ; sans NAT (réseaux Interne et Isolé) : refusé.
    pub fn set_egress(
        &mut self,
        mac: Mac,
        e: Option<std::sync::Arc<crate::egress::Egress>>,
    ) -> Result<(), String> {
        match &mut self.nat {
            Some(n) => {
                n.set_egress(mac, e);
                Ok(())
            }
            None if e.is_none() => Ok(()),
            None => Err(
                "la sortie par interface ou proxy n'existe que sur les réseaux Partagés (avec NAT)"
                    .into(),
            ),
        }
    }

    pub fn has_nat(&self) -> bool {
        self.nat.is_some()
    }

    pub fn import_leases(&mut self, l: &[Lease], now: u64) {
        if let Some(d) = &mut self.dhcp {
            d.import(l, now);
        }
    }
    /// Libère les baux de ces cartes (VM supprimée, carte retirée).
    pub fn release_leases(&mut self, macs: &[Mac]) -> usize {
        self.dhcp.as_mut().map_or(0, |d| d.release(macs))
    }
    pub fn leases(&self) -> Vec<Lease> {
        self.dhcp.as_ref().map(|d| d.export()).unwrap_or_default()
    }
    pub fn active_leases(&self, now: u64) -> Vec<Lease> {
        self.dhcp
            .as_ref()
            .map(|d| d.active(now).into_iter().cloned().collect())
            .unwrap_or_default()
    }
    /// Les baux ont changé depuis le dernier appel.
    pub fn leases_dirty(&mut self) -> bool {
        self.dhcp.as_mut().is_some_and(|d| d.take_dirty())
    }
    pub fn lease_ip(&self, mac: &Mac, now: u64) -> Option<Ipv4Addr> {
        self.dhcp.as_ref()?.lease_of(mac, now).map(|l| l.ip)
    }
    pub fn resolve(&mut self, label: &str, now: u64) -> Vec<Ipv4Addr> {
        self.now = now;
        View { gw: self }.lookup(label)
    }

    fn next_id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }

    fn push(&mut self, f: Vec<u8>) {
        let mut q = self.out.lock().unwrap();
        if q.len() < 2048 {
            q.push_back(f);
        }
    }

    /// Trames à remettre au commutateur (adressées par leur MAC de destination).
    pub fn take_out(&mut self) -> Vec<Vec<u8>> {
        let mut v: Vec<Vec<u8>> = self.out.lock().unwrap().drain(..).collect();
        v.extend(self.fwd.take_out());
        v
    }

    pub fn poll_fds(&self, fds: &mut Vec<libc::pollfd>) -> GwTags {
        let nat = match &self.nat {
            Some(n) => n.poll_fds(fds),
            None => NatTags::empty(),
        };
        GwTags {
            nat,
            fwd: self.fwd.poll_fds(fds),
        }
    }
    pub fn handle_events(&mut self, fds: &[libc::pollfd], tags: GwTags) {
        let k = tags.nat.len();
        if let Some(n) = &mut self.nat {
            n.handle_events(&fds[..k], tags.nat);
        }
        if !tags.fwd.is_empty() || !self.fwd.is_idle() {
            self.fwd_call(|f, r| f.handle_events(&fds[k..], tags.fwd, r));
        }
    }
    /// Contre-pression : trames en attente dans les cartes.
    pub fn set_backlog(&mut self, frames: usize) {
        if let Some(n) = &mut self.nat {
            n.set_backlog(frames);
        }
        self.fwd.set_backlog(frames);
    }

    /// Flux suivis par le NAT (vide sans NAT).
    pub fn flows(&self) -> Vec<FlowInfo> {
        self.nat.as_ref().map(|n| n.flows()).unwrap_or_default()
    }

    // -- Redirections de ports ---------------------------------------------------------------

    /// Adresse (et MAC si connue) de la cible d'une redirection : nom de VM par le bail et le DNS
    /// local, ou adresse IP fixe.
    fn resolve_target(&self, f: &PortForward) -> Option<(Ipv4Addr, Option<Mac>)> {
        let ip = match f.target_ip() {
            Some(ip) => ip,
            None => *View { gw: self }.lookup(&dns_label(&f.target)).first()?,
        };
        let mac = self
            .dhcp
            .as_ref()?
            .active(self.now)
            .into_iter()
            .find(|l| l.ip == ip)
            .and_then(|l| parse_mac(&l.mac));
        Some((ip, mac))
    }

    /// La cible est-elle connectée au réseau (VM démarrée) ?
    fn target_connected(&self, f: &PortForward) -> bool {
        match f.target_ip() {
            Some(_) => !self.cards.is_empty(),
            None => self.cards.values().any(|l| *l == dns_label(&f.target)),
        }
    }

    fn fwd_call<R>(&mut self, f: impl FnOnce(&mut Forwarder, crate::portfwd::Resolver) -> R) -> R {
        let mut fwd = std::mem::take(&mut self.fwd);
        self.now = unix_now();
        let r = {
            let me: &Gateway = self;
            let mut res = |p: &PortForward| me.resolve_target(p);
            f(&mut fwd, &mut res)
        };
        self.fwd = fwd;
        r
    }

    /// Aligne les écoutes sur les redirections du réseau (ouvre celles dont la VM est connectée).
    pub fn sync_forwards(&mut self, specs: &[PortForward]) {
        self.forwards = specs.to_vec();
        let mut fwd = std::mem::take(&mut self.fwd);
        {
            let me: &Gateway = self;
            fwd.sync(specs, &|p| me.target_connected(p));
        }
        self.fwd = fwd;
    }

    pub fn forward_status(&mut self) -> Vec<FwdStatus> {
        let specs = self.forwards.clone();
        let mut fwd = std::mem::take(&mut self.fwd);
        self.now = unix_now();
        let r = {
            let me: &Gateway = self;
            let mut res = |p: &PortForward| me.resolve_target(p);
            fwd.status(&specs, &mut res, &|p| me.target_connected(p))
        };
        self.fwd = fwd;
        r
    }

    /// Prochaine échéance des minuteries du NAT et des redirections.
    pub fn next_deadline(&self) -> Option<std::time::Instant> {
        let nat = self.nat.as_ref().and_then(|n| n.next_deadline());
        nat.into_iter().chain(self.fwd.next_deadline()).min()
    }

    /// Des réponses sont attendues hors de tout descripteur (pings relayés).
    pub fn awaits_replies(&self) -> bool {
        self.nat.as_ref().is_some_and(|n| n.awaits_pings())
    }

    pub fn tick(&mut self) {
        if let Some(n) = &mut self.nat {
            n.tick();
        }
    }

    fn reply_udp(
        &mut self,
        to_mac: Mac,
        to_ip: Ipv4Addr,
        from_ip: Ipv4Addr,
        sport: u16,
        dport: u16,
        data: &[u8],
    ) {
        let udp = build_udp(from_ip, to_ip, sport, dport, data);
        let id = self.next_id();
        let f = build_ip_frame(to_mac, self.mac, id, from_ip, to_ip, PROTO_UDP, &udp);
        self.push(f);
    }

    /// Traite une trame adressée à la passerelle ou diffusée.
    pub fn handle_frame(&mut self, frame: &[u8], now: u64) {
        self.handle_frame_from(frame, None, now);
    }

    /// Comme [`Gateway::handle_frame`], pour une trame reçue sur le port de la carte `card`.
    pub fn handle_frame_from(&mut self, frame: &[u8], card: Option<Mac>, now: u64) {
        if self.passive {
            return;
        }
        self.now = now;
        let Some(src_mac) = eth_src(frame) else {
            return;
        };
        if frame.len() < 14 {
            return;
        }
        let ethertype = be16(frame, 12);
        if ethertype == ETH_ARP && frame.len() >= 42 {
            // Adresses apprises pour les redirections (réponses ARP, demandes de l'invité).
            self.fwd
                .learn(ip4(frame, 28), frame[22..28].try_into().unwrap_or(src_mac));
            if be16(frame, 20) == 2 {
                return;
            }
        }
        if ethertype == ETH_ARP && self.nat.is_none() {
            self.arp_no_nat(frame);
            return;
        }
        if ethertype == ETH_IP {
            if let Some(ip) = parse_ip(frame) {
                if self.fwd.handle_guest_ip(src_mac, &ip) {
                    return;
                }
                if ip.proto == PROTO_UDP {
                    if let Some((sport, dport, data)) = parse_udp(&ip) {
                        if dport == 67 {
                            self.handle_dhcp(src_mac, data, now);
                            return;
                        }
                        if dport == 53
                            && (ip.dst == self.addr.dns() || ip.dst == self.addr.gateway())
                            && self.handle_dns(src_mac, &ip, sport, data)
                        {
                            return;
                        }
                    }
                }
                if self.nat.is_none() {
                    self.icmp_no_nat(src_mac, &ip);
                    return;
                }
            }
        }
        if let Some(n) = &mut self.nat {
            n.handle_guest_frame_from(frame, card);
        }
    }

    fn handle_dhcp(&mut self, src_mac: Mac, data: &[u8], now: u64) {
        let Some(d) = &mut self.dhcp else { return };
        // Pas de bail demandé au nom d'une autre carte : `chaddr` doit être la MAC de la trame.
        if data.get(28..34) != Some(&src_mac[..]) {
            return;
        }
        if let Some(r) = d.handle(data, now) {
            // Réponse unicast L2 vers le client (chaddr), IP de diffusion comme un vrai serveur.
            let to = if r.len() >= 34 {
                r[28..34].try_into().unwrap_or(src_mac)
            } else {
                src_mac
            };
            let (gw, id) = (self.addr.gateway(), self.next_id());
            let udp = build_udp(gw, Ipv4Addr::BROADCAST, 67, 68, &r);
            let f = build_ip_frame(to, self.mac, id, gw, Ipv4Addr::BROADCAST, PROTO_UDP, &udp);
            self.push(f);
        }
    }

    /// `true` si la requête DNS a reçu une réponse locale.
    fn handle_dns(&mut self, src_mac: Mac, ip: &Ip, sport: u16, data: &[u8]) -> bool {
        let ans = dns::answer(data, &View { gw: self });
        match ans {
            Answer::Reply(r) => {
                self.reply_udp(src_mac, ip.src, ip.dst, 53, sport, &r);
                true
            }
            Answer::Forward if self.nat.is_none() => {
                // Pas d'Internet ici : REFUSED plutôt qu'un délai d'attente.
                if data.len() >= 12 {
                    let mut r = data.to_vec();
                    r[2] |= 0x80;
                    r[3] = 0x85;
                    r.truncate(data.len());
                    self.reply_udp(src_mac, ip.src, ip.dst, 53, sport, &r);
                }
                true
            }
            Answer::Forward => false,
        }
    }

    fn arp_no_nat(&mut self, f: &[u8]) {
        let a = &f[14..];
        if a.len() < 28 || be16(a, 0) != 1 || be16(a, 2) != ETH_IP || be16(a, 6) != 1 {
            return;
        }
        let target = ip4(a, 24);
        if target == self.addr.gateway() || target == self.addr.dns() {
            let r = build_arp_reply(
                self.mac,
                target,
                a[8..14].try_into().unwrap_or([0; 6]),
                a[14..18].try_into().unwrap_or([0; 4]),
            );
            self.push(r);
        }
    }

    fn icmp_no_nat(&mut self, src_mac: Mac, ip: &Ip) {
        let p = ip.payload;
        if ip.proto != PROTO_ICMP || p.len() < 8 || p[0] != 8 {
            return;
        }
        if ip.dst != self.addr.gateway() && ip.dst != self.addr.dns() {
            return;
        }
        let mut icmp = p.to_vec();
        icmp[0] = 0;
        icmp[2..4].copy_from_slice(&[0, 0]);
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let id = self.next_id();
        let f = build_ip_frame(src_mac, self.mac, id, ip.dst, ip.src, PROTO_ICMP, &icmp);
        self.push(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::def::NetKind;
    use crate::dhcp::tests::{reply_kind, request, yiaddr};
    use crate::dns::summarize;
    use crate::dns::tests::query;

    const A: Mac = [0x52, 0x54, 0, 0, 0, 0xa];
    const B: Mac = [0x52, 0x54, 0, 0, 0, 0xb];
    const NOW: u64 = 5_000;

    fn gw(kind: NetKind, dhcp: bool) -> Gateway {
        Gateway::new(
            &NetworkDef::new("t", kind, "10.0.2.0/24", dhcp),
            Ipv4Addr::LOCALHOST,
        )
        .unwrap()
    }

    fn dhcp_frame(mac: Mac, bootp: &[u8]) -> Vec<u8> {
        let udp = build_udp(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, bootp);
        build_ip_frame(
            BROADCAST_MAC,
            mac,
            1,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            PROTO_UDP,
            &udp,
        )
    }

    #[test]
    fn nom_reserve_jamais_pris_par_un_invite() {
        let mut g = gw(NetKind::Shared, true);
        lease(&mut g, A, Some("wpad"));
        lease(&mut g, B, Some("kali"));
        assert!(View { gw: &g }.lookup("wpad").is_empty());
        assert_eq!(View { gw: &g }.lookup("kali").len(), 1);
    }

    /// DISCOVER puis REQUEST : adresse obtenue.
    fn lease(g: &mut Gateway, mac: Mac, host: Option<&str>) -> Ipv4Addr {
        g.handle_frame(&dhcp_frame(mac, &request(1, mac, 1, None, host)), NOW);
        let out = g.take_out();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][0..6], &mac, "unicast L2 vers le client");
        let offer = parse_udp(&parse_ip(&out[0]).unwrap()).unwrap().2.to_vec();
        assert_eq!(reply_kind(&offer), 2);
        let ip = yiaddr(&offer);
        g.handle_frame(&dhcp_frame(mac, &request(3, mac, 1, Some(ip), host)), NOW);
        let out = g.take_out();
        let ack = parse_udp(&parse_ip(&out[0]).unwrap()).unwrap().2.to_vec();
        assert_eq!(reply_kind(&ack), 5);
        ip
    }

    fn ask_dns(g: &mut Gateway, mac: Mac, ip: Ipv4Addr, name: &str, qtype: u16) -> Option<Vec<u8>> {
        let udp = build_udp(
            ip,
            Ipv4Addr::new(10, 0, 2, 3),
            5353,
            53,
            &query(name, qtype),
        );
        g.handle_frame(
            &build_ip_frame(
                g.mac(),
                mac,
                2,
                ip,
                Ipv4Addr::new(10, 0, 2, 3),
                PROTO_UDP,
                &udp,
            ),
            NOW,
        );
        let out = g.take_out();
        out.first()
            .map(|f| parse_udp(&parse_ip(f).unwrap()).unwrap().2.to_vec())
    }

    #[test]
    fn dhcp_dns_par_nom_de_vm_et_nom_d_hote() {
        let mut g = gw(NetKind::Internal, true);
        g.add_card(A, "Win Test", vec![]);
        g.add_card(B, "autre", vec![]);
        let ia = lease(&mut g, A, Some("DESKTOP-AAA"));
        let ib = lease(&mut g, B, None);
        assert_ne!(ia, ib);
        // Nom de VM (nettoyé) et nom d'hôte DHCP.
        let r = ask_dns(&mut g, B, ib, "win-test.ferrovisor", 1).unwrap();
        assert_eq!(summarize(&r).unwrap().1, vec![ia]);
        let r = ask_dns(&mut g, B, ib, "desktop-aaa.ferrovisor", 1).unwrap();
        assert_eq!(summarize(&r).unwrap().1, vec![ia]);
        // PTR.
        let o = ia.octets();
        let r = ask_dns(
            &mut g,
            B,
            ib,
            &format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0]),
            12,
        )
        .unwrap();
        assert_eq!(
            summarize(&r).unwrap().2,
            vec!["win-test.ferrovisor".to_string()]
        );
        // Inconnu local : NXDOMAIN ; Internet absent : REFUSED, jamais de silence.
        assert_eq!(
            summarize(&ask_dns(&mut g, B, ib, "nope.ferrovisor", 1).unwrap())
                .unwrap()
                .0,
            3
        );
        assert_eq!(
            summarize(&ask_dns(&mut g, B, ib, "example.com", 1).unwrap())
                .unwrap()
                .0,
            5
        );
        assert_eq!(g.resolve("autre", NOW), vec![ib]);
    }

    #[test]
    fn arp_et_ping_sans_nat() {
        let mut g = gw(NetKind::Isolated, true);
        let mut a = Vec::new();
        a.extend_from_slice(&BROADCAST_MAC);
        a.extend_from_slice(&A);
        a.extend_from_slice(&ETH_ARP.to_be_bytes());
        a.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        a.extend_from_slice(&A);
        a.extend_from_slice(&[10, 0, 2, 100]);
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&[10, 0, 2, 2]);
        g.handle_frame(&a, NOW);
        let out = g.take_out();
        assert_eq!(&out[0][22..28], &g.mac());
        // Ping de la passerelle : réponse ; ping d'Internet : silence (aucune sortie).
        let mut icmp = vec![8u8, 0, 0, 0, 0, 1, 0, 1, 1, 2];
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let gmac = g.mac();
        let ping = |dst: Ipv4Addr| {
            build_ip_frame(
                gmac,
                A,
                3,
                Ipv4Addr::new(10, 0, 2, 100),
                dst,
                PROTO_ICMP,
                &icmp,
            )
        };
        g.handle_frame(&ping(Ipv4Addr::new(10, 0, 2, 2)), NOW);
        let out = g.take_out();
        let p = parse_ip(&out[0]).unwrap();
        assert_eq!((p.payload[0], checksum(p.payload)), (0, 0));
        g.handle_frame(&ping(Ipv4Addr::new(1, 1, 1, 1)), NOW);
        assert!(g.take_out().is_empty());
        // TCP vers Internet : aucun NAT, rien ne part.
        let syn = crate::testkit::tcp_seg(5000, 443, 1, 0, crate::nat::F_SYN, &[]);
        g.handle_frame(
            &build_ip_frame(
                g.mac(),
                A,
                4,
                Ipv4Addr::new(10, 0, 2, 100),
                Ipv4Addr::new(1, 1, 1, 1),
                PROTO_TCP,
                &syn,
            ),
            NOW,
        );
        assert!(g.take_out().is_empty());
    }

    #[test]
    fn reseau_partage_arp_smb_et_dns_relaye() {
        let mut g = gw(NetKind::Shared, true);
        let mut a = Vec::new();
        a.extend_from_slice(&BROADCAST_MAC);
        a.extend_from_slice(&A);
        a.extend_from_slice(&ETH_ARP.to_be_bytes());
        a.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        a.extend_from_slice(&A);
        a.extend_from_slice(&[10, 0, 2, 100]);
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&[10, 0, 2, 4]);
        g.handle_frame(&a, NOW);
        assert_eq!(
            &g.take_out()[0][28..32],
            &[10, 0, 2, 4],
            "10.0.2.4 (Samba) répond"
        );
        // Un DNS non local part vers le NAT (aucune réponse immédiate ici).
        g.add_card(A, "vm", vec![]);
        let ia = lease(&mut g, A, None);
        assert!(ask_dns(&mut g, A, ia, "example.com", 1).is_none());
        assert_eq!(g.active_leases(NOW).len(), 1);
        assert!(g.leases_dirty());
    }

    #[test]
    fn le_nom_de_vm_prime_sur_le_nom_d_hote() {
        let mut g = gw(NetKind::Internal, true);
        g.add_card(A, "nas", vec![]);
        g.add_card(B, "intrus", vec![]);
        let ib = lease(&mut g, B, Some("nas"));
        // « nas » n'a pas encore de bail : le nom d'hôte de l'autre VM reste ignoré.
        assert!(g.resolve("nas", NOW).is_empty());
        assert_eq!(View { gw: &g }.reverse(ib).as_deref(), Some("intrus"));
        let ia = lease(&mut g, A, None);
        assert_eq!(g.resolve("nas", NOW), vec![ia]);
    }

    #[test]
    fn dhcp_chaddr_different_de_la_mac_source_ignore() {
        let mut g = gw(NetKind::Internal, true);
        g.handle_frame(&dhcp_frame(B, &request(1, A, 1, None, None)), NOW);
        assert!(g.take_out().is_empty());
    }
}
