import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct NetworkLogic15bTests {
    private func rule(
        _ dir: String = "out", _ action: String = "block", _ proto: String = "tcp", net: String? = nil,
        ports: String? = nil, hits: UInt64 = 0
    ) -> FirewallRuleInfo {
        FirewallRuleInfo(
            direction: dir, action: action, proto: proto, net: net, ports: ports, comment: nil, hits: hits)
    }

    private func fwd(
        port: UInt16 = 8080, active: Bool = true, ip: String? = "10.0.2.101", message: String = "active"
    ) -> PortForwardInfo {
        PortForwardInfo(
            network: "partage", proto: "tcp", listen: "127.0.0.1", port: port, target: "web", targetPort: 80, owner: nil,
            active: active, targetIp: ip, message: message, accepted: 0, activeConns: 0, bytesIn: 0, bytesOut: 0)
    }

    @Test func modelesEtTitres() {
        #expect(NetworkLogic.firewallTemplates.map(\.id) == ["allow_all", "internet_only", "local_blocked", "cut"])
        #expect(NetworkLogic.templateTitle("internet_only") == "Internet seulement")
        #expect(NetworkLogic.templateTitle(nil) == "Personnalisé")
        #expect(NetworkLogic.firewallTitle(template: "cut", rules: 0) == "Coupé")
        #expect(NetworkLogic.firewallTitle(template: nil, rules: 1) == "Personnalisé (1 règle)")
        #expect(NetworkLogic.firewallTitle(template: nil, rules: 3) == "Personnalisé (3 règles)")
    }

    @Test func texteDesRegles() {
        #expect(
            NetworkLogic.ruleText(rule(net: "10.0.0.0/8", ports: "80,443"))
                == "Sortant · Bloquer · TCP · 10.0.0.0/8 · ports 80,443")
        #expect(NetworkLogic.ruleText(rule("in", "allow", "any")) == "Entrant · Autoriser · Tous")
        #expect(NetworkLogic.ruleHitsText(rule(hits: 0)) == "—")
        #expect(NetworkLogic.ruleHitsText(rule(hits: 1)) == "1 bloqué")
        #expect(NetworkLogic.ruleHitsText(rule("in", "allow", hits: 3)) == "3 autorisés")
    }

    @Test func validationDesRegles() {
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "", ports: "") == nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "10.0.0.0/8", ports: "80, 443,1000-2000") == nil)
        #expect(NetworkLogic.ruleProblem(proto: "any", net: "1.2.3.4", ports: "") == nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "10.0.0/8", ports: "") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "10.0.0.0/33", ports: "") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "a.b.c.d", ports: "") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "", ports: "0") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "", ports: "9-3") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "", ports: "80,") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "tcp", net: "", ports: "70000") != nil)
        #expect(NetworkLogic.ruleProblem(proto: "icmp", net: "", ports: "80")!.contains("ICMP"))
    }

    @Test func coupure() {
        #expect(NetworkLogic.cutButtonTitle(down: false) == "Couper le câble")
        #expect(NetworkLogic.cutButtonTitle(down: true) == "Rebrancher le câble")
        #expect(NetworkLogic.linkText(down: true) == "Câble débranché")
        #expect(NetworkLogic.linkText(down: false) == "Câble branché")
    }

    @Test func redirections() {
        #expect(NetworkLogic.forwardTitle(fwd()) == "127.0.0.1:8080 → web:80 (TCP)")
        #expect(NetworkLogic.forwardHealth(fwd()) == .active)
        #expect(NetworkLogic.forwardHealth(fwd(ip: nil)) == .waiting)
        #expect(NetworkLogic.forwardHealth(fwd(active: false, ip: nil, message: "inactive : la VM « web » n'est pas démarrée")) == .off)
        #expect(
            NetworkLogic.forwardHealth(fwd(active: false, message: "le port 8080 (tcp) est déjà utilisé sur le Mac")) == .problem)
        #expect(NetworkLogic.supportsForwards(.shared) && NetworkLogic.supportsForwards(.internal))
        #expect(!NetworkLogic.supportsForwards(.isolated))
        #expect(NetworkLogic.exposeWarning.contains("0.0.0.0"))
        #expect(NetworkLogic.forwardUsage(fwd()) == "aucune connexion")
    }

    @Test func validationDuFormulaireDeRedirection() {
        let ex = [fwd(port: 8080)]
        #expect(NetworkLogic.forwardProblem(port: "8081", target: "web", targetPort: "80", existing: ex, proto: "tcp") == nil)
        #expect(NetworkLogic.forwardProblem(port: "8080", target: "web", targetPort: "80", existing: ex, proto: "udp") == nil)
        #expect(NetworkLogic.forwardProblem(port: "8080", target: "web", targetPort: "80", existing: ex, proto: "tcp")!.contains("déjà redirigé"))
        #expect(NetworkLogic.forwardProblem(port: "0", target: "web", targetPort: "80", existing: [], proto: "tcp") != nil)
        #expect(NetworkLogic.forwardProblem(port: "x", target: "web", targetPort: "80", existing: [], proto: "tcp") != nil)
        #expect(NetworkLogic.forwardProblem(port: "80", target: " ", targetPort: "80", existing: [], proto: "tcp") != nil)
        #expect(NetworkLogic.forwardProblem(port: "80", target: "web", targetPort: "70000", existing: [], proto: "tcp") != nil)
    }

    @Test func debitsEtCourbe() {
        #expect(NetworkLogic.rateText(0) == "0 bit/s")
        #expect(NetworkLogic.rateText(850) == "850 bit/s")
        #expect(NetworkLogic.rateText(12_300) == "12,3 kbit/s")
        #expect(NetworkLogic.rateText(2_500_000) == "2,5 Mbit/s")
        #expect(NetworkLogic.rateText(1_250_000_000) == "1,2 Gbit/s" || NetworkLogic.rateText(1_250_000_000) == "1,3 Gbit/s")
        #expect(NetworkLogic.rateText(150_000_000) == "150 Mbit/s")
        let s = NetworkLogic.sparkline([0, 50, 100], count: 5)
        #expect(s == [0, 0, 0, 0.5, 1])
        #expect(NetworkLogic.sparkline([], count: 3) == [0, 0, 0])
        #expect(NetworkLogic.sparkline(Array(repeating: 10, count: 80), count: 60).count == 60)
    }

    @Test func pertesEtFlux() {
        func st(q: UInt64, l: UInt64, f: UInt64) -> NicStats {
            NicStats(
                network: "partage", vm: "a", nic: 0, mac: "m", ip: nil, linkUp: true, outFrames: 0, outBytes: 0,
                inFrames: 0, inBytes: 0, dropsQueue: q, dropsLink: l, dropsFirewall: f, outBps: 0, inBps: 0,
                historyOut: [], historyIn: [], connections: 0, flows: [],
                firewall: FirewallInfo(
                    template: nil, defaultIn: "allow", defaultOut: "allow", blockOther: false, rules: [],
                    blockedTotal: 0, defaultInBlocked: 0, defaultOutBlocked: 0, otherBlocked: 0),
                shaping: nil, egress: nil)
        }
        #expect(NetworkLogic.dropsText(st(q: 0, l: 0, f: 0)) == "0")
        #expect(NetworkLogic.dropsText(st(q: 1, l: 2, f: 3)) == "6 (pare-feu 3, câble 2, file pleine 1)")
        let flow = NicFlow(tcp: true, dst: "93.184.216.34", dstPort: 443, outBytes: 2048, inBytes: 3 * 1024 * 1024, ageSecs: 4)
        #expect(NetworkLogic.flowText(flow) == "TCP 93.184.216.34:443 · ↑ 2 Kio ↓ 3 Mio")
        let all = [st(q: 0, l: 0, f: 0)]
        #expect(NetworkLogic.stats(for: 0, in: all) != nil)
        #expect(NetworkLogic.stats(for: 1, in: all) == nil)
    }
}
