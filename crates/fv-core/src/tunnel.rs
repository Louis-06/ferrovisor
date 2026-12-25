//! Tunnels Cloudflare et Tailscale des VM (étape 15f). Les définitions vivent dans
//! `FV_HOME/tunnels.json`, les processus dans `fv-netd` (voir `fv_net::tunnel`), les jetons de
//! tunnels nommés au Trousseau macOS. Ferrovisor ne télécharge ni n'installe aucun outil.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use serde::Serialize;

use fv_net::def::{FwdProto, NetKind};
pub use fv_net::tunnel::{
    forward_label, log_path as tunnel_log_path, RunState, TailscaleState, TsMode, TunnelDef,
    TunnelKind, TunnelRuntime, CLOUDFLARED, TAILSCALE,
};
use fv_net::tunnel::{token_account, TunnelStore};

use crate::{CoreError, Manager};

fn e(s: impl Into<String>) -> CoreError {
    CoreError::Network(s.into())
}

/// Un outil installé (ou non) par l'utilisateur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolStatus {
    /// `cloudflared` ou `tailscale`.
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
    /// Chemin choisi par l'utilisateur plutôt que détecté.
    pub configured: bool,
    /// Si absent ou inutilisable : explication et commande d'installation suggérée.
    pub problem: Option<String>,
    /// Tailscale : état du démon (`Running`…), nom DNS et adresses du Mac sur le tailnet.
    pub tailscale: Option<TailscaleState>,
}

/// Ce qu'on demande pour créer un tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelSpec {
    pub kind: TunnelKind,
    /// Port TCP dans la VM.
    pub port: u16,
    /// Carte de la VM (0 = la première).
    pub nic: u32,
    pub https_backend: bool,
    /// Lancé avec la VM (« toujours ») ou seulement à la demande.
    pub autostart: bool,
}

/// Un tunnel avec son état.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TunnelInfo {
    pub def: TunnelDef,
    /// `stopped`, `waiting`, `starting`, `connected`, `error`.
    pub state: String,
    pub url: Option<String>,
    pub detail: String,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub target: Option<String>,
    pub vm_running: bool,
    /// L'outil nécessaire est-il utilisable ? Sinon `tool_problem` dit quoi faire.
    pub tool_ok: bool,
    pub tool_problem: Option<String>,
    /// Tunnel nommé : le jeton est-il au Trousseau ?
    pub has_token: bool,
    pub warning: Option<String>,
    /// Port à indiquer dans le tableau de bord Cloudflare (tunnel nommé) : `http://127.0.0.1:N`.
    pub service_hint: Option<String>,
    pub log_path: PathBuf,
}

fn state_name(s: RunState) -> &'static str {
    match s {
        RunState::Waiting => "waiting",
        RunState::Starting => "starting",
        RunState::Connected => "connected",
        RunState::Error => "error",
    }
}

fn free_local_port() -> Result<u16, CoreError> {
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|x| e(format!("aucun port local libre : {x}")))?;
    Ok(l.local_addr().map_err(|x| e(x.to_string()))?.port())
}

impl Manager {
    fn tunnel_store(&self) -> Result<TunnelStore, CoreError> {
        TunnelStore::load(&self.data_home()).map_err(e)
    }

    /// À tenir de la lecture à l'écriture de `tunnels.json`.
    fn edit_tunnels(&self) -> Result<fv_net::editlock::EditLock, CoreError> {
        self.edit_file("tunnels.lock")
    }

    fn save_tunnel_store(&self, s: &TunnelStore) -> Result<(), CoreError> {
        s.save(&self.data_home()).map_err(e)
    }

    /// Prévient le démon (s'il tourne) que `tunnels.json` a changé.
    fn tunnels_sync(&self) {
        if self.netd_running() {
            let _ = fv_net::client::request::<serde_json::Value>(
                &self.data_home(),
                fv_net::proto::Request::TunnelsSync,
            );
        }
    }

    /// État des deux outils (détection seulement : rien n'est installé ni téléchargé).
    pub fn tunnel_tools(&self) -> Result<Vec<ToolStatus>, CoreError> {
        let store = self.tunnel_store()?;
        Ok([CLOUDFLARED, TAILSCALE]
            .iter()
            .map(|t| {
                let configured = match *t {
                    CLOUDFLARED => store.tools.cloudflared.is_some(),
                    _ => store.tools.tailscale.is_some(),
                };
                match fv_net::tunnel::find_tool_in(&store, t) {
                    Ok(p) => {
                        let ts = (*t == TAILSCALE)
                            .then(|| fv_net::tunnel::tailscale_state(&p).ok())
                            .flatten();
                        let problem =
                            ts.as_ref().filter(|s| !s.running()).map(|s| {
                                format!(
                                "Tailscale n'est pas connecté (état : {}) : ouvrez l'app Tailscale",
                                if s.backend.is_empty() { "inconnu" } else { &s.backend }
                            )
                            });
                        ToolStatus {
                            name: t.to_string(),
                            version: fv_net::tunnel::tool_version(t, &p),
                            path: Some(p.to_string_lossy().into_owned()),
                            configured,
                            problem,
                            tailscale: ts,
                        }
                    }
                    Err(m) => ToolStatus {
                        name: t.to_string(),
                        path: None,
                        version: None,
                        configured,
                        problem: Some(m),
                        tailscale: None,
                    },
                }
            })
            .collect())
    }

    /// Chemin de l'outil choisi par l'utilisateur (`None` : détection automatique).
    pub fn tunnel_set_tool_path(&self, tool: &str, path: Option<&str>) -> Result<(), CoreError> {
        let _edit = self.edit_tunnels()?;
        let mut s = self.tunnel_store()?;
        if let Some(p) = path {
            fv_net::tunnel::find_tool(tool, Some(p)).map_err(e)?;
        }
        match tool {
            CLOUDFLARED => s.tools.cloudflared = path.map(String::from),
            TAILSCALE => s.tools.tailscale = path.map(String::from),
            _ => return Err(e("outil inconnu (cloudflared ou tailscale)")),
        }
        self.save_tunnel_store(&s)
    }

    fn runtimes(&self) -> Vec<TunnelRuntime> {
        if !self.netd_running() {
            return vec![];
        }
        // Après un redémarrage du démon, rend les jetons des tunnels nommés qu'il n'a plus.
        fv_net::client::resume_secrets(&self.data_home());
        fv_net::client::request(&self.data_home(), fv_net::proto::Request::TunnelStatuses)
            .unwrap_or_default()
    }

    fn tunnel_info(
        &self,
        store: &TunnelStore,
        def: &TunnelDef,
        rt: Option<&TunnelRuntime>,
        vm_running: bool,
    ) -> TunnelInfo {
        let tool = fv_net::tunnel::find_tool_in(store, def.kind.tool());
        let named = matches!(def.kind, TunnelKind::CloudflareNamed { .. });
        let (state, url, detail) = match rt {
            Some(r) => (
                state_name(r.state).to_string(),
                r.url.clone(),
                r.detail.clone(),
            ),
            None => (
                "stopped".into(),
                None,
                if vm_running {
                    String::new()
                } else {
                    "VM arrêtée".into()
                },
            ),
        };
        TunnelInfo {
            state,
            url,
            detail,
            pid: rt.and_then(|r| r.pid),
            restarts: rt.map_or(0, |r| r.restarts),
            target: rt.and_then(|r| r.target.clone()),
            vm_running,
            tool_ok: tool.is_ok(),
            tool_problem: tool.err(),
            has_token: named && fv_net::secret::exists(&token_account(&def.id)).unwrap_or(false),
            warning: def.warning(),
            service_hint: (named)
                .then(|| def.local_port.map(|p| format!("http://127.0.0.1:{p}")))
                .flatten(),
            log_path: tunnel_log_path(&self.data_home(), &def.vm, &def.id),
            def: def.clone(),
        }
    }

    /// Tunnels (d'une VM ou de toutes) avec leur état.
    pub fn tunnel_list(&self, vm: Option<&str>) -> Result<Vec<TunnelInfo>, CoreError> {
        let store = self.tunnel_store()?;
        let rts = self.runtimes();
        let mut out = Vec::new();
        for def in store
            .tunnels
            .iter()
            .filter(|t| vm.map_or(true, |v| v == t.vm))
        {
            let running = self
                .existing_bundle(&def.vm)
                .map(|b| self.backend.status(&b) != fv_backend::VmState::Stopped)
                .unwrap_or(false);
            out.push(self.tunnel_info(&store, def, rts.iter().find(|r| r.id == def.id), running));
        }
        Ok(out)
    }

    pub fn tunnel_get(&self, id: &str) -> Result<TunnelInfo, CoreError> {
        self.tunnel_list(None)?
            .into_iter()
            .find(|t| t.def.id == id)
            .ok_or_else(|| {
                e(format!(
                    "tunnel « {id} » inconnu (voir `fvctl tunnel list`)"
                ))
            })
    }

    /// Crée un tunnel pour la VM `vm`.
    ///
    /// - Exposition publique (Cloudflare, Tailscale Funnel) : refusée sans `confirm_public`.
    /// - L'outil doit être installé (rien n'est installé à sa place).
    /// - Réseaux Partagé et Interne : une redirection 127.0.0.1 est créée automatiquement vers la
    ///   VM. Pont et Hôte seul : le tunnel vise directement l'adresse de la VM (apprise par le démon).
    /// - Tunnel nommé : `token` obligatoire, rangé au Trousseau (jamais dans un fichier).
    pub fn tunnel_add(
        &self,
        vm: &str,
        spec: TunnelSpec,
        token: Option<&str>,
        confirm_public: bool,
    ) -> Result<TunnelInfo, CoreError> {
        let b = self.existing_bundle(vm)?;
        let config = b.load()?;
        if config.network.adapters.is_empty() {
            return Err(e(format!(
                "la VM « {vm} » est en mode réseau `user` historique : les tunnels exigent le réseau \
                 de Ferrovisor (migrez-la : fvctl network use {vm} partage)"
            )));
        }
        let adapter = config
            .network
            .adapters
            .get(spec.nic as usize)
            .ok_or_else(|| e(format!("la carte {} n'existe pas", spec.nic + 1)))?;
        let _edit = self.edit_tunnels()?;
        let mut store = self.tunnel_store()?;
        let mut def = TunnelDef {
            id: store.new_id(),
            vm: config.name.clone(),
            nic: spec.nic,
            kind: spec.kind,
            port: spec.port,
            https_backend: spec.https_backend,
            autostart: spec.autostart,
            local_port: None,
        };
        def.validate().map_err(e)?;
        if let Some(w) = def.warning() {
            if !confirm_public {
                return Err(e(format!(
                    "{w} Confirmez explicitement (fvctl : --confirm-public) pour créer ce tunnel."
                )));
            }
        }
        if let Err(m) = fv_net::tunnel::find_tool_in(&store, def.kind.tool()) {
            return Err(e(m));
        }
        let named = matches!(def.kind, TunnelKind::CloudflareNamed { .. });
        if named && token.map_or(true, |t| t.trim().is_empty()) {
            return Err(e(
                "tunnel nommé : le jeton est obligatoire (tableau de bord Cloudflare Zero Trust > \
                 Réseaux > Tunnels ; fvctl le lit sur l'entrée standard avec --token-stdin)",
            ));
        }
        let net_def = self
            .network_show(&adapter.network)
            .map(|s| s.def)
            .map_err(|x| e(format!("réseau « {} » : {x}", adapter.network)))?;
        let passive = net_def.kind.is_passive();
        // Redirection locale automatique (réseaux avec passerelle).
        let mut created_fwd: Option<u16> = None;
        if !passive {
            if !matches!(net_def.kind, NetKind::Shared | NetKind::Internal) {
                return Err(e(
                    "les tunnels ne servent que sur les réseaux Partagé, Interne, Pont et Hôte seul",
                ));
            }
            let lp = free_local_port()?;
            self.forward_add_labeled(
                &adapter.network,
                lp,
                vm,
                spec.port,
                Some(forward_label(&def.id)),
            )?;
            def.local_port = Some(lp);
            created_fwd = Some(lp);
        }
        let undo = |m: &Manager| {
            if let Some(lp) = created_fwd {
                let _ = m.forward_remove_internal(FwdProto::Tcp, lp);
            }
        };
        if let Err(m) = store.add(def.clone()) {
            undo(self);
            return Err(e(m));
        }
        if named {
            if let Err(m) =
                fv_net::secret::set(&token_account(&def.id), token.unwrap_or_default().trim())
            {
                undo(self);
                return Err(e(format!("Trousseau : {m}")));
            }
        }
        if let Err(m) = self.save_tunnel_store(&store) {
            undo(self);
            let _ = fv_net::secret::delete(&token_account(&def.id));
            return Err(m);
        }
        let running = self.backend.status(&b) != fv_backend::VmState::Stopped;
        let info = self.tunnel_info(&store, &def, None, running);
        // VM déjà en marche et tunnel « toujours » : on le lance tout de suite.
        if running && def.autostart {
            let _ = self.tunnel_start(&def.id);
        }
        Ok(info)
    }

    /// Supprime un tunnel : arrêt, redirection créée pour lui, jeton du Trousseau, journal.
    pub fn tunnel_remove(&self, id: &str) -> Result<(), CoreError> {
        let _edit = self.edit_tunnels()?;
        let mut store = self.tunnel_store()?;
        let def = store.remove(id).map_err(e)?;
        self.save_tunnel_store(&store)?;
        self.tunnels_sync();
        self.tunnel_cleanup(&def);
        Ok(())
    }

    fn tunnel_cleanup(&self, def: &TunnelDef) {
        if let Some(lp) = def.local_port {
            let _ = self.forward_remove_internal(FwdProto::Tcp, lp);
        }
        let _ = fv_net::secret::delete(&token_account(&def.id));
        let _ = std::fs::remove_file(tunnel_log_path(&self.data_home(), &def.vm, &def.id));
    }

    /// Supprime tous les tunnels d'une VM (VM supprimée).
    pub(crate) fn tunnels_purge_vm(&self, vm: &str) {
        // VM supprimée quoi qu'il arrive : on nettoie même si le verrou reste pris.
        let _edit = self.edit_tunnels().ok();
        let Ok(mut store) = self.tunnel_store() else {
            return;
        };
        let (gone, keep): (Vec<_>, Vec<_>) = store.tunnels.drain(..).partition(|t| t.vm == vm);
        if gone.is_empty() {
            return;
        }
        store.tunnels = keep;
        if self.save_tunnel_store(&store).is_ok() {
            self.tunnels_sync();
            for d in &gone {
                self.tunnel_cleanup(d);
            }
        }
    }

    /// Les cartes (réseau) de ces tunnels changeraient-elles ? Refus si oui (voir `edit_nics`).
    pub(crate) fn tunnels_block_nic_change(
        &self,
        vm: &str,
        before: &[(String, String)],
        after: &[(String, String)],
    ) -> Result<(), CoreError> {
        let store = self.tunnel_store()?;
        for t in store.of_vm(vm) {
            let i = t.nic as usize;
            let same = before
                .get(i)
                .zip(after.get(i))
                .is_some_and(|(a, b)| a.0 == b.0);
            if !same {
                return Err(e(format!(
                    "le tunnel {} ({}) est lié à la carte {} de la VM : supprimez-le d'abord \
                     (fvctl tunnel remove {})",
                    t.id,
                    t.kind.label(),
                    i + 1,
                    t.id
                )));
            }
        }
        Ok(())
    }

    /// Lance un tunnel maintenant (la VM doit tourner).
    pub fn tunnel_start(&self, id: &str) -> Result<(), CoreError> {
        let store = self.tunnel_store()?;
        let def = store
            .get(id)
            .ok_or_else(|| e(format!("tunnel « {id} » inconnu")))?
            .clone();
        let b = self.existing_bundle(&def.vm)?;
        if self.backend.status(&b) == fv_backend::VmState::Stopped || !self.netd_running() {
            return Err(e(format!(
                "la VM « {} » n'est pas démarrée : un tunnel ne tourne que pendant que la VM tourne",
                def.vm
            )));
        }
        let token = if matches!(def.kind, TunnelKind::CloudflareNamed { .. }) {
            Some(fv_net::egress::Secret(
                fv_net::secret::get_timeout(&token_account(id), std::time::Duration::from_secs(15))
                    .map_err(|x| e(format!("Trousseau : {x}")))?
                    .ok_or_else(|| {
                        e("jeton absent du Trousseau (fvctl tunnel set-token <id> --token-stdin)")
                    })?,
            ))
        } else {
            None
        };
        fv_net::client::request::<serde_json::Value>(
            &self.data_home(),
            fv_net::proto::Request::TunnelStart {
                id: id.into(),
                token,
            },
        )
        .map_err(e)?;
        Ok(())
    }

    pub fn tunnel_stop(&self, id: &str) -> Result<(), CoreError> {
        self.tunnel_store()?
            .get(id)
            .ok_or_else(|| e(format!("tunnel « {id} » inconnu")))?;
        if self.netd_running() {
            fv_net::client::request::<serde_json::Value>(
                &self.data_home(),
                fv_net::proto::Request::TunnelStop { id: id.into() },
            )
            .map_err(e)?;
        }
        Ok(())
    }

    /// Passe un tunnel de « toujours » à « à la demande » (ou l'inverse).
    pub fn tunnel_set_autostart(&self, id: &str, autostart: bool) -> Result<(), CoreError> {
        let _edit = self.edit_tunnels()?;
        let mut s = self.tunnel_store()?;
        s.tunnels
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| e(format!("tunnel « {id} » inconnu")))?
            .autostart = autostart;
        self.save_tunnel_store(&s)
    }

    /// Remplace le jeton d'un tunnel nommé (Trousseau).
    pub fn tunnel_set_token(&self, id: &str, token: &str) -> Result<(), CoreError> {
        let s = self.tunnel_store()?;
        let d = s
            .get(id)
            .ok_or_else(|| e(format!("tunnel « {id} » inconnu")))?;
        if !matches!(d.kind, TunnelKind::CloudflareNamed { .. }) {
            return Err(e("seuls les tunnels nommés Cloudflare ont un jeton"));
        }
        if token.trim().is_empty() {
            return Err(e("jeton vide"));
        }
        fv_net::secret::set(&token_account(id), token.trim())
            .map_err(|x| e(format!("Trousseau : {x}")))
    }

    /// Dernières lignes du journal d'un tunnel.
    pub fn tunnel_logs(&self, id: &str, lines: usize) -> Result<Vec<String>, CoreError> {
        let s = self.tunnel_store()?;
        let d = s
            .get(id)
            .ok_or_else(|| e(format!("tunnel « {id} » inconnu")))?;
        Ok(fv_net::tunnel::tail_log(
            &tunnel_log_path(&self.data_home(), &d.vm, &d.id),
            lines,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req};
    use std::os::unix::fs::PermissionsExt;

    fn fake_tool(dir: &std::path::Path, name: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn quick(port: u16) -> TunnelSpec {
        TunnelSpec {
            kind: TunnelKind::CloudflareQuick,
            port,
            nic: 0,
            https_backend: false,
            autostart: true,
        }
    }

    #[test]
    fn ajout_exige_outil_et_confirmation_puis_redirection_auto() {
        std::env::set_var("FV_SECRET_BACKEND", "memory");
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("web")).unwrap();
        // Outil absent : message d'installation, rien d'installé ni de créé.
        m.tunnel_set_tool_path(CLOUDFLARED, None).unwrap();
        std::env::set_var("FV_CLOUDFLARED", "/nulle/part");
        let err = m
            .tunnel_add("web", quick(80), None, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("inutilisable"), "{err}");
        std::env::remove_var("FV_CLOUDFLARED");
        let tool = fake_tool(d.path(), "cloudflared");
        m.tunnel_set_tool_path(CLOUDFLARED, Some(&tool)).unwrap();
        // Public : confirmation obligatoire.
        let err = m
            .tunnel_add("web", quick(80), None, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("PUBLIC") && err.contains("--confirm-public"),
            "{err}"
        );
        assert!(m.tunnel_list(None).unwrap().is_empty());
        let t = m.tunnel_add("web", quick(80), None, true).unwrap();
        let lp = t.def.local_port.expect("redirection locale automatique");
        assert_eq!(t.state, "stopped");
        assert!(t.tool_ok && t.warning.is_some());
        let f = m.forward_list(None).unwrap();
        assert_eq!(f.len(), 1);
        let fw = &f[0].1.forward;
        assert_eq!(
            (fw.port, fw.target.as_str(), fw.target_port),
            (lp, "web", 80)
        );
        assert_eq!(fw.listen, Ipv4Addr::LOCALHOST, "127.0.0.1 seulement");
        assert_eq!(fw.label.as_deref(), Some(forward_label(&t.def.id).as_str()));
        // La redirection d'un tunnel ne se retire pas à la main.
        let err = m.forward_remove(FwdProto::Tcp, lp).unwrap_err().to_string();
        assert!(err.contains("tunnel"), "{err}");
        // Doublon refusé.
        assert!(m.tunnel_add("web", quick(80), None, true).is_err());
        assert_eq!(
            m.forward_list(None).unwrap().len(),
            1,
            "pas de redirection orpheline"
        );
        // Pas de tunnel sans VM démarrée.
        assert!(m
            .tunnel_start(&t.def.id)
            .unwrap_err()
            .to_string()
            .contains("pas démarrée"));
        // La carte du tunnel ne peut pas changer de réseau.
        m.network_create("lab", NetKind::Isolated, None, Some(true))
            .unwrap();
        let err = m.vm_nic_set("web", 0, "lab").unwrap_err().to_string();
        assert!(err.contains("supprimez-le"), "{err}");
        m.tunnel_remove(&t.def.id).unwrap();
        assert!(m.forward_list(None).unwrap().is_empty());
        assert!(m.tunnel_list(None).unwrap().is_empty());
        m.vm_nic_set("web", 0, "lab").unwrap();
    }

    #[test]
    fn tunnel_nomme_jeton_au_trousseau_jamais_dans_le_fichier() {
        std::env::set_var("FV_SECRET_BACKEND", "memory");
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("web")).unwrap();
        let tool = fake_tool(d.path(), "cloudflared");
        m.tunnel_set_tool_path(CLOUDFLARED, Some(&tool)).unwrap();
        let spec = TunnelSpec {
            kind: TunnelKind::CloudflareNamed {
                hostname: "app.exemple.fr".into(),
            },
            port: 8080,
            nic: 0,
            https_backend: false,
            autostart: false,
        };
        let err = m
            .tunnel_add("web", spec.clone(), None, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("jeton"), "{err}");
        let t = m
            .tunnel_add("web", spec, Some("eyJhIjoiVE9LRU5TRUNSRVQifQ"), true)
            .unwrap();
        assert!(t.has_token);
        assert!(t
            .service_hint
            .as_deref()
            .unwrap()
            .starts_with("http://127.0.0.1:"));
        let json = std::fs::read_to_string(d.path().join("tunnels.json")).unwrap_or_else(|_| {
            // `manager` utilise un sous-dossier : cherche le fichier là où le cœur l'écrit.
            std::fs::read_to_string(m.data_home().join("tunnels.json")).unwrap()
        });
        assert!(
            !json.contains("eyJhIjoi"),
            "jeton absent de tunnels.json : {json}"
        );
        assert_eq!(
            fv_net::secret::get(&token_account(&t.def.id))
                .unwrap()
                .as_deref(),
            Some("eyJhIjoiVE9LRU5TRUNSRVQifQ")
        );
        m.tunnel_remove(&t.def.id).unwrap();
        assert!(fv_net::secret::get(&token_account(&t.def.id))
            .unwrap()
            .is_none());
    }

    #[test]
    fn suppression_de_la_vm_retire_ses_tunnels() {
        std::env::set_var("FV_SECRET_BACKEND", "memory");
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("web")).unwrap();
        m.create(req("autre")).unwrap();
        let tool = fake_tool(d.path(), "cloudflared");
        m.tunnel_set_tool_path(CLOUDFLARED, Some(&tool)).unwrap();
        m.tunnel_add("web", quick(80), None, true).unwrap();
        m.tunnel_add("autre", quick(80), None, true).unwrap();
        m.delete("web").unwrap();
        let l = m.tunnel_list(None).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].def.vm, "autre");
        assert_eq!(m.forward_list(None).unwrap().len(), 1);
    }

    #[test]
    fn tailscale_funnel_exige_confirmation_et_https() {
        std::env::set_var("FV_SECRET_BACKEND", "memory");
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("web")).unwrap();
        let tool = fake_tool(d.path(), "tailscale");
        m.tunnel_set_tool_path(TAILSCALE, Some(&tool)).unwrap();
        let mut spec = TunnelSpec {
            kind: TunnelKind::TailscaleServe {
                mode: TsMode::Https,
                listen_port: None,
                funnel: true,
            },
            port: 8080,
            nic: 0,
            https_backend: false,
            autostart: false,
        };
        let err = m
            .tunnel_add("web", spec.clone(), None, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("PUBLIC"), "{err}");
        // Serve simple (tailnet) : aucune confirmation requise.
        spec.kind = TunnelKind::TailscaleServe {
            mode: TsMode::Tcp,
            listen_port: None,
            funnel: false,
        };
        let t = m.tunnel_add("web", spec, None, false).unwrap();
        assert!(t.warning.is_none());
        assert_eq!(t.def.ts_listen_port(), Some(8080));
    }
}
