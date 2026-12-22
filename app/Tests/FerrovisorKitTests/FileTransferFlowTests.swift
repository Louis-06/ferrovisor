import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct FileTransferFlowTests {
    @Test func typesDeFichiers() {
        #expect(FileTransferFlow.fileType(name: "Dossier", isDir: true) == "public.folder")
        #expect(FileTransferFlow.fileType(name: "note.txt", isDir: false) == "public.plain-text")
        #expect(FileTransferFlow.fileType(name: "photo.JPG", isDir: false) == "public.jpeg")
        #expect(FileTransferFlow.fileType(name: "sans-extension", isDir: false) == "public.data")
        #expect(FileTransferFlow.fileType(name: "inconnu.zzqq9", isDir: false).hasPrefix("dyn."))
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
