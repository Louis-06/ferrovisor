import Testing

@testable import FerrovisorKit

@Suite struct LinuxDesktopTests {
    private func session(
        assistant: Bool = true, clipboardOk: Bool = true, install: String = "none", detail: String = "",
        provision: String = "none", note: String = ""
    ) -> GuestSession {
        GuestSession(
            assistant: assistant, user: "louis", desktop: "ubuntu:GNOME", server: "wayland",
            clipboard: "gnome-extension", clipboardOk: clipboardOk, resize: true, scale: true,
            width: 2880, height: 1800, scalePercent: 200, installState: install,
            installDetail: detail, provision: provision, provisionDetail: "", note: note)
    }

    @Test func bureauParDefautSelonLaDistribution() {
        #expect(LinuxDesktopLogic.defaultDesktopName(distro: "ubuntu") == "GNOME")
        #expect(LinuxDesktopLogic.defaultDesktopName(distro: "fedora") == "GNOME")
        #expect(LinuxDesktopLogic.defaultDesktopName(distro: "kali") == "Xfce")
        #expect(LinuxDesktopLogic.defaultDesktopName(distro: "alpine") == nil)
        #expect(LinuxDesktopLogic.defaultDesktopName(distro: "other") == nil)
    }

    @Test func bureauSeulementAvecUneImageCloud() {
        #expect(LinuxDesktopLogic.isOffered(source: .catalog, distro: "ubuntu"))
        #expect(LinuxDesktopLogic.isOffered(source: .cloudImage, distro: "kali"))
        #expect(!LinuxDesktopLogic.isOffered(source: .iso, distro: "ubuntu"))
        #expect(!LinuxDesktopLogic.isOffered(source: .catalog, distro: "alpine"))
        #expect(LinuxDesktopLogic.requestValue(wanted: true, source: .catalog, distro: "kali") == "default")
        #expect(LinuxDesktopLogic.requestValue(wanted: false, source: .catalog, distro: "kali") == "none")
        #expect(LinuxDesktopLogic.requestValue(wanted: true, source: .iso, distro: "kali") == "none")
    }

    @Test func disqueEtMemoireMinimaux() {
        #expect(LinuxDesktopLogic.problem(distro: "ubuntu", diskGib: 32, memoryMib: 4096) == nil)
        #expect(LinuxDesktopLogic.problem(distro: "ubuntu", diskGib: 20, memoryMib: 2048) == nil)
        #expect(LinuxDesktopLogic.problem(distro: "ubuntu", diskGib: 16, memoryMib: 4096)?.contains("20 Gio") == true)
        #expect(LinuxDesktopLogic.problem(distro: "kali", diskGib: 32, memoryMib: 1024)?.contains("Xfce") == true)
        #expect(LinuxDesktopLogic.hint(distro: "ubuntu", memoryMib: 2048).contains("4 Gio de mémoire"))
        #expect(!LinuxDesktopLogic.hint(distro: "ubuntu", memoryMib: 6144).contains("conseillés"))
    }

    @Test func requeteDeCreationPorteLeBureau() {
        let image = CatalogImage(
            id: "ubuntu-26.04", distro: "ubuntu", name: "Ubuntu", version: "26.04", sizeBytes: 1,
            state: .absent, cachedBytes: 0, minDiskGib: 8, defaultUser: "ubuntu", adminGroup: "sudo",
            secureBoot: true, rolling: false, archive: false, note: "")
        let r = LinuxCreation.request(
            name: "b", source: .catalog, distro: "ubuntu", filePath: nil, username: "louis",
            password: "x", cpus: 4, memoryMib: 4096, diskGib: 32, engine: .auto, catalogImage: image,
            desktop: true, autologin: false)
        #expect(r?.linux?.desktop == "default")
        #expect(r?.linux?.noAutologin == true)
        let sans = LinuxCreation.request(
            name: "b", source: .catalog, distro: "ubuntu", filePath: nil, username: "louis",
            password: "x", cpus: 4, memoryMib: 4096, diskGib: 32, engine: .auto, catalogImage: image)
        #expect(sans?.linux?.desktop == "none")
        #expect(sans?.linux?.noAutologin == false)
    }

    @Test func ficheAvecAssistantEtPressePapiers() {
        let l = LinuxDesktopLogic.lines(session: session(), clipboardSharing: true, desktopRequested: "gnome")
        #expect(l.first { $0.label == "Assistant de session" }?.text == "actif (louis, bureau ubuntu:GNOME, Wayland)")
        #expect(l.first { $0.label == "Presse-papiers" }?.text == "partagé (extension GNOME Shell)")
        #expect(l.first { $0.label == "Écran invité" }?.text.hasPrefix("2880×1800 à 200 %") == true)
        #expect(l.allSatisfy { $0.tone != .warning })
    }

    @Test func pressePapiersDesactiveOuIndisponible() {
        let off = LinuxDesktopLogic.lines(session: session(), clipboardSharing: false, desktopRequested: nil)
        #expect(off.first { $0.label == "Presse-papiers" }?.text == "désactivé dans les réglages de la VM")
        let ko = LinuxDesktopLogic.lines(
            session: session(clipboardOk: false), clipboardSharing: true, desktopRequested: nil)
        let c = ko.first { $0.label == "Presse-papiers" }
        #expect(c?.tone == .warning)
    }

    @Test func installationEnCoursPuisEchec() {
        let run = session(assistant: false, install: "installing", detail: "paquets du bureau : téléchargement 12/873")
        #expect(LinuxDesktopLogic.installInProgress(run))
        let l = LinuxDesktopLogic.lines(session: run, clipboardSharing: true, desktopRequested: "gnome")
        #expect(l.count == 1 && l[0].label == "Installation du bureau" && l[0].tone == .info)
        let bad = session(assistant: false, install: "failed", detail: "réseau inaccessible")
        #expect(!LinuxDesktopLogic.installInProgress(bad))
        let f = LinuxDesktopLogic.lines(session: bad, clipboardSharing: true, desktopRequested: "gnome")
        #expect(f[0].tone == .warning && f[0].text.contains("réseau inaccessible") && f[0].text.contains("ferrovisor-desktop.log"))
    }

    @Test func premiereConfigurationEtMediaCidata() {
        let run = LinuxDesktopLogic.lines(
            session: session(provision: "running"), clipboardSharing: true, desktopRequested: nil)
        #expect(run.first?.label == "Première configuration" && run.first?.tone == .info)
        let ok = LinuxDesktopLogic.lines(
            session: session(provision: "done"), clipboardSharing: true, desktopRequested: nil)
        #expect(ok.first?.text == "terminée" && ok.first?.tone == .ok)
        let bad = LinuxDesktopLogic.lines(
            session: session(provision: "failed"), clipboardSharing: true, desktopRequested: nil)
        #expect(bad.first?.tone == .warning && bad.first?.text.contains("cidata") == true)
        // Agent sans cet état (ou cloud-init absent) : aucune ligne.
        let none = LinuxDesktopLogic.lines(
            session: session(), clipboardSharing: true, desktopRequested: nil)
        #expect(!none.contains { $0.label == "Première configuration" })
    }

    @Test func sansSessionOuvertePuisAgentAncien() {
        let done = LinuxDesktopLogic.lines(
            session: session(assistant: false, install: "done"), clipboardSharing: true, desktopRequested: "xfce")
        #expect(done.contains { $0.text.contains("en attente de l'ouverture de session") })
        let none = LinuxDesktopLogic.lines(
            session: session(assistant: false), clipboardSharing: true, desktopRequested: nil)
        #expect(none.map(\.text) == ["aucune session graphique ouverte"])
        let old = LinuxDesktopLogic.lines(session: nil, clipboardSharing: true, desktopRequested: nil)
        #expect(old.count == 1 && old[0].text.contains("mise à jour de l'agent"))
        let note = LinuxDesktopLogic.lines(
            session: session(note: "écran fixe"), clipboardSharing: true, desktopRequested: nil)
        #expect(note.last?.tone == .warning)
    }

    @Test func texteDEcran() {
        #expect(LinuxDesktopLogic.screenText(session()) == "2880×1800 à 200 %")
        var s = session()
        s.width = 0
        #expect(LinuxDesktopLogic.screenText(s) == "inconnu")
    }
}
