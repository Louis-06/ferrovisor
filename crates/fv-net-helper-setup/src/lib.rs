//! Installateur de l'assistant réseau privilégié (étape 19d) : remplace `install-net-helper.sh` et
//! `uninstall-net-helper.sh`, **sans shell**. Ce programme tourne en root (lancé par l'app via
//! l'invite d'administrateur de macOS, ou par `sudo` à la main) : il est écrit pour être relu.
//!
//! Principes de sécurité :
//! * chemins absolus fixes (`fv-net-proto`), aucun chemin ni réglage pris dans l'environnement
//!   (le script lisait `SUDO_UID` : ici `--uid` est obligatoire) ; programmes externes lancés
//!   par chemin absolu avec un environnement vide ;
//! * tout fichier est ouvert relativement à un descripteur de dossier, avec `O_NOFOLLOW` : un lien
//!   symbolique n'est jamais suivi (refus) ; écriture atomique (fichier temporaire `O_EXCL` puis
//!   `renameat`) ;
//! * le binaire à installer est lu **une seule fois** en mémoire, vérifié (Mach-O arm64, aucune
//!   bibliothèque hors du système, appel à vmnet) puis écrit : ce qui est contrôlé est exactement ce
//!   qui est installé, et l'empreinte SHA-256 du fichier installé est relue et comparée ;
//! * `--dry-run` affiche les actions sans rien modifier (ni droits root, ni `launchctl`).

pub mod cli;
pub mod fsops;
pub mod macho;
pub mod plan;
pub mod run;
