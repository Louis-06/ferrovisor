//! Alimentation de la VM Windows : écran toujours allumé (comme Parallels).
//!
//! Windows éteint l'écran après 5 minutes sans entrée (plan « Utilisation normale » : 300 s sur
//! secteur, 180 s sur batterie). Le pilote d'affichage coupe alors la sortie : image noire dans la
//! fenêtre de l'app, changements de résolution sans effet, premier appui ACPI absorbé. Le service
//! (LocalSystem) règle donc au démarrage, une fois, « Éteindre l'affichage » et la mise en veille sur
//! « jamais » (`powercfg`, voir `logic::power_commands`). Réglage persistant du Windows invité,
//! rejoué à chaque démarrage du service (idempotent) ; valable pour tout moteur.
//!
//! De même, un arrêt brutal ne doit pas mener à la récupération de Windows (voir `logic::BOOT_COMMAND`).

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use crate::logic::{power_commands, BOOT_COMMAND};
use crate::win::log;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Lance les réglages dans un fil dédié (quelques secondes au plus, sans bloquer le service).
pub fn keep_display_on() {
    let _ = std::thread::Builder::new()
        .name("fv-power".into())
        .spawn(apply);
}

fn apply() {
    let powercfg = power_commands();
    let ok = powercfg.iter().filter(|a| run("powercfg.exe", a)).count();
    if ok == powercfg.len() {
        log(
            "INFO",
            "alimentation : écran et veille réglés sur « jamais »",
        );
    }
    run("bcdedit.exe", &BOOT_COMMAND);
}

fn run(program: &str, args: &[&str]) -> bool {
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    let error = match status {
        Ok(s) if s.success() => return true,
        Ok(s) => format!("code {:?}", s.code()),
        Err(e) => e.to_string(),
    };
    log("WARN", &format!("{program} {} : {error}", args.join(" ")));
    false
}
