import AppKit
import FerrovisorKit
import Foundation
import Observation

/// État de la section « Tunnels » (thread principal).
@MainActor @Observable
final class TunnelUI {
    /// Tunnels par VM.
    var tunnels: [String: [TunnelItem]] = [:]
    /// Lecture de la liste en échec, par VM (la dernière liste connue reste affichée).
    var listError: [String: String] = [:]
    /// Outils détectés (cloudflared, tailscale).
    var tools: [TunnelTool] = []
    /// VM pour laquelle la feuille d'ajout est ouverte.
    var addTarget: String?
    var form = tunnelFormNew(kind: .cloudflareQuick)
    var formError: String?
    /// Erreur du choix d'un chemin d'outil.
    var toolError: String?
    var adding = false
    /// Tunnel dont le journal est affiché, et son texte.
    var logTarget: TunnelItem?
    var logLines: [String] = []
    /// Dernière URL copiée (retour visuel).
    var copiedId: String?

    func startAdd(vm: String, defaultKind: TunnelFormKind = .cloudflareQuick) {
        form = tunnelFormNew(kind: defaultKind)
        formError = nil
        adding = false
        addTarget = vm
    }
}

extension AppModel {
    func loadTunnels(_ vm: String) async {
        let ui = tunnelUI
        do {
            let list = try await service.tunnels(vm: vm)
            if ui.tunnels[vm] != list { ui.tunnels[vm] = list }
            if ui.listError[vm] != nil { ui.listError[vm] = nil }
        } catch {
            if ui.listError[vm] != message(for: error) { ui.listError[vm] = message(for: error) }
        }
    }

    func loadTunnelTools() async {
        do {
            tunnelUI.tools = try await service.tunnelTools()
        } catch { tunnelUI.toolError = message(for: error) }
    }

    /// Mémorise (ou oublie : `path == nil`) le chemin d'un outil, puis relit la détection.
    func setTunnelToolPath(_ tool: String, path: String?) async {
        let ui = tunnelUI
        if let path, let p = tunnelToolPathProblem(tool: tool, path: path) {
            ui.toolError = p
            return
        }
        do {
            try await service.setTunnelToolPath(tool, path: path)
            ui.toolError = nil
        } catch { ui.toolError = message(for: error) }
        await loadTunnelTools()
    }

    /// Ouvre le sélecteur de fichiers pour choisir l'exécutable d'un outil.
    func chooseTunnelTool(_ tool: String) async {
        let panel = NSOpenPanel()
        panel.title = String(localized: "Choisir l'exécutable \(tool)")
        panel.message = String(localized: "Sélectionnez le programme \(tool) installé sur ce Mac.")
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.treatsFilePackagesAsDirectories = true
        panel.directoryURL = URL(fileURLWithPath: "/opt/homebrew/bin")
        guard panel.runModal() == .OK, let url = panel.url else { return }
        await setTunnelToolPath(tool, path: url.path)
    }

    func addTunnel(vm: String) async {
        let ui = tunnelUI
        if let p = tunnelFormProblem(form: ui.form, tools: ui.tools) {
            ui.formError = p
            return
        }
        ui.adding = true
        defer { ui.adding = false }
        do {
            _ = try await service.addTunnel(ui.form, vm: vm)
            ui.addTarget = nil
            ui.form = tunnelFormNew(kind: .cloudflareQuick)
            await loadTunnels(vm)
        } catch { ui.formError = message(for: error) }
    }

    func removeTunnel(_ t: TunnelItem) async {
        do {
            try await service.removeTunnel(t.id)
            await loadTunnels(t.vm)
        } catch { errorMessage = message(for: error) }
    }

    func startTunnel(_ t: TunnelItem) async {
        do {
            try await service.startTunnel(t.id)
            await loadTunnels(t.vm)
        } catch { errorMessage = message(for: error) }
    }

    func stopTunnel(_ t: TunnelItem) async {
        do {
            try await service.stopTunnel(t.id)
            await loadTunnels(t.vm)
        } catch { errorMessage = message(for: error) }
    }

    func setTunnelAutostart(_ t: TunnelItem, _ on: Bool) async {
        do {
            try await service.setTunnelAutostart(t.id, on)
            await loadTunnels(t.vm)
        } catch { errorMessage = message(for: error) }
    }

    func showTunnelLog(_ t: TunnelItem) async {
        tunnelUI.logTarget = t
        do {
            tunnelUI.logLines = try await service.tunnelLogs(t.id, lines: 200)
        } catch { tunnelUI.logLines = [message(for: error)] }
    }

    func copyTunnelURL(_ t: TunnelItem) {
        guard let text = tunnelCopyText(tunnel: t) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        tunnelUI.copiedId = t.id
    }
}
