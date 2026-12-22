import Testing

@testable import FerrovisorKit

@Suite struct DisplaySettingsLogicTests {
    @Test func listeCourantePlusEcransDuMacSansDoublon() {
        let common = commonResolutions().map {
            PixelSize(width: Int($0.width), height: Int($0.height))
        }
        #expect(common.count == 11)
        #expect(common.contains(PixelSize(width: 1360, height: 768)), "1366 est ramené à 1360")
        // Un écran de MacBook (3024×1964) s'ajoute ; 1920×1080 déjà présent n'est pas doublé.
        let list = DisplaySettingsLogic.presets(
            common: common,
            macScreens: [
                PixelSize(width: 3024, height: 1964), PixelSize(width: 1920, height: 1080),
                PixelSize(width: 20000, height: 20000),
            ])
        #expect(list.filter { $0 == PixelSize(width: 1920, height: 1080) }.count == 1)
        #expect(list.contains(PixelSize(width: 3024, height: 1964)))
        #expect(!list.contains(PixelSize(width: 20000, height: 20000)), "hors bornes écarté")
        #expect(list.count == 12)
        let areas = list.map { $0.width * $0.height }
        #expect(areas == areas.sorted())
    }

    @Test func saisiePersonnaliseeBornee() {
        #expect(
            DisplaySettingsLogic.parseCustom(width: " 1366 ", height: "768")
                == .success(PixelSize(width: 1360, height: 768)))
        #expect(
            DisplaySettingsLogic.parseCustom(width: "1920", height: "1200")
                == .success(PixelSize(width: 1920, height: 1200)))
        #expect(
            DisplaySettingsLogic.parseCustom(width: "abc", height: "768")
                == .failure(.notANumber))
        #expect(DisplaySettingsLogic.parseCustom(width: "", height: "") == .failure(.notANumber))
        #expect(DisplaySettingsLogic.parseCustom(width: "-5", height: "10") == .failure(.notANumber))
        for (w, h) in [("320", "200"), ("800", "479"), ("5200", "1000"), ("5120", "2880")] {
            guard case .failure(.rejected(let m)) = DisplaySettingsLogic.parseCustom(width: w, height: h)
            else {
                Issue.record("\(w)x\(h) aurait dû être refusée")
                continue
            }
            #expect(!m.isEmpty)
        }
    }

    @Test func cibleDepuisLaConfiguration() {
        let t = DisplaySettingsLogic.target(fixedWidth: 1920, fixedHeight: 1080, scalePercent: 150)
        #expect(t == .init(fixedSize: PixelSize(width: 1920, height: 1080), scalePercent: 150))
        // Ancienne configuration : ni résolution ni échelle.
        #expect(
            DisplaySettingsLogic.target(fixedWidth: nil, fixedHeight: nil, scalePercent: nil)
                == .init(fixedSize: nil, scalePercent: nil))
        #expect(
            DisplaySettingsLogic.target(fixedWidth: 1920, fixedHeight: nil, scalePercent: nil)
                .fixedSize == nil)
    }

    @Test func changementEnvoyeAuCoeur() {
        let c = DisplaySettingsLogic.change(
            resize: .fixed, size: PixelSize(width: 1280, height: 800), scalePercent: 125)
        #expect(c.resize == .fixed && c.width == 1280 && c.height == 800)
        #expect(c.scalePercent == 125 && !c.autoScale && c.retina == nil)
        let auto = DisplaySettingsLogic.change(scalePercent: 150, autoScale: true)
        #expect(auto.scalePercent == nil && auto.autoScale)
        #expect(DisplaySettingsLogic.change(retina: false).retina == false)
    }

    @Test func resumeEtNotes() {
        let s = PixelSize(width: 1920, height: 1080)
        #expect(
            DisplayGeometry.summary(
                size: s, auto: false, retina: true, fixedSize: s, scalePercent: 150)
                == "1920×1080 (résolution fixe 1920×1080, échelle 150 %)")
        #expect(
            DisplayGeometry.summary(size: nil, auto: true, retina: true, scalePercent: 200)
                == "Retina, ajusté à la fenêtre, échelle 200 %")
        #expect(
            DisplayGeometry.effectiveScalePercent(
                override: 125, auto: true, retina: true, backingScale: 2) == 125)
        #expect(
            DisplayGeometry.effectiveScalePercent(
                override: nil, auto: true, retina: true, backingScale: 2) == 200)
        #expect(
            DisplaySettingsLogic.note(fixed: true, running: false, gpu3d: false, isLinux: false)
                .contains("EDID"))
        #expect(
            DisplaySettingsLogic.note(fixed: true, running: true, gpu3d: true, isLinux: false)
                .contains("1024×768"))
        #expect(
            !DisplaySettingsLogic.note(fixed: false, running: true, gpu3d: true, isLinux: true)
                .contains("1024"))
        #expect(DisplaySettingsLogic.scaleLabel(nil) == "Automatique")
        #expect(DisplaySettingsLogic.scaleLabel(150) == "150 %")
    }
}
