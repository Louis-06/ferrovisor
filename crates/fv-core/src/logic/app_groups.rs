//! Cohérence, phase 6b : une icône du Dock par application Windows. Logique pure (descendue de
//! Swift, étape 19h, lot 3) : regroupement des fenêtres en applications (clé d'application),
//! choix de la fenêtre à ramener devant, et planification de la vie des relais du Dock (quand en
//! lancer ou en arrêter un).

use std::collections::{BTreeMap, BTreeSet};

use fv_agent_proto::{app_key, WindowInfo, WindowKind};

/// Une fenêtre d'une application Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppWindow {
    pub id: u64,
    pub title: String,
    /// Rang Z (0 = au-dessus de toutes les fenêtres de Windows).
    pub z: u32,
    pub minimized: bool,
    /// Boîte de dialogue ou fenêtre possédée par une autre : pas listée dans le menu du Dock.
    pub owned: bool,
    pub foreground: bool,
}

/// Fenêtre à ramener devant quand on active l'application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationTarget {
    pub id: u64,
    /// La fenêtre est réduite : il faut la restaurer.
    pub restore: bool,
}

/// Une application Windows et ses fenêtres (de la plus récente à la plus ancienne : ordre Z).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppGroup {
    pub key: String,
    pub name: String,
    pub exe_path: String,
    pub app_id: String,
    pub windows: Vec<AppWindow>,
}

impl AppGroup {
    /// Fenêtres du menu du Dock : les fenêtres principales (les boîtes de dialogue seulement
    /// s'il n'y a rien d'autre).
    pub fn menu_windows(&self) -> Vec<AppWindow> {
        let main: Vec<AppWindow> = self.windows.iter().filter(|w| !w.owned).cloned().collect();
        if main.is_empty() {
            self.windows.clone()
        } else {
            main
        }
    }

    /// La fenêtre la plus récente de l'application : celle du dessus, hors réduites ; à défaut,
    /// la réduite la plus récente (à restaurer).
    pub fn activation_target(&self) -> Option<ActivationTarget> {
        if let Some(w) = self.windows.iter().find(|w| !w.minimized) {
            return Some(ActivationTarget {
                id: w.id,
                restore: false,
            });
        }
        self.windows.first().map(|w| ActivationTarget {
            id: w.id,
            restore: true,
        })
    }

    /// Fenêtres à fermer pour quitter l'application : les boîtes de dialogue d'abord, puis les
    /// fenêtres principales.
    pub fn close_order(&self) -> Vec<u64> {
        let owned = self.windows.iter().filter(|w| w.owned).map(|w| w.id);
        let main = self.windows.iter().filter(|w| !w.owned).map(|w| w.id);
        owned.chain(main).collect()
    }
}

/// Applications présentes dans une liste de fenêtres, la plus récente (fenêtre la plus haute)
/// d'abord. Seules les fenêtres `normal` et `dialog` ayant une application comptent : bureau,
/// barre système, menus, info-bulles et panneaux du shell sont ignorés.
pub fn groups_from(list: &[WindowInfo]) -> Vec<AppGroup> {
    let mut sorted: Vec<&WindowInfo> = list.iter().collect();
    sorted.sort_by_key(|w| w.z); // tri stable : l'ordre d'arrivée départage les égalités
    let mut order: Vec<String> = Vec::new();
    let mut by_key: BTreeMap<String, Vec<&WindowInfo>> = BTreeMap::new();
    for w in sorted {
        if !matches!(w.kind, WindowKind::Normal | WindowKind::Dialog) {
            continue;
        }
        let Some(key) = app_key(&w.app_id, &w.exe_path) else {
            continue;
        };
        let entry = by_key.entry(key.clone()).or_default();
        if entry.is_empty() {
            order.push(key);
        }
        entry.push(w);
    }
    order
        .into_iter()
        .map(|key| {
            let ws = &by_key[&key];
            let first = ws[0];
            let names: Vec<&str> = ws.iter().map(|w| w.app_name.as_str()).collect();
            AppGroup {
                key,
                name: display_name(&names, &first.exe_path),
                exe_path: first.exe_path.clone(),
                app_id: first.app_id.clone(),
                windows: ws
                    .iter()
                    .map(|w| AppWindow {
                        id: w.id,
                        title: w.title.clone(),
                        z: w.z,
                        minimized: w.minimized,
                        owned: w.owner != 0,
                        foreground: w.foreground,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Nom affiché : le premier nom non vide annoncé par l'agent, sinon le nom du fichier de
/// l'exécutable (sans extension).
pub fn display_name(names: &[&str], exe_path: &str) -> String {
    if let Some(n) = names.iter().map(|n| n.trim()).find(|n| !n.is_empty()) {
        return n.to_string();
    }
    let file = exe_path
        .split(['\\', '/'])
        .rfind(|s| !s.is_empty())
        .unwrap_or("");
    let stem = match file.rfind('.') {
        Some(i) => &file[..i],
        None => file,
    };
    if stem.is_empty() {
        "Application Windows".to_string()
    } else {
        stem.to_string()
    }
}

/// Action sur un relais du Dock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyAction {
    Launch(String),
    Quit(String),
}

/// Décide quand lancer et arrêter les relais du Dock (temps en secondes, injecté : testable).
/// - Un relais se lance quand l'application existe depuis `launch_delay` (une fenêtre qui
///   clignote n'a pas d'icône) et que son icône est arrivée, ou après `icon_wait` sans elle.
/// - Il s'arrête quand l'application n'a plus de fenêtre depuis `quit_grace`.
/// - Un relais qui disparaît de lui-même (arrêt forcé par l'utilisateur) n'est pas relancé tant
///   que l'application n'a pas fermé toutes ses fenêtres.
#[derive(Debug, Clone)]
pub struct ProxyPlanner {
    pub launch_delay: f64,
    pub icon_wait: f64,
    pub quit_grace: f64,
    pub max_proxies: usize,
    first_seen: BTreeMap<String, f64>,
    last_seen: BTreeMap<String, f64>,
    running: BTreeSet<String>,
    dismissed: BTreeSet<String>,
}

impl Default for ProxyPlanner {
    fn default() -> Self {
        Self {
            launch_delay: 0.3,
            icon_wait: 1.5,
            quit_grace: 1.2,
            max_proxies: 24,
            first_seen: BTreeMap::new(),
            last_seen: BTreeMap::new(),
            running: BTreeSet::new(),
            dismissed: BTreeSet::new(),
        }
    }
}

impl ProxyPlanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clés des relais en cours (ordre alphabétique).
    pub fn running(&self) -> Vec<String> {
        self.running.iter().cloned().collect()
    }

    /// `present` : clés des applications ayant des fenêtres (ordre de récence) ; `icon_ready` :
    /// celles dont l'icône est connue.
    pub fn step(
        &mut self,
        now: f64,
        present: &[String],
        icon_ready: &BTreeSet<String>,
    ) -> Vec<ProxyAction> {
        let mut actions = Vec::new();
        let present_set: BTreeSet<&String> = present.iter().collect();
        for key in present {
            self.last_seen.insert(key.clone(), now);
            self.first_seen.entry(key.clone()).or_insert(now);
        }
        let gone: Vec<String> = self
            .last_seen
            .keys()
            .filter(|k| !present_set.contains(k))
            .cloned()
            .collect();
        for key in gone {
            let last = self.last_seen[&key];
            if now - last < self.quit_grace {
                continue;
            }
            if self.running.remove(&key) {
                actions.push(ProxyAction::Quit(key.clone()));
            }
            self.last_seen.remove(&key);
            self.first_seen.remove(&key);
            self.dismissed.remove(&key);
        }
        for key in present {
            if self.running.contains(key) || self.dismissed.contains(key) {
                continue;
            }
            let Some(first) = self.first_seen.get(key).copied() else {
                continue;
            };
            if self.running.len() >= self.max_proxies {
                continue;
            }
            let age = now - first;
            if age >= self.launch_delay && (icon_ready.contains(key) || age >= self.icon_wait) {
                self.running.insert(key.clone());
                actions.push(ProxyAction::Launch(key.clone()));
            }
        }
        actions
    }

    /// Le relais de `key` a disparu sans qu'on le lui demande (ou n'a pas pu démarrer).
    pub fn exited(&mut self, key: &str) {
        if !self.running.remove(key) {
            return;
        }
        if self.last_seen.contains_key(key) {
            self.dismissed.insert(key.to_string());
        }
    }

    /// Tout est à arrêter (fin de la Cohérence) : clés des relais en cours.
    pub fn stop_all(&mut self) -> Vec<String> {
        let keys: Vec<String> = self.running.iter().cloned().collect();
        self.running.clear();
        self.first_seen.clear();
        self.last_seen.clear();
        self.dismissed.clear();
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_agent_proto::{Margins, Rect};

    #[allow(clippy::too_many_arguments)]
    fn win(
        id: u64,
        z: u32,
        exe: &str,
        name: &str,
        app_id: &str,
        kind: WindowKind,
        owner: u64,
        minimized: bool,
    ) -> WindowInfo {
        WindowInfo {
            id,
            pid: 1,
            title: format!("w{id}"),
            rect: Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            z,
            kind,
            owner,
            topmost: false,
            foreground: false,
            minimized,
            grab: Margins::default(),
            exe_path: exe.into(),
            app_name: name.into(),
            app_id: app_id.into(),
        }
    }

    fn w(id: u64, z: u32, exe: &str) -> WindowInfo {
        win(id, z, exe, "", "", WindowKind::Normal, 0, false)
    }

    const NOTEPAD: &str = r"C:\Windows\notepad.exe";
    const EDGE: &str = r"C:\Program Files\Edge\msedge.exe";

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cle_d_application() {
        assert_eq!(app_key("A!B", NOTEPAD).as_deref(), Some("id:A!B"));
        assert_eq!(
            app_key("", r"C:\Windows\Notepad.EXE").as_deref(),
            Some(r"exe:c:\windows\notepad.exe")
        );
        assert_eq!(app_key("", ""), None);
    }

    #[test]
    fn regroupe_par_application_et_ignore_le_reste() {
        let list = vec![
            win(
                1,
                0,
                NOTEPAD,
                "Bloc-notes",
                "",
                WindowKind::Normal,
                0,
                false,
            ),
            win(2, 1, NOTEPAD, "", "", WindowKind::Menu, 0, false), // menu : ignoré
            w(3, 2, ""),                                            // bureau : sans application
            win(4, 3, EDGE, "Edge", "", WindowKind::Normal, 0, false),
            win(
                5,
                4,
                r"C:\WINDOWS\NOTEPAD.EXE",
                "Bloc-notes",
                "",
                WindowKind::Normal,
                0,
                false,
            ), // même exe, casse différente
            win(6, 5, EDGE, "", "", WindowKind::Tooltip, 0, false),
            win(7, 6, EDGE, "", "", WindowKind::Popup, 0, false),
        ];
        let groups = groups_from(&list);
        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Bloc-notes", "Edge"]);
        let ids = |g: &AppGroup| g.windows.iter().map(|w| w.id).collect::<Vec<_>>();
        assert_eq!(ids(&groups[0]), [1, 5]);
        assert_eq!(ids(&groups[1]), [4]);
    }

    #[test]
    fn une_icone_par_app_id_meme_avec_plusieurs_executables() {
        let list = vec![
            win(
                1,
                0,
                EDGE,
                "Edge",
                "Chrome._crx_pwa",
                WindowKind::Normal,
                0,
                false,
            ),
            win(2, 1, EDGE, "Edge", "", WindowKind::Normal, 0, false),
            win(
                3,
                2,
                EDGE,
                "Edge",
                "Chrome._crx_pwa",
                WindowKind::Normal,
                0,
                false,
            ),
        ];
        let groups = groups_from(&list);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].key, "id:Chrome._crx_pwa");
        assert_eq!(
            groups[0].windows.iter().map(|w| w.id).collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(groups[1].key.starts_with("exe:"));
        assert_eq!(
            groups[1].windows.iter().map(|w| w.id).collect::<Vec<_>>(),
            [2]
        );
    }

    #[test]
    fn ordre_des_applications_par_recence() {
        let list = vec![w(1, 5, "a.exe"), w(2, 1, "b.exe"), w(3, 3, "c.exe")];
        let paths: Vec<String> = groups_from(&list).into_iter().map(|g| g.exe_path).collect();
        assert_eq!(paths, ["b.exe", "c.exe", "a.exe"]);
    }

    #[test]
    fn nom_d_application() {
        assert_eq!(display_name(&["", "  Bloc-notes "], NOTEPAD), "Bloc-notes");
        assert_eq!(display_name(&[""], NOTEPAD), "notepad");
        assert_eq!(display_name(&[], "/usr/bin/tool.exe"), "tool");
        assert_eq!(display_name(&[], ""), "Application Windows");
    }

    #[test]
    fn fenetre_a_activer_et_restauration() {
        let g = &groups_from(&[
            win(1, 4, NOTEPAD, "", "", WindowKind::Normal, 0, true),
            win(2, 2, NOTEPAD, "", "", WindowKind::Normal, 0, false),
            win(3, 1, NOTEPAD, "", "", WindowKind::Normal, 0, true),
        ])[0];
        // La plus haute non réduite l'emporte sur une réduite plus haute.
        assert_eq!(
            g.activation_target(),
            Some(ActivationTarget {
                id: 2,
                restore: false
            })
        );
        let tout = &groups_from(&[
            win(1, 4, NOTEPAD, "", "", WindowKind::Normal, 0, true),
            win(3, 1, NOTEPAD, "", "", WindowKind::Normal, 0, true),
        ])[0];
        // Tout est réduit : la plus récente (z le plus petit), à restaurer.
        assert_eq!(
            tout.activation_target(),
            Some(ActivationTarget {
                id: 3,
                restore: true
            })
        );
        let vide = AppGroup {
            key: "k".into(),
            name: "n".into(),
            exe_path: String::new(),
            app_id: String::new(),
            windows: vec![],
        };
        assert_eq!(vide.activation_target(), None);
    }

    #[test]
    fn dialogues_pas_dans_le_menu_et_fermes_en_premier() {
        let g = &groups_from(&[
            win(10, 0, NOTEPAD, "", "", WindowKind::Dialog, 11, false),
            w(11, 1, NOTEPAD),
            w(12, 2, NOTEPAD),
        ])[0];
        let menu: Vec<u64> = g.menu_windows().iter().map(|w| w.id).collect();
        assert_eq!(menu, [11, 12]);
        assert_eq!(g.close_order(), [10, 11, 12]);
        // Le dialogue est la fenêtre du dessus : c'est elle qu'on ramène devant.
        assert_eq!(g.activation_target().map(|t| t.id), Some(10));
        assert_eq!(g.name, "notepad");
    }

    #[test]
    fn seul_dialogue_dans_le_menu() {
        let g = &groups_from(&[win(10, 0, NOTEPAD, "", "", WindowKind::Dialog, 99, false)])[0];
        let menu: Vec<u64> = g.menu_windows().iter().map(|w| w.id).collect();
        assert_eq!(menu, [10]);
    }

    #[test]
    fn lance_apres_le_delai_et_quand_l_icone_est_la() {
        let mut p = ProxyPlanner::new();
        let a = strs(&["a"]);
        let ready = set(&["a"]);
        assert_eq!(p.step(0.0, &a, &ready), []); // trop tôt
        assert_eq!(p.step(0.2, &a, &ready), []);
        assert_eq!(p.step(0.35, &a, &ready), [ProxyAction::Launch("a".into())]);
        assert_eq!(p.step(0.5, &a, &ready), []); // une seule fois
    }

    #[test]
    fn attend_l_icone_mais_pas_indefiniment() {
        let mut p = ProxyPlanner::new();
        let a = strs(&["a"]);
        assert_eq!(p.step(0.0, &a, &set(&[])), []);
        assert_eq!(p.step(1.0, &a, &set(&[])), []);
        assert_eq!(
            p.step(1.6, &a, &set(&[])),
            [ProxyAction::Launch("a".into())]
        );
    }

    #[test]
    fn fenetre_qui_clignote_sans_icone() {
        let mut p = ProxyPlanner::new();
        let a = strs(&["a"]);
        let ready = set(&["a"]);
        assert_eq!(p.step(0.0, &a, &ready), []);
        assert_eq!(p.step(0.1, &[], &ready), []);
        // Disparue plus de `quit_grace` avant d'avoir eu un relais : on oublie, le minuteur repart.
        assert_eq!(p.step(2.0, &[], &ready), []);
        assert_eq!(p.step(2.1, &a, &ready), []);
        assert_eq!(p.step(2.5, &a, &ready), [ProxyAction::Launch("a".into())]);
    }

    #[test]
    fn arret_apres_le_delai_de_grace() {
        let mut p = ProxyPlanner::new();
        let ab = strs(&["a", "b"]);
        let b = strs(&["b"]);
        let ready = set(&["a", "b"]);
        p.step(0.0, &ab, &ready);
        assert_eq!(
            p.step(0.4, &ab, &ready),
            [
                ProxyAction::Launch("a".into()),
                ProxyAction::Launch("b".into())
            ]
        );
        // « a » perd ses fenêtres un instant (remplacement de fenêtre) : pas d'arrêt.
        assert_eq!(p.step(1.0, &b, &ready), []);
        assert_eq!(p.step(1.5, &ab, &ready), []);
        assert_eq!(p.step(2.0, &b, &ready), []);
        assert_eq!(p.step(3.3, &b, &ready), [ProxyAction::Quit("a".into())]);
        assert_eq!(p.running(), ["b"]);
    }

    #[test]
    fn relais_tue_par_l_utilisateur_pas_relance() {
        let mut p = ProxyPlanner::new();
        let a = strs(&["a"]);
        let ready = set(&["a"]);
        p.step(0.0, &a, &ready);
        p.step(0.4, &a, &ready);
        p.exited("a");
        assert_eq!(p.step(1.0, &a, &ready), []);
        assert_eq!(p.step(5.0, &a, &ready), []);
        // Les fenêtres se ferment : l'application repart de zéro.
        p.step(6.0, &[], &ready);
        p.step(8.0, &[], &ready);
        p.step(9.0, &a, &ready);
        assert_eq!(p.step(9.4, &a, &ready), [ProxyAction::Launch("a".into())]);
    }

    #[test]
    fn plafond_et_arret_general() {
        let mut p = ProxyPlanner::new();
        p.max_proxies = 2;
        let abc = strs(&["a", "b", "c"]);
        let ready = set(&["a", "b", "c"]);
        p.step(0.0, &abc, &ready);
        assert_eq!(
            p.step(0.4, &abc, &ready),
            [
                ProxyAction::Launch("a".into()),
                ProxyAction::Launch("b".into())
            ]
        );
        assert_eq!(p.stop_all(), ["a", "b"]);
        assert!(p.running().is_empty());
    }
}
