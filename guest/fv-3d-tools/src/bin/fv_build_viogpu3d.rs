//! Construction du pilote viogpu3d dans l'invité Windows 11 ARM64 (étape 19j ; remplace
//! `guest-build-viogpu3d.ps1` et `guest-patch-viogpu3d-hostpage.ps1`). Lancé par
//! `scripts/build-viogpu3d.sh` avec `fvctl agent … exec`, jamais installé ni lancé en service.
//!
//! Ce qui est fait ici, en Rust : choix de l'architecture (`FV_ARCH`, `arm64` par défaut), dossier
//! `C:\fvbuild`, fichier `config.psd1`, `git config`, **correctif page hôte de 16 Kio** (module
//! `hostpage`), copie du journal, ligne finale `EXIT=<code>` attendue par le script de l'hôte.
//! Ce qui reste un appel d'outil Microsoft : la création du certificat de test autosigné
//! (`New-SelfSignedCertificate`, `Export-PfxCertificate`) et la recette `build.ps1` du dépôt
//! utmapp/build-viogpu3d (MSVC, WDK, signtool), exécutée par `powershell.exe`.

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("fv_build_viogpu3d ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::io::{Read, Write};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    const TRAVAIL: &str = r"C:\fvbuild";
    const RECETTE: &str = r"C:\fvsrc\build-viogpu3d";
    const SOURCES_KMD: &str = r"C:\fvsrc\viogpu-wddm";
    const SOURCES_UMD: &str = r"C:\fvsrc\mesa";
    /// Mot de passe du fichier .pfx de test (certificat jetable, voir `docs/phase-7a.md`).
    const MOT_DE_PASSE_PFX: &str = "fv-test-only";
    const SUJET: &str = "CN=Ferrovisor Test Signing (phase 7a)";
    const CHEMINS_OUTILS: &str =
        r"C:\Program Files\Git\cmd;C:\Program Files\Python312;C:\Program Files\Python312\Scripts;";

    pub fn run() -> i32 {
        let code = match construire() {
            Ok(c) => c,
            Err(e) => {
                println!("ERREUR : {e}");
                1
            }
        };
        println!("EXIT={code}");
        code
    }

    fn construire() -> Result<i32, String> {
        let arch = std::env::var("FV_ARCH")
            .ok()
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| "arm64".to_string());
        let travail = Path::new(TRAVAIL);
        std::fs::create_dir_all(travail).map_err(|e| format!("{TRAVAIL} : {e}"))?;
        let pfx = travail.join("fv-test-signing.pfx");
        let cer = travail.join("fv-test-signing.cer");
        std::env::set_var("VIOGPU_SIGN_PASSWORD", MOT_DE_PASSE_PFX);
        if !pfx.exists() {
            creer_certificat(&pfx, &cer)?;
        }
        let chemin = std::env::var("Path").unwrap_or_default();
        std::env::set_var("Path", format!("{CHEMINS_OUTILS}{chemin}"));
        std::env::set_current_dir(RECETTE).map_err(|e| format!("{RECETTE} : {e}"))?;
        let config = format!(
            "@{{\r\n    KmdSource = '{SOURCES_KMD}'\r\n    UmdSource = '{SOURCES_UMD}'\r\n}}\r\n"
        );
        std::fs::write("config.psd1", config).map_err(|e| format!("config.psd1 : {e}"))?;
        let git = Command::new("git")
            .args(["config", "--global", "--add", "safe.directory", "*"])
            .status()
            .map_err(|e| format!("git : {e}"))?;
        if !git.success() {
            return Err("git config a échoué".into());
        }
        // Correctif Apple Silicon : blobs et offsets alignés sur la page hôte de 16 Kio.
        fv_3d_tools::hostpage::corriger_sources(Path::new(SOURCES_KMD))
            .map_err(|e| format!("correctif page hôte : {e}"))?;
        println!("patched");
        let journal = travail.join(format!("build-{arch}.log"));
        lancer_recette(&arch, &pfx, &journal)
    }

    /// Certificat de signature de test, **généré ici** (jamais celui d'un dépôt tiers) : outils
    /// Microsoft de PowerShell, puis retrait de la clé du magasin (elle reste dans le .pfx).
    fn creer_certificat(pfx: &Path, cer: &Path) -> Result<(), String> {
        let script = format!(
            "$ErrorActionPreference='Stop'; \
             $c = New-SelfSignedCertificate -Type CodeSigningCert -Subject '{SUJET}' \
             -CertStoreLocation Cert:\\LocalMachine\\My -NotAfter (Get-Date).AddYears(5) -KeyExportPolicy Exportable; \
             $sec = ConvertTo-SecureString $env:VIOGPU_SIGN_PASSWORD -AsPlainText -Force; \
             Export-PfxCertificate -Cert $c -FilePath '{}' -Password $sec | Out-Null; \
             Export-Certificate -Cert $c -FilePath '{}' | Out-Null; \
             Remove-Item \"Cert:\\LocalMachine\\My\\$($c.Thumbprint)\"",
            pfx.display(),
            cer.display()
        );
        let s = Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .status()
            .map_err(|e| format!("powershell : {e}"))?;
        if s.success() && pfx.exists() {
            Ok(())
        } else {
            Err("création du certificat de test impossible".into())
        }
    }

    /// `build.ps1 -Target all -Arch <arch> -Sign test -CertFile <pfx>`, sortie standard et
    /// d'erreur mélangées, affichées et copiées dans le journal (comme `Tee-Object`).
    fn lancer_recette(arch: &str, pfx: &Path, journal: &Path) -> Result<i32, String> {
        let mut fils = Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                r".\build.ps1",
                "-Target",
                "all",
                "-Arch",
                arch,
                "-Sign",
                "test",
                "-CertFile",
            ])
            .arg(pfx)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("powershell : {e}"))?;
        let mut log = std::fs::File::create(journal).map_err(|e| format!("journal : {e}"))?;
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut lecteurs = Vec::new();
        if let Some(o) = fils.stdout.take() {
            lecteurs.push(pomper(o, tx.clone()));
        }
        if let Some(e) = fils.stderr.take() {
            lecteurs.push(pomper(e, tx.clone()));
        }
        drop(tx);
        let sortie = std::io::stdout();
        for bloc in rx {
            let _ = log.write_all(&bloc);
            let mut s = sortie.lock();
            let _ = s.write_all(&bloc);
            let _ = s.flush();
        }
        for l in lecteurs {
            let _ = l.join();
        }
        let statut = fils.wait().map_err(|e| format!("powershell : {e}"))?;
        Ok(statut.code().unwrap_or(1))
    }

    fn pomper<R: Read + Send + 'static>(
        mut r: R,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut tampon = [0u8; 4096];
            while let Ok(n) = r.read(&mut tampon) {
                if n == 0 || tx.send(tampon[..n].to_vec()).is_err() {
                    break;
                }
            }
        })
    }
}
