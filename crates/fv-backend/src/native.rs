//! Backend natif (phase 10) : le VMM maison `fv-vmm` sur Hypervisor.framework.
//!
//! Jalon 10a : la VM démarre le firmware EDK2 jusqu'au shell UEFI (console série sur une socket
//! Unix, flash VARS = `efi-vars.fd` du bundle). Pas encore de disque, de réseau, de TPM ni de
//! carte graphique : ce backend n'est pas utilisable pour une VM Windows (voir `docs/phase-10.md`).

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fv_config::{VmBundle, VmConfig};
use tracing::info;

use crate::process::{pid_alive, read_pid, signal, spawn_detached, tail, wait_gone};
use crate::{Backend, BackendError, RunningVm, StartOptions, VmState};

/// Nom du binaire du VMM.
pub const VMM_BINARY: &str = "fv-vmm";
const FIRMWARE_CODE: &str = "ferrovisor-aarch64-code.fd";
const FIRMWARE_VARS: &str = "ferrovisor-aarch64-vars.fd";
const SOCKET_PATH_MAX: usize = 103;
const START_TIMEOUT: Duration = Duration::from_secs(10);
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(10);
const FORCED_STOP_TIMEOUT: Duration = Duration::from_secs(5);

fn is_exe(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Binaire `fv-vmm` : `FV_VMM`, sinon à côté de l'exécutable courant (app, fvctl) ou un cran
/// au-dessus (binaires de test), sinon `~/.ferrovisor/bin`. Il doit être signé avec l'entitlement
/// `com.apple.security.hypervisor` (`scripts/build-vmm.sh`).
pub fn vmm_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FV_VMM").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join(VMM_BINARY));
            if let Some(up) = dir.parent() {
                cands.push(up.join(VMM_BINARY));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        cands.push(PathBuf::from(home).join(".ferrovisor/bin").join(VMM_BINARY));
    }
    // Préfère un binaire portant l'entitlement (le `target/debug/fv-vmm` de cargo n'en a pas) ;
    // à défaut le premier exécutable, pour que l'erreur du framework (HV_DENIED) soit explicite.
    let exes: Vec<PathBuf> = cands.into_iter().filter(|p| is_exe(p)).collect();
    exes.iter()
        .find(|p| has_hypervisor_entitlement(p))
        .or_else(|| exes.first())
        .cloned()
}

/// La signature du binaire porte-t-elle `com.apple.security.hypervisor` ?
pub fn has_hypervisor_entitlement(path: &Path) -> bool {
    Command::new("/usr/bin/codesign")
        .args(["-d", "--entitlements", "-"])
        .arg(path)
        .output()
        .map(|o| {
            let all = [o.stdout, o.stderr].concat();
            String::from_utf8_lossy(&all).contains("com.apple.security.hypervisor")
        })
        .unwrap_or(false)
}

/// Dossier du firmware du VMM natif : `FV_VMM_FIRMWARE_DIR`, sinon la variante « shell » de test
/// (`~/.ferrovisor/firmware-shell`, jalon 10a), sinon le firmware Ferrovisor de production.
pub fn native_firmware_dir() -> Option<PathBuf> {
    let has = |d: &Path| d.join(FIRMWARE_CODE).is_file() && d.join(FIRMWARE_VARS).is_file();
    if let Some(d) = std::env::var_os("FV_VMM_FIRMWARE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [".ferrovisor/firmware-shell", ".ferrovisor/firmware"]
        .iter()
        .map(|r| home.join(r))
        .find(|d| has(d))
}

/// Arguments de `fv-vmm` pour une VM (fonction pure).
pub fn build_vmm_args(
    config: &VmConfig,
    bundle: &VmBundle,
    code: &Path,
    vars: &Path,
) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    vec![
        "--code".into(),
        s(code),
        "--vars".into(),
        s(vars),
        "--memory".into(),
        config.memory_mib.to_string(),
        "--cpus".into(),
        config.cpus.to_string(),
        "--serial".into(),
        format!("unix:{}", s(&bundle.serial_socket())),
        "--serial-log".into(),
        s(&bundle.serial_log()),
        "--pid-file".into(),
        s(&bundle.vmm_pid_file()),
    ]
}

/// Backend du VMM natif.
#[derive(Debug, Clone, Default)]
pub struct NativeBackend {
    vmm: Option<PathBuf>,
    firmware_dir: Option<PathBuf>,
}

impl NativeBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Impose le binaire du VMM (tests).
    pub fn with_vmm(mut self, vmm: PathBuf) -> Self {
        self.vmm = Some(vmm);
        self
    }

    /// Impose le dossier du firmware (tests).
    pub fn with_firmware_dir(mut self, dir: PathBuf) -> Self {
        self.firmware_dir = Some(dir);
        self
    }

    fn vmm(&self) -> Result<PathBuf, BackendError> {
        self.vmm.clone().or_else(vmm_binary).ok_or_else(|| {
            BackendError::MissingTools(
                "fv-vmm introuvable : construisez-le avec scripts/build-vmm.sh (installé dans \
                 ~/.ferrovisor/bin) ou indiquez-le avec FV_VMM"
                    .into(),
            )
        })
    }

    fn firmware(&self) -> Result<(PathBuf, PathBuf), BackendError> {
        let dir = self
            .firmware_dir
            .clone()
            .or_else(native_firmware_dir)
            .ok_or_else(|| {
                BackendError::MissingTools(
                    "firmware du VMM natif introuvable : FV_FW_FLAVOR=shell \
                     FV_FW_PREFIX=~/.ferrovisor/firmware-shell scripts/build-firmware.sh, ou \
                     FV_VMM_FIRMWARE_DIR"
                        .into(),
                )
            })?;
        Ok((dir.join(FIRMWARE_CODE), dir.join(FIRMWARE_VARS)))
    }

    fn check_socket(bundle: &VmBundle) -> Result<(), BackendError> {
        let p = bundle.serial_socket();
        let len = p.as_os_str().len();
        if len > SOCKET_PATH_MAX {
            return Err(BackendError::SocketPathTooLong {
                path: p,
                len,
                max: SOCKET_PATH_MAX,
            });
        }
        Ok(())
    }

    fn clean_run_dir(bundle: &VmBundle) {
        let _ = fs::remove_file(bundle.vmm_pid_file());
        let _ = fs::remove_file(bundle.serial_socket());
    }

    fn command(&self, bundle: &VmBundle) -> Result<(PathBuf, Vec<String>), BackendError> {
        let config = bundle.load()?;
        let (code, _) = self.firmware()?;
        Ok((
            self.vmm()?,
            build_vmm_args(&config, bundle, &code, &bundle.efi_vars_path()),
        ))
    }
}

impl Backend for NativeBackend {
    fn prepare(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        for dir in [bundle.run_dir(), bundle.logs_dir()] {
            fs::create_dir_all(&dir)
                .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
        }
        if !bundle.efi_vars_path().exists() {
            let (_, vars) = self.firmware()?;
            fs::copy(&vars, bundle.efi_vars_path())
                .map_err(|e| BackendError::io(format!("copie de {}", vars.display()), e))?;
        }
        Ok(())
    }

    fn start(&self, bundle: &VmBundle, _opts: &StartOptions) -> Result<RunningVm, BackendError> {
        if self.status(bundle) != VmState::Stopped {
            return Err(BackendError::AlreadyRunning);
        }
        Self::check_socket(bundle)?;
        self.prepare(bundle)?;
        Self::clean_run_dir(bundle);
        let (vmm, args) = self.command(bundle)?;
        let mut cmd = Command::new(&vmm);
        cmd.args(args).current_dir(bundle.root());
        let mut child = spawn_detached(cmd, &bundle.vmm_log())?;
        let (pidf, sock) = (bundle.vmm_pid_file(), bundle.serial_socket());
        let start = Instant::now();
        loop {
            if pidf.exists() && sock.exists() {
                break;
            }
            let dead = child.try_wait().ok().flatten();
            if dead.is_some() || start.elapsed() > START_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                let log = tail(&bundle.vmm_log(), 15);
                Self::clean_run_dir(bundle);
                return Err(BackendError::CommandFailed {
                    program: VMM_BINARY.into(),
                    status: dead.map_or_else(|| "délai dépassé".into(), |s| s.to_string()),
                    stderr: log,
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = read_pid(&pidf).unwrap_or_else(|| child.id());
        info!(pid, "VM native démarrée");
        Ok(RunningVm {
            qemu_pid: pid,
            swtpm_pid: None,
        })
    }

    fn stop(&self, bundle: &VmBundle, graceful: bool) -> Result<(), BackendError> {
        let Some(pid) = read_pid(&bundle.vmm_pid_file()).filter(|p| pid_alive(*p)) else {
            Self::clean_run_dir(bundle);
            return Err(BackendError::NotRunning);
        };
        // Le VMM traite SIGTERM comme une extinction (la VM native n'a pas encore d'ACPI : pas
        // de bouton d'alimentation virtuel, `graceful` et forcé diffèrent seulement par le délai).
        signal(
            pid,
            if graceful {
                libc::SIGTERM
            } else {
                libc::SIGKILL
            },
        );
        let timeout = if graceful {
            GRACEFUL_STOP_TIMEOUT
        } else {
            FORCED_STOP_TIMEOUT
        };
        if !wait_gone(pid, timeout) {
            signal(pid, libc::SIGKILL);
            if !wait_gone(pid, FORCED_STOP_TIMEOUT) {
                return Err(BackendError::Timeout(format!(
                    "fv-vmm (pid {pid}) ne s'arrête pas"
                )));
            }
        }
        Self::clean_run_dir(bundle);
        Ok(())
    }

    fn status(&self, bundle: &VmBundle) -> VmState {
        match read_pid(&bundle.vmm_pid_file()) {
            Some(pid) if pid_alive(pid) => VmState::Running,
            _ => VmState::Stopped,
        }
    }

    fn dry_run(
        &self,
        bundle: &VmBundle,
        _opts: &StartOptions,
    ) -> Result<Vec<String>, BackendError> {
        let (vmm, args) = self.command(bundle)?;
        let mut line = crate::shell_quote(&vmm.to_string_lossy());
        for a in args {
            line.push(' ');
            line.push_str(&crate::shell_quote(&a));
        }
        Ok(vec![line])
    }
}

/// Étapes franchies pendant l'amorçage jusqu'au shell UEFI (durées depuis l'appel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellTimings {
    /// Invite « Press any key to enter the Boot Manager Menu » du BDS.
    pub bds: Duration,
    /// Invite `Shell>`.
    pub shell: Duration,
}

/// Retire les séquences d'échappement VT100 (CSI et ESC + 1 caractère) d'une sortie série.
pub fn strip_vt100(raw: &[u8]) -> String {
    let mut out = String::new();
    let mut it = raw.iter().copied().peekable();
    while let Some(b) = it.next() {
        if b == 0x1b {
            if it.peek() == Some(&b'[') {
                it.next();
                for c in it.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else if matches!(it.next(), Some(b'(' | b')')) {
                it.next(); // choix de jeu de caractères : ESC ( B
            }
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Pilote la console série d'une VM native fraîchement démarrée : menu de démarrage, « EFI
/// Internal Shell », puis attend l'invite `Shell>`. Suppose le firmware « shell » (jalon 10a).
pub fn wait_for_shell(bundle: &VmBundle, timeout: Duration) -> Result<ShellTimings, BackendError> {
    let start = Instant::now();
    let mut stream = UnixStream::connect(bundle.serial_socket())
        .map_err(|e| BackendError::io("connexion à la console série", e))?;
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .map_err(|e| BackendError::io("délai de la console série", e))?;
    let mut buf: Vec<u8> = Vec::new();
    let expect = |stream: &mut UnixStream,
                  buf: &mut Vec<u8>,
                  needle: &str,
                  from: usize|
     -> Result<Duration, BackendError> {
        loop {
            if strip_vt100(&buf[from.min(buf.len())..]).contains(needle) {
                return Ok(start.elapsed());
            }
            if start.elapsed() > timeout {
                return Err(BackendError::Timeout(format!(
                    "« {needle} » absent de la console série après {} s",
                    timeout.as_secs()
                )));
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(BackendError::Timeout(
                        "console série fermée (la VM s'est arrêtée)".into(),
                    ))
                }
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(BackendError::io("lecture de la console série", e)),
            }
        }
    };
    let send = |stream: &mut UnixStream, data: &[u8]| {
        stream
            .write_all(data)
            .map_err(|e| BackendError::io("écriture sur la console série", e))
    };
    let bds = expect(
        &mut stream,
        &mut buf,
        "Press any key to enter the Boot Manager Menu",
        0,
    )?;
    let mark = buf.len();
    send(&mut stream, b"\r")?;
    expect(&mut stream, &mut buf, "ESC to exit", mark)?;
    std::thread::sleep(Duration::from_millis(300));
    send(&mut stream, b"\x1b[B")?; // « EFI Internal Shell » suit « EFI Firmware Setup »
    std::thread::sleep(Duration::from_millis(300));
    send(&mut stream, b"\r")?;
    expect(&mut stream, &mut buf, "seconds to skip startup.nsh", mark)?;
    send(&mut stream, b"\x1b")?;
    let shell = expect(&mut stream, &mut buf, "Shell>", mark)?;
    Ok(ShellTimings { bds, shell })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_config::VmConfig;

    #[test]
    fn arguments_du_vmm() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        cfg.cpus = 2;
        cfg.memory_mib = 512;
        let args = build_vmm_args(
            &cfg,
            &bundle,
            Path::new("/fw/code.fd"),
            Path::new("/b/efi-vars.fd"),
        );
        let get = |k: &str| {
            let i = args.iter().position(|a| a == k).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(get("--code"), "/fw/code.fd");
        assert_eq!(get("--vars"), "/b/efi-vars.fd");
        assert_eq!(get("--memory"), "512");
        assert_eq!(get("--cpus"), "2");
        assert!(get("--serial").starts_with("unix:") && get("--serial").ends_with("serial.sock"));
        assert!(get("--pid-file").ends_with("run/vmm.pid"));
    }

    #[test]
    fn vt100() {
        let raw = b"\x1b[2J\x1b[001;001H\x1b[=3hShell\x1b(B> ";
        assert_eq!(strip_vt100(raw), "Shell> ");
        assert_eq!(strip_vt100(b"a\x1b[1;2mb"), "ab");
    }

    #[test]
    fn etat_sans_pid_arrete() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let b = NativeBackend::new();
        assert_eq!(b.status(&bundle), VmState::Stopped);
        assert!(matches!(
            b.stop(&bundle, true),
            Err(BackendError::NotRunning)
        ));
        fs::create_dir_all(bundle.run_dir()).unwrap();
        fs::write(bundle.vmm_pid_file(), format!("{}\n", std::process::id())).unwrap();
        assert_eq!(b.status(&bundle), VmState::Running);
    }

    #[test]
    fn firmware_et_binaire_absents_donnent_une_erreur_claire() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        bundle.create(&VmConfig::new("t")).unwrap();
        let b = NativeBackend::new()
            .with_vmm(d.path().join("absent-vmm"))
            .with_firmware_dir(d.path().join("absent-fw"));
        // Le firmware est cherché d'abord par prepare : message sur les variables UEFI.
        let e = b.prepare(&bundle).unwrap_err();
        assert!(
            e.to_string().contains("efi-vars") || e.to_string().contains("copie"),
            "{e}"
        );
    }

    #[test]
    fn dry_run_donne_la_ligne_de_commande() {
        let d = tempfile::tempdir().unwrap();
        let fw = d.path().join("fw");
        fs::create_dir_all(&fw).unwrap();
        fs::write(fw.join(FIRMWARE_CODE), b"").unwrap();
        fs::write(fw.join(FIRMWARE_VARS), b"").unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        bundle.create(&VmConfig::new("t")).unwrap();
        let b = NativeBackend::new()
            .with_vmm(PathBuf::from("/x/fv-vmm"))
            .with_firmware_dir(fw);
        let lines = b.dry_run(&bundle, &StartOptions::default()).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("/x/fv-vmm --code "), "{}", lines[0]);
        assert!(lines[0].contains("--serial-log"));
    }
}
