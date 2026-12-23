//! Textes et règles de l'app descendus de Swift (étape 19h, lot 1) : l'app ne fait plus qu'appeler
//! ces fonctions. La logique est dans `fv_core::logic` (partagée avec `fvctl` quand la règle est la
//! même) ; ici, seulement les conversions entre les enregistrements UniFFI et les types du cœur.

use fv_core::logic::{
    catalog, engine, linux_creation as lc, network as net, snapshot, text, tunnel,
};
use fv_core::network::{DirShape, NetKind};

use crate::images::{CatalogImage, ImageCacheState, ImagePhase};
use crate::network::{
    BridgeInterface, EgressInfo, EgressLive, FirewallRuleInfo, NetHelperStatus, NetInterface,
    NetworkKind, NetworkSummary, NetworkUplink, NicFlow, NicStats, PortForwardInfo, ShapeDirInfo,
    ShapeInfo, ShapeLive, VmNic,
};
use crate::tunnel::{TunnelItem, TunnelTool};
use crate::{
    ConversionBackupInfo, ConvertPlanInfo, CreateVmRequest, LinuxCreateRequest, ToolCheck,
};

fn kind(k: NetworkKind) -> NetKind {
    k.into()
}

fn dir(d: &ShapeDirInfo) -> DirShape {
    DirShape {
        latency_ms: d.latency_ms,
        jitter_ms: d.jitter_ms,
        loss_pct: d.loss_pct,
        rate_kbit: d.rate_kbit,
        duplicate_pct: d.duplicate_pct,
        reorder_pct: d.reorder_pct,
    }
}

// ------------------------------------------------------------------ Création Linux

/// D'où vient le système de la VM (assistant « Nouvelle VM Linux »).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LinuxSource {
    /// Image officielle du catalogue, téléchargée et vérifiée.
    Catalog,
    /// Image disque cloud préinstallée.
    CloudImage,
    /// Installateur d'une ISO.
    Iso,
}

impl From<LinuxSource> for lc::Source {
    fn from(s: LinuxSource) -> Self {
        match s {
            LinuxSource::Catalog => Self::Catalog,
            LinuxSource::CloudImage => Self::CloudImage,
            LinuxSource::Iso => Self::Iso,
        }
    }
}

/// Distribution proposée par l'assistant.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LinuxDistroChoice {
    pub id: String,
    pub name: String,
}

impl From<&CatalogImage> for catalog::ImageFacts {
    fn from(i: &CatalogImage) -> Self {
        Self {
            id: i.id.clone(),
            distro: i.distro.clone(),
            name: i.name.clone(),
            size_bytes: i.size_bytes,
            state: match i.state {
                ImageCacheState::Absent => catalog::ImageState::Absent,
                ImageCacheState::Partial => catalog::ImageState::Partial,
                ImageCacheState::Cached => catalog::ImageState::Cached,
                ImageCacheState::WrongSize => catalog::ImageState::WrongSize,
            },
            cached_bytes: i.cached_bytes,
            min_disk_gib: i.min_disk_gib,
            default_user: i.default_user.clone(),
            admin_group: i.admin_group.clone(),
            secure_boot: i.secure_boot,
            rolling: i.rolling,
            archive: i.archive,
        }
    }
}

/// Les trois sources possibles, dans l'ordre d'affichage.
#[uniffi::export]
pub fn linux_sources() -> Vec<LinuxSource> {
    vec![
        LinuxSource::Catalog,
        LinuxSource::CloudImage,
        LinuxSource::Iso,
    ]
}

#[uniffi::export]
pub fn linux_source_title(source: LinuxSource) -> String {
    fv_i18n::tr(lc::Source::from(source).title())
}

/// Distributions proposées, dans l'ordre d'affichage.
#[uniffi::export]
pub fn linux_distros() -> Vec<LinuxDistroChoice> {
    lc::DISTROS
        .iter()
        .map(|(id, name)| LinuxDistroChoice {
            id: (*id).into(),
            name: fv_i18n::tr(*name),
        })
        .collect()
}

/// Devine la distribution d'après le nom du fichier.
#[uniffi::export]
pub fn linux_guess_distro(file_name: String) -> String {
    lc::guess_distro(&file_name).into()
}

#[uniffi::export]
pub fn linux_is_valid_username(username: String) -> bool {
    lc::is_valid_username(&username)
}

#[uniffi::export]
pub fn linux_is_valid_password(password: String) -> bool {
    lc::is_valid_password(&password)
}

/// Compte proposé d'après le nom de session du Mac.
#[uniffi::export]
pub fn linux_suggested_username(mac_user: String) -> String {
    lc::suggested_username(&mac_user)
}

/// Bureau installé par défaut pour une distribution (`None` : aucun).
#[uniffi::export]
pub fn linux_default_desktop_name(distro: String) -> Option<String> {
    lc::default_desktop_name(&distro).map(String::from)
}

#[uniffi::export(default(unattended = false))]
pub fn linux_desktop_offered(source: LinuxSource, distro: String, unattended: bool) -> bool {
    lc::desktop_offered(source.into(), &distro, unattended)
}

/// Ce qui empêche de créer la VM (`None` : tout est prêt).
#[allow(clippy::too_many_arguments)]
#[uniffi::export(default(
    catalog_image = None, desktop = false, disk_gib = 0, memory_mib = 0, unattended = false,
    distro = None
))]
pub fn linux_creation_problem(
    source: LinuxSource,
    file_path: Option<String>,
    username: String,
    password: String,
    catalog_image: Option<CatalogImage>,
    desktop: bool,
    disk_gib: u64,
    memory_mib: u64,
    unattended: bool,
    distro: Option<String>,
) -> Option<String> {
    fv_i18n::tr_opt({
        let facts = catalog_image.as_ref().map(catalog::ImageFacts::from);
        lc::problem(&lc::Input {
            source: source.into(),
            file_path: file_path.as_deref(),
            username: &username,
            password: &password,
            catalog_image: facts.as_ref(),
            desktop,
            disk_gib,
            memory_mib,
            unattended,
            distro: distro.as_deref(),
        })
    })
}

/// Requête de création Linux (`None` : [`linux_creation_problem`] n'est pas vide).
#[allow(clippy::too_many_arguments)]
#[uniffi::export(default(
    catalog_image = None, desktop = false, autologin = true, mac_regional = true,
    unattended = false
))]
pub fn linux_creation_request(
    name: String,
    source: LinuxSource,
    distro: String,
    file_path: Option<String>,
    username: String,
    password: String,
    cpus: u32,
    memory_mib: u64,
    disk_gib: u64,
    catalog_image: Option<CatalogImage>,
    desktop: bool,
    autologin: bool,
    mac_regional: bool,
    unattended: bool,
) -> Option<CreateVmRequest> {
    let facts = catalog_image.as_ref().map(catalog::ImageFacts::from);
    let input = lc::Input {
        source: source.into(),
        file_path: file_path.as_deref(),
        username: &username,
        password: &password,
        catalog_image: facts.as_ref(),
        desktop,
        disk_gib,
        memory_mib,
        unattended,
        distro: None,
    };
    let p = lc::plan(
        &input,
        &lc::Options {
            distro: &distro,
            autologin,
            mac_regional,
        },
    )?;
    Some(CreateVmRequest {
        name,
        iso_path: p.iso_path,
        cpus,
        memory_mib,
        disk_gib: p.disk_gib,
        secure_boot: true,
        unattended: p.unattended,
        gpu3d: false,
        linux: Some(LinuxCreateRequest {
            distro: p.distro,
            image_path: p.image_path,
            catalog_id: p.catalog_id,
            username: p.username,
            password: p.password,
            desktop: p.desktop,
            no_autologin: p.no_autologin,
            locale: None,
            timezone: None,
            keyboard: None,
            no_regional: p.no_regional,
        }),
    })
}

// ------------------------------------------------------------------ Catalogue d'images

#[uniffi::export]
pub fn image_size_text(bytes: u64) -> String {
    fv_i18n::tr(text::size_text(bytes))
}

#[uniffi::export]
pub fn image_duration_text(seconds: f64) -> String {
    fv_i18n::tr(text::duration_text(seconds))
}

fn phase(p: ImagePhase) -> catalog::Phase {
    match p {
        ImagePhase::Connecting => catalog::Phase::Connecting,
        ImagePhase::Downloading => catalog::Phase::Downloading,
        ImagePhase::Verifying => catalog::Phase::Verifying,
        ImagePhase::Extracting => catalog::Phase::Extracting,
    }
}

/// Fraction d'un téléchargement entre 0 et 1 (`None` : taille inconnue).
#[uniffi::export]
pub fn image_progress_fraction(done: u64, total: u64) -> Option<f64> {
    catalog::progress_fraction(done, total)
}

/// Temps restant estimé, en secondes.
#[uniffi::export]
pub fn image_seconds_remaining(
    phase_: ImagePhase,
    done: u64,
    total: u64,
    bytes_per_second: f64,
) -> Option<f64> {
    catalog::seconds_remaining(phase(phase_), done, total, bytes_per_second)
}

/// Ligne affichée sous la barre de progression.
#[uniffi::export]
pub fn image_progress_line(
    phase_: ImagePhase,
    done: u64,
    total: u64,
    bytes_per_second: f64,
) -> String {
    fv_i18n::tr(catalog::progress_line(
        phase(phase_),
        done,
        total,
        bytes_per_second,
    ))
}

#[uniffi::export]
pub fn image_symbol(distro: String) -> String {
    catalog::symbol_for_distro(&distro).into()
}

#[uniffi::export]
pub fn image_status_line(image: CatalogImage) -> String {
    fv_i18n::tr(catalog::status_line(&(&image).into()))
}

#[uniffi::export]
pub fn image_needs_download(image: CatalogImage) -> bool {
    catalog::needs_download(&(&image).into())
}

#[uniffi::export]
pub fn image_needs_removal(image: CatalogImage) -> bool {
    catalog::needs_removal(&(&image).into())
}

/// Tailles de disque proposées (Gio), au moins le minimum de l'image.
#[uniffi::export]
pub fn image_disk_choices(image: Option<CatalogImage>) -> Vec<i64> {
    catalog::disk_choices(image.as_ref().map(catalog::ImageFacts::from).as_ref())
        .into_iter()
        .map(i64::from)
        .collect()
}

/// Taille de disque à sélectionner : celle demandée si elle convient, sinon la plus proche au-dessus.
#[uniffi::export]
pub fn image_clamped_disk(wanted: i64, image: Option<CatalogImage>) -> i64 {
    let wanted = u32::try_from(wanted.max(0)).unwrap_or(u32::MAX);
    i64::from(catalog::clamped_disk(
        wanted,
        image.as_ref().map(catalog::ImageFacts::from).as_ref(),
    ))
}

#[uniffi::export]
pub fn image_account_problem(user: String, image: Option<CatalogImage>) -> Option<String> {
    fv_i18n::tr_opt(catalog::account_problem(
        &user,
        image.as_ref().map(catalog::ImageFacts::from).as_ref(),
    ))
}

#[uniffi::export]
pub fn image_notes(image: CatalogImage) -> Vec<String> {
    fv_i18n::tr_all(catalog::notes(&(&image).into()))
}

/// Image du catalogue de cette distribution (la première).
#[uniffi::export]
pub fn image_for_distro(id: String, list: Vec<CatalogImage>) -> Option<CatalogImage> {
    list.into_iter().find(|i| i.distro == id)
}

/// Image par identifiant.
#[uniffi::export]
pub fn image_by_id(id: Option<String>, list: Vec<CatalogImage>) -> Option<CatalogImage> {
    let id = id?;
    list.into_iter().find(|i| i.id == id)
}

// ------------------------------------------------------------------ Instantanés et clonage

#[uniffi::export]
pub fn snapshot_size_text(bytes: u64) -> String {
    fv_i18n::tr(snapshot::size_text(bytes))
}

#[uniffi::export]
pub fn snapshot_kind_text(is_live: bool, vm_state_bytes: u64) -> String {
    fv_i18n::tr(snapshot::kind_text(is_live, vm_state_bytes))
}

#[uniffi::export]
pub fn snapshot_take_description(running: bool, stopped: bool) -> Option<String> {
    fv_i18n::tr_opt(snapshot::take_description(running, stopped).map(String::from))
}

#[uniffi::export]
pub fn snapshot_restore_block(
    running: bool,
    stopped: bool,
    is_live: bool,
    disk_present: bool,
) -> Option<String> {
    fv_i18n::tr_opt(
        snapshot::restore_block(running, stopped, is_live, disk_present).map(String::from),
    )
}

#[uniffi::export]
pub fn snapshot_restore_confirmation(running: bool, is_live: bool) -> String {
    fv_i18n::tr(snapshot::restore_confirmation(running, is_live))
}

#[uniffi::export]
pub fn snapshot_disk_only_confirmation() -> String {
    fv_i18n::tr(snapshot::DISK_ONLY_CONFIRMATION)
}

#[uniffi::export]
pub fn snapshot_delete_confirmation() -> String {
    fv_i18n::tr(snapshot::DELETE_CONFIRMATION)
}

#[uniffi::export]
pub fn snapshot_fresh_tpm_warning() -> String {
    fv_i18n::tr(snapshot::FRESH_TPM_WARNING)
}

#[uniffi::export]
pub fn snapshot_clone_duplicate_note() -> String {
    fv_i18n::tr(snapshot::CLONE_DUPLICATE_NOTE)
}

#[uniffi::export]
pub fn snapshot_clone_linux_note() -> String {
    fv_i18n::tr(snapshot::CLONE_LINUX_NOTE)
}

#[uniffi::export]
pub fn snapshot_shutdown_offer_button(linux: bool) -> String {
    fv_i18n::tr(snapshot::shutdown_offer_button(linux))
}

#[uniffi::export]
pub fn snapshot_shutdown_offer_explanation(linux: bool) -> String {
    fv_i18n::tr(snapshot::shutdown_offer_explanation(linux))
}

#[uniffi::export]
pub fn snapshot_is_valid_vm_name(name: String) -> bool {
    snapshot::is_valid_vm_name(&name)
}

#[uniffi::export]
pub fn snapshot_suggest_clone_name(name: String, existing: Vec<String>) -> String {
    snapshot::suggest_clone_name(&name, &existing)
}

// ------------------------------------------------------------------ Moteur et conversion

#[uniffi::export]
pub fn engine_label(native: bool) -> String {
    fv_i18n::tr(engine::engine(native))
}

#[uniffi::export]
pub fn engine_legacy_tag(native: bool) -> Option<String> {
    fv_i18n::tr_opt(engine::legacy_tag(native).map(String::from))
}

#[uniffi::export]
pub fn engine_legacy_banner() -> String {
    fv_i18n::tr(engine::LEGACY_BANNER)
}

#[uniffi::export]
pub fn engine_section_text(native: bool) -> String {
    fv_i18n::tr(engine::engine_section_text(native))
}

#[uniffi::export]
pub fn engine_firmware(
    native: bool,
    firmware_ferrovisor: bool,
    version: Option<String>,
    secure_boot_configured: bool,
    secure_boot_effective: Option<bool>,
) -> String {
    fv_i18n::tr(engine::firmware(
        native,
        firmware_ferrovisor,
        version.as_deref(),
        secure_boot_configured,
        secure_boot_effective,
    ))
}

#[uniffi::export]
pub fn engine_convert_button_title() -> String {
    fv_i18n::tr(engine::CONVERT_BUTTON_TITLE)
}

fn plan_facts(p: &ConvertPlanInfo) -> engine::PlanFacts<'_> {
    engine::PlanFacts {
        source_bytes: p.source_bytes,
        unchanged: &p.unchanged,
        changed: &p.changed,
        warnings: &p.warnings,
        blockers: &p.blockers,
    }
}

#[uniffi::export]
pub fn engine_convert_message(vm: String, plan: ConvertPlanInfo) -> String {
    fv_i18n::tr(engine::convert_message(&vm, &plan_facts(&plan)))
}

#[uniffi::export]
pub fn engine_convert_refusal(plan: ConvertPlanInfo) -> String {
    fv_i18n::tr(engine::convert_refusal(&plan_facts(&plan)))
}

#[uniffi::export]
pub fn engine_backup_line(backup: ConversionBackupInfo) -> String {
    fv_i18n::tr(engine::backup_line(
        backup.from_native,
        backup.complete,
        backup.old_disk_bytes,
    ))
}

#[uniffi::export]
pub fn engine_revert_message() -> String {
    fv_i18n::tr(engine::REVERT_MESSAGE)
}

#[uniffi::export]
pub fn engine_discard_message(backup: ConversionBackupInfo) -> String {
    fv_i18n::tr(engine::discard_message(backup.old_disk_bytes))
}

/// Commande à copier pour les outils manquants du diagnostic (vide si rien d'installable).
#[uniffi::export]
pub fn missing_tools_command(missing: Vec<ToolCheck>) -> String {
    let names: Vec<&str> = missing.iter().map(|t| t.name.as_str()).collect();
    fv_core::missing_tools_command(&names)
}

// ------------------------------------------------------------------ Tunnels

/// Type de tunnel du formulaire d'ajout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TunnelFormKind {
    CloudflareQuick,
    CloudflareNamed,
    TailscaleServe,
}

/// Mode d'un service Tailscale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TunnelFormMode {
    Tcp,
    Https,
    Http,
}

/// Formulaire d'ajout d'un tunnel (valeurs saisies telles quelles ; validation : `tunnel_form_problem`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TunnelForm {
    pub kind: TunnelFormKind,
    pub port: String,
    pub nic: u32,
    pub hostname: String,
    pub token: String,
    pub mode: TunnelFormMode,
    pub listen_port: String,
    pub funnel: bool,
    pub https_backend: bool,
    pub autostart: bool,
    pub confirm_public: bool,
}

impl From<TunnelFormKind> for tunnel::FormKind {
    fn from(k: TunnelFormKind) -> Self {
        match k {
            TunnelFormKind::CloudflareQuick => Self::CloudflareQuick,
            TunnelFormKind::CloudflareNamed => Self::CloudflareNamed,
            TunnelFormKind::TailscaleServe => Self::TailscaleServe,
        }
    }
}

impl From<TunnelFormMode> for tunnel::FormMode {
    fn from(m: TunnelFormMode) -> Self {
        match m {
            TunnelFormMode::Tcp => Self::Tcp,
            TunnelFormMode::Https => Self::Https,
            TunnelFormMode::Http => Self::Http,
        }
    }
}

impl From<&TunnelForm> for tunnel::Form {
    fn from(f: &TunnelForm) -> Self {
        Self {
            kind: f.kind.into(),
            port: f.port.clone(),
            hostname: f.hostname.clone(),
            token: f.token.clone(),
            mode: f.mode.into(),
            listen_port: f.listen_port.clone(),
            funnel: f.funnel,
            confirm_public: f.confirm_public,
        }
    }
}

/// Formulaire vide d'un type de tunnel (service lancé avec la VM, rien de confirmé).
#[uniffi::export]
pub fn tunnel_form_new(kind: TunnelFormKind) -> TunnelForm {
    TunnelForm {
        kind,
        port: String::new(),
        nic: 0,
        hostname: String::new(),
        token: String::new(),
        mode: TunnelFormMode::Tcp,
        listen_port: String::new(),
        funnel: false,
        https_backend: false,
        autostart: true,
        confirm_public: false,
    }
}

#[uniffi::export]
pub fn tunnel_form_kinds() -> Vec<TunnelFormKind> {
    vec![
        TunnelFormKind::CloudflareQuick,
        TunnelFormKind::CloudflareNamed,
        TunnelFormKind::TailscaleServe,
    ]
}

/// Identifiant du type de tunnel dans le cœur (`cloudflare-quick`…).
#[uniffi::export]
pub fn tunnel_form_kind_key(kind: TunnelFormKind) -> String {
    tunnel::FormKind::from(kind).key().into()
}

/// Identifiant du mode Tailscale dans le cœur (`tcp`, `https`, `http`).
#[uniffi::export]
pub fn tunnel_form_mode_key(mode: TunnelFormMode) -> String {
    tunnel::FormMode::from(mode).key().into()
}

#[uniffi::export]
pub fn tunnel_kind_title(kind: TunnelFormKind) -> String {
    fv_i18n::tr(tunnel::FormKind::from(kind).title())
}

/// Outil nécessaire à un type de tunnel.
#[uniffi::export]
pub fn tunnel_tool_name(kind: TunnelFormKind) -> String {
    tunnel::FormKind::from(kind).tool_name().into()
}

#[uniffi::export]
pub fn tunnel_title(tunnel: TunnelItem) -> String {
    fv_i18n::tr(tunnel::title(
        &tunnel.kind,
        tunnel.hostname.as_deref(),
        tunnel.mode.as_deref(),
    ))
}

#[uniffi::export]
pub fn tunnel_target_text(tunnel: TunnelItem, multiple_nics: bool) -> String {
    fv_i18n::tr(tunnel::target_text(tunnel.port, tunnel.nic, multiple_nics))
}

#[uniffi::export]
pub fn tunnel_state_title(state: String) -> String {
    fv_i18n::tr(tunnel::state_title(&state))
}

#[uniffi::export]
pub fn tunnel_state_icon(state: String) -> String {
    tunnel::state_icon(&state).into()
}

#[uniffi::export]
pub fn tunnel_state_line(tunnel: TunnelItem) -> String {
    fv_i18n::tr(tunnel::state_line(
        &tunnel.state,
        &tunnel.detail,
        tunnel.restarts,
        tunnel.vm_running,
    ))
}

#[uniffi::export]
pub fn tunnel_mode_title(autostart: bool) -> String {
    fv_i18n::tr(tunnel::mode_title(autostart))
}

#[uniffi::export]
pub fn tunnel_start_block(tunnel: TunnelItem) -> Option<String> {
    fv_i18n::tr_opt(tunnel::start_block(
        &tunnel.kind,
        tunnel.tool_ok,
        tunnel.tool_problem.as_deref(),
        tunnel.vm_running,
        tunnel.has_token,
    ))
}

#[uniffi::export]
pub fn tunnel_can_stop(tunnel: TunnelItem) -> bool {
    tunnel::can_stop(&tunnel.state)
}

#[uniffi::export]
pub fn tunnel_copy_text(tunnel: TunnelItem) -> Option<String> {
    tunnel::copy_text(&tunnel.state, tunnel.url.as_deref())
}

#[uniffi::export]
pub fn tunnel_public_warning() -> String {
    fv_i18n::tr(tunnel::PUBLIC_WARNING)
}

#[uniffi::export]
pub fn tunnel_tailnet_note() -> String {
    fv_i18n::tr(tunnel::TAILNET_NOTE)
}

#[uniffi::export]
pub fn tunnel_tool_missing_text(tool: TunnelTool) -> Option<String> {
    fv_i18n::tr_opt(tunnel::tool_missing_text(
        &tool.name,
        tool.path.as_deref(),
        tool.problem.as_deref(),
    ))
}

#[uniffi::export]
pub fn tunnel_tool_summary(tool: TunnelTool) -> String {
    fv_i18n::tr(tunnel::tool_summary(
        &tool.name,
        tool.path.as_deref(),
        tool.version.as_deref(),
    ))
}

#[uniffi::export]
pub fn tunnel_tool_source_text(tool: TunnelTool) -> String {
    fv_i18n::tr(tunnel::tool_source_text(
        tool.path.as_deref(),
        tool.configured,
    ))
}

#[uniffi::export]
pub fn tunnel_tool_choose_title(tool: TunnelTool) -> String {
    fv_i18n::tr(tunnel::tool_choose_title(&tool.name, tool.path.as_deref()))
}

#[uniffi::export]
pub fn tunnel_tool_path_problem(tool: String, path: String) -> Option<String> {
    fv_i18n::tr_opt(tunnel::tool_path_problem(&tool, &path))
}

#[uniffi::export]
pub fn tunnel_tool_path_note() -> String {
    fv_i18n::tr(tunnel::TOOL_PATH_NOTE)
}

/// Validation du formulaire ; renvoie la raison du refus, `None` si tout va bien.
#[uniffi::export]
pub fn tunnel_form_problem(form: TunnelForm, tools: Vec<TunnelTool>) -> Option<String> {
    fv_i18n::tr_opt({
        let name = tunnel::FormKind::from(form.kind).tool_name();
        let tool = tools
            .iter()
            .find(|t| t.name == name)
            .map(|t| tunnel::ToolFacts {
                path_present: t.path.is_some(),
                problem: t.problem.as_deref(),
            });
        tunnel::form_problem(&(&form).into(), tool)
    })
}

#[uniffi::export]
pub fn tunnel_is_public(form: TunnelForm) -> bool {
    tunnel::is_public(form.kind.into(), form.funnel)
}

#[uniffi::export]
pub fn tunnel_valid_hostname(hostname: String) -> bool {
    tunnel::valid_hostname(&hostname)
}

/// Faut-il relire les tunnels à ce tick (1 par seconde) ?
#[uniffi::export]
pub fn tunnel_should_reload(tick: i64, tunnels: Vec<TunnelItem>) -> bool {
    let busy = tunnels
        .iter()
        .any(|t| t.state == "starting" || t.state == "waiting");
    tunnel::should_reload(tick, busy)
}

#[uniffi::export]
pub fn tunnel_service_hint_text(tunnel: TunnelItem) -> Option<String> {
    fv_i18n::tr_opt(tunnel::service_hint_text(
        tunnel.service_hint.as_deref(),
        tunnel.hostname.as_deref(),
    ))
}

// ------------------------------------------------------------------ Réseaux

/// Nom du réseau par défaut des nouvelles VM.
#[uniffi::export]
pub fn network_default_name() -> String {
    net::DEFAULT_NETWORK.into()
}

#[uniffi::export]
pub fn network_kind_title(kind_: NetworkKind) -> String {
    fv_i18n::tr(net::kind_title(kind(kind_)))
}

#[uniffi::export]
pub fn network_kind_explanation(kind_: NetworkKind) -> String {
    fv_i18n::tr(net::kind_explanation(kind(kind_)))
}

#[uniffi::export]
pub fn network_summary_line(network: NetworkSummary) -> String {
    fv_i18n::tr(net::summary(
        kind(network.kind),
        &network.subnet,
        network.dhcp,
        network.interface.as_deref(),
    ))
}

#[uniffi::export]
pub fn network_delete_block(network: NetworkSummary, used_by: Vec<String>) -> Option<String> {
    fv_i18n::tr_opt(net::delete_block(&network.name, &used_by))
}

#[uniffi::export]
pub fn network_name_problem(name: String, existing: Vec<String>) -> Option<String> {
    fv_i18n::tr_opt(net::name_problem(&name, &existing))
}

#[uniffi::export]
pub fn network_suggest_name(existing: Vec<String>) -> String {
    net::suggest_name(&existing)
}

#[uniffi::export]
pub fn network_menu_choices(networks: Vec<NetworkSummary>, current: String) -> Vec<String> {
    let names: Vec<String> = networks.into_iter().map(|n| n.name).collect();
    net::menu_choices(&names, &current)
}

#[uniffi::export]
pub fn network_nic_text(nic: VmNic) -> String {
    fv_i18n::tr(net::nic_text(nic.index, &nic.network, nic.ip.as_deref()))
}

#[uniffi::export]
pub fn network_nic_edit_block(running: bool, stopped: bool) -> Option<String> {
    fv_i18n::tr_opt(net::nic_edit_block(running, stopped).map(String::from))
}

#[uniffi::export]
pub fn network_can_add_nic(count: u32) -> bool {
    net::can_add_nic(count)
}

#[uniffi::export]
pub fn network_expiry_text(expires: u64, now: u64) -> String {
    fv_i18n::tr(text::expiry_text(expires, now))
}

#[uniffi::export]
pub fn network_bytes_text(bytes: u64) -> String {
    fv_i18n::tr(text::bytes_text(bytes))
}

#[uniffi::export]
pub fn network_legacy_notice() -> String {
    fv_i18n::tr(net::LEGACY_NOTICE)
}

#[uniffi::export]
pub fn network_ip_text(ip: Option<String>, vm_active: bool) -> String {
    fv_i18n::tr(net::ip_text(ip.as_deref(), vm_active))
}

#[uniffi::export]
pub fn network_should_reload_nics(tick: i64, nics: Vec<VmNic>, vm_active: bool) -> bool {
    let any = nics
        .iter()
        .any(|n| n.ip.as_deref().unwrap_or("").is_empty());
    net::should_reload_nics(tick, any, vm_active)
}

#[uniffi::export]
pub fn network_lease_owner(vm: Option<String>, hostname: Option<String>) -> String {
    fv_i18n::tr(net::lease_owner(vm.as_deref(), hostname.as_deref()))
}

/// Modèle de pare-feu proposé.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FirewallTemplateInfo {
    pub id: String,
    pub title: String,
    pub detail: String,
}

#[uniffi::export]
pub fn network_firewall_templates() -> Vec<FirewallTemplateInfo> {
    net::firewall_templates()
        .into_iter()
        .map(|t| FirewallTemplateInfo {
            id: t.id,
            title: fv_i18n::tr(t.title),
            detail: fv_i18n::tr(t.detail),
        })
        .collect()
}

#[uniffi::export]
pub fn network_template_title(id: Option<String>) -> String {
    fv_i18n::tr(net::template_title(id.as_deref()))
}

#[uniffi::export]
pub fn network_firewall_title(template: Option<String>, rules: u32) -> String {
    fv_i18n::tr(net::firewall_title(template.as_deref(), rules))
}

#[uniffi::export]
pub fn network_direction_title(direction: String) -> String {
    fv_i18n::tr(net::direction_title(&direction))
}

#[uniffi::export]
pub fn network_action_title(action: String) -> String {
    fv_i18n::tr(net::action_title(&action))
}

#[uniffi::export]
pub fn network_proto_title(proto: String) -> String {
    fv_i18n::tr(net::proto_title(&proto))
}

#[uniffi::export]
pub fn network_rule_text(rule: FirewallRuleInfo) -> String {
    fv_i18n::tr(net::rule_text(
        &rule.direction,
        &rule.action,
        &rule.proto,
        rule.net.as_deref(),
        rule.ports.as_deref(),
    ))
}

#[uniffi::export]
pub fn network_rule_hits_text(rule: FirewallRuleInfo) -> String {
    fv_i18n::tr(net::rule_hits_text(rule.hits, &rule.action))
}

#[uniffi::export]
pub fn network_rule_problem(proto: String, net_: String, ports: String) -> Option<String> {
    fv_i18n::tr_opt(net::rule_problem(&proto, &net_, &ports))
}

#[uniffi::export]
pub fn network_link_text(down: bool) -> String {
    fv_i18n::tr(net::link_text(down))
}

#[uniffi::export]
pub fn network_cut_button_title(down: bool) -> String {
    fv_i18n::tr(net::cut_button_title(down))
}

#[uniffi::export]
pub fn network_cut_help() -> String {
    fv_i18n::tr(net::CUT_HELP)
}

#[uniffi::export]
pub fn network_expose_warning() -> String {
    fv_i18n::tr(net::EXPOSE_WARNING)
}

#[uniffi::export]
pub fn network_legacy_forwards_notice() -> String {
    fv_i18n::tr(net::LEGACY_FORWARDS_NOTICE)
}

#[uniffi::export]
pub fn network_supports_forwards(kind_: NetworkKind) -> bool {
    net::supports_forwards(kind(kind_))
}

#[uniffi::export]
pub fn network_forward_title(forward: PortForwardInfo) -> String {
    fv_i18n::tr(net::forward_title(
        &forward.listen,
        forward.port,
        &forward.target,
        forward.target_port,
        &forward.proto,
    ))
}

/// État résumé d'une redirection pour la pastille de couleur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ForwardHealth {
    Active,
    Waiting,
    Off,
    Problem,
}

#[uniffi::export]
pub fn network_forward_health(forward: PortForwardInfo) -> ForwardHealth {
    if !forward.active && crate::network::translated_problem(&forward.message) {
        return ForwardHealth::Problem;
    }
    match net::forward_health(
        forward.active,
        forward.target_ip.is_some(),
        &forward.message,
    ) {
        net::ForwardHealth::Active => ForwardHealth::Active,
        net::ForwardHealth::Waiting => ForwardHealth::Waiting,
        net::ForwardHealth::Off => ForwardHealth::Off,
        net::ForwardHealth::Problem => ForwardHealth::Problem,
    }
}

#[uniffi::export]
pub fn network_forward_usage(forward: PortForwardInfo) -> String {
    fv_i18n::tr(net::forward_usage(
        forward.accepted,
        forward.active_conns,
        forward.bytes_in,
        forward.bytes_out,
    ))
}

#[uniffi::export]
pub fn network_forward_problem(
    port: String,
    target: String,
    target_port: String,
    existing: Vec<PortForwardInfo>,
    proto: String,
) -> Option<String> {
    fv_i18n::tr_opt({
        let ex: Vec<(u16, String)> = existing.into_iter().map(|f| (f.port, f.proto)).collect();
        net::forward_problem(&port, &target, &target_port, &ex, &proto)
    })
}

#[uniffi::export]
pub fn network_rate_text(bps: u64) -> String {
    fv_i18n::tr(text::rate_text(bps))
}

/// Valeurs de la courbe ramenées à 0…1.
#[uniffi::export(default(count = 60))]
pub fn network_sparkline(values: Vec<u64>, count: u32) -> Vec<f64> {
    net::sparkline(&values, count as usize)
}

#[uniffi::export]
pub fn network_drops_text(stats: NicStats) -> String {
    fv_i18n::tr(net::drops_text(
        stats.drops_queue,
        stats.drops_link,
        stats.drops_firewall,
    ))
}

#[uniffi::export]
pub fn network_flow_text(flow: NicFlow) -> String {
    fv_i18n::tr(net::flow_text(
        flow.tcp,
        &flow.dst,
        flow.dst_port,
        flow.out_bytes,
        flow.in_bytes,
    ))
}

// ---- Qualité du lien

#[uniffi::export]
pub fn network_shape_profile_order() -> Vec<String> {
    net::shape_profile_order()
}

#[uniffi::export]
pub fn network_shape_profile_title(id: String) -> String {
    fv_i18n::tr(net::shape_profile_title(&id))
}

#[uniffi::export]
pub fn network_shape_menu_title(shape: ShapeInfo) -> String {
    fv_i18n::tr(net::shape_menu_title(&shape.profile))
}

#[uniffi::export]
pub fn network_is_shape_none(shape: ShapeInfo) -> bool {
    shape.profile == "none"
}

#[uniffi::export]
pub fn network_shape_dir_text(dir_: ShapeDirInfo) -> String {
    fv_i18n::tr(net::shape_dir_text(&dir(&dir_)))
}

#[uniffi::export]
pub fn network_shape_summary(shape: ShapeInfo) -> String {
    fv_i18n::tr(net::shape_summary(
        &shape.profile,
        &dir(&shape.out),
        &dir(&shape.inn),
    ))
}

#[uniffi::export]
pub fn network_percent_text(value: f32) -> String {
    fv_i18n::tr(text::percent_text(value))
}

#[uniffi::export]
pub fn network_shape_live_text(live: Option<ShapeLive>) -> Option<String> {
    fv_i18n::tr_opt((|| {
        let l = live?;
        Some(net::shape_live_text(
            l.out.delayed + l.inn.delayed,
            l.out.lost + l.inn.lost,
            l.out.lost_rate + l.inn.lost_rate,
        ))
    })())
}

/// Champs du formulaire « Personnalisé » (un sens) en texte.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct ShapeForm {
    #[uniffi(default = "")]
    pub latency: String,
    #[uniffi(default = "")]
    pub jitter: String,
    #[uniffi(default = "")]
    pub loss: String,
    #[uniffi(default = "")]
    pub rate_kbit: String,
    #[uniffi(default = "")]
    pub duplicate: String,
    #[uniffi(default = "")]
    pub reorder: String,
}

/// Réglage refusé par le formulaire « Personnalisé ».
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum ShapeFormError {
    #[error("{message}")]
    Invalid { message: String },
}

impl From<&ShapeForm> for net::ShapeForm {
    fn from(f: &ShapeForm) -> Self {
        Self {
            latency: f.latency.clone(),
            jitter: f.jitter.clone(),
            loss: f.loss.clone(),
            rate_kbit: f.rate_kbit.clone(),
            duplicate: f.duplicate.clone(),
            reorder: f.reorder.clone(),
        }
    }
}

/// Formulaire rempli d'après un réglage existant (zéro : champ vide).
#[uniffi::export]
pub fn network_shape_form_from(dir_: ShapeDirInfo) -> ShapeForm {
    let f = net::ShapeForm::from_dir(&dir(&dir_));
    ShapeForm {
        latency: f.latency,
        jitter: f.jitter,
        loss: f.loss,
        rate_kbit: f.rate_kbit,
        duplicate: f.duplicate,
        reorder: f.reorder,
    }
}

/// Convertit le formulaire en réglage, ou refuse avec la raison.
#[uniffi::export]
pub fn network_parse_shape_form(form: ShapeForm) -> Result<ShapeDirInfo, ShapeFormError> {
    net::parse_shape_form(&(&form).into())
        .map(|d| ShapeDirInfo {
            latency_ms: d.latency_ms,
            jitter_ms: d.jitter_ms,
            loss_pct: d.loss_pct,
            rate_kbit: d.rate_kbit,
            duplicate_pct: d.duplicate_pct,
            reorder_pct: d.reorder_pct,
        })
        .map_err(|message| ShapeFormError::Invalid {
            message: fv_i18n::tr(message),
        })
}

// ---- Sortie

/// État d'une sortie imposée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EgressHealth {
    Normal,
    Active,
    Blocked,
    Unknown,
}

fn interfaces(list: &[NetInterface]) -> Vec<(String, String)> {
    list.iter()
        .map(|i| (i.name.clone(), i.label.clone()))
        .collect()
}

#[uniffi::export]
pub fn network_egress_menu_title(egress: EgressInfo, interfaces_: Vec<NetInterface>) -> String {
    fv_i18n::tr(net::egress_menu_title(
        &egress.mode,
        &egress.host,
        egress.port,
        &interfaces(&interfaces_),
    ))
}

#[uniffi::export]
pub fn network_egress_title(egress: EgressInfo, interfaces_: Vec<NetInterface>) -> String {
    fv_i18n::tr(net::egress_title(
        &egress.mode,
        &egress.host,
        egress.port,
        &interfaces(&interfaces_),
    ))
}

#[uniffi::export]
pub fn network_egress_health(
    egress: EgressInfo,
    live: Option<EgressLive>,
    running: bool,
) -> EgressHealth {
    match net::egress_health(&egress.mode, live.as_ref().map(|l| l.ok), running) {
        net::EgressHealth::Normal => EgressHealth::Normal,
        net::EgressHealth::Active => EgressHealth::Active,
        net::EgressHealth::Blocked => EgressHealth::Blocked,
        net::EgressHealth::Unknown => EgressHealth::Unknown,
    }
}

#[uniffi::export]
pub fn network_egress_status_text(
    egress: EgressInfo,
    live: Option<EgressLive>,
    running: bool,
) -> String {
    fv_i18n::tr({
        let reason = live.as_ref().map(|l| l.reason.as_str()).unwrap_or("");
        net::egress_status_text(&egress.mode, live.as_ref().map(|l| l.ok), reason, running)
    })
}

#[uniffi::export]
pub fn network_egress_live_text(live: Option<EgressLive>) -> Option<String> {
    fv_i18n::tr_opt((|| {
        let l = live?;
        Some(net::egress_live_text(l.opened, l.refused, l.cut, l.udp))
    })())
}

#[uniffi::export]
pub fn network_egress_notice() -> String {
    fv_i18n::tr(net::EGRESS_NOTICE)
}

#[uniffi::export]
pub fn network_egress_shared_only() -> String {
    fv_i18n::tr(net::EGRESS_SHARED_ONLY)
}

#[uniffi::export]
pub fn network_interface_menu_title(interface: NetInterface) -> String {
    fv_i18n::tr(net::interface_menu_title(
        &interface.label,
        interface.is_default,
        interface.up,
    ))
}

#[uniffi::export]
pub fn network_interface_icon(interface: NetInterface) -> String {
    net::interface_icon(&interface.kind).into()
}

#[uniffi::export]
pub fn network_proxy_problem(
    host: String,
    port: String,
    user: String,
    password: String,
    has_stored_password: bool,
) -> Option<String> {
    fv_i18n::tr_opt(net::proxy_problem(
        &host,
        &port,
        &user,
        &password,
        has_stored_password,
    ))
}

#[uniffi::export]
pub fn network_dns_problem(resolver: String) -> Option<String> {
    fv_i18n::tr_opt(net::dns_problem(&resolver))
}

#[uniffi::export]
pub fn network_keychain_note() -> String {
    fv_i18n::tr(net::KEYCHAIN_NOTE)
}

// ---- Assistant réseau

#[uniffi::export]
pub fn net_helper_needs_helper(kind_: NetworkKind) -> bool {
    net::needs_helper(kind(kind_))
}

#[uniffi::export]
pub fn net_helper_title(status: NetHelperStatus) -> String {
    fv_i18n::tr(net::helper_title(&status.state, status.version.as_deref()))
}

#[uniffi::export]
pub fn net_helper_explanation() -> String {
    fv_i18n::tr(net::HELPER_EXPLANATION)
}

#[uniffi::export]
pub fn net_helper_sandbox_note(status: NetHelperStatus) -> Option<String> {
    fv_i18n::tr_opt(net::sandbox_note(status.ready, status.sandboxed).map(String::from))
}

fn bridge(i: &BridgeInterface) -> net::BridgeIface<'_> {
    net::BridgeIface {
        name: &i.name,
        label: &i.label,
        kind: &i.kind,
        usb: i.usb,
        up: i.up,
        is_default: i.is_default,
    }
}

#[uniffi::export]
pub fn net_helper_interface_title(interface: BridgeInterface) -> String {
    fv_i18n::tr(net::bridge_interface_title(&bridge(&interface)))
}

#[uniffi::export]
pub fn net_helper_interface_warning(interface: BridgeInterface) -> Option<String> {
    fv_i18n::tr_opt(net::bridge_interface_warning(&bridge(&interface)).map(String::from))
}

/// Interfaces triées : adaptateurs USB d'abord, puis actifs, puis par nom.
#[uniffi::export]
pub fn net_helper_sorted_interfaces(list: Vec<BridgeInterface>) -> Vec<BridgeInterface> {
    let order = {
        let views: Vec<net::BridgeIface> = list.iter().map(bridge).collect();
        net::sorted_bridge_interfaces(&views)
    };
    order.into_iter().map(|i| list[i].clone()).collect()
}

#[uniffi::export]
pub fn net_helper_default_interface(list: Vec<BridgeInterface>) -> Option<String> {
    let views: Vec<net::BridgeIface> = list.iter().map(bridge).collect();
    net::default_bridge_interface(&views)
}

fn summaries(list: &[NetworkSummary]) -> Vec<(String, NetKind, Option<String>)> {
    list.iter()
        .map(|n| (n.name.clone(), kind(n.kind), n.interface.clone()))
        .collect()
}

#[uniffi::export]
pub fn net_helper_interface_taken(name: String, networks: Vec<NetworkSummary>) -> Option<String> {
    fv_i18n::tr_opt(net::interface_taken(&name, &summaries(&networks)))
}

#[uniffi::export]
pub fn net_helper_create_problem(
    kind_: NetworkKind,
    interface: Option<String>,
    subnet: String,
    networks: Vec<NetworkSummary>,
) -> Option<String> {
    fv_i18n::tr_opt(net::create_problem(
        kind(kind_),
        interface.as_deref(),
        &subnet,
        &summaries(&networks),
    ))
}

#[uniffi::export]
pub fn net_helper_subnet_problem(subnet: String) -> Option<String> {
    fv_i18n::tr_opt(net::subnet_problem(&subnet))
}

/// Identifiants des modèles de pare-feu proposés pour ce type de réseau.
#[uniffi::export]
pub fn net_helper_firewall_templates(kind_: Option<NetworkKind>) -> Vec<String> {
    net::firewall_templates_for(kind_.map(kind))
        .into_iter()
        .map(String::from)
        .collect()
}

#[uniffi::export]
pub fn net_helper_uplink_text(uplink: Option<NetworkUplink>) -> String {
    fv_i18n::tr((|| {
        let Some(u) = uplink else {
            return String::new();
        };
        net::uplink_text(&net::UplinkFacts {
            connected: u.connected,
            message: &u.message,
            backend: u.backend.as_deref(),
            interface: u.interface.as_deref(),
            mac: u.mac.as_deref(),
            mtu: u.mtu,
            start_address: u.start_address.as_deref(),
            end_address: u.end_address.as_deref(),
            subnet_mask: u.subnet_mask.as_deref(),
        })
    })())
}

#[uniffi::export(default(no_sandbox = false))]
pub fn net_helper_install_command(
    script: String,
    binary: String,
    uid: u32,
    no_sandbox: bool,
) -> String {
    net::install_command(&script, &binary, uid, no_sandbox)
}

#[uniffi::export(default(purge_logs = false))]
pub fn net_helper_uninstall_command(script: String, purge_logs: bool) -> String {
    net::uninstall_command(&script, purge_logs)
}

#[uniffi::export(default(no_sandbox = false))]
pub fn net_helper_setup_install_command(
    setup: String,
    binary: String,
    uid: u32,
    no_sandbox: bool,
) -> String {
    net::setup_install_command(&setup, &binary, uid, no_sandbox)
}

#[uniffi::export(default(purge_logs = false))]
pub fn net_helper_setup_uninstall_command(setup: String, purge_logs: bool) -> String {
    net::setup_uninstall_command(&setup, purge_logs)
}

/// Source AppleScript qui lance la commande avec la demande de mot de passe de macOS.
#[uniffi::export]
pub fn net_helper_apple_script(command: String, prompt: String) -> String {
    net::apple_script_for_shell_command(&command, &prompt)
}

/// Le script et le binaire embarqués ne sont lancés que s'ils sont dans le bundle de l'app.
#[uniffi::export]
pub fn net_helper_is_inside(path: String, bundle_resources: String) -> bool {
    net::is_inside(&path, &bundle_resources)
}
