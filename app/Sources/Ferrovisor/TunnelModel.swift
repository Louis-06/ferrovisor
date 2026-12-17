import AppKit
import FerrovisorKit
import Foundation
import Observation

/// État de la section « Tunnels » (thread principal).
@MainActor @Observable
final class TunnelUI {
    /// Tunnels par VM.
    var tunnels: [String: [TunnelItem]] = [:]
    /// Outils détectés (cloudflared, tailscale).
    var tools: [TunnelTool] = []
    /// VM pour laquelle la feuille d'ajout est ouverte.
    var addTarget: String?
    var form = TunnelForm()
    var formError: String?
    var adding = false
    /// Tunnel dont le journal est affiché, et son texte.
    var logTarget: TunnelItem?
    var logLines: [String] = []
    /// Dernière URL copiée (retour visuel).
    var copiedId: String?

    func startAdd(vm: String, defaultKind: TunnelForm.Kind = .cloudflareQuick) {
        var f = TunnelForm()
        f.kind = defaultKind
        form = f
        formError = nil
        adding = false
        addTarget = vm
    }
}

extension AppModel {
    func loadTunnels(_ vm: String) async {
        let ui = tunnelUI
        do {
            ui.tunnels[vm] = try await service.tunnels(vm: vm)
        } catch {
            ui.tunnels[vm] = []
        }
    }

    func loadTunnelTools() async {
        tunnelUI.tools = (try? await service.tunnelTools()) ?? []
    }

    func addTunnel(vm: String) async {
        let ui = tunnelUI
        if let p = TunnelLogic.formProblem(ui.form, tools: ui.tools) {
            ui.formError = p
            return
        }
        ui.adding = true
        defer { ui.adding = false }
        do {
            _ = try await service.addTunnel(ui.form, vm: vm)
            ui.addTarget = nil
            ui.form = TunnelForm()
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
        tunnelUI.logLines = (try? await service.tunnelLogs(t.id, lines: 200)) ?? []
    }

    func copyTunnelURL(_ t: TunnelItem) {
        guard let text = TunnelLogic.copyText(t) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        tunnelUI.copiedId = t.id
    }
}
