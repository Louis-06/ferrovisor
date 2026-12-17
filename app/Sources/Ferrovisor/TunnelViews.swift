import FerrovisorKit
import SwiftUI

/// Section « Tunnels » de la fiche d'une VM : Cloudflare (rapide, nommé) et Tailscale.
struct TunnelsSection: View {
    @Environment(AppModel.self) private var model
    let vm: String
    let running: Bool
    let hasNics: Bool

    var body: some View {
        let ui = model.tunnelUI
        let list = ui.tunnels[vm] ?? []
        VStack(alignment: .leading, spacing: 6) {
            Text("Tunnels").font(.headline)
            Text(
                "Rend un service de la VM joignable de l'extérieur, avec des outils que vous installez vous-même (Ferrovisor ne télécharge ni n'installe rien)."
            )
            .font(.callout).foregroundStyle(.secondary)
            .lineLimit(3)
            if !hasNics {
                Text("Les tunnels exigent le réseau de Ferrovisor : ajoutez d'abord une carte à cette VM (section Réseau).")
                    .font(.callout).foregroundStyle(.secondary)
            }
            ForEach(ui.tools, id: \.name) { tool in
                HStack(spacing: 8) {
                    Text("\(tool.name) : \(tool.path ?? "—") (\(TunnelLogic.toolSourceText(tool)))")
                        .font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                        .textSelection(.enabled)
                    Spacer()
                    Button(TunnelLogic.toolChooseTitle(tool)) { Task { await model.chooseTunnelTool(tool.name) } }
                        .controlSize(.small)
                    if tool.configured {
                        Button("Détection automatique") { Task { await model.setTunnelToolPath(tool.name, path: nil) } }
                            .controlSize(.small)
                    }
                }
                if let m = TunnelLogic.toolMissingText(tool) {
                    Label(m, systemImage: "exclamationmark.triangle")
                        .font(.caption).foregroundStyle(tool.path == nil ? .orange : .secondary)
                        .lineLimit(3).textSelection(.enabled)
                }
            }
            if let e = ui.toolError { Text(e).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
            Text(TunnelLogic.toolPathNote).font(.caption).foregroundStyle(.secondary)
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
        }
        .task(id: "\(vm)-\(running)") {
            await model.loadTunnelTools()
            await model.loadTunnels(vm)
        }
        .task(id: "poll-\(vm)-\(running)") {
            var tick = 0
            while !Task.isCancelled {
                if TunnelLogic.shouldReload(tick: tick, tunnels: model.tunnelUI.tunnels[vm] ?? []) {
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
    }
}

extension TunnelItem: Identifiable {}

/// Une ligne de la liste : état, URL copiable, démarrage/arrêt, mode, journal, suppression.
struct TunnelRow: View {
    @Environment(AppModel.self) private var model
    let t: TunnelItem
    let multipleNics: Bool

    var body: some View {
        let block = TunnelLogic.startBlock(t)
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Image(systemName: TunnelLogic.stateIcon(t.state))
                    .foregroundStyle(t.state == "connected" ? .green : (t.state == "error" ? .red : .secondary))
                Text(TunnelLogic.title(t)).bold()
                Text(TunnelLogic.targetText(t, multipleNics: multipleNics)).foregroundStyle(.secondary)
                Spacer()
                if TunnelLogic.canStop(t) {
                    Button("Arrêter") { Task { await model.stopTunnel(t) } }
                } else {
                    Button("Lancer") { Task { await model.startTunnel(t) } }
                        .disabled(block != nil)
                        .help(block ?? "Lance le tunnel maintenant")
                }
                Button {
                    Task { await model.showTunnelLog(t) }
                } label: {
                    Image(systemName: "doc.text")
                }
                .buttonStyle(.borderless).help("Journal du tunnel")
                Button(role: .destructive) {
                    Task { await model.removeTunnel(t) }
                } label: {
                    Image(systemName: "minus.circle")
                }
                .buttonStyle(.borderless).help("Supprimer le tunnel (et sa redirection, son jeton)")
            }
            HStack(spacing: 8) {
                Text(TunnelLogic.stateLine(t)).font(.callout).foregroundStyle(.secondary).lineLimit(2)
                Spacer()
                Picker(
                    "",
                    selection: Binding(
                        get: { t.autostart },
                        set: { on in Task { await model.setTunnelAutostart(t, on) } })
                ) {
                    Text(TunnelLogic.modeTitle(autostart: true)).tag(true)
                    Text(TunnelLogic.modeTitle(autostart: false)).tag(false)
                }
                .labelsHidden().frame(width: 190)
            }
            if let url = t.url, TunnelLogic.copyText(t) != nil {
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
                Label(TunnelLogic.publicWarning, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption).foregroundStyle(.orange).lineLimit(3)
            } else {
                Text(TunnelLogic.tailnetNote).font(.caption).foregroundStyle(.secondary)
            }
            if let h = TunnelLogic.serviceHintText(t) {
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
                    ForEach(TunnelForm.Kind.allCases, id: \.self) { Text(TunnelLogic.kindTitle($0)).tag($0) }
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
                        Text("TCP (tout protocole)").tag(TunnelForm.Mode.tcp)
                        Text("Web HTTPS").tag(TunnelForm.Mode.https)
                        Text("Web HTTP").tag(TunnelForm.Mode.http)
                    }
                    TextField("Port côté tailnet (facultatif)", text: $ui.form.listenPort)
                    Toggle("Funnel : rendre public sur Internet (HTTPS)", isOn: $ui.form.funnel)
                        .onChange(of: ui.form.funnel) { _, on in if on { ui.form.mode = .https } }
                }
                if ui.form.kind != .tailscaleServe {
                    Toggle("Le service de la VM parle HTTPS", isOn: $ui.form.httpsBackend)
                }
                Picker("Lancement", selection: $ui.form.autostart) {
                    Text(TunnelLogic.modeTitle(autostart: true)).tag(true)
                    Text(TunnelLogic.modeTitle(autostart: false)).tag(false)
                }
                if TunnelLogic.isPublic(ui.form) {
                    Label(TunnelLogic.publicWarning, systemImage: "exclamationmark.triangle.fill")
                        .font(.callout).foregroundStyle(.orange)
                    Toggle("Je comprends que ce service sera public sur Internet", isOn: $ui.form.confirmPublic)
                }
            }
            .formStyle(.grouped)
            ForEach(ui.tools.filter { $0.name == TunnelLogic.toolName(ui.form.kind) }, id: \.name) { tool in
                Text(TunnelLogic.toolSummary(tool)).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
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
                Text(ui.logLines.isEmpty ? "(journal vide)" : ui.logLines.joined(separator: "\n"))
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
