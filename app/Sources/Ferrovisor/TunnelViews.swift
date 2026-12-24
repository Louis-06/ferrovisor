import FerrovisorKit
import SwiftUI

/// Section « Tunnels » de la fiche d'une VM : Cloudflare (rapide, nommé) et Tailscale.
struct TunnelsSection: View {
    @Environment(AppModel.self) private var model
    @State private var visibility = VisibilityGate()
    let vm: String
    let running: Bool
    let hasNics: Bool

    var body: some View {
        let ui = model.tunnelUI
        let list = ui.tunnels[vm] ?? []
        Section("Tunnels") {
            Text(
                "Rend un service de la VM joignable de l'extérieur, avec des outils que vous installez vous-même (Ferrovisor ne télécharge ni n'installe rien)."
            )
            .font(.callout).foregroundStyle(.secondary).fullText()
            .windowVisibility(visibility)
            .task(id: "\(vm)-\(running)") {
                await model.loadTunnelTools()
                await model.loadTunnels(vm)
            }
            .task(id: "poll-\(vm)-\(running)") {
                var tick = 0
                while !Task.isCancelled {
                    await visibility.waitUntilVisible()
                    if Task.isCancelled { return }
                    if tunnelShouldReload(tick: Int64(tick), tunnels: model.tunnelUI.tunnels[vm] ?? []) {
                        await model.loadTunnels(vm)
                    }
                    tick += 1
                    try? await Task.sleep(for: .seconds(1))
                }
            }
            .sheet(
                isPresented: Binding(
                    get: { model.tunnelUI.addTarget == vm },
                    set: { if !$0 { model.tunnelUI.addTarget = nil } })
            ) {
                TunnelAddSheet(vm: vm).environment(model)
            }
            .sheet(
                item: Binding(
                    get: { model.tunnelUI.logTarget?.vm == vm ? model.tunnelUI.logTarget : nil },
                    set: { model.tunnelUI.logTarget = $0 })
            ) { _ in
                TunnelLogSheet().environment(model)
            }
            if !hasNics {
                Text("Les tunnels exigent le réseau de Ferrovisor : ajoutez d'abord une carte à cette VM, ci-dessus.")
                    .font(.callout).foregroundStyle(.secondary).fullText()
            }
            if let e = ui.listError[vm] {
                Text(e).font(.callout).foregroundStyle(.red).fullText().textSelection(.enabled)
            }
            ForEach(list, id: \.id) { t in
                TunnelRow(t: t, multipleNics: (model.networkUI.nics[vm]?.count ?? 0) > 1)
            }
            HStack(spacing: 12) {
                Button {
                    ui.startAdd(vm: vm)
                } label: {
                    Label("Ajouter un tunnel…", systemImage: "plus")
                }
                .disabled(!hasNics)
            }
            // Réglage rare : replié pour laisser la place aux tunnels.
            DisclosureGroup("Outils (\(ui.tools.filter { $0.path != nil }.count) sur \(ui.tools.count) trouvés)") {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(ui.tools, id: \.name) { tool in
                        HStack(spacing: 8) {
                            Text("\(tool.name) : \(tool.path ?? "—") (\(tunnelToolSourceText(tool: tool)))")
                                .font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                                .textSelection(.enabled)
                            Spacer()
                            Button(tunnelToolChooseTitle(tool: tool)) { Task { await model.chooseTunnelTool(tool.name) } }
                                .controlSize(.small)
                            if tool.configured {
                                Button("Détection automatique") { Task { await model.setTunnelToolPath(tool.name, path: nil) } }
                                    .controlSize(.small)
                            }
                        }
                        if let m = tunnelToolMissingText(tool: tool) {
                            Label(m, systemImage: "exclamationmark.triangle")
                                .font(.caption).foregroundStyle(tool.path == nil ? .orange : .secondary)
                                .fullText().textSelection(.enabled)
                        }
                    }
                    if let e = ui.toolError { Text(e).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
                    Text(tunnelToolPathNote()).font(.caption).foregroundStyle(.secondary).fullText()
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, 4)
            }
        }
    }
}

extension TunnelItem: Identifiable {}

/// Une ligne de la liste : état, URL copiable, démarrage/arrêt, mode, journal, suppression.
struct TunnelRow: View {
    @Environment(AppModel.self) private var model
    let t: TunnelItem
    let multipleNics: Bool
    @State private var confirmingRemove = false

    var body: some View {
        let block = tunnelStartBlock(tunnel: t)
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Image(systemName: tunnelStateIcon(state: t.state))
                    .foregroundStyle(t.state == "connected" ? .green : (t.state == "error" ? .red : .secondary))
                Text(tunnelTitle(tunnel: t)).bold()
                Text(tunnelTargetText(tunnel: t, multipleNics: multipleNics)).foregroundStyle(.secondary)
                Spacer()
                if tunnelCanStop(tunnel: t) {
                    Button("Arrêter") { Task { await model.stopTunnel(t) } }
                } else {
                    Button("Lancer") { Task { await model.startTunnel(t) } }
                        .disabled(block != nil)
                        .help(block ?? String(localized: "Lance le tunnel maintenant"))
                }
                Button {
                    Task { await model.showTunnelLog(t) }
                } label: {
                    Image(systemName: "doc.text")
                }
                .buttonStyle(.borderless).help("Journal du tunnel")
                Button(role: .destructive) {
                    confirmingRemove = true
                } label: {
                    Image(systemName: "minus.circle")
                }
                .buttonStyle(.borderless).help("Supprimer le tunnel (et sa redirection, son jeton)")
                .confirmationDialog(
                    "Supprimer ce tunnel ?", isPresented: $confirmingRemove, titleVisibility: .visible
                ) {
                    Button("Supprimer", role: .destructive) { Task { await model.removeTunnel(t) } }
                } message: {
                    Text("La redirection créée pour lui et son jeton du Trousseau sont supprimés.")
                }
            }
            HStack(spacing: 8) {
                Text(tunnelStateLine(tunnel: t)).font(.callout).foregroundStyle(.secondary).lineLimit(2)
                Spacer()
                Picker(
                    "",
                    selection: Binding(
                        get: { t.autostart },
                        set: { on in Task { await model.setTunnelAutostart(t, on) } })
                ) {
                    Text(tunnelModeTitle(autostart: true)).tag(true)
                    Text(tunnelModeTitle(autostart: false)).tag(false)
                }
                .labelsHidden().frame(width: 190)
            }
            if let url = t.url, tunnelCopyText(tunnel: t) != nil {
                HStack(spacing: 8) {
                    Text(url).monospaced().textSelection(.enabled).lineLimit(1)
                    Button {
                        model.copyTunnelURL(t)
                    } label: {
                        Label(model.tunnelUI.copiedId == t.id ? "Copié" : "Copier", systemImage: "doc.on.doc")
                    }
                    .buttonStyle(.borderless)
                }
            }
            if t.isPublic {
                Label(tunnelPublicWarning(), systemImage: "exclamationmark.triangle.fill")
                    .font(.caption).foregroundStyle(.orange).lineLimit(3)
            } else {
                Text(tunnelTailnetNote()).font(.caption).foregroundStyle(.secondary)
            }
            if let h = tunnelServiceHintText(tunnel: t) {
                Text(h).font(.caption).foregroundStyle(.secondary).lineLimit(3).textSelection(.enabled)
            }
            if let block, t.state == "stopped" {
                Text(block).font(.caption).foregroundStyle(.secondary).lineLimit(2)
            }
        }
        .padding(.vertical, 4)
    }
}

/// Feuille « Ajouter un tunnel ».
struct TunnelAddSheet: View {
    @Environment(AppModel.self) private var model
    let vm: String

    var body: some View {
        @Bindable var ui = model.tunnelUI
        VStack(alignment: .leading, spacing: 12) {
            Text("Ajouter un tunnel").font(.title2.bold())
            Form {
                Picker("Type", selection: $ui.form.kind) {
                    ForEach(tunnelFormKinds(), id: \.self) { Text(tunnelKindTitle(kind: $0)).tag($0) }
                }
                TextField("Port du service dans la VM", text: $ui.form.port)
                switch ui.form.kind {
                case .cloudflareQuick:
                    Text("Aucun compte. Une adresse https://….trycloudflare.com aléatoire est créée à chaque lancement. HTTP et HTTPS seulement.")
                        .font(.caption).foregroundStyle(.secondary)
                case .cloudflareNamed:
                    TextField("Nom d'hôte public (app.exemple.fr)", text: $ui.form.hostname)
                    SecureField("Jeton du tunnel", text: $ui.form.token)
                    Text("Le jeton est rangé dans le Trousseau macOS, jamais dans un fichier ni dans les arguments du processus. Dans Cloudflare Zero Trust, pointez le nom d'hôte vers le service HTTP indiqué après la création.")
                        .font(.caption).foregroundStyle(.secondary)
                case .tailscaleServe:
                    Picker("Mode", selection: $ui.form.mode) {
                        Text("TCP (tout protocole)").tag(TunnelFormMode.tcp)
                        Text("Web HTTPS").tag(TunnelFormMode.https)
                        Text("Web HTTP").tag(TunnelFormMode.http)
                    }
                    TextField("Port côté tailnet (facultatif)", text: $ui.form.listenPort)
                    Toggle("Funnel : rendre public sur Internet (HTTPS)", isOn: $ui.form.funnel)
                        .onChange(of: ui.form.funnel) { _, on in if on { ui.form.mode = .https } }
                }
                if ui.form.kind != .tailscaleServe {
                    Toggle("Le service de la VM parle HTTPS", isOn: $ui.form.httpsBackend)
                }
                Picker("Lancement", selection: $ui.form.autostart) {
                    Text(tunnelModeTitle(autostart: true)).tag(true)
                    Text(tunnelModeTitle(autostart: false)).tag(false)
                }
                if tunnelIsPublic(form: ui.form) {
                    Label(tunnelPublicWarning(), systemImage: "exclamationmark.triangle.fill")
                        .font(.callout).foregroundStyle(.orange)
                    Toggle("Je comprends que ce service sera public sur Internet", isOn: $ui.form.confirmPublic)
                }
            }
            .formStyle(.grouped)
            ForEach(ui.tools.filter { $0.name == tunnelToolName(kind: ui.form.kind) }, id: \.name) { tool in
                Text(tunnelToolSummary(tool: tool)).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                if tool.path == nil, let p = tool.problem {
                    Label(p, systemImage: "exclamationmark.triangle").font(.callout).foregroundStyle(.orange)
                        .textSelection(.enabled)
                }
            }
            if let e = ui.formError { Text(e).foregroundStyle(.red).textSelection(.enabled) }
            HStack {
                if ui.adding { ProgressView().controlSize(.small) }
                Spacer()
                Button("Annuler", role: .cancel) { ui.addTarget = nil }.keyboardShortcut(.cancelAction)
                Button("Ajouter") { Task { await model.addTunnel(vm: vm) } }
                    .keyboardShortcut(.defaultAction).buttonStyle(.borderedProminent)
                    .disabled(ui.adding)
            }
        }
        .padding(20)
        .frame(width: 540)
    }
}

/// Journal d'un tunnel (200 dernières lignes ; le jeton y est masqué).
struct TunnelLogSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let ui = model.tunnelUI
        VStack(alignment: .leading, spacing: 10) {
            Text("Journal du tunnel").font(.title2.bold())
            if let t = ui.logTarget { Text(t.logPath).font(.caption).foregroundStyle(.secondary).textSelection(.enabled) }
            ScrollView {
                Text(ui.logLines.isEmpty ? String(localized: "(journal vide)") : ui.logLines.joined(separator: "\n"))
                    .font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(height: 260)
            HStack {
                Button("Actualiser") { if let t = ui.logTarget { Task { await model.showTunnelLog(t) } } }
                Spacer()
                Button("Fermer") { ui.logTarget = nil }.keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 640)
    }
}
