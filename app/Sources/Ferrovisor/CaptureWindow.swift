import FerrovisorKit
import SwiftUI

/// Fenêtre « Capture » : barre de démarrage, liste des paquets en direct, détails et hexadécimal.
struct CaptureWindow: View {
    @Environment(AppModel.self) private var app
    @State private var model: CaptureModel?
    let target: CaptureWindowTarget

    var body: some View {
        Group {
            if let model {
                CaptureContent(model: model)
            } else {
                ProgressView()
            }
        }
        .frame(minWidth: 900, minHeight: 560)
        .navigationTitle(target.title)
        .task {
            if model == nil { model = CaptureModel(target: target, service: app.service) }
        }
        .onDisappear { model?.close() }
    }
}

private struct CaptureContent: View {
    @Bindable var model: CaptureModel
    @Environment(AppModel.self) private var app

    var body: some View {
        VStack(spacing: 0) {
            toolbar
            Divider()
            if model.hasCapture {
                VSplitView {
                    PacketList(model: model).frame(minHeight: 180)
                    DetailPane(model: model).frame(minHeight: 160)
                }
            } else {
                VStack(spacing: 8) {
                    Image(systemName: "waveform.path.ecg").font(.largeTitle).foregroundStyle(.secondary)
                    Text("Aucune capture en cours").font(.headline)
                    Text(
                        "Le démon réseau enregistre les trames des cartes dans un tampon borné ; rien n'est capturé (et rien ne coûte) tant que vous ne démarrez pas."
                    ).foregroundStyle(.secondary).multilineTextAlignment(.center).frame(maxWidth: 460)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            Divider()
            footer
        }
        .sheet(isPresented: $model.showStream) {
            if let s = model.stream { StreamSheet(model: model, info: s) }
        }
    }

    private var vmRunning: Bool {
        guard let vm = model.target.vm else { return true }
        return app.vms.first { $0.name == vm }?.state == .running
    }

    private var toolbar: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                if model.isRunning {
                    Button { Task { await model.stop() } } label: { Label("Arrêter", systemImage: "stop.fill") }
                } else {
                    Button { Task { await model.start() } } label: { Label("Démarrer", systemImage: "record.circle") }
                        .disabled(model.starting || model.captureFilterProblem != nil || CaptureLogic.startBlock(vmRunning: vmRunning, isNetworkScope: model.target.isNetwork) != nil)
                }
                if let vm = model.target.vm, !model.isRunning {
                    let nics = app.networkUI.nics[vm] ?? []
                    if nics.count > 1 {
                        Picker("", selection: $model.nic) {
                            Text("Toutes les cartes").tag(UInt32?.none)
                            ForEach(nics, id: \.index) { Text("Carte \(Int($0.index) + 1)").tag(UInt32?.some($0.index)) }
                        }
                        .labelsHidden().frame(width: 160)
                    }
                }
                TextField("Filtre de capture (ex. port 53, host 10.0.2.15)", text: $model.captureFilter)
                    .textFieldStyle(.roundedBorder)
                    .disabled(model.isRunning)
                    .onSubmit { if !model.isRunning { Task { await model.start() } } }
                if !model.isRunning { Toggle("Fichier…", isOn: $model.writeFile).help("Écrit aussi la capture en continu dans un fichier pcapng") }
            }
            if let p = model.captureFilterProblem { ProblemText(text: p) }
            if let b = CaptureLogic.startBlock(vmRunning: vmRunning, isNetworkScope: model.target.isNetwork), !model.isRunning, !model.hasCapture {
                Text(b).font(.callout).foregroundStyle(.secondary)
            }
            if model.hasCapture {
                HStack(spacing: 8) {
                    Image(systemName: "line.3.horizontal.decrease.circle").foregroundStyle(.secondary)
                    TextField("Filtre d'affichage (ex. dns, tcp and port 443, blocked)", text: $model.displayFilter)
                        .textFieldStyle(.roundedBorder)
                        .onSubmit { Task { await model.applyDisplayFilter() } }
                    Button("Appliquer") { Task { await model.applyDisplayFilter() } }
                        .disabled(model.displayFilterProblem != nil)
                    Button("Vider la vue") { model.clear() }
                    Toggle("Suivre", isOn: $model.followLive).help("Fait défiler la liste avec les nouveaux paquets")
                    Spacer()
                    Button { Task { await model.exportPcapng() } } label: { Label("Exporter en pcapng…", systemImage: "square.and.arrow.up") }
                    if CaptureLogic.wiresharkPath() != nil {
                        Button { Task { await model.openInWireshark() } } label: { Label("Ouvrir dans Wireshark", systemImage: "arrow.up.forward.app") }
                    }
                }
                if let p = model.displayFilterProblem { ProblemText(text: p) }
            }
        }
        .padding(10)
    }

    private var footer: some View {
        HStack {
            if let s = model.status {
                Text(CaptureLogic.statusText(s)).lineLimit(1).truncationMode(.middle)
            }
            if model.droppedFromView > 0 {
                Text("· \(model.droppedFromView) plus anciens sortis de la vue").foregroundStyle(.secondary)
            }
            Spacer()
            if let m = model.message { Text(m).foregroundStyle(.orange).lineLimit(1) }
        }
        .font(.caption)
        .padding(.horizontal, 10).padding(.vertical, 5)
    }
}

private struct ProblemText: View {
    let text: String
    var body: some View {
        Text(text).font(.system(.caption, design: .monospaced)).foregroundStyle(.red)
            .fixedSize(horizontal: false, vertical: true)
    }
}

private func toneColor(_ tone: CaptureLogic.Tone) -> Color {
    switch tone {
    case .plain: return .clear
    case .dns: return Color.blue.opacity(0.10)
    case .web: return Color.green.opacity(0.10)
    case .secure: return Color.purple.opacity(0.10)
    case .local: return Color.yellow.opacity(0.14)
    case .icmp: return Color.pink.opacity(0.10)
    case .windows: return Color.teal.opacity(0.10)
    case .blocked: return Color.red.opacity(0.20)
    case .cable: return Color.orange.opacity(0.22)
    case .lost: return Color.purple.opacity(0.22)
    }
}

/// Liste paresseuse : seules les lignes visibles sont construites (hauteur fixe).
private struct PacketList: View {
    @Bindable var model: CaptureModel

    var body: some View {
        VStack(spacing: 0) {
            header
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(model.rows, id: \.seq) { r in
                            PacketRowView(row: r, origin: model.timeOrigin, selected: model.selected == r.seq)
                                .id(r.seq)
                                .onTapGesture { Task { await model.select(r.seq) } }
                        }
                    }
                }
                .onChange(of: model.rows.last?.seq) { _, last in
                    if model.followLive, let last, model.selected == nil { proxy.scrollTo(last, anchor: .bottom) }
                }
            }
        }
    }

    private var header: some View {
        HStack(spacing: 0) {
            cell("N°", 64); cell("Temps", 88); cell("Source", 170); cell("Destination", 170)
            cell("Proto", 62); cell("Long.", 52); Text("Résumé").frame(maxWidth: .infinity, alignment: .leading)
        }
        .font(.caption.bold()).foregroundStyle(.secondary)
        .padding(.horizontal, 6).padding(.vertical, 3)
        .background(.bar)
    }

    private func cell(_ t: LocalizedStringKey, _ w: CGFloat) -> some View { Text(t).frame(width: w, alignment: .leading) }
}

private struct PacketRowView: View {
    let row: CaptureRow
    let origin: UInt64
    let selected: Bool

    var body: some View {
        HStack(spacing: 0) {
            Text(String(row.seq)).frame(width: 64, alignment: .leading)
            Text(CaptureLogic.relativeTime(row.tsNs, origin: origin)).frame(width: 88, alignment: .leading)
            Text(row.src).frame(width: 170, alignment: .leading).lineLimit(1)
            Text(row.dst).frame(width: 170, alignment: .leading).lineLimit(1)
            Text(row.proto).frame(width: 62, alignment: .leading)
            Text(String(row.len)).frame(width: 52, alignment: .leading)
            HStack(spacing: 4) {
                if let v = CaptureLogic.verdictText(row) {
                    Text(v.uppercased()).font(.system(size: 9, weight: .bold)).padding(.horizontal, 4)
                        .background(row.verdict == "firewall" ? Color.red : (row.verdict == "loss" ? Color.purple : Color.orange), in: Capsule())
                        .foregroundStyle(.white)
                }
                Text(row.info).lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .font(.system(size: 11, design: .monospaced))
        .padding(.horizontal, 6)
        .frame(height: 19)
        .background(selected ? Color.accentColor.opacity(0.35) : toneColor(CaptureLogic.tone(row)))
        .contentShape(Rectangle())
    }
}

private struct DetailPane: View {
    @Bindable var model: CaptureModel

    var body: some View {
        if let d = model.detail {
            HSplitView {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        if let why = CaptureLogic.verdictExplanation(d.row) {
                            Label(why, systemImage: "exclamationmark.triangle").font(.callout).foregroundStyle(.orange)
                        }
                        Text("\(CaptureLogic.directionText(d.row)) · \(d.row.iface) · \(Int(d.row.len)) octets (conservés : \(Int(d.row.caplen)))")
                            .font(.caption).foregroundStyle(.secondary)
                        OutlineGroup(CaptureLogic.tree(d.tree), children: \.children) { item in
                            Text(item.label).font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
                        }
                        if CaptureLogic.isTcpFlow(d.row) {
                            Button { Task { await model.followStream() } } label: {
                                Label("Suivre le flux TCP", systemImage: "arrow.left.arrow.right")
                            }
                        }
                    }
                    .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(minWidth: 320)
                ScrollView([.vertical, .horizontal]) {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(CaptureLogic.hexLines([UInt8](d.bytes))) { l in
                            Text("\(l.offset)  \(l.hex)  \(l.ascii)").font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
                        }
                    }
                    .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(minWidth: 420)
            }
        } else {
            Text("Sélectionnez un paquet pour voir ses détails.").foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

private struct StreamSheet: View {
    @Bindable var model: CaptureModel
    let info: CaptureStreamInfo

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Flux TCP").font(.title3).bold()
            Text(CaptureLogic.streamTitle(info)).font(.callout).foregroundStyle(.secondary)
            ScrollView {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(CaptureLogic.streamBlocks(info, hex: model.streamHex)) { b in
                        if b.gapBefore > 0 {
                            Text("… \(b.gapBefore) octet(s) manquant(s) …").font(.caption).foregroundStyle(.orange)
                        }
                        Text(b.text)
                            .font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
                            .padding(6).frame(maxWidth: .infinity, alignment: .leading)
                            .background(b.dir == 0 ? Color.red.opacity(0.10) : Color.blue.opacity(0.10), in: RoundedRectangle(cornerRadius: 4))
                    }
                }
            }
            .frame(minHeight: 280)
            HStack {
                Text("Rouge : client vers serveur · bleu : serveur vers client").font(.caption).foregroundStyle(.secondary)
                Spacer()
                Toggle("Hexadécimal", isOn: $model.streamHex)
                Button("Copier") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(CaptureLogic.streamPlainText(info), forType: .string)
                }
                Button("Fermer") { model.showStream = false }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 720, height: 460)
    }
}
