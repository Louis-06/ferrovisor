//! Ligne de commande, compatible avec celle de `swtpm socket` pour les options que Ferrovisor
//! utilise : `--tpm2 --tpmstate dir=… --ctrl type=unixio,path=… --log file=… --pid file=…
//! --terminate`, plus `--flags`, `--locality`, `--print-capabilities`, `--print-states`,
//! `--version`, `--help`. Les autres options de swtpm (chiffrement, migration, profils, TCP,
//! seccomp, daemon…) sont refusées par un message clair, jamais ignorées en silence.

use std::path::PathBuf;

/// Démarrage automatique demandé par `--flags startup-…`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    None,
    Clear,
    State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtrlSpec {
    pub path: PathBuf,
    pub mode: u32,
    /// `terminate` : s'arrêter quand le client de contrôle part.
    pub terminate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub tpmstate: PathBuf,
    pub state_mode: Option<u32>,
    pub lock: bool,
    pub ctrl: Option<CtrlSpec>,
    /// `--terminate` : s'arrêter quand le canal de données se ferme.
    pub terminate: bool,
    pub log_file: Option<String>,
    pub log_prefix: String,
    pub log_truncate: bool,
    pub pid_file: Option<PathBuf>,
    /// `not-need-init` : le TPM démarre sans `CMD_INIT`.
    pub need_init: bool,
    pub startup: Startup,
    pub disable_auto_shutdown: bool,
    pub reject_locality_4: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run(Box<Settings>),
    PrintCapabilities,
    PrintStates(Box<Settings>),
    Version,
    Help,
}

/// Découpe `clé=valeur,clé,clé=valeur` (une virgule double `,,` est une virgule littérale).
pub fn parse_kv(s: &str) -> Result<Vec<(String, Option<String>)>, String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == ',' {
            if it.peek() == Some(&',') {
                it.next();
                cur.push(',');
            } else {
                parts.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    let mut out = Vec::new();
    for p in parts {
        if p.is_empty() {
            return Err(format!("option vide dans « {s} »"));
        }
        match p.split_once('=') {
            Some((k, v)) => out.push((k.to_string(), Some(v.to_string()))),
            None => out.push((p, None)),
        }
    }
    Ok(out)
}

fn parse_mode(v: &str) -> Result<u32, String> {
    let m = u32::from_str_radix(v, 8).map_err(|_| format!("mode « {v} » : octal attendu"))?;
    if m > 0o7777 {
        return Err(format!("mode « {v} » hors limites"));
    }
    Ok(m)
}

fn need_value(k: &str, v: Option<String>) -> Result<String, String> {
    v.filter(|s| !s.is_empty())
        .ok_or_else(|| format!("« {k} » demande une valeur"))
}

fn unsupported(opt: &str) -> String {
    format!(
        "option non prise en charge par fv-tpmd : {opt} (seul le mode « socket » TPM 2.0 sans \
         chiffrement est géré ; ancien binaire : FV_SWTPM)"
    )
}

/// Analyse `args` (sans le nom du programme).
pub fn parse(args: &[String]) -> Result<Action, String> {
    let mut tpm2 = false;
    let mut tpmstate: Option<String> = None;
    let mut ctrl: Option<String> = None;
    let mut log: Option<String> = None;
    let mut pid: Option<String> = None;
    let mut flags: Option<String> = None;
    let mut locality: Option<String> = None;
    let mut terminate = false;
    let (mut caps, mut states, mut version, mut help) = (false, false, false, false);

    let mut i = 0;
    let mut first_positional = true;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if !a.starts_with('-') {
            // Premier mot : l'interface (« socket »), comme `swtpm socket`.
            if first_positional && a == "socket" {
                first_positional = false;
                continue;
            }
            return Err(format!("paramètre inconnu « {a} »"));
        }
        first_positional = false;
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            let v = args
                .get(i)
                .cloned()
                .ok_or_else(|| format!("{name} demande une valeur"))?;
            i += 1;
            Ok(v)
        };
        match name.as_str() {
            "--tpm2" => tpm2 = true,
            "-t" | "--terminate" => terminate = true,
            "--tpmstate" => tpmstate = Some(value(&name)?),
            "--ctrl" => ctrl = Some(value(&name)?),
            "--log" => log = Some(value(&name)?),
            "--pid" => pid = Some(value(&name)?),
            "--flags" => flags = Some(value(&name)?),
            "--locality" => locality = Some(value(&name)?),
            "--print-capabilities" => caps = true,
            "--print-states" => states = true,
            "--version" => version = true,
            "-h" | "--help" => help = true,
            // Options de swtpm connues, mais hors du périmètre de fv-tpmd.
            "-d" | "--daemon" | "-p" | "--port" | "-f" | "--fd" | "--server" | "-r" | "--runas"
            | "-R" | "--chroot" | "--key" | "--migration-key" | "--migration" | "--seccomp"
            | "--profile" | "--print-profiles" | "--print-info" => return Err(unsupported(&name)),
            other => return Err(format!("option inconnue : {other}")),
        }
    }

    if help {
        return Ok(Action::Help);
    }
    if version {
        return Ok(Action::Version);
    }
    if caps {
        return Ok(Action::PrintCapabilities);
    }
    if !tpm2 {
        return Err("--tpm2 est obligatoire (fv-tpmd ne gère pas le TPM 1.2)".into());
    }

    let mut s = Settings {
        tpmstate: PathBuf::new(),
        state_mode: None,
        lock: false,
        ctrl: None,
        terminate,
        log_file: None,
        log_prefix: "fv-tpmd: ".into(),
        log_truncate: false,
        pid_file: None,
        need_init: true,
        startup: Startup::None,
        disable_auto_shutdown: false,
        reject_locality_4: false,
    };

    // --tpmstate dir=<dir>[,mode=0…][,lock] (ou la variable TPM_PATH, comme swtpm).
    let mut dir: Option<String> = None;
    if let Some(t) = tpmstate {
        for (k, v) in parse_kv(&t)? {
            match k.as_str() {
                "dir" => dir = Some(need_value(&k, v)?),
                "mode" => s.state_mode = Some(parse_mode(&need_value(&k, v)?)?),
                "lock" => s.lock = true,
                "backend-uri" => {
                    let u = need_value(&k, v)?;
                    dir = Some(
                        u.strip_prefix("dir://")
                            .ok_or("seul le backend « dir:// » est géré")?
                            .to_string(),
                    );
                }
                o => return Err(format!("--tpmstate : option inconnue « {o} »")),
            }
        }
    }
    if dir.is_none() {
        dir = std::env::var("TPM_PATH").ok().filter(|v| !v.is_empty());
    }
    let Some(dir) = dir else {
        return Err("--tpmstate dir=… est obligatoire".into());
    };
    s.tpmstate = PathBuf::from(dir);

    if states {
        return Ok(Action::PrintStates(Box::new(s)));
    }

    // --ctrl type=unixio,path=…[,mode=0…][,terminate]
    let Some(c) = ctrl else {
        return Err("--ctrl type=unixio,path=… est obligatoire".into());
    };
    let (mut ty, mut path, mut mode, mut cterm) = (None, None, 0o600, false);
    for (k, v) in parse_kv(&c)? {
        match k.as_str() {
            "type" => ty = Some(need_value(&k, v)?),
            "path" => path = Some(need_value(&k, v)?),
            "mode" => mode = parse_mode(&need_value(&k, v)?)?,
            "terminate" => cterm = true,
            "fd" | "clientfd" | "port" | "bindaddr" | "ifname" | "uid" | "gid" => {
                return Err(unsupported(&format!("--ctrl …{k}=")))
            }
            o => return Err(format!("--ctrl : option inconnue « {o} »")),
        }
    }
    if ty.as_deref() != Some("unixio") {
        return Err("--ctrl : seul type=unixio est géré".into());
    }
    let Some(path) = path else {
        return Err("--ctrl : path= manquant".into());
    };
    s.ctrl = Some(CtrlSpec {
        path: PathBuf::from(path),
        mode,
        terminate: cterm,
    });

    // --log file=<chemin|->[,level=n][,prefix=…][,truncate]
    if let Some(l) = log {
        for (k, v) in parse_kv(&l)? {
            match k.as_str() {
                "file" => s.log_file = Some(need_value(&k, v)?),
                "level" => {
                    need_value(&k, v)?
                        .parse::<u32>()
                        .map_err(|_| "--log : level= numérique attendu".to_string())?;
                }
                "prefix" => s.log_prefix = v.unwrap_or_default(),
                "truncate" => s.log_truncate = true,
                "fd" => return Err(unsupported("--log fd=")),
                o => return Err(format!("--log : option inconnue « {o} »")),
            }
        }
    }
    // --pid file=<chemin>
    if let Some(p) = pid {
        for (k, v) in parse_kv(&p)? {
            match k.as_str() {
                "file" => s.pid_file = Some(PathBuf::from(need_value(&k, v)?)),
                "fd" => return Err(unsupported("--pid fd=")),
                o => return Err(format!("--pid : option inconnue « {o} »")),
            }
        }
    }
    // --flags [not-need-init][,startup-clear|startup-state|startup-none][,disable-auto-shutdown]
    if let Some(f) = flags {
        for (k, v) in parse_kv(&f)? {
            if v.is_some() {
                return Err(format!("--flags : « {k} » ne prend pas de valeur"));
            }
            match k.as_str() {
                "not-need-init" => s.need_init = false,
                "startup-clear" => s.startup = Startup::Clear,
                "startup-state" => s.startup = Startup::State,
                "startup-none" => s.startup = Startup::None,
                "startup-deactivated" => {
                    return Err("--flags startup-deactivated n'existe pas en TPM 2.0".into())
                }
                "disable-auto-shutdown" => s.disable_auto_shutdown = true,
                o => return Err(format!("--flags : option inconnue « {o} »")),
            }
        }
    }
    // --locality [reject-locality-4][,allow-set-locality]
    if let Some(l) = locality {
        for (k, v) in parse_kv(&l)? {
            if v.is_some() {
                return Err(format!("--locality : « {k} » ne prend pas de valeur"));
            }
            match k.as_str() {
                "reject-locality-4" => s.reject_locality_4 = true,
                // SetLocality par commande TPM (extension vtpm-proxy de Linux) : sans objet ici.
                "allow-set-locality" => {}
                o => return Err(format!("--locality : option inconnue « {o} »")),
            }
        }
    }
    Ok(Action::Run(Box::new(s)))
}

pub const HELP: &str = "\
Usage : fv-tpmd [socket] --tpm2 [options]

TPM 2.0 virtuel de Ferrovisor (libtpms lié en statique). Remplaçant de `swtpm socket`.

  --tpm2                      obligatoire
  --tpmstate dir=<dossier>[,mode=0…][,lock]
  --ctrl type=unixio,path=<socket>[,mode=0…][,terminate]
  --log file=<chemin|->[,level=n][,prefix=…][,truncate]
  --pid file=<chemin>
  -t, --terminate             s'arrêter quand le canal de données se ferme
  --flags [not-need-init][,startup-clear|startup-state|startup-none][,disable-auto-shutdown]
  --locality [reject-locality-4]
  --print-capabilities        affiche les capacités (JSON)
  --print-states              affiche les fichiers d'état présents (JSON)
  --version, -h
";

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn run(s: &str) -> Settings {
        match parse(&a(s)).unwrap() {
            Action::Run(s) => *s,
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn les_arguments_de_ferrovisor() {
        // Exactement ce que produit `build_swtpm_args` (fv-backend).
        let s = run(
            "socket --tpm2 --tpmstate dir=/v/tpm --ctrl type=unixio,path=/v/run/tpm.sock \
             --log file=/v/logs/swtpm.log --pid file=/v/run/swtpm.pid --terminate",
        );
        assert_eq!(s.tpmstate, PathBuf::from("/v/tpm"));
        assert_eq!(
            s.ctrl,
            Some(CtrlSpec {
                path: "/v/run/tpm.sock".into(),
                mode: 0o600,
                terminate: false
            })
        );
        assert!(s.terminate && s.need_init);
        assert_eq!(s.log_file.as_deref(), Some("/v/logs/swtpm.log"));
        assert_eq!(s.pid_file, Some(PathBuf::from("/v/run/swtpm.pid")));
        assert_eq!(s.startup, Startup::None);
    }

    #[test]
    fn options_diverses() {
        let s = run(
            "--tpm2 --tpmstate dir=/d,mode=0600,lock --ctrl=type=unixio,path=/c,mode=0660,terminate \
             --flags not-need-init,startup-clear,disable-auto-shutdown --locality reject-locality-4 \
             --log file=-,level=5,prefix=x:,truncate",
        );
        assert_eq!(s.state_mode, Some(0o600));
        assert!(s.lock && !s.need_init && s.disable_auto_shutdown && s.reject_locality_4);
        assert_eq!(s.startup, Startup::Clear);
        let c = s.ctrl.unwrap();
        assert!(c.terminate);
        assert_eq!(c.mode, 0o660);
        assert_eq!(s.log_prefix, "x:");
        assert!(s.log_truncate);
    }

    #[test]
    fn virgule_double_et_valeurs_vides() {
        let kv = parse_kv("dir=/a,,b,lock").unwrap();
        assert_eq!(
            kv,
            [
                ("dir".to_string(), Some("/a,b".to_string())),
                ("lock".to_string(), None)
            ]
        );
        assert!(parse_kv("a,,b,").is_err());
    }

    #[test]
    fn options_refusees_clairement() {
        for o in [
            "--tpm2 --key file=k --tpmstate dir=/d --ctrl type=unixio,path=/c",
            "--tpm2 --profile name=x --tpmstate dir=/d --ctrl type=unixio,path=/c",
            "--tpm2 -d --tpmstate dir=/d --ctrl type=unixio,path=/c",
            "--tpm2 --server type=tcp --tpmstate dir=/d --ctrl type=unixio,path=/c",
            "--tpm2 --tpmstate dir=/d --ctrl type=tcp,port=1",
            "--tpm2 --tpmstate dir=/d --ctrl type=unixio,path=/c,fd=3",
            "--tpm2 --tpmstate dir=/d --ctrl type=unixio,path=/c --flags startup-deactivated",
        ] {
            assert!(parse(&a(o)).is_err(), "{o}");
        }
        // Sans --tpm2, sans état, sans canal de contrôle.
        assert!(parse(&a("--tpmstate dir=/d --ctrl type=unixio,path=/c")).is_err());
        assert!(parse(&a("--tpm2 --ctrl type=unixio,path=/c")).is_err());
        assert!(parse(&a("--tpm2 --tpmstate dir=/d")).is_err());
        assert!(parse(&a(
            "--tpm2 --tpmstate dir=/d --ctrl type=unixio,path=/c extra"
        ))
        .is_err());
        assert!(parse(&a(
            "--tpm2 --tpmstate dir=/d,mode=99 --ctrl type=unixio,path=/c"
        ))
        .is_err());
        assert!(parse(&a("--tpm2 --tpmstate")).is_err());
        assert!(parse(&a("--wat")).is_err());
    }

    #[test]
    fn actions_simples() {
        assert_eq!(parse(&a("--version")).unwrap(), Action::Version);
        assert_eq!(parse(&a("-h")).unwrap(), Action::Help);
        assert_eq!(
            parse(&a("socket --tpm2 --print-capabilities")).unwrap(),
            Action::PrintCapabilities
        );
        assert!(matches!(
            parse(&a("--tpm2 --tpmstate dir=/d --print-states")).unwrap(),
            Action::PrintStates(_)
        ));
    }
}
