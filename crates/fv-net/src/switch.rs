//! Commutateur Ethernet L2 : apprentissage des adresses MAC, diffusion, inondation des
//! destinations inconnues. Logique pure : renvoie la liste des destinataires.

use std::collections::{HashMap, HashSet};

use crate::pkt::{eth_dst, eth_src, is_multicast, Mac};

pub type PortId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Node {
    Port(PortId),
    /// La passerelle du réseau (DHCP, DNS, NAT), si le réseau en a une.
    Gateway,
}

/// Durée de vie d'une entrée apprise (secondes).
pub const AGING_SECS: u64 = 300;

#[derive(Default)]
pub struct Switch {
    ports: HashSet<PortId>,
    gateway: Option<Mac>,
    /// MAC -> (nœud, dernière vue, statique).
    table: HashMap<Mac, (Node, u64, bool)>,
}

impl Switch {
    pub fn new(gateway: Option<Mac>) -> Self {
        Self {
            gateway,
            ..Self::default()
        }
    }

    pub fn add_port(&mut self, p: PortId, mac: Option<Mac>) {
        self.ports.insert(p);
        if let Some(m) = mac {
            self.table.insert(m, (Node::Port(p), 0, true));
        }
    }

    pub fn remove_port(&mut self, p: PortId) {
        self.ports.remove(&p);
        self.table.retain(|_, (n, _, _)| *n != Node::Port(p));
    }

    pub fn ports(&self) -> impl Iterator<Item = PortId> + '_ {
        self.ports.iter().copied()
    }

    /// Port derrière lequel la MAC a été vue.
    pub fn lookup(&self, mac: &Mac) -> Option<Node> {
        self.table.get(mac).map(|e| e.0)
    }

    fn flood(&self, from: Node, with_gateway: bool) -> Vec<Node> {
        let mut v: Vec<Node> = self
            .ports
            .iter()
            .map(|p| Node::Port(*p))
            .filter(|n| *n != from)
            .collect();
        v.sort_by_key(|n| match n {
            Node::Port(p) => *p,
            Node::Gateway => u64::MAX,
        });
        if with_gateway && self.gateway.is_some() && from != Node::Gateway {
            v.push(Node::Gateway);
        }
        v
    }

    /// Destinataires d'une trame reçue de `from`.
    pub fn forward(&mut self, from: Node, frame: &[u8], now: u64) -> Vec<Node> {
        let (Some(dst), Some(src)) = (eth_dst(frame), eth_src(frame)) else {
            return vec![];
        };
        // Apprentissage (jamais de l'adresse de la passerelle, ni de multicast).
        if let Node::Port(_) = from {
            if !is_multicast(&src) && Some(src) != self.gateway {
                match self.table.get_mut(&src) {
                    Some(e) if e.2 => {}
                    Some(e) => *e = (from, now, false),
                    None => {
                        self.table.insert(src, (from, now, false));
                    }
                }
            }
        }
        self.table
            .retain(|_, (_, seen, st)| *st || now.saturating_sub(*seen) <= AGING_SECS);
        if is_multicast(&dst) {
            return self.flood(from, true);
        }
        if Some(dst) == self.gateway {
            return if from == Node::Gateway {
                vec![]
            } else {
                vec![Node::Gateway]
            };
        }
        match self.table.get(&dst) {
            Some((n, _, _)) if *n == from => vec![],
            Some((n, _, _)) => vec![*n],
            None => self.flood(from, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(dst: Mac, src: Mac) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&dst);
        f.extend_from_slice(&src);
        f.extend_from_slice(&[8, 0, 0, 0]);
        f
    }

    const A: Mac = [0x52, 0x54, 0, 0, 0, 1];
    const B: Mac = [0x52, 0x54, 0, 0, 0, 2];
    const C: Mac = [0x52, 0x54, 0, 0, 0, 3];
    const GW: Mac = [0x52, 0x55, 10, 0, 2, 2];

    #[test]
    fn apprentissage_puis_commutation() {
        let mut s = Switch::new(None);
        for p in 1..=3 {
            s.add_port(p, None);
        }
        // Destination inconnue : inondation sauf l'émetteur.
        assert_eq!(
            s.forward(Node::Port(1), &frame(B, A), 0),
            vec![Node::Port(2), Node::Port(3)]
        );
        // B répond : A est appris, la trame ne va qu'au port 1.
        assert_eq!(
            s.forward(Node::Port(2), &frame(A, B), 1),
            vec![Node::Port(1)]
        );
        // Maintenant B est connu : plus d'inondation.
        assert_eq!(
            s.forward(Node::Port(1), &frame(B, A), 2),
            vec![Node::Port(2)]
        );
        assert_eq!(s.lookup(&B), Some(Node::Port(2)));
    }

    #[test]
    fn diffusion_et_passerelle() {
        let mut s = Switch::new(Some(GW));
        s.add_port(1, Some(A));
        s.add_port(2, Some(B));
        let r = s.forward(Node::Port(1), &frame([0xff; 6], A), 0);
        assert_eq!(r, vec![Node::Port(2), Node::Gateway]);
        assert_eq!(
            s.forward(Node::Port(1), &frame(GW, A), 0),
            vec![Node::Gateway]
        );
        // La passerelle diffuse : tous les ports.
        assert_eq!(
            s.forward(Node::Gateway, &frame([0xff; 6], GW), 0),
            vec![Node::Port(1), Node::Port(2)]
        );
        // Elle répond à A : seulement A.
        assert_eq!(
            s.forward(Node::Gateway, &frame(A, GW), 0),
            vec![Node::Port(1)]
        );
    }

    #[test]
    fn pas_d_usurpation_de_mac_statique_ni_de_passerelle() {
        let mut s = Switch::new(Some(GW));
        s.add_port(1, Some(A));
        s.add_port(2, Some(B));
        // Le port 2 prétend être A et la passerelle : rien n'est réappris.
        s.forward(Node::Port(2), &frame(C, A), 0);
        s.forward(Node::Port(2), &frame(C, GW), 0);
        assert_eq!(s.lookup(&A), Some(Node::Port(1)));
        assert_eq!(s.lookup(&GW), None);
    }

    #[test]
    fn vieillissement_et_retrait() {
        let mut s = Switch::new(None);
        s.add_port(1, None);
        s.add_port(2, None);
        s.forward(Node::Port(1), &frame(B, A), 0);
        assert_eq!(s.lookup(&A), Some(Node::Port(1)));
        s.forward(Node::Port(2), &frame(C, B), AGING_SECS + 10);
        assert_eq!(s.lookup(&A), None, "entrée vieillie");
        s.remove_port(2);
        assert_eq!(s.lookup(&B), None);
        // Trame envoyée au port d'origine : abandonnée.
        s.forward(Node::Port(1), &frame(A, A), AGING_SECS + 11);
        assert!(s
            .forward(Node::Port(1), &frame(A, B), AGING_SECS + 12)
            .is_empty());
    }

    #[test]
    fn deux_commutateurs_sont_isoles() {
        let mut s1 = Switch::new(None);
        let mut s2 = Switch::new(None);
        s1.add_port(1, Some(A));
        s2.add_port(1, Some(B));
        // Une diffusion dans un réseau n'a aucun destinataire dans l'autre.
        assert!(s1
            .forward(Node::Port(1), &frame([0xff; 6], A), 0)
            .is_empty());
        assert!(s2
            .forward(Node::Port(1), &frame([0xff; 6], B), 0)
            .is_empty());
        assert_eq!(s1.lookup(&B), None);
    }
}
