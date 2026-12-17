import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct NetworkLogic15dTests {
    private func dir(
        lat: UInt32 = 0, jit: UInt32 = 0, loss: Float = 0, rate: UInt32 = 0, dup: Float = 0, reo: Float = 0
    ) -> ShapeDirInfo {
        ShapeDirInfo(latencyMs: lat, jitterMs: jit, lossPct: loss, rateKbit: rate, duplicatePct: dup, reorderPct: reo)
    }

    private func shape(_ profile: String, _ o: ShapeDirInfo = ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0), _ i: ShapeDirInfo? = nil) -> ShapeInfo {
        ShapeInfo(profile: profile, label: NetworkLogic.shapeProfileTitle(profile), out: o, inn: i ?? o)
    }

    private func egress(_ mode: String, host: String = "", port: UInt16 = 0) -> EgressInfo {
        EgressInfo(mode: mode, host: host, port: port, user: nil, dns: nil, label: "", hasPassword: false)
    }

    private func live(ok: Bool = true, reason: String = "", opened: UInt64 = 0, refused: UInt64 = 0, cut: UInt64 = 0, udp: Bool? = nil)
        -> EgressLive
    {
        EgressLive(label: "x", ok: ok, reason: reason, opened: opened, refused: refused, cut: cut, udp: udp)
    }

    private func iface(_ name: String, _ kind: String, label: String, up: Bool = true, def: Bool = false) -> NetInterface {
        NetInterface(name: name, kind: kind, label: label, up: up, addresses: [], isDefault: def)
    }

    @Test func profilsEtMenu() {
        #expect(NetworkLogic.shapeProfileOrder == ["none", "3g", "4g", "wifi_poor", "satellite", "lossy10"])
        #expect(NetworkLogic.shapeProfileTitle("none") == "Aucun")
        #expect(NetworkLogic.shapeProfileTitle("wifi_poor") == "Wi-Fi médiocre")
        #expect(NetworkLogic.shapeProfileTitle("lossy10") == "Ligne perdue à 10 %")
        #expect(NetworkLogic.shapeProfileTitle("custom") == "Personnalisé")
        #expect(NetworkLogic.shapeMenuTitle(shape("3g")) == "Qualité du lien : 3G")
        #expect(NetworkLogic.isShapeNone(shape("none")) && !NetworkLogic.isShapeNone(shape("custom")))
    }

    @Test func resumes() {
        #expect(NetworkLogic.shapeSummary(shape("none")) == "Lien sans dégradation.")
        let d = dir(lat: 200, jit: 20, loss: 10, rate: 5000)
        #expect(NetworkLogic.shapeDirText(d) == "200 ms ± 20 ms, 10 % de perte, 5,0 Mbit/s")
        #expect(NetworkLogic.shapeSummary(shape("custom", d)) == "Dans les deux sens : 200 ms ± 20 ms, 10 % de perte, 5,0 Mbit/s")
        let asym = shape("3g", dir(lat: 100, rate: 750), dir(lat: 100, rate: 1500))
        #expect(NetworkLogic.shapeSummary(asym) == "Sortant (VM → réseau) : 100 ms, 750 kbit/s · entrant (réseau → VM) : 100 ms, 1,5 Mbit/s")
        #expect(NetworkLogic.shapeDirText(dir(loss: 0.5)) == "0,5 % de perte")
        #expect(NetworkLogic.shapeDirText(dir(dup: 2, reo: 25)) == "2 % dupliqués, 25 % réordonnés")
        #expect(NetworkLogic.shapeDirText(dir()) == "aucune dégradation")
        #expect(NetworkLogic.percentText(5.13) == "5,13 %")
        #expect(NetworkLogic.percentText(10) == "10 %")
    }

    @Test func compteursEnDirect() {
        #expect(NetworkLogic.shapeLiveText(nil) == nil)
        let lane = { (d: UInt64, l: UInt64, r: UInt64) in
            ShapeLaneInfo(delayed: d, lost: l, lostRate: r, duplicated: 0, reordered: 0, queued: 0)
        }
        let l = ShapeLive(config: shape("custom"), out: lane(5, 1, 0), inn: lane(7, 2, 0))
        #expect(NetworkLogic.shapeLiveText(l) == "12 paquets retardés · 3 perdus volontairement")
        let one = ShapeLive(config: shape("custom"), out: lane(1, 1, 0), inn: lane(0, 0, 4))
        #expect(NetworkLogic.shapeLiveText(one) == "1 paquet retardé · 1 perdu volontairement · 4 perdus (file du débit pleine)")
    }

    @Test func formulairePersonnalise() {
        var f = NetworkLogic.ShapeForm()
        f.latency = "200"
        f.jitter = "20"
        f.loss = "2,5"
        f.rateKbit = "5000"
        let ok = try! NetworkLogic.parseShapeForm(f).get()
        #expect(ok == dir(lat: 200, jit: 20, loss: 2.5, rate: 5000))
        #expect(try! NetworkLogic.parseShapeForm(NetworkLogic.ShapeForm()).get() == dir())
        // Aller-retour par le formulaire.
        #expect(NetworkLogic.ShapeForm(ok).latency == "200")
        #expect(NetworkLogic.ShapeForm(dir()) == NetworkLogic.ShapeForm())
        func fail(_ edit: (inout NetworkLogic.ShapeForm) -> Void) -> String? {
            var g = NetworkLogic.ShapeForm()
            edit(&g)
            if case .failure(let e) = NetworkLogic.parseShapeForm(g) { return e.message }
            return nil
        }
        #expect(fail { $0.loss = "101" } != nil)
        #expect(fail { $0.loss = "-1" } != nil)
        #expect(fail { $0.loss = "abc" } != nil)
        #expect(fail { $0.latency = "1.5" } != nil)
        #expect(fail { $0.latency = "70000" } != nil)
        #expect(fail { $0.rateKbit = "3" }!.contains("8 kbit/s"))
        #expect(fail { $0.reorder = "10" }!.contains("latence"))
        #expect(fail { $0.latency = "50"; $0.reorder = "10" } == nil)
    }

    @Test func sortieTitresEtEtats() {
        let ifs = [iface("en0", "wifi", label: "Wi-Fi (en0)", def: true), iface("utun3", "tailscale", label: "Tailscale (utun3)")]
        #expect(NetworkLogic.egressMenuTitle(egress("default"), interfaces: ifs) == "Sortie : Normale (Mac)")
        #expect(NetworkLogic.egressTitle(egress("interface", host: "utun3"), interfaces: ifs) == "Tailscale (utun3)")
        #expect(NetworkLogic.egressTitle(egress("interface", host: "en9"), interfaces: ifs) == "Interface en9")
        #expect(NetworkLogic.egressTitle(egress("socks5", host: "127.0.0.1", port: 1080), interfaces: []) == "SOCKS5 127.0.0.1:1080")
        #expect(NetworkLogic.egressTitle(egress("http", host: "p", port: 3128), interfaces: []) == "HTTP CONNECT p:3128")
        let s = egress("socks5", host: "h", port: 1)
        #expect(NetworkLogic.egressHealth(egress("default"), live: nil, running: true) == .normal)
        #expect(NetworkLogic.egressHealth(s, live: nil, running: false) == .unknown)
        #expect(NetworkLogic.egressHealth(s, live: live(), running: true) == .active)
        #expect(NetworkLogic.egressHealth(s, live: live(ok: false, reason: "x"), running: true) == .blocked)
        #expect(NetworkLogic.egressStatusText(s, live: live(), running: true) == "Sortie imposée active")
        #expect(
            NetworkLogic.egressStatusText(s, live: live(ok: false, reason: "proxy injoignable"), running: true)
                == "COUPURE DE SÉCURITÉ — trafic bloqué (proxy injoignable)")
        #expect(NetworkLogic.egressStatusText(egress("default"), live: nil, running: false) == "Sortie normale")
        #expect(NetworkLogic.egressStatusText(s, live: nil, running: false).contains("quand la VM tourne"))
    }

    @Test func detailsEtInterfaces() {
        #expect(NetworkLogic.egressLiveText(nil) == nil)
        #expect(NetworkLogic.egressLiveText(live(opened: 1)) == "1 flux ouvert")
        #expect(
            NetworkLogic.egressLiveText(live(opened: 12, refused: 3, cut: 2, udp: false))
                == "12 flux ouverts · 3 refusés par la coupure · 2 coupés · UDP bloqué (le proxy ne le permet pas)")
        #expect(NetworkLogic.egressLiveText(live(opened: 2, udp: true))!.hasSuffix("UDP par le proxy"))
        #expect(NetworkLogic.interfaceMenuTitle(iface("en0", "wifi", label: "Wi-Fi (en0)", def: true)) == "Wi-Fi (en0) · route par défaut")
        #expect(NetworkLogic.interfaceMenuTitle(iface("en5", "ethernet", label: "Ethernet (en5)", up: false)) == "Ethernet (en5) · sans lien")
        #expect(NetworkLogic.interfaceIcon(iface("a", "wifi", label: "")) == "wifi")
        #expect(NetworkLogic.interfaceIcon(iface("a", "tailscale", label: "")) != NetworkLogic.interfaceIcon(iface("a", "vpn", label: "")))
        #expect(NetworkLogic.interfaceIcon(iface("a", "other", label: "")) == "network")
    }

    @Test func formulaireDuProxy() {
        #expect(NetworkLogic.proxyProblem(host: "127.0.0.1", port: "1080", user: "", password: "", hasStoredPassword: false) == nil)
        #expect(NetworkLogic.proxyProblem(host: "proxy.example", port: "8080", user: "louis", password: "x", hasStoredPassword: false) == nil)
        #expect(NetworkLogic.proxyProblem(host: "h", port: "8080", user: "louis", password: "", hasStoredPassword: true) == nil)
        #expect(NetworkLogic.proxyProblem(host: "", port: "1080", user: "", password: "", hasStoredPassword: false)!.contains("Hôte"))
        #expect(NetworkLogic.proxyProblem(host: "a b", port: "1080", user: "", password: "", hasStoredPassword: false) != nil)
        #expect(NetworkLogic.proxyProblem(host: "h", port: "0", user: "", password: "", hasStoredPassword: false)!.contains("Port"))
        #expect(NetworkLogic.proxyProblem(host: "h", port: "70000", user: "", password: "", hasStoredPassword: false) != nil)
        #expect(NetworkLogic.proxyProblem(host: "h", port: "80", user: "louis", password: "", hasStoredPassword: false)!.contains("Trousseau"))
        #expect(NetworkLogic.dnsProblem("") == nil)
        #expect(NetworkLogic.dnsProblem("1.1.1.1") == nil)
        #expect(NetworkLogic.dnsProblem("1.1.1") != nil)
        #expect(NetworkLogic.dnsProblem("a.b.c.d") != nil)
        #expect(NetworkLogic.egressNotice.contains("coupure de sécurité"))
        #expect(NetworkLogic.keychainNote.contains("Trousseau"))
    }

    @Test func captureDesPertesSimulees() {
        // Les paquets perdus par le lien dégradé sont marqués dans l'analyseur de capture.
        let r = CaptureRow(
            seq: 1, tsNs: 0, len: 60, caplen: 60, dir: "in", verdict: "loss", iface: "a/carte1", src: "10.0.2.2",
            dst: "10.0.2.100", proto: "ICMP", info: "Echo reply")
        #expect(CaptureLogic.tone(r) == .lost)
        #expect(CaptureLogic.verdictText(r) == "perte simulée")
        #expect(CaptureLogic.verdictExplanation(r)!.contains("lien dégradé"))
    }
}
