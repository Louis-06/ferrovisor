import Testing

@testable import FerrovisorKit

@Suite struct ImageCatalogLogicTests {
    private func image(
        id: String = "ubuntu-26.04", distro: String = "ubuntu", state: ImageCacheState = .absent,
        cached: UInt64 = 0, size: UInt64 = 929_249_792, minDisk: UInt64 = 4, user: String = "ubuntu",
        secureBoot: Bool = true, rolling: Bool = false, archive: Bool = false, group: String = "sudo"
    ) -> CatalogImage {
        CatalogImage(
            id: id, distro: distro, name: "Ubuntu Server 26.04 LTS", version: "26.04",
            sizeBytes: size, state: state, cachedBytes: cached, minDiskGib: minDisk,
            defaultUser: user, adminGroup: group, secureBoot: secureBoot, rolling: rolling,
            archive: archive, note: "")
    }

    @Test func taillesEtDurees() {
        #expect(ImageCatalogLogic.sizeText(929_249_792) == "886 Mio")
        #expect(ImageCatalogLogic.sizeText(1_288_490_189) == "1,2 Gio")
        #expect(ImageCatalogLogic.sizeText(0) == "0 Mio")
        #expect(ImageCatalogLogic.durationText(45) == "45 s")
        #expect(ImageCatalogLogic.durationText(63) == "1 min 3 s")
        #expect(ImageCatalogLogic.durationText(3900) == "1 h 5 min")
        #expect(ImageCatalogLogic.durationText(-3) == "0 s")
    }

    @Test func progressionDuTelechargement() {
        let p = DownloadProgress(
            phase: .downloading, done: 120 * 1_048_576, total: 886 * 1_048_576,
            bytesPerSecond: 12 * 1_048_576, source: "cloud-images.ubuntu.com")
        #expect(abs((p.fraction ?? 0) - 120.0 / 886.0) < 1e-9)
        #expect(p.line == "Téléchargement : 120 Mio sur 886 Mio (13 %) · 12 Mio/s · reste 1 min 4 s")
        #expect(abs((p.secondsRemaining ?? 0) - 766.0 / 12.0) < 1e-6)
        // Sans débit connu : pas de « reste ».
        let slow = DownloadProgress(phase: .downloading, done: 1_048_576, total: 10 * 1_048_576)
        #expect(slow.line == "Téléchargement : 1 Mio sur 10 Mio (10 %)")
        #expect(slow.secondsRemaining == nil)
        #expect(DownloadProgress(phase: .connecting, done: 0, total: 0).line == "Connexion au serveur…")
        #expect(DownloadProgress(phase: .verifying, done: 5, total: 10).line.hasPrefix("Vérification de la somme"))
        #expect(DownloadProgress(phase: .extracting, done: 0, total: 0).fraction == nil)
        // Au-delà du total : borné à 100 %.
        #expect(DownloadProgress(phase: .downloading, done: 20, total: 10).fraction == 1)
    }

    @Test func etatDuCache() {
        #expect(ImageCatalogLogic.statusLine(image(state: .absent)) == "À télécharger · 886 Mio")
        #expect(ImageCatalogLogic.statusLine(image(state: .cached, cached: 929_249_792)) == "Dans le cache · 886 Mio")
        let partial = ImageCatalogLogic.statusLine(image(state: .partial, cached: 100 * 1_048_576))
        #expect(partial.contains("100 Mio sur 886 Mio") && partial.contains("reprise"))
        #expect(ImageCatalogLogic.statusLine(image(state: .wrongSize)).contains("inutilisable"))
        #expect(ImageCatalogLogic.needsDownload(image(state: .absent)))
        #expect(ImageCatalogLogic.needsDownload(image(state: .partial)))
        #expect(!ImageCatalogLogic.needsDownload(image(state: .cached)))
        #expect(!ImageCatalogLogic.needsDownload(image(state: .wrongSize)))
        #expect(ImageCatalogLogic.needsRemoval(image(state: .wrongSize)))
    }

    @Test func tailleDeDisqueMinimale() {
        #expect(ImageCatalogLogic.diskChoices(for: nil) == [32, 64, 128, 256])
        #expect(ImageCatalogLogic.diskChoices(for: image(minDisk: 4)) == [16, 32, 64, 128, 256])
        // Kali : 25 Gio minimum, donc pas de choix de 16 Gio.
        let kali = image(id: "kali-2026.3", distro: "kali", minDisk: 25, user: "kali")
        #expect(ImageCatalogLogic.diskChoices(for: kali) == [32, 64, 128, 256])
        #expect(ImageCatalogLogic.clampedDisk(16, for: kali) == 32)
        #expect(ImageCatalogLogic.clampedDisk(64, for: kali) == 64)
        #expect(ImageCatalogLogic.clampedDisk(100, for: kali) == 128)
        #expect(ImageCatalogLogic.clampedDisk(1000, for: kali) == 256)
    }

    @Test func compteParDefautRefuse() {
        let u = image(user: "ubuntu")
        #expect(ImageCatalogLogic.accountProblem(user: "ubuntu", image: u) != nil)
        #expect(ImageCatalogLogic.accountProblem(user: "louis", image: u) == nil)
        #expect(ImageCatalogLogic.accountProblem(user: "ubuntu", image: nil) == nil)
    }

    @Test func mentions() {
        let kali = image(distro: "kali", secureBoot: false, archive: true)
        let n = ImageCatalogLogic.notes(for: kali)
        #expect(n.contains { $0.contains("Secure Boot sera désactivé") })
        #expect(n.contains { $0.contains("extraite") })
        #expect(n.contains("Groupe administrateur : sudo."))
        let debian = ImageCatalogLogic.notes(for: image(rolling: true))
        #expect(debian.contains { $0.contains("latest") })
        #expect(!ImageCatalogLogic.notes(for: image()).contains { $0.contains("Secure Boot") })
        #expect(ImageCatalogLogic.notes(for: image(group: "wheel")).contains("Groupe administrateur : wheel."))
    }

    @Test func symbolesGeneriques() {
        for d in ["ubuntu", "debian", "fedora", "kali", "autre"] {
            #expect(!ImageCatalogLogic.symbol(forDistro: d).isEmpty)
        }
        #expect(ImageCatalogLogic.symbol(forDistro: "autre") == "terminal")
    }

    @Test func rechercheDansLaListe() {
        let list = [image(), image(id: "kali-2026.3", distro: "kali")]
        #expect(ImageCatalogLogic.image(forDistro: "kali", in: list)?.id == "kali-2026.3")
        #expect(ImageCatalogLogic.image(forDistro: "fedora", in: list) == nil)
        #expect(ImageCatalogLogic.image(id: "ubuntu-26.04", in: list)?.distro == "ubuntu")
        #expect(ImageCatalogLogic.image(id: nil, in: list) == nil)
    }

    @Test func requeteDepuisLeCatalogue() throws {
        let u = image(state: .cached)
        let r = try #require(
            LinuxCreation.request(
                name: "U", source: .catalog, distro: "ignorée", filePath: nil, username: "louis",
                password: "mdp", cpus: 2, memoryMib: 2048, diskGib: 2, engine: .native,
                catalogImage: u))
        #expect(r.isoPath == nil && !r.unattended)
        #expect(r.linux?.catalogId == "ubuntu-26.04" && r.linux?.imagePath == nil)
        #expect(r.linux?.distro == "ubuntu" && r.linux?.username == "louis")
        // Disque relevé au minimum de l'image.
        #expect(r.diskGib == 4)
    }

    @Test func problemesAvecLeCatalogue() {
        let u = image(state: .absent)
        let p = { (user: String, pw: String, img: CatalogImage?) in
            LinuxCreation.problem(
                source: .catalog, filePath: nil, username: user, password: pw, catalogImage: img)
        }
        #expect(p("louis", "x", nil) != nil)
        #expect(p("louis", "x", u) == nil, "le téléchargement se fait à la création")
        #expect(p("root", "x", u) != nil)
        #expect(p("ubuntu", "x", u)?.contains("crée elle-même") == true)
        #expect(p("louis", "", u) != nil)
        #expect(p("louis", "x", image(state: .wrongSize)) != nil)
        #expect(
            LinuxCreation.request(
                name: "U", source: .catalog, distro: "ubuntu", filePath: nil, username: "root",
                password: "x", cpus: 2, memoryMib: 2048, diskGib: 64, engine: .auto,
                catalogImage: u) == nil)
    }
}
