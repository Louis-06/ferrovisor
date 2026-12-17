import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct FileTransferFlowTests {
    @Test func alerteDEchecDExport() {
        let a = FileTransferFlow.failureAlert(message: "copie de « a.txt » impossible (code Windows 87)")
        #expect(a?.title == "Impossible de copier les fichiers depuis Windows")
        #expect(a?.text.contains("code Windows 87") == true)
        #expect(FileTransferFlow.failureAlert(message: "annulé") == nil)
        #expect(FileTransferFlow.failureAlert(message: "  ")?.text.contains("aucune explication") == true)
    }

    @Test func tailleLisible() {
        #expect(FileTransferFlow.sizeText(0) == "0 octets")
        #expect(FileTransferFlow.sizeText(999) == "999 octets")
        #expect(FileTransferFlow.sizeText(1500) == "1,5 Ko")
        #expect(FileTransferFlow.sizeText(40_000_000) == "40 Mo")
        #expect(FileTransferFlow.sizeText(2_300_000_000) == "2,3 Go")
        #expect(FileTransferFlow.sizeText(5_000_000_000_000) == "5,0 To")
    }

    @Test func progression() {
        #expect(FileTransferFlow.progressText(done: 12_000_000, total: 40_000_000) == "12 Mo sur 40 Mo (30 %)")
        #expect(FileTransferFlow.progressText(done: 50, total: 0) == "50 octets")
        // Jamais plus de 100 %.
        #expect(FileTransferFlow.progressText(done: 90, total: 10).hasSuffix("(100 %)"))
        #expect(FileTransferFlow.fraction(done: 5, total: 10) == 0.5)
        #expect(FileTransferFlow.fraction(done: 5, total: 0) == nil)
        #expect(FileTransferFlow.fraction(done: 50, total: 10) == 1)
    }

    @Test func copieAnticipeeSousLeSeuil() {
        #expect(FileTransferFlow.shouldPrecopy(totalSize: 0))
        #expect(FileTransferFlow.shouldPrecopy(totalSize: 256 * 1024 * 1024 - 1))
        #expect(!FileTransferFlow.shouldPrecopy(totalSize: 256 * 1024 * 1024))
        #expect(!FileTransferFlow.shouldPrecopy(totalSize: 10_000_000_000))
    }

    @Test func typesDeFichiers() {
        #expect(FileTransferFlow.fileType(name: "Dossier", isDir: true) == "public.folder")
        #expect(FileTransferFlow.fileType(name: "note.txt", isDir: false) == "public.plain-text")
        #expect(FileTransferFlow.fileType(name: "photo.JPG", isDir: false) == "public.jpeg")
        #expect(FileTransferFlow.fileType(name: "sans-extension", isDir: false) == "public.data")
        #expect(FileTransferFlow.fileType(name: "inconnu.zzqq9", isDir: false).hasPrefix("dyn."))
    }

    @Test func titresDeProgression() {
        #expect(FileTransferFlow.progressTitle(count: 1).contains("un élément"))
        #expect(FileTransferFlow.progressTitle(count: 3).contains("3 éléments"))
    }

    @Test func exportAttenduParUnAutreFil() async {
        let job = ExportJob(id: "ab")
        #expect(job.wait(timeout: 0.05, pumpRunLoop: false) == nil)
        Task.detached {
            try? await Task.sleep(for: .milliseconds(50))
            job.update(done: 5, total: 10)
            job.complete(ExportOutcome(ok: true, message: "", items: ["a.txt"]))
        }
        let r = job.wait(timeout: 5, pumpRunLoop: false)
        #expect(r == ExportOutcome(ok: true, message: "", items: ["a.txt"]))
        #expect(job.progress == (5, 10))
        // Un second résultat ne remplace pas le premier ; la progression n'avance plus après la fin.
        job.complete(.failure("tard"))
        job.update(done: 9, total: 10)
        #expect(job.outcome?.ok == true)
        #expect(job.progress == (5, 10))
    }

    @MainActor @Test func attenteSurLeFilPrincipalSansBloquerLaBoucle() async {
        let job = ExportJob(id: "main")
        var ticks = 0
        let timer = Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in ticks += 1 }
        // Le minuteur de la boucle principale doit se déclencher pendant l'attente. Au moins un
        // déclenchement suffit à prouver que la boucle tourne : en exiger plusieurs était fragile,
        // macOS regroupant les minuteurs quand la machine est chargée (tests en parallèle).
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.2) {
            job.complete(ExportOutcome(ok: true, message: "", items: []))
        }
        let r = job.wait(timeout: 5, pumpRunLoop: true)
        timer.invalidate()
        #expect(r?.ok == true)
        #expect(ticks >= 1, "la boucle d'événements doit tourner pendant l'attente")
        // Délai dépassé : nil, sans rester bloqué.
        #expect(ExportJob(id: "x").wait(timeout: 0.05, pumpRunLoop: true) == nil)
    }

    @Test func evenementsArrivesAvantLEnregistrement() {
        let reg = ExportRegistry()
        reg.progress(id: "x", done: 1, total: 4)
        reg.complete(id: "x", ExportOutcome(ok: true, message: "m", items: ["a"]))
        let job = ExportJob(id: "x")
        reg.register(job)
        #expect(job.outcome == ExportOutcome(ok: true, message: "m", items: ["a"]))
        // Enregistré avant : acheminé directement.
        let job2 = ExportJob(id: "y")
        reg.register(job2)
        reg.progress(id: "y", done: 2, total: 4)
        #expect(job2.progress == (2, 4))
        reg.complete(id: "y", .failure("annulé"))
        #expect(job2.outcome == .failure("annulé"))
        reg.remove(id: "y")
        // Événement d'un export inconnu : gardé, sans effet sur les autres.
        reg.complete(id: "z", .failure("?"))
        #expect(job2.outcome == .failure("annulé"))
    }

    @Test func toutTerminerALaDeconnexion() {
        let reg = ExportRegistry()
        let a = ExportJob(id: "a"), b = ExportJob(id: "b")
        reg.register(a)
        reg.register(b)
        b.complete(ExportOutcome(ok: true, message: "", items: []))
        reg.failAll("agent déconnecté")
        #expect(a.outcome == .failure("agent déconnecté"))
        #expect(b.outcome?.ok == true)
    }

    @Test func gestionnaireDeProgressionRejoue() {
        let job = ExportJob(id: "p")
        job.update(done: 3, total: 9)
        final class Box: @unchecked Sendable { var seen: [(UInt64, UInt64)] = [] }
        let box = Box()
        job.setProgressHandler { d, t in box.seen.append((d, t)) }
        job.update(done: 6, total: 9)
        #expect(box.seen.map(\.0) == [3, 6])
    }
}

@Suite struct DragOutStateTests {
    @Test func sondeUniqueALaSortie() {
        var s = DragOutState()
        // Bouton non enfoncé : jamais de sonde.
        do { let r = s.mouseDragged(inside: false); #expect(!r) }
        s.mouseDown()
        do { let r = s.mouseDragged(inside: true); #expect(!r) }
        do { let r = s.mouseDragged(inside: false); #expect(r) }
        s.probeSent(seq: 1)
        // Pas de seconde sonde tant que la première est sans réponse, ni pendant la même sortie.
        do { let r = s.mouseDragged(inside: false); #expect(!r) }
        do { let r = s.answered(seq: 1, hasFiles: false); #expect(r == .ignore) }
        do { let r = s.mouseDragged(inside: false); #expect(!r) }
        // Rentrée dans la vue puis nouvelle sortie : nouvelle sonde.
        do { let r = s.mouseDragged(inside: true); #expect(!r) }
        do { let r = s.mouseDragged(inside: false); #expect(r) }
    }

    @Test func reponseAvecFichiersDemarreLaSession() {
        var s = DragOutState()
        s.mouseDown()
        _ = s.mouseDragged(inside: false)
        s.probeSent(seq: 7)
        do { let r = s.answered(seq: 8, hasFiles: true); #expect(r == .ignore) }  // séquence périmée
        #expect(s.probing == 7)
        do { let r = s.answered(seq: 7, hasFiles: true); #expect(r == .beginSession) }
        s.sessionStarted()
        #expect(!s.pressed && s.probing == nil)
    }

    @Test func boutonRelacheAvantLaReponse() {
        var s = DragOutState()
        s.mouseDown()
        _ = s.mouseDragged(inside: false)
        s.probeSent(seq: 3)
        // Relâché : la sonde en attente est à annuler (DragFinish non déposé).
        do { let r = s.mouseUp(); #expect(r == 3) }
        // La réponse tardive est ignorée.
        do { let r = s.answered(seq: 3, hasFiles: true); #expect(r == .ignore) }
        // Relâchement sans sonde : rien à annuler.
        s.mouseDown()
        do { let r = s.mouseUp(); #expect(r == nil) }
    }

    @Test func reponseApresRelachementIgnoree() {
        var s = DragOutState()
        s.mouseDown()
        _ = s.mouseDragged(inside: false)
        s.probeSent(seq: 4)
        // L'état « bouton enfoncé » est faux (mouseUp manqué) : pas de session.
        _ = s.mouseUp()
        s.mouseDown()
        do { let r = s.answered(seq: 4, hasFiles: true); #expect(r == .ignore) }
    }
}
