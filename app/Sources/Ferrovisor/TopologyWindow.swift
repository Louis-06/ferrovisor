import FerrovisorKit
import SwiftUI

extension TopoTone {
    var color: Color {
        switch self {
        case .neutral: return .primary
        case .blue: return .blue
        case .teal: return .teal
        case .orange: return .orange
        case .indigo: return .indigo
        case .brown: return .brown
        case .green: return .green
        case .red: return .red
        case .purple: return .purple
        case .gray: return .gray
        }
    }
}

private extension TopoPoint {
    func scaled(_ z: Double) -> CGPoint { CGPoint(x: x * z, y: y * z) }
}

/// Fenêtre « Topologie du réseau » : Internet et le Mac, les réseaux, les VM et les tunnels, reliés
/// par leurs cartes. Toute la logique (graphe, disposition, règles) est dans FerrovisorKit.
struct TopologyWindow: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    @Environment(\.scenePhase) private var phase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        @Bindable var ui = model.topology
        return HSplitView {
            canvas.frame(minWidth: 560)
            TopologyInspector().frame(minWidth: 280, idealWidth: 320, maxWidth: 380)
        }
        .frame(minWidth: 900, minHeight: 520)
        .toolbar { toolbar }
        .overlay(alignment: .top) { noticeBanner }
        .task(id: phase == .active) {
            guard phase == .active else { return }
            var tick = 0
            while !Task.isCancelled {
                await model.refreshTopology(full: tick % 5 == 0)
                tick += 1
                try? await Task.sleep(for: .seconds(1))
            }
        }
        .onAppear { model.rebuildTopology() }
        .sheet(item: sheetBinding(\.firewallTarget)) { _ in FirewallSheet().environment(model) }
        .sheet(item: sheetBinding(\.shapeTarget)) { _ in ShapeSheet().environment(model) }
        .sheet(item: sheetBinding(\.egressTarget)) { _ in ProxySheet().environment(model) }
        .sheet(
            isPresented: Binding(
                get: { model.networkUI.showCreate && model.networkUI.sheetOrigin == .topology },
                set: { model.networkUI.showCreate = $0 })
        ) { CreateNetworkSheet().environment(model) }
        .onChange(of: model.networkUI.firewallTarget) { _, _ in model.topologySheetsClosedIfNeeded() }
        .onChange(of: model.networkUI.shapeTarget) { _, _ in model.topologySheetsClosedIfNeeded() }
        .onChange(of: model.networkUI.egressTarget) { _, _ in model.topologySheetsClosedIfNeeded() }
        .onChange(of: model.networkUI.showCreate) { _, _ in
            model.topologySheetsClosedIfNeeded()
            if !model.networkUI.showCreate { Task { await model.refreshTopology(full: true) } }
        }
        .confirmationDialog(
            confirmTitle, isPresented: Binding(get: { ui.confirm != nil }, set: { if !$0 { ui.confirm = nil } }),
            titleVisibility: .visible
        ) {
            if let c = ui.confirm {
                Button(confirmButton, role: .destructive) { Task { await model.topologyConfirm(c) } }
            }
        } message: {
            Text(confirmMessage)
        }
    }

    private func sheetBinding(_ key: ReferenceWritableKeyPath<NetworkUI, NetworkUI.FirewallTarget?>) -> Binding<NetworkUI.FirewallTarget?> {
        Binding(
            get: { model.networkUI.sheetOrigin == .topology ? model.networkUI[keyPath: key] : nil },
            set: { model.networkUI[keyPath: key] = $0 })
    }

    // MARK: Confirmations

    private var confirmTitle: String {
        switch model.topology.confirm {
        case .removeNic(let vm, let i):
            let nic = model.networkUI.nics[vm]?.first { $0.index == i }
            return nic.map { TopologyActions.removeConfirmTitle(vm: vm, nic: $0) } ?? "Retirer cette carte ?"
        case .deleteNetwork(let n): return TopologyActions.deleteNetworkConfirmTitle(n)
        case nil: return ""
        }
    }

    private var confirmButton: String {
        if case .deleteNetwork = model.topology.confirm { return "Supprimer le réseau" }
        return "Retirer la carte"
    }

    private var confirmMessage: String {
        switch model.topology.confirm {
        case .removeNic(let vm, let i):
            guard let nic = model.networkUI.nics[vm]?.first(where: { $0.index == i }) else { return "" }
            return "La carte \(i + 1) et son adresse sur « \(nic.network) » sont retirées de la VM. Les VM en marche ne sont jamais modifiées."
        case .deleteNetwork(let n):
            return "Le réseau « \(n) » et ses réservations d'adresses sont supprimés. Aucune VM n'y est branchée. Cette action est définitive."
        case nil: return ""
        }
    }

    // MARK: Barre d'outils

    @ToolbarContentBuilder private var toolbar: some ToolbarContent {
        ToolbarItemGroup {
            Button {
                model.topologyStartCreate()
            } label: {
                Label("Nouveau réseau…", systemImage: "plus")
            }
            .help("Crée un réseau virtuel (Partagé, Interne, Isolé, Pont, Hôte seul)")
            Button {
                openWindow(id: "networks")
            } label: {
                Label("Réseaux…", systemImage: "list.bullet")
            }
            .help("Ouvre la liste détaillée des réseaux (baux, redirections, assistant réseau)")
            Divider()
            Button {
                model.setTopologyZoom(model.topology.zoom - 0.1)
            } label: {
                Label("Réduire", systemImage: "minus.magnifyingglass")
            }
            .keyboardShortcut("-", modifiers: .command)
            Text("\(Int((model.topology.zoom * 100).rounded())) %").monospacedDigit().frame(width: 48)
                .accessibilityLabel("Zoom \(Int((model.topology.zoom * 100).rounded())) pour cent")
            Button {
                model.setTopologyZoom(model.topology.zoom + 0.1)
            } label: {
                Label("Agrandir", systemImage: "plus.magnifyingglass")
            }
            .keyboardShortcut("+", modifiers: .command)
            Button {
                model.setTopologyZoom(1)
            } label: {
                Label("100 %", systemImage: "1.magnifyingglass")
            }
            .keyboardShortcut("0", modifiers: .command)
            Button {
                model.fitTopology()
            } label: {
                Label("Ajuster", systemImage: "arrow.up.left.and.down.right.magnifyingglass")
            }
            .keyboardShortcut("9", modifiers: .command)
            .help("Ajuste le zoom pour voir tout le réseau")
            Divider()
            Button {
                model.resetTopologyLayout()
            } label: {
                Label("Réorganiser", systemImage: "rectangle.3.group")
            }
            .help("Oublie les positions déplacées : disposition automatique en colonnes")
        }
    }

    @ViewBuilder private var noticeBanner: some View {
        if let n = model.topology.notice {
            HStack(spacing: 8) {
                Image(systemName: n.isError ? "exclamationmark.octagon.fill" : "checkmark.circle.fill")
                    .foregroundStyle(n.isError ? .red : .green)
                Text(n.text).font(.callout).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 8)
                Button {
                    model.topology.notice = nil
                } label: {
                    Image(systemName: "xmark.circle.fill")
                }
                .buttonStyle(.borderless).accessibilityLabel("Fermer le message")
            }
            .padding(10)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).stroke(n.isError ? Color.red.opacity(0.6) : Color.green.opacity(0.5)))
            .padding(10)
            .frame(maxWidth: 720)
            .id(n.id)
            .task(id: n.id) {
                try? await Task.sleep(for: .seconds(n.isError ? 12 : 7))
                if model.topology.notice?.id == n.id { model.topology.notice = nil }
            }
            .accessibilityAddTraits(.updatesFrequently)
        }
    }

    // MARK: Canevas

    private var canvas: some View {
        let ui = model.topology
        let z = ui.zoom
        let size = TopologyLayout.canvasSize(ui.positions)
        let slots = TopologyLayout.slots(ui.graph, positions: ui.positions)
        let animating = ui.graph.needsAnimation && !reduceMotion && phase == .active
        return ScrollView([.horizontal, .vertical]) {
            ZStack(alignment: .topLeading) {
                TimelineView(.animation(minimumInterval: 1.0 / 15.0, paused: !animating)) { tl in
                    Canvas { ctx, _ in
                        drawEdges(ctx, t: tl.date.timeIntervalSinceReferenceDate, slots: slots, animate: animating)
                    }
                }
                .frame(width: size.width * z, height: size.height * z)
                .allowsHitTesting(false)
                .accessibilityHidden(true)

                // Pastilles des liens (câble, pare-feu, qualité, débit) : cliquables, menu contextuel.
                ForEach(ui.graph.edges.filter { !$0.chips.isEmpty || !$0.label.isEmpty }) { e in
                    if let mid = midpoint(e, slots: slots) {
                        EdgeChipView(edge: e).position(mid.scaled(z))
                    }
                }
                ForEach(ui.graph.nodes) { n in
                    if let c = ui.positions[n.id] {
                        TopologyNodeView(node: n, zoom: z, highlight: highlight(for: n.id))
                            .position(c.scaled(z))
                            .gesture(moveGesture(n.id, z: z))
                    }
                }
                handles(slots: slots, zoom: z)
            }
            .frame(width: size.width * z, height: size.height * z, alignment: .topLeading)
            .coordinateSpace(name: "topo")
        }
        .background(Color(nsColor: .underPageBackgroundColor))
        .onGeometryChange(for: CGSize.self, of: { $0.size }) { model.topologyViewportChanged($0) }
        .onTapGesture { ui.selection = nil }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Schéma du réseau")
    }

    private func highlight(for id: String) -> Color? {
        guard let d = model.topology.drag, d.targetID == id, let v = d.verdict else { return nil }
        return v.isAllowed ? .green : .red
    }

    // MARK: Gestes

    private func moveGesture(_ id: String, z: Double) -> some Gesture {
        DragGesture(minimumDistance: 4, coordinateSpace: .named("topo"))
            .onChanged { v in
                model.topologyMoveNode(id, to: TopoPoint(x: v.location.x / z, y: v.location.y / z))
            }
            .onEnded { _ in model.topologyEndMoveNode(id) }
    }

    /// Poignées : une au bout VM de chaque lien de carte (déplacer la carte), un « + » sous chaque VM
    /// (ajouter une carte). On les tire jusqu'à un réseau.
    @ViewBuilder private func handles(slots: [String: (from: (Int, Int), to: (Int, Int))], zoom z: Double) -> some View {
        let ui = model.topology
        ForEach(ui.graph.edges.filter(\.isNic)) { e in
            if let ref = e.nicRef, let a = endpoints(e, slots: slots)?.0 {
                HandleView(system: "circle.fill", help: "Tirez jusqu'à un autre réseau pour déplacer cette carte", tone: e.tone.color)
                    .position(a.scaled(z))
                    .gesture(linkGesture(vm: ref.vm, existing: ref.index, from: a, z: z))
                    // Pour VoiceOver : le menu « Déplacer la carte vers » fait la même chose.
                    .accessibilityHidden(true)
            }
        }
        ForEach(ui.graph.nodes.filter { $0.kind == .vm }) { n in
            if let c = ui.positions[n.id] {
                let p = TopoPoint(x: c.x - TopologyLayout.nodeWidth / 2 + 14, y: c.y + TopologyLayout.nodeHeight / 2 + 2)
                HandleView(system: "plus.circle.fill", help: "Tirez jusqu'à un réseau pour ajouter une carte", tone: .accentColor)
                    .position(p.scaled(z))
                    .gesture(linkGesture(vm: n.title, existing: nil, from: p, z: z))
                    .accessibilityHidden(true)
            }
        }
        if let d = ui.drag {
            Path { path in
                path.move(to: d.from.scaled(z))
                path.addLine(to: d.to.scaled(z))
            }
            .stroke(
                (d.verdict.map { $0.isAllowed ? Color.green : Color.red } ?? Color.accentColor),
                style: StrokeStyle(lineWidth: 3, lineCap: .round, dash: [6, 5])
            )
            .allowsHitTesting(false)
        }
    }

    private func linkGesture(vm: String, existing: UInt32?, from: TopoPoint, z: Double) -> some Gesture {
        DragGesture(minimumDistance: 3, coordinateSpace: .named("topo"))
            .onChanged { v in
                model.topologyDragChanged(
                    vm: vm, existing: existing, from: from, to: TopoPoint(x: v.location.x / z, y: v.location.y / z))
            }
            .onEnded { v in
                let p = TopoPoint(x: v.location.x / z, y: v.location.y / z)
                Task { await model.topologyDragEnded(vm: vm, existing: existing, at: p) }
            }
    }

    // MARK: Géométrie des liens

    private func endpoints(_ e: TopoEdge, slots: [String: (from: (Int, Int), to: (Int, Int))]) -> (TopoPoint, TopoPoint)? {
        let pos = model.topology.positions
        guard let pa = pos[e.from], let pb = pos[e.to], let s = slots[e.id],
            let a = TopologyLayout.anchor(of: e.from, toward: pb, positions: pos, slot: s.from.0, count: s.from.1),
            let b = TopologyLayout.anchor(of: e.to, toward: pa, positions: pos, slot: s.to.0, count: s.to.1)
        else { return nil }
        return (a, b)
    }

    private func midpoint(_ e: TopoEdge, slots: [String: (from: (Int, Int), to: (Int, Int))]) -> TopoPoint? {
        guard let (a, b) = endpoints(e, slots: slots) else { return nil }
        return TopoPoint(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2)
    }

    private func drawEdges(
        _ ctx: GraphicsContext, t: Double, slots: [String: (from: (Int, Int), to: (Int, Int))], animate: Bool
    ) {
        let z = model.topology.zoom
        let selected = model.topology.selection
        for e in model.topology.graph.edges {
            guard let (a, b) = endpoints(e, slots: slots) else { continue }
            let p1 = a.scaled(z), p2 = b.scaled(z)
            let dx = max(abs(p2.x - p1.x) * 0.5, 40 * z)
            var path = Path()
            path.move(to: p1)
            path.addCurve(
                to: p2, control1: CGPoint(x: p1.x + (p2.x >= p1.x ? dx : -dx), y: p1.y),
                control2: CGPoint(x: p2.x + (p2.x >= p1.x ? -dx : dx), y: p2.y))
            let flowing = e.cableUp && e.rateLevel > 0 && animate
            let width = (e.isNic ? TopologyLogic.lineWidth(level: e.rateLevel) : (e.dashed ? 1.5 : 2)) * max(z, 0.7)
            var color = e.cableUp ? e.tone.color : Color.orange
            if !e.cableUp { color = .orange }
            var style = StrokeStyle(lineWidth: width, lineCap: .round)
            if flowing {
                let period = TopologyLogic.flowPeriod(level: e.rateLevel)
                style.dash = [10 * z, 8 * z]
                style.dashPhase = CGFloat(-(t.truncatingRemainder(dividingBy: period) / period) * 18 * z)
            } else if e.dashed {
                style.dash = [6 * z, 6 * z]
            }
            let isSel = selected == e.id
            if isSel {
                ctx.stroke(path, with: .color(Color.accentColor.opacity(0.35)), style: StrokeStyle(lineWidth: width + 7, lineCap: .round))
            }
            ctx.stroke(path, with: .color(color.opacity(e.cableUp ? 0.85 : 0.7)), style: style)
        }
    }
}

/// Poignée ronde au bout d'un lien (tirer pour déplacer ou ajouter une carte).
struct HandleView: View {
    let system: String
    let help: String
    let tone: Color

    var body: some View {
        Image(systemName: system)
            .font(.system(size: 14))
            .foregroundStyle(tone)
            .background(Circle().fill(Color(nsColor: .textBackgroundColor)).frame(width: 12, height: 12))
            .frame(width: 22, height: 22)
            .contentShape(Circle())
            .help(help)
    }
}

/// Un nœud : icône, titre, état, pastilles. Menu contextuel selon le genre.
struct TopologyNodeView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let node: TopoNode
    let zoom: Double
    let highlight: Color?

    var body: some View {
        let selected = model.topology.selection == node.id
        HStack(spacing: 8) {
            Image(systemName: node.icon)
                .font(.system(size: 20))
                .foregroundStyle(node.tone == .neutral ? Color.secondary : node.tone.color)
                .frame(width: 28)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    Text(node.title).font(.callout.weight(.semibold)).lineLimit(1)
                    stateDot
                }
                if !node.subtitle.isEmpty {
                    Text(node.subtitle).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                }
                if !node.badges.isEmpty {
                    Text(node.badges.joined(separator: " · ")).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 10)
        .frame(width: TopologyLayout.nodeWidth, height: TopologyLayout.nodeHeight)
        .background(
            RoundedRectangle(cornerRadius: 12)
                .fill(Color(nsColor: .controlBackgroundColor))
                .overlay(RoundedRectangle(cornerRadius: 12).fill(node.tone == .neutral ? Color.clear : node.tone.color.opacity(0.10)))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(
                    highlight ?? (selected ? Color.accentColor : (node.tone == .neutral ? Color.secondary.opacity(0.4) : node.tone.color.opacity(0.55))),
                    lineWidth: highlight != nil || selected ? 3 : 1.2)
        )
        .opacity(node.state == .off ? 0.65 : 1)
        .scaleEffect(zoom)
        .contentShape(Rectangle())
        .onTapGesture { model.topology.selection = node.id }
        .contextMenu { NodeMenu(node: node) }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(node.accessibility)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .accessibilityAction(named: "Sélectionner") { model.topology.selection = node.id }
    }

    @ViewBuilder private var stateDot: some View {
        switch node.state {
        case .on: Circle().fill(Color.green).frame(width: 7, height: 7)
        case .off: Circle().stroke(Color.secondary, lineWidth: 1).frame(width: 7, height: 7)
        case .starting: Image(systemName: "hourglass").font(.caption2).foregroundStyle(.orange)
        case .warning: Image(systemName: "exclamationmark.triangle.fill").font(.caption2).foregroundStyle(.orange)
        case .error: Image(systemName: "xmark.octagon.fill").font(.caption2).foregroundStyle(.red)
        }
    }
}

/// Pastille au milieu d'un lien : débit ou adresse, puis icônes de câble, pare-feu, qualité, sortie.
struct EdgeChipView: View {
    @Environment(AppModel.self) private var model
    let edge: TopoEdge

    var body: some View {
        let selected = model.topology.selection == edge.id
        HStack(spacing: 5) {
            ForEach(Array(edge.chips.enumerated()), id: \.offset) { _, c in
                Image(systemName: c.icon).font(.system(size: 10)).foregroundStyle(c.tone.color).help(c.text)
            }
            if !edge.label.isEmpty {
                Text(edge.label).font(.caption2.monospacedDigit()).lineLimit(1)
            }
        }
        .padding(.horizontal, 7).padding(.vertical, 3)
        .background(.regularMaterial, in: Capsule())
        .overlay(Capsule().stroke(selected ? Color.accentColor : Color.secondary.opacity(0.35), lineWidth: selected ? 2 : 0.8))
        .contentShape(Capsule())
        .onTapGesture { model.topology.selection = edge.id }
        .contextMenu {
            if let ref = edge.nicRef { NicMenu(vm: ref.vm, index: ref.index) }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(edge.accessibility)
        .accessibilityAddTraits(.isButton)
        .accessibilityAction(named: "Sélectionner") { model.topology.selection = edge.id }
    }
}

/// Menu d'actions d'une carte (clic droit sur la pastille ou dans l'inspecteur).
struct NicMenu: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let vm: String
    let index: UInt32

    var body: some View {
        let nic = model.networkUI.nics[vm]?.first { $0.index == index }
        let others = model.networkUI.networks.map(\.name).filter { $0 != nic?.network }
        if let nic {
            Button(NetworkLogic.cutButtonTitle(down: nic.linkDown)) {
                Task { await model.topologyToggleCable(vm: vm, index: index) }
            }
            Divider()
            Button("Pare-feu…") { Task { await model.topologyOpenFirewall(vm: vm, index: index) } }
            Menu("Qualité du lien") {
                ForEach(NetworkLogic.shapeProfileOrder, id: \.self) { id in
                    Button(NetworkLogic.shapeProfileTitle(id)) {
                        Task { await model.setShapeProfile(vm, index: index, profile: id) }
                    }
                }
                Divider()
                Button("Personnalisé…") { model.topologyOpenShape(vm: vm, index: index) }
            }
            Divider()
            Button("Capturer cette VM…") { openWindow(id: "capture", value: CaptureWindowTarget(vm: vm)) }
            Button("Statistiques de la carte") { model.topology.selection = TopologyLogic.nicEdgeID(vm, index) }
            Divider()
            Menu("Déplacer la carte vers") {
                ForEach(others, id: \.self) { n in
                    Button(n) { Task { await model.topologyMove(vm: vm, index: index, to: n) } }
                }
            }
            Button("Retirer cette carte…", role: .destructive) { model.topologyAskRemoveNic(vm: vm, index: index) }
        }
    }
}

/// Menu contextuel d'un nœud.
struct NodeMenu: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let node: TopoNode

    var body: some View {
        switch node.kind {
        case .vm:
            let nics = model.networkUI.nics[node.title] ?? []
            ForEach(nics, id: \.index) { nic in
                Menu("Carte \(nic.index + 1) · \(nic.network)") { NicMenu(vm: node.title, index: nic.index) }
            }
            Menu("Ajouter une carte sur") {
                ForEach(model.networkUI.networks.map(\.name), id: \.self) { n in
                    Button(n) { Task { await model.topologyAdd(vm: node.title, to: n) } }
                }
            }
            Divider()
            Button("Capturer cette VM…") { openWindow(id: "capture", value: CaptureWindowTarget(vm: node.title)) }
                .disabled(nics.isEmpty)
            Button("Ouvrir l'écran") { openWindow(id: "display", value: node.title) }
                .disabled(model.vms.first { $0.name == node.title }?.state != .running)
        case .network:
            Button("Capturer ce réseau…") { openWindow(id: "capture", value: CaptureWindowTarget(network: node.title)) }
            Button("Détails dans « Réseaux »…") {
                model.networkUI.selected = node.title
                openWindow(id: "networks")
            }
            Divider()
            Button("Supprimer le réseau…", role: .destructive) { model.topologyAskDeleteNetwork(node.title) }
        default:
            Button("Sélectionner") { model.topology.selection = node.id }
        }
    }
}
