import Foundation

/// Accès au cœur Rust. Les appels bloquants s'exécutent hors du thread principal.
public final class VmService: Sendable {
    private let manager = FvManager()

    public init() {}

    public func list() async throws -> [VmInfo] {
        try await Task.detached { [manager] in try manager.listVms() }.value
    }

    public func create(_ request: CreateVmRequest) async throws -> VmInfo {
        try await Task.detached { [manager] in try manager.createVm(req: request) }.value
    }

    /// Bloquant côté Rust (jusqu'à ~12 s avec l'appui automatique).
    public func start(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.startVm(name: name) }.value
    }

    public func stop(_ name: String, force: Bool) async throws {
        try await Task.detached { [manager] in try manager.stopVm(name: name, force: force) }.value
    }

    /// Termine l'installation automatique : éjecte l'ISO, l'autounattend et les outils, puis
    /// redémarre la VM (une seule tentative). Bloquant côté Rust.
    public func finishInstall(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.finishInstall(name: name) }.value
    }

    /// Reconnaît une ISO Linux (lecture seule) : distribution, installation automatique possible.
    public func inspectIso(_ path: String) async -> IsoInspection {
        await Task.detached { [manager] in manager.inspectIso(path: path) }.value
    }

    /// Reprend une installation automatique Linux en échec (disque vierge, redémarrage).
    public func retryInstall(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.retryInstall(name: name) }.value
    }

    /// Abandonne l'installation automatique Linux : installation assistée, média de réponses effacé.
    public func revertInstallToManual(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.revertInstallToManual(name: name) }.value
    }

    /// Le démarrage repart-il d'un disque vierge (installation automatique interrompue) ?
    public func startErasesDisk(_ name: String) async throws -> Bool {
        try await Task.detached { [manager] in try manager.startErasesDisk(name: name) }.value
    }

    public func eject(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.ejectIso(name: name) }.value
    }

    /// Attache le média « Outils Ferrovisor » (à chaud si la VM tourne). Bloquant côté Rust : le
    /// premier appel télécharge ~880 Mo de pilotes virtio-win.
    public func attachTools(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.attachTools(name: name) }.value
    }

    public func detachTools(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.detachTools(name: name) }.value
    }

    /// Change le mode clavier de la VM (persisté).
    public func setKeyboardMode(_ name: String, _ mode: KeyboardMode) async throws {
        try await Task.detached { [manager] in
            try manager.setKeyboardMode(name: name, mode: mode)
        }.value
    }

    /// Active ou coupe le partage du presse-papiers (persisté).
    public func setClipboardSharing(_ name: String, _ enabled: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setClipboardSharing(name: name, enabled: enabled)
        }.value
    }

    /// Partage un dossier du Mac de plus (persisté).
    public func addShare(_ name: String, path: String, readOnly: Bool) async throws -> ShareChange {
        try await Task.detached { [manager] in
            try manager.addShare(name: name, path: path, readOnly: readOnly)
        }.value
    }

    public func setShareReadOnly(_ name: String, share: String, _ readOnly: Bool) async throws -> ShareChange {
        try await Task.detached { [manager] in
            try manager.setShareReadOnly(name: name, share: share, readOnly: readOnly)
        }.value
    }

    /// Retire un dossier partagé (persisté).
    public func removeShare(_ name: String, share: String) async throws -> ShareChange {
        try await Task.detached { [manager] in try manager.removeShare(name: name, share: share) }.value
    }

    /// Samba (Homebrew) est-il installé ?
    /// Contrôles de l'installation (lectures de disque : jamais sur le fil de l'interface).
    public func hostSupport() async -> HostSupport {
        await Task.detached { [manager] in
            HostSupport(
                sharing: manager.sambaInstalled(),
                gpu3dUnavailable: manager.gpu3dUnavailableReason(),
                gpu3dDefault: manager.gpu3dDefault(),
                gpu3dLinuxUnavailable: manager.gpu3dLinuxUnavailableReason())
        }.value
    }

    /// Règle le suivi de la taille de la fenêtre Écran (persisté).
    public func setDisplayResize(_ name: String, _ mode: DisplayResize) async throws {
        try await Task.detached { [manager] in
            try manager.setDisplayResize(name: name, mode: mode)
        }.value
    }

    /// Réglages d'écran en un bloc (mode, résolution fixe, échelle, Retina), validés par le cœur
    /// Rust puis persistés (étape 20a).
    public func updateDisplay(_ name: String, _ change: DisplayChange) async throws {
        try await Task.detached { [manager] in
            try manager.updateDisplay(name: name, change: change)
        }.value
    }

    /// Envoie la résolution fixe à une VM en marche (GPU virtio) ; `nil` si rien à appliquer.
    @discardableResult
    public func applyDisplayLive(_ name: String) async throws -> DisplaySize? {
        try await Task.detached { [manager] in
            try manager.applyDisplayLive(name: name)
        }.value
    }

    public func pause(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.pauseVm(name: name) }.value
    }

    public func unpause(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.unpauseVm(name: name) }.value
    }

    /// Enregistre la mémoire puis éteint ; `start` reprend.
    public func suspend(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.suspendVm(name: name) }.value
    }

    public func discardSuspended(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.discardSuspended(name: name) }.value
    }

    /// Processeurs, mémoire et disque (VM arrêtée ; le disque ne fait que grandir).
    public func updateHardware(_ name: String, cpus: UInt32, memoryMib: UInt64, diskGib: UInt64) async throws {
        try await Task.detached { [manager] in
            try manager.updateHardware(name: name, cpus: cpus, memoryMib: memoryMib, diskGib: diskGib)
        }.value
    }

    public func exportDiagnostic(to url: URL) async throws {
        try await Task.detached { [manager] in try manager.exportDiagnostic(path: url.path) }.value
    }

    /// `hours` = 0 : désactivés.
    public func setAutoSnapshots(_ name: String, hours: UInt32, keep: UInt32) async throws {
        try await Task.detached { [manager] in
            try manager.setAutoSnapshots(name: name, everyHours: hours, keep: keep)
        }.value
    }

    /// Prend l'instantané automatique de la VM s'il est temps.
    public func autoSnapshot(_ name: String) async throws -> Bool {
        try await Task.detached { [manager] in try manager.autoSnapshot(name: name) }.value
    }

    /// VM ordinaire ↔ modèle (VM arrêtée).
    public func setTemplate(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.setTemplate(name: name, on: on) }.value
    }

    public func setStartAtLogin(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.setStartAtLogin(name: name, on: on) }.value
    }

    /// Ajoute ou retire les prises USB (VM arrêtée ; persisté).
    public func setExtraScreens(_ name: String, _ extra: Int) async throws {
        try await Task.detached { [manager] in
            try manager.setExtraScreens(name: name, extra: UInt32(extra))
        }.value
    }

    public func setUsbPorts(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.setUsbPorts(name: name, on: on) }.value
    }

    public func usbDevices(_ name: String) async throws -> [UsbDeviceInfo] {
        try await Task.detached { [manager] in try manager.usbDevices(name: name) }.value
    }

    /// Branche ou rend un appareil. Peut attendre l'accord demandé par macOS.
    public func usbSet(_ name: String, _ id: String, attached: Bool) async throws {
        try await Task.detached { [manager] in
            if attached {
                try manager.usbAttach(name: name, id: id)
            } else {
                try manager.usbDetach(name: name, id: id)
            }
        }.value
    }

    /// Active ou coupe la virtualisation imbriquée (VM Linux arrêtée ; persisté).
    public func setNested(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.setNested(name: name, on: on) }.value
    }

    /// Donne ou retire à la VM le micro du Mac (VM arrêtée ; persisté).
    public func setMic(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.setMic(name: name, on: on) }.value
    }

    /// Ajoute ou retire la carte son (VM arrêtée ; persisté).
    public func setAudio(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setAudio(name: name, on: on)
        }.value
    }

    /// Active ou coupe la haute résolution Retina (persisté).
    public func setDisplayRetina(_ name: String, _ retina: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setDisplayRetina(name: name, retina: retina)
        }.value
    }

    /// Active ou coupe l'accélération 3D (expérimental ; VM arrêtée ; persisté). Refusé tant que le
    /// pilote 3D est installé dans Windows.
    public func setDisplayGpu3d(_ name: String, _ enabled: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setDisplayGpu3d(name: name, enabled: enabled)
        }.value
    }

    /// Active la 3D (VM arrêtée) et arme l'installation automatique du pilote ; `cutSecureBoot` :
    /// l'utilisateur a confirmé la coupure de Secure Boot.
    public func enableGpu3d(_ name: String, cutSecureBoot: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.enableGpu3d(name: name, cutSecureBoot: cutSecureBoot)
        }.value
    }

    /// Désactive la 3D ; `true` : désinstallation du pilote armée (la VM doit tourner).
    public func disableGpu3d(_ name: String) async throws -> Bool {
        try await Task.detached { [manager] in try manager.disableGpu3d(name: name) }.value
    }

    /// Relance l'installation automatique après un échec.
    public func retryGpu3d(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.retryGpu3d(name: name) }.value
    }

    /// Réactive Secure Boot (VM arrêtée, 3D coupée).
    public func restoreSecureBoot(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.restoreSecureBoot(name: name) }.value
    }

    /// État Secure Boot d'une VM (firmware, certificats enrôlés).
    public func secureBootInfo(_ name: String) async throws -> SecureBootInfo {
        try await Task.detached { [manager] in try manager.secureBootInfo(name: name) }.value
    }

    /// Active ou coupe Secure Boot (VM arrêtée) : firmware Ferrovisor, clés enrôlées.
    public func setSecureBoot(_ name: String, _ enabled: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setSecureBoot(name: name, enabled: enabled)
        }.value
    }

    // MARK: Réseaux (étape 15a)

    public func networks() async throws -> [NetworkSummary] {
        try await Task.detached { [manager] in try manager.listNetworks() }.value
    }

    public func networkDetail(_ name: String) async throws -> NetworkDetail {
        try await Task.detached { [manager] in try manager.showNetwork(name: name) }.value
    }

    public func createNetwork(
        _ name: String, kind: NetworkKind, subnet: String?, dhcp: Bool?
    ) async throws -> NetworkSummary {
        try await Task.detached { [manager] in
            try manager.createNetwork(name: name, kind: kind, subnet: subnet, dhcp: dhcp)
        }.value
    }

    public func createBridgeNetwork(_ name: String, interface: String, bpfFallback: Bool) async throws
        -> NetworkSummary
    {
        try await Task.detached { [manager] in
            try manager.createBridgeNetwork(name: name, interface: interface, bpfFallback: bpfFallback)
        }.value
    }

    public func createHostOnlyNetwork(_ name: String, subnet: String?) async throws -> NetworkSummary {
        try await Task.detached { [manager] in
            try manager.createHostOnlyNetwork(name: name, subnet: subnet)
        }.value
    }

    /// Interfaces physiques utilisables pour un pont (lecture seule ; adaptateurs USB repérés).
    public func bridgeInterfaces() async -> [BridgeInterface] {
        await Task.detached { [manager] in manager.listBridgeInterfaces() }.value
    }

    /// État de l'assistant réseau privilégié.
    public func netHelperStatus() async -> NetHelperStatus {
        await Task.detached { [manager] in manager.netHelperStatus() }.value
    }

    public func deleteNetwork(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.deleteNetwork(name: name) }.value
    }

    public func reserveAddress(network: String, mac: String, ip: String?) async throws {
        try await Task.detached { [manager] in
            try manager.reserveNetworkAddress(network: network, mac: mac, ip: ip)
        }.value
    }

    public func vmNics(_ name: String) async throws -> [VmNic] {
        try await Task.detached { [manager] in try manager.listVmNics(name: name) }.value
    }

    public func addNic(_ name: String, network: String) async throws -> VmNic {
        try await Task.detached { [manager] in try manager.addVmNic(name: name, network: network) }.value
    }

    public func removeNic(_ name: String, index: UInt32) async throws {
        try await Task.detached { [manager] in try manager.removeVmNic(name: name, index: index) }.value
    }

    public func setNicNetwork(_ name: String, index: UInt32, network: String) async throws {
        try await Task.detached { [manager] in
            try manager.setVmNicNetwork(name: name, index: index, network: network)
        }.value
    }

    // MARK: Réseau avancé (étape 15b)

    public func portForwards(network: String? = nil) async throws -> [PortForwardInfo] {
        try await Task.detached { [manager] in try manager.listPortForwards(network: network) }.value
    }

    public func addPortForward(
        network: String, proto: String, port: UInt16, target: String, targetPort: UInt16,
        exposeLan: Bool, confirmExpose: Bool
    ) async throws {
        try await Task.detached { [manager] in
            try manager.addPortForward(
                network: network, proto: proto, port: port, target: target, targetPort: targetPort,
                exposeLan: exposeLan, confirmExpose: confirmExpose)
        }.value
    }

    public func removePortForward(proto: String, port: UInt16) async throws {
        try await Task.detached { [manager] in try manager.removePortForward(proto: proto, port: port) }.value
    }

    public func nicFirewall(_ name: String, index: UInt32) async throws -> FirewallInfo {
        try await Task.detached { [manager] in try manager.nicFirewall(name: name, index: index) }.value
    }

    public func applyFirewallTemplate(_ name: String, index: UInt32, template: String) async throws -> FirewallInfo {
        try await Task.detached { [manager] in
            try manager.applyFirewallTemplate(name: name, index: index, template: template)
        }.value
    }

    public func addFirewallRule(
        _ name: String, index: UInt32, direction: String, action: String, proto: String, net: String?,
        ports: String?
    ) async throws -> FirewallInfo {
        try await Task.detached { [manager] in
            try manager.addFirewallRule(
                name: name, index: index, direction: direction, action: action, proto: proto, net: net,
                ports: ports, position: nil)
        }.value
    }

    public func removeFirewallRule(_ name: String, index: UInt32, rule: UInt32) async throws -> FirewallInfo {
        try await Task.detached { [manager] in
            try manager.removeFirewallRule(name: name, index: index, rule: rule)
        }.value
    }

    public func setNicLink(_ name: String, index: UInt32, up: Bool) async throws -> VmNic {
        try await Task.detached { [manager] in try manager.setNicLink(name: name, index: index, up: up) }.value
    }

    // MARK: Liens dégradés et sortie imposée (étape 15d)

    public func setNicShapingProfile(_ name: String, index: UInt32, profile: String) async throws -> ShapeInfo {
        try await Task.detached { [manager] in
            try manager.setNicShapingProfile(name: name, index: index, profile: profile)
        }.value
    }

    public func setNicShaping(
        _ name: String, index: UInt32, out: ShapeDirInfo, inn: ShapeDirInfo
    ) async throws -> ShapeInfo {
        try await Task.detached { [manager] in
            try manager.setNicShaping(name: name, index: index, out: out, inn: inn)
        }.value
    }

    public func networkInterfaces() async -> [NetInterface] {
        await Task.detached { [manager] in manager.listNetworkInterfaces() }.value
    }

    public func nicEgress(_ name: String, index: UInt32) async throws -> EgressInfo {
        try await Task.detached { [manager] in try manager.nicEgress(name: name, index: index) }.value
    }

    public func setNicEgress(
        _ name: String, index: UInt32, mode: String, host: String, port: UInt16, user: String?,
        password: String?, dns: String?
    ) async throws -> EgressInfo {
        try await Task.detached { [manager] in
            try manager.setNicEgress(
                name: name, index: index, mode: mode, host: host, port: port, user: user,
                password: password, dns: dns)
        }.value
    }

    // MARK: Tunnels (étape 15f)

    public func tunnelTools() async throws -> [TunnelTool] {
        try await Task.detached { [manager] in try manager.tunnelTools() }.value
    }

    /// Chemin de l'outil choisi par l'utilisateur (`nil` : détection automatique). Refusé si le fichier
    /// n'est pas un exécutable utilisable.
    public func setTunnelToolPath(_ tool: String, path: String?) async throws {
        try await Task.detached { [manager] in try manager.setTunnelToolPath(tool: tool, path: path) }.value
    }

    public func tunnels(vm: String?) async throws -> [TunnelItem] {
        try await Task.detached { [manager] in try manager.listTunnels(vm: vm) }.value
    }

    public func addTunnel(_ f: TunnelForm, vm: String) async throws -> TunnelItem {
        try await Task.detached { [manager] in
            try manager.addTunnel(
                vm: vm, kind: tunnelFormKindKey(kind: f.kind), port: UInt16(f.port.trimmingCharacters(in: .whitespaces)) ?? 0,
                nic: f.nic, hostname: f.kind == .cloudflareNamed ? f.hostname.trimmingCharacters(in: .whitespaces) : nil,
                token: f.kind == .cloudflareNamed ? f.token.trimmingCharacters(in: .whitespacesAndNewlines) : nil,
                mode: f.kind == .tailscaleServe ? tunnelFormModeKey(mode: f.mode) : nil,
                listenPort: UInt16(f.listenPort.trimmingCharacters(in: .whitespaces)),
                funnel: f.kind == .tailscaleServe && f.funnel, httpsBackend: f.httpsBackend,
                autostart: f.autostart, confirmPublic: f.confirmPublic)
        }.value
    }

    public func removeTunnel(_ id: String) async throws {
        try await Task.detached { [manager] in try manager.removeTunnel(id: id) }.value
    }

    public func startTunnel(_ id: String) async throws {
        try await Task.detached { [manager] in try manager.startTunnel(id: id) }.value
    }

    public func stopTunnel(_ id: String) async throws {
        try await Task.detached { [manager] in try manager.stopTunnel(id: id) }.value
    }

    public func setTunnelAutostart(_ id: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.setTunnelAutostart(id: id, autostart: on) }.value
    }

    public func tunnelLogs(_ id: String, lines: UInt32) async throws -> [String] {
        try await Task.detached { [manager] in try manager.tunnelLogs(id: id, lines: lines) }.value
    }

    public func nicStats(_ name: String) async throws -> [NicStats] {
        try await Task.detached { [manager] in try manager.nicStats(name: name) }.value
    }

    // MARK: Capture de trafic (étape 15c)

    /// `vm` vide : capture du réseau `network`. `nic` : carte à partir de 0 (nil : toutes).
    public func startCapture(
        vm: String, nic: UInt32?, network: String, filter: String, file: String?, snaplen: UInt32 = 0,
        bufferMb: UInt32 = 0
    ) async throws -> CaptureStatus {
        try await Task.detached { [manager] in
            try manager.startCapture(
                vm: vm, nic: nic, network: network, filter: filter, file: file, snaplen: snaplen, bufferMb: bufferMb)
        }.value
    }

    public func listCaptures() async throws -> [CaptureStatus] {
        try await Task.detached { [manager] in try manager.listCaptures() }.value
    }

    public func stopCapture(_ id: UInt32) async throws -> CaptureStatus {
        try await Task.detached { [manager] in try manager.stopCapture(id: id) }.value
    }

    public func removeCapture(_ id: UInt32) async throws {
        try await Task.detached { [manager] in try manager.removeCapture(id: id) }.value
    }

    public func readCapture(_ id: UInt32, after: UInt64, max: UInt32, filter: String) async throws -> CapturePageInfo {
        try await Task.detached { [manager] in
            try manager.readCapture(id: id, after: after, max: max, filter: filter)
        }.value
    }

    public func capturePacket(_ id: UInt32, seq: UInt64) async throws -> CaptureDetail {
        try await Task.detached { [manager] in try manager.capturePacket(id: id, seq: seq) }.value
    }

    public func followCapture(_ id: UInt32, seq: UInt64) async throws -> CaptureStreamInfo {
        try await Task.detached { [manager] in try manager.followCapture(id: id, seq: seq) }.value
    }

    @discardableResult
    public func exportCapture(_ id: UInt32, path: String, filter: String, overwrite: Bool) async throws -> UInt64 {
        try await Task.detached { [manager] in
            try manager.exportCapture(id: id, path: path, filter: filter, overwrite: overwrite)
        }.value
    }

    public func delete(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.deleteVm(name: name) }.value
    }

    // MARK: Instantanés et clones

    public func listSnapshots(_ name: String) async throws -> [SnapshotInfo] {
        try await Task.detached { [manager] in try manager.listSnapshots(name: name) }.value
    }

    /// Prend un instantané (à froid ou, VM en marche, avec la mémoire). Bloquant côté Rust.
    /// Lève `FvError.LiveSnapshotUnsupported` si le chaud est impossible.
    public func takeSnapshot(
        _ name: String, snapshotName: String, description: String, progress: @escaping ProgressHandler
    ) async throws -> SnapshotInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.takeSnapshot(
                name: name, snapshotName: snapshotName, description: description, listener: bridge)
        }.value
    }

    /// Disque seul, sans arrêter la VM (figée quelques secondes).
    public func takeSnapshotDiskOnly(
        _ name: String, snapshotName: String, description: String,
        progress: @escaping ProgressHandler
    ) async throws -> SnapshotInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.takeSnapshotDiskOnly(
                name: name, snapshotName: snapshotName, description: description, listener: bridge)
        }.value
    }

    /// Repli : arrêt propre de Windows, instantané à froid, redémarrage optionnel.
    public func takeSnapshotAfterShutdown(
        _ name: String, snapshotName: String, description: String, restart: Bool,
        progress: @escaping ProgressHandler
    ) async throws -> SnapshotInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.takeSnapshotAfterShutdown(
                name: name, snapshotName: snapshotName, description: description, restart: restart,
                listener: bridge)
        }.value
    }

    public func restoreSnapshot(
        _ name: String, snapshot: String, restoreConfig: Bool = false, resumeMemory: Bool = true,
        progress: @escaping ProgressHandler
    ) async throws -> RestoreResult {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.restoreSnapshot(
                name: name, snapshot: snapshot, restoreConfig: restoreConfig, resumeMemory: resumeMemory,
                listener: bridge)
        }.value
    }

    public func deleteSnapshot(_ name: String, snapshot: String) async throws {
        try await Task.detached { [manager] in try manager.deleteSnapshot(name: name, snapshot: snapshot) }
            .value
    }

    /// Clone une VM arrêtée (copie instantanée APFS).
    public func cloneVM(
        _ name: String, newName: String, settings: CloneSettings,
        progress: @escaping ProgressHandler
    ) async throws -> VmInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.cloneVm(
                name: name, newName: newName, settings: settings, listener: bridge)
        }.value
    }

    // MARK: Export et import

    public func exportVM(_ name: String, to path: String, progress: @escaping ProgressHandler) async throws {
        let bridge = ProgressBridge(progress)
        try await Task.detached { [manager] in
            try manager.exportVm(name: name, path: path, listener: bridge)
        }.value
    }

    /// Place que le disque de la VM occupe sur le Mac.
    public func diskUsage(_ name: String) async throws -> UInt64 {
        try await Task.detached { [manager] in try manager.diskUsage(name: name) }.value
    }

    public func inspectExport(_ path: String) async throws -> ExportSummary {
        try await Task.detached { [manager] in try manager.inspectExport(path: path) }.value
    }

    public func importVM(
        _ path: String, name: String, progress: @escaping ProgressHandler
    ) async throws -> VmInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.importVm(path: path, name: name, listener: bridge)
        }.value
    }

    // MARK: Catalogue d'images cloud (étape 16b)

    /// Le catalogue avec l'état du cache de chaque image.
    public func imageCatalog() async -> [CatalogImage] {
        await Task.detached { [manager] in manager.imageCatalog() }.value
    }

    /// Télécharge (ou reprend) l'image, vérifie sa somme ; lève `FvError.Cancelled` si `cancel`
    /// a été appelé (le fichier partiel est gardé pour une reprise). Renvoie le chemin du cache.
    public func fetchImage(
        _ id: String, cancel: CancelToken, progress: @escaping @Sendable (DownloadProgress) -> Void
    ) async throws -> String {
        let bridge = ImageBridge(progress)
        return try await Task.detached { [manager] in
            try manager.fetchImage(id: id, listener: bridge, cancel: cancel)
        }.value
    }

    /// Télécharge l'image disque d'une nouvelle version de l'app, vérifiée.
    public func fetchUpdate(
        _ release: NewRelease, cancel: CancelToken, progress: @escaping @Sendable (DownloadProgress) -> Void
    ) async throws -> URL {
        let bridge = ImageBridge(progress)
        let path = try await Task.detached { [manager] in
            try manager.fetchUpdate(release: release, listener: bridge, cancel: cancel)
        }.value
        var url = URL(fileURLWithPath: path)
        // Comme un téléchargement du navigateur : Gatekeeper contrôle l'app à sa première ouverture.
        var values = URLResourceValues()
        values.quarantineProperties = [
            kLSQuarantineTypeKey as String: kLSQuarantineTypeWebDownload as String,
            kLSQuarantineAgentNameKey as String: "Ferrovisor",
        ]
        try url.setResourceValues(values)
        return url
    }

    /// Retire l'image du cache ; renvoie les octets libérés.
    public func removeImage(_ id: String) async throws -> UInt64 {
        try await Task.detached { [manager] in try manager.removeImage(id: id) }.value
    }

    /// Ce que le moteur natif ne peut pas honorer pour cette demande sur ce Mac (vide : rien ne
    /// s'oppose). La création refuse de toute façon avec ces raisons.
    public func newVMBlockers(_ request: CreateVmRequest) -> [String] {
        manager.newVmBlockers(req: request)
    }

    public func doctor() async -> [ToolCheck] {
        await Task.detached { [manager] in manager.doctor() }.value
    }

    public func hostLimits() -> HostLimits { manager.hostLimits() }

    public func bundleURL(for name: String) -> URL {
        URL(fileURLWithPath: manager.vmsRootPath(), isDirectory: true)
            .appendingPathComponent("\(name).fvm", isDirectory: true)
    }
}

/// Rappel de progression : phase (français) et avancement de 0 à 1 (`nil` : indéterminé).
/// Appelé depuis un fil d'arrière-plan.
public typealias ProgressHandler = @Sendable (String, Double?) -> Void

/// Relaie les rappels UniFFI (fil d'arrière-plan) vers une fermeture.
private final class ProgressBridge: ProgressListener, @unchecked Sendable {
    let handler: ProgressHandler
    init(_ handler: @escaping ProgressHandler) { self.handler = handler }
    func onProgress(phase: String, fraction: Double?) { handler(phase, fraction) }
}

/// Relaie la progression d'un téléchargement (fil d'arrière-plan) vers une fermeture.
private final class ImageBridge: ImageListener, @unchecked Sendable {
    let handler: @Sendable (DownloadProgress) -> Void
    init(_ handler: @escaping @Sendable (DownloadProgress) -> Void) { self.handler = handler }
    func onImageProgress(
        phase: ImagePhase, doneBytes: UInt64, totalBytes: UInt64, bytesPerSecond: Double, source: String
    ) {
        handler(
            DownloadProgress(
                phase: phase, done: doneBytes, total: totalBytes, bytesPerSecond: bytesPerSecond,
                source: source))
    }
}

/// Message d'erreur lisible (en français) pour l'interface.
public func message(for error: Error) -> String {
    if let e = error as? FvError {
        switch e {
        case .InvalidConfig(let message), .Backend(let message), .Io(let message),
            .LiveSnapshotUnsupported(let message), .VmUnstable(let message), .Busy(let message),
            .MemoryNotRestorable(let message):
            return message
        case .NotFound(let name):
            return String(localized: "VM « \(name) » introuvable.")
        case .AlreadyExists(let name):
            return name.isEmpty ? String(localized: "Une VM de ce nom existe déjà.") : String(localized: "Une VM nommée « \(name) » existe déjà.")
        case .AlreadyRunning:
            return String(localized: "La VM est déjà en cours d'exécution.")
        case .NotRunning:
            return String(localized: "La VM n'est pas en cours d'exécution.")
        case .Cancelled:
            return String(localized: "Opération annulée.")
        }
    }
    return error.localizedDescription
}

/// Ce que cette installation sait faire.
public struct HostSupport: Equatable, Sendable {
    /// Serveur de dossiers partagés présent.
    public var sharing: Bool
    /// Pourquoi la 3D est indisponible (pile 3D absente), `nil` si possible.
    public var gpu3dUnavailable: String?
    /// 3D par défaut pour les nouvelles VM Windows.
    public var gpu3dDefault: Bool
    public var gpu3dLinuxUnavailable: String?

    public init(sharing: Bool = true, gpu3dUnavailable: String? = nil, gpu3dDefault: Bool = false, gpu3dLinuxUnavailable: String? = nil) {
        self.sharing = sharing
        self.gpu3dUnavailable = gpu3dUnavailable
        self.gpu3dDefault = gpu3dDefault
        self.gpu3dLinuxUnavailable = gpu3dLinuxUnavailable
    }
}
