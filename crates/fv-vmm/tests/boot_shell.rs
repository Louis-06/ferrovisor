//! Tests d'intégration : démarre le vrai EDK2 sous `fv-vmm` (Hypervisor.framework) et atteint le
//! shell UEFI sur la console série.
//!
//! Prérequis (sinon les tests se déclarent « ignorés » ; `FV_VMM_REQUIRE=1` les rend obligatoires) :
//! hôte Apple Silicon avec Hypervisor.framework, et le firmware de test (variante « shell » de
//! `scripts/build-firmware.sh`, sans Secure Boot : EDK2 n'embarque pas le shell avec Secure Boot)
//! dans `$FV_VMM_FIRMWARE_DIR`, `~/.ferrovisor/firmware-shell` ou
//! `~/Library/Caches/Ferrovisor/fw-shell/out`.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CODE: &str = "ferrovisor-aarch64-code.fd";
const VARS: &str = "ferrovisor-aarch64-vars.fd";
/// Délai maximal pour atteindre une étape (le démarrage normal prend moins de 10 s).
const STEP_TIMEOUT: Duration = Duration::from_secs(60);

fn skip(reason: &str) -> bool {
    if std::env::var_os("FV_VMM_REQUIRE").is_some() {
        panic!("prérequis absent : {reason}");
    }
    eprintln!("IGNORÉ : {reason}");
    true
}

fn firmware_dir() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let mut cands = Vec::new();
    if let Some(d) = std::env::var_os("FV_VMM_FIRMWARE_DIR") {
        cands.push(PathBuf::from(d));
    }
    cands.push(home.join(".ferrovisor/firmware-shell"));
    cands.push(home.join("Library/Caches/Ferrovisor/fw-shell/out"));
    cands
        .into_iter()
        .find(|d| d.join(CODE).is_file() && d.join(VARS).is_file())
}

fn hypervisor_available() -> bool {
    Command::new("sysctl")
        .args(["-n", "kern.hv_support"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
        .unwrap_or(false)
}

/// Copie du binaire signée ad hoc avec l'entitlement hyperviseur (le binaire de `target/` n'est
/// pas touché).
fn signed_vmm(dir: &Path) -> PathBuf {
    let dst = dir.join("fv-vmm");
    std::fs::copy(env!("CARGO_BIN_EXE_fv-vmm"), &dst).unwrap();
    let ent = Path::new(env!("CARGO_MANIFEST_DIR")).join("hypervisor.entitlements");
    let st = Command::new("codesign")
        .args(["--force", "-s", "-", "--entitlements"])
        .arg(&ent)
        .arg(&dst)
        .stderr(Stdio::null())
        .status()
        .expect("codesign");
    assert!(st.success(), "signature ad hoc impossible");
    dst
}

/// Machine en cours d'exécution avec sa console série.
struct Machine {
    child: Child,
    started: Instant,
    out: Arc<Mutex<Vec<u8>>>,
    stream: UnixStream,
    vars: PathBuf,
}

impl Machine {
    fn start(dir: &Path, fw: &Path, extra: &[&str]) -> Self {
        let vmm = signed_vmm(dir);
        let vars = dir.join("vars.fd");
        std::fs::copy(fw.join(VARS), &vars).unwrap();
        let sock = dir.join("serial.sock");
        let started = Instant::now();
        let child = Command::new(vmm)
            .arg("--code")
            .arg(fw.join(CODE))
            .arg("--vars")
            .arg(&vars)
            .args(["--memory", "1024", "--serial"])
            .arg(format!("unix:{}", sock.display()))
            .args(["--timeout", "120"])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("lancement de fv-vmm");
        let stream = loop {
            if let Ok(s) = UnixStream::connect(&sock) {
                break s;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "socket série absente"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        let out = Arc::new(Mutex::new(Vec::new()));
        let (o, mut r) = (out.clone(), stream.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            while let Ok(n) = r.read(&mut b) {
                if n == 0 {
                    break;
                }
                o.lock().unwrap().extend_from_slice(&b[..n]);
            }
        });
        Self {
            child,
            started,
            out,
            stream,
            vars,
        }
    }

    /// Texte reçu depuis `from` (octets), sans les séquences d'échappement VT100.
    fn text_from(&self, from: usize) -> String {
        let raw = self.out.lock().unwrap();
        let mut s = String::new();
        let mut it = raw[from.min(raw.len())..].iter().copied().peekable();
        while let Some(b) = it.next() {
            if b == 0x1b {
                // CSI : ESC [ … lettre ; sinon ESC + un caractère.
                if it.peek() == Some(&b'[') {
                    it.next();
                    for c in it.by_ref() {
                        if c.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else {
                    it.next();
                }
            } else {
                s.push(b as char);
            }
        }
        s
    }

    fn len(&self) -> usize {
        self.out.lock().unwrap().len()
    }

    /// Attend `needle` dans la sortie postérieure à `from` ; renvoie le temps écoulé depuis le
    /// lancement du processus.
    fn wait_for(&mut self, needle: &str, from: usize) -> Duration {
        let end = Instant::now() + STEP_TIMEOUT;
        loop {
            if self.text_from(from).contains(needle) {
                return self.started.elapsed();
            }
            if let Ok(Some(st)) = self.child.try_wait() {
                panic!(
                    "fv-vmm s'est arrêté ({st}) avant « {needle} » :\n{}",
                    self.tail()
                );
            }
            assert!(
                Instant::now() < end,
                "délai dépassé en attendant « {needle} » :\n{}",
                self.tail()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn tail(&self) -> String {
        let t = self.text_from(0);
        t[t.len().saturating_sub(1500)..].to_string()
    }

    fn send(&mut self, data: &[u8]) {
        self.stream.write_all(data).unwrap();
    }

    /// Démarre jusqu'au shell UEFI : le menu de démarrage, « EFI Internal Shell », puis le shell.
    /// Renvoie les temps `(invite BDS, shell)` depuis le lancement.
    fn boot_to_shell(&mut self) -> (Duration, Duration) {
        let mark = self.len();
        let t_bds = self.wait_for("Press any key to enter the Boot Manager Menu", mark);
        self.send(b"\r");
        self.wait_for("ESC to exit", mark);
        std::thread::sleep(Duration::from_millis(300));
        // Flèches bas : « EFI Internal Shell » suit « EFI Firmware Setup », et un éventuel
        // « UEFI Non-Block Boot Device » (système de fichiers d'un disque sans chargeur).
        let downs = if self.text_from(mark).contains("Non-Block Boot Device") {
            2
        } else {
            1
        };
        for _ in 0..downs {
            self.send(b"\x1b[B");
            std::thread::sleep(Duration::from_millis(300));
        }
        self.send(b"\r");
        self.wait_for("seconds to skip startup.nsh", mark);
        self.send(b"\x1b"); // saute le compte à rebours de startup.nsh
        let t_shell = self.wait_for("Shell>", mark);
        (t_bds, t_shell)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn prerequisites() -> Option<PathBuf> {
    if !hypervisor_available() {
        skip("Hypervisor.framework indisponible (kern.hv_support != 1)");
        return None;
    }
    let fw = firmware_dir();
    if fw.is_none() {
        skip(
            "firmware de test absent : FV_FW_FLAVOR=shell FV_FW_PREFIX=~/.ferrovisor/firmware-shell \
             scripts/build-firmware.sh",
        );
    }
    fw
}

#[test]
fn edk2_atteint_le_shell_uefi() {
    let Some(fw) = prerequisites() else { return };
    let dir = tempfile::tempdir().unwrap();
    let template = std::fs::read(fw.join(VARS)).unwrap();
    let mut m = Machine::start(dir.path(), &fw, &[]);
    let (t_bds, t_shell) = m.boot_to_shell();
    eprintln!(
        "TEMPS depuis le lancement : invite BDS {:.2} s, shell {:.2} s",
        t_bds.as_secs_f64(),
        t_shell.as_secs_f64()
    );
    assert!(t_shell < Duration::from_secs(30));
    let text = m.text_from(0);
    assert!(text.contains("UEFI Interactive Shell"), "{text}");
    assert!(text.contains("UEFI firmware"));

    // Commandes dans le shell : la carte mémoire UEFI (RAM de l'invité) et l'horloge PL031.
    let mark = m.len();
    m.send(b"memmap\r");
    m.wait_for("Shell>", mark);
    let mm = m.text_from(mark);
    assert!(mm.contains("Available") && mm.contains("BS_Code"), "{mm}");
    let mark = m.len();
    m.send(b"date\r");
    m.wait_for("Shell>", mark);
    let d = m.text_from(mark);
    assert!(
        d.contains("2026") || d.contains("2027"),
        "date de l'horloge PL031 : {d}"
    );

    // Les variables UEFI écrites par EDK2 (pflash) sont persistées dans le fichier.
    let mark = m.len();
    m.send(b"setvar fvtest -guid 11111111-2222-3333-4444-555555555555 -nv -bs -rt =616263\r");
    m.wait_for("Shell>", mark);
    m.send(b"reset -s\r");
    let end = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(s) = m.child.try_wait().unwrap() {
            break s;
        }
        assert!(
            Instant::now() < end,
            "extinction PSCI sans effet :\n{}",
            m.tail()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "sortie de fv-vmm : {status}");
    let after = std::fs::read(&m.vars).unwrap();
    assert_ne!(
        after, template,
        "les variables n'ont pas été écrites dans le fichier"
    );
    assert!(
        after.windows(12).any(|w| w == b"f\0v\0t\0e\0s\0t\0"),
        "la variable fvtest est absente du fichier de variables"
    );
}

#[test]
fn redemarrage_psci() {
    let Some(fw) = prerequisites() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut m = Machine::start(dir.path(), &fw, &[]);
    m.boot_to_shell();
    let mark = m.len();
    m.send(b"reset\r");
    // SYSTEM_RESET : la machine redémarre (nouvelle VM), le firmware repasse par BDS.
    let t = m.wait_for("Press any key to enter the Boot Manager Menu", mark);
    eprintln!(
        "redémarrage : nouvelle invite BDS à {:.2} s",
        t.as_secs_f64()
    );
    assert!(
        m.child.try_wait().unwrap().is_none(),
        "fv-vmm doit rester en vie"
    );
}

#[test]
fn quatre_processeurs_demarrent() {
    // GICv3 avec 4 redistributeurs, 4 threads de vCPU (les 3 secondaires attendent PSCI CPU_ON).
    let Some(fw) = prerequisites() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut m = Machine::start(dir.path(), &fw, &["--cpus", "4"]);
    let (_, t_shell) = m.boot_to_shell();
    eprintln!("4 vCPU : shell à {:.2} s", t_shell.as_secs_f64());
}

/// Image FAT16 « superfloppy » de 16 Mio (pas de table de partitions) avec un fichier à la racine.
fn fat16_image(name: &str, content: &[u8]) -> Vec<u8> {
    const SECTORS: u32 = 32768;
    const FAT_SECTORS: u32 = 33;
    const ROOT_SECTORS: u32 = 32;
    let mut img = vec![0u8; SECTORS as usize * 512];
    let b = &mut img[..512];
    b[0..3].copy_from_slice(&[0xeb, 0x3c, 0x90]);
    b[3..11].copy_from_slice(b"FVVMM   ");
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = 4; // secteurs par cluster
    b[14..16].copy_from_slice(&1u16.to_le_bytes()); // secteurs réservés
    b[16] = 2; // nombre de FAT
    b[17..19].copy_from_slice(&512u16.to_le_bytes()); // entrées de la racine
    b[19..21].copy_from_slice(&0u16.to_le_bytes());
    b[21] = 0xf8;
    b[22..24].copy_from_slice(&(FAT_SECTORS as u16).to_le_bytes());
    b[24..26].copy_from_slice(&32u16.to_le_bytes());
    b[26..28].copy_from_slice(&2u16.to_le_bytes());
    b[32..36].copy_from_slice(&SECTORS.to_le_bytes());
    b[36] = 0x80;
    b[38] = 0x29;
    b[39..43].copy_from_slice(&0x1234_abcdu32.to_le_bytes());
    b[43..54].copy_from_slice(b"FVTEST     ");
    b[54..62].copy_from_slice(b"FAT16   ");
    b[510] = 0x55;
    b[511] = 0xaa;
    // FAT : entrées 0 et 1 réservées, fichier dans la chaîne de clusters 2..
    let clusters = content.len().div_ceil(2048).max(1);
    let mut fat = vec![0u16; (FAT_SECTORS as usize * 512) / 2];
    fat[0] = 0xfff8;
    fat[1] = 0xffff;
    for c in 0..clusters {
        fat[2 + c] = if c + 1 == clusters {
            0xffff
        } else {
            (3 + c) as u16
        };
    }
    for copy in 0..2usize {
        let off = (1 + copy * FAT_SECTORS as usize) * 512;
        for (i, e) in fat.iter().enumerate() {
            img[off + 2 * i..off + 2 * i + 2].copy_from_slice(&e.to_le_bytes());
        }
    }
    let root = (1 + 2 * FAT_SECTORS as usize) * 512;
    let (base, ext) = name.split_once('.').unwrap();
    let mut entry = [b' '; 11];
    entry[..base.len()].copy_from_slice(base.as_bytes());
    entry[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    img[root..root + 11].copy_from_slice(&entry);
    img[root + 11] = 0x20; // archive
    img[root + 26..root + 28].copy_from_slice(&2u16.to_le_bytes());
    img[root + 28..root + 32].copy_from_slice(&(content.len() as u32).to_le_bytes());
    let data = root + ROOT_SECTORS as usize * 512;
    img[data..data + content.len()].copy_from_slice(content);
    img
}

#[test]
fn disque_virtio_blk_visible_dans_le_shell() {
    let Some(fw) = prerequisites() else { return };
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    std::fs::write(
        &disk,
        fat16_image("HELLO.TXT", b"bonjour depuis virtio-blk\r\n"),
    )
    .unwrap();
    let mut m = Machine::start(dir.path(), &fw, &["--disk", disk.to_str().unwrap()]);
    m.boot_to_shell();
    let mark = m.len();
    m.send(b"map -r\r");
    m.wait_for("Shell>", mark);
    let map = m.text_from(mark);
    assert!(map.contains("FS0"), "aucun système de fichiers FS0 : {map}");
    let mark = m.len();
    m.send(b"fs0:\r");
    m.wait_for("FS0:\\>", mark);
    let mark = m.len();
    m.send(b"type hello.txt\r");
    m.wait_for("FS0:\\>", mark);
    let t = m.text_from(mark);
    assert!(t.contains("bonjour depuis virtio-blk"), "{t}");
    // Écriture : le fichier créé par EDK2 arrive sur l'image hôte.
    let mark = m.len();
    m.send(b"echo ecrit-par-edk2 > nouveau.txt\r");
    m.wait_for("FS0:\\>", mark);
    let mark = m.len();
    m.send(b"type nouveau.txt\r");
    m.wait_for("FS0:\\>", mark);
    assert!(m.text_from(mark).contains("ecrit-par-edk2"));
    let img = std::fs::read(&disk).unwrap();
    // Le shell écrit les redirections en UTF-16.
    let utf16: Vec<u8> = "ecrit-par-edk2"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert!(
        img.windows(utf16.len()).any(|w| w == utf16.as_slice()),
        "l'écriture n'a pas atteint l'image disque"
    );
}
