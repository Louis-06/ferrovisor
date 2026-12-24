//! Session avec l'agent invité, exposée à Swift (`AgentSession` + rappel `AgentListener`).

use std::sync::Arc;

use fv_core::agent::{AgentEvent, AgentInfo as CoreInfo, AgentLink};
use fv_core::Manager;

use crate::FvError;

/// Identité de l'agent invité.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentInfo {
    pub agent_version: String,
    pub os_version: String,
    pub hostname: String,
    pub user: String,
    /// Empreinte SHA-256 de l'exécutable de l'agent (vide : agent trop ancien pour se mettre
    /// à jour seul).
    pub agent_build: String,
    /// Famille du système de l'invité : `windows` ou `linux`.
    pub os: String,
}

/// Carte réseau de l'invité (agent Linux).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GuestNic {
    pub name: String,
    pub mac: String,
    pub up: bool,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
}

/// Informations détaillées de l'invité, demandées à l'agent (Linux).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GuestDetails {
    pub os: String,
    pub distro: String,
    pub distro_id: String,
    pub kernel: String,
    pub arch: String,
    pub hostname: String,
    pub uptime_s: u64,
    pub agent_rss_kib: u64,
    pub interfaces: Vec<GuestNic>,
    /// Session graphique Linux (étape 16d) ; `None` : agent sans assistant de session (Windows).
    pub session: Option<GuestSession>,
}

/// État de la session graphique d'un invité Linux (assistant de session, bureau, presse-papiers).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GuestSession {
    pub assistant: bool,
    pub user: String,
    pub desktop: String,
    pub server: String,
    pub clipboard: String,
    pub clipboard_ok: bool,
    pub resize: bool,
    pub scale: bool,
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
    /// `none`, `pending`, `installing`, `done` ou `failed`.
    pub install_state: String,
    pub install_detail: String,
    /// Première configuration : `none`, `running`, `done` ou `failed`.
    pub provision: String,
    pub provision_detail: String,
    pub note: String,
}

impl From<fv_agent_proto::SessionInfo> for GuestSession {
    fn from(s: fv_agent_proto::SessionInfo) -> Self {
        Self {
            assistant: s.assistant,
            user: s.user,
            desktop: s.desktop,
            server: s.server,
            clipboard: s.clipboard,
            clipboard_ok: s.clipboard_ok,
            resize: s.resize,
            scale: s.scale,
            width: s.width,
            height: s.height,
            scale_percent: s.scale_percent,
            install_state: s.install_state,
            install_detail: fv_i18n::tr(s.install_detail),
            provision: s.provision,
            provision_detail: fv_i18n::tr(s.provision_detail),
            note: fv_i18n::tr(s.note),
        }
    }
}

/// Issue de la vérification de version de l'agent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentUpdateOutcome {
    /// Une mise à jour vient d'être installée (l'agent redémarre et se ré-annoncera).
    pub updated: bool,
    /// Texte de trace lisible (vide si rien à signaler : agent déjà à jour).
    pub message: String,
}

impl From<CoreInfo> for AgentInfo {
    fn from(i: CoreInfo) -> Self {
        Self {
            agent_version: i.agent_version,
            os_version: i.os_version,
            hostname: i.hostname,
            user: i.user,
            agent_build: i.agent_build,
            os: i.os,
        }
    }
}

/// Rappels de l'agent (appelés depuis un fil d'arrière-plan : revenir sur le fil principal
/// côté Swift si besoin).
#[uniffi::export(with_foreign)]
pub trait AgentListener: Send + Sync {
    /// L'agent invité s'est annoncé.
    fn on_connected(&self, info: AgentInfo);
    /// Le presse-papiers de Windows a changé (fins de ligne LF).
    fn on_clipboard(&self, text: String);
    /// Le canal avec la VM est perdu (VM arrêtée) ; il se rétablit seul.
    fn on_disconnected(&self);
    /// Résultat d'une demande de résolution.
    fn on_resolution_result(&self, ok: bool, width: u32, height: u32, message: String);
    /// Résultat d'une demande de mise à l'échelle de Windows (`percent` : échelle en vigueur).
    fn on_scale_result(&self, ok: bool, percent: u32);
    /// Résultat du montage (ou démontage) du dossier partagé : `letter` est le lecteur,
    /// `message` un texte lisible.
    fn on_mount_result(&self, ok: bool, letter: String, message: String);
    /// Fin d'un glisser-déposer (`id` du `DropTicket`). `ok && effect == 0` : la cible a refusé
    /// et les fichiers ont été copiés sur le Bureau de Windows (repli) ; `!ok` : rien déposé.
    fn on_drop_result(&self, id: String, ok: bool, effect: u32, message: String);
    /// Le presse-papiers de Windows contient des fichiers (`items` vide : plus aucun).
    /// `replay` : ré-annonce de l'état existant (et non une copie à l'instant) : ne pas remplacer
    /// le presse-papiers du Mac.
    fn on_clipboard_files(&self, seq: u64, items: Vec<FileEntry>, total_size: u64, replay: bool);
    /// Progression d'un export de fichiers de Windows (`id` rendu par `export_files`).
    fn on_export_progress(&self, id: String, done_bytes: u64, total_bytes: u64);
    /// Fin d'un export. `ok` : les éléments `items` (noms, dans l'ordre annoncé) sont dans la
    /// boîte d'envoi, à livrer avec `deliver_export` ou `deliver_export_item`. `!ok` : rien à
    /// livrer (restes déjà supprimés).
    fn on_export_result(&self, id: String, ok: bool, message: String, items: Vec<String>);
    /// Fichiers du glisser Windows → Mac en cours (`items` vide : aucun glisser de fichiers).
    fn on_drag_files(&self, seq: u64, items: Vec<FileEntry>, total_size: u64);
    /// Résultat d'un copier-coller de fichiers Mac → Windows.
    fn on_clipboard_put_result(&self, id: String, ok: bool, message: String);
    /// Mode Cohérence : liste complète des fenêtres de premier niveau (dessus d'abord).
    fn on_windows_update(&self, seq: u64, windows: Vec<WinInfo>);
    /// Mode Cohérence : icône PNG d'une fenêtre.
    fn on_window_icon(&self, id: u64, png: Vec<u8>);
    /// Icône PNG d'une application Windows (phase 6b ; `app_id` et `exe_path` comme dans
    /// `WinInfo`).
    fn on_app_icon(&self, app_id: String, exe_path: String, png: Vec<u8>);
    /// Mode Cohérence : réponse de l'agent (`enabled` : état en vigueur ; `!enabled` après un
    /// bail expiré signifie que l'agent a tout restauré de lui-même).
    fn on_coherence_result(&self, ok: bool, enabled: bool, message: String);
}

/// Rectangle en pixels de l'écran Windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Nature d'une fenêtre Windows (voir `fv_agent_proto::WindowKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum WinKind {
    Normal,
    Popup,
    Menu,
    Tooltip,
    Dialog,
}

/// Une fenêtre de premier niveau de Windows (mode Cohérence).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WinInfo {
    pub id: u64,
    pub pid: u32,
    pub title: String,
    pub rect: PixelRect,
    pub z: u32,
    pub kind: WinKind,
    pub owner: u64,
    pub topmost: bool,
    pub foreground: bool,
    pub minimized: bool,
    /// Bordures de redimensionnement invisibles de Windows (pixels) à offrir à la souris.
    pub grab: PixelMargins,
    /// Application (phase 6b) : chemin de l'exécutable, nom affiché, AppUserModelID ; vides si
    /// la fenêtre n'appartient à aucune application (menus, info-bulles, shell) ou si l'agent est
    /// plus ancien.
    pub exe_path: String,
    pub app_name: String,
    pub app_id: String,
}

/// Marges en pixels de l'écran Windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct PixelMargins {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl From<fv_core::agent::WindowInfo> for WinInfo {
    fn from(w: fv_core::agent::WindowInfo) -> Self {
        use fv_core::agent::WindowKind as K;
        Self {
            id: w.id,
            pid: w.pid,
            title: w.title,
            rect: PixelRect {
                x: w.rect.x,
                y: w.rect.y,
                width: w.rect.width,
                height: w.rect.height,
            },
            z: w.z,
            kind: match w.kind {
                K::Normal => WinKind::Normal,
                K::Popup => WinKind::Popup,
                K::Menu => WinKind::Menu,
                K::Tooltip => WinKind::Tooltip,
                K::Dialog => WinKind::Dialog,
            },
            owner: w.owner,
            topmost: w.topmost,
            foreground: w.foreground,
            minimized: w.minimized,
            grab: PixelMargins {
                left: w.grab.left,
                top: w.grab.top,
                right: w.grab.right,
                bottom: w.grab.bottom,
            },
            exe_path: w.exe_path,
            app_name: w.app_name,
            app_id: w.app_id,
        }
    }
}

/// Un fichier ou dossier annoncé par l'agent (presse-papiers ou glisser de Windows).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

fn entries(items: Vec<fv_core::agent::FileItem>) -> Vec<FileEntry> {
    items
        .into_iter()
        .map(|i| FileEntry {
            name: i.name,
            is_dir: i.is_dir,
            size: i.size,
        })
        .collect()
}

/// Dépôt préparé (fichiers clonés dans le partage de transfert), à annoncer à l'agent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DropTicket {
    pub id: String,
    /// Chemins UNC vus de Windows, un par élément déposé.
    pub unc_paths: Vec<String>,
}

/// Lien avec l'agent d'une VM : un seul par VM.
#[derive(uniffi::Object)]
pub struct AgentSession {
    link: AgentLink,
    vm_name: String,
}

/// État ou compte rendu d'une opération sur le pilote 3D (viogpu3d) de Windows.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GpuDriverInfo {
    pub ok: bool,
    /// Étape en cause en cas d'échec (`fichiers`, `certificat`, `testsigning`, `secureboot`…).
    pub step: String,
    pub message: String,
    /// Windows doit redémarrer pour que le changement prenne effet.
    pub reboot_required: bool,
    /// Mode test de Windows actif.
    pub testsigning: bool,
    /// Secure Boot actif (`None` : inconnu).
    pub secure_boot: Option<bool>,
    pub certificate: bool,
    /// Pilote 3D présent dans le magasin de pilotes de Windows.
    pub driver_installed: bool,
    /// Adaptateur graphique vu par Windows (nom | état | code d'erreur | version).
    pub adapter: String,
}

/// Résultat de [`AgentSession::run_gpu3d_task`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Gpu3dRunResult {
    /// L'opération est allée au bout (réussie ou en échec) ; faux : rien à faire, occupée, annulée.
    pub finished: bool,
    /// Message de l'échec.
    pub error: Option<String>,
    pub message: String,
}

impl From<fv_core::agent::GpuDriverReport> for GpuDriverInfo {
    fn from(r: fv_core::agent::GpuDriverReport) -> Self {
        Self {
            ok: r.ok,
            step: r.step,
            message: fv_i18n::tr(r.message),
            reboot_required: r.reboot_required,
            testsigning: r.status.testsigning,
            secure_boot: r.status.secure_boot,
            certificate: r.status.certificate,
            driver_installed: r.status.published_name.is_some(),
            adapter: r.status.adapter,
        }
    }
}

#[uniffi::export]
impl AgentSession {
    /// Ouvre le lien (non bloquant ; reconnexion automatique).
    #[uniffi::constructor]
    pub fn open(vm_name: String, listener: Arc<dyn AgentListener>) -> Result<Arc<Self>, FvError> {
        let link = Manager::new().open_agent(&vm_name, move |e| match e {
            AgentEvent::Connected(i) => listener.on_connected(i.into()),
            AgentEvent::Clipboard(t) => listener.on_clipboard(t),
            AgentEvent::Disconnected => listener.on_disconnected(),
            AgentEvent::ResolutionResult {
                ok,
                width,
                height,
                message,
            } => listener.on_resolution_result(ok, width, height, fv_i18n::tr(message)),
            AgentEvent::ScaleResult { ok, percent } => listener.on_scale_result(ok, percent),
            AgentEvent::MountResult {
                ok,
                letter,
                message,
            } => listener.on_mount_result(ok, letter, fv_i18n::tr(message)),
            AgentEvent::DropResult {
                id,
                ok,
                effect,
                message,
            } => listener.on_drop_result(id, ok, effect, fv_i18n::tr(message)),
            AgentEvent::ClipboardFiles {
                seq,
                items,
                total_size,
                replay,
            } => listener.on_clipboard_files(seq, entries(items), total_size, replay),
            AgentEvent::ExportProgress {
                id,
                done_bytes,
                total_bytes,
            } => listener.on_export_progress(id, done_bytes, total_bytes),
            AgentEvent::ExportResult {
                id,
                ok,
                message,
                items,
            } => listener.on_export_result(id, ok, fv_i18n::tr(message), items),
            AgentEvent::DragFiles {
                seq,
                items,
                total_size,
            } => listener.on_drag_files(seq, entries(items), total_size),
            AgentEvent::ClipboardPutResult { id, ok, message } => {
                listener.on_clipboard_put_result(id, ok, fv_i18n::tr(message))
            }
            AgentEvent::WindowsUpdate { seq, windows } => {
                listener.on_windows_update(seq, windows.into_iter().map(Into::into).collect())
            }
            AgentEvent::WindowIcon { id, png } => listener.on_window_icon(id, png),
            AgentEvent::AppIcon {
                app_id,
                exe_path,
                png,
            } => listener.on_app_icon(app_id, exe_path, png),
            AgentEvent::CoherenceResult {
                ok,
                enabled,
                message,
            } => listener.on_coherence_result(ok, enabled, fv_i18n::tr(message)),
            AgentEvent::Pong(_)
            | AgentEvent::GuestInfo(_)
            | AgentEvent::Session(_)
            | AgentEvent::LaunchResult { .. }
            | AgentEvent::ExecResult { .. }
            | AgentEvent::GpuDriverResult(_)
            | AgentEvent::UpdateResult { .. }
            | AgentEvent::Log { .. }
            | AgentEvent::Diagnostics(_)
            | AgentEvent::TransferResult { .. } => {}
        })?;
        Ok(Arc::new(Self { link, vm_name }))
    }

    /// L'agent s'est-il annoncé depuis la dernière connexion ?
    pub fn is_agent_connected(&self) -> bool {
        self.link.agent_info().is_some()
    }

    pub fn agent_info(&self) -> Option<AgentInfo> {
        self.link.agent_info().map(Into::into)
    }

    /// Informations détaillées de l'invité (distribution, noyau, cartes réseau) : bloquant
    /// (3 s au plus), hors du fil principal. `None` : l'agent ne les fournit pas (Windows).
    pub fn guest_details(&self) -> Result<Option<GuestDetails>, FvError> {
        let info = self
            .link
            .guest_info(std::time::Duration::from_secs(3))
            .map_err(agent_err)?;
        Ok(info.map(|i| GuestDetails {
            os: i.os,
            distro: i.distro,
            distro_id: i.distro_id,
            kernel: i.kernel,
            arch: i.arch,
            hostname: i.hostname,
            uptime_s: i.uptime_s,
            agent_rss_kib: i.agent_rss_kib,
            interfaces: i
                .interfaces
                .into_iter()
                .map(|n| GuestNic {
                    name: n.name,
                    mac: n.mac,
                    up: n.up,
                    ipv4: n.ipv4,
                    ipv6: n.ipv6,
                })
                .collect(),
            session: i.session.map(|s| (*s).into()),
        }))
    }

    pub fn set_clipboard(&self, text: String) -> Result<(), FvError> {
        self.link.set_clipboard(&text).map_err(agent_err)
    }

    /// Transmet le réglage « presse-papiers partagé » à l'assistant de session Linux.
    pub fn set_clipboard_sharing(&self, enabled: bool) -> Result<(), FvError> {
        self.link.set_clipboard_sharing(enabled).map_err(agent_err)
    }

    pub fn shutdown(&self, reboot: bool) -> Result<(), FvError> {
        self.link.shutdown(reboot).map_err(agent_err)
    }

    pub fn request_resolution(&self, width: u32, height: u32) -> Result<(), FvError> {
        self.link
            .request_resolution(width, height)
            .map_err(agent_err)
    }

    /// Demande la mise à l'échelle de l'affichage de Windows (100, 125, … 200 %).
    pub fn set_display_scale(&self, percent: u32) -> Result<(), FvError> {
        self.link.set_display_scale(percent).map_err(agent_err)
    }

    /// Demande à l'agent de monter le dossier partagé configuré. `false` : rien à monter
    /// (aucun dossier, ou VM lancée sans la redirection SMB : redémarrage nécessaire).
    pub fn mount_share(&self) -> Result<bool, FvError> {
        self.link.mount_share().map_err(agent_err)
    }

    /// Demande à l'agent de démonter le lecteur `letter` (« Z »).
    pub fn unmount_share(&self, letter: String) -> Result<(), FvError> {
        let c = letter.trim().trim_end_matches(':').chars().next();
        let Some(c) = c.filter(|c| c.is_ascii_alphabetic()) else {
            return Err(FvError::InvalidConfig {
                message: fv_i18n::tr(format!("lettre de lecteur invalide : « {letter} »")),
            });
        };
        self.link
            .unmount_share(c.to_ascii_uppercase())
            .map_err(agent_err)
    }

    /// Le glisser-déposer est-il possible ? `None` si oui, sinon la raison (texte lisible :
    /// agent absent, Samba absent, VM à redémarrer).
    pub fn drop_unavailable_reason(&self) -> Option<String> {
        fv_i18n::tr_opt(self.link.drop_availability().err())
    }

    /// Prépare un dépôt : clone `file_urls` (URL `file://` du Finder ou chemins absolus) dans le
    /// partage de transfert (instantané sur APFS, copie ordinaire sinon). Bloquant : à appeler
    /// hors du fil principal.
    pub fn prepare_drop(&self, file_urls: Vec<String>) -> Result<DropTicket, FvError> {
        let t = self.link.prepare_drop(&file_urls).map_err(agent_err)?;
        Ok(DropTicket {
            id: t.id,
            unc_paths: t.unc_paths,
        })
    }

    /// Demande à l'agent de déposer `paths` au point `(x, y)` de l'écran Windows (pixels du
    /// framebuffer). Réponse : `AgentListener::on_drop_result`.
    pub fn drop_files(
        &self,
        id: String,
        x: i32,
        y: i32,
        paths: Vec<String>,
    ) -> Result<(), FvError> {
        self.link.drop_files(&id, x, y, paths).map_err(agent_err)
    }

    /// L'export de fichiers de Windows est-il possible ? `None` si oui, sinon la raison.
    pub fn export_unavailable_reason(&self) -> Option<String> {
        fv_i18n::tr_opt(self.link.export_availability().err())
    }

    /// Copie les fichiers du presse-papiers de Windows (`seq` de `on_clipboard_files`) dans la
    /// boîte d'envoi. Renvoie l'identifiant de l'export ; fin : `on_export_result`.
    pub fn export_clipboard_files(&self, seq: u64) -> Result<String, FvError> {
        self.link
            .export_files(fv_core::agent::ExportSource::Clipboard(seq))
            .map_err(agent_err)
    }

    /// Copie les fichiers du glisser Windows → Mac (`seq` de `on_drag_files`).
    pub fn export_drag_files(&self, seq: u64) -> Result<String, FvError> {
        self.link
            .export_files(fv_core::agent::ExportSource::Drag(seq))
            .map_err(agent_err)
    }

    /// Linux vers Mac : copie dans la boîte d'envoi les fichiers ou dossiers `paths` (chemins
    /// absolus dans l'invité, lus avec les droits de l'utilisateur principal). Renvoie
    /// l'identifiant de l'export ; fin : `on_export_result`.
    pub fn fetch_files(&self, paths: Vec<String>) -> Result<String, FvError> {
        self.link.fetch_files(&paths).map_err(agent_err)
    }

    pub fn export_cancel(&self, id: String) -> Result<(), FvError> {
        self.link.export_cancel(&id).map_err(agent_err)
    }

    /// Livre les éléments `names` d'un export terminé dans `dest_dir` (déplacement, noms
    /// uniques) ; renvoie les chemins créés. Bloquant : hors du fil principal.
    pub fn deliver_export(
        &self,
        id: String,
        names: Vec<String>,
        dest_dir: String,
    ) -> Result<Vec<String>, FvError> {
        self.link
            .deliver_export(&id, &names, std::path::Path::new(&dest_dir))
            .map(|v| v.into_iter().map(|p| p.display().to_string()).collect())
            .map_err(agent_err)
    }

    /// Livre l'élément `name` à l'emplacement exact `dest_path` (promesse de fichier du Finder).
    pub fn deliver_export_item(
        &self,
        id: String,
        name: String,
        dest_path: String,
    ) -> Result<(), FvError> {
        self.link
            .deliver_export_item(&id, &name, std::path::Path::new(&dest_path))
            .map_err(agent_err)
    }

    /// Chemin sur le Mac de l'élément `name` d'un export terminé (pour annoncer son URL).
    pub fn export_item_path(&self, id: String, name: String) -> Result<String, FvError> {
        self.link
            .export_item_path(&id, &name)
            .map(|p| p.display().to_string())
            .map_err(agent_err)
    }

    /// Supprime un export de la boîte d'envoi (livré, annulé ou abandonné).
    pub fn discard_export(&self, id: String) -> Result<(), FvError> {
        self.link.discard_export(&id).map_err(agent_err)
    }

    /// Glisser Windows → Mac : place la cible de glisser-déposer de l'agent en `(x, y)` (pixels
    /// de l'écran Windows). Réponse : `on_drag_files`.
    pub fn drag_probe(&self, seq: u64, x: i32, y: i32) -> Result<(), FvError> {
        self.link.drag_probe(seq, x, y).map_err(agent_err)
    }

    /// Fin du glisser côté Mac (`dropped` : déposé).
    pub fn drag_finish(&self, seq: u64, dropped: bool) -> Result<(), FvError> {
        self.link.drag_finish(seq, dropped).map_err(agent_err)
    }

    /// Copier-coller de fichiers Mac → Windows : clone les `file_urls` dans le partage de
    /// transfert et les place dans le presse-papiers de Windows. Bloquant (clonage) : hors du
    /// fil principal. Renvoie l'identifiant ; résultat : `on_clipboard_put_result`.
    pub fn put_clipboard_files(&self, file_urls: Vec<String>) -> Result<String, FvError> {
        self.link.put_clipboard_files(&file_urls).map_err(agent_err)
    }

    /// Mode Cohérence : active (ou désactive) le masquage de la barre des tâches et la zone de
    /// travail `work_area` (pixels Windows). À renvoyer toutes les 2 s environ tant que le mode
    /// dure : sans renouvellement pendant `lease_ms`, l'agent restaure tout lui-même, y compris
    /// `restore_size` (largeur, hauteur) s'il est donné.
    pub fn set_coherence(
        &self,
        enabled: bool,
        work_area: Option<PixelRect>,
        lease_ms: u32,
        restore_width: u32,
        restore_height: u32,
    ) -> Result<(), FvError> {
        let area = work_area.map(|r| fv_core::agent::Rect {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        });
        let restore = (restore_width > 0 && restore_height > 0).then_some(fv_core::agent::Size {
            width: restore_width,
            height: restore_height,
        });
        self.link
            .set_coherence(enabled, area, lease_ms, restore)
            .map_err(agent_err)
    }

    pub fn window_activate(&self, id: u64) -> Result<(), FvError> {
        self.link.window_activate(id).map_err(agent_err)
    }

    pub fn window_close(&self, id: u64) -> Result<(), FvError> {
        self.link.window_close(id).map_err(agent_err)
    }

    pub fn window_minimize(&self, id: u64) -> Result<(), FvError> {
        self.link.window_minimize(id).map_err(agent_err)
    }

    pub fn window_restore(&self, id: u64) -> Result<(), FvError> {
        self.link.window_restore(id).map_err(agent_err)
    }

    /// Demande la liste des fenêtres (réponse : `on_windows_update`).
    pub fn list_windows(&self) -> Result<(), FvError> {
        self.link.list_windows().map_err(agent_err)
    }

    /// Ouvre le menu Démarrer de Windows.
    pub fn start_menu(&self) -> Result<(), FvError> {
        self.link.start_menu().map_err(agent_err)
    }

    /// Met à jour l'agent invité si son empreinte diffère de l'exécutable embarqué (une seule
    /// tentative par exécutable et par connexion). Bloquant (quelques secondes) : hors du fil
    /// principal.
    pub fn update_agent_if_needed(&self) -> Result<AgentUpdateOutcome, FvError> {
        use fv_core::agent::UpdateCheck;
        let (updated, message) = match self.link.update_agent_if_needed().map_err(agent_err)? {
            UpdateCheck::UpToDate | UpdateCheck::NoExe | UpdateCheck::AlreadyTried => {
                (false, String::new())
            }
            UpdateCheck::Unsupported => (
                false,
                "agent trop ancien pour se mettre à jour seul : lancer Installer.cmd une dernière fois"
                    .to_string(),
            ),
            UpdateCheck::Updated(m) => (true, m),
        };
        Ok(AgentUpdateOutcome {
            updated,
            message: fv_i18n::tr(message),
        })
    }

    /// Le paquet du pilote 3D est-il disponible (embarqué dans l'app ou `target/guest`) ?
    pub fn gpu_driver_package_available(&self) -> bool {
        fv_backend::tools_media::find_gpu_driver_dir().is_some()
    }

    /// État du pilote 3D dans Windows (lecture seule). Bloquant : hors du fil principal.
    pub fn gpu_driver_status(&self) -> Result<GpuDriverInfo, FvError> {
        self.gpu_driver_op(fv_agent_proto::GpuDriverAction::Status, false)
    }

    /// Installe le pilote 3D dans Windows (envoi du paquet, certificat de test, mode test si
    /// `testsigning`, `pnputil`). Ne redémarre pas Windows (`reboot_required`). Bloquant (jusqu'à
    /// plusieurs minutes) : hors du fil principal. À n'appeler qu'après confirmation de l'utilisateur.
    pub fn install_gpu_driver(&self, testsigning: bool) -> Result<GpuDriverInfo, FvError> {
        self.gpu_driver_op(fv_agent_proto::GpuDriverAction::Install, testsigning)
    }

    /// Désinstalle le pilote 3D (retour au pilote 2D) ; `testsigning` désactive aussi le mode test.
    pub fn uninstall_gpu_driver(&self, testsigning: bool) -> Result<GpuDriverInfo, FvError> {
        self.gpu_driver_op(fv_agent_proto::GpuDriverAction::Uninstall, testsigning)
    }

    /// Mène l'opération 3D armée dans la configuration de la VM (installation puis vérification
    /// du pilote, ou désinstallation, voir `fv_core::gpu3d`) : à appeler quand la VM tourne et
    /// l'agent est connecté. Bloquant (jusqu'à ~10 min) : hors du fil principal.
    /// `Gpu3dRunResult.finished` : l'opération est terminée (sinon : annulée, occupée ou rien à
    /// faire) ; `error` : message de l'échec, déjà enregistré dans `VmInfo.gpu3d_error`.
    pub fn run_gpu3d_task(&self) -> Result<Gpu3dRunResult, FvError> {
        use fv_core::{Gpu3dOutcome, Gpu3dTimings};
        let out = Manager::new().run_gpu3d_task(
            &self.vm_name,
            &self.link,
            &std::sync::atomic::AtomicBool::new(false),
            Gpu3dTimings::default(),
            |_| {},
        )?;
        Ok(match out {
            Gpu3dOutcome::Installed(a) => Gpu3dRunResult {
                finished: true,
                error: None,
                message: fv_i18n::tr(format!("Pilote 3D installé et chargé : {a}")),
            },
            Gpu3dOutcome::Uninstalled => Gpu3dRunResult {
                finished: true,
                error: None,
                message: fv_i18n::tr("Pilote 3D désinstallé, VM repassée en 2D"),
            },
            Gpu3dOutcome::Failed(m) => Gpu3dRunResult {
                finished: true,
                error: Some(fv_i18n::tr(m.clone())),
                message: fv_i18n::tr(m),
            },
            Gpu3dOutcome::NothingToDo | Gpu3dOutcome::Busy | Gpu3dOutcome::Cancelled => {
                Gpu3dRunResult {
                    finished: false,
                    error: None,
                    message: String::new(),
                }
            }
        })
    }

    /// Ferme le lien (aussi fait à la libération de l'objet).
    pub fn close(&self) {
        self.link.close();
    }
}

impl AgentSession {
    fn gpu_driver_op(
        &self,
        action: fv_agent_proto::GpuDriverAction,
        testsigning: bool,
    ) -> Result<GpuDriverInfo, FvError> {
        use fv_agent_proto::GpuDriverAction;
        let r = self
            .link
            .gpu_driver(action, None, testsigning)
            .map_err(agent_err)?;
        if r.ok && action != GpuDriverAction::Status {
            let _ = Manager::new()
                .set_gpu_driver_installed(&self.vm_name, action == GpuDriverAction::Install);
        }
        Ok(r.into())
    }
}

fn agent_err(e: fv_core::agent::AgentError) -> FvError {
    match e {
        fv_core::agent::AgentError::NotConnected => FvError::NotRunning,
        other => FvError::Io {
            message: fv_i18n::tr(other.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_LOCK;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl AgentListener for Rec {
        fn on_connected(&self, i: AgentInfo) {
            self.0
                .lock()
                .unwrap()
                .push(format!("connected {}", i.hostname));
        }
        fn on_clipboard(&self, t: String) {
            self.0.lock().unwrap().push(format!("clip {t}"));
        }
        fn on_disconnected(&self) {
            self.0.lock().unwrap().push("disc".into());
        }
        fn on_resolution_result(&self, ok: bool, w: u32, h: u32, _: String) {
            self.0.lock().unwrap().push(format!("res {ok} {w}x{h}"));
        }
        fn on_scale_result(&self, ok: bool, p: u32) {
            self.0.lock().unwrap().push(format!("scale {ok} {p}"));
        }
        fn on_mount_result(&self, ok: bool, l: String, _: String) {
            self.0.lock().unwrap().push(format!("mount {ok} {l}"));
        }
        fn on_drop_result(&self, id: String, ok: bool, effect: u32, _: String) {
            self.0
                .lock()
                .unwrap()
                .push(format!("drop {id} {ok} {effect}"));
        }
        fn on_clipboard_files(&self, seq: u64, items: Vec<FileEntry>, total: u64, _: bool) {
            self.0
                .lock()
                .unwrap()
                .push(format!("files {seq} {} {total}", items.len()));
        }
        fn on_export_progress(&self, id: String, done: u64, total: u64) {
            self.0
                .lock()
                .unwrap()
                .push(format!("progress {id} {done}/{total}"));
        }
        fn on_export_result(&self, id: String, ok: bool, _: String, items: Vec<String>) {
            self.0
                .lock()
                .unwrap()
                .push(format!("export {id} {ok} {}", items.join(",")));
        }
        fn on_drag_files(&self, seq: u64, items: Vec<FileEntry>, _: u64) {
            self.0
                .lock()
                .unwrap()
                .push(format!("drag {seq} {}", items.len()));
        }
        fn on_clipboard_put_result(&self, id: String, ok: bool, _: String) {
            self.0.lock().unwrap().push(format!("put {id} {ok}"));
        }
        fn on_windows_update(&self, seq: u64, windows: Vec<WinInfo>) {
            self.0.lock().unwrap().push(format!(
                "windows {seq} {} {:?} {}",
                windows.len(),
                windows.first().map(|w| w.kind),
                windows.first().map_or(0, |w| w.rect.width)
            ));
        }
        fn on_window_icon(&self, id: u64, png: Vec<u8>) {
            self.0
                .lock()
                .unwrap()
                .push(format!("icon {id} {}", png.len()));
        }
        fn on_app_icon(&self, app_id: String, exe_path: String, png: Vec<u8>) {
            self.0
                .lock()
                .unwrap()
                .push(format!("appicon {app_id} {exe_path} {}", png.len()));
        }
        fn on_coherence_result(&self, ok: bool, enabled: bool, _: String) {
            self.0
                .lock()
                .unwrap()
                .push(format!("coherence {ok} {enabled}"));
        }
    }

    #[test]
    fn session_avec_faux_agent() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Chemin court : la limite des sockets Unix est de 104 octets.
        let dir = tempfile::Builder::new()
            .prefix("fa")
            .tempdir_in("/tmp")
            .unwrap();
        std::env::set_var("FV_HOME", dir.path());
        crate::tests::firmware_d_essai();
        let m = crate::FvManager::new();
        m.create_vm(crate::CreateVmRequest {
            name: "a".into(),
            iso_path: None,
            cpus: 1,
            memory_mib: 512,
            disk_gib: 1,
            secure_boot: false,
            unattended: false,
            gpu3d: false,
            linux: None,
        })
        .unwrap();
        let sock = dir.path().join("VMs/a.fvm/run/agent.sock");
        std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let rec = Arc::new(Rec::default());
        let s = AgentSession::open("a".into(), rec.clone()).unwrap();
        assert!(matches!(
            AgentSession::open("zz".into(), rec.clone()),
            Err(FvError::NotFound { .. })
        ));
        let (mut c, _) = listener.accept().unwrap();
        let mut buf = [0u8; 256];
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"type\":\"hello\""));
        c.write_all(
            b"{\"v\":1,\"type\":\"hello\",\"agent_version\":\"1\",\"os_version\":\"10\",\"hostname\":\"PC\",\"user\":\"u\"}\n{\"v\":1,\"type\":\"clipboard_changed\",\"text\":\"abc\"}\n",
        )
        .unwrap();
        for _ in 0..100 {
            if rec.0.lock().unwrap().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(*rec.0.lock().unwrap(), ["connected PC", "clip abc"]);
        assert!(s.is_agent_connected());
        s.set_clipboard("x".into()).unwrap();
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("clipboard_set"));
        // Glisser-déposer : indisponible sans redirection SMB (raison lisible), résultat relayé.
        assert!(s.drop_unavailable_reason().is_some());
        assert!(s.prepare_drop(vec!["/tmp".into()]).is_err());
        s.drop_files("ab".into(), 1, 2, vec![r"\\h\s\ab\f".into()])
            .unwrap();
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"type\":\"drop_files\""));
        c.write_all(
            b"{\"v\":1,\"type\":\"drop_result\",\"id\":\"ab\",\"ok\":true,\"effect\":1,\"message\":\"\"}\n",
        )
        .unwrap();
        for _ in 0..100 {
            if rec.0.lock().unwrap().len() >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(rec.0.lock().unwrap()[2], "drop ab true 1");
        // Fichiers de Windows : les événements 4b traversent l'interface, l'export est refusé
        // sans boîte d'envoi (VM non démarrée avec la redirection SMB).
        assert!(s.export_unavailable_reason().is_some());
        assert!(s.export_clipboard_files(1).is_err());
        s.drag_probe(3, 10, 20).unwrap();
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"type\":\"drag_probe\""));
        c.write_all(
            b"{\"v\":1,\"type\":\"clipboard_files\",\"seq\":4,\"items\":[{\"name\":\"a\",\"is_dir\":false,\"size\":1}],\"total_size\":1}\n\
{\"v\":1,\"type\":\"drag_files\",\"seq\":3,\"items\":[],\"total_size\":0}\n",
        )
        .unwrap();
        for _ in 0..100 {
            if rec.0.lock().unwrap().len() >= 5 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(rec.0.lock().unwrap()[3], "files 4 1 1");
        assert_eq!(rec.0.lock().unwrap()[4], "drag 3 0");
        // Cohérence : commande, liste des fenêtres, icône et réponse traversent l'interface.
        s.set_coherence(
            true,
            Some(PixelRect {
                x: 0,
                y: 40,
                width: 1000,
                height: 700,
            }),
            8000,
            1280,
            800,
        )
        .unwrap();
        let n = c.read(&mut buf).unwrap();
        let line = String::from_utf8_lossy(&buf[..n]).to_string();
        assert!(line.contains("\"type\":\"coherence\"") && line.contains("\"restore_size\""));
        s.window_activate(77).unwrap();
        let n = c.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"window_activate\""));
        c.write_all(
            b"{\"v\":1,\"type\":\"windows_update\",\"seq\":9,\"windows\":[{\"id\":77,\"pid\":1,\"title\":\"t\",\"rect\":{\"x\":1,\"y\":2,\"width\":300,\"height\":200},\"z\":0,\"kind\":\"menu\",\"owner\":0,\"topmost\":false,\"foreground\":true,\"minimized\":false}]}\n\
{\"v\":1,\"type\":\"window_icon\",\"id\":77,\"png_b64\":\"iVBORw0KGgoAAAANSUhEUgAAACAAAAAg\"}\n\
{\"v\":1,\"type\":\"coherence_result\",\"ok\":true,\"enabled\":true,\"message\":\"\"}\n",
        )
        .unwrap();
        for _ in 0..100 {
            if rec.0.lock().unwrap().len() >= 8 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(rec.0.lock().unwrap()[5], "windows 9 1 Some(Menu) 300");
        assert_eq!(rec.0.lock().unwrap()[6], "icon 77 24");
        assert_eq!(rec.0.lock().unwrap()[7], "coherence true true");
        s.close();
        assert!(matches!(
            s.set_clipboard("y".into()),
            Err(FvError::NotRunning)
        ));
    }
}
