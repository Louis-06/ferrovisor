//! Règles des actions de l'éditeur de topologie (étape 15g, descendues de Swift à l'étape 19h,
//! lot 2) : ce qui est permis, refusé, et pourquoi. Fonctions pures.

use fv_backend::VmState;
use fv_net::def::NetKind;

use super::network::{can_add_nic, delete_block, needs_helper, template_title, DEFAULT_NETWORK};
use super::topology::{Net, Nic, Node, Tunnel, Vm};
use super::tunnel::title as tunnel_title;

/// Permis (avec des notes : ce que l'utilisateur doit savoir avant ou après) ou refusé (une
/// phrase claire).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub allowed: bool,
    pub refusal: Option<String>,
    pub notes: Vec<String>,
}

impl Verdict {
    pub fn allowed(notes: Vec<String>) -> Self {
        Self {
            allowed: true,
            refusal: None,
            notes,
        }
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            allowed: false,
            refusal: Some(message.into()),
            notes: vec![],
        }
    }

    /// Notes d'un verdict autorisé, une par ligne.
    pub fn notes_text(&self) -> String {
        self.notes.join("\n")
    }
}

/// Ce que fait un lâcher de lien sur un nœud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDrop {
    Move {
        vm: String,
        index: u32,
        to: String,
    },
    Add {
        vm: String,
        to: String,
    },
    /// Rien à faire (lâché dans le vide, sur le même réseau).
    Nothing,
    Refused(String),
}

fn has_tunnel<'a>(tunnels: &'a [Tunnel], vm: &str, index: Option<u32>) -> Option<&'a Tunnel> {
    tunnels
        .iter()
        .find(|t| t.vm == vm && index.map_or(true, |i| t.nic == i))
}

fn tunnel_name(t: &Tunnel) -> String {
    tunnel_title(&t.kind, t.hostname.as_deref(), t.mode.as_deref())
}

fn stop_block(vm: &Vm, what: &str) -> Option<String> {
    match &vm.state {
        VmState::Stopped => None,
        VmState::Running | VmState::Starting => Some(format!(
            "« {} » est en marche : arrêtez-la pour {what}. Le réseau d'une carte ne change pas à chaud.",
            vm.name
        )),
        VmState::Stopping => Some(format!(
            "« {} » est en train de s'arrêter : réessayez dans un instant.",
            vm.name
        )),
        VmState::Error(_) => Some(format!(
            "« {} » est en erreur : arrêtez-la ou réparez-la avant de {what}.",
            vm.name
        )),
    }
}

const HELPER_MISSING: &str =
    "L'assistant réseau n'est pas installé : ce réseau ne fonctionnera qu'après son installation.";

/// Brancher la carte `nic` de la VM sur le réseau `target`.
pub fn move_nic(
    vm: &Vm,
    nic: &Nic,
    target: &str,
    networks: &[Net],
    tunnels: &[Tunnel],
    helper_ready: bool,
) -> Verdict {
    if let Some(b) = stop_block(vm, "déplacer sa carte") {
        return Verdict::refused(b);
    }
    let Some(dest) = networks.iter().find(|n| n.name == target) else {
        return Verdict::refused(format!("Le réseau « {target} » n'existe pas."));
    };
    if nic.network == target {
        return Verdict::refused(format!(
            "La carte {} est déjà sur « {target} ».",
            nic.index + 1
        ));
    }
    if let Some(t) = has_tunnel(tunnels, &vm.name, Some(nic.index)) {
        return Verdict::refused(format!(
            "La carte {} porte le tunnel « {} » : supprimez-le d'abord (il est lié à ce réseau).",
            nic.index + 1,
            tunnel_name(t)
        ));
    }
    let mut notes = vec![format!(
        "Son adresse IP changera (nouvelle adresse du réseau « {target} »)."
    )];
    if nic.egress.mode != "default" && dest.kind != NetKind::Shared {
        notes.push(
            "La sortie imposée (VPN ou proxy) sera retirée : elle n'existe que sur les réseaux Partagés."
                .into(),
        );
    }
    if needs_helper(dest.kind) && !helper_ready {
        notes.push(HELPER_MISSING.into());
    }
    if needs_helper(dest.kind)
        && ["internet_only", "local_blocked"]
            .contains(&nic.firewall_template.as_deref().unwrap_or(""))
    {
        notes.push(format!(
            "Le modèle de pare-feu « {} » n'existe pas sur ce type de réseau : vérifiez le pare-feu de la carte.",
            template_title(nic.firewall_template.as_deref())
        ));
    }
    Verdict::allowed(notes)
}

/// Ajouter une carte à la VM, branchée sur `target`.
pub fn add_nic(
    vm: &Vm,
    nics: &[Nic],
    target: &str,
    networks: &[Net],
    helper_ready: bool,
) -> Verdict {
    if let Some(b) = stop_block(vm, "ajouter une carte") {
        return Verdict::refused(b);
    }
    let Some(dest) = networks.iter().find(|n| n.name == target) else {
        return Verdict::refused(format!("Le réseau « {target} » n'existe pas."));
    };
    if !can_add_nic(nics.len() as u32) {
        return Verdict::refused("Une VM a 4 cartes au plus.");
    }
    let mut notes = vec![];
    if nics.is_empty() {
        notes.push(format!(
            "« {} » utilise le réseau historique : elle passe d'abord sur « {DEFAULT_NETWORK} » (son adresse IP changera), puis reçoit cette seconde carte.",
            vm.name
        ));
    }
    if needs_helper(dest.kind) && !helper_ready {
        notes.push(HELPER_MISSING.into());
    }
    Verdict::allowed(notes)
}

/// Retirer une carte (jamais la dernière).
pub fn remove_nic(vm: &Vm, nics: &[Nic], nic: &Nic, tunnels: &[Tunnel]) -> Verdict {
    if let Some(b) = stop_block(vm, "retirer une carte") {
        return Verdict::refused(b);
    }
    if nics.len() < 2 {
        return Verdict::refused(
            "Une VM garde au moins une carte (utilisez un autre réseau pour la déplacer).",
        );
    }
    if let Some(t) = has_tunnel(tunnels, &vm.name, Some(nic.index)) {
        return Verdict::refused(format!(
            "La carte {} porte le tunnel « {} » : supprimez-le d'abord.",
            nic.index + 1,
            tunnel_name(t)
        ));
    }
    Verdict::allowed(vec![format!(
        "La carte {} et son adresse sur « {} » sont retirées.",
        nic.index + 1,
        nic.network
    )])
}

/// Couper ou rebrancher le câble : permis à chaud (VM arrêtée ou en marche), pas sur un réseau
/// historique.
pub fn toggle_cable(vm: &Vm, nic: Option<&Nic>) -> Verdict {
    if nic.is_none() {
        return Verdict::refused(
            "Cette VM utilise le réseau historique : ajoutez-lui d'abord une carte.",
        );
    }
    match vm.state {
        VmState::Stopping => {
            Verdict::refused(format!("« {} » est en train de s'arrêter.", vm.name))
        }
        _ => Verdict::allowed(vec![]),
    }
}

/// Supprimer un réseau.
pub fn delete_network(name: &str, used_by: &[String]) -> Verdict {
    if let Some(b) = delete_block(name, used_by) {
        return Verdict::refused(b);
    }
    Verdict::allowed(vec![format!(
        "Les baux et réservations DHCP de « {name} » sont supprimés (aucune VM n'y est branchée)."
    )])
}

/// Capture, statistiques : exigent au moins une carte Ferrovisor.
pub fn inspect(nics: &[Nic]) -> Verdict {
    if nics.is_empty() {
        Verdict::refused(
            "Cette VM utilise le réseau historique : pas de capture ni de statistiques.",
        )
    } else {
        Verdict::allowed(vec![])
    }
}

/// Interprète le lâcher d'un lien tiré depuis une VM. `existing` : la carte déplacée (lien
/// existant) ; `None` : on ajoute une carte. `drop_node` : nœud sous le pointeur.
pub fn drop_action(
    vm: &Vm,
    nics: &[Nic],
    existing: Option<u32>,
    drop_node: Option<&Node>,
    networks: &[Net],
    tunnels: &[Tunnel],
    helper_ready: bool,
) -> (LinkDrop, Verdict) {
    let Some(node) = drop_node else {
        return (LinkDrop::Nothing, Verdict::allowed(vec![]));
    };
    if node.kind != super::topology::Kind::Network {
        let msg = format!(
            "Une carte se branche sur un réseau : lâchez le lien sur un réseau, pas sur « {} ».",
            node.title
        );
        return (LinkDrop::Refused(msg.clone()), Verdict::refused(msg));
    }
    let target = node.title.as_str();
    if let Some((idx, nic)) =
        existing.and_then(|idx| nics.iter().find(|n| n.index == idx).map(|n| (idx, n)))
    {
        if nic.network == target {
            return (LinkDrop::Nothing, Verdict::allowed(vec![]));
        }
        let v = move_nic(vm, nic, target, networks, tunnels, helper_ready);
        if let Some(r) = &v.refusal {
            return (LinkDrop::Refused(r.clone()), v);
        }
        return (
            LinkDrop::Move {
                vm: vm.name.clone(),
                index: idx,
                to: target.into(),
            },
            v,
        );
    }
    let v = add_nic(vm, nics, target, networks, helper_ready);
    if let Some(r) = &v.refusal {
        return (LinkDrop::Refused(r.clone()), v);
    }
    (
        LinkDrop::Add {
            vm: vm.name.clone(),
            to: target.into(),
        },
        v,
    )
}

// ------------------------------------------------------------------ Textes de confirmation et de résultat

pub fn move_done(vm: &str, nic: &Nic, target: &str) -> String {
    format!(
        "Carte {} de « {vm} » branchée sur « {target} » (elle était sur « {} »).",
        nic.index + 1,
        nic.network
    )
}

pub fn add_done(vm: &str, target: &str) -> String {
    format!("Nouvelle carte de « {vm} » branchée sur « {target} ».")
}

pub fn remove_confirm_title(vm: &str, nic: &Nic) -> String {
    format!("Retirer la carte {} de « {vm} » ?", nic.index + 1)
}

pub fn delete_network_confirm_title(name: &str) -> String {
    format!("Supprimer le réseau « {name} » ?")
}

#[cfg(test)]
mod tests {
    use super::super::topology::fixtures::*;
    use super::super::topology::{build, Input, Kind};
    use super::*;

    fn nets() -> Vec<Net> {
        vec![
            shared("partage"),
            net("lab", NetKind::Internal, None),
            net("hote", NetKind::HostOnly, None),
            net("pont", NetKind::Bridge, Some("en0")),
        ]
    }

    fn web(s: VmState) -> Vm {
        vm("web", s)
    }

    fn refusal(v: &Verdict) -> &str {
        v.refusal.as_deref().unwrap_or("")
    }

    fn has(v: &Verdict, s: &str) -> bool {
        v.notes.iter().any(|n| n.contains(s))
    }

    #[test]
    fn deplacer_vm_arretee() {
        let v = move_nic(
            &web(VmState::Stopped),
            &nic(0, "partage"),
            "hote",
            &nets(),
            &[],
            true,
        );
        assert!(v.allowed);
        assert!(has(&v, "adresse IP changera"));
        assert!(!has(&v, "assistant"));
    }

    #[test]
    fn deplacer_vm_en_marche_refuse() {
        for s in [VmState::Running, VmState::Starting] {
            let v = move_nic(&web(s), &nic(0, "partage"), "lab", &nets(), &[], true);
            assert!(refusal(&v).contains("« web » est en marche : arrêtez-la"));
            assert!(refusal(&v).contains("pas à chaud"));
        }
        let r = |s| move_nic(&web(s), &nic(0, "partage"), "lab", &nets(), &[], true);
        assert!(refusal(&r(VmState::Stopping)).contains("s'arrêter"));
        assert!(refusal(&r(VmState::Error("x".into()))).contains("erreur"));
    }

    #[test]
    fn autres_refus_de_deplacement() {
        let stopped = web(VmState::Stopped);
        let same = move_nic(&stopped, &nic(0, "lab"), "lab", &nets(), &[], true);
        assert_eq!(
            same.refusal.as_deref(),
            Some("La carte 1 est déjà sur « lab ».")
        );
        let unknown = move_nic(&stopped, &nic(0, "lab"), "zz", &nets(), &[], true);
        assert!(refusal(&unknown).contains("n'existe pas"));
        let tun = move_nic(
            &stopped,
            &nic(0, "partage"),
            "lab",
            &nets(),
            &[tunnel("web", 0, "t1", true, "connected")],
            true,
        );
        assert!(refusal(&tun).contains("supprimez-le d'abord"));
        // Un tunnel sur une autre carte, ou d'une autre VM, ne bloque pas.
        let others = [
            tunnel("web", 0, "t1", true, "connected"),
            tunnel("autre", 1, "t2", true, "connected"),
        ];
        assert!(move_nic(&stopped, &nic(1, "lab"), "partage", &nets(), &others, true).allowed);
    }

    #[test]
    fn notes_assistant_et_sortie() {
        let n = Nic {
            firewall_template: Some("internet_only".into()),
            egress: egress("socks5", "127.0.0.1", 1080),
            ..nic(0, "partage")
        };
        let v = move_nic(&web(VmState::Stopped), &n, "pont", &nets(), &[], false);
        assert!(v.allowed);
        assert!(has(&v, "sortie imposée"));
        assert!(has(&v, "assistant réseau n'est pas installé"));
        assert!(has(&v, "pare-feu"));
        // Vers un autre réseau partagé, la sortie imposée est conservée (aucune note).
        let mut nets2 = nets();
        nets2.push(shared("partage2"));
        let keep = move_nic(&web(VmState::Stopped), &n, "partage2", &nets2, &[], true);
        assert!(!has(&keep, "sortie imposée"));
    }

    #[test]
    fn ajouter_une_carte() {
        let stopped = web(VmState::Stopped);
        let one = [nic(0, "partage")];
        assert!(add_nic(&stopped, &one, "lab", &nets(), true).allowed);
        assert!(add_nic(&web(VmState::Running), &one, "lab", &nets(), true)
            .refusal
            .is_some());
        let four: Vec<Nic> = (0..4).map(|i| nic(i, "partage")).collect();
        assert_eq!(
            add_nic(&stopped, &four, "lab", &nets(), true)
                .refusal
                .as_deref(),
            Some("Une VM a 4 cartes au plus.")
        );
        let legacy = add_nic(&stopped, &[], "lab", &nets(), true);
        assert!(legacy.allowed && legacy.notes[0].contains("réseau historique"));
        assert!(add_nic(&stopped, &[], "zz", &nets(), true)
            .refusal
            .is_some());
    }

    #[test]
    fn retirer_une_carte() {
        let stopped = web(VmState::Stopped);
        let two = [nic(0, "partage"), nic(1, "lab")];
        assert!(remove_nic(&stopped, &two, &two[1], &[]).allowed);
        assert!(
            refusal(&remove_nic(&stopped, &two[..1], &two[0], &[])).contains("au moins une carte")
        );
        assert!(remove_nic(&web(VmState::Running), &two, &two[1], &[])
            .refusal
            .is_some());
        let t = [tunnel("web", 0, "t1", true, "connected")];
        assert!(refusal(&remove_nic(&stopped, &two, &two[0], &t)).contains("tunnel"));
    }

    #[test]
    fn cable_a_chaud() {
        let n = nic(0, "partage");
        assert!(toggle_cable(&web(VmState::Running), Some(&n)).allowed);
        assert!(toggle_cable(&web(VmState::Stopped), Some(&n)).allowed);
        assert!(toggle_cable(&web(VmState::Stopping), Some(&n))
            .refusal
            .is_some());
        assert!(refusal(&toggle_cable(&web(VmState::Running), None)).contains("historique"));
    }

    #[test]
    fn supprimer_reseau_et_inspecter() {
        assert!(refusal(&delete_network("partage", &[])).contains("par défaut"));
        assert_eq!(
            delete_network("lab", &["web".into()]).refusal.as_deref(),
            Some("Utilisé par : web.")
        );
        assert!(delete_network("lab", &[]).allowed);
        assert!(inspect(&[]).refusal.is_some() && inspect(&[nic(0, "partage")]).allowed);
    }

    #[test]
    fn lacher_d_un_lien() {
        let input = Input {
            networks: nets(),
            vms: vec![web(VmState::Stopped)],
            nics: map(vec![("web", vec![nic(0, "partage")])]),
            ..Input::default()
        };
        let g = build(&input);
        let lab = g.node("net:lab");
        let nics = [nic(0, "partage")];
        let drop = |s: VmState, existing: Option<u32>, node: Option<&Node>| {
            drop_action(&web(s), &nics, existing, node, &nets(), &[], true)
        };
        // Déplacement.
        let m = drop(VmState::Stopped, Some(0), lab);
        assert_eq!(
            m.0,
            LinkDrop::Move {
                vm: "web".into(),
                index: 0,
                to: "lab".into()
            }
        );
        assert!(m.1.allowed);
        // Ajout.
        let a = drop(VmState::Stopped, None, lab);
        assert_eq!(
            a.0,
            LinkDrop::Add {
                vm: "web".into(),
                to: "lab".into()
            }
        );
        // VM en marche : refus clair, rien n'est fait.
        match drop(VmState::Running, Some(0), lab).0 {
            LinkDrop::Refused(msg) => assert!(msg.contains("arrêtez-la")),
            d => panic!("refus attendu : {d:?}"),
        }
        // Lâché dans le vide ou sur le même réseau : rien.
        assert_eq!(drop(VmState::Stopped, Some(0), None).0, LinkDrop::Nothing);
        assert_eq!(
            drop(VmState::Stopped, Some(0), g.node("net:partage")).0,
            LinkDrop::Nothing
        );
        // Lâché sur une VM ou Internet : refus explicite.
        let internet = g.node("internet");
        assert_eq!(internet.map(|n| n.kind), Some(Kind::Internet));
        match drop(VmState::Stopped, Some(0), internet).0 {
            LinkDrop::Refused(msg) => assert!(msg.contains("sur un réseau")),
            d => panic!("refus attendu : {d:?}"),
        }
    }

    #[test]
    fn textes() {
        assert_eq!(
            move_done("web", &nic(0, "partage"), "hote"),
            "Carte 1 de « web » branchée sur « hote » (elle était sur « partage »)."
        );
        assert_eq!(
            add_done("web", "lab"),
            "Nouvelle carte de « web » branchée sur « lab »."
        );
        assert_eq!(
            remove_confirm_title("web", &nic(1, "lab")),
            "Retirer la carte 2 de « web » ?"
        );
        assert_eq!(
            delete_network_confirm_title("lab"),
            "Supprimer le réseau « lab » ?"
        );
        assert_eq!(
            Verdict::allowed(vec!["a".into(), "b".into()]).notes_text(),
            "a\nb"
        );
    }
}
