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

    /// Partage un dossier du Mac avec l'invité (persisté).
    public func setShare(_ name: String, path: String, readOnly: Bool) async throws -> ShareChange {
        try await Task.detached { [manager] in
            try manager.setShare(name: name, path: path, readOnly: readOnly)
        }.value
    }

    /// Retire le dossier partagé (persisté).
    public func clearShare(_ name: String) async throws -> ShareChange {
        try await Task.detached { [manager] in try manager.clearShare(name: name) }.value
    }

    /// Samba (Homebrew) est-il installé ?
    public func sambaInstalled() -> Bool { manager.sambaInstalled() }

    /// Règle le suivi de la taille de la fenêtre Écran (persisté).
    public func setDisplayResize(_ name: String, _ mode: DisplayResize) async throws {
        try await Task.detached { [manager] in
            try manager.setDisplayResize(name: name, mode: mode)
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

    /// Pourquoi la 3D est indisponible sur ce Mac (`nil` : QEMU 3D présent).
    public func gpu3dUnavailableReason() -> String? { manager.gpu3dUnavailableReason() }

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

    public func shapeProfiles() async -> [ShapeProfileInfo] {
        await Task.detached { [manager] in manager.listShapeProfiles() }.value
    }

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
                vm: vm, kind: f.kind.rawValue, port: UInt16(f.port.trimmingCharacters(in: .whitespaces)) ?? 0,
                nic: f.nic, hostname: f.kind == .cloudflareNamed ? f.hostname.trimmingCharacters(in: .whitespaces) : nil,
                token: f.kind == .cloudflareNamed ? f.token.trimmingCharacters(in: .whitespacesAndNewlines) : nil,
                mode: f.kind == .tailscaleServe ? f.mode.rawValue : nil,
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

    // MARK: USB (phase 9)

    /// Appareils USB du Mac avec leur verdict ; `vm` annote ceux connectés à cette VM.
    public func usbDevices(vm: String?, allowApple: Bool = false) async throws -> [UsbDeviceInfo] {
        try await Task.detached { [manager] in
            try manager.usbHostDevices(vm: vm, allowApple: allowApple)
        }.value
    }

    /// Connecte l'appareil (`bus-ports` ou `vvvv:pppp`) à la VM en marche (branchement à chaud).
    @discardableResult
    public func usbAttach(_ name: String, selector: String, unmount: Bool = false) async throws -> String {
        try await Task.detached { [manager] in
            try manager.usbAttach(
                name: name, selector: selector, unmount: unmount, allowApple: false, force: false)
        }.value
    }

    public func usbDetach(_ name: String, target: String) async throws {
        try await Task.detached { [manager] in try manager.usbDetach(name: name, target: target) }.value
    }

    public func usbStatus(_ name: String) async throws -> UsbStatusInfo {
        try await Task.detached { [manager] in try manager.usbStatus(name: name) }.value
    }

    /// État de l'assistant USB privilégié (phase 9b).
    public func usbHelperInfo() async -> UsbHelperInfo {
        await Task.detached { FerrovisorKit.usbHelperInfo() }.value
    }

    /// Active ou coupe l'USB capturé (VM arrêtée).
    public func usbSetRedir(_ name: String, _ on: Bool) async throws {
        try await Task.detached { [manager] in try manager.usbSetRedir(name: name, on: on) }.value
    }

    /// Capture les appareils de règle qui ont un pilote macOS (assistant privilégié).
    public func usbApplyRules(_ name: String) async throws {
        _ = try await Task.detached { [manager] in try manager.usbApplyRules(name: name) }.value
    }

    public func usbRuleAdd(_ name: String, selector: String) async throws {
        try await Task.detached { [manager] in
            try manager.usbRuleAdd(name: name, selector: selector, allowApple: false)
        }.value
    }

    public func usbRuleRemove(_ name: String, selector: String) async throws {
        try await Task.detached { [manager] in try manager.usbRuleRemove(name: name, selector: selector) }
            .value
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
        _ name: String, newName: String, keepSnapshots: Bool, freshTpm: Bool,
        progress: @escaping ProgressHandler
    ) async throws -> VmInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.cloneVm(
                name: name, newName: newName, keepSnapshots: keepSnapshots, freshTpm: freshTpm,
                listener: bridge)
        }.value
    }

    // MARK: Moteur (phase 11)

    /// Moteur qui serait retenu pour cette demande de création (calcul pur, instantané).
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

    /// Retire l'image du cache ; renvoie les octets libérés.
    public func removeImage(_ id: String) async throws -> UInt64 {
        try await Task.detached { [manager] in try manager.removeImage(id: id) }.value
    }

    public func planNewVMEngine(_ request: CreateVmRequest) -> EnginePlan {
        manager.planNewVmEngine(req: request)
    }

    /// Ce que ferait la conversion de la VM vers l'autre moteur (rien n'est modifié).
    public func planConvert(_ name: String, toNative: Bool) async throws -> ConvertPlanInfo {
        try await Task.detached { [manager] in
            try manager.planConvertEngine(name: name, toNative: toNative)
        }.value
    }

    /// Convertit la VM arrêtée (relit et réécrit le disque : plusieurs minutes).
    public func convertEngine(
        _ name: String, toNative: Bool, progress: @escaping ProgressHandler
    ) async throws -> ConversionInfo {
        let bridge = ProgressBridge(progress)
        return try await Task.detached { [manager] in
            try manager.convertEngine(name: name, toNative: toNative, verify: false, listener: bridge)
        }.value
    }

    public func conversionBackup(_ name: String) async throws -> ConversionBackupInfo? {
        try await Task.detached { [manager] in try manager.conversionBackup(name: name) }.value
    }

    public func revertEngineConversion(_ name: String, progress: @escaping ProgressHandler) async throws {
        let bridge = ProgressBridge(progress)
        try await Task.detached { [manager] in
            try manager.revertEngineConversion(name: name, listener: bridge)
        }.value
    }

    @discardableResult
    public func discardConversionBackup(_ name: String) async throws -> UInt64 {
        try await Task.detached { [manager] in try manager.discardConversionBackup(name: name) }.value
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
            return "VM « \(name) » introuvable."
        case .AlreadyExists(let name):
            return name.isEmpty ? "Une VM de ce nom existe déjà." : "Une VM nommée « \(name) » existe déjà."
        case .AlreadyRunning:
            return "La VM est déjà en cours d'exécution."
        case .NotRunning:
            return "La VM n'est pas en cours d'exécution."
        case .Cancelled:
            return "Opération annulée."
        }
    }
    return error.localizedDescription
}
