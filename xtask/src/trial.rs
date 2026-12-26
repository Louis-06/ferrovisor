//! `cargo xtask trial BASE…` : essai complet avant une version, sur un vrai Mac.
//!
//! Chaque VM de base (arrêtée, avec l'agent installé) est clonée ; seul le clone démarre, et il est
//! supprimé à la fin. L'écran est comparé à celui du dernier essai accepté, gardé hors du dépôt
//! (il peut montrer des données personnelles).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::util::{ctx, root, Res};

/// Grille de comparaison : assez grossière pour ignorer l'heure et le curseur.
const GRID: (usize, usize) = (32, 18);
/// Écart de luminance (sur 255) à partir duquel une case a changé.
const CELL_DIFF: f64 = 32.0;
/// Part de cases changées au-delà de laquelle l'image est jugée différente.
const MAX_CHANGED: f64 = 0.30;

pub(crate) struct Trial {
    fvctl: PathBuf,
    vmm: PathBuf,
    refs: PathBuf,
    accept: bool,
    failures: Vec<String>,
}

pub fn run(args: &[&str]) -> Res<()> {
    let accept = args.contains(&"--accept");
    let bases: Vec<&str> = args.iter().copied().filter(|a| *a != "--accept").collect();
    if bases.is_empty() || bases.iter().any(|b| b.starts_with('-')) {
        return Err("usage : cargo xtask trial [--accept] VM_DE_BASE…".into());
    }
    let mut t = Trial::new(accept)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME non défini")?);
    let begin = SystemTime::now();
    for base in bases {
        t.vm(base);
    }
    let crashes = crashes_since(&home, begin);
    if !crashes.is_empty() {
        t.failures
            .push(format!("plantages : {}", crashes.join(", ")));
    }
    if t.failures.is_empty() {
        println!("\nEssai réussi.");
        return Ok(());
    }
    Err(format!(
        "essai en échec :\n  - {}",
        t.failures.join("\n  - ")
    ))
}

impl Trial {
    pub(crate) fn new(accept: bool) -> Res<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME non défini")?);
        let t = Self {
            fvctl: root().join("target/release/fvctl"),
            vmm: root().join("target/signed/fv-vmm"),
            refs: home.join(".ferrovisor/trial"),
            accept,
            failures: Vec::new(),
        };
        for p in [&t.fvctl, &t.vmm] {
            if !p.is_file() {
                return Err(format!(
                    "{} absent : `cargo build --release -p fvctl` et `cargo xtask vmm`",
                    p.display()
                ));
            }
        }
        fs::create_dir_all(&t.refs).map_err(ctx("dossier des images de référence"))?;
        Ok(t)
    }

    pub(crate) fn refs(&self) -> &Path {
        &self.refs
    }

    pub(crate) fn fv(&self, args: &[&str]) -> Res<String> {
        let o = Command::new(&self.fvctl)
            .args(args)
            .env("FV_VMM", &self.vmm)
            .output()
            .map_err(ctx("fvctl"))?;
        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if o.status.success() {
            return Ok(out);
        }
        Err(format!(
            "{out} {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }

    /// Une étape chronométrée ; un échec est noté et rend `false`.
    fn step(&mut self, vm: &str, what: &str, f: impl FnOnce(&Self) -> Res<String>) -> bool {
        let start = Instant::now();
        let r = f(self);
        let secs = start.elapsed().as_secs_f64();
        match r {
            Ok(detail) => {
                println!("  ok     {what} ({secs:.1} s) {detail}");
                true
            }
            Err(e) => {
                println!("  ÉCHEC  {what} ({secs:.1} s) : {e}");
                self.failures.push(format!("{vm} : {what} : {e}"));
                false
            }
        }
    }

    fn vm(&mut self, base: &str) {
        println!("\n{base}");
        let clone = format!("essai-{}", std::process::id());
        // Un clone raté n'a rien créé : rien à supprimer.
        if !self.step(base, "clonage", |t| {
            t.fv(&["clone", base, &clone]).map(|_| String::new())
        }) {
            return;
        }
        self.session(base, &clone);
        let stopped = self.step(base, "arrêt", |t| {
            if t.state(&clone)? != "stopped" {
                t.fv(&["stop", &clone])?;
                if t.wait(90, || Ok(t.state(&clone)? == "stopped")).is_err() {
                    t.fv(&["stop", "--force", &clone])?;
                    return Err("arrêt forcé après 90 s".into());
                }
            }
            Ok(String::new())
        });
        if stopped || self.state(&clone).is_ok_and(|s| s == "stopped") {
            self.step(base, "suppression du clone", |t| {
                t.fv(&["delete", "-y", &clone]).map(|_| String::new())
            });
        }
    }

    fn session(&mut self, base: &str, vm: &str) {
        let Ok(info) = self.info(vm) else {
            self.failures.push(format!("{base} : clone introuvable"));
            return;
        };
        let windows = info["config"]["os"] == "windows11_arm";
        let accelerated = info["config"]["display"]["gpu"] == "virgl";
        if !self.step(base, "démarrage", |t| {
            t.fv(&["start", vm])?;
            t.agent(vm, 240)
        }) {
            return;
        }
        self.step(base, "mise à jour de l'agent", |t| {
            t.fv(&["agent", vm, "update"])?;
            t.agent(vm, 90)
        });
        let program = if windows {
            // Le bureau se charge, ou l'assistant de session redémarre après la mise à jour.
            self.step(base, "ouverture d'une fenêtre", |t| {
                let mut last = String::new();
                t.wait(90, || {
                    let r = t.fv(&["agent", vm, "launch", "notepad.exe"]);
                    last = r.as_ref().err().cloned().unwrap_or_default();
                    Ok(r.is_ok())
                })
                .map_err(|e| format!("{e} : {last}"))?;
                t.wait(45, || t.notepad(vm)).map(|()| String::new())
            })
        } else {
            self.step(base, "commande dans l'invité", |t| {
                let o = t.fv(&["agent", vm, "exec", "uname -m; ip -4 route | head -1"])?;
                if !(o.contains("aarch64") && o.contains("default")) {
                    return Err(format!("réponse inattendue : {o}"));
                }
                // L'agent répond bien avant l'écran de connexion ou le bureau.
                let ready = "if [ \"$(systemctl get-default)\" = graphical.target ]; \
                             then p='gnome-shell|xfce4-session|xfce4-panel|plasmashell|greeter|sddm'; \
                             else p=agetty; fi; pgrep \"$p\" >/dev/null && echo pret";
                t.wait(120, || {
                    Ok(t.fv(&["agent", vm, "exec", ready])
                        .is_ok_and(|o| o.contains("pret")))
                })?;
                std::thread::sleep(Duration::from_secs(15));
                Ok(String::new())
            })
        };
        self.step(base, "image de l'écran", |t| t.compare(base, vm));
        let (off, on) = if accelerated {
            ("pause", "reprise")
        } else {
            ("suspension", "reprise")
        };
        let ok = self.step(base, off, |t| {
            t.fv(&[if accelerated { "pause" } else { "suspend" }, vm])
                .map(|_| String::new())
        });
        if ok {
            self.step(base, on, |t| {
                t.fv(&["resume", vm])?;
                t.agent(vm, 60)?;
                if windows && program && !t.notepad(vm)? {
                    return Err("la fenêtre ouverte a disparu".into());
                }
                Ok(String::new())
            });
        }
    }

    pub(crate) fn info(&self, vm: &str) -> Res<Value> {
        let v: Value = serde_json::from_str(&self.fv(&["list", "--json"])?).map_err(ctx("list"))?;
        let list = v
            .as_array()
            .or_else(|| v["vms"].as_array())
            .ok_or("liste illisible")?;
        list.iter()
            .find(|v| v["config"]["name"] == vm)
            .cloned()
            .ok_or(format!("VM {vm} absente"))
    }

    pub(crate) fn state(&self, vm: &str) -> Res<String> {
        let v = self.info(vm)?;
        Ok(v["state"]["state"].as_str().unwrap_or("?").to_string())
    }

    fn notepad(&self, vm: &str) -> Res<bool> {
        let o = self.fv(&["agent", vm, "windows"])?;
        Ok(o.to_lowercase().contains("notepad"))
    }

    pub(crate) fn agent(&self, vm: &str, secs: u64) -> Res<String> {
        self.wait(secs, || {
            Ok(self
                .fv(&["agent", vm, "ping"])
                .is_ok_and(|o| o.contains("Pong")))
        })
        .map(|()| String::new())
    }

    pub(crate) fn wait(&self, secs: u64, mut f: impl FnMut() -> Res<bool>) -> Res<()> {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            if f()? {
                return Ok(());
            }
            if Instant::now() > end {
                return Err(format!("rien après {secs} s"));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Attend une image stable, puis la compare à la référence (créée au premier essai).
    fn compare(&self, base: &str, vm: &str) -> Res<String> {
        let tmp = tempfile::tempdir().map_err(ctx("dossier temporaire"))?;
        let shot = tmp.path().join("ecran.png");
        let take = || -> Res<Vec<f64>> {
            self.fv(&["screenshot", vm, &shot.to_string_lossy()])?;
            grid(&shot)
        };
        let mut last = take()?;
        for _ in 0..15 {
            std::thread::sleep(Duration::from_secs(2));
            let now = take()?;
            let still = changed(&last, &now) < 0.01;
            last = now;
            if still {
                break;
            }
        }
        let (min, max) = last
            .iter()
            .fold((255.0f64, 0.0f64), |(a, b), v| (a.min(*v), b.max(*v)));
        if max - min < 8.0 {
            return Err("écran uni (noir ou vide)".into());
        }
        let reference = self.refs.join(format!("{base}.png"));
        if self.accept || !reference.is_file() {
            fs::copy(&shot, &reference).map_err(ctx("référence"))?;
            return Ok(format!("référence enregistrée : {}", reference.display()));
        }
        let part = changed(&grid(&reference)?, &last);
        if part <= MAX_CHANGED {
            return Ok(format!("{:.0} % de différence", part * 100.0));
        }
        let kept = self.refs.join(format!("{base}-differente.png"));
        fs::copy(&shot, &kept).map_err(ctx("image différente"))?;
        Err(format!(
            "{:.0} % de l'écran a changé : regardez {} ; `--accept` si c'est voulu",
            part * 100.0,
            kept.display()
        ))
    }
}

/// Luminance moyenne de chaque case de la grille.
fn grid(path: &Path) -> Res<Vec<f64>> {
    let file = std::io::BufReader::new(fs::File::open(path).map_err(ctx("image"))?);
    let mut dec = png::Decoder::new(file);
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(ctx("image PNG"))?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("image trop grande")?];
    let i = r.next_frame(&mut buf).map_err(ctx("image PNG"))?;
    let (w, h, n) = (i.width as usize, i.height as usize, i.color_type.samples());
    if w < GRID.0 || h < GRID.1 {
        return Err(format!("image trop petite : {w}×{h}"));
    }
    let mut sum = vec![(0.0, 0.0); GRID.0 * GRID.1];
    for y in 0..h {
        for x in 0..w {
            let p = &buf[y * i.line_size + x * n..];
            let l = if n >= 3 {
                0.299 * f64::from(p[0]) + 0.587 * f64::from(p[1]) + 0.114 * f64::from(p[2])
            } else {
                f64::from(p[0])
            };
            let c = &mut sum[(y * GRID.1 / h) * GRID.0 + x * GRID.0 / w];
            c.0 += l;
            c.1 += 1.0;
        }
    }
    Ok(sum.into_iter().map(|(s, n)| s / n).collect())
}

/// Part des cases nettement différentes.
fn changed(a: &[f64], b: &[f64]) -> f64 {
    let n = a
        .iter()
        .zip(b)
        .filter(|(a, b)| (*a - *b).abs() > CELL_DIFF)
        .count();
    n as f64 / a.len().max(1) as f64
}

/// Rapports de plantage de nos programmes apparus depuis `begin`.
fn crashes_since(home: &Path, begin: SystemTime) -> Vec<String> {
    let Ok(dir) = fs::read_dir(home.join("Library/Logs/DiagnosticReports")) else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| {
            e.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= begin)
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            ["fv-", "virgl_render_server"]
                .iter()
                .any(|p| n.starts_with(p))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(dir: &Path, name: &str, f: impl Fn(u32, u32) -> u8) -> PathBuf {
        let p = dir.join(name);
        let mut e = png::Encoder::new(fs::File::create(&p).unwrap(), 320, 180);
        e.set_color(png::ColorType::Rgb);
        let data: Vec<u8> = (0..180)
            .flat_map(|y| (0..320).map(move |x| (x, y)))
            .flat_map(|(x, y)| [f(x, y); 3])
            .collect();
        e.write_header().unwrap().write_image_data(&data).unwrap();
        p
    }

    #[test]
    fn comparaison_d_images() {
        let d = tempfile::tempdir().unwrap();
        let bureau = |x: u32, _| (x / 2) as u8;
        let a = grid(&image(d.path(), "a.png", bureau)).unwrap();
        assert_eq!(a.len(), GRID.0 * GRID.1);
        assert_eq!(changed(&a, &a), 0.0);
        // Une horloge change : même image. La moitié de l'écran noire : image différente.
        let heure = grid(&image(d.path(), "b.png", |x, y| {
            if x > 300 && y > 170 {
                255
            } else {
                bureau(x, y)
            }
        }));
        assert!(changed(&a, &heure.unwrap()) < 0.02);
        let noir = grid(&image(d.path(), "c.png", |x, y| {
            if x > 100 {
                0
            } else {
                bureau(x, y)
            }
        }));
        assert!(changed(&a, &noir.unwrap()) > MAX_CHANGED);
    }

    #[test]
    fn options_refusees() {
        assert!(run(&[]).is_err());
        assert!(run(&["--inconnu"]).is_err());
    }
}
