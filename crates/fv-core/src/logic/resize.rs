//! Décide quand et par quel chemin demander une nouvelle résolution à l'invité (fenêtre Écran,
//! Cohérence). Descendu de Swift (`ResizePlanner` et `ResizeDriver`, étape 19h, lot 3) : logique
//! pure, le temps est fourni par l'appelant en secondes. Les décisions sont aussi racontées en
//! phrases (`take_notes`) que l'app écrit dans le journal du système.

/// Taille en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    fn area(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    fn describe(self) -> String {
        format!("{}x{}", self.width, self.height)
    }
}

/// État du framebuffer observé : taille et compteur de redimensionnements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameState {
    pub size: Size,
    pub resize_count: u64,
}

/// Chemin utilisé pour changer la résolution de l'invité.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizePath {
    /// VNC `SetDesktopSize` → virtio-gpu → vgpusrv/viogpuap dans Windows.
    Virtio,
    /// Repli : `SetResolution` envoyé à l'agent.
    Agent,
}

impl ResizePath {
    fn name(self) -> &'static str {
        match self {
            ResizePath::Virtio => "virtio",
            ResizePath::Agent => "agent",
        }
    }
}

/// Envoi à effectuer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeAction {
    SendVirtio(Size),
    SendAgent(Size),
}

/// Attente avant d'envoyer, anti-rebond : la demande part `DEBOUNCE` s après la dernière taille voulue.
pub const DEBOUNCE: f64 = 0.3;
pub const VERIFY_TIMEOUT: f64 = 3.0;
/// Attente de la réponse de Windows en mode virtio seul (3D : 1,5 à 4 s mesurés).
pub const VIRTIO_ONLY_TIMEOUT: f64 = 8.0;
/// Délai avant de redemander une taille restée sans effet (mode virtio seul).
pub const RETRY_AFTER: f64 = 10.0;
/// Hors mode virtio seul : délais (s) avant les nouvelles tentatives automatiques d'une taille
/// restée sans effet sur tous les chemins (après le 1er, 2e, 3e puis chaque échec suivant) :
/// l'invité n'était peut-être pas prêt (écran éteint, réveil en cours, pilote ou agent qui
/// démarrent). Une tentative par minute au plus ensuite, tant que l'écran est affiché.
pub const RETRY_DELAYS: [f64; 4] = [5.0, 15.0, 30.0, 60.0];
/// Surface maximale connue du pilote 2D (16 Mio à 4 octets par pixel), apprise après un refus.
pub const DRIVER_PIXEL_LIMIT: u64 = 16 * 1024 * 1024 / 4;

#[derive(Debug, Clone, Copy)]
struct InFlight {
    path: ResizePath,
    target: Size,
    sent_at: f64,
    start_count: u64,
}

/// Décide quand et par quel chemin demander une nouvelle résolution.
///
/// - Anti-rebond : la demande part `DEBOUNCE` s après la dernière taille voulue.
/// - Chemin principal : virtio-gpu. Si le framebuffer n'a pas changé de taille après
///   `VERIFY_TIMEOUT` s, repli sur l'agent (s'il est connecté).
/// - Le chemin qui a fonctionné est mémorisé (`remembered`) : s'il s'agit de l'agent, il est
///   utilisé directement ensuite, sans attendre 3 s.
/// - Une taille qui a échoué sur tous les chemins n'est pas redemandée tant que la taille voulue
///   ou celle du framebuffer (changement venu de l'invité) ne change pas.
/// - Mode « virtio seul » (accélération 3D, pilote viogpu3d) : la résolution suit l'EDID que le
///   moteur publie après `SetDesktopSize`, l'agent n'a aucun moyen d'imposer une taille. Le repli
///   par l'agent est donc coupé (et la mémoire « agent » ignorée), l'attente est plus longue et
///   une taille restée sans effet est redemandée toutes les `RETRY_AFTER` s.
/// - Limite de surface (pilote viogpudo 2D) : le segment mémoire de l'écran est fixé au démarrage
///   du pilote (16 Mio, soit 4 194 304 pixels) et Windows refuse tout mode plus grand
///   (`STATUS_NO_MEMORY`), quel que soit le chemin (docs/phase-2c.md, §2). Une fenêtre Retina
///   maximisée dépasse cette limite : si une taille plus grande échoue sur tous les chemins, on
///   tente une fois la même forme (proportions conservées) sous la limite au lieu d'abandonner.
///   Si cette taille réduite réussit, la limite est retenue (`pixel_limit`, à conserver par VM) ;
///   sinon rien n'est retenu. Inactif en mode « virtio seul ».
#[derive(Debug, Clone)]
pub struct ResizePlanner {
    /// Chemin qui a fonctionné la dernière fois (à conserver par VM, en mémoire).
    pub remembered: Option<ResizePath>,
    /// Surface maximale (pixels) apprise après un refus d'une taille plus grande.
    pub pixel_limit: Option<u64>,
    /// Pas de repli par l'agent.
    pub virtio_only: bool,
    /// Autorise la taille réduite sous la limite du pilote. À couper quand la taille exacte
    /// compte (Cohérence : correspondance 1:1 des coordonnées avec l'écran du Mac).
    pub allows_reduction: bool,
    desired: Option<Size>,
    /// Taille voulue qui a échoué alors qu'elle dépasse la limite connue du pilote : on vise
    /// maintenant sa version réduite (essai unique).
    degraded_for: Option<Size>,
    changed_at: f64,
    in_flight: Option<InFlight>,
    rejected: Option<Size>,
    rejected_at: f64,
    /// Échecs consécutifs de la taille voulue.
    reject_count: usize,
    last_count: Option<u64>,
    /// Dernière raison d'attente journalisée (une ligne par changement, pas une par tick).
    last_block: Option<String>,
    notes: Vec<String>,
}

fn seconds(t: f64) -> String {
    format!("{t:.1}")
}

impl ResizePlanner {
    pub fn new(
        remembered: Option<ResizePath>,
        virtio_only: bool,
        pixel_limit: Option<u64>,
    ) -> Self {
        Self {
            remembered,
            pixel_limit,
            virtio_only,
            allows_reduction: true,
            desired: None,
            degraded_for: None,
            changed_at: 0.0,
            in_flight: None,
            rejected: None,
            rejected_at: 0.0,
            reject_count: 0,
            last_count: None,
            last_block: None,
            notes: Vec::new(),
        }
    }

    /// Récupère (et vide) les phrases du journal des décisions.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    /// Taille réellement visée : la taille voulue, ramenée sous la limite de surface apprise.
    fn goal(&self) -> Option<Size> {
        let d = self.desired?;
        if self.virtio_only || !self.allows_reduction {
            return Some(d);
        }
        if let Some(limit) = self.pixel_limit {
            if d.area() > limit {
                return Some(reduced(d, limit));
            }
        }
        if self.degraded_for == Some(d) {
            return Some(reduced(d, DRIVER_PIXEL_LIMIT));
        }
        Some(d)
    }

    /// Nouvelle taille voulue (déjà arrondie/bornée), à l'instant `now`.
    pub fn want(&mut self, size: Size, now: f64) {
        if self.desired != Some(size) {
            let before = self.desired.map_or("aucune".to_string(), Size::describe);
            self.note(format!(
                "taille voulue {} (avant : {before})",
                size.describe()
            ));
            self.desired = Some(size);
            self.degraded_for = None;
            self.changed_at = now;
            if self.rejected != Some(size) {
                self.rejected = None;
                self.reject_count = 0;
            }
        } else {
            // Même taille (ex. évènement de mise en page répété) : l'anti-rebond repart.
            self.changed_at = now;
        }
    }

    /// Retente la taille voulue même si elle avait été refusée (écran de l'invité réveillé
    /// entre-temps). Sans effet pendant une demande en vol.
    pub fn retry_rejected(&mut self, now: f64) {
        if self.in_flight.is_some() {
            self.note("nouvelle tentative demandée mais une demande est en vol : ignorée");
            return;
        }
        let r = self.rejected.map_or("aucune".to_string(), Size::describe);
        self.note(format!("nouvelle tentative demandée (refusée : {r})"));
        self.rejected = None;
        self.reject_count = 0;
        self.changed_at = now;
    }

    /// L'écran vient d'être affiché dans une fenêtre : toute taille restée sans effet avant (écran
    /// de l'invité éteint, agent pas encore là) est redemandée, quel que soit l'ordre des
    /// évènements.
    pub fn window_opened(&mut self, now: f64) {
        self.note("fenêtre ouverte");
        self.last_block = None;
        self.retry_rejected(now);
    }

    /// Plus de taille voulue (mode « fixe ») ; une demande en vol reste suivie.
    pub fn clear_wanted(&mut self) {
        if self.desired.is_some() {
            self.note("plus de taille voulue (mode fixe ou vue sans taille)");
        }
        self.desired = None;
    }

    /// Une demande est en cours de vérification.
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Retour de l'agent à `SetResolution` : un refus met fin à l'attente tout de suite.
    pub fn agent_resolution_result(&mut self, ok: bool, now: f64) {
        let Some(f) = self.in_flight else { return };
        if f.path != ResizePath::Agent || ok {
            return;
        }
        self.note(format!("l'agent refuse {}", f.target.describe()));
        self.fail(f, now);
    }

    /// À appeler périodiquement. Renvoie l'envoi à effectuer, s'il y en a un.
    pub fn poll(
        &mut self,
        now: f64,
        frame: FrameState,
        agent_available: bool,
    ) -> Option<ResizeAction> {
        let agent_available = agent_available && !self.virtio_only;
        let guest_changed = self.last_count.is_some_and(|c| c != frame.resize_count);
        self.last_count = Some(frame.resize_count);

        if let Some(f) = self.in_flight {
            if frame.resize_count != f.start_count {
                // La taille a changé : le chemin fonctionne.
                self.remembered = Some(f.path);
                self.in_flight = None;
                self.rejected = None;
                self.reject_count = 0;
                self.note(format!(
                    "réussi par {} : {} demandé, framebuffer {} après {} s",
                    f.path.name(),
                    f.target.describe(),
                    frame.size.describe(),
                    seconds(now - f.sent_at)
                ));
                // La taille réduite a réussi alors que la pleine taille avait échoué : c'est bien
                // la limite du pilote.
                if self.degraded_for.is_some()
                    && self.pixel_limit.is_none()
                    && Some(f.target) != self.degraded_for
                {
                    self.pixel_limit = Some(DRIVER_PIXEL_LIMIT);
                    self.note(format!(
                        "limite de surface du pilote retenue : {DRIVER_PIXEL_LIMIT} pixels"
                    ));
                }
            } else if now - f.sent_at
                >= if self.virtio_only {
                    VIRTIO_ONLY_TIMEOUT
                } else {
                    VERIFY_TIMEOUT
                }
            {
                if f.path == ResizePath::Virtio && agent_available {
                    self.note(format!(
                        "virtio sans effet après {} s : repli sur l'agent pour {}",
                        seconds(now - f.sent_at),
                        f.target.describe()
                    ));
                    self.in_flight = Some(InFlight {
                        path: ResizePath::Agent,
                        target: f.target,
                        sent_at: now,
                        start_count: f.start_count,
                    });
                    return Some(ResizeAction::SendAgent(f.target));
                }
                self.note(format!(
                    "{} sans effet après {} s pour {} (agent {})",
                    f.path.name(),
                    seconds(now - f.sent_at),
                    f.target.describe(),
                    if agent_available {
                        "joignable"
                    } else {
                        "absent"
                    }
                ));
                self.fail(f, now);
                return None;
            } else {
                return None;
            }
        } else if guest_changed {
            // L'invité a changé de taille de lui-même (démarrage de Windows, pilote) : on peut
            // retenter une taille qui avait échoué.
            if self.rejected.is_some() {
                self.note(format!(
                    "l'invité a changé de taille ({}) : nouvelle tentative",
                    frame.size.describe()
                ));
            }
            self.rejected = None;
            self.reject_count = 0;
        }

        if let Some(r) = self.rejected {
            if self.retry_due(now) {
                self.note(format!(
                    "nouvelle tentative de {} (échec n° {})",
                    r.describe(),
                    self.reject_count
                ));
                self.rejected = None;
            }
        }
        let target = match self.goal() {
            Some(t)
                if t != frame.size
                    && Some(t) != self.rejected
                    && now - self.changed_at >= DEBOUNCE =>
            {
                t
            }
            _ => {
                let reason = self.reason(frame);
                self.block(reason);
                return None;
            }
        };
        self.last_block = None;
        if self.remembered == Some(ResizePath::Agent) && agent_available {
            self.note(format!(
                "envoi à l'agent (chemin mémorisé) : {}, framebuffer {}",
                target.describe(),
                frame.size.describe()
            ));
            self.in_flight = Some(InFlight {
                path: ResizePath::Agent,
                target,
                sent_at: now,
                start_count: frame.resize_count,
            });
            return Some(ResizeAction::SendAgent(target));
        }
        self.note(format!(
            "envoi virtio : {}, framebuffer {}, agent {}",
            target.describe(),
            frame.size.describe(),
            if agent_available {
                "joignable"
            } else {
                "absent"
            }
        ));
        self.in_flight = Some(InFlight {
            path: ResizePath::Virtio,
            target,
            sent_at: now,
            start_count: frame.resize_count,
        });
        Some(ResizeAction::SendVirtio(target))
    }

    /// Une taille refusée est-elle à redemander ? Mode virtio seul : toutes les `RETRY_AFTER` s
    /// sans limite ; sinon quelques essais espacés (`RETRY_DELAYS`).
    fn retry_due(&self, now: f64) -> bool {
        if self.virtio_only {
            return now - self.rejected_at >= RETRY_AFTER;
        }
        if self.reject_count < 1 {
            return false;
        }
        now - self.rejected_at >= RETRY_DELAYS[self.reject_count.min(RETRY_DELAYS.len()) - 1]
    }

    fn reason(&self, frame: FrameState) -> Option<String> {
        let Some(d) = self.desired else {
            return Some("aucune taille voulue".to_string());
        };
        let g = self.goal().unwrap_or(d);
        if g == frame.size {
            return Some(format!("framebuffer déjà à {}", frame.size.describe()));
        }
        if Some(g) == self.rejected {
            return Some(format!(
                "{} refusée ({} échec(s)), prochaine tentative automatique plus tard",
                g.describe(),
                self.reject_count
            ));
        }
        None
    }

    fn block(&mut self, reason: Option<String>) {
        let Some(reason) = reason else { return };
        if self.last_block.as_deref() == Some(reason.as_str()) {
            return;
        }
        self.note(format!("en attente : {reason}"));
        self.last_block = Some(reason);
    }

    fn fail(&mut self, f: InFlight, now: f64) {
        self.in_flight = None;
        self.rejected_at = now;
        // Taille trop grande pour le pilote 2D : un seul essai de la taille réduite.
        if !self.virtio_only
            && self.allows_reduction
            && self.degraded_for.is_none()
            && self.pixel_limit.is_none()
            && self.desired == Some(f.target)
            && f.target.area() > DRIVER_PIXEL_LIMIT
        {
            self.degraded_for = Some(f.target);
            self.rejected = None;
            self.note("taille supérieure à la limite du pilote 2D : essai de la version réduite");
            // Le chemin lui-même n'est pas en cause : on garde l'agent s'il a été essayé.
            if f.path == ResizePath::Agent {
                self.remembered = Some(ResizePath::Agent);
                return;
            }
        } else {
            self.rejected = Some(f.target);
            self.reject_count += 1;
        }
        // L'agent n'a pas fonctionné : on réessaiera d'abord par virtio la prochaine fois.
        if f.path == ResizePath::Agent {
            self.remembered = None;
        }
    }
}

/// `size` ramenée à au plus `limit` pixels, mêmes proportions, largeur multiple de 8.
pub fn reduced(size: Size, limit: u64) -> Size {
    let area = size.area();
    if area <= limit || area == 0 {
        return size;
    }
    let k = (limit as f64 / area as f64).sqrt();
    let w = ((f64::from(size.width) * k) as i64 / 8 * 8).max(640);
    let h = ((f64::from(size.height) * k) as i64).max(480);
    Size::new(w as u32, h as u32)
}

/// Cœur (testable) de `DisplayResizeController` : relie le planificateur aux évènements du
/// contrôleur (fenêtre ouverte, agent connecté ou déconnecté, refus de l'agent) à chaque tick.
///
/// Cas visés :
/// - fenêtre ouverte **avant** que l'agent se connecte (VM en démarrage) : la taille refusée ou
///   restée sans effet faute d'agent est redemandée à la connexion ;
/// - fenêtre ouverte **après** la connexion de l'agent : aucun évènement de connexion ne viendra,
///   `attach` redemande lui-même tout ce qui aurait pu rester sans effet ;
/// - un agent qui se reconnecte (mise à jour, redémarrage du service) : nouvelle tentative.
#[derive(Debug, Clone)]
pub struct ResizeDriver {
    pub planner: ResizePlanner,
    agent_was_connected: bool,
    seen_failures: u64,
}

impl ResizeDriver {
    pub fn new(planner: ResizePlanner) -> Self {
        Self {
            planner,
            agent_was_connected: false,
            seen_failures: 0,
        }
    }

    /// L'écran vient d'être attaché (fenêtre ouverte).
    pub fn attach(&mut self, now: f64, agent_connected: bool, failures: u64) {
        self.agent_was_connected = agent_connected;
        self.seen_failures = failures;
        self.planner.window_opened(now);
    }

    /// Un tick (150 ms) : renvoie l'envoi à effectuer.
    pub fn tick(
        &mut self,
        now: f64,
        frame: FrameState,
        agent_connected: bool,
        failures: u64,
        virtio_only: bool,
        allows_reduction: bool,
    ) -> Option<ResizeAction> {
        self.planner.virtio_only = virtio_only;
        self.planner.allows_reduction = allows_reduction;
        if agent_connected != self.agent_was_connected {
            self.planner.note(if agent_connected {
                "agent connecté"
            } else {
                "agent déconnecté"
            });
            if agent_connected {
                self.planner.retry_rejected(now);
            }
        }
        self.agent_was_connected = agent_connected;
        if failures != self.seen_failures {
            self.seen_failures = failures;
            self.planner.note(format!(
                "l'agent a refusé la résolution (refus cumulés : {failures})"
            ));
            self.planner.agent_resolution_result(false, now);
        }
        self.planner.poll(now, frame, agent_connected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Size = Size {
        width: 1600,
        height: 900,
    };
    const B: Size = Size {
        width: 1280,
        height: 720,
    };
    const BIG: Size = Size {
        width: 2760,
        height: 1688,
    };

    fn fr(s: Size, n: u64) -> FrameState {
        FrameState {
            size: s,
            resize_count: n,
        }
    }
    fn planner() -> ResizePlanner {
        ResizePlanner::new(None, false, None)
    }
    /// `poll` avec ou sans agent.
    fn poll(p: &mut ResizePlanner, now: f64, f: FrameState, agent: bool) -> Option<ResizeAction> {
        p.poll(now, f, agent)
    }
    use ResizeAction::{SendAgent, SendVirtio};

    #[test]
    fn anti_rebond() {
        let mut p = planner();
        let f = fr(B, 0);
        p.want(A, 10.0);
        assert_eq!(poll(&mut p, 10.1, f, false), None);
        // Une nouvelle taille repousse l'échéance.
        let c = Size::new(1700, 900);
        p.want(c, 10.2);
        assert_eq!(poll(&mut p, 10.4, f, false), None);
        assert_eq!(poll(&mut p, 10.5, f, false), Some(SendVirtio(c)));
        // En vol : plus rien tant que la vérification n'est pas terminée.
        assert_eq!(poll(&mut p, 10.6, f, false), None);
    }

    #[test]
    fn taille_deja_en_vigueur() {
        let mut p = planner();
        p.want(B, 0.0);
        assert_eq!(poll(&mut p, 5.0, fr(B, 0), true), None);
        assert!(!p.is_busy());
    }

    #[test]
    fn succes_virtio_est_memorise() {
        let mut p = planner();
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, fr(B, 0), true), Some(SendVirtio(A)));
        // Le framebuffer change de taille : succès, chemin mémorisé.
        assert_eq!(poll(&mut p, 1.5, fr(A, 1), true), None);
        assert_eq!(p.remembered, Some(ResizePath::Virtio));
        assert!(!p.is_busy());
    }

    #[test]
    fn repli_agent_apres_3_secondes() {
        let mut p = planner();
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, fr(B, 0), true), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 3.9, fr(B, 0), true), None);
        assert_eq!(poll(&mut p, 4.0, fr(B, 0), true), Some(SendAgent(A)));
        // L'agent réussit : mémorisé, et la fois suivante on part directement par l'agent.
        assert_eq!(poll(&mut p, 4.5, fr(A, 1), true), None);
        assert_eq!(p.remembered, Some(ResizePath::Agent));
        p.want(B, 10.0);
        assert_eq!(poll(&mut p, 10.3, fr(A, 1), true), Some(SendAgent(B)));
    }

    #[test]
    fn memoire_agent_sans_agent_repasse_par_virtio() {
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, fr(B, 0), false), Some(SendVirtio(A)));
    }

    #[test]
    fn pas_de_repli_sans_agent_mais_nouvelles_tentatives_espacees() {
        let mut p = planner();
        let f = fr(B, 0);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, false), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 4.0, f, false), None); // 1er échec
        assert!(!p.is_busy());
        // Pas de boucle serrée : rien avant 5 s, puis une nouvelle tentative.
        assert_eq!(poll(&mut p, 8.9, f, false), None);
        assert_eq!(poll(&mut p, 9.0, f, false), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 12.0, f, false), None); // 2e échec
                                                        // Délais croissants : 15 s, puis 30 s, puis une minute.
        assert_eq!(poll(&mut p, 26.9, f, false), None);
        assert_eq!(poll(&mut p, 27.0, f, false), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 30.0, f, false), None); // 3e échec
        assert_eq!(poll(&mut p, 59.9, f, false), None);
        assert_eq!(poll(&mut p, 60.0, f, false), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 63.0, f, false), None); // 4e échec
        assert_eq!(poll(&mut p, 122.0, f, false), None);
        assert_eq!(poll(&mut p, 123.0, f, false), Some(SendVirtio(A)));
        // L'évènement de mise en page répété à l'identique ne contourne pas ces délais.
        poll(&mut p, 126.0, f, false);
        p.want(A, 127.0);
        assert_eq!(poll(&mut p, 128.0, f, false), None);
        // Une autre taille est essayée tout de suite.
        let c = Size::new(1000, 700);
        p.want(c, 130.0);
        assert_eq!(poll(&mut p, 131.0, f, false), Some(SendVirtio(c)));
    }

    #[test]
    fn tentative_automatique_reussit_quand_l_invite_se_reveille() {
        // Écran de l'invité éteint à l'ouverture : virtio et agent restent sans effet, puis
        // Windows se réveille et la nouvelle tentative aboutit.
        let mut p = planner();
        let f = fr(B, 0);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 4.0, f, true), Some(SendAgent(A)));
        p.agent_resolution_result(false, 4.2);
        assert_eq!(poll(&mut p, 5.0, f, true), None);
        assert_eq!(poll(&mut p, 9.3, f, true), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 9.7, fr(A, 1), true), None);
        assert_eq!(poll(&mut p, 30.0, fr(A, 1), true), None);
        assert!(!p.is_busy());
    }

    #[test]
    fn ouverture_de_fenetre_redemande_une_taille_refusee() {
        let mut p = planner();
        let f = fr(B, 0);
        p.want(A, 0.0);
        poll(&mut p, 1.0, f, false);
        assert_eq!(poll(&mut p, 4.0, f, false), None);
        p.window_opened(5.0);
        assert_eq!(poll(&mut p, 5.1, f, false), None); // anti-rebond
        assert_eq!(poll(&mut p, 5.4, f, false), Some(SendVirtio(A)));
    }

    #[test]
    fn ouverture_de_fenetre_pendant_une_demande_en_vol_ne_la_coupe_pas() {
        let mut p = planner();
        let f = fr(B, 0);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendVirtio(A)));
        p.window_opened(1.5);
        assert!(p.is_busy());
        assert_eq!(poll(&mut p, 2.0, f, true), None);
    }

    #[test]
    fn echec_agent_oublie_la_memoire() {
        let f = fr(B, 0);
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendAgent(A)));
        p.agent_resolution_result(false, 0.0);
        assert!(!p.is_busy());
        assert_eq!(p.remembered, None);
        assert_eq!(poll(&mut p, 2.0, f, true), None);
        // Refus de l'agent pendant un repli depuis virtio.
        let mut q = planner();
        q.want(A, 0.0);
        poll(&mut q, 1.0, f, true);
        assert_eq!(poll(&mut q, 4.0, f, true), Some(SendAgent(A)));
        q.agent_resolution_result(false, 0.0);
        assert!(!q.is_busy());
        // Un « ok » seul n'arrête pas l'attente : seul le changement de taille compte.
        let mut r = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        r.want(A, 0.0);
        poll(&mut r, 1.0, f, true);
        r.agent_resolution_result(true, 0.0);
        assert!(r.is_busy());
        assert_eq!(poll(&mut r, 4.0, f, true), None);
        assert!(!r.is_busy());
    }

    #[test]
    fn changement_venu_de_l_invite_relance_une_taille_refusee() {
        let mut p = planner();
        let f = fr(B, 0);
        p.want(A, 0.0);
        poll(&mut p, 1.0, f, false);
        assert_eq!(poll(&mut p, 4.0, f, false), None); // refusée
                                                       // Windows démarre et change de mode : on retente.
        let boot = Size::new(1024, 768);
        assert_eq!(poll(&mut p, 30.0, fr(boot, 1), false), Some(SendVirtio(A)));
    }

    #[test]
    fn mode_fixe_n_envoie_rien() {
        let mut p = planner();
        p.want(A, 0.0);
        p.clear_wanted();
        assert_eq!(poll(&mut p, 5.0, fr(B, 0), true), None);
    }

    #[test]
    fn virtio_seul_ignore_la_memoire_agent() {
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), true, None);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, fr(B, 0), true), Some(SendVirtio(A)));
    }

    #[test]
    fn virtio_seul_pas_de_repli_agent_et_redemande() {
        let mut p = ResizePlanner::new(None, true, None);
        let f = fr(B, 0);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendVirtio(A)));
        // Toujours en attente à 7 s ; à 9 s (8 s écoulées) : échec, jamais d'envoi à l'agent.
        assert_eq!(poll(&mut p, 8.9, f, true), None);
        assert!(p.is_busy());
        assert_eq!(poll(&mut p, 9.1, f, true), None);
        assert!(!p.is_busy());
        // Refusée un temps, puis redemandée par virtio après `RETRY_AFTER`.
        assert_eq!(poll(&mut p, 15.0, f, true), None);
        assert_eq!(poll(&mut p, 19.2, f, true), Some(SendVirtio(A)));
    }

    #[test]
    fn virtio_seul_succes_lent_accepte() {
        let mut p = ResizePlanner::new(None, true, None);
        p.want(A, 0.0);
        assert_eq!(poll(&mut p, 1.0, fr(B, 0), true), Some(SendVirtio(A)));
        assert_eq!(poll(&mut p, 6.0, fr(A, 1), true), None);
        assert_eq!(p.remembered, Some(ResizePath::Virtio));
    }

    #[test]
    fn taille_trop_grande_ramenee_sous_la_limite_apres_refus() {
        let f = fr(B, 0);
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        p.want(BIG, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendAgent(BIG)));
        // Windows refuse (STATUS_NO_MEMORY) : un essai de la taille réduite, limite pas encore retenue.
        p.agent_resolution_result(false, 2.0);
        assert_eq!(p.pixel_limit, None);
        assert_eq!(p.remembered, Some(ResizePath::Agent));
        let r = reduced(BIG, DRIVER_PIXEL_LIMIT);
        assert!(u64::from(r.width) * u64::from(r.height) <= DRIVER_PIXEL_LIMIT);
        assert_eq!(r.width % 8, 0);
        // Mêmes proportions (à un pixel près).
        let ratio = |s: Size| f64::from(s.width) / f64::from(s.height);
        assert!((ratio(r) - ratio(BIG)).abs() < 0.01);
        assert_eq!(poll(&mut p, 2.1, f, true), Some(SendAgent(r)));
        // Réussite : la limite est retenue, la taille d'origine n'est pas redemandée.
        assert_eq!(poll(&mut p, 3.0, fr(r, 1), true), None);
        assert_eq!(p.pixel_limit, Some(DRIVER_PIXEL_LIMIT));
        assert_eq!(poll(&mut p, 30.0, fr(r, 1), true), None);
    }

    #[test]
    fn refus_sans_rapport_avec_la_taille_ne_retient_pas_de_limite() {
        let f = fr(B, 0);
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        p.want(BIG, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendAgent(BIG)));
        p.agent_resolution_result(false, 2.0);
        let r = reduced(BIG, DRIVER_PIXEL_LIMIT);
        assert_eq!(poll(&mut p, 2.1, f, true), Some(SendAgent(r)));
        // La taille réduite échoue aussi (écran éteint, par exemple) : pas de limite, plus d'essai.
        p.agent_resolution_result(false, 3.0);
        assert_eq!(p.pixel_limit, None);
        assert_eq!(poll(&mut p, 4.0, f, true), None);
        // Pas de limite retenue : une nouvelle tentative différée (écran éteint, par exemple).
        assert_eq!(poll(&mut p, 7.0, f, true), None);
        assert!(poll(&mut p, 8.1, f, true).is_some());
        // Une autre taille voulue redemande la pleine taille.
        let mut q = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        q.want(BIG, 0.0);
        poll(&mut q, 1.0, f, true);
        q.agent_resolution_result(false, 2.0);
        poll(&mut q, 2.1, f, true);
        q.agent_resolution_result(false, 3.0);
        q.want(A, 50.0);
        assert_eq!(poll(&mut q, 51.0, f, true), Some(SendVirtio(A)));
    }

    #[test]
    fn limite_memorisee_part_directement_reduite() {
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, Some(DRIVER_PIXEL_LIMIT));
        p.want(BIG, 0.0);
        let r = reduced(BIG, DRIVER_PIXEL_LIMIT);
        assert_eq!(poll(&mut p, 1.0, fr(B, 0), true), Some(SendAgent(r)));
        // Une taille sous la limite n'est pas touchée.
        p.want(A, 10.0);
        assert_eq!(poll(&mut p, 11.0, fr(r, 1), true), Some(SendAgent(A)));
    }

    #[test]
    fn taille_reduite_refusee_est_redemandee_avec_des_delais_seulement() {
        let f = fr(B, 0);
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, Some(DRIVER_PIXEL_LIMIT));
        p.want(BIG, 0.0);
        let r = reduced(BIG, DRIVER_PIXEL_LIMIT);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendAgent(r)));
        p.agent_resolution_result(false, 2.0);
        assert_eq!(poll(&mut p, 3.0, f, true), None);
        assert_eq!(poll(&mut p, 6.9, f, true), None);
        assert_eq!(poll(&mut p, 7.0, f, true), Some(SendVirtio(r)));
    }

    #[test]
    fn virtio_seul_ignore_la_limite_de_surface() {
        let f = fr(B, 0);
        let mut p = ResizePlanner::new(None, true, None);
        p.want(BIG, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, false), Some(SendVirtio(BIG)));
        poll(&mut p, 10.0, f, false);
        assert_eq!(p.pixel_limit, None);
    }

    #[test]
    fn reduction_coupee_en_coherence() {
        let f = fr(B, 0);
        let mut p = ResizePlanner::new(Some(ResizePath::Agent), false, None);
        p.allows_reduction = false;
        p.want(BIG, 0.0);
        assert_eq!(poll(&mut p, 1.0, f, true), Some(SendAgent(BIG)));
        p.agent_resolution_result(false, 2.0);
        assert_eq!(poll(&mut p, 3.0, f, true), None);
    }

    // ---- ResizeDriver : ordre entre la connexion de l'agent et l'ouverture de la fenêtre

    const START: Size = Size {
        width: 1920,
        height: 1200,
    };
    const WANT: Size = Size {
        width: 2460,
        height: 1566,
    };

    fn driver(remembered: Option<ResizePath>) -> ResizeDriver {
        ResizeDriver::new(ResizePlanner::new(remembered, false, None))
    }
    fn tick(
        d: &mut ResizeDriver,
        now: f64,
        f: FrameState,
        agent: bool,
        failures: u64,
    ) -> Option<ResizeAction> {
        d.tick(now, f, agent, failures, false, true)
    }

    /// Cas de l'essai réel : l'agent est connecté AVANT l'ouverture de la fenêtre.
    #[test]
    fn agent_deja_connecte_a_l_ouverture_de_la_fenetre() {
        let mut d = driver(None);
        d.attach(100.0, true, 0);
        d.planner.want(WANT, 100.0);
        assert_eq!(tick(&mut d, 100.2, fr(START, 0), true, 0), None); // anti-rebond
        assert_eq!(
            tick(&mut d, 100.4, fr(START, 0), true, 0),
            Some(SendVirtio(WANT))
        );
        // Le serveur ne répond pas (pilote sans service de redimensionnement) : repli agent.
        assert_eq!(
            tick(&mut d, 103.5, fr(START, 0), true, 0),
            Some(SendAgent(WANT))
        );
        assert_eq!(tick(&mut d, 104.0, fr(WANT, 1), true, 0), None);
        assert_eq!(d.planner.remembered, Some(ResizePath::Agent));
    }

    /// Même cas, mais Windows ignore tout (écran éteint) : refus de l'agent, puis la reprise
    /// automatique après le réveil.
    #[test]
    fn ecran_eteint_a_l_ouverture_la_taille_finit_par_etre_appliquee() {
        let mut d = driver(None);
        d.attach(100.0, true, 0);
        d.planner.want(WANT, 100.0);
        assert_eq!(
            tick(&mut d, 100.4, fr(START, 0), true, 0),
            Some(SendVirtio(WANT))
        );
        assert_eq!(
            tick(&mut d, 103.5, fr(START, 0), true, 0),
            Some(SendAgent(WANT))
        );
        assert_eq!(tick(&mut d, 104.0, fr(START, 0), true, 1), None); // refus
        assert_eq!(tick(&mut d, 108.0, fr(START, 0), true, 1), None);
        // Nouvelle tentative 5 s après l'échec ; cette fois Windows est réveillé.
        assert_eq!(
            tick(&mut d, 109.1, fr(START, 0), true, 1),
            Some(SendVirtio(WANT))
        );
        assert_eq!(tick(&mut d, 109.5, fr(WANT, 1), true, 1), None);
        assert!(!d.planner.is_busy());
    }

    /// Fenêtre ouverte pendant le démarrage : rien ne part sans agent, puis la connexion relance.
    #[test]
    fn fenetre_ouverte_avant_l_agent() {
        let mut d = driver(None);
        d.attach(10.0, false, 0);
        d.planner.want(WANT, 10.0);
        assert_eq!(
            tick(&mut d, 10.4, fr(START, 0), false, 0),
            Some(SendVirtio(WANT))
        );
        assert_eq!(tick(&mut d, 14.0, fr(START, 0), false, 0), None); // échec sans agent
                                                                      // L'agent se connecte : la taille est redemandée aussitôt (après l'anti-rebond).
        assert_eq!(tick(&mut d, 20.0, fr(START, 0), true, 0), None);
        assert_eq!(
            tick(&mut d, 20.4, fr(START, 0), true, 0),
            Some(SendVirtio(WANT))
        );
    }

    /// Un agent qui se reconnecte (mise à jour automatique) relance une taille restée sans effet.
    #[test]
    fn reconnexion_de_l_agent() {
        let mut d = driver(None);
        d.attach(0.0, true, 0);
        d.planner.want(WANT, 0.0);
        assert_eq!(
            tick(&mut d, 0.4, fr(START, 0), true, 0),
            Some(SendVirtio(WANT))
        );
        assert_eq!(
            tick(&mut d, 3.5, fr(START, 0), true, 0),
            Some(SendAgent(WANT))
        );
        assert_eq!(tick(&mut d, 7.0, fr(START, 0), false, 0), None); // agent perdu : échec
        assert_eq!(tick(&mut d, 7.5, fr(START, 0), false, 0), None);
        assert_eq!(tick(&mut d, 8.0, fr(START, 0), true, 0), None);
        assert_eq!(
            tick(&mut d, 8.4, fr(START, 0), true, 0),
            Some(SendVirtio(WANT))
        );
    }

    /// Ouvrir une seconde fois la fenêtre avec l'agent connecté et Windows déjà à la bonne taille.
    #[test]
    fn deja_a_la_bonne_taille() {
        let mut d = driver(Some(ResizePath::Agent));
        d.attach(0.0, true, 0);
        d.planner.want(WANT, 0.0);
        assert_eq!(tick(&mut d, 1.0, fr(WANT, 0), true, 0), None);
        assert!(!d.planner.is_busy());
    }

    /// La mémoire « agent » d'une session précédente part directement par l'agent.
    #[test]
    fn chemin_agent_memorise_a_l_ouverture() {
        let mut d = driver(Some(ResizePath::Agent));
        d.attach(0.0, true, 0);
        d.planner.want(WANT, 0.0);
        assert_eq!(
            tick(&mut d, 0.4, fr(START, 0), true, 0),
            Some(SendAgent(WANT))
        );
    }
}
