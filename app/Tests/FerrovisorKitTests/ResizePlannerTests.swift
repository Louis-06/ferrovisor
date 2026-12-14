import Testing

@testable import FerrovisorKit

@Suite struct ResizePlannerTests {
    let a = PixelSize(width: 1600, height: 900)
    let b = PixelSize(width: 1280, height: 720)

    func frame(_ s: PixelSize, _ n: UInt64) -> FrameState { FrameState(size: s, resizeCount: n) }

    @Test func antiRebond() {
        var p = ResizePlanner()
        let f = frame(b, 0)
        p.want(a, now: 10)
        #expect(p.poll(now: 10.1, frame: f, agentAvailable: false) == nil)
        // Une nouvelle taille repousse l'échéance.
        let c = PixelSize(width: 1700, height: 900)
        p.want(c, now: 10.2)
        #expect(p.poll(now: 10.4, frame: f, agentAvailable: false) == nil)
        #expect(p.poll(now: 10.5, frame: f, agentAvailable: false) == .sendVirtio(c))
        // En vol : plus rien tant que la vérification n'est pas terminée.
        #expect(p.poll(now: 10.6, frame: f, agentAvailable: false) == nil)
    }

    @Test func tailleDejaEnVigueur() {
        var p = ResizePlanner()
        p.want(b, now: 0)
        #expect(p.poll(now: 5, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(!p.isBusy)
    }

    @Test func succesVirtioEstMemorise() {
        var p = ResizePlanner()
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
        // Le framebuffer change de taille : succès, chemin mémorisé.
        #expect(p.poll(now: 1.5, frame: frame(a, 1), agentAvailable: true) == nil)
        #expect(p.remembered == .virtio)
        #expect(!p.isBusy)
    }

    @Test func repliAgentApres3Secondes() {
        var p = ResizePlanner()
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
        #expect(p.poll(now: 3.9, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(p.poll(now: 4.0, frame: frame(b, 0), agentAvailable: true) == .sendAgent(a))
        // L'agent réussit : mémorisé, et la fois suivante on part directement par l'agent.
        #expect(p.poll(now: 4.5, frame: frame(a, 1), agentAvailable: true) == nil)
        #expect(p.remembered == .agent)
        p.want(b, now: 10)
        #expect(p.poll(now: 10.3, frame: frame(a, 1), agentAvailable: true) == .sendAgent(b))
    }

    @Test func memoireAgentSansAgentRepasseParVirtio() {
        var p = ResizePlanner(remembered: .agent)
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: false) == .sendVirtio(a))
    }

    @Test func pasDeRepliSansAgentEtPasDeBoucle() {
        var p = ResizePlanner()
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: false) == .sendVirtio(a))
        #expect(p.poll(now: 4, frame: frame(b, 0), agentAvailable: false) == nil)
        #expect(!p.isBusy)
        // La même taille n'est pas redemandée en boucle.
        #expect(p.poll(now: 20, frame: frame(b, 0), agentAvailable: false) == nil)
        // Ni quand l'événement de mise en page se répète à l'identique.
        p.want(a, now: 21)
        #expect(p.poll(now: 22, frame: frame(b, 0), agentAvailable: false) == nil)
        // Une autre taille est de nouveau essayée.
        let c = PixelSize(width: 1000, height: 700)
        p.want(c, now: 30)
        #expect(p.poll(now: 31, frame: frame(b, 0), agentAvailable: false) == .sendVirtio(c))
    }

    @Test func echecAgentOublieLaMemoire() {
        var p = ResizePlanner(remembered: .agent)
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(a))
        p.agentResolutionResult(ok: false)
        #expect(!p.isBusy)
        #expect(p.remembered == nil)
        #expect(p.poll(now: 2, frame: frame(b, 0), agentAvailable: true) == nil)
        // Refus de l'agent pendant un repli depuis virtio.
        var q = ResizePlanner()
        q.want(a, now: 0)
        _ = q.poll(now: 1, frame: frame(b, 0), agentAvailable: true)
        #expect(q.poll(now: 4, frame: frame(b, 0), agentAvailable: true) == .sendAgent(a))
        q.agentResolutionResult(ok: false)
        #expect(!q.isBusy)
        // Un « ok » seul n'arrête pas l'attente : seul le changement de taille compte.
        var r = ResizePlanner(remembered: .agent)
        r.want(a, now: 0)
        _ = r.poll(now: 1, frame: frame(b, 0), agentAvailable: true)
        r.agentResolutionResult(ok: true)
        #expect(r.isBusy)
        #expect(r.poll(now: 4, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(!r.isBusy)
    }

    @Test func changementVenuDeLInviteRelanceUneTailleRefusee() {
        var p = ResizePlanner()
        p.want(a, now: 0)
        _ = p.poll(now: 1, frame: frame(b, 0), agentAvailable: false)
        #expect(p.poll(now: 4, frame: frame(b, 0), agentAvailable: false) == nil)  // refusée
        // Windows démarre et change de mode : on retente.
        let boot = PixelSize(width: 1024, height: 768)
        #expect(p.poll(now: 30, frame: frame(boot, 1), agentAvailable: false) == .sendVirtio(a))
    }

    @Test func modeFixeNEnvoieRien() {
        var p = ResizePlanner()
        p.want(a, now: 0)
        p.clearWanted()
        #expect(p.poll(now: 5, frame: frame(b, 0), agentAvailable: true) == nil)
    }

    // MARK: mode virtio seul (3D)

    @Test func virtioSeulIgnoreLaMemoireAgent() {
        var p = ResizePlanner(remembered: .agent, virtioOnly: true)
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
    }

    @Test func virtioSeulPasDeRepliAgentEtRedemande() {
        var p = ResizePlanner(virtioOnly: true)
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
        // Toujours en attente à 7 s ; à 9 s (8 s écoulées) : échec, jamais d'envoi à l'agent.
        #expect(p.poll(now: 8.9, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(p.isBusy)
        #expect(p.poll(now: 9.1, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(!p.isBusy)
        // Refusée un temps, puis redemandée par virtio après `retryAfter`.
        #expect(p.poll(now: 15, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(p.poll(now: 19.2, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
    }

    @Test func virtioSeulSuccesLentAccepte() {
        var p = ResizePlanner(virtioOnly: true)
        p.want(a, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
        #expect(p.poll(now: 6, frame: frame(a, 1), agentAvailable: true) == nil)
        #expect(p.remembered == .virtio)
    }

    // Fenêtre Retina maximisée : plus grande que le segment mémoire du pilote 2D (16 Mio).
    let big = PixelSize(width: 2760, height: 1688)

    @Test func tailleTropGrandeRamenéeSousLaLimiteApresRefus() {
        var p = ResizePlanner(remembered: .agent)
        p.want(big, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(big))
        // Windows refuse (STATUS_NO_MEMORY) : un essai de la taille réduite, limite pas encore retenue.
        p.agentResolutionResult(ok: false, now: 2)
        #expect(p.pixelLimit == nil)
        #expect(p.remembered == .agent)
        let r = ResizePlanner.reduced(big, toPixels: ResizePlanner.driverPixelLimit)
        #expect(r.width * r.height <= ResizePlanner.driverPixelLimit)
        #expect(r.width % 8 == 0)
        // Mêmes proportions (à un pixel près).
        #expect(abs(Double(r.width) / Double(r.height) - Double(big.width) / Double(big.height)) < 0.01)
        #expect(p.poll(now: 2.1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(r))
        // Réussite : la limite est retenue, la taille d'origine n'est pas redemandée.
        #expect(p.poll(now: 3, frame: frame(r, 1), agentAvailable: true) == nil)
        #expect(p.pixelLimit == ResizePlanner.driverPixelLimit)
        #expect(p.poll(now: 30, frame: frame(r, 1), agentAvailable: true) == nil)
    }

    @Test func refusSansRapportAvecLaTailleNeRetientPasDeLimite() {
        var p = ResizePlanner(remembered: .agent)
        p.want(big, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(big))
        p.agentResolutionResult(ok: false, now: 2)
        let r = ResizePlanner.reduced(big, toPixels: ResizePlanner.driverPixelLimit)
        #expect(p.poll(now: 2.1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(r))
        // La taille réduite échoue aussi (écran éteint, par exemple) : pas de limite, plus d'essai.
        p.agentResolutionResult(ok: false, now: 3)
        #expect(p.pixelLimit == nil)
        #expect(p.poll(now: 4, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(p.poll(now: 40, frame: frame(b, 0), agentAvailable: true) == nil)
        // Une autre taille voulue redemande la pleine taille.
        p.want(a, now: 50)
        #expect(p.poll(now: 51, frame: frame(b, 0), agentAvailable: true) == .sendVirtio(a))
    }

    @Test func limiteMemoriseePartDirectementReduite() {
        var p = ResizePlanner(remembered: .agent, pixelLimit: ResizePlanner.driverPixelLimit)
        p.want(big, now: 0)
        let r = ResizePlanner.reduced(big, toPixels: ResizePlanner.driverPixelLimit)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(r))
        // Une taille sous la limite n'est pas touchée.
        p.want(a, now: 10)
        #expect(p.poll(now: 11, frame: frame(r, 1), agentAvailable: true) == .sendAgent(a))
    }

    @Test func tailleReduiteRefuseeNEstPasRedemandeeEnBoucle() {
        var p = ResizePlanner(remembered: .agent, pixelLimit: ResizePlanner.driverPixelLimit)
        p.want(big, now: 0)
        let r = ResizePlanner.reduced(big, toPixels: ResizePlanner.driverPixelLimit)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(r))
        p.agentResolutionResult(ok: false, now: 2)
        #expect(p.poll(now: 3, frame: frame(b, 0), agentAvailable: true) == nil)
        #expect(p.poll(now: 30, frame: frame(b, 0), agentAvailable: true) == nil)
    }

    @Test func virtioSeulIgnoreLaLimiteDeSurface() {
        var p = ResizePlanner(virtioOnly: true)
        p.want(big, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: false) == .sendVirtio(big))
        _ = p.poll(now: 10, frame: frame(b, 0), agentAvailable: false)
        #expect(p.pixelLimit == nil)
    }

    @Test func reductionCoupeeEnCoherence() {
        var p = ResizePlanner(remembered: .agent)
        p.allowsReduction = false
        p.want(big, now: 0)
        #expect(p.poll(now: 1, frame: frame(b, 0), agentAvailable: true) == .sendAgent(big))
        p.agentResolutionResult(ok: false, now: 2)
        #expect(p.poll(now: 3, frame: frame(b, 0), agentAvailable: true) == nil)
    }
}
