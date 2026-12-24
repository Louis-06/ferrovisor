import FerrovisorKit
import SwiftUI

/// Sous la ligne d'une carte : câble (coupure en un clic), pare-feu, statistiques en direct.
struct NicLiveRow: View {
    @Environment(AppModel.self) private var model
    let vm: String
    let nic: VmNic
    let running: Bool
    let busy: Bool

    var body: some View {
        let stats = (model.networkUI.stats[vm] ?? []).first { $0.nic == nic.index }
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Label(
                    networkLinkText(down: nic.linkDown),
                    systemImage: nic.linkDown ? "cable.connector.slash" : "cable.connector"
                )
                .font(.callout)
                .foregroundStyle(nic.linkDown ? .orange : .secondary)
                Button(networkCutButtonTitle(down: nic.linkDown)) {
                    Task { await model.setLink(vm, index: nic.index, up: nic.linkDown) }
                }
                .help(networkCutHelp())
                .disabled(busy)
                Divider().frame(height: 14)
                Button {
                    Task { await model.openFirewall(vm, index: nic.index) }
                } label: {
                    Label(
                        "Pare-feu : \(networkFirewallTitle(template: nic.firewallTemplate, rules: nic.firewallRules))",
                        systemImage: "flame"
                    )
                }
                .buttonStyle(.borderless)
                Spacer()
            }
            .padding(.leading, 68)
            shapeRow(stats: stats)
            if sharedNetwork { egressRow(stats: stats) }
            if running, let stats {
                NicStatsView(stats: stats).padding(.leading, 68)
            }
        }
    }

    /// La sortie imposée n'existe que sur les réseaux Partagés.
    private var sharedNetwork: Bool {
        model.networkUI.networks.first { $0.name == nic.network }?.kind == .shared
    }

    /// Menu « Qualité du lien » : profils prêts et réglages personnalisés.
    private func shapeRow(stats: NicStats?) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 10) {
                Menu {
                    ForEach(networkShapeProfileOrder(), id: \.self) { id in
                        Button {
                            Task { await model.setShapeProfile(vm, index: nic.index, profile: id) }
                        } label: {
                            if nic.shaping.profile == id {
                                Label(networkShapeProfileTitle(id: id), systemImage: "checkmark")
                            } else {
                                Text(networkShapeProfileTitle(id: id))
                            }
                        }
                    }
                    Divider()
                    Button("Personnalisé…") { model.openShapeSheet(vm, index: nic.index) }
                } label: {
                    Label(
                        networkShapeMenuTitle(shape: nic.shaping),
                        systemImage: networkIsShapeNone(shape: nic.shaping) ? "speedometer" : "gauge.with.dots.needle.33percent")
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
                .help("Dégrade volontairement le lien de la carte (latence, gigue, perte, débit), à chaud, dans les deux sens et aussi entre VM.")
                Text(networkIsShapeNone(shape: nic.shaping) ? "" : networkShapeSummary(shape: nic.shaping))
                    .font(.caption).foregroundStyle(.secondary).lineLimit(2)
                Spacer()
            }
            if running, let t = networkShapeLiveText(live: stats?.shaping) {
                Text(t).font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(.leading, 68)
    }

    /// Menu « Sortie » : interfaces détectées, proxys, indicateur d'état et de coupure de sécurité.
    private func egressRow(stats: NicStats?) -> some View {
        let live = stats?.egress
        let health = networkEgressHealth(egress: nic.egress, live: live, running: running)
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 10) {
                Menu {
                    Button {
                        Task { await model.setEgressInterface(vm, index: nic.index, name: nil) }
                    } label: {
                        if nic.egress.mode == "default" {
                            Label("Sortie normale (Mac)", systemImage: "checkmark")
                        } else {
                            Text("Sortie normale (Mac)")
                        }
                    }
                    Divider()
                    ForEach(model.networkUI.interfaces, id: \.name) { i in
                        Button {
                            Task { await model.setEgressInterface(vm, index: nic.index, name: i.name) }
                        } label: {
                            Label(
                                networkInterfaceMenuTitle(interface: i),
                                systemImage: nic.egress.mode == "interface" && nic.egress.host == i.name
                                    ? "checkmark" : networkInterfaceIcon(interface: i))
                        }
                    }
                    Divider()
                    Button("Proxy SOCKS5…") { Task { await model.openProxySheet(vm, index: nic.index, mode: "socks5") } }
                    Button("Proxy HTTP CONNECT…") { Task { await model.openProxySheet(vm, index: nic.index, mode: "http") } }
                } label: {
                    Label(
                        networkEgressMenuTitle(egress: nic.egress, interfaces: model.networkUI.interfaces),
                        systemImage: "arrow.triangle.branch")
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
                .help(networkEgressNotice())
                if health != .normal {
                    HStack(spacing: 5) {
                        Circle().fill(egressColor(health)).frame(width: 9, height: 9)
                        Text(networkEgressStatusText(egress: nic.egress, live: live, running: running))
                            .font(.caption)
                            .foregroundStyle(health == .blocked ? Color.red : Color.secondary)
                            .lineLimit(2)
                    }
                }
                Spacer()
            }
            if running, let t = networkEgressLiveText(live: live), health != .normal {
                Text(t).font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(.leading, 68)
        .task { await model.loadInterfaces() }
    }

    private func egressColor(_ h: EgressHealth) -> Color {
        switch h {
        case .active: return .green
        case .blocked: return .red
        case .unknown: return .gray
        case .normal: return .clear
        }
    }
}

/// Feuille « Qualité du lien » : réglages libres, par sens.
struct ShapeSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.networkUI
        VStack(alignment: .leading, spacing: 12) {
            Text("Qualité du lien · \(ui.shapeTarget?.vm ?? "") · carte \(Int(ui.shapeTarget?.index ?? 0) + 1)")
                .font(.title3).bold()
            Text("Retarde, perd ou limite volontairement les paquets de la carte (aussi entre VM). Appliqué tout de suite si la VM tourne. Sortant : de la VM vers le réseau ; entrant : vers la VM. Champ vide : pas de dégradation.")
                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            Toggle("Mêmes réglages dans les deux sens", isOn: $ui.shapeSameBoth)
            HStack(alignment: .top, spacing: 24) {
                form(ui.shapeSameBoth ? "Les deux sens" : "Sortant (VM → réseau)", $ui.shapeOutForm)
                if !ui.shapeSameBoth { form("Entrant (réseau → VM)", $ui.shapeInForm) }
            }
            Text(ui.shapeError ?? " ").foregroundStyle(.red).font(.callout)
                .lineLimit(2, reservesSpace: true).fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Annuler") { ui.shapeTarget = nil }.keyboardShortcut(.cancelAction)
                Button("Appliquer") { Task { await model.applyCustomShape() } }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: ui.shapeSameBoth ? 430 : 720)
    }

    private func form(_ title: LocalizedStringKey, _ f: Binding<ShapeForm>) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.headline)
            Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 6) {
                row("Latence (ms)", f.latency)
                row("Gigue (± ms)", f.jitter)
                row("Perte (%)", f.loss)
                row("Débit max (kbit/s)", f.rateKbit)
                row("Duplication (%)", f.duplicate)
                row("Réordonnancement (%)", f.reorder)
            }
        }
    }

    private func row(_ label: LocalizedStringKey, _ v: Binding<String>) -> some View {
        GridRow {
            Text(label).foregroundStyle(.secondary)
            TextField("", text: v).frame(width: 90).multilineTextAlignment(.trailing)
        }
    }
}

/// Feuille « Proxy » : SOCKS5 ou HTTP CONNECT, utilisateur, mot de passe (Trousseau), résolveur DNS.
struct ProxySheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.networkUI
        VStack(alignment: .leading, spacing: 12) {
            Text("Sortie par un proxy · \(ui.egressTarget?.vm ?? "") · carte \(Int(ui.egressTarget?.index ?? 0) + 1)")
                .font(.title3).bold()
            Text(networkEgressNotice()).font(.callout).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            Picker("Type", selection: $ui.egressMode) {
                Text("SOCKS5 (TCP, UDP, DNS)").tag("socks5")
                Text("HTTP CONNECT (TCP seulement)").tag("http")
            }
            .pickerStyle(.segmented)
            Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 6) {
                GridRow {
                    Text("Hôte").foregroundStyle(.secondary)
                    TextField("127.0.0.1", text: $ui.egressHost)
                }
                GridRow {
                    Text("Port").foregroundStyle(.secondary)
                    TextField("1080", text: $ui.egressPort).frame(width: 90)
                }
                GridRow {
                    Text("Utilisateur").foregroundStyle(.secondary)
                    TextField("facultatif", text: $ui.egressUser)
                }
                GridRow {
                    Text("Mot de passe").foregroundStyle(.secondary)
                    SecureField(ui.egressHasStoredPassword ? "enregistré dans le Trousseau" : "facultatif", text: $ui.egressPassword)
                }
                GridRow {
                    Text("Résolveur DNS").foregroundStyle(.secondary)
                    TextField("1.1.1.1 (par défaut)", text: $ui.egressDns)
                }
            }
            Text(networkKeychainNote()).font(.caption).foregroundStyle(.secondary)
            Text(ui.egressError ?? " ").foregroundStyle(.red).font(.callout)
                .lineLimit(2, reservesSpace: true).fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Annuler") { ui.egressTarget = nil }.keyboardShortcut(.cancelAction)
                Button("Appliquer") { Task { await model.applyProxy() } }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 520)
    }
}

/// Débit en direct (courbes des soixante dernières secondes), compteurs, pertes, flux NAT.
struct NicStatsView: View {
    let stats: NicStats

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .top, spacing: 18) {
                rateBlock("↑ Sortant", networkRateText(bps: stats.outBps), stats.historyOut, .blue)
                rateBlock("↓ Entrant", networkRateText(bps: stats.inBps), stats.historyIn, .green)
            }
            Text(
                String(localized: "Envoyé \(networkBytesText(bytes: stats.outBytes)) (\(String(stats.outFrames)) paquets) · reçu \(networkBytesText(bytes: stats.inBytes)) (\(String(stats.inFrames)) paquets) · pertes \(networkDropsText(stats: stats)) · connexions NAT \(String(stats.connections))")
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            if !stats.flows.isEmpty {
                DisclosureGroup("Flux principaux") {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(Array(stats.flows.prefix(8).enumerated()), id: \.offset) { _, f in
                            Text(networkFlowText(flow: f)).font(.caption).monospaced()
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .font(.caption)
            }
        }
    }

    private func rateBlock(_ title: LocalizedStringKey, _ value: String, _ history: [UInt64], _ color: Color) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Text(title).font(.caption).foregroundStyle(.secondary)
                Text(value).font(.callout).monospacedDigit()
            }
            Sparkline(values: networkSparkline(values: history), color: color)
                .frame(width: 150, height: 26)
        }
    }
}

/// Petite courbe pleine (valeurs entre 0 et 1, de gauche à droite).
struct Sparkline: View {
    let values: [Double]
    let color: Color

    var body: some View {
        GeometryReader { geo in
            let n = max(values.count - 1, 1)
            let pt = { (i: Int, v: Double) -> CGPoint in
                CGPoint(x: geo.size.width * CGFloat(i) / CGFloat(n), y: geo.size.height * (1 - CGFloat(v)))
            }
            ZStack {
                Path { p in
                    guard let first = values.first else { return }
                    p.move(to: CGPoint(x: 0, y: geo.size.height))
                    p.addLine(to: pt(0, first))
                    for (i, v) in values.enumerated() { p.addLine(to: pt(i, v)) }
                    p.addLine(to: CGPoint(x: geo.size.width, y: geo.size.height))
                    p.closeSubpath()
                }
                .fill(color.opacity(0.18))
                Path { p in
                    for (i, v) in values.enumerated() {
                        i == 0 ? p.move(to: pt(i, v)) : p.addLine(to: pt(i, v))
                    }
                }
                .stroke(color, lineWidth: 1.2)
            }
        }
        .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 3))
    }
}

/// Feuille « Pare-feu » d'une carte : modèles, règles ordonnées avec compteurs, ajout de règle.
struct FirewallSheet: View {
    @Environment(AppModel.self) private var model
    /// Modèle choisi qui effacerait des règles personnalisées : à confirmer.
    @State private var pendingTemplate: FirewallTemplateInfo?

    var body: some View {
        @Bindable var ui = model.networkUI
        let target = ui.firewallTarget
        let live = target.flatMap { t in model.networkUI.stats[t.vm]?.first { $0.nic == t.index }?.firewall }
        let fw = live ?? ui.firewall
        VStack(alignment: .leading, spacing: 12) {
            Text("Pare-feu · \(target?.vm ?? "") · carte \(Int(target?.index ?? 0) + 1)").font(.title3).bold()
            Text("Les règles sont évaluées dans l'ordre ; la première qui correspond l'emporte. Sortant : depuis la VM, entrant : vers la VM. Le réseau et les ports sont ceux de l'adresse distante et du port de destination.")
                .font(.callout).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            Text("Modèle").font(.headline)
            HStack(spacing: 8) {
                ForEach(networkFirewallTemplates(), id: \.id) { t in
                    Button(t.title) {
                        // Sans nom de modèle, les règles ont été saisies à la main.
                        if let fw, fw.template == nil, !fw.rules.isEmpty {
                            pendingTemplate = t
                        } else {
                            Task { await model.applyTemplate(t.id) }
                        }
                    }
                    .disabled(ui.firewallBusy)
                        .help(t.detail)
                        .buttonStyle(.bordered)
                        .tint(fw?.template == t.id ? .accentColor : nil)
                }
            }
            if let fw {
                Text(String(localized: "Actuel : \(networkFirewallTitle(template: fw.template, rules: UInt32(fw.rules.count))) · par défaut entrant \(networkActionTitle(action: fw.defaultIn).lowercased()), sortant \(networkActionTitle(action: fw.defaultOut).lowercased())")
                    + (fw.blockOther ? String(localized: " · IPv6 et autres protocoles bloqués") : "")
                    + (fw.blockedTotal > 0 ? String(localized: " · \(String(fw.blockedTotal)) paquet(s) bloqué(s)") : ""))
                    .font(.callout)
                    .lineLimit(2, reservesSpace: true)
                    .fixedSize(horizontal: false, vertical: true)
                ScrollView {
                    if fw.rules.isEmpty { Text("Aucune règle.").foregroundStyle(.secondary).frame(maxWidth: .infinity, alignment: .leading) }
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(fw.rules.enumerated()), id: \.offset) { i, r in
                            HStack {
                                Text("\(i + 1).").frame(width: 28, alignment: .trailing).foregroundStyle(.secondary)
                                Text(networkRuleText(rule: r))
                                if let c = r.comment, !c.isEmpty {
                                    Text("# \(c)").foregroundStyle(.secondary).lineLimit(1)
                                }
                                Spacer()
                                Text(networkRuleHitsText(rule: r)).foregroundStyle(.secondary).monospacedDigit()
                                Button {
                                    Task { await model.removeRule(UInt32(i)) }
                                } label: { Image(systemName: "minus.circle") }
                                    .buttonStyle(.borderless)
                                    .help("Retirer cette règle")
                                    .disabled(ui.firewallBusy)
                            }
                            .font(.callout)
                        }
                    }
                }
                // Hauteur fixe : la liste défile, la feuille ne change jamais de taille (les boutons
                // ne bougent pas sous la souris quand on change de modèle ou qu'on ajoute une règle).
                .frame(height: 170)
                .background(Color.secondary.opacity(0.05), in: RoundedRectangle(cornerRadius: 4))
            }

            Text("Ajouter une règle").font(.headline)
            HStack {
                Picker("", selection: $ui.ruleDirection) {
                    Text("Sortant").tag("out")
                    Text("Entrant").tag("in")
                }.labelsHidden().frame(width: 100)
                Picker("", selection: $ui.ruleAction) {
                    Text("Bloquer").tag("block")
                    Text("Autoriser").tag("allow")
                }.labelsHidden().frame(width: 100)
                Picker("", selection: $ui.ruleProto) {
                    Text("Tous").tag("any")
                    Text("TCP").tag("tcp")
                    Text("UDP").tag("udp")
                    Text("ICMP").tag("icmp")
                }.labelsHidden().frame(width: 80)
                TextField("Réseau (10.0.0.0/8)", text: $ui.ruleNet).frame(minWidth: 120)
                TextField("Ports (80,443)", text: $ui.rulePorts).frame(width: 110)
                Button("Ajouter") { Task { await model.addRule() } }
            }
            Text(ui.firewallError ?? " ").foregroundStyle(.red).font(.callout)
                .lineLimit(2, reservesSpace: true).fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
            HStack {
                Spacer()
                Button("Fermer") { ui.firewallTarget = nil }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 720, height: 620)
        .confirmationDialog(
            "Remplacer les règles personnalisées ?",
            isPresented: Binding(get: { pendingTemplate != nil }, set: { if !$0 { pendingTemplate = nil } }),
            titleVisibility: .visible, presenting: pendingTemplate
        ) { t in
            Button("Remplacer", role: .destructive) { Task { await model.applyTemplate(t.id) } }
        } message: { t in
            Text("Le modèle « \(t.title) » efface les règles ajoutées à la main sur cette carte.")
        }
    }
}

/// Redirections de ports d'un réseau Partagé ou Interne (fenêtre « Réseaux »).
struct ForwardsSection: View {
    @Environment(AppModel.self) private var model
    @State private var visibility = VisibilityGate()
    let network: NetworkSummary

    var body: some View {
        @Bindable var ui = model.networkUI
        let mine = ui.forwards.filter { $0.network == network.name }
        VStack(alignment: .leading, spacing: 8) {
            Text("Redirections de ports").font(.headline)
            if !networkSupportsForwards(kind: network.kind) {
                Text("Pas de redirection sur un réseau isolé (le Mac n'y a pas d'accès).")
                    .font(.callout).foregroundStyle(.secondary)
            } else {
                Text("Un port du Mac vers une VM, par son nom ou son adresse. À l'écoute sur 127.0.0.1 seulement (ce Mac), tant que la VM tourne.")
                    .font(.callout).foregroundStyle(.secondary)
                if mine.isEmpty { Text("Aucune redirection.").foregroundStyle(.secondary) }
                ForEach(mine, id: \.port) { f in
                    HStack(alignment: .top) {
                        Circle().fill(color(networkForwardHealth(forward: f))).frame(width: 9, height: 9).padding(.top, 5)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(networkForwardTitle(forward: f)).monospaced()
                            Text(f.message).font(.caption).foregroundStyle(.secondary)
                            if f.active { Text(networkForwardUsage(forward: f)).font(.caption).foregroundStyle(.secondary) }
                            if f.listen == "0.0.0.0" {
                                Label("Joignable depuis tout le réseau local du Mac", systemImage: "exclamationmark.triangle")
                                    .font(.caption).foregroundStyle(.orange)
                            }
                        }
                        Spacer()
                        Button("Supprimer") { Task { await model.removeForward(f) } }
                    }
                    .font(.callout)
                }
                HStack {
                    Picker("", selection: $ui.fwdProto) {
                        Text("TCP").tag("tcp")
                        Text("UDP").tag("udp")
                    }.labelsHidden().frame(width: 70)
                    TextField("Port du Mac", text: $ui.fwdPort).frame(width: 90)
                    Text("→")
                    TextField("VM ou adresse IP", text: $ui.fwdTarget).frame(width: 150)
                    TextField("Port VM", text: $ui.fwdTargetPort).frame(width: 80)
                    Button("Ajouter") { Task { await model.addForward(network: network.name) } }
                }
                Toggle("Écouter sur 0.0.0.0 (tout le réseau local)", isOn: $ui.fwdExpose)
                if ui.fwdExpose {
                    Text(networkExposeWarning()).font(.caption).foregroundStyle(.orange)
                    Toggle("Je comprends : ce port sera exposé", isOn: $ui.fwdConfirmExpose)
                }
                if let e = ui.forwardError { Text(e).foregroundStyle(.red).font(.callout) }
                Text(networkLegacyForwardsNotice()).font(.caption).foregroundStyle(.secondary)
            }
        }
        .windowVisibility(visibility)
        .task(id: network.name) {
            await model.loadForwards()
            // Rafraîchit l'état (connexions, adresse de la VM) tant que la fenêtre est ouverte.
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                await visibility.waitUntilVisible()
                if Task.isCancelled { return }
                await model.loadForwards()
            }
        }
    }

    private func color(_ h: ForwardHealth) -> Color {
        switch h {
        case .active: return .green
        case .waiting: return .orange
        case .off: return .gray
        case .problem: return .red
        }
    }
}
