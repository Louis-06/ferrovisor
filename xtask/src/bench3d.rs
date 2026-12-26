//! `cargo xtask bench-3d BASE [--runs N] [--accept] [--keep]` : banc de mesure 3D dans un clone de la VM Windows `BASE`.
//!
//! Chaque passage lance `bench_3d.exe` dans la session de Windows ; la médiane des passages est comparée à la dernière
//! référence acceptée, gardée dans `~/.ferrovisor/trial`. La vitesse de la carte graphique dépend de l'état du Mac
//! (alimentation, chaleur) : un écart se confirme en alternant les deux versions, jamais sur une seule séance.

use std::collections::BTreeMap;
use std::fs;
use std::time::Duration;

use crate::trial::Trial;
use crate::util::{ctx, root, Res};

/// Écart relatif au-delà duquel une mesure est signalée.
const SEUIL: f64 = 0.20;
const DOSSIER: &str = "C:\\fvbench";

/// Valeur, unité, et vrai si une valeur plus grande est meilleure.
type Mesures = BTreeMap<String, (f64, String, bool)>;

pub fn run(args: &[&str]) -> Res<()> {
    let usage = "usage : cargo xtask bench-3d VM_WINDOWS [--runs N] [--accept] [--keep]";
    let (mut base, mut passages, mut accepte, mut garde) = (None, 3usize, false, false);
    let mut a = args.iter();
    while let Some(x) = a.next() {
        match *x {
            "--runs" => {
                passages = a
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|n| (1..=20).contains(n))
                    .ok_or(usage)?;
            }
            "--accept" => accepte = true,
            "--keep" => garde = true,
            x if !x.starts_with('-') && base.is_none() => base = Some(x),
            _ => return Err(usage.into()),
        }
    }
    let base = base.ok_or(usage)?;
    let t = Trial::new(accepte)?;
    let vm = format!("banc-{}", std::process::id());
    t.fv(&["clone", base, &vm])?;
    let r = seance(&t, &vm, passages);
    if garde {
        println!("Clone gardé : {vm}");
    } else {
        fermer(&t, &vm)?;
    }
    let mesures = r?;
    let reference = t.refs().join(format!("bench3d-{base}.txt"));
    let avant = fs::read_to_string(&reference)
        .map(|s| lire(&s))
        .unwrap_or_default();
    let reculs = tableau(&mesures, &avant);
    if accepte || avant.is_empty() {
        fs::write(&reference, ecrire(&mesures)).map_err(ctx("référence"))?;
        println!("Référence enregistrée.");
    } else if reculs > 0 {
        println!(
            "{reculs} recul(s) de plus de {:.0} % : à confirmer en alternant.",
            SEUIL * 100.0
        );
    }
    Ok(())
}

fn fermer(t: &Trial, vm: &str) -> Res<()> {
    if t.state(vm)? != "stopped" {
        let _ = t.fv(&["stop", vm]);
        if t.wait(90, || Ok(t.state(vm)? == "stopped")).is_err() {
            t.fv(&["stop", "--force", vm])?;
        }
    }
    t.fv(&["delete", "-y", vm]).map(|_| ())
}

fn seance(t: &Trial, vm: &str, passages: usize) -> Res<Mesures> {
    t.fv(&["start", vm])?;
    t.agent(vm, 240)?;
    // Le dépôt passe par le bureau de Windows, prêt un peu après l'agent.
    let exe = root().join("target/guest/3d/bench_3d.exe");
    let exe = exe.to_str().ok_or("chemin illisible")?;
    let range = format!(
        "mkdir {DOSSIER} 2>nul & (for /d %u in (C:\\Users\\*) do @if exist \"%u\\Desktop\\bench_3d.exe\" \
         move /y \"%u\\Desktop\\bench_3d.exe\" {DOSSIER}\\ >nul) \
         & echo {DOSSIER}\\bench_3d.exe {DOSSIER}\\sortie.txt 2 > {DOSSIER}\\banc.cmd & dir /b {DOSSIER}"
    );
    // Un dépôt fait avant que le bureau soit prêt peut se perdre : on recommence jusqu'à voir le fichier.
    t.wait(120, || {
        let _ = t.fv(&["agent", vm, "drop", "500", "300", exe]);
        std::thread::sleep(Duration::from_secs(3));
        Ok(t.fv(&["agent", vm, "exec", &range])
            .is_ok_and(|o| o.contains("bench_3d.exe")))
    })?;
    // Laisse Windows finir son ouverture de session.
    std::thread::sleep(Duration::from_secs(30));
    let mut tous: Vec<Mesures> = Vec::new();
    for n in 1..=passages {
        t.fv(&[
            "agent",
            vm,
            "exec",
            &format!("del /q {DOSSIER}\\sortie.txt 2>nul & ver"),
        ])?;
        t.fv(&["agent", vm, "launch", &format!("{DOSSIER}\\banc.cmd")])?;
        let mut texte = String::new();
        t.wait(240, || {
            texte = t
                .fv(&[
                    "agent",
                    vm,
                    "exec",
                    &format!("type {DOSSIER}\\sortie.txt 2>nul & ver >nul"),
                ])
                .unwrap_or_default();
            Ok(texte.lines().any(|l| l.trim() == "fin"))
        })
        .map_err(|e| format!("passage {n} : {e}\n{texte}"))?;
        if let Some(l) = texte.lines().find(|l| l.starts_with("ECHEC")) {
            return Err(format!("passage {n} : {l}"));
        }
        println!("Passage {n}/{passages} fini.");
        tous.push(lire(&texte));
    }
    Ok(mediane(&tous))
}

fn lire(texte: &str) -> Mesures {
    texte
        .lines()
        .filter_map(|l| {
            let mut m = l.trim().strip_prefix("mesure ")?.split_whitespace();
            let nom = m.next()?.to_string();
            let v = m.next()?.parse().ok()?;
            Some((nom, (v, m.next()?.to_string(), m.next()? == "+")))
        })
        .collect()
}

fn ecrire(m: &Mesures) -> String {
    m.iter()
        .map(|(n, (v, u, p))| format!("mesure {n} {v:.3} {u} {}\n", if *p { '+' } else { '-' }))
        .collect()
}

fn mediane(tous: &[Mesures]) -> Mesures {
    let mut r = Mesures::new();
    for (nom, (_, unite, plus)) in tous.iter().flatten() {
        let mut v: Vec<f64> = tous
            .iter()
            .filter_map(|m| m.get(nom))
            .map(|m| m.0)
            .collect();
        v.sort_by(f64::total_cmp);
        r.insert(nom.clone(), (v[v.len() / 2], unite.clone(), *plus));
    }
    r
}

/// Affiche les mesures et rend le nombre de reculs.
fn tableau(m: &Mesures, avant: &Mesures) -> usize {
    let mut reculs = 0;
    for (nom, (v, unite, plus)) in m {
        let ecart = avant.get(nom).filter(|a| a.0 > 0.0).map(|a| v / a.0 - 1.0);
        let note = ecart.map_or(String::new(), |e| {
            let recul = if *plus { -e } else { e } > SEUIL;
            reculs += usize::from(recul);
            format!("{:+.0} %{}", e * 100.0, if recul { "  RECUL" } else { "" })
        });
        println!("  {nom:<30} {v:>10.2} {unite:<12} {note}");
    }
    reculs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lecture_mediane_et_reculs() {
        let a = lire("bruit\nmesure x 10 ms -\nmesure y 100 images/s +\nmesure faux\nfin");
        let b = lire("mesure x 14 ms -\nmesure y 70 images/s +");
        assert_eq!(a.len(), 2);
        assert_eq!(lire(&ecrire(&a)), a);
        assert_eq!(mediane(&[a.clone(), b.clone(), a.clone()]), a);
        assert_eq!(tableau(&b, &a), 2);
        assert_eq!(tableau(&a, &b), 0);
    }
}
