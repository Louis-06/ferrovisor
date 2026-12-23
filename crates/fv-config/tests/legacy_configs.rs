//! Étape 17h (D5) : les anciennes configurations restent lisibles. Les fixtures sont au format
//! réel des VM de l'ancien moteur : aucun champ `backend`, `usb` complet, `frontend` à
//! `qemu_window`. Une telle VM est de l'ancien moteur : ni démarrée, ni basculée sur le natif par erreur.

use fv_config::{
    convert_command, legacy_start_refusal, BackendKind, DisplayFrontend, GpuMode, VmBundle,
    VmConfig,
};

const WINDOWS: &str = include_str!("fixtures/qemu-windows-usb-fenetre.json");
const LINUX_VIEUX: &str = include_str!("fixtures/qemu-linux-minimal-phase-5.json");

fn bundle_avec(json: &str) -> (tempfile::TempDir, VmBundle) {
    let d = tempfile::tempdir().unwrap();
    let b = VmBundle::at(d.path().join("vm.fvm"));
    std::fs::create_dir_all(b.root()).unwrap();
    std::fs::write(b.config_path(), json).unwrap();
    (d, b)
}

#[test]
fn les_fixtures_n_ont_pas_de_champ_backend() {
    for j in [WINDOWS, LINUX_VIEUX] {
        let v: serde_json::Value = serde_json::from_str(j).unwrap();
        assert!(v.get("backend").is_none());
    }
}

#[test]
fn config_windows_de_l_ancien_moteur_se_charge() {
    let (_d, b) = bundle_avec(WINDOWS);
    let c = b.load().unwrap();
    // Le défaut des anciennes configurations ne bascule jamais sur le natif.
    assert_eq!(c.backend, BackendKind::Qemu);
    assert_eq!(BackendKind::default(), BackendKind::Qemu);
    assert_eq!(BackendKind::Qemu.label(), "ancien moteur");
    // `qemu_window` est lu comme `app`.
    assert_eq!(c.display.frontend, DisplayFrontend::App);
    assert_eq!(c.display.gpu, GpuMode::Virgl);
    assert!(c.display.gpu_driver_installed);
    // USB : champ lu en entier, plus utilisé.
    assert_eq!(c.usb.ports, 8);
    assert!(c.usb.redir);
    assert_eq!(c.usb.rules.len(), 1);
    assert_eq!(
        (c.usb.rules[0].vendor_id, c.usb.rules[0].product_id),
        (4660, 43981)
    );
    assert!(c.tools_media && c.firmware.ferrovisor && !c.firmware.secure_boot);
    assert_eq!(c.sharing.folders.len(), 1);
}

#[test]
fn config_minimale_de_phase_5_se_charge() {
    let (_d, b) = bundle_avec(LINUX_VIEUX);
    let c = b.load().unwrap();
    assert_eq!(c.backend, BackendKind::Qemu);
    assert_eq!(c.display.frontend, DisplayFrontend::App);
    assert_eq!((c.cpus, c.memory_mib), (2, 2048));
}

#[test]
fn reecriture_ne_perd_aucune_donnee_ni_ne_change_de_moteur() {
    for j in [WINDOWS, LINUX_VIEUX] {
        let (_d, b) = bundle_avec(j);
        let c = b.load().unwrap();
        b.save(&c).unwrap();
        let recharge = b.load().unwrap();
        assert_eq!(recharge, c);
        assert_eq!(
            recharge.backend,
            BackendKind::Qemu,
            "toujours l'ancien moteur"
        );
        // Le moteur est écrit explicitement (jamais « native » par défaut) ; `qemu_window` devient `app`.
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(b.config_path()).unwrap()).unwrap();
        assert_eq!(v["backend"], "qemu");
        assert_eq!(v["display"]["frontend"], "app");
    }
    // Les règles USB survivent à la réécriture.
    let (_d, b) = bundle_avec(WINDOWS);
    b.save(&b.load().unwrap()).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(b.config_path()).unwrap()).unwrap();
    assert_eq!(v["usb"]["rules"][0]["vendor_id"], 4660);
    assert_eq!(v["usb"]["redir"], true);
    assert_eq!(v["usb"]["ports"], 8);
}

#[test]
fn valeurs_heritees_seules_et_valeurs_inconnues() {
    let c: VmConfig = serde_json::from_str(WINDOWS).unwrap();
    assert_eq!(c.backend, BackendKind::Qemu);
    // Le moteur natif écrit sous le nom « native » ; « qemu » se lit toujours.
    assert_eq!(BackendKind::parse("qemu"), Some(BackendKind::Qemu));
    assert_eq!(BackendKind::parse("native"), Some(BackendKind::Native));
    assert_eq!(BackendKind::NEW_VM_DEFAULT, BackendKind::Native);
    // Une valeur d'affichage inconnue reste une erreur (pas de repli silencieux).
    let mauvais = WINDOWS.replace("qemu_window", "fenetre_inconnue");
    assert!(serde_json::from_str::<VmConfig>(&mauvais).is_err());
}

#[test]
fn refus_de_demarrage_avec_la_version_qui_convertit() {
    let m = legacy_start_refusal("ancienne-win");
    assert!(m.contains("ancien moteur"), "{m}");
    assert!(m.contains("1.0.0-alpha.1"), "{m}");
    assert!(
        m.contains("fvctl convert-backend ancienne-win --to native"),
        "{m}"
    );
    // Les noms avec espaces sont protégés pour le shell.
    assert_eq!(
        convert_command("Ma VM"),
        "fvctl convert-backend 'Ma VM' --to native"
    );
    assert_eq!(
        convert_command("l'été"),
        "fvctl convert-backend 'l'\\''été' --to native"
    );
}
