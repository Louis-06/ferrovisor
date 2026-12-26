//! `cargo xtask` : construction de Ferrovisor en Rust (étape 19d du plan « Rust maximum »).
//!
//! Remplace l'orchestration shell de `scripts/build-app.sh`, `build-vmm.sh`, `build-guest.sh`,
//! `build-guest-linux.sh` et `build-net-helper.sh` (qui appellent désormais `cargo xtask …`).
//! Restent des appels de programmes : `cargo`, `swift build`, `uniffi-bindgen`, `codesign`
//! (outils de construction ou d'Apple), `rustup target list`. Les contrôles ELF, PE et Mach-O
//! passent par la crate `object`.

mod app;
mod appcheck;
mod bench3d;
mod checks;
mod dmg;
mod gpudriver;
mod guest;
mod i18n;
mod licenses;
mod nethelper;
mod tpm;
mod trial;
mod util;
mod verify;
mod vmm;

use std::process::ExitCode;

const USAGE: &str = "usage : cargo xtask <commande>

  app                       construit l'app (FV_APP_OUT : autre dossier de sortie, FV_APP_3D : pile 3D,
                            FV_APP_FIRMWARE : firmware de production)
  dmg                       construit l'app complète dans dist/ puis Ferrovisor-<version>-arm64.dmg
                            (hdiutil), affiche sa taille et son SHA-256 ; `dmg --no-build` : à partir de
                            l'app déjà présente dans dist/
  vmm [--install]           construit et signe fv-vmm (CARGO_PROFILE=debug|release) ; --install le copie
                            dans ~/.ferrovisor/bin
  tpm [--install] [--with-swtpm]
                            construit fv-tpmd (TPM en Rust ; libtpms + OpenSSL statiques, sources
                            épinglées) dans ~/.ferrovisor/build-tpm ; --install le copie dans
                            ~/.ferrovisor/bin ; --with-swtpm construit aussi l'ancien swtpm
  guest-win                 agent invité Windows ARM64 (FV_LLVM_MINGW : racine de llvm-mingw)
  guest-linux               agent invité Linux (statique AArch64/musl)
  gpu-driver ARCHIVE        range le pilote 3D Windows signé par Microsoft (archive publiée par UTM, empreintes
                            épinglées) dans target/guest/viogpu3d-arm64
  net-helper                assistant réseau privilégié et son installateur (signature ad hoc)
  verify [APP]              contrôle les artefacts déjà construits (ELF, PE, Mach-O, signatures) et
                            l'app empaquetée (APP, sinon dist/dmg.noindex/Ferrovisor.app si elle existe)
  bench-3d VM [--runs N] [--accept] [--keep]   mesure la 3D dans un clone de la VM Windows et compare à la référence
  trial [--accept] VM…      essai complet avant une version : clone chaque VM de base, la démarre, ouvre une
                            fenêtre, compare l'écran, suspend, reprend, arrête et supprime le clone
                            (--accept : les écrans obtenus deviennent la référence)
  i18n [CRATE]              textes de l'app sans traduction anglaise (échoue s'il en manque)
  manifest DOSSIER          liste fichiers, droits et SHA-256 d'une app (comparaison de constructions)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let r = match args.first().map(String::as_str) {
        Some("app") => app::run(&rest),
        Some("vmm") => vmm::run(&rest),
        Some("tpm") => tpm::run(&rest),
        Some("guest-win") => guest::windows(),
        Some("guest-linux") => guest::linux(),
        Some("gpu-driver") => gpudriver::run(&rest),
        Some("net-helper") => nethelper::run(),
        Some("dmg") => dmg::run(&rest),
        Some("verify") => verify::run(&rest),
        Some("trial") => trial::run(&rest),
        Some("bench-3d") => bench3d::run(&rest),
        Some("i18n") => i18n::run(&rest),
        Some("manifest") => app::manifest_cmd(&rest),
        Some("help" | "--help" | "-h") | None => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(o) => Err(format!("commande inconnue : {o}\n\n{USAGE}")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask : {e}");
            ExitCode::FAILURE
        }
    }
}
