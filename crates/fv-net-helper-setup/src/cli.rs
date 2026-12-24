//! Ligne de commande de `fv-net-helper-setup`.

use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Install {
        binary: Option<PathBuf>,
        /// `fv-netd` à autoriser.
        client: Option<PathBuf>,
        uid: u32,
        no_sandbox: bool,
        dry_run: bool,
    },
    Uninstall {
        purge_logs: bool,
        dry_run: bool,
    },
    Version,
    Help,
}

pub const USAGE: &str = "usage :
  fv-net-helper-setup install --uid N [--binary CHEMIN] [--client CHEMIN] [--no-sandbox] [--dry-run]
  fv-net-helper-setup uninstall [--purge-logs] [--dry-run]
  fv-net-helper-setup --version

install   installe ou met à jour l'assistant réseau (root requis, sauf avec --dry-run).
          --uid est obligatoire (aucune variable d'environnement n'est lue) ; sans --binary,
          le binaire fv-net-helper est cherché à côté de ce programme. --client : le fv-netd seul
          autorisé à demander une interface (par défaut, celui de la même app). Il est reconnu à sa
          signature : à refaire quand l'app change.
uninstall retire l'assistant ; le journal est conservé sauf avec --purge-logs.
--dry-run affiche les actions prévues sans rien modifier.";

/// Analyse des arguments (sans le nom du programme).
pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut it = args.iter();
    let Some(first) = it.next() else {
        return Ok(Command::Help);
    };
    match first.as_str() {
        "--version" => Ok(Command::Version),
        "--help" | "-h" => Ok(Command::Help),
        "install" => {
            let mut client = None;
            let (mut binary, mut uid, mut no_sandbox, mut dry_run) = (None, None, false, false);
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--binary" => {
                        binary = Some(PathBuf::from(
                            it.next().ok_or("--binary demande un chemin")?,
                        ))
                    }
                    "--client" => {
                        client = Some(PathBuf::from(
                            it.next().ok_or("--client demande un chemin")?,
                        ))
                    }
                    "--uid" => {
                        let v = it.next().ok_or("--uid demande un nombre")?;
                        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(format!("uid de l'utilisateur autorisé illisible : {v}"));
                        }
                        uid = Some(
                            v.parse::<u32>()
                                .map_err(|_| format!("uid trop grand : {v}"))?,
                        );
                    }
                    "--no-sandbox" => no_sandbox = true,
                    "--dry-run" => dry_run = true,
                    o => return Err(format!("option inconnue : {o}")),
                }
            }
            let uid = uid.ok_or("uid de l'utilisateur autorisé inconnu : --uid N")?;
            if uid == 0 {
                return Err("l'utilisateur autorisé ne peut pas être root".into());
            }
            Ok(Command::Install {
                binary,
                client,
                uid,
                no_sandbox,
                dry_run,
            })
        }
        "uninstall" => {
            let (mut purge_logs, mut dry_run) = (false, false);
            for a in it {
                match a.as_str() {
                    "--purge-logs" => purge_logs = true,
                    "--dry-run" => dry_run = true,
                    o => return Err(format!("option inconnue : {o}")),
                }
            }
            Ok(Command::Uninstall {
                purge_logs,
                dry_run,
            })
        }
        o => Err(format!("commande inconnue : {o}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Command, String> {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn install_complet() {
        assert_eq!(
            p(&[
                "install",
                "--uid",
                "501",
                "--binary",
                "/a b/fv",
                "--client",
                "/a b/fv-netd",
                "--no-sandbox",
                "--dry-run"
            ])
            .unwrap(),
            Command::Install {
                binary: Some("/a b/fv".into()),
                client: Some("/a b/fv-netd".into()),
                uid: 501,
                no_sandbox: true,
                dry_run: true
            }
        );
    }

    #[test]
    fn uid_obligatoire_numerique_et_non_nul() {
        assert!(p(&["install"]).unwrap_err().contains("--uid"));
        assert!(p(&["install", "--uid", "0"]).is_err());
        assert!(p(&["install", "--uid", "12a"]).is_err());
        assert!(p(&["install", "--uid", "-1"]).is_err());
        assert!(p(&["install", "--uid", ""]).is_err());
        assert!(p(&["install", "--uid", "99999999999"]).is_err());
        assert!(p(&["install", "--uid"]).is_err());
    }

    #[test]
    fn options_inconnues_refusees() {
        assert!(p(&["install", "--uid", "5", "--sudo"]).is_err());
        assert!(p(&["uninstall", "--force"]).is_err());
        assert!(p(&["rm"]).is_err());
    }

    #[test]
    fn desinstallation_et_aide() {
        assert_eq!(
            p(&["uninstall", "--purge-logs"]).unwrap(),
            Command::Uninstall {
                purge_logs: true,
                dry_run: false
            }
        );
        assert_eq!(p(&[]).unwrap(), Command::Help);
        assert_eq!(p(&["--version"]).unwrap(), Command::Version);
    }
}
