import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct CaptureLogicTests {
    private func row(
        _ seq: UInt64, proto: String = "TCP", verdict: String = "pass", dir: String = "out", ts: UInt64 = 0
    ) -> CaptureRow {
        CaptureRow(
            seq: seq, tsNs: ts, len: 60, caplen: 60, dir: dir, verdict: verdict, iface: "vm/carte1",
            src: "10.0.2.15", dst: "10.0.2.3", proto: proto, info: "x")
    }

    private func status(file: String? = nil) -> CaptureStatus {
        CaptureStatus(
            id: 1, target: "VM app3d", filter: "", file: file, running: true, seen: 1234, matched: 1200,
            blocked: 12, stored: 1200, storedBytes: 0, overwritten: 0, filePackets: 1100, fileDropped: 0,
            fileError: nil, firstSeq: 1, nextSeq: 1201, snaplen: 262144, bufferBytes: 0)
    }

    @Test func couleursParProtocole() {
        #expect(CaptureLogic.tone(row(1, proto: "DNS")) == .dns)
        #expect(CaptureLogic.tone(row(1, proto: "TLS")) == .secure)
        #expect(CaptureLogic.tone(row(1, proto: "QUIC")) == .secure)
        #expect(CaptureLogic.tone(row(1, proto: "HTTP")) == .web)
        #expect(CaptureLogic.tone(row(1, proto: "ARP")) == .local)
        #expect(CaptureLogic.tone(row(1, proto: "ICMPv6")) == .icmp)
        #expect(CaptureLogic.tone(row(1, proto: "SMB2")) == .windows)
        #expect(CaptureLogic.tone(row(1, proto: "TCP")) == .plain)
        // Un paquet coupé prime sur le protocole.
        #expect(CaptureLogic.tone(row(1, proto: "DNS", verdict: "firewall")) == .blocked)
        #expect(CaptureLogic.tone(row(1, proto: "TCP", verdict: "cable")) == .cable)
    }

    @Test func paquetsCoupesMarques() {
        #expect(CaptureLogic.verdictText(row(1)) == nil)
        #expect(CaptureLogic.verdictText(row(1, verdict: "firewall")) == "bloqué")
        #expect(CaptureLogic.verdictText(row(1, verdict: "cable")) == "câble débranché")
        #expect(CaptureLogic.verdictExplanation(row(1, verdict: "firewall"))!.contains("pare-feu"))
        #expect(CaptureLogic.verdictExplanation(row(1)) == nil)
    }

    @Test func tempsRelatif() {
        #expect(CaptureLogic.relativeTime(1_000_001_234, origin: 1_000_000_000) == "0,000001")
        #expect(CaptureLogic.relativeTime(3_500_000_000, origin: 1_000_000_000) == "2,500000")
        #expect(CaptureLogic.relativeTime(5, origin: 10) == "0,000000")
    }

    @Test func fusionSansDoublonEtLimite() {
        var rows: [CaptureRow] = []
        #expect(CaptureLogic.merge(&rows, page: (1...5).map { row($0) }, limit: 10) == 0)
        // Une page qui recoupe la précédente n'ajoute que le nouveau.
        #expect(CaptureLogic.merge(&rows, page: (4...8).map { row($0) }, limit: 10) == 0)
        #expect(rows.map(\.seq) == Array(1...8))
        // Au-delà de la limite, les plus anciennes sortent.
        let out = CaptureLogic.merge(&rows, page: (9...14).map { row($0) }, limit: 10)
        #expect(out == 4)
        #expect(rows.map(\.seq) == Array(5...14))
    }

    @Test func fusionDesMilliersDeLignesRestePlafonnee() {
        var rows: [CaptureRow] = []
        var seq: UInt64 = 1
        for _ in 0..<80 {
            CaptureLogic.merge(&rows, page: (0..<1000).map { _ in defer { seq += 1 }; return row(seq) })
        }
        #expect(rows.count == CaptureLogic.displayLimit)
        #expect(rows.last?.seq == 80_000)
        #expect(rows.first?.seq == 80_000 - UInt64(CaptureLogic.displayLimit) + 1)
    }

    @Test func arbreDepuisLaListeAPlat() {
        let lines = [
            CaptureTreeLine(label: "Ethernet II", offset: 0, len: 14, depth: 0),
            CaptureTreeLine(label: "Destination", offset: 0, len: 6, depth: 1),
            CaptureTreeLine(label: "Source", offset: 6, len: 6, depth: 1),
            CaptureTreeLine(label: "IPv4", offset: 14, len: 20, depth: 0),
            CaptureTreeLine(label: "Drapeaux", offset: 20, len: 2, depth: 1),
            CaptureTreeLine(label: "DF", offset: 20, len: 1, depth: 2),
        ]
        let t = CaptureLogic.tree(lines)
        #expect(t.count == 2)
        #expect(t[0].label == "Ethernet II" && t[0].children?.map(\.label) == ["Destination", "Source"])
        #expect(t[0].children?[0].children == nil)
        #expect(t[1].children?[0].children?[0].label == "DF")
        #expect(t[1].children?[0].children?[0].offset == 20)
        // Une profondeur incohérente (saut de niveau) ne plante pas.
        let odd = CaptureLogic.tree([CaptureTreeLine(label: "a", offset: 0, len: 1, depth: 3)])
        #expect(odd.count == 1)
        #expect(CaptureLogic.tree([]).isEmpty)
    }

    @Test func vidageHexadecimal() {
        let bytes = [UInt8]("GET / HTTP/1.1\r\nHost: x".utf8)
        let l = CaptureLogic.hexLines(bytes)
        #expect(l.count == 2)
        #expect(l[0].offset == "0000" && l[1].offset == "0010")
        #expect(l[0].hex.hasPrefix("47 45 54 20 2f 20 48 54  54 50"))
        #expect(l[0].ascii == "GET / HTTP/1.1..")
        // Dernière ligne : complétée par des blancs pour garder les colonnes alignées.
        #expect(l[0].hex.count == l[1].hex.count)
        #expect(CaptureLogic.hexLines([]).isEmpty)
    }

    @Test func surbrillanceHexadecimale() {
        let bytes = [UInt8](repeating: 0x41, count: 40)
        let l = CaptureLogic.hexLines(bytes, highlight: 14..<20)
        #expect(l[0].highlight == 14...15)
        #expect(l[1].highlight == 0...3)
        #expect(l[2].highlight == nil)
    }

    @Test func fluxTcp() {
        let info = CaptureStreamInfo(
            client: "10.0.2.15:5000", server: "93.184.216.34:80", packets: 6,
            chunks: [
                CaptureStreamChunk(dir: 0, data: Data("GET / HTTP/1.1\r\n\r\n".utf8), gapBefore: 0),
                CaptureStreamChunk(dir: 1, data: Data([0x48, 0x54, 0x00, 0xff, 0x0a]), gapBefore: 7),
            ], clientBytes: 18, serverBytes: 5, truncated: false)
        let t = CaptureLogic.streamBlocks(info, hex: false)
        #expect(t[0].dir == 0 && t[0].text == "GET / HTTP/1.1\r\n\r\n")
        #expect(t[1].dir == 1 && t[1].text == "HT..\n" && t[1].gapBefore == 7)
        let h = CaptureLogic.streamBlocks(info, hex: true)
        #expect(h[0].text.hasPrefix("0000  47 45 54"))
        #expect(CaptureLogic.streamTitle(info).contains("6 paquets"))
        #expect(CaptureLogic.streamPlainText(info).hasPrefix("GET / HTTP/1.1"))
    }

    @Test func protocolesPortesParTcp() {
        for p in ["TCP", "TLS", "HTTP", "SMB2"] { #expect(CaptureLogic.isTcpFlow(row(1, proto: p))) }
        for p in ["UDP", "DNS", "ARP", "ICMP"] { #expect(!CaptureLogic.isTcpFlow(row(1, proto: p))) }
    }

    @Test func etatDeLaCapture() {
        let t = CaptureLogic.statusText(status(file: "/tmp/x/c.pcapng"))
        #expect(t.hasPrefix("En cours"))
        #expect(t.contains("1\u{202F}234 vus"))
        #expect(t.contains("1\u{202F}200 retenus"))
        #expect(t.contains("12 bloqués ou perdus"))
        #expect(t.contains("c.pcapng"))
        #expect(CaptureLogic.grouped(0) == "0")
        #expect(CaptureLogic.grouped(999) == "999")
        #expect(CaptureLogic.grouped(1_000) == "1\u{202F}000")
    }

    @Test func nomDExport() {
        #expect(CaptureLogic.exportName(target: "Capture · app3d") == "capture-capture-app3d.pcapng")
        #expect(CaptureLogic.exportName(target: "···") == "capture-reseau.pcapng")
    }

    @Test func wiresharkMasqueSiAbsent() {
        #expect(CaptureLogic.wiresharkPath(exists: { _ in false }) == nil)
        #expect(CaptureLogic.wiresharkPath(exists: { $0 == "/Applications/Wireshark.app" }) == "/Applications/Wireshark.app")
    }

    @Test func filtreVideOuInvalide() {
        #expect(CaptureLogic.filterProblem("") == nil)
        #expect(CaptureLogic.filterProblem("   ") == nil)
        #expect(CaptureLogic.filterProblem("port 53 and host 10.0.2.15") == nil)
        let bad = CaptureLogic.filterProblem("host 10.0.2")
        #expect(bad != nil && bad!.contains("colonne"))
        #expect(CaptureLogic.filterProblem("tcp and (port 80") != nil)
    }

    @Test func demarrageExigeUneVmEnMarche() {
        #expect(CaptureLogic.startBlock(vmRunning: false, isNetworkScope: false) != nil)
        #expect(CaptureLogic.startBlock(vmRunning: true, isNetworkScope: false) == nil)
        #expect(CaptureLogic.startBlock(vmRunning: false, isNetworkScope: true) == nil)
    }

    @Test func cibleDeFenetre() {
        #expect(CaptureWindowTarget(vm: "app3d").title == "Capture · app3d")
        #expect(CaptureWindowTarget(network: "lab").title == "Capture · réseau lab")
        #expect(CaptureWindowTarget(network: "lab").isNetwork)
        #expect(CaptureWindowTarget(vm: "a") != CaptureWindowTarget(vm: "b"))
    }
}

@Suite struct NetworkLogic15cTests {
    private func nic(_ ip: String?) -> VmNic {
        VmNic(index: 0, network: "partage", mac: "52:54:00:00:00:01", ip: ip, linkDown: false, firewallTemplate: "allow_all", firewallRules: 0, shaping: ShapeInfo(profile: "none", label: "Aucun", out: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0), inn: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0)), egress: EgressInfo(mode: "default", host: "", port: 0, user: nil, dns: nil, label: "", hasPassword: false))
    }

    @Test func adresseEnAttente() {
        #expect(NetworkLogic.ipText(ip: nil, vmActive: true) == "en attente d'adresse…")
        #expect(NetworkLogic.ipText(ip: "", vmActive: true) == "en attente d'adresse…")
        #expect(NetworkLogic.ipText(ip: nil, vmActive: false) == "—")
        #expect(NetworkLogic.ipText(ip: "10.0.2.105", vmActive: true) == "10.0.2.105")
        #expect(NetworkLogic.ipText(ip: "10.0.2.105", vmActive: false) == "10.0.2.105")
    }

    @Test func rafraichissementDesCartes() {
        // Pas d'adresse : à chaque seconde.
        for t in 0..<6 { #expect(NetworkLogic.shouldReloadNics(tick: t, nics: [nic(nil)], vmActive: true)) }
        // Adresse connue : toutes les 5 secondes.
        let ticks = (0..<10).filter { NetworkLogic.shouldReloadNics(tick: $0, nics: [nic("10.0.2.5")], vmActive: true) }
        #expect(ticks == [0, 5])
        // VM arrêtée : jamais.
        #expect(!NetworkLogic.shouldReloadNics(tick: 0, nics: [nic(nil)], vmActive: false))
    }

    @Test func proprietaireDuBail() {
        #expect(NetworkLogic.leaseOwner(vm: "app3d", hostname: "DESKTOP") == "app3d")
        #expect(NetworkLogic.leaseOwner(vm: nil, hostname: "DESKTOP") == "DESKTOP")
        #expect(NetworkLogic.leaseOwner(vm: nil, hostname: nil) == "—")
    }
}
