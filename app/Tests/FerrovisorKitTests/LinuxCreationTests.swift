import Testing

@testable import FerrovisorKit

@Suite struct LinuxCreationTests {
    @Test func distributionDevineeDepuisLeNomDuFichier() {
        #expect(LinuxCreation.guessDistro(fromFileName: "ubuntu-26.04-server-cloudimg-arm64.img") == "ubuntu")
        #expect(LinuxCreation.guessDistro(fromFileName: "kali-linux-2026.4-installer-arm64.iso") == "kali")
        #expect(LinuxCreation.guessDistro(fromFileName: "Fedora-Cloud-Base.qcow2") == "fedora")
        #expect(LinuxCreation.guessDistro(fromFileName: "machin.img") == "other")
    }

    @Test func nomsDUtilisateur() {
        for ok in ["louis", "_a", "a-b_1", "x"] { #expect(LinuxCreation.isValidUsername(ok), "\(ok)") }
        for bad in ["", "root", "Louis", "1a", "-a", "a b", "é", String(repeating: "x", count: 33)] {
            #expect(!LinuxCreation.isValidUsername(bad), "\(bad)")
        }
    }

    @Test func compteProposeDepuisLaSessionDuMac() {
        #expect(LinuxCreation.suggestedUsername(from: "Jean DUPONT") == "jeandupont")
        #expect(LinuxCreation.suggestedUsername(from: "Élodie") == "elodie")
        #expect(LinuxCreation.suggestedUsername(from: "007") == "linux")
        #expect(LinuxCreation.suggestedUsername(from: "root") == "linux")
    }

    @Test func motsDePasse() {
        #expect(LinuxCreation.isValidPassword("é à-ç 'x'"))
        #expect(!LinuxCreation.isValidPassword(""))
        #expect(!LinuxCreation.isValidPassword("a\nb"))
    }

    @Test func problemesAvantCreation() {
        #expect(LinuxCreation.problem(source: .iso, filePath: nil, username: "", password: "") != nil)
        // ISO : ni compte ni mot de passe requis (l'installateur les demande).
        #expect(LinuxCreation.problem(source: .iso, filePath: "/a.iso", username: "", password: "") == nil)
        #expect(LinuxCreation.problem(source: .cloudImage, filePath: nil, username: "louis", password: "x") != nil)
        #expect(LinuxCreation.problem(source: .cloudImage, filePath: "/c.img", username: "root", password: "x") != nil)
        #expect(LinuxCreation.problem(source: .cloudImage, filePath: "/c.img", username: "louis", password: "") != nil)
        #expect(LinuxCreation.problem(source: .cloudImage, filePath: "/c.img", username: "louis", password: "x") == nil)
    }

    @Test func requeteImageCloud() throws {
        let r = try #require(
            LinuxCreation.request(
                name: "Ubuntu", source: .cloudImage, distro: "ubuntu", filePath: "/c.img",
                username: "louis", password: "mdp", cpus: 2, memoryMib: 4096, diskGib: 64,
                engine: .auto))
        #expect(r.isoPath == nil && !r.unattended)
        #expect(r.linux?.imagePath == "/c.img" && r.linux?.username == "louis")
        #expect(r.linux?.password == "mdp" && r.linux?.distro == "ubuntu")
    }

    @Test func requeteIsoSansCompte() throws {
        let r = try #require(
            LinuxCreation.request(
                name: "Kali", source: .iso, distro: "kali", filePath: "/k.iso", username: "x",
                password: "y", cpus: 2, memoryMib: 4096, diskGib: 64, engine: .native))
        #expect(r.isoPath == "/k.iso")
        #expect(r.linux?.imagePath == nil && r.linux?.username == nil && r.linux?.password == nil)
        // Jamais d'identifiants dans une requête invalide.
        #expect(
            LinuxCreation.request(
                name: "K", source: .cloudImage, distro: "kali", filePath: nil, username: "louis",
                password: "x", cpus: 1, memoryMib: 1024, diskGib: 8, engine: .auto) == nil)
    }

    @Test func langueFuseauClavierDuMacParDefaut() throws {
        let cloud = try #require(
            LinuxCreation.request(
                name: "U", source: .cloudImage, distro: "ubuntu", filePath: "/c.img",
                username: "louis", password: "mdp", cpus: 2, memoryMib: 4096, diskGib: 64,
                engine: .auto))
        #expect(cloud.linux?.noRegional == false, "réglages du Mac repris par défaut")
        let off = try #require(
            LinuxCreation.request(
                name: "U", source: .cloudImage, distro: "ubuntu", filePath: "/c.img",
                username: "louis", password: "mdp", cpus: 2, memoryMib: 4096, diskGib: 64,
                engine: .auto, macRegional: false))
        #expect(off.linux?.noRegional == true)
        // Une ISO n'a pas de cloud-init : rien à régler.
        let iso = try #require(
            LinuxCreation.request(
                name: "K", source: .iso, distro: "kali", filePath: "/k.iso", username: "x",
                password: "y", cpus: 2, memoryMib: 4096, diskGib: 64, engine: .native))
        #expect(iso.linux?.noRegional == true)
    }
}
