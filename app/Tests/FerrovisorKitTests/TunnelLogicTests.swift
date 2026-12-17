import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct TunnelLogicTests {
    private func tool(_ name: String, path: String?, problem: String? = nil) -> TunnelTool {
        TunnelTool(
            name: name, path: path, version: nil, configured: false, problem: problem, backendState: nil, dnsName: nil)
    }

    private func item(
        kind: String = "cloudflare-quick", state: String = "stopped", detail: String = "", url: String? = nil,
        running: Bool = true, toolOk: Bool = true, hasToken: Bool = false, restarts: UInt32 = 0
    ) -> TunnelItem {
        TunnelItem(
            id: "a1b2c3", vm: "web", nic: 0, kind: kind, hostname: kind == "cloudflare-named" ? "app.exemple.fr" : nil,
            mode: kind.hasPrefix("tailscale") ? "https" : nil, listenPort: nil, port: 80, httpsBackend: false,
            autostart: true, state: state, url: url, detail: detail, restarts: restarts, vmRunning: running,
            toolOk: toolOk, toolProblem: toolOk ? nil : "cloudflared n'est pas installé. Installation (Homebrew) : brew install cloudflared",
            hasToken: hasToken, isPublic: kind != "tailscale-serve", warning: nil, serviceHint: nil, logPath: "/tmp/x.log")
    }

    @Test func titresEtEtats() {
        #expect(TunnelLogic.title(item()) == "Cloudflare rapide")
        #expect(TunnelLogic.title(item(kind: "cloudflare-named")) == "Cloudflare nommé · app.exemple.fr")
        #expect(TunnelLogic.title(item(kind: "tailscale-funnel")).contains("public"))
        #expect(TunnelLogic.title(item(kind: "tailscale-serve")) == "Tailscale https")
        #expect(TunnelLogic.stateTitle("connected") == "Connecté")
        #expect(TunnelLogic.stateTitle("zzz") == "Arrêté")
        #expect(TunnelLogic.stateLine(item(state: "stopped", running: false)) == "Arrêté (VM arrêtée)")
        #expect(TunnelLogic.stateLine(item(state: "error", detail: "jeton refusé")) == "Erreur : jeton refusé")
        #expect(TunnelLogic.stateLine(item(state: "starting", detail: "relance 2 dans 4 s", restarts: 2)).contains("2 relances"))
        #expect(TunnelLogic.targetText(item(), multipleNics: false) == "port 80")
        #expect(TunnelLogic.targetText(item(), multipleNics: true) == "port 80 de la carte 1")
        #expect(TunnelLogic.modeTitle(autostart: false) == "À la demande")
    }

    @Test func lancementEtCopie() {
        #expect(TunnelLogic.startBlock(item()) == nil)
        #expect(TunnelLogic.startBlock(item(running: false))!.contains("Démarrez la VM"))
        #expect(TunnelLogic.startBlock(item(toolOk: false))!.contains("brew install cloudflared"))
        #expect(TunnelLogic.startBlock(item(kind: "cloudflare-named", hasToken: false))!.contains("Jeton"))
        #expect(TunnelLogic.startBlock(item(kind: "cloudflare-named", hasToken: true)) == nil)
        #expect(!TunnelLogic.canStop(item()))
        #expect(TunnelLogic.canStop(item(state: "connected")))
        #expect(TunnelLogic.copyText(item(state: "connected", url: "https://a.trycloudflare.com")) == "https://a.trycloudflare.com")
        #expect(TunnelLogic.copyText(item(state: "error", url: "https://a.trycloudflare.com")) == nil)
        #expect(TunnelLogic.copyText(item(state: "stopped")) == nil)
    }

    @Test func formulaire() {
        let tools = [tool("cloudflared", path: "/opt/homebrew/bin/cloudflared"), tool("tailscale", path: nil, problem: "Tailscale n'est pas installé. Installez l'app depuis https://tailscale.com/download")]
        var f = TunnelForm()
        f.port = "80"
        // Public : confirmation obligatoire.
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("public"))
        f.confirmPublic = true
        #expect(TunnelLogic.formProblem(f, tools: tools) == nil)
        f.port = "0"
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("Port"))
        f.port = "70000"
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("Port"))
        // Tunnel nommé : nom d'hôte et jeton.
        f.port = "80"
        f.kind = .cloudflareNamed
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("Nom d'hôte"))
        f.hostname = "App.exemple.fr"
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("Nom d'hôte"))
        f.hostname = "app.exemple.fr"
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("jeton"))
        f.token = "eyJ..."
        #expect(TunnelLogic.formProblem(f, tools: tools) == nil)
        // Tailscale absent : l'installation est suggérée, rien n'est fait.
        f.kind = .tailscaleServe
        #expect(TunnelLogic.formProblem(f, tools: tools)!.contains("tailscale.com"))
        let ok = tools + [tool("tailscale", path: "/Applications/Tailscale.app/Contents/MacOS/Tailscale")]
        let withTs = [tools[0], ok[2]]
        f.confirmPublic = false
        #expect(TunnelLogic.formProblem(f, tools: withTs) == nil, "tailnet seul : aucune confirmation")
        f.funnel = true
        #expect(TunnelLogic.formProblem(f, tools: withTs)!.contains("HTTPS"))
        f.mode = .https
        #expect(TunnelLogic.formProblem(f, tools: withTs)!.contains("public"))
        f.listenPort = "8080"
        #expect(TunnelLogic.formProblem(f, tools: withTs)!.contains("443"))
        f.listenPort = "8443"
        f.confirmPublic = true
        #expect(TunnelLogic.formProblem(f, tools: withTs) == nil)
        #expect(TunnelLogic.isPublic(f))
        f.funnel = false
        #expect(!TunnelLogic.isPublic(f))
        #expect(TunnelLogic.toolName(.cloudflareQuick) == "cloudflared")
        #expect(TunnelLogic.toolName(.tailscaleServe) == "tailscale")
    }

    @Test func nomsEtRelectures() {
        #expect(TunnelLogic.validHostname("app.exemple.fr"))
        #expect(!TunnelLogic.validHostname("exemple"))
        #expect(!TunnelLogic.validHostname("-a.fr"))
        #expect(!TunnelLogic.validHostname("a b.fr"))
        #expect(TunnelLogic.shouldReload(tick: 1, tunnels: [item(state: "starting")]))
        #expect(!TunnelLogic.shouldReload(tick: 1, tunnels: [item(state: "connected")]))
        #expect(TunnelLogic.shouldReload(tick: 3, tunnels: [item(state: "connected")]))
        #expect(TunnelLogic.publicWarning.contains("PUBLIC"))
        #expect(TunnelLogic.toolSummary(tool("tailscale", path: nil)) == "tailscale : non installé")
        #expect(TunnelLogic.toolMissingText(tool("cloudflared", path: nil, problem: "brew install cloudflared"))!.contains("brew install"))
    }

    @Test func interfaceWarp() {
        let warp = NetInterface(name: "utun6", kind: "warp", label: "Cloudflare WARP (utun6)", up: true, addresses: ["100.96.0.1"], isDefault: true)
        let ts = NetInterface(name: "utun4", kind: "tailscale", label: "Tailscale (utun4)", up: true, addresses: ["100.77.0.2"], isDefault: false)
        #expect(NetworkLogic.interfaceIcon(warp) != NetworkLogic.interfaceIcon(ts))
        #expect(NetworkLogic.interfaceIcon(warp) == "cloud")
    }

    @Test func cheminDesOutils() {
        let found = TunnelTool(name: "cloudflared", path: "/opt/homebrew/bin/cloudflared", version: "2025.1", configured: false, problem: nil, backendState: nil, dnsName: nil)
        let chosen = TunnelTool(name: "cloudflared", path: "/x/cloudflared", version: nil, configured: true, problem: nil, backendState: nil, dnsName: nil)
        let missing = tool("tailscale", path: nil, problem: "introuvable")
        #expect(TunnelLogic.toolSourceText(found) == "détecté automatiquement")
        #expect(TunnelLogic.toolSourceText(chosen) == "chemin choisi")
        #expect(TunnelLogic.toolSourceText(missing) == "introuvable")
        #expect(TunnelLogic.toolChooseTitle(found) == "Changer…")
        #expect(TunnelLogic.toolChooseTitle(missing) == "Choisir tailscale…")
        #expect(TunnelLogic.toolPathProblem(tool: "cloudflared", path: "/opt/homebrew/bin/cloudflared") == nil)
        #expect(TunnelLogic.toolPathProblem(tool: "tailscale", path: "/Applications/Tailscale.app/Contents/MacOS/Tailscale") == nil)
        #expect(TunnelLogic.toolPathProblem(tool: "cloudflared", path: "cloudflared") != nil)
        #expect(TunnelLogic.toolPathProblem(tool: "cloudflared", path: "/bin/ls")?.contains("ne ressemble pas") == true)
    }
}
