import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct NetworkLogicTests {
    private func net(_ name: String, _ kind: NetworkKind = .shared, dhcp: Bool = true) -> NetworkSummary {
        NetworkSummary(
            name: name, kind: kind, subnet: "10.0.2.0/24", dhcp: dhcp, cards: 0, leases: 0, reservations: [],
            interface: nil, bpfFallback: false)
    }

    @Test func titresEtResume() {
        #expect(NetworkLogic.kindTitle(.shared) == "Partagé (NAT)")
        #expect(NetworkLogic.kindTitle(.internal) == "Interne")
        #expect(NetworkLogic.kindTitle(.isolated) == "Isolé")
        #expect(NetworkLogic.summary(net("partage")) == "Partagé (NAT) · 10.0.2.0/24 · DHCP")
        #expect(NetworkLogic.summary(net("lab", .isolated, dhcp: false)) == "Isolé · 10.0.2.0/24 · sans DHCP")
        #expect(NetworkLogic.kindExplanation(.shared).contains("Internet"))
        #expect(NetworkLogic.kindExplanation(.internal).contains("sans Internet"))
    }

    @Test func suppressionBloquee() {
        #expect(NetworkLogic.deleteBlock(net("partage"), usedBy: []) != nil)
        #expect(NetworkLogic.deleteBlock(net("lab"), usedBy: ["a", "b"])!.contains("a, b"))
        #expect(NetworkLogic.deleteBlock(net("lab"), usedBy: []) == nil)
    }

    @Test func validationDuNom() {
        let ex = ["partage", "Lab"]
        #expect(NetworkLogic.nameProblem("", existing: ex) != nil)
        #expect(NetworkLogic.nameProblem("   ", existing: ex) != nil)
        #expect(NetworkLogic.nameProblem("lab", existing: ex) == "Ce nom existe déjà.")
        #expect(NetworkLogic.nameProblem("été", existing: ex) != nil)
        #expect(NetworkLogic.nameProblem("a b", existing: ex) != nil)
        #expect(NetworkLogic.nameProblem(String(repeating: "x", count: 33), existing: ex) != nil)
        #expect(NetworkLogic.nameProblem("dmz-2", existing: ex) == nil)
        #expect(NetworkLogic.nameProblem("test_1", existing: ex) == nil)
    }

    @Test func nomPropose() {
        #expect(NetworkLogic.suggestName(existing: ["partage"]) == "reseau")
        #expect(NetworkLogic.suggestName(existing: ["partage", "Reseau"]) == "reseau-2")
        #expect(NetworkLogic.suggestName(existing: ["reseau", "reseau-2"]) == "reseau-3")
    }

    @Test func menuDeCarte() {
        let n = [net("partage"), net("lab")]
        #expect(NetworkLogic.menuChoices(networks: n, current: "lab") == ["partage", "lab"])
        // Réseau disparu : il reste visible (en tête) pour ne pas masquer la configuration.
        #expect(NetworkLogic.menuChoices(networks: n, current: "ancien") == ["ancien", "partage", "lab"])
    }

    @Test func cartes() {
        let a = VmNic(index: 0, network: "partage", mac: "52:54:00:00:00:01", ip: "10.0.2.101", linkDown: false, firewallTemplate: nil, firewallRules: 0, shaping: ShapeInfo(profile: "none", label: "Aucun", out: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0), inn: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0)), egress: EgressInfo(mode: "default", host: "", port: 0, user: nil, dns: nil, label: "", hasPassword: false))
        let b = VmNic(index: 1, network: "lab", mac: "52:54:00:00:00:02", ip: nil, linkDown: false, firewallTemplate: nil, firewallRules: 0, shaping: ShapeInfo(profile: "none", label: "Aucun", out: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0), inn: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0)), egress: EgressInfo(mode: "default", host: "", port: 0, user: nil, dns: nil, label: "", hasPassword: false))
        #expect(NetworkLogic.nicText(a) == "Carte 1 · partage · 10.0.2.101")
        #expect(NetworkLogic.nicText(b) == "Carte 2 · lab · adresse inconnue")
        #expect(NetworkLogic.nicEditBlock(running: false, stopped: true) == nil)
        #expect(NetworkLogic.nicEditBlock(running: true, stopped: false) != nil)
        #expect(NetworkLogic.nicEditBlock(running: false, stopped: false) != nil)
        #expect(NetworkLogic.canAddNic(count: 3))
        #expect(!NetworkLogic.canAddNic(count: 4))
    }

    @Test func baux() {
        #expect(NetworkLogic.expiryText(expires: 100, now: 200) == "expiré")
        #expect(NetworkLogic.expiryText(expires: 230, now: 200) == "dans moins d'une minute")
        #expect(NetworkLogic.expiryText(expires: 200 + 59 * 60, now: 200) == "dans 59 min")
        #expect(NetworkLogic.expiryText(expires: 200 + 86_340, now: 200) == "dans 23 h 59 min")
    }

    @Test func octets() {
        #expect(NetworkLogic.bytesText(512) == "512 o")
        #expect(NetworkLogic.bytesText(2048) == "2 Kio")
        #expect(NetworkLogic.bytesText(5 * 1_048_576) == "5 Mio")
        #expect(NetworkLogic.bytesText(1_610_612_736) == "1,5 Gio")
    }
}
