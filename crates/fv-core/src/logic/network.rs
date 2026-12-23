//! Textes et règles de la section « Réseau » d'une VM et de la fenêtre « Réseaux » (étapes 15a à
//! 15e). Descendu de Swift (`NetworkLogic`, `NetworkLogic15b/d`, `NetHelperLogic`, étape 19h
//! lot 1). Les identifiants de modèles de pare-feu et de profils de lien, les règles de ports et
//! de réseaux viennent de `fv-net` (le cœur) : une seule source.

use std::cmp::Ordering;

use fv_net::def::NetKind;
use fv_net::shaping::{profile_label, DirShape};

use super::text::{bytes_text, parse_u16, percent_text, plural, rate_text, trim_blank};

/// Nom du réseau par défaut des nouvelles VM : toujours présent, jamais supprimable.
pub const DEFAULT_NETWORK: &str = "partage";

pub fn kind_title(kind: NetKind) -> &'static str {
    match kind {
        NetKind::Shared => "Partagé (NAT)",
        NetKind::Internal => "Interne",
        NetKind::Isolated => "Isolé",
        NetKind::Bridge => "Pont",
        NetKind::HostOnly => "Hôte seul",
    }
}

pub fn kind_explanation(kind: NetKind) -> &'static str {
    match kind {
        NetKind::Shared => "Internet par le Mac (NAT), DHCP et DNS ; les VM se voient entre elles.",
        NetKind::Internal => "Les VM se voient entre elles, sans Internet ; DHCP et DNS.",
        NetKind::Isolated => "Les VM se voient entre elles seulement ; DHCP au choix, pas de DNS vers l'extérieur.",
        NetKind::Bridge => "Les VM sont sur le réseau réel d'une interface du Mac (Wi-Fi, Ethernet, Ethernet USB) et en reçoivent leur adresse. Pas de DHCP ni de NAT de Ferrovisor ; pare-feu, qualité du lien, statistiques et capture s'appliquent. Exige l'assistant réseau.",
        NetKind::HostOnly => "Une vraie interface côté Mac : le Mac joint les VM directement, sans Internet. DHCP de vmnet. Exige l'assistant réseau.",
    }
}

/// Ligne de la liste des réseaux : « Partagé (NAT) · 10.0.2.0/24 · DHCP ».
pub fn summary(kind: NetKind, subnet: &str, dhcp: bool, interface: Option<&str>) -> String {
    let title = kind_title(kind);
    match kind {
        NetKind::Bridge => format!("{title} · sur {}", interface.unwrap_or("?")),
        NetKind::HostOnly => format!(
            "{title} · {} · DHCP de vmnet",
            if subnet.is_empty() {
                "sous-réseau choisi par vmnet"
            } else {
                subnet
            }
        ),
        _ => format!(
            "{title} · {subnet} · {}",
            if dhcp { "DHCP" } else { "sans DHCP" }
        ),
    }
}

/// Raison pour laquelle le réseau ne peut pas être supprimé ; `None` : possible.
pub fn delete_block(name: &str, used_by: &[String]) -> Option<String> {
    if name == DEFAULT_NETWORK {
        return Some(format!(
            "Le réseau « {DEFAULT_NETWORK} » est le réseau par défaut : il ne se supprime pas."
        ));
    }
    if !used_by.is_empty() {
        return Some(format!("Utilisé par : {}.", used_by.join(", ")));
    }
    None
}

/// Validation du nom d'un nouveau réseau (étiquette DNS : lettres, chiffres, tirets) ; renvoie
/// la raison du refus, `None` si le nom convient.
pub fn name_problem(name: &str, existing: &[String]) -> Option<String> {
    let n = trim_blank(name);
    if n.is_empty() {
        return Some("Donnez un nom au réseau.".into());
    }
    if n.chars().count() > 32 {
        return Some("Nom trop long (32 caractères au plus).".into());
    }
    // Même règle que le cœur à la création du réseau (`fv-net`).
    if fv_net::def::validate_net_name(n).is_err() {
        return Some("Lettres sans accent, chiffres, « - » et « _ » seulement.".into());
    }
    let lower = n.to_lowercase();
    if existing.iter().any(|e| e.to_lowercase() == lower) {
        return Some("Ce nom existe déjà.".into());
    }
    None
}

/// Nom proposé pour un nouveau réseau : « reseau », « reseau-2 », …
pub fn suggest_name(existing: &[String]) -> String {
    let used: Vec<String> = existing.iter().map(|e| e.to_lowercase()).collect();
    if !used.iter().any(|u| u == "reseau") {
        return "reseau".into();
    }
    let mut i = 2;
    while used.iter().any(|u| *u == format!("reseau-{i}")) {
        i += 1;
    }
    format!("reseau-{i}")
}

/// Réseaux proposés dans le menu d'une carte : tous ; le réseau actuel en premier s'il a disparu
/// (VM configurée sur un réseau supprimé à la main), pour que le menu reste cohérent.
pub fn menu_choices(networks: &[String], current: &str) -> Vec<String> {
    let mut names = networks.to_vec();
    if !names.iter().any(|n| n == current) {
        names.insert(0, current.to_string());
    }
    names
}

/// Texte d'une carte : « Carte 1 · partage · 10.0.2.101 ».
pub fn nic_text(index: u32, network: &str, ip: Option<&str>) -> String {
    format!(
        "Carte {} · {network} · {}",
        index + 1,
        ip.unwrap_or("adresse inconnue")
    )
}

/// Les cartes se modifient VM arrêtée seulement.
pub fn nic_edit_block(running: bool, stopped: bool) -> Option<&'static str> {
    if stopped && !running {
        None
    } else {
        Some("Arrêtez la VM pour modifier ses cartes réseau.")
    }
}

/// Une VM a au plus quatre cartes.
pub fn can_add_nic(count: u32) -> bool {
    count < 4
}

/// Message d'avertissement d'une VM encore en `mode: user` historique.
pub const LEGACY_NOTICE: &str = "Cette VM utilise le réseau historique (« user ») : rien n'a changé pour elle. Ajoutez une carte pour la passer sur les réseaux Ferrovisor (son adresse IP changera).";

/// Adresse affichée d'une carte : l'adresse du bail, « en attente d'adresse… » tant que la VM
/// tourne sans bail, « — » VM arrêtée.
pub fn ip_text(ip: Option<&str>, vm_active: bool) -> String {
    match ip {
        Some(i) if !i.is_empty() => i.to_string(),
        _ if vm_active => "en attente d'adresse…".into(),
        _ => "—".into(),
    }
}

/// Faut-il relire les cartes à ce tick (1 par seconde) ? Chaque seconde tant qu'une carte n'a pas
/// d'adresse (le bail arrive quelques secondes après le démarrage), toutes les 5 s sinon.
pub fn should_reload_nics(tick: i64, any_without_ip: bool, vm_active: bool) -> bool {
    if !vm_active {
        return false;
    }
    any_without_ip || tick % 5 == 0
}

/// Texte d'une ligne de bail : la VM propriétaire, sinon le nom annoncé, sinon « — ».
pub fn lease_owner(vm: Option<&str>, hostname: Option<&str>) -> String {
    vm.or(hostname).unwrap_or("—").to_string()
}

// ---------------------------------------------------------------- Pare-feu (15b)

/// Modèle de pare-feu proposé (identifiant du cœur, titre, explication).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallTemplate {
    pub id: String,
    pub title: String,
    pub detail: String,
}

/// Modèles proposés, dans l'ordre. Identifiants et titres : `fv_net::firewall::TEMPLATES`.
pub fn firewall_templates() -> Vec<FirewallTemplate> {
    fv_net::firewall::TEMPLATES
        .iter()
        .map(|(id, title)| FirewallTemplate {
            id: (*id).into(),
            title: (*title).into(),
            detail: match *id {
                "allow_all" => "Aucun filtrage (défaut).",
                "internet_only" => "Internet oui ; les autres VM, le réseau local du Mac et le Mac lui-même (hors DHCP, DNS et dossier partagé) bloqués.",
                "local_blocked" => "Internet et le Mac oui ; les autres VM et le réseau local bloqués.",
                _ => "Tout est bloqué, dans les deux sens (le câble reste branché).",
            }
            .into(),
        })
        .collect()
}

pub fn template_title(id: Option<&str>) -> String {
    let Some(id) = id else {
        return "Personnalisé".into();
    };
    fv_net::firewall::template_label(id)
        .unwrap_or(id)
        .to_string()
}

/// Titre du pare-feu d'une carte : modèle ou « Personnalisé (3 règles) ».
pub fn firewall_title(template: Option<&str>, rules: u32) -> String {
    if let Some(t) = template {
        if fv_net::firewall::template_label(t).is_some() {
            return template_title(Some(t));
        }
    }
    format!("Personnalisé ({rules} règle{})", plural(u64::from(rules)))
}

pub fn direction_title(d: &str) -> &'static str {
    if d == "in" {
        "Entrant"
    } else {
        "Sortant"
    }
}

pub fn action_title(a: &str) -> &'static str {
    if a == "block" {
        "Bloquer"
    } else {
        "Autoriser"
    }
}

pub fn proto_title(p: &str) -> String {
    if p == "any" {
        "Tous".into()
    } else {
        p.to_uppercase()
    }
}

/// « Sortant · Bloquer · TCP · 10.0.0.0/8 · ports 80,443 ».
pub fn rule_text(
    direction: &str,
    action: &str,
    proto: &str,
    net: Option<&str>,
    ports: Option<&str>,
) -> String {
    let mut parts = vec![
        direction_title(direction).to_string(),
        action_title(action).to_string(),
        proto_title(proto),
    ];
    if let Some(n) = net.filter(|n| !n.is_empty()) {
        parts.push(n.to_string());
    }
    if let Some(p) = ports.filter(|p| !p.is_empty()) {
        parts.push(format!("ports {p}"));
    }
    parts.join(" · ")
}

/// Compteur d'une règle : « 12 bloqués » ou « 3 autorisés ».
pub fn rule_hits_text(hits: u64, action: &str) -> String {
    if hits == 0 {
        return "—".into();
    }
    format!(
        "{hits} {}{}",
        if action == "block" {
            "bloqué"
        } else {
            "autorisé"
        },
        plural(hits)
    )
}

/// Valide les champs d'une nouvelle règle ; renvoie la raison du refus. Réseau et ports suivent
/// les analyseurs du cœur (`fv_net::firewall::parse_cidr` et `parse_ports`).
pub fn rule_problem(proto: &str, net: &str, ports: &str) -> Option<String> {
    let n = trim_blank(net);
    if !n.is_empty() && fv_net::firewall::parse_cidr(n).is_err() {
        return Some("Réseau invalide : « 10.0.0.0/8 » ou une adresse attendu.".into());
    }
    let p = trim_blank(ports);
    if !p.is_empty() {
        if proto == "icmp" {
            return Some("Les ports n'ont pas de sens pour ICMP.".into());
        }
        if fv_net::firewall::parse_ports(p).is_err() {
            return Some("Ports invalides : « 80 », « 80,443 » ou « 1000-2000 » attendu.".into());
        }
    }
    None
}

pub fn link_text(down: bool) -> &'static str {
    if down {
        "Câble débranché"
    } else {
        "Câble branché"
    }
}

pub fn cut_button_title(down: bool) -> &'static str {
    if down {
        "Rebrancher le câble"
    } else {
        "Couper le câble"
    }
}

pub const CUT_HELP: &str = "Débranche le câble virtuel : Windows voit « câble réseau débranché ». Fonctionne VM en marche et reste en place au redémarrage.";

pub const EXPOSE_WARNING: &str = "Écouter sur 0.0.0.0 rend ce port joignable depuis tout le réseau local du Mac (Wi-Fi, Ethernet), pas seulement depuis ce Mac. À éviter sauf besoin précis.";

pub const LEGACY_FORWARDS_NOTICE: &str = "Les redirections de ports ne concernent pas les VM en réseau historique (« user ») : passez la VM sur un réseau Ferrovisor.";

/// Seuls les réseaux Partagé et Interne acceptent des redirections.
pub fn supports_forwards(kind: NetKind) -> bool {
    matches!(kind, NetKind::Shared | NetKind::Internal)
}

/// « 127.0.0.1:8080 → web:80 (TCP) ».
pub fn forward_title(
    listen: &str,
    port: u16,
    target: &str,
    target_port: u16,
    proto: &str,
) -> String {
    format!(
        "{listen}:{port} → {target}:{target_port} ({})",
        proto.to_uppercase()
    )
}

/// État résumé d'une redirection pour la pastille de couleur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardHealth {
    Active,
    Waiting,
    Off,
    Problem,
}

pub fn forward_health(active: bool, has_target_ip: bool, message: &str) -> ForwardHealth {
    if active {
        return if has_target_ip {
            ForwardHealth::Active
        } else {
            ForwardHealth::Waiting
        };
    }
    if message.contains("déjà utilisé")
        || message.contains("impossible")
        || message.contains("privilèges")
    {
        return ForwardHealth::Problem;
    }
    ForwardHealth::Off
}

pub fn forward_usage(accepted: u64, active_conns: u32, bytes_in: u64, bytes_out: u64) -> String {
    if accepted == 0 && active_conns == 0 {
        return "aucune connexion".into();
    }
    format!(
        "{accepted} connexion{} · {active_conns} en cours · vers la VM {} · depuis la VM {}",
        plural(accepted),
        bytes_text(bytes_in),
        bytes_text(bytes_out)
    )
}

/// Valide le formulaire d'ajout d'une redirection ; renvoie la raison du refus. `existing` :
/// (port du Mac, protocole) des redirections déjà là.
pub fn forward_problem(
    port: &str,
    target: &str,
    target_port: &str,
    existing: &[(u16, String)],
    proto: &str,
) -> Option<String> {
    let Some(p) = parse_u16(trim_blank(port)).filter(|p| *p > 0) else {
        return Some("Port du Mac : un nombre de 1 à 65535.".into());
    };
    if trim_blank(target).is_empty() {
        return Some("Choisissez la VM (ou une adresse IPv4).".into());
    }
    if !parse_u16(trim_blank(target_port)).is_some_and(|t| t > 0) {
        return Some("Port de la VM : un nombre de 1 à 65535.".into());
    }
    if existing
        .iter()
        .any(|(ep, eproto)| *ep == p && eproto == proto)
    {
        return Some(format!(
            "Le port {p} ({}) du Mac est déjà redirigé.",
            proto.to_uppercase()
        ));
    }
    None
}

/// Valeurs de la courbe ramenées à 0…1 (le plus haut débit de la fenêtre = 1) ; une fenêtre
/// de moins de `count` points est complétée à gauche par des zéros.
pub fn sparkline(values: &[u64], count: usize) -> Vec<f64> {
    let tail = &values[values.len().saturating_sub(count)..];
    let mut padded = vec![0u64; count.saturating_sub(tail.len())];
    padded.extend_from_slice(tail);
    let top = padded.iter().copied().max().unwrap_or(0).max(1);
    padded.iter().map(|v| *v as f64 / top as f64).collect()
}

/// Pertes : « 0 » ou « 3 (pare-feu 2, câble 1) ».
pub fn drops_text(queue: u64, link: u64, firewall: u64) -> String {
    let total = queue + link + firewall;
    if total == 0 {
        return "0".into();
    }
    let mut parts = Vec::new();
    if firewall > 0 {
        parts.push(fv_i18n::tr(format!("pare-feu {firewall}")));
    }
    if link > 0 {
        parts.push(fv_i18n::tr(format!("câble {link}")));
    }
    if queue > 0 {
        parts.push(fv_i18n::tr(format!("file pleine {queue}")));
    }
    format!("{total} ({})", parts.join(", "))
}

/// « TCP 93.184.216.34:443 · ↑ 12 Kio ↓ 1,2 Mio ».
pub fn flow_text(tcp: bool, dst: &str, dst_port: u16, out_bytes: u64, in_bytes: u64) -> String {
    format!(
        "{} {dst}:{dst_port} · ↑ {} ↓ {}",
        if tcp { "TCP" } else { "UDP" },
        bytes_text(out_bytes),
        bytes_text(in_bytes)
    )
}

// ---------------------------------------------------------------- Qualité du lien (15d)

/// Profils proposés dans le menu, dans l'ordre (le dernier ouvre les réglages libres).
pub fn shape_profile_order() -> Vec<String> {
    fv_net::shaping::PROFILES
        .iter()
        .filter(|(id, _, _)| *id != "custom")
        .map(|(id, _, _)| (*id).to_string())
        .collect()
}

pub fn shape_profile_title(id: &str) -> &'static str {
    profile_label(id)
}

/// Libellé du menu : « Qualité du lien : 4G ».
pub fn shape_menu_title(profile: &str) -> String {
    format!("Qualité du lien : {}", shape_profile_title(profile))
}

/// « 100 ms ± 20 ms, 0,5 % de perte, 1,5 Mbit/s » ; « aucune dégradation ».
pub fn shape_dir_text(d: &DirShape) -> String {
    let mut parts: Vec<String> = Vec::new();
    if d.latency_ms > 0 || d.jitter_ms > 0 {
        parts.push(if d.jitter_ms > 0 {
            format!("{} ms ± {} ms", d.latency_ms, d.jitter_ms)
        } else {
            format!("{} ms", d.latency_ms)
        });
    }
    if d.loss_pct > 0.0 {
        parts.push(format!("{} de perte", percent_text(d.loss_pct)));
    }
    if d.rate_kbit > 0 {
        parts.push(rate_text(u64::from(d.rate_kbit) * 1000));
    }
    if d.duplicate_pct > 0.0 {
        parts.push(format!("{} dupliqués", percent_text(d.duplicate_pct)));
    }
    if d.reorder_pct > 0.0 {
        parts.push(format!("{} réordonnés", percent_text(d.reorder_pct)));
    }
    if parts.is_empty() {
        "aucune dégradation".into()
    } else {
        fv_i18n::tr_all(parts).join(", ")
    }
}

/// Un seul texte si les deux sens sont identiques, sinon « sortant … · entrant … ».
pub fn shape_summary(profile: &str, out: &DirShape, inn: &DirShape) -> String {
    if profile == "none" {
        return "Lien sans dégradation.".into();
    }
    if out == inn {
        return format!("Dans les deux sens : {}", shape_dir_text(out));
    }
    format!(
        "Sortant (VM → réseau) : {} · entrant (réseau → VM) : {}",
        shape_dir_text(out),
        shape_dir_text(inn)
    )
}

/// Compteurs en direct : « 12 paquets retardés · 3 perdus volontairement ».
pub fn shape_live_text(delayed: u64, lost: u64, lost_rate: u64) -> String {
    let mut parts = vec![
        format!(
            "{delayed} paquet{} retardé{}",
            plural(delayed),
            plural(delayed)
        ),
        format!("{lost} perdu{} volontairement", plural(lost)),
    ];
    if lost_rate > 0 {
        parts.push(format!(
            "{lost_rate} perdu{} (file du débit pleine)",
            plural(lost_rate)
        ));
    }
    parts.join(" · ")
}

/// Champs du formulaire « Personnalisé » (un sens) en texte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShapeForm {
    pub latency: String,
    pub jitter: String,
    pub loss: String,
    pub rate_kbit: String,
    pub duplicate: String,
    pub reorder: String,
}

impl ShapeForm {
    /// Formulaire rempli d'après un réglage existant (zéro : champ vide).
    pub fn from_dir(d: &DirShape) -> Self {
        let int = |v: u32| if v == 0 { String::new() } else { v.to_string() };
        let pct = |v: f32| {
            if v == 0.0 {
                String::new()
            } else {
                swift_float(v)
            }
        };
        Self {
            latency: int(d.latency_ms),
            jitter: int(d.jitter_ms),
            loss: pct(d.loss_pct),
            rate_kbit: int(d.rate_kbit),
            duplicate: pct(d.duplicate_pct),
            reorder: pct(d.reorder_pct),
        }
    }
}

/// `String(Float)` de Swift : « 2.5 », « 10.0 » (au moins une décimale).
fn swift_float(v: f32) -> String {
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') || s.contains("inf") || s.contains("NaN") {
        s
    } else {
        format!("{s}.0")
    }
}

/// Nombre saisi : virgule ou point, vide pour zéro.
fn number(s: &str) -> Option<f64> {
    let t = trim_blank(s).replace(',', ".");
    if t.is_empty() {
        Some(0.0)
    } else {
        t.parse().ok()
    }
}

/// Convertit un formulaire en réglage, ou renvoie la raison du refus.
pub fn parse_shape_form(f: &ShapeForm) -> Result<DirShape, String> {
    let whole = |s: &str, name: &str, max: f64| -> Result<u32, String> {
        match number(s) {
            Some(v) if v >= 0.0 && v == v.round() && v <= max => Ok(v as u32),
            _ => Err(format!(
                "{name} : un nombre entier de 0 à {} est attendu.",
                max as i64
            )),
        }
    };
    let pct = |s: &str, name: &str| -> Result<f32, String> {
        match number(s) {
            Some(v) if (0.0..=100.0).contains(&v) => Ok(v as f32),
            _ => Err(format!("{name} : un pourcentage de 0 à 100 est attendu.")),
        }
    };
    let lat = whole(&f.latency, "Latence (ms)", 60_000.0)?;
    let jit = whole(&f.jitter, "Gigue (ms)", 60_000.0)?;
    let loss = pct(&f.loss, "Perte")?;
    let rate = whole(&f.rate_kbit, "Débit (kbit/s)", 10_000_000.0)?;
    let dup = pct(&f.duplicate, "Duplication")?;
    let reo = pct(&f.reorder, "Réordonnancement")?;
    if rate != 0 && rate < 8 {
        return Err("Débit : 8 kbit/s au moins (vide : illimité).".into());
    }
    if reo > 0.0 && lat == 0 {
        return Err("Le réordonnancement exige une latence.".into());
    }
    Ok(DirShape {
        latency_ms: lat,
        jitter_ms: jit,
        loss_pct: loss,
        rate_kbit: rate,
        duplicate_pct: dup,
        reorder_pct: reo,
    })
}

// ---------------------------------------------------------------- Sortie (15d)

/// Résumé de l'état d'une sortie imposée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressHealth {
    Normal,
    Active,
    Blocked,
    Unknown,
}

/// Titre d'une sortie : « Wi-Fi (en0) », « SOCKS5 127.0.0.1:1080 ». `interfaces` : (nom, libellé).
pub fn egress_title(mode: &str, host: &str, port: u16, interfaces: &[(String, String)]) -> String {
    match mode {
        "interface" => interfaces
            .iter()
            .find(|(n, _)| n == host)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| format!("Interface {host}")),
        "socks5" => format!("SOCKS5 {host}:{port}"),
        "http" => format!("HTTP CONNECT {host}:{port}"),
        _ => "Normale (Mac)".into(),
    }
}

/// Libellé du menu : « Sortie : Wi-Fi (en0) », « Sortie : SOCKS5 127.0.0.1:1080 ».
pub fn egress_menu_title(
    mode: &str,
    host: &str,
    port: u16,
    interfaces: &[(String, String)],
) -> String {
    format!("Sortie : {}", egress_title(mode, host, port, interfaces))
}

/// `live_ok` : état en direct (`None` : pas de mesure).
pub fn egress_health(mode: &str, live_ok: Option<bool>, running: bool) -> EgressHealth {
    if mode == "default" {
        return EgressHealth::Normal;
    }
    match (running, live_ok) {
        (true, Some(true)) => EgressHealth::Active,
        (true, Some(false)) => EgressHealth::Blocked,
        _ => EgressHealth::Unknown,
    }
}

/// Texte de l'indicateur d'état de la sortie (et de la coupure de sécurité).
pub fn egress_status_text(
    mode: &str,
    live_ok: Option<bool>,
    live_reason: &str,
    running: bool,
) -> String {
    match egress_health(mode, live_ok, running) {
        EgressHealth::Normal => "Sortie normale".into(),
        EgressHealth::Unknown => "Sortie imposée — état affiché quand la VM tourne".into(),
        EgressHealth::Active => "Sortie imposée active".into(),
        EgressHealth::Blocked => format!(
            "COUPURE DE SÉCURITÉ — trafic bloqué{}",
            if live_reason.is_empty() {
                String::new()
            } else {
                format!(" ({live_reason})")
            }
        ),
    }
}

/// Détails : « 12 flux ouverts · 3 refusés · 2 coupés · UDP par le proxy ».
pub fn egress_live_text(opened: u64, refused: u64, cut: u64, udp: Option<bool>) -> String {
    let mut parts = vec![format!("{opened} flux ouvert{}", plural(opened))];
    if refused > 0 {
        parts.push(format!(
            "{refused} refusé{} par la coupure",
            plural(refused)
        ));
    }
    if cut > 0 {
        parts.push(format!("{cut} coupé{}", plural(cut)));
    }
    match udp {
        Some(true) => parts.push("UDP par le proxy".into()),
        Some(false) => parts.push("UDP bloqué (le proxy ne le permet pas)".into()),
        None => {}
    }
    parts.join(" · ")
}

pub const EGRESS_NOTICE: &str = "Le trafic de cette carte sort par l'interface ou le proxy choisi, jamais autrement : si l'interface disparaît ou si le proxy ne répond plus, le trafic est bloqué (coupure de sécurité) et reprend tout seul au retour. Le DNS de la VM suit la même sortie (résolveur 1.1.1.1 par défaut), sans passer par le Mac.";

pub const EGRESS_SHARED_ONLY: &str = "La sortie par interface ou proxy n'existe que sur les réseaux Partagés (avec accès Internet par le Mac).";

/// Interfaces proposées : celles qui ont un lien d'abord, la route par défaut annotée.
pub fn interface_menu_title(label: &str, is_default: bool, up: bool) -> String {
    let mut t = label.to_string();
    if is_default {
        t.push_str(" · route par défaut");
    }
    if !up {
        t.push_str(" · sans lien");
    }
    t
}

pub fn interface_icon(kind: &str) -> &'static str {
    match kind {
        "wifi" => "wifi",
        "ethernet" => "cable.connector.horizontal",
        "vpn" => "lock.shield",
        "tailscale" => "network.badge.shield.half.filled",
        "warp" => "cloud",
        _ => "network",
    }
}

/// Formulaire du proxy : renvoie la raison du refus. `host` : nom ou IPv4 ; `port` 1…65535.
pub fn proxy_problem(
    host: &str,
    port: &str,
    user: &str,
    password: &str,
    has_stored_password: bool,
) -> Option<String> {
    let h = trim_blank(host);
    if h.is_empty() || h.contains(' ') {
        return Some("Hôte du proxy : un nom ou une adresse (127.0.0.1) est attendu.".into());
    }
    if !parse_u16(trim_blank(port)).is_some_and(|p| p > 0) {
        return Some("Port du proxy : un nombre de 1 à 65535.".into());
    }
    let u = trim_blank(user);
    if u.len() > 255 {
        return Some("Nom d'utilisateur trop long (255 octets au plus).".into());
    }
    if !u.is_empty() && password.is_empty() && !has_stored_password {
        return Some(
            "Saisissez le mot de passe du proxy (rangé dans le Trousseau, jamais dans un fichier)."
                .into(),
        );
    }
    None
}

pub fn dns_problem(s: &str) -> Option<String> {
    let t = trim_blank(s);
    if t.is_empty() {
        return None;
    }
    let octets: Vec<&str> = t.split('.').collect();
    let ok = octets.len() == 4
        && octets
            .iter()
            .all(|o| o.parse::<i64>().is_ok_and(|v| (0..=255).contains(&v)));
    if ok {
        None
    } else {
        Some("Résolveur DNS : une adresse IPv4 (1.1.1.1) est attendue, ou laissez vide.".into())
    }
}

pub const KEYCHAIN_NOTE: &str = "Le mot de passe est rangé dans le Trousseau macOS ; il n'est écrit ni dans la configuration de la VM ni dans un journal.";

// ---------------------------------------------------------------- Assistant réseau (15e)

/// Types de réseau qui exigent l'assistant réseau.
pub fn needs_helper(kind: NetKind) -> bool {
    matches!(kind, NetKind::Bridge | NetKind::HostOnly)
}

/// Titre de l'état de l'assistant (`state` : `not_installed`, `not_running`, `outdated`, `ready`).
pub fn helper_title(state: &str, version: Option<&str>) -> String {
    let v = version.unwrap_or("?");
    match state {
        "ready" => format!("Assistant réseau prêt (version {v})"),
        "outdated" => format!("Assistant réseau à mettre à jour (version {v} installée)"),
        "not_running" => "Assistant réseau installé mais injoignable".into(),
        _ => "Assistant réseau non installé".into(),
    }
}

/// Ce que fait l'assistant, dit avant toute installation.
pub const HELPER_EXPLANATION: &str = "L'assistant réseau est un petit programme lancé en administrateur (démon launchd) qui fait une seule chose : ouvrir pour Ferrovisor une interface vmnet (pont sur une interface du Mac, ou « hôte seul ») et lui relayer les trames des VM. Il n'exécute aucune commande, ne change aucun réglage du Mac, n'accepte que votre compte et le démon réseau de Ferrovisor, refuse tout ce qui n'est pas une interface Ethernet ou Wi-Fi physique, et journalise dans /Library/Logs/Ferrovisor. macOS vous demandera votre mot de passe administrateur ; Ferrovisor ne le voit jamais.";

pub fn sandbox_note(ready: bool, sandboxed: bool) -> Option<&'static str> {
    (ready && !sandboxed)
        .then_some("Attention : l'assistant tourne sans bac à sable (installation de diagnostic).")
}

/// Ce que les règles lisent d'une interface proposée pour un pont.
#[derive(Debug, Clone, Copy)]
pub struct BridgeIface<'a> {
    pub name: &'a str,
    pub label: &'a str,
    pub kind: &'a str,
    pub usb: bool,
    pub up: bool,
    pub is_default: bool,
}

/// Libellé d'une interface dans le menu : « USB 10/100/1000 LAN (en7) · Ethernet USB ».
pub fn bridge_interface_title(i: &BridgeIface) -> String {
    let mut t = i.label.to_string();
    if i.usb {
        t.push_str(" · Ethernet USB");
    }
    if i.kind == "wifi" {
        t.push_str(" · Wi-Fi");
    }
    if !i.up {
        t.push_str(" · sans lien");
    }
    t
}

/// Avertissement affiché sous le menu pour l'interface choisie ; `None` : rien à dire.
pub fn bridge_interface_warning(i: &BridgeIface) -> Option<&'static str> {
    if i.is_default {
        Some("Cette interface porte la connexion du Mac à Internet : un pont dessus peut gêner le Mac. Préférez un adaptateur dédié.")
    } else if i.kind == "wifi" {
        Some("Pont Wi-Fi : beaucoup de points d'accès refusent les adresses MAC des VM. Non confirmé sur ce Mac ; préférez un adaptateur Ethernet USB.")
    } else if i.usb {
        Some("Adaptateur Ethernet USB : idéal pour un réseau dédié aux VM (laissez-le sans configuration réseau côté Mac).")
    } else {
        None
    }
}

/// Ordre des interfaces : adaptateurs USB d'abord, puis actifs, puis par nom (longueur, puis
/// ordre alphabétique). Renvoie les positions dans la liste d'origine.
pub fn sorted_bridge_interfaces(list: &[BridgeIface]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..list.len()).collect();
    idx.sort_by(|&a, &b| {
        let (x, y) = (&list[a], &list[b]);
        y.usb.cmp(&x.usb).then(y.up.cmp(&x.up)).then_with(|| {
            match x.name.chars().count().cmp(&y.name.chars().count()) {
                Ordering::Equal => x.name.cmp(y.name),
                o => o,
            }
        })
    });
    idx
}

/// Interface proposée par défaut : un adaptateur USB actif, sinon un adaptateur USB, sinon
/// aucune (ne jamais deviner le Wi-Fi qui porte la connexion).
pub fn default_bridge_interface(list: &[BridgeIface]) -> Option<String> {
    list.iter()
        .find(|i| i.usb && i.up && !i.is_default)
        .or_else(|| list.iter().find(|i| i.usb && !i.is_default))
        .map(|i| i.name.to_string())
}

/// Réseau déjà utilisé par une interface (un pont par interface). `networks` : (nom, type,
/// interface).
pub fn interface_taken(
    name: &str,
    networks: &[(String, NetKind, Option<String>)],
) -> Option<String> {
    networks
        .iter()
        .find(|(_, k, i)| *k == NetKind::Bridge && i.as_deref() == Some(name))
        .map(|(n, _, _)| n.clone())
}

/// Validation de la feuille de création ; `None` si tout va bien.
pub fn create_problem(
    kind: NetKind,
    interface: Option<&str>,
    subnet: &str,
    networks: &[(String, NetKind, Option<String>)],
) -> Option<String> {
    match kind {
        NetKind::Bridge => {
            let Some(i) = interface.filter(|i| !i.is_empty()) else {
                return Some("Choisissez l'interface du pont.".into());
            };
            interface_taken(i, networks)
                .map(|other| format!("L'interface {i} est déjà utilisée par le pont « {other} »."))
        }
        NetKind::HostOnly => subnet_problem(subnet),
        _ => None,
    }
}

/// Sous-réseau vide (automatique) ou `a.b.c.0/24`, d'adresses privées.
pub fn subnet_problem(s: &str) -> Option<String> {
    let t = trim_blank(s);
    if t.is_empty() {
        return None;
    }
    const FORM: &str = "Sous-réseau attendu : a.b.c.0/24.";
    let parts: Vec<&str> = t.split('/').collect();
    if parts.len() != 2 || parts[1] != "24" {
        return Some(FORM.into());
    }
    let o: Vec<u8> = parts[0]
        .split('.')
        .filter_map(|x| x.parse::<u8>().ok())
        .collect();
    if o.len() != 4 || o[3] != 0 {
        return Some(FORM.into());
    }
    let private =
        o[0] == 10 || (o[0] == 172 && (16..32).contains(&o[1])) || (o[0] == 192 && o[1] == 168);
    if private {
        None
    } else {
        Some("Adresses privées seulement (10.x, 172.16-31.x, 192.168.x).".into())
    }
}

/// Modèles de pare-feu proposés : sur un pont ou un hôte seul, il n'y a pas de passerelle
/// Ferrovisor, donc seuls « tout autoriser » et « coupé » existent.
pub fn firewall_templates_for(kind: Option<NetKind>) -> Vec<&'static str> {
    match kind {
        Some(k) if needs_helper(k) => vec!["allow_all", "cut"],
        _ => vec!["allow_all", "internet_only", "local_blocked", "cut"],
    }
}

/// Ce que le texte d'état de l'interface d'un pont lit du lien.
#[derive(Debug, Clone, Copy)]
pub struct UplinkFacts<'a> {
    pub connected: bool,
    pub message: &'a str,
    pub backend: Option<&'a str>,
    pub interface: Option<&'a str>,
    pub mac: Option<&'a str>,
    pub mtu: u32,
    pub start_address: Option<&'a str>,
    pub end_address: Option<&'a str>,
    pub subnet_mask: Option<&'a str>,
}

/// Texte d'état de l'interface d'un réseau en pont ou hôte seul.
pub fn uplink_text(u: &UplinkFacts) -> String {
    if !u.connected {
        return format!("Interface non ouverte : {}", u.message);
    }
    let mut t = format!("Interface ouverte ({}", u.backend.unwrap_or("?"));
    if let Some(i) = u.interface {
        t.push_str(&format!(" sur {i}"));
    }
    t.push_str(&format!(", MAC {}, MTU {})", u.mac.unwrap_or("?"), u.mtu));
    if let (Some(a), Some(b), Some(m)) = (u.start_address, u.end_address, u.subnet_mask) {
        t.push_str(&format!(" · plage {a}–{b}, masque {m}"));
    }
    t
}

/// Quote une chaîne pour un shell (apostrophes).
pub fn shell_quote(s: &str) -> String {
    fv_backend::shell_quote_always(s)
}

fn flag(on: bool, text: &str) -> String {
    if on {
        format!(" {text}")
    } else {
        String::new()
    }
}

/// Commande lancée avec les droits administrateur : script embarqué, binaire embarqué, uid de
/// l'utilisateur courant (le script ne prend jamais root comme utilisateur autorisé).
pub fn install_command(script: &str, binary: &str, uid: u32, no_sandbox: bool) -> String {
    format!(
        "{} --binary {} --uid {uid}{}",
        shell_quote(script),
        shell_quote(binary),
        flag(no_sandbox, "--no-sandbox")
    )
}

pub fn uninstall_command(script: &str, purge_logs: bool) -> String {
    format!(
        "{}{}",
        shell_quote(script),
        flag(purge_logs, "--purge-logs")
    )
}

/// Commande de l'installateur Rust (`fv-net-helper-setup`, sans shell, étape 19d) : le même
/// résultat que [`install_command`], avec `--uid` toujours explicite.
pub fn setup_install_command(setup: &str, binary: &str, uid: u32, no_sandbox: bool) -> String {
    format!(
        "{} install --binary {} --uid {uid}{}",
        shell_quote(setup),
        shell_quote(binary),
        flag(no_sandbox, "--no-sandbox")
    )
}

pub fn setup_uninstall_command(setup: &str, purge_logs: bool) -> String {
    format!(
        "{} uninstall{}",
        shell_quote(setup),
        flag(purge_logs, "--purge-logs")
    )
}

/// Source AppleScript qui lance `command` avec la demande de mot de passe d'administrateur de
/// macOS (l'utilisateur le tape lui-même dans la fenêtre du système).
pub fn apple_script_for_shell_command(command: &str, prompt: &str) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "do shell script \"{}\" with prompt \"{}\" with administrator privileges",
        esc(command),
        esc(prompt)
    )
}

/// Chemin ramené à sa forme simple (`.` et `..` résolus, sans toucher au disque).
fn standardized(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    format!("/{}", out.join("/"))
}

/// Le script et le binaire embarqués ne sont lancés que s'ils sont dans le bundle de l'app.
pub fn is_inside(path: &str, bundle_resources: &str) -> bool {
    let base = standardized(bundle_resources);
    let p = standardized(path);
    p.starts_with(&format!("{base}/")) && !p.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| (*i).to_string()).collect()
    }

    fn dir(lat: u32, jit: u32, loss: f32, rate: u32, dup: f32, reo: f32) -> DirShape {
        DirShape {
            latency_ms: lat,
            jitter_ms: jit,
            loss_pct: loss,
            rate_kbit: rate,
            duplicate_pct: dup,
            reorder_pct: reo,
        }
    }

    fn iface(
        n: &str,
        kind: &'static str,
        usb: bool,
        up: bool,
        def: bool,
    ) -> (String, BridgeIfaceOwned) {
        (
            n.into(),
            BridgeIfaceOwned {
                label: format!("Port ({n})"),
                kind,
                usb,
                up,
                def,
            },
        )
    }

    struct BridgeIfaceOwned {
        label: String,
        kind: &'static str,
        usb: bool,
        up: bool,
        def: bool,
    }

    fn view<'a>(n: &'a str, o: &'a BridgeIfaceOwned) -> BridgeIface<'a> {
        BridgeIface {
            name: n,
            label: &o.label,
            kind: o.kind,
            usb: o.usb,
            up: o.up,
            is_default: o.def,
        }
    }

    // ---- NetworkLogicTests

    #[test]
    fn titres_et_resume() {
        assert_eq!(kind_title(NetKind::Shared), "Partagé (NAT)");
        assert_eq!(kind_title(NetKind::Internal), "Interne");
        assert_eq!(kind_title(NetKind::Isolated), "Isolé");
        assert_eq!(
            summary(NetKind::Shared, "10.0.2.0/24", true, None),
            "Partagé (NAT) · 10.0.2.0/24 · DHCP"
        );
        assert_eq!(
            summary(NetKind::Isolated, "10.0.2.0/24", false, None),
            "Isolé · 10.0.2.0/24 · sans DHCP"
        );
        assert!(kind_explanation(NetKind::Shared).contains("Internet"));
        assert!(kind_explanation(NetKind::Internal).contains("sans Internet"));
    }

    #[test]
    fn suppression_bloquee() {
        assert!(delete_block("partage", &[]).is_some());
        assert!(delete_block("lab", &s(&["a", "b"]))
            .unwrap()
            .contains("a, b"));
        assert_eq!(delete_block("lab", &[]), None);
    }

    #[test]
    fn validation_du_nom() {
        let ex = s(&["partage", "Lab"]);
        assert!(name_problem("", &ex).is_some());
        assert!(name_problem("   ", &ex).is_some());
        assert_eq!(
            name_problem("lab", &ex).as_deref(),
            Some("Ce nom existe déjà.")
        );
        assert!(name_problem("été", &ex).is_some());
        assert!(name_problem("a b", &ex).is_some());
        assert!(name_problem(&"x".repeat(33), &ex).is_some());
        assert_eq!(name_problem("dmz-2", &ex), None);
        assert_eq!(name_problem("test_1", &ex), None);
    }

    #[test]
    fn nom_propose() {
        assert_eq!(suggest_name(&s(&["partage"])), "reseau");
        assert_eq!(suggest_name(&s(&["partage", "Reseau"])), "reseau-2");
        assert_eq!(suggest_name(&s(&["reseau", "reseau-2"])), "reseau-3");
    }

    #[test]
    fn menu_de_carte() {
        let n = s(&["partage", "lab"]);
        assert_eq!(menu_choices(&n, "lab"), ["partage", "lab"]);
        // Réseau disparu : il reste visible (en tête) pour ne pas masquer la configuration.
        assert_eq!(menu_choices(&n, "ancien"), ["ancien", "partage", "lab"]);
    }

    #[test]
    fn cartes() {
        assert_eq!(
            nic_text(0, "partage", Some("10.0.2.101")),
            "Carte 1 · partage · 10.0.2.101"
        );
        assert_eq!(nic_text(1, "lab", None), "Carte 2 · lab · adresse inconnue");
        assert_eq!(nic_edit_block(false, true), None);
        assert!(nic_edit_block(true, false).is_some());
        assert!(nic_edit_block(false, false).is_some());
        assert!(can_add_nic(3));
        assert!(!can_add_nic(4));
    }

    #[test]
    fn adresse_en_attente() {
        assert_eq!(ip_text(None, true), "en attente d'adresse…");
        assert_eq!(ip_text(Some(""), true), "en attente d'adresse…");
        assert_eq!(ip_text(None, false), "—");
        assert_eq!(ip_text(Some("10.0.2.105"), true), "10.0.2.105");
        assert_eq!(ip_text(Some("10.0.2.105"), false), "10.0.2.105");
    }

    #[test]
    fn rafraichissement_des_cartes() {
        // Pas d'adresse : à chaque seconde.
        for t in 0..6 {
            assert!(should_reload_nics(t, true, true));
        }
        // Adresse connue : toutes les 5 secondes.
        let ticks: Vec<i64> = (0..10)
            .filter(|t| should_reload_nics(*t, false, true))
            .collect();
        assert_eq!(ticks, [0, 5]);
        // VM arrêtée : jamais.
        assert!(!should_reload_nics(0, true, false));
    }

    #[test]
    fn proprietaire_du_bail() {
        assert_eq!(lease_owner(Some("app3d"), Some("DESKTOP")), "app3d");
        assert_eq!(lease_owner(None, Some("DESKTOP")), "DESKTOP");
        assert_eq!(lease_owner(None, None), "—");
    }

    // ---- NetworkLogic15bTests

    #[test]
    fn modeles_et_titres() {
        let ids: Vec<String> = firewall_templates().into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["allow_all", "internet_only", "local_blocked", "cut"]);
        assert_eq!(template_title(Some("internet_only")), "Internet seulement");
        assert_eq!(template_title(None), "Personnalisé");
        assert_eq!(firewall_title(Some("cut"), 0), "Coupé");
        assert_eq!(firewall_title(None, 1), "Personnalisé (1 règle)");
        assert_eq!(firewall_title(None, 3), "Personnalisé (3 règles)");
    }

    #[test]
    fn texte_des_regles() {
        assert_eq!(
            rule_text("out", "block", "tcp", Some("10.0.0.0/8"), Some("80,443")),
            "Sortant · Bloquer · TCP · 10.0.0.0/8 · ports 80,443"
        );
        assert_eq!(
            rule_text("in", "allow", "any", None, None),
            "Entrant · Autoriser · Tous"
        );
        assert_eq!(rule_hits_text(0, "block"), "—");
        assert_eq!(rule_hits_text(1, "block"), "1 bloqué");
        assert_eq!(rule_hits_text(3, "allow"), "3 autorisés");
    }

    #[test]
    fn validation_des_regles() {
        assert_eq!(rule_problem("tcp", "", ""), None);
        assert_eq!(rule_problem("tcp", "10.0.0.0/8", "80, 443,1000-2000"), None);
        assert_eq!(rule_problem("any", "1.2.3.4", ""), None);
        assert!(rule_problem("tcp", "10.0.0/8", "").is_some());
        assert!(rule_problem("tcp", "10.0.0.0/33", "").is_some());
        assert!(rule_problem("tcp", "a.b.c.d", "").is_some());
        assert!(rule_problem("tcp", "", "0").is_some());
        assert!(rule_problem("tcp", "", "9-3").is_some());
        assert!(rule_problem("tcp", "", "80,").is_some());
        assert!(rule_problem("tcp", "", "70000").is_some());
        assert!(rule_problem("icmp", "", "80").unwrap().contains("ICMP"));
    }

    #[test]
    fn coupure() {
        assert_eq!(cut_button_title(false), "Couper le câble");
        assert_eq!(cut_button_title(true), "Rebrancher le câble");
        assert_eq!(link_text(true), "Câble débranché");
        assert_eq!(link_text(false), "Câble branché");
    }

    #[test]
    fn redirections() {
        assert_eq!(
            forward_title("127.0.0.1", 8080, "web", 80, "tcp"),
            "127.0.0.1:8080 → web:80 (TCP)"
        );
        assert_eq!(forward_health(true, true, "active"), ForwardHealth::Active);
        assert_eq!(
            forward_health(true, false, "active"),
            ForwardHealth::Waiting
        );
        assert_eq!(
            forward_health(false, false, "inactive : la VM « web » n'est pas démarrée"),
            ForwardHealth::Off
        );
        assert_eq!(
            forward_health(
                false,
                true,
                "le port 8080 (tcp) est déjà utilisé sur le Mac"
            ),
            ForwardHealth::Problem
        );
        assert!(supports_forwards(NetKind::Shared) && supports_forwards(NetKind::Internal));
        assert!(!supports_forwards(NetKind::Isolated));
        assert!(EXPOSE_WARNING.contains("0.0.0.0"));
        assert_eq!(forward_usage(0, 0, 0, 0), "aucune connexion");
    }

    #[test]
    fn validation_du_formulaire_de_redirection() {
        let ex = [(8080u16, "tcp".to_string())];
        assert_eq!(forward_problem("8081", "web", "80", &ex, "tcp"), None);
        assert_eq!(forward_problem("8080", "web", "80", &ex, "udp"), None);
        assert!(forward_problem("8080", "web", "80", &ex, "tcp")
            .unwrap()
            .contains("déjà redirigé"));
        assert!(forward_problem("0", "web", "80", &[], "tcp").is_some());
        assert!(forward_problem("x", "web", "80", &[], "tcp").is_some());
        assert!(forward_problem("80", " ", "80", &[], "tcp").is_some());
        assert!(forward_problem("80", "web", "70000", &[], "tcp").is_some());
    }

    #[test]
    fn debits_et_courbe() {
        assert_eq!(rate_text(0), "0 bit/s");
        assert_eq!(rate_text(850), "850 bit/s");
        assert_eq!(rate_text(12_300), "12,3 kbit/s");
        assert_eq!(rate_text(2_500_000), "2,5 Mbit/s");
        let g = rate_text(1_250_000_000);
        assert!(g == "1,2 Gbit/s" || g == "1,3 Gbit/s", "{g}");
        assert_eq!(rate_text(150_000_000), "150 Mbit/s");
        assert_eq!(sparkline(&[0, 50, 100], 5), [0.0, 0.0, 0.0, 0.5, 1.0]);
        assert_eq!(sparkline(&[], 3), [0.0, 0.0, 0.0]);
        assert_eq!(sparkline(&[10; 80], 60).len(), 60);
    }

    #[test]
    fn pertes_et_flux() {
        assert_eq!(drops_text(0, 0, 0), "0");
        assert_eq!(
            drops_text(1, 2, 3),
            "6 (pare-feu 3, câble 2, file pleine 1)"
        );
        assert_eq!(
            flow_text(true, "93.184.216.34", 443, 2048, 3 * 1024 * 1024),
            "TCP 93.184.216.34:443 · ↑ 2 Kio ↓ 3 Mio"
        );
    }

    // ---- NetworkLogic15dTests

    #[test]
    fn profils_et_menu() {
        assert_eq!(
            shape_profile_order(),
            ["none", "3g", "4g", "wifi_poor", "satellite", "lossy10"]
        );
        assert_eq!(shape_profile_title("none"), "Aucun");
        assert_eq!(shape_profile_title("wifi_poor"), "Wi-Fi médiocre");
        assert_eq!(shape_profile_title("lossy10"), "Ligne perdue à 10 %");
        assert_eq!(shape_profile_title("custom"), "Personnalisé");
        assert_eq!(shape_menu_title("3g"), "Qualité du lien : 3G");
    }

    #[test]
    fn resumes() {
        let z = DirShape::default();
        assert_eq!(shape_summary("none", &z, &z), "Lien sans dégradation.");
        let d = dir(200, 20, 10.0, 5000, 0.0, 0.0);
        assert_eq!(
            shape_dir_text(&d),
            "200 ms ± 20 ms, 10 % de perte, 5,0 Mbit/s"
        );
        assert_eq!(
            shape_summary("custom", &d, &d),
            "Dans les deux sens : 200 ms ± 20 ms, 10 % de perte, 5,0 Mbit/s"
        );
        assert_eq!(
            shape_summary("3g", &dir(100, 0, 0.0, 750, 0.0, 0.0), &dir(100, 0, 0.0, 1500, 0.0, 0.0)),
            "Sortant (VM → réseau) : 100 ms, 750 kbit/s · entrant (réseau → VM) : 100 ms, 1,5 Mbit/s"
        );
        assert_eq!(
            shape_dir_text(&dir(0, 0, 0.5, 0, 0.0, 0.0)),
            "0,5 % de perte"
        );
        assert_eq!(
            shape_dir_text(&dir(0, 0, 0.0, 0, 2.0, 25.0)),
            "2 % dupliqués, 25 % réordonnés"
        );
        assert_eq!(shape_dir_text(&z), "aucune dégradation");
        assert_eq!(percent_text(5.13), "5,13 %");
        assert_eq!(percent_text(10.0), "10 %");
    }

    #[test]
    fn compteurs_en_direct() {
        assert_eq!(
            shape_live_text(5 + 7, 1 + 2, 0),
            "12 paquets retardés · 3 perdus volontairement"
        );
        assert_eq!(
            shape_live_text(1, 1, 4),
            "1 paquet retardé · 1 perdu volontairement · 4 perdus (file du débit pleine)"
        );
    }

    #[test]
    fn formulaire_personnalise() {
        let f = ShapeForm {
            latency: "200".into(),
            jitter: "20".into(),
            loss: "2,5".into(),
            rate_kbit: "5000".into(),
            ..ShapeForm::default()
        };
        let ok = parse_shape_form(&f).unwrap();
        assert_eq!(ok, dir(200, 20, 2.5, 5000, 0.0, 0.0));
        assert_eq!(
            parse_shape_form(&ShapeForm::default()).unwrap(),
            dir(0, 0, 0.0, 0, 0.0, 0.0)
        );
        // Aller-retour par le formulaire.
        assert_eq!(ShapeForm::from_dir(&ok).latency, "200");
        assert_eq!(ShapeForm::from_dir(&ok).loss, "2.5");
        assert_eq!(
            ShapeForm::from_dir(&DirShape::default()),
            ShapeForm::default()
        );
        let fail = |edit: &dyn Fn(&mut ShapeForm)| {
            let mut g = ShapeForm::default();
            edit(&mut g);
            parse_shape_form(&g).err()
        };
        assert!(fail(&|g| g.loss = "101".into()).is_some());
        assert!(fail(&|g| g.loss = "-1".into()).is_some());
        assert!(fail(&|g| g.loss = "abc".into()).is_some());
        assert!(fail(&|g| g.latency = "1.5".into()).is_some());
        assert!(fail(&|g| g.latency = "70000".into()).is_some());
        assert!(fail(&|g| g.rate_kbit = "3".into())
            .unwrap()
            .contains("8 kbit/s"));
        assert!(fail(&|g| g.reorder = "10".into())
            .unwrap()
            .contains("latence"));
        assert!(fail(&|g| {
            g.latency = "50".into();
            g.reorder = "10".into();
        })
        .is_none());
    }

    #[test]
    fn sortie_titres_et_etats() {
        let ifs = vec![
            ("en0".to_string(), "Wi-Fi (en0)".to_string()),
            ("utun3".to_string(), "Tailscale (utun3)".to_string()),
        ];
        assert_eq!(
            egress_menu_title("default", "", 0, &ifs),
            "Sortie : Normale (Mac)"
        );
        assert_eq!(
            egress_title("interface", "utun3", 0, &ifs),
            "Tailscale (utun3)"
        );
        assert_eq!(egress_title("interface", "en9", 0, &ifs), "Interface en9");
        assert_eq!(
            egress_title("socks5", "127.0.0.1", 1080, &[]),
            "SOCKS5 127.0.0.1:1080"
        );
        assert_eq!(egress_title("http", "p", 3128, &[]), "HTTP CONNECT p:3128");
        assert_eq!(egress_health("default", None, true), EgressHealth::Normal);
        assert_eq!(egress_health("socks5", None, false), EgressHealth::Unknown);
        assert_eq!(
            egress_health("socks5", Some(true), true),
            EgressHealth::Active
        );
        assert_eq!(
            egress_health("socks5", Some(false), true),
            EgressHealth::Blocked
        );
        assert_eq!(
            egress_status_text("socks5", Some(true), "", true),
            "Sortie imposée active"
        );
        assert_eq!(
            egress_status_text("socks5", Some(false), "proxy injoignable", true),
            "COUPURE DE SÉCURITÉ — trafic bloqué (proxy injoignable)"
        );
        assert_eq!(
            egress_status_text("default", None, "", false),
            "Sortie normale"
        );
        assert!(egress_status_text("socks5", None, "", false).contains("quand la VM tourne"));
    }

    #[test]
    fn details_et_interfaces() {
        assert_eq!(egress_live_text(1, 0, 0, None), "1 flux ouvert");
        assert_eq!(
            egress_live_text(12, 3, 2, Some(false)),
            "12 flux ouverts · 3 refusés par la coupure · 2 coupés · UDP bloqué (le proxy ne le permet pas)"
        );
        assert!(egress_live_text(2, 0, 0, Some(true)).ends_with("UDP par le proxy"));
        assert_eq!(
            interface_menu_title("Wi-Fi (en0)", true, true),
            "Wi-Fi (en0) · route par défaut"
        );
        assert_eq!(
            interface_menu_title("Ethernet (en5)", false, false),
            "Ethernet (en5) · sans lien"
        );
        assert_eq!(interface_icon("wifi"), "wifi");
        assert_ne!(interface_icon("tailscale"), interface_icon("vpn"));
        assert_eq!(interface_icon("other"), "network");
        // Interface WARP : une icône à part (étape 15f).
        assert_ne!(interface_icon("warp"), interface_icon("tailscale"));
        assert_eq!(interface_icon("warp"), "cloud");
    }

    #[test]
    fn formulaire_du_proxy() {
        assert_eq!(proxy_problem("127.0.0.1", "1080", "", "", false), None);
        assert_eq!(
            proxy_problem("proxy.example", "8080", "louis", "x", false),
            None
        );
        assert_eq!(proxy_problem("h", "8080", "louis", "", true), None);
        assert!(proxy_problem("", "1080", "", "", false)
            .unwrap()
            .contains("Hôte"));
        assert!(proxy_problem("a b", "1080", "", "", false).is_some());
        assert!(proxy_problem("h", "0", "", "", false)
            .unwrap()
            .contains("Port"));
        assert!(proxy_problem("h", "70000", "", "", false).is_some());
        assert!(proxy_problem("h", "80", "louis", "", false)
            .unwrap()
            .contains("Trousseau"));
        assert_eq!(dns_problem(""), None);
        assert_eq!(dns_problem("1.1.1.1"), None);
        assert!(dns_problem("1.1.1").is_some());
        assert!(dns_problem("a.b.c.d").is_some());
        assert!(EGRESS_NOTICE.contains("coupure de sécurité"));
        assert!(KEYCHAIN_NOTE.contains("Trousseau"));
    }

    // ---- NetworkLogic15eTests

    #[test]
    fn types_qui_exigent_l_assistant() {
        assert!(needs_helper(NetKind::Bridge));
        assert!(needs_helper(NetKind::HostOnly));
        assert!(!needs_helper(NetKind::Shared));
        assert_eq!(kind_title(NetKind::Bridge), "Pont");
        assert_eq!(kind_title(NetKind::HostOnly), "Hôte seul");
        assert_eq!(
            summary(NetKind::Bridge, "", false, Some("en7")),
            "Pont · sur en7"
        );
        assert!(summary(NetKind::HostOnly, "", false, None).contains("choisi par vmnet"));
        assert!(!supports_forwards(NetKind::Bridge));
        assert!(supports_forwards(NetKind::Internal));
    }

    #[test]
    fn interfaces_usb_reperees_et_triees() {
        let l = [
            iface("en0", "wifi", false, true, true),
            iface("en7", "ethernet", true, true, false),
            iface("en4", "ethernet", false, false, false),
        ];
        let v: Vec<BridgeIface> = l.iter().map(|(n, o)| view(n, o)).collect();
        let order: Vec<&str> = sorted_bridge_interfaces(&v)
            .iter()
            .map(|&i| v[i].name)
            .collect();
        assert_eq!(order, ["en7", "en0", "en4"]);
        assert!(bridge_interface_title(&v[1]).contains("Ethernet USB"));
        assert!(bridge_interface_title(&v[0]).contains("Wi-Fi"));
        assert!(bridge_interface_title(&v[2]).contains("sans lien"));
        // Jamais le Wi-Fi qui porte la connexion par défaut.
        assert_eq!(default_bridge_interface(&v).as_deref(), Some("en7"));
        assert_eq!(default_bridge_interface(&v[..1]), None);
        assert!(bridge_interface_warning(&v[0])
            .unwrap()
            .contains("connexion"));
        assert!(bridge_interface_warning(&v[1]).unwrap().contains("dédié"));
        let (n5, o5) = iface("en5", "wifi", false, true, false);
        assert!(bridge_interface_warning(&view(&n5, &o5))
            .unwrap()
            .contains("Non confirmé"));
        assert_eq!(bridge_interface_warning(&v[2]), None);
    }

    #[test]
    fn validation_de_la_creation() {
        let nets = [("usb".to_string(), NetKind::Bridge, Some("en7".to_string()))];
        assert!(create_problem(NetKind::Bridge, None, "", &nets).is_some());
        assert!(create_problem(NetKind::Bridge, Some("en7"), "", &nets)
            .unwrap()
            .contains("« usb »"));
        assert_eq!(
            create_problem(NetKind::Bridge, Some("en4"), "", &nets),
            None
        );
        assert_eq!(create_problem(NetKind::HostOnly, None, "", &nets), None);
        assert_eq!(
            create_problem(NetKind::HostOnly, None, "10.9.0.0/24", &nets),
            None
        );
        for bad in [
            "10.9.0.0/16",
            "10.9.0.5/24",
            "8.8.8.0/24",
            "abc",
            "10.9.0/24",
            "300.1.1.0/24",
        ] {
            assert!(subnet_problem(bad).is_some(), "{bad}");
        }
        assert_eq!(subnet_problem("192.168.50.0/24"), None);
        assert_eq!(subnet_problem("172.16.3.0/24"), None);
        assert!(subnet_problem("172.32.3.0/24").is_some());
    }

    #[test]
    fn modeles_de_pare_feu() {
        assert_eq!(
            firewall_templates_for(Some(NetKind::Bridge)),
            ["allow_all", "cut"]
        );
        assert!(firewall_templates_for(Some(NetKind::Shared)).contains(&"internet_only"));
        assert_eq!(firewall_templates_for(None).len(), 4);
    }

    #[test]
    fn etat_de_l_assistant() {
        assert_eq!(
            helper_title("not_installed", None),
            "Assistant réseau non installé"
        );
        assert!(helper_title("ready", Some("0.1.0")).contains("0.1.0"));
        assert!(sandbox_note(true, false).is_some());
        assert_eq!(sandbox_note(true, true), None);
        assert!(HELPER_EXPLANATION.contains("aucune commande"));
    }

    #[test]
    fn etat_de_l_interface() {
        let off = UplinkFacts {
            connected: false,
            message: "assistant réseau non installé",
            backend: None,
            interface: Some("en7"),
            mac: None,
            mtu: 0,
            start_address: None,
            end_address: None,
            subnet_mask: None,
        };
        assert!(uplink_text(&off).contains("non installé"));
        let on = UplinkFacts {
            connected: true,
            backend: Some("vmnet"),
            mac: Some("02:00:00:aa:bb:cc"),
            mtu: 1500,
            ..off
        };
        assert!(uplink_text(&on).contains("vmnet sur en7"));
    }

    #[test]
    fn commande_administrateur_sans_injection() {
        let cmd = install_command(
            "/Applications/Ferrovisor.app/Contents/Resources/net-helper/install-net-helper.sh",
            "/Applications/it's/fv-net-helper",
            501,
            false,
        );
        assert!(cmd.contains("--uid 501"));
        assert!(cmd.contains("'/Applications/it'\\''s/fv-net-helper'"));
        let a = apple_script_for_shell_command(&cmd, "Installer \"l'assistant\"");
        assert!(a.starts_with("do shell script \""));
        assert!(a.ends_with("with administrator privileges"));
        // Les guillemets et barres obliques inverses du texte sont échappés : pas de sortie de chaîne.
        assert!(a.contains("Installer \\\"l'assistant\\\""));
        let evil = apple_script_for_shell_command("x\" & (do shell script \"id\") & \"", "p");
        assert!(!evil.contains("x\" &"));
        assert_eq!(
            uninstall_command("/a b/u.sh", true),
            "'/a b/u.sh' --purge-logs"
        );
    }

    #[test]
    fn commande_de_l_installateur_rust() {
        let setup =
            "/Applications/Ferrovisor.app/Contents/Resources/net-helper/fv-net-helper-setup";
        let cmd = setup_install_command(setup, "/Applications/it's/fv-net-helper", 501, false);
        assert_eq!(
            cmd,
            format!("'{setup}' install --binary '/Applications/it'\\''s/fv-net-helper' --uid 501")
        );
        assert!(setup_install_command("/a", "/b", 7, true).ends_with("--uid 7 --no-sandbox"));
        assert_eq!(
            setup_uninstall_command("/a b/s", true),
            "'/a b/s' uninstall --purge-logs"
        );
        assert_eq!(setup_uninstall_command("/a", false), "'/a' uninstall");
    }

    #[test]
    fn seuls_les_fichiers_du_bundle_sont_lances() {
        let res = "/Applications/Ferrovisor.app/Contents/Resources";
        assert!(is_inside(
            &format!("{res}/net-helper/install-net-helper.sh"),
            res
        ));
        assert!(!is_inside("/tmp/install-net-helper.sh", res));
        assert!(!is_inside(&format!("{res}/../../../tmp/x"), res));
        assert!(!is_inside(res, res));
    }
}
