//! `cargo xtask dmg` : construit l'app complète puis l'image disque `Ferrovisor-<version>-arm64.dmg`
//! (outil d'Apple `hdiutil`, sans droits d'administrateur). Sortie dans `dist/` (ignoré par git).

use std::fs;
use std::path::Path;

use crate::util::*;

/// Contenu du fichier LISEZ-MOI.txt de l'image disque (`{version}` est remplacé).
const READ_ME: &str = "Ferrovisor {version} (arm64, macOS 15 ou plus récent)
=====================================================

Ferrovisor est un hyperviseur open source pour Mac Apple Silicon : machines virtuelles Windows 11 ARM
et Linux, sans QEMU. Cette version est une préversion (alpha), signée « ad hoc » : elle n'est pas
notariée par Apple.

1. Installation
---------------
Glissez Ferrovisor.app sur le dossier Applications de cette image disque, puis éjectez l'image.
L'app est autonome : le moteur (fv-vmm), le TPM, le serveur de dossiers partagés, le démon réseau,
le firmware de démarrage (UEFI avec Secure Boot), la pile 3D, les agents invités et le pilote 3D de
Windows sont dans l'app. Rien d'autre n'est à installer.

2. Premier lancement (app non notariée)
---------------------------------------
macOS peut refuser d'ouvrir l'app en double-cliquant. Dans ce cas, après ce premier essai :
Réglages Système > Confidentialité et sécurité > « Ouvrir quand même » (en bas de la page).
Ne le faites que pour une copie téléchargée depuis la page officielle du projet.

Au démarrage, l'app vérifie son environnement (comme la commande « fvctl doctor ») : un bandeau jaune
« Outils manquants » apparaît s'il manque quelque chose. Les téléchargements (ISO virtio-win, images
Linux) ne se font jamais tout seuls : l'app annonce la taille et l'origine, et attend votre accord.

3. Assistant réseau (facultatif)
--------------------------------
Le réseau « NAT » fonctionne sans rien installer. Le pont réseau et le mode « hôte seul » demandent un
petit service privilégié. Il ne s'installe que sur demande, depuis la fenêtre Réseaux de l'app
(bouton « Installer l'assistant réseau… »), ou en ligne de commande : la commande à copier s'affiche,
vous la lancez vous-même dans un Terminal (elle utilise sudo) :
  /Applications/Ferrovisor.app/Contents/MacOS/fvctl net-helper install-command
Retrait : fvctl net-helper uninstall-command (même principe).

4. Outil en ligne de commande fvctl (facultatif)
------------------------------------------------
fvctl est dans l'app. Pour l'utiliser simplement depuis un Terminal, créez un lien :
  sudo mkdir -p /usr/local/bin
  sudo ln -sf /Applications/Ferrovisor.app/Contents/MacOS/fvctl /usr/local/bin/fvctl
(sans sudo : mkdir -p ~/.local/bin && ln -sf /Applications/Ferrovisor.app/Contents/MacOS/fvctl ~/.local/bin/fvctl,
puis ajoutez ~/.local/bin au PATH.) Essai : fvctl doctor

5. Où sont mes machines virtuelles ?
------------------------------------
~/Library/Application Support/Ferrovisor/VMs (un dossier .fvm par machine) ; images téléchargées dans
~/Library/Application Support/Ferrovisor/cache. Mettre l'app à la corbeille ne les supprime pas.

6. Désinstallation
------------------
  1. Quittez Ferrovisor et arrêtez les VM.
  2. Si vous aviez installé l'assistant réseau : fvctl net-helper uninstall-command (puis lancez la
     commande affichée).
  3. Supprimez /Applications/Ferrovisor.app et, si vous l'avez créé, le lien /usr/local/bin/fvctl.
  4. Facultatif et définitif : supprimez ~/Library/Application Support/Ferrovisor (toutes vos VM !).

Licence Apache-2.0. Code source et signalement de problèmes : dépôt GitHub du projet Ferrovisor.
";

/// Le même en anglais, plus court (READ ME.txt).
const READ_ME_EN: &str = "Ferrovisor {version} (arm64, macOS 15 or later)
================================================

Ferrovisor runs Windows 11 ARM and arm64 Linux virtual machines on Apple Silicon Macs. This is an alpha
version: expect bugs and back up anything important. It has only been tested on an M5 Mac with macOS 27.

1. Install
----------
Drag Ferrovisor.app to the Applications folder of this disk image, then eject the image. Nothing else is
needed. You provide the Windows ISO and license yourself.

2. First launch
---------------
The app is not notarized by Apple, so macOS blocks the first launch. After that first attempt, open
System Settings > Privacy & Security, scroll down and click \"Open Anyway\". Only do this for a copy
downloaded from the official project page.

3. Network helper (optional)
----------------------------
Standard networking works without it. Bridged and host-only networks need a small privileged service,
installed only at your request from the Networks window, with your administrator password.

4. Uninstall
------------
Uninstall the network helper from the Networks window if you installed it, then move Ferrovisor.app to the
Trash. Your virtual machines stay in ~/Library/Application Support/Ferrovisor: delete that folder only if
you no longer need them.

Project page, licenses and bug reports: https://github.com/Louis-06/ferrovisor
";

/// Texte du LISEZ-MOI pour une version.
pub fn read_me(version: &str) -> String {
    READ_ME.replace("{version}", version)
}

fn human_size(n: u64) -> String {
    format!("{:.1} Mio ({n} octets)", n as f64 / 1_048_576.0)
}

pub fn run(args: &[&str]) -> Res<()> {
    let mut build = true;
    for a in args {
        match *a {
            "--no-build" => build = false,
            o => return Err(format!("option inconnue : {o}")),
        }
    }
    let r = root();
    let version = crate::app::workspace_version()?;
    // `.noindex` : Spotlight ignore ce dossier, la copie de travail n'apparaît pas à côté de l'app installée.
    let stage = r.join("dist/dmg.noindex");
    let app = stage.join("Ferrovisor.app");
    if build {
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(&stage).map_err(ctx("création de dist/dmg.noindex"))?;
        crate::app::build(true, &app)?;
    } else if !app.is_dir() {
        return Err(format!(
            "{} absente : lancer d'abord `cargo xtask dmg`",
            app.display()
        ));
    }

    println!("==> Contrôle de l'app");
    let mut failures = Vec::new();
    crate::verify::step(
        "signature de l'app (codesign --verify --deep --strict)",
        if quiet_ok(
            command("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&app),
        ) {
            Ok("valide".into())
        } else {
            Err("signature invalide".to_string())
        },
        &mut failures,
    );
    crate::appcheck::audit(&app, &mut failures);
    if !failures.is_empty() {
        return Err(format!("app non conforme : {}", failures.join(", ")));
    }

    println!("==> Image disque");
    let text = read_me(&version);
    if text.contains("/Users/") {
        return Err("LISEZ-MOI : chemin personnel".into());
    }
    fs::write(stage.join("LISEZ-MOI.txt"), text).map_err(ctx("écriture de LISEZ-MOI.txt"))?;
    fs::write(
        stage.join("READ ME.txt"),
        READ_ME_EN.replace("{version}", &version),
    )
    .map_err(ctx("écriture de READ ME.txt"))?;
    let link = stage.join("Applications");
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink("/Applications", &link).map_err(ctx("lien Applications"))?;

    let name = format!("Ferrovisor-{version}-arm64.dmg");
    let out = r.join("dist").join(&name);
    let _ = fs::remove_file(&out);
    run_hdiutil(&stage, &out, &version)?;
    let size = file_size(&out)?;
    let sha = sha256_file(&out)?;
    fs::write(
        r.join("dist").join(format!("{name}.sha256")),
        format!("{sha}  {name}\n"),
    )
    .map_err(ctx("écriture du fichier SHA-256"))?;
    println!("Image disque prête : {}", out.display());
    println!("Taille  : {}", human_size(size));
    println!("SHA-256 : {sha}");
    Ok(())
}

/// Taille (Mio) du volume temporaire : tailles logiques des fichiers (le firmware est creux) avec
/// une marge. Sans elle, `hdiutil` estime trop juste et manque de place.
fn volume_megabytes(stage: &Path) -> Res<u64> {
    let mut total = 0u64;
    for f in list_files(stage)? {
        total += fs::symlink_metadata(stage.join(f))
            .map_err(ctx("taille d'un fichier"))?
            .len();
    }
    Ok(total / 1_048_576 * 12 / 10 + 64)
}

fn run_hdiutil(stage: &Path, out: &Path, version: &str) -> Res<()> {
    let mb = volume_megabytes(stage)?;
    crate::util::run(
        command("/usr/bin/hdiutil")
            .args(["create", "-volname"])
            .arg(format!("Ferrovisor {version}"))
            .arg("-srcfolder")
            .arg(stage)
            .arg("-megabytes")
            .arg(mb.to_string())
            .args([
                "-fs",
                "HFS+",
                "-format",
                "UDZO",
                "-imagekey",
                "zlib-level=9",
                "-ov",
            ])
            .arg(out),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_lisez_moi_porte_la_version_et_aucun_chemin_personnel() {
        assert!(!READ_ME_EN.contains("/Users/") && READ_ME_EN.contains("Open Anyway"));
        let t = read_me("1.0.0-alpha.1");
        assert!(t.starts_with("Ferrovisor 1.0.0-alpha.1"));
        assert!(!t.contains("{version}") && !t.contains("/Users/"));
        for mot in [
            "ouvrir quand même",
            "fvctl",
            "Désinstallation",
            "assistant réseau",
        ] {
            assert!(t.to_lowercase().contains(&mot.to_lowercase()), "{mot}");
        }
    }
}
