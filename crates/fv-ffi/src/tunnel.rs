//! Tunnels Cloudflare et Tailscale exposés à Swift (étape 15f).

use fv_core::tunnel::{TailscaleState, ToolStatus, TsMode, TunnelInfo, TunnelKind, TunnelSpec};

use crate::{FvError, FvManager};

/// Un outil (`cloudflared`, `tailscale`) installé par l'utilisateur, ou non.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TunnelTool {
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
    /// Chemin choisi par l'utilisateur plutôt que détecté.
    pub configured: bool,
    /// Absent ou inutilisable : explication avec la commande d'installation suggérée.
    pub problem: Option<String>,
    /// Tailscale : `Running`, `Stopped`, `NeedsLogin`…
    pub backend_state: Option<String>,
    /// Tailscale : nom du Mac sur le tailnet.
    pub dns_name: Option<String>,
}

impl From<ToolStatus> for TunnelTool {
    fn from(t: ToolStatus) -> Self {
        let ts: Option<TailscaleState> = t.tailscale;
        Self {
            name: t.name,
            path: t.path,
            version: t.version,
            configured: t.configured,
            problem: fv_i18n::tr_opt(t.problem),
            backend_state: ts.as_ref().map(|s| s.backend.clone()),
            dns_name: ts
                .as_ref()
                .map(|s| s.dns_name.clone())
                .filter(|s| !s.is_empty()),
        }
    }
}

/// Un tunnel d'une VM, avec son état.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TunnelItem {
    pub id: String,
    pub vm: String,
    /// Carte de la VM, à partir de 0.
    pub nic: u32,
    /// `cloudflare-quick`, `cloudflare-named`, `tailscale-serve`, `tailscale-funnel`.
    pub kind: String,
    /// Tunnel nommé : nom d'hôte public.
    pub hostname: Option<String>,
    /// Tailscale : `tcp`, `https` ou `http`.
    pub mode: Option<String>,
    pub listen_port: Option<u16>,
    pub port: u16,
    pub https_backend: bool,
    /// Lancé avec la VM (« toujours ») ou à la demande.
    pub autostart: bool,
    /// `stopped`, `waiting`, `starting`, `connected`, `error`.
    pub state: String,
    pub url: Option<String>,
    pub detail: String,
    pub restarts: u32,
    pub vm_running: bool,
    pub tool_ok: bool,
    pub tool_problem: Option<String>,
    pub has_token: bool,
    /// Le service devient public sur Internet.
    pub is_public: bool,
    pub warning: Option<String>,
    /// Tunnel nommé : service à indiquer dans le tableau de bord Cloudflare.
    pub service_hint: Option<String>,
    pub log_path: String,
}

impl From<TunnelInfo> for TunnelItem {
    fn from(t: TunnelInfo) -> Self {
        let (hostname, mode, listen_port) = match &t.def.kind {
            TunnelKind::CloudflareNamed { hostname } => (Some(hostname.clone()), None, None),
            TunnelKind::TailscaleServe { mode, .. } => {
                (None, Some(mode.label().to_string()), t.def.ts_listen_port())
            }
            TunnelKind::CloudflareQuick => (None, None, None),
        };
        Self {
            id: t.def.id.clone(),
            vm: t.def.vm.clone(),
            nic: t.def.nic,
            kind: t.def.kind.label().into(),
            hostname,
            mode,
            listen_port,
            port: t.def.port,
            https_backend: t.def.https_backend,
            autostart: t.def.autostart,
            state: t.state,
            url: t.url,
            detail: fv_i18n::tr(t.detail),
            restarts: t.restarts,
            vm_running: t.vm_running,
            tool_ok: t.tool_ok,
            tool_problem: fv_i18n::tr_opt(t.tool_problem),
            has_token: t.has_token,
            is_public: t.def.kind.is_public(),
            warning: fv_i18n::tr_opt(t.warning),
            service_hint: fv_i18n::tr_opt(t.service_hint),
            log_path: t.log_path.to_string_lossy().into_owned(),
        }
    }
}

fn bad(msg: String) -> FvError {
    FvError::InvalidConfig {
        message: fv_i18n::tr(msg),
    }
}

#[uniffi::export]
impl FvManager {
    /// Détection de `cloudflared` et de `tailscale` (rien n'est installé ni téléchargé).
    pub fn tunnel_tools(&self) -> Result<Vec<TunnelTool>, FvError> {
        Ok(self
            .manager
            .tunnel_tools()?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Choisit le chemin d'un outil (`None` : détection automatique).
    pub fn set_tunnel_tool_path(&self, tool: String, path: Option<String>) -> Result<(), FvError> {
        Ok(self.manager.tunnel_set_tool_path(&tool, path.as_deref())?)
    }

    /// Tunnels d'une VM (ou de toutes).
    pub fn list_tunnels(&self, vm: Option<String>) -> Result<Vec<TunnelItem>, FvError> {
        Ok(self
            .manager
            .tunnel_list(vm.as_deref())?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Crée un tunnel. `kind` : `cloudflare-quick`, `cloudflare-named` (`hostname`, `token`),
    /// `tailscale-serve` (`mode` : tcp, https ou http ; `funnel` : public). L'exposition publique
    /// exige `confirm_public`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_tunnel(
        &self,
        vm: String,
        kind: String,
        port: u16,
        nic: u32,
        hostname: Option<String>,
        token: Option<String>,
        mode: Option<String>,
        listen_port: Option<u16>,
        funnel: bool,
        https_backend: bool,
        autostart: bool,
        confirm_public: bool,
    ) -> Result<TunnelItem, FvError> {
        let kind = match kind.as_str() {
            "cloudflare-quick" => TunnelKind::CloudflareQuick,
            "cloudflare-named" => TunnelKind::CloudflareNamed {
                hostname: hostname.ok_or_else(|| bad("nom d'hôte manquant".into()))?,
            },
            "tailscale-serve" => TunnelKind::TailscaleServe {
                mode: match mode.as_deref() {
                    None => {
                        if funnel {
                            TsMode::Https
                        } else {
                            TsMode::Tcp
                        }
                    }
                    Some(m) => {
                        TsMode::parse(m).ok_or_else(|| bad(format!("mode inconnu : {m}")))?
                    }
                },
                listen_port,
                funnel,
            },
            o => return Err(bad(format!("type de tunnel inconnu : {o}"))),
        };
        Ok(self
            .manager
            .tunnel_add(
                &vm,
                TunnelSpec {
                    kind,
                    port,
                    nic,
                    https_backend,
                    autostart,
                },
                token.as_deref(),
                confirm_public,
            )?
            .into())
    }

    pub fn remove_tunnel(&self, id: String) -> Result<(), FvError> {
        Ok(self.manager.tunnel_remove(&id)?)
    }

    pub fn start_tunnel(&self, id: String) -> Result<(), FvError> {
        Ok(self.manager.tunnel_start(&id)?)
    }

    pub fn stop_tunnel(&self, id: String) -> Result<(), FvError> {
        Ok(self.manager.tunnel_stop(&id)?)
    }

    pub fn set_tunnel_autostart(&self, id: String, autostart: bool) -> Result<(), FvError> {
        Ok(self.manager.tunnel_set_autostart(&id, autostart)?)
    }

    pub fn set_tunnel_token(&self, id: String, token: String) -> Result<(), FvError> {
        Ok(self.manager.tunnel_set_token(&id, &token)?)
    }

    pub fn tunnel_logs(&self, id: String, lines: u32) -> Result<Vec<String>, FvError> {
        Ok(self.manager.tunnel_logs(&id, lines as usize)?)
    }
}
