//! `fvctl` : CLI de pilotage de Ferrovisor.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use fv_core::{CoreError, CreateRequest, DisplayFrontend, Manager, StartOptions, VmInfo};
use serde_json::json;

#[macro_use]
mod langue;
mod images;

#[derive(Parser)]
#[command(
    name = "fvctl",
    version,
    about = "Pilotage des machines virtuelles Ferrovisor"
)]
struct Cli {
    /// Sortie au format JSON (pour les scripts)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

/// Ligne de commande avec une aide entièrement en français (clap n'a que des textes anglais pour
/// `-h`, `--version`, la sous-commande `help` et les titres « Usage » et « Commands »).
fn localized_command() -> clap::Command {
    localized_command_with(&|s| fv_i18n::tr(s))
}

/// [`localized_command`] avec la traduction à appliquer à chaque texte de l'aide (les `///` et les
/// textes ci-dessous restent en français dans le code).
fn localized_command_with(tr: &dyn Fn(&str) -> String) -> clap::Command {
    /// `&'static str` exigé par clap pour les titres ; quelques mots, une fois par exécution.
    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }
    /// Traduit les descriptions d'une commande, de ses arguments et de ses sous-commandes. Avec
    /// `mut_args` (sur place), qui ne change pas l'ordre des positionnels.
    fn translate(mut cmd: clap::Command, tr: &dyn Fn(&str) -> String) -> clap::Command {
        if let Some(a) = cmd.get_about().map(ToString::to_string) {
            cmd = cmd.about(tr(&a));
        }
        if let Some(a) = cmd.get_long_about().map(ToString::to_string) {
            cmd = cmd.long_about(tr(&a));
        }
        cmd = cmd.mut_args(|mut a| {
            if let Some(h) = a.get_help().map(ToString::to_string) {
                a = a.help(tr(&h));
            }
            if let Some(h) = a.get_long_help().map(ToString::to_string) {
                a = a.long_help(tr(&h));
            }
            a
        });
        let names: Vec<String> = cmd
            .get_subcommands()
            .map(|s| s.get_name().to_string())
            .collect();
        for n in names {
            cmd = cmd.mut_subcommand(n, |s| translate(s, tr));
        }
        cmd
    }
    /// Description par défaut d'un argument resté sans texte, d'après son nom (mêmes mots partout).
    fn default_help(id: &str) -> Option<&'static str> {
        Some(match id {
            "vm" => "Nom de la VM",
            "name" => "Nom de la VM",
            "new_name" => "Nom de la nouvelle VM",
            "id" => "Identifiant (voir la commande `list`)",
            "network" => "Nom du réseau",
            "n" => "Numéro de la carte, à partir de 1 (comme dans l'app)",
            "nic" => "Numéro de la carte, à partir de 1 (comme dans l'app)",
            "mac" => "Adresse MAC de la carte (52:54:00:…)",
            "ip" => "Adresse IPv4",
            "proto" => "Protocole : `tcp` ou `udp`",
            "port" => "Port",
            "mode" => "Mode",
            "action" => "Action (voir la description de la commande)",
            "target" => "Cible : nom de VM, ou réseau (voir l'aide de la commande)",
            "snapshot" => "Nom de l'instantané",
            "description" => "Description libre",
            "file" => "Fichier de destination",
            "files" => "Fichiers",
            "folder" => "Dossier du Mac",
            "keys" => "Touches (noms de touches, ex. : shift f10)",
            "text" => "Texte",
            "yes" => "Ne demande pas de confirmation",
            "overwrite" => "Remplace le fichier s'il existe",
            "remove" => "Supprime aussi le tampon",
            "copy" => "Copie le résultat dans le presse-papiers du Mac",
            "token_stdin" => "Lit le jeton sur l'entrée standard (jamais en argument)",
            "lines" => "Nombre de lignes à afficher",
            "snaplen" => "Octets conservés par paquet",
            "seq" => "Numéro du paquet",
            "comment" => "Commentaire de la règle",
            "inbound" => "Politique pour le trafic entrant : `allow` ou `block`",
            "out" => "Politique pour le trafic sortant : `allow` ou `block`",
            "width" => "Largeur en pixels",
            "height" => "Hauteur en pixels",
            "size" => "Taille",
            "percent" => "Pourcentage",
            "x" => "Coordonnée horizontale",
            "y" => "Coordonnée verticale",
            "args" => "Arguments de la commande (voir son aide)",
            _ => return None,
        })
    }
    fn walk(cmd: clap::Command, root: bool, tr: &dyn Fn(&str) -> String) -> clap::Command {
        let usage = tr("Utilisation :");
        let mut cmd = cmd
            .help_template(format!(
                "{{about-with-newline}}\n{usage} {{usage}}\n\n{{all-args}}{{after-help}}"
            ))
            .subcommand_help_heading(leak(tr("Commandes")))
            .subcommand_value_name(leak(tr("COMMANDE")))
            .mut_arg("help", |a| {
                a.help(tr("Affiche l'aide (résumé)"))
                    .long_help(tr("Affiche l'aide complète"))
            });
        if root {
            cmd = cmd.mut_arg("version", |a| a.help(tr("Affiche la version")));
        }
        let names: Vec<String> = cmd
            .get_subcommands()
            .map(|s| s.get_name().to_string())
            .collect();
        for n in names {
            cmd = if n == "help" {
                cmd.mut_subcommand(n, |s| {
                    s.about(tr("Affiche cette aide ou celle d'une sous-commande"))
                })
            } else {
                cmd.mut_subcommand(n, |s| walk(s, false, tr))
            };
        }
        cmd
    }
    /// Textes par défaut des arguments restés sans description. Avec `mut_args` (sur place) et non
    /// `mut_arg`, qui retire l'argument et le remet en fin de liste : l'ordre des positionnels en
    /// était changé (`fvctl status vm` prenait `vm` pour la valeur de `--json`).
    fn fill_defaults(cmd: clap::Command) -> clap::Command {
        let mut cmd = cmd.mut_args(|a| {
            let empty = a
                .get_help()
                .map_or(true, |h| h.to_string().trim().is_empty());
            match default_help(a.get_id().as_str()) {
                Some(h) if empty => a.help(h),
                _ => a,
            }
        });
        let names: Vec<String> = cmd
            .get_subcommands()
            .map(|s| s.get_name().to_string())
            .collect();
        for n in names {
            cmd = cmd.mut_subcommand(n, fill_defaults);
        }
        cmd
    }
    let mut cmd = translate(fill_defaults(Cli::command()), tr);
    cmd.build();
    walk(cmd, true, tr)
}

#[derive(Subcommand)]
enum UsbCommand {
    /// Appareils branchés au Mac, et ceux que la VM utilise déjà
    List { name: Option<String> },
    /// Branche un appareil à une VM en marche (un disque quitte le Mac pendant ce temps)
    Attach {
        name: String,
        /// Identifiant donné par `fvctl usb list`
        id: String,
    },
    /// Rend un appareil au Mac
    Detach { name: String, id: String },
    /// Prises USB de la VM : `on` ou `off`, VM arrêtée. Sans argument, affiche le réglage
    Ports {
        name: String,
        /// `on` ou `off`
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Liste les VM
    List,
    /// Crée une VM
    Create {
        /// Nom de la VM ([A-Za-z0-9 _-], 64 caractères max)
        name: String,
        /// Image ISO d'installation
        #[arg(long)]
        iso: Option<PathBuf>,
        /// Nombre de vCPU (défaut : 4)
        #[arg(long)]
        cpus: Option<u32>,
        /// Mémoire en Mio (défaut : 6144)
        #[arg(long)]
        memory: Option<u64>,
        /// Taille du disque en Gio (défaut : 64)
        #[arg(long)]
        disk: Option<u64>,
        /// Secure Boot : `auto` (défaut : actif si le firmware Ferrovisor est construit),
        /// `on` (exigé) ou `off` (firmware de Homebrew, sans Secure Boot)
        #[arg(long, default_value = "auto")]
        secure_boot: String,
        /// Windows, 3D activée toute seule une fois Windows installé : `auto` (défaut : si ce Mac le
        /// permet sans couper Secure Boot), `on` (exigé) ou `off`
        #[arg(long, default_value = "auto")]
        gpu3d: String,
        /// Installation entièrement automatique (exige --iso). Windows : disque partitionné,
        /// compte local « ferrovisor » sans mot de passe, outils et agent installés ; la VM
        /// s'éteint à la fin (puis `fvctl eject` et `fvctl start`). Linux (Debian, Kali, Ubuntu
        /// Server, Fedora ; --user et un mot de passe exigés) : suivi par `fvctl install NOM watch`
        #[arg(long, requires = "iso")]
        unattended: bool,
        /// Système invité : `windows` (défaut) ou `linux` (étape 16a : moteur natif, UEFI,
        /// virtio ; sans TPM, sans outils Windows)
        #[arg(long, default_value = "windows")]
        os: String,
        /// Linux : image disque cloud préinstallée (qcow2 ou brut ; convertie en brut dans le
        /// bundle). Exige --user et un mot de passe ; cloud-init crée le compte au premier
        /// démarrage (média `cidata` généré par Ferrovisor)
        #[arg(long, conflicts_with = "iso")]
        image: Option<PathBuf>,
        /// Linux : image cloud officielle du catalogue pour --distro (ubuntu, debian, fedora, kali) :
        /// téléchargée si elle n'est pas dans le cache (`fvctl images list`), somme vérifiée, puis
        /// comme --image. Exige --user et un mot de passe.
        #[arg(long, conflicts_with_all = ["iso", "image"])]
        cloud: bool,
        /// Linux (--cloud) : version du catalogue (défaut : la plus récente de la distribution)
        #[arg(long = "version", requires = "cloud")]
        distro_version: Option<String>,
        /// Linux : distribution (ubuntu, debian, fedora, kali, alpine, other)
        #[arg(long, default_value = "other")]
        distro: String,
        /// Linux (image cloud) : bureau graphique installé au premier démarrage depuis les dépôts
        /// officiels : `none` (défaut), `default` (celui de la distribution : GNOME pour Ubuntu,
        /// Debian et Fedora, Xfce pour Kali), `gnome` ou `xfce`. Compter 20 Gio de disque et
        /// 4 Gio de mémoire au moins ; l'installation dure quelques minutes et se suit par
        /// `fvctl agent NOM info`.
        #[arg(long, default_value = "none")]
        desktop: String,
        /// Linux (--desktop) : pas d'ouverture de session automatique du compte
        #[arg(long)]
        no_autologin: bool,
        /// Linux (image cloud) : langue de l'invité (`fr_FR`, `en_GB`…). Défaut : celle du Mac
        #[arg(long)]
        locale: Option<String>,
        /// Linux (image cloud) : fuseau horaire IANA de l'invité (`Europe/Paris`). Défaut : celui du Mac
        #[arg(long)]
        timezone: Option<String>,
        /// Linux (image cloud) : disposition de clavier XKB de l'invité (`fr`, `us`, `de`…). Défaut :
        /// celle du Mac
        #[arg(long)]
        keyboard: Option<String>,
        /// Linux (image cloud) : ne règle ni langue, ni fuseau, ni clavier (ceux de l'image)
        #[arg(long)]
        no_regional: bool,
        /// Linux (image cloud) : nom du compte créé au premier démarrage
        #[arg(long)]
        user: Option<String>,
        /// Linux (image cloud) : lit le mot de passe du compte sur l'entrée standard (jamais en
        /// argument : il serait visible dans `ps`). Seul son hachage est enregistré.
        #[arg(long)]
        password_stdin: bool,
        /// Linux (image cloud) : lit le mot de passe dans un fichier (première ligne)
        #[arg(long, conflicts_with = "password_stdin")]
        password_file: Option<PathBuf>,
    },
    /// Images cloud Linux du catalogue : liste, téléchargement vérifié, suppression du cache
    #[command(alias = "image")]
    Images {
        #[command(subcommand)]
        command: ImagesCommand,
    },
    /// Affiche la fin du journal de la console série d'une VM (logs/serial.log), pour les tests
    /// et le diagnostic d'un invité sans écran utilisable (Linux)
    Serial {
        name: String,
        /// Nombre de lignes à afficher (défaut : 40 ; 0 = tout)
        #[arg(long, short = 'n', default_value_t = 40)]
        lines: usize,
        /// Retire les séquences d'échappement VT100
        #[arg(long)]
        plain: bool,
    },
    /// Démarre une VM jetable sous le VMM natif, attend le shell UEFI sur la console série, mesure
    /// le temps de démarrage puis supprime la VM (phase 10a ; ne touche aucune autre VM)
    NativeSmoke {
        /// Nombre de vCPU
        #[arg(long, default_value_t = 1)]
        cpus: u32,
        /// Mémoire en Mio
        #[arg(long, default_value_t = 1024)]
        memory: u64,
        /// Délai maximal en secondes
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Conserve le dossier de la VM (diagnostic)
        #[arg(long)]
        keep: bool,
    },
    /// Démarre une VM
    Start {
        name: String,
        /// Affiche les commandes sans rien lancer
        #[arg(long)]
        dry_run: bool,
        /// N'appuie pas automatiquement sur une touche pour l'installateur
        #[arg(long)]
        no_autokey: bool,
        /// Installation automatique : rend la main tout de suite, sans surveiller la fin de
        /// l'installation (éjection de l'ISO et redémarrage : au prochain `start`)
        #[arg(long)]
        no_wait: bool,
        /// Installation interrompue : efface le disque et recommence sans demander
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Retire l'ISO d'installation et le média unattend (VM arrêtée)
    Eject { name: String },
    /// Accélération 3D (expérimental) : `virtio` (2D, défaut) ou `virgl` (3D : pile virglrenderer,
    /// DXMT et MoltenVK, pilote viogpu3d dans Windows : voir `fvctl agent <vm> gpu-driver`). VM
    /// arrêtée ; effet au prochain démarrage. Sans argument, affiche le réglage et l'état de
    /// l'opération automatique. `resume` reprend sur une VM en marche l'opération armée
    /// (installation ou désinstallation) restée en plan ; `retry` relance l'installation après un
    /// échec (VM en marche, agent connecté).
    ///
    /// `--auto-driver` (l'équivalent de l'interrupteur de l'app) : avec `virgl`, passe en 3D et arme
    /// l'installation du pilote, qu'un `fvctl start` mène seul dès que l'agent est connecté. Le
    /// pilote livré est signé par Microsoft : Secure Boot reste actif, sans mode test. Seul un paquet
    /// signé par un certificat de test (ancien pilote `target/guest/viogpu3d-arm64-precedent`, ou
    /// paquet construit soi-même) COUPE Secure Boot et passe Windows en mode test (filigrane « Mode
    /// test »). Avec `virtio`, désinstalle le pilote (la VM est démarrée si besoin), arrête Windows
    /// et repasse en 2D.
    Gpu {
        name: String,
        /// `virtio`, `virgl`, `resume` ou `retry`
        mode: Option<String>,
        /// Installe / désinstalle le pilote 3D tout seul (voir ci-dessus)
        #[arg(long)]
        auto_driver: bool,
        /// Avec `virtio --auto-driver` : réactive Secure Boot une fois la 3D coupée, s'il avait été
        /// coupé pour elle
        #[arg(long)]
        restore_secure_boot: bool,
    },
    /// Fige une VM : elle garde sa mémoire et ne consomme plus de processeur (`resume` la relance)
    Pause { name: String },
    /// Relance une VM en pause, ou reprend une VM suspendue
    Resume { name: String },
    /// Enregistre la mémoire de la VM sur le disque puis l'éteint : le démarrage suivant la reprend
    /// où elle en était. Impossible avec la 3D (utilisez `pause`)
    Suspend {
        name: String,
        /// VM déjà suspendue : abandonne la mémoire enregistrée (démarrage normal ensuite)
        #[arg(long)]
        discard: bool,
    },
    /// Matériel d'une VM : processeurs, mémoire, taille du disque. VM arrêtée. Le disque ne fait que
    /// grandir ; la partition du système est étendue au démarrage suivant par l'agent. Sans option,
    /// affiche les valeurs.
    Hardware {
        name: String,
        /// Nombre de vCPU
        #[arg(long)]
        cpus: Option<u32>,
        /// Mémoire en Mio
        #[arg(long)]
        memory: Option<u64>,
        /// Taille du disque en Gio
        #[arg(long)]
        disk: Option<u64>,
    },
    /// Carte son de la VM (sortie sur les haut-parleurs du Mac ; micro : `microphone`) : `on` ou `off`, VM
    /// arrêtée. Sans argument, affiche le réglage.
    Audio {
        name: String,
        /// `on` ou `off`
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Appareils USB du Mac dans une VM : manettes, clés et disques
    #[command(subcommand)]
    Usb(UsbCommand),
    /// Virtualisation imbriquée (KVM dans une VM Linux) : `on` ou `off`, VM arrêtée
    ///
    /// Expérimental. Demande une puce M3 ou plus récente. La VM ne peut alors ni être suspendue, ni
    /// avoir d'instantané pris en marche.
    Nested {
        name: String,
        /// `on` ou `off`
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Micro du Mac dans la VM : `on` ou `off`, VM arrêtée. Sans argument, affiche le réglage
    ///
    /// La VM n'entend que du silence tant que macOS n'a pas autorisé le micro pour le programme qui
    /// l'a démarrée. Le plus simple : activer le micro et démarrer la VM depuis l'app.
    Microphone {
        name: String,
        /// `on` ou `off`
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Rapport de diagnostic à joindre à un signalement, sans nom, adresse ni chemin personnel
    Diagnostic {
        /// Fichier à écrire (absent : affiche le rapport)
        file: Option<PathBuf>,
    },
    /// Cherche une version plus récente sur la page GitHub du projet
    Update {
        /// Télécharge aussi son image disque et vérifie sa somme (rien n'est installé)
        #[arg(long)]
        download: bool,
    },
    /// Démarrage d'une VM par l'app à l'ouverture de session du Mac (sans argument, affiche le
    /// réglage)
    LoginStart {
        name: String,
        /// `on` ou `off`
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Réglages d'écran d'une VM (étape 20a) : sans option, affiche le réglage. `--mode fit`
    /// (défaut : la résolution suit la fenêtre de l'app) ou `fixed` (résolution imposée,
    /// `--resolution`). VM arrêtée : pris au prochain démarrage (annoncé par l'EDID du GPU
    /// virtio). VM en marche : appliqué à chaud (évènement de configuration du GPU virtio, puis
    /// repli par l'agent) ; l'échelle de l'invité (`--scale`) passe par l'agent.
    Display {
        name: String,
        /// `fit` (ajusté à la fenêtre) ou `fixed` (résolution fixe)
        #[arg(long)]
        mode: Option<String>,
        /// Résolution LARGEURxHAUTEUR (largeur arrondie à un multiple de 8 ; 640x480 à 5120x2880,
        /// 3840x2400 pixels au plus) ; implique `--mode fixed` si le mode n'est pas donné
        #[arg(long)]
        resolution: Option<String>,
        /// Haute résolution (Retina) en mode `fit` : `on` ou `off`
        #[arg(long)]
        retina: Option<String>,
        /// Échelle de l'invité en % (100, 125, 150, 200) ou `auto`
        #[arg(long)]
        scale: Option<String>,
        /// N'applique pas à chaud (réglage seulement enregistré)
        #[arg(long)]
        no_apply: bool,
    },
    /// Capture l'écran d'une VM en cours dans un fichier PNG
    Screenshot { name: String, file: PathBuf },
    /// Envoie une combinaison de touches (noms de touches, ex. : shift f10)
    SendKey {
        name: String,
        #[arg(required = true, num_args = 1..)]
        keys: Vec<String>,
    },
    /// Arrête une VM (extinction ACPI par défaut)
    Stop {
        name: String,
        /// Arrêt immédiat, sans prévenir l'invité
        #[arg(long)]
        force: bool,
    },
    /// Affiche l'état d'une VM
    Status { name: String },
    /// Réseaux virtuels : types, baux DHCP, redirections, câble, qualité du lien, sortie imposée, statistiques
    ///
    /// Types : Partagé (Internet par le Mac), Interne, Isolé, Pont et Hôte seul (ces deux derniers
    /// exigent l'assistant réseau). Voir aussi : `fvctl vm-nic` (cartes d'une VM), `fvctl firewall`
    /// (pare-feu d'une carte), `fvctl capture` (analyseur de trafic), `fvctl net-helper` (assistant
    /// privilégié) et `fvctl tunnel` (Cloudflare, Tailscale).
    Network {
        #[command(subcommand)]
        command: NetworkCommand,
    },
    /// Tunnels Cloudflare et Tailscale vers un service d'une VM (outils installés par vous :
    /// `cloudflared`, `tailscale`). Cloudflare rend le service PUBLIC sur Internet (HTTP/HTTPS).
    Tunnel {
        #[command(subcommand)]
        command: TunnelCommand,
    },
    /// Assistant réseau privilégié (ponts, hôte seul) : `status`, `install-command`,
    /// `uninstall-command`, `interfaces`. N'exécute jamais sudo : affiche les commandes à lancer.
    NetHelper {
        #[command(subcommand)]
        command: NetHelperCommand,
    },
    /// Pare-feu d'une carte réseau (VM arrêtée ou en marche, appliqué à chaud)
    Firewall {
        vm: String,
        /// Numéro de la carte, à partir de 1 comme dans l'app (défaut 1 ; 0 est accepté comme
        /// synonyme de 1 pour les scripts écrits avant la numérotation à partir de 1)
        #[arg(long, default_value_t = 1)]
        nic: usize,
        #[command(subcommand)]
        command: FirewallCommand,
    },
    /// Capture de trafic façon Wireshark (fv-netd) : `capture start|list|stop|remove|show|export|live`
    Capture {
        #[command(subcommand)]
        command: CaptureCommand,
    },
    /// Cartes réseau d'une VM arrêtée : `fvctl vm-nic <vm> list|add <réseau>|remove <n>|set <n> <réseau>`
    VmNic {
        vm: String,
        #[command(subcommand)]
        command: NicCommand,
    },
    /// Supprime une VM et son disque
    Delete {
        name: String,
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Média « Outils Ferrovisor » : pilotes invité (virtio) et script d'installation
    Tools {
        #[command(subcommand)]
        command: ToolsCommand,
    },
    /// Média de première configuration (`cidata`, contient le hachage du mot de passe) d'une VM
    /// Linux : `status` ou `detach`
    Cidata {
        vm: String,
        #[command(subcommand)]
        command: CidataCommand,
    },
    /// Reconnaît une ISO d'installateur Linux (Debian, Kali, Ubuntu Server, Fedora) : lecture
    /// seule, rien n'est modifié ni téléchargé
    IsoInfo {
        /// Fichier ISO à reconnaître (lu en lecture seule)
        iso: PathBuf,
    },
    /// Installation automatique d'une VM Linux depuis une ISO : `status`, `log`, `watch`,
    /// `retry`, `manual`, `cancel`
    Install {
        vm: String,
        #[command(subcommand)]
        command: InstallCommand,
    },
    /// Dossier du Mac partagé avec la VM (Windows : lecteur Z:, via Samba ; Linux : /media/ferrovisor-Mac, via virtio-fs ou Samba)
    Share {
        vm: String,
        #[command(subcommand)]
        command: ShareCommand,
    },
    /// Instantanés d'une VM (disque + UEFI + TPM, avec la mémoire si la VM tourne)
    Snapshot {
        vm: String,
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Écrit une VM arrêtée dans un seul fichier `.ferrovisor`, sans ses instantanés
    Export {
        vm: String,
        /// Fichier à créer (par défaut `<vm>.ferrovisor` dans le dossier courant)
        file: Option<PathBuf>,
    },
    /// Crée une VM à partir d'un fichier `.ferrovisor`
    Import {
        file: PathBuf,
        /// Nom de la VM (par défaut celui d'origine)
        #[arg(long)]
        name: Option<String>,
    },
    /// Nombre d'écrans de la VM, chacun dans sa fenêtre (VM arrêtée pour le changer ; sans valeur : l'affiche)
    Screens {
        vm: String,
        /// 1, 2 ou 3
        #[arg(value_parser = clap::value_parser!(u32).range(1..=3))]
        count: Option<u32>,
    },
    /// Clone une VM arrêtée (copie instantanée APFS) sous un nouveau nom
    Clone {
        vm: String,
        new_name: String,
        /// Garde les instantanés de la VM d'origine dans le clone
        #[arg(long)]
        keep_snapshots: bool,
        /// Réinitialise le TPM (par défaut il est copié). Avec BitLocker actif, Windows
        /// demandera la clé de récupération au premier démarrage du clone.
        #[arg(long)]
        fresh_tpm: bool,
        /// Clone l'état d'un instantané (nom ou identifiant) au lieu de l'état actuel
        #[arg(long)]
        snapshot: Option<String>,
        /// Le clone est un modèle
        #[arg(long)]
        template: bool,
    },
    /// Modèle : une VM arrêtée qui ne démarre plus et sert à en créer d'autres (`fvctl clone`). Sans argument,
    /// affiche l'état
    Template {
        vm: String,
        /// `on` : transforme en modèle, `off` : retransforme en VM
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Firmware UEFI d'une VM et Secure Boot (phase 8) : `fvctl firmware <vm> secure-boot
    /// on|off|status` (VM arrêtée ; jamais appliqué automatiquement à une VM existante)
    Firmware {
        vm: String,
        #[command(subcommand)]
        command: FirmwareCommand,
    },
    /// Clés Secure Boot de Ferrovisor (PK, KEK, signature de pilotes) et certificats Microsoft
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
    },
    /// Dialogue avec l'agent invité d'une VM en marche (débogage)
    Agent {
        vm: String,
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Vérifie que les outils nécessaires sont installés
    Doctor,
}

#[derive(Subcommand)]
enum NetHelperCommand {
    /// État de l'assistant (installé ? prêt ? version, bac à sable)
    Status,
    /// Affiche la commande d'installation (sudo, à lancer vous-même)
    InstallCommand {
        /// Installe l'assistant SANS bac à sable (diagnostic seulement)
        #[arg(long)]
        no_sandbox: bool,
    },
    /// Affiche la commande de désinstallation (sudo, à lancer vous-même)
    UninstallCommand {
        /// Supprime aussi le journal
        #[arg(long)]
        purge_logs: bool,
    },
    /// Interfaces physiques utilisables pour un pont (lecture seule), adaptateurs USB repérés
    Interfaces,
}

#[derive(Subcommand)]
enum NetworkCommand {
    /// Liste les réseaux (type, sous-réseau, cartes connectées, baux)
    List,
    /// Crée un réseau
    Create {
        name: String,
        /// `shared` (Partagé : Internet par le Mac), `internal` (VM entre elles, DHCP),
        /// `isolated` (VM entre elles ; DHCP seulement avec --dhcp), `bridge` (pont sur une
        /// interface physique, --interface requis) ou `host-only` (interface réelle côté Mac).
        /// Pont et hôte seul exigent l'assistant réseau (`fvctl net-helper status`).
        #[arg(long = "type", visible_alias = "kind", default_value = "internal")]
        kind: String,
        /// Pont : interface physique du Mac (en0, en7…) ; voir `fvctl net-helper interfaces`
        #[arg(long)]
        interface: Option<String>,
        /// Pont : essayer BPF si vmnet échoue (Ethernet filaire seulement, voir docs/phase-15e.md)
        #[arg(long)]
        bpf_fallback: bool,
        /// Sous-réseau a.b.c.0/24 (défaut : le premier 10.0.N.0/24 libre à partir de N = 3)
        #[arg(long)]
        subnet: Option<String>,
        /// Active le DHCP (Isolé : désactivé par défaut)
        #[arg(long)]
        dhcp: bool,
        /// Désactive le DHCP
        #[arg(long)]
        no_dhcp: bool,
    },
    /// Supprime un réseau (refusé s'il est utilisé par une VM ; « partage » est permanent)
    Delete { name: String },
    /// Détail d'un réseau : adressage, réservations, baux, cartes connectées
    Show { network: String },
    /// Décrit la topologie : Internet, interfaces du Mac, réseaux, VM, tunnels et leurs liens
    /// (le même calcul que la fenêtre « Topologie du réseau » de l'app ; sans débit en direct)
    Topology,
    /// Baux DHCP d'un réseau (ceux des cartes qui existent ; voir --all)
    Leases {
        network: String,
        /// Inclut les baux orphelins (VM supprimée, carte retirée ou déplacée)
        #[arg(long)]
        all: bool,
        /// Libère les baux orphelins
        #[arg(long)]
        purge: bool,
    },
    /// Réserve une adresse pour une carte (adresse MAC) : `network reserve partage 52:54:00:… 10.0.2.50`
    Reserve {
        network: String,
        mac: String,
        ip: String,
    },
    /// Retire une réservation
    Unreserve { network: String, mac: String },
    /// Migre explicitement une VM arrêtée vers une carte unique sur ce réseau (y compris une VM
    /// au mode `user` historique ; son adresse change)
    Use { vm: String, network: String },
    /// Remet une VM arrêtée au mode `user` historique (NAT 10.0.2.15 du moteur)
    Legacy { vm: String },
    /// Démon fv-netd : `status`, `start` ou `stop`
    Daemon { action: String },
    /// Redirections de ports du Mac vers les VM (réseaux Partagé et Interne)
    Forward {
        #[command(subcommand)]
        command: ForwardCommand,
    },
    /// Coupure réseau : débranche le câble de la carte (Windows voit « câble débranché »), à chaud
    Cut {
        vm: String,
        /// Numéro de la carte, à partir de 1 (défaut 1 ; 0 accepté comme synonyme de 1)
        #[arg(long, default_value_t = 1)]
        nic: usize,
    },
    /// Rebranche le câble de la carte
    Reconnect {
        vm: String,
        /// Numéro de la carte, à partir de 1 (défaut 1 ; 0 accepté comme synonyme de 1)
        #[arg(long, default_value_t = 1)]
        nic: usize,
    },
    /// Qualité du lien d'une carte (liens dégradés) : profil prêt ou latence, gigue, perte, débit,
    /// par sens, à chaud. Sans option : affiche le réglage. `network shape app --profile 4g`,
    /// `network shape app --latency 200 --loss 10 --out`, `network shape app --rate 5000 --in`
    Shape {
        vm: String,
        /// Numéro de la carte, à partir de 1 (défaut 1)
        #[arg(long, default_value_t = 1)]
        nic: usize,
        /// Profil : none (Aucun), 3g, 4g, wifi_poor, satellite, lossy10 (ou le libellé)
        #[arg(long)]
        profile: Option<String>,
        /// Latence ajoutée (ms)
        #[arg(long)]
        latency: Option<u32>,
        /// Gigue : ± ms autour de la latence
        #[arg(long)]
        jitter: Option<u32>,
        /// Perte (%)
        #[arg(long)]
        loss: Option<f32>,
        /// Débit maximal (kbit/s ; 0 = illimité)
        #[arg(long)]
        rate: Option<u32>,
        /// Duplication (%)
        #[arg(long)]
        duplicate: Option<f32>,
        /// Réordonnancement (%) : exige une latence
        #[arg(long)]
        reorder: Option<f32>,
        /// Applique aux paquets entrants (réseau -> VM) seulement
        #[arg(long = "in")]
        inbound: bool,
        /// Applique aux paquets sortants (VM -> réseau) seulement
        #[arg(long)]
        out: bool,
        /// Liste les profils prêts
        #[arg(long)]
        profiles: bool,
    },
    /// Sortie d'une carte (réseaux Partagés) : `default`, `interface <nom>`, `socks5 <hôte:port>`
    /// ou `http <hôte:port>` (--user, mot de passe dans le Trousseau). Sans argument : état.
    /// Coupure de sécurité : si l'interface ou le proxy disparaît, le trafic est bloqué.
    Egress {
        vm: String,
        /// Numéro de la carte, à partir de 1 (défaut 1)
        #[arg(long, default_value_t = 1)]
        nic: usize,
        /// `default`, `interface NOM`, `socks5 HÔTE:PORT`, `http HÔTE:PORT`
        mode: Vec<String>,
        /// Nom d'utilisateur du proxy
        #[arg(long)]
        user: Option<String>,
        /// Lit le mot de passe du proxy sur l'entrée standard (puis le range dans le Trousseau ;
        /// sinon variable FV_PROXY_PASSWORD, sinon celui déjà enregistré)
        #[arg(long)]
        password_stdin: bool,
        /// Résolveur DNS joint par la sortie (défaut 1.1.1.1 ; jamais celui du Mac)
        #[arg(long)]
        dns: Option<String>,
    },
    /// Interfaces du Mac utilisables comme sortie (Wi-Fi, Ethernet, VPN, Tailscale…), lecture seule
    Interfaces,
    /// Statistiques en direct d'une VM ou d'un réseau : débits, compteurs, pertes, flux
    Stats {
        /// Nom de VM ou de réseau
        target: String,
        /// Rafraîchit chaque seconde (Ctrl-C pour quitter)
        #[arg(long)]
        watch: bool,
    },
}

#[derive(Subcommand)]
enum ImagesCommand {
    /// Liste le catalogue (Ubuntu, Debian, Fedora, Kali) avec l'état du cache (`<données>/images`)
    List,
    /// Télécharge une image (reprend un téléchargement interrompu ; Ctrl-C l'interrompt) et en
    /// vérifie la somme épinglée : une image dont la somme diffère est refusée
    Pull {
        /// Identifiant du catalogue (`ubuntu-26.04`) ou distribution (`kali`)
        image: String,
    },
    /// Relit une image du cache et vérifie sa somme
    Verify {
        /// Identifiant du catalogue (`ubuntu-26.04`) ou distribution (`kali`)
        image: String,
    },
    /// Retire une image (et son téléchargement partiel) du cache
    Remove {
        /// Identifiant du catalogue (`ubuntu-26.04`) ou distribution (`kali`)
        image: String,
    },
}

#[derive(Subcommand)]
enum TunnelCommand {
    /// Liste les tunnels (d'une VM, ou de toutes) avec leur état et leur URL
    List { vm: Option<String> },
    /// Détecte `cloudflared` et `tailscale` (jamais installés ni téléchargés par Ferrovisor)
    Tools {
        /// Choisit le chemin d'un outil : `cloudflared=/chemin` ou `tailscale=/chemin`
        #[arg(long)]
        set: Option<String>,
        /// Revient à la détection automatique de cet outil (`cloudflared` ou `tailscale`)
        #[arg(long)]
        clear: Option<String>,
    },
    /// Crée un tunnel : `add web cloudflare-quick --port 80 --confirm-public`,
    /// `add web cloudflare-named --hostname app.exemple.fr --port 80 --token-stdin --confirm-public`,
    /// `add web tailscale-serve --port 5432` (TCP sur le tailnet) ou `--mode https --funnel
    /// --confirm-public` (web PUBLIC)
    Add {
        vm: String,
        /// `cloudflare-quick`, `cloudflare-named` ou `tailscale-serve`
        kind: String,
        /// Port TCP du service dans la VM
        #[arg(long)]
        port: u16,
        /// Tunnel nommé : nom d'hôte public configuré dans Cloudflare Zero Trust
        #[arg(long)]
        hostname: Option<String>,
        /// Tunnel nommé : lit le jeton sur l'entrée standard (rangé au Trousseau ; sinon variable
        /// FV_TUNNEL_TOKEN). Jamais en argument.
        #[arg(long)]
        token_stdin: bool,
        /// Tailscale : `tcp` (défaut), `https` ou `http`
        #[arg(long)]
        mode: Option<String>,
        /// Tailscale : port côté tailnet (défaut : port de la VM en tcp, 443 en https, 80 en http)
        #[arg(long)]
        listen_port: Option<u16>,
        /// Tailscale Funnel : service PUBLIC sur Internet (https seulement ; exige --confirm-public)
        #[arg(long)]
        funnel: bool,
        /// Le service de la VM parle HTTPS (certificat non vérifié, liaison locale)
        #[arg(long)]
        https: bool,
        /// Carte de la VM, à partir de 1 (défaut 1)
        #[arg(long, default_value_t = 1)]
        nic: usize,
        /// Lancé seulement à la demande (`tunnel start`), pas avec la VM
        #[arg(long)]
        on_demand: bool,
        /// Confirme que le service devient accessible depuis Internet
        #[arg(long)]
        confirm_public: bool,
    },
    /// Supprime un tunnel (arrêt, redirection créée pour lui, jeton du Trousseau)
    Remove { id: String },
    /// Lance un tunnel (la VM doit tourner) et attend son URL
    Start {
        id: String,
        /// N'attend pas la connexion
        #[arg(long)]
        no_wait: bool,
        /// Copie l'URL dans le presse-papiers (pbcopy)
        #[arg(long)]
        copy: bool,
    },
    /// Arrête un tunnel (il reste défini : `start` le relance)
    Stop { id: String },
    /// Affiche l'URL d'un tunnel connecté
    Url {
        id: String,
        #[arg(long)]
        copy: bool,
    },
    /// Dernières lignes du journal d'un tunnel
    Logs {
        id: String,
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
    /// Remplace le jeton d'un tunnel nommé (entrée standard ou FV_TUNNEL_TOKEN)
    SetToken {
        id: String,
        #[arg(long)]
        token_stdin: bool,
    },
    /// `always` (lancé avec la VM) ou `on-demand`
    Mode { id: String, mode: String },
}

#[derive(Subcommand)]
enum ForwardCommand {
    /// Liste les redirections (tous les réseaux, ou un seul) et leur état
    List { network: Option<String> },
    /// Ajoute une redirection : `forward add partage 8080 web 80` (port du Mac 8080 -> VM « web »
    /// port 80, 127.0.0.1 seulement). La cible est un nom de VM (résolu par son bail) ou une IP.
    Add {
        network: String,
        /// Port sur le Mac
        port: u16,
        /// Nom de VM ou adresse IPv4
        target: String,
        /// Port dans la VM
        target_port: u16,
        /// `tcp` (défaut), `udp` ou `both`
        #[arg(long, default_value = "tcp")]
        proto: String,
        /// Adresse d'écoute : 127.0.0.1 (défaut) ou 0.0.0.0 (réseau local du Mac : exige
        /// --confirm-exposure)
        #[arg(long)]
        listen: Option<String>,
        /// Confirme qu'écouter sur 0.0.0.0 expose le port à tout le réseau local
        #[arg(long)]
        confirm_exposure: bool,
    },
    /// Supprime la redirection du port du Mac
    Remove {
        port: u16,
        #[arg(long, default_value = "tcp")]
        proto: String,
    },
}

#[derive(Subcommand)]
enum FirewallCommand {
    /// Affiche la politique, les règles numérotées et les compteurs de paquets bloqués
    Show,
    /// Liste les modèles
    Templates,
    /// Applique un modèle : allow_all (« Tout autoriser »), internet_only (« Internet
    /// seulement »), local_blocked (« Réseau local bloqué »), cut (« Coupé »)
    Template { name: String },
    /// Ajoute une règle (évaluées dans l'ordre, la première qui correspond l'emporte)
    Add {
        /// `in` (vers la VM) ou `out` (depuis la VM)
        #[arg(long)]
        dir: String,
        /// `allow` ou `block`
        #[arg(long)]
        action: String,
        /// tcp, udp, icmp ou any (défaut)
        #[arg(long, default_value = "any")]
        proto: String,
        /// Réseau distant en CIDR (destination si `out`, source si `in`)
        #[arg(long)]
        net: Option<String>,
        /// Ports de destination : 80, 80,443, 1000-2000
        #[arg(long)]
        ports: Option<String>,
        #[arg(long)]
        comment: Option<String>,
        /// Position (1 = en premier) ; défaut : à la fin
        #[arg(long)]
        at: Option<usize>,
    },
    /// Retire la règle numéro N (voir `show`)
    Remove { n: usize },
    /// Politique par défaut quand aucune règle ne correspond
    Default {
        #[arg(long = "in")]
        inbound: Option<String>,
        #[arg(long)]
        out: Option<String>,
        /// Bloque aussi IPv6 et autres protocoles (true/false)
        #[arg(long)]
        block_other: Option<bool>,
    },
}

#[derive(Subcommand)]
enum CaptureCommand {
    /// Démarre une capture sur une VM (ou une de ses cartes) ou sur un réseau entier. Le tampon
    /// (en mémoire, circulaire) se lit avec `capture show` ; `--file` écrit en plus un pcapng en continu.
    /// Filtre : host, net, port, tcp, udp, icmp, arp, dns, dhcp, src/dst, and/or/not, parenthèses
    /// (docs/phase-15c.md).
    Start {
        /// Nom de VM ou de réseau (`vm:nom` / `net:nom` en cas d'ambiguïté)
        target: String,
        /// Carte de la VM, à partir de 1 (défaut : toutes les cartes)
        #[arg(long)]
        nic: Option<usize>,
        /// Filtre à la capture, ex. `port 53` ou `host 10.0.2.15 and tcp`
        #[arg(long)]
        filter: Option<String>,
        /// Fichier pcapng écrit en continu (lisible par Wireshark et tcpdump)
        #[arg(long)]
        file: Option<PathBuf>,
        /// Remplace le fichier s'il existe
        #[arg(long)]
        overwrite: bool,
        /// Octets conservés par paquet
        #[arg(long, default_value_t = 262_144)]
        snaplen: u32,
        /// Taille du tampon circulaire en mémoire, en Mio
        #[arg(long, default_value_t = 32)]
        buffer_mb: u64,
    },
    /// Captures connues du démon (en cours, ou arrêtées dont le tampon est encore lisible)
    List,
    /// Arrête une capture (son tampon reste lisible ; `--remove` le libère)
    Stop {
        id: u32,
        #[arg(long)]
        remove: bool,
    },
    /// Libère une capture et son tampon
    Remove { id: u32 },
    /// Liste les paquets d'une capture, ou détaille l'un d'eux (`--packet`), ou suit son flux TCP (`--follow`)
    Show {
        id: u32,
        /// Nombre de lignes (les dernières par défaut ; avec --from : les premières à partir de là)
        #[arg(long, default_value_t = 50)]
        count: usize,
        /// Premier numéro de paquet à lister
        #[arg(long)]
        from: Option<u64>,
        /// Filtre d'affichage (même langage que le filtre de capture)
        #[arg(long)]
        filter: Option<String>,
        /// Détails du paquet n (arbre de protocoles et vidage hexadécimal)
        #[arg(long)]
        packet: Option<u64>,
        /// Suit le flux TCP du paquet n (deux sens reconstitués)
        #[arg(long)]
        follow: Option<u64>,
        /// Avec --follow : affichage hexadécimal au lieu du texte
        #[arg(long)]
        hex: bool,
    },
    /// Écrit le tampon d'une capture dans un fichier pcapng
    Export {
        id: u32,
        file: PathBuf,
        /// Filtre d'affichage : n'exporte que les paquets retenus
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Affichage en direct façon tcpdump (Ctrl-C pour quitter) ; la capture est supprimée à la fin
    Live {
        target: String,
        #[arg(long)]
        nic: Option<usize>,
        /// Filtre à la capture
        #[arg(long)]
        filter: Option<String>,
        #[arg(long, default_value_t = 262_144)]
        snaplen: u32,
        /// Écrit aussi un pcapng
        #[arg(long)]
        file: Option<PathBuf>,
        /// S'arrête après n paquets affichés
        #[arg(long)]
        count: Option<usize>,
        /// S'arrête après n secondes
        #[arg(long)]
        seconds: Option<u64>,
    },
}

#[derive(Subcommand)]
enum NicCommand {
    /// Liste les cartes (réseau, adresse MAC, adresse IP si la VM tourne)
    List,
    /// Ajoute une carte sur un réseau
    Add { network: String },
    /// Retire la carte n (numérotées à partir de 1, comme dans l'app)
    Remove { n: usize },
    /// Branche la carte n (à partir de 1) sur un autre réseau
    Set { n: usize, network: String },
}

#[derive(Subcommand)]
enum FirmwareCommand {
    /// Secure Boot : `on` (bascule sur le firmware Ferrovisor et enrôle les clés), `off`
    /// (vérification des signatures coupée), `status` (état, clés enrôlées)
    SecureBoot {
        /// `on`, `off` ou `status`
        action: String,
    },
}

#[derive(Subcommand)]
enum KeysCommand {
    /// Génère les clés Ferrovisor manquantes (jamais remplacées) et télécharge les certificats
    /// Microsoft officiels (empreintes SHA-256 vérifiées)
    Init,
    /// Affiche les clés, leurs empreintes et leurs droits
    Status,
}

#[derive(Subcommand)]
enum SnapshotCommand {
    /// Liste les instantanés
    List,
    /// Instantanés automatiques : `off`, ou l'intervalle (`hourly`, `daily`, `weekly`). Sans argument, affiche le réglage
    Auto {
        /// Intervalle entre deux instantanés
        #[arg(value_parser = ["off", "hourly", "daily", "weekly"])]
        every: Option<String>,
        /// Nombre d'instantanés automatiques gardés (1 à 30)
        #[arg(long)]
        keep: Option<u32>,
    },
    /// Prend un instantané : à froid (VM arrêtée) ou à chaud avec la mémoire (VM en marche)
    Take {
        name: String,
        #[arg(long, default_value = "")]
        description: String,
        /// Si l'instantané à chaud est impossible (ou pour l'éviter) : arrête la VM
        /// proprement, prend un instantané à froid
        #[arg(long)]
        shutdown: bool,
        /// Avec --shutdown : redémarre la VM ensuite
        #[arg(long, requires = "shutdown")]
        restart: bool,
        /// VM en marche : le disque seul, sans la mémoire ni arrêt (seul choix avec la 3D). Au
        /// retour, le système démarre comme après une coupure de courant
        #[arg(long, conflicts_with = "shutdown")]
        disk_only: bool,
    },
    /// Revient à un instantané (identifiant ou nom)
    Restore {
        snapshot: String,
        /// Restaure aussi la configuration (mémoire, vCPU…) de l'instantané
        #[arg(long)]
        restore_config: bool,
        /// Instantané à chaud : ne restaure QUE le disque (VM arrêtée requise) ; l'invité
        /// redémarre comme après une coupure de courant. Sans cette option, un instantané avec
        /// mémoire n'est jamais restauré à moitié : si la mémoire ne peut pas être rechargée,
        /// la commande échoue sans rien modifier.
        #[arg(long, alias = "no-resume")]
        disk_only: bool,
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Supprime un instantané (identifiant ou nom)
    Delete {
        snapshot: String,
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ShareCommand {
    /// Partage ce dossier à la place des autres (actif au prochain démarrage de la VM)
    Set {
        folder: PathBuf,
        /// Accès en lecture seule pour l'invité
        #[arg(long)]
        read_only: bool,
    },
    /// Partage un dossier de plus (actif au prochain démarrage d'une VM Linux)
    Add {
        folder: PathBuf,
        /// Accès en lecture seule pour l'invité
        #[arg(long)]
        read_only: bool,
    },
    /// Retire un dossier partagé
    Remove {
        /// Nom du partage (voir `status`)
        share: String,
    },
    /// Retire tous les dossiers partagés
    Clear,
    /// Affiche Samba, le dossier partagé et le montage signalé par l'agent
    Status,
    /// Linux : (re)monte maintenant le dossier partagé dans l'invité et attend le résultat
    Mount,
    /// Linux : démonte le dossier dans l'invité (le réglage de la VM est conservé)
    Unmount,
    /// Linux : pile des dossiers partagés, `auto` (virtio-fs si l'agent et le noyau le gèrent, sinon
    /// CIFS par Samba), `virtiofs` ou `cifs` (repli). Actif au prochain démarrage de la VM
    Backend {
        /// auto, virtiofs ou cifs (sans valeur : affiche le réglage)
        backend: Option<String>,
        /// Propriétaire présenté par virtio-fs (l'utilisateur de l'invité ; 1000 par défaut)
        #[arg(long)]
        guest_uid: Option<u32>,
        /// Groupe présenté par virtio-fs (1000 par défaut)
        #[arg(long)]
        guest_gid: Option<u32>,
    },
}

#[derive(Subcommand)]
enum CidataCommand {
    /// Média présent ? première configuration terminée ?
    Status,
    /// Détache et supprime le média (VM arrêtée)
    Detach {
        /// Sans la preuve de fin de configuration (VM créée avant l'étape 16e)
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Indique si l'agent répond et affiche son identité
    Status,
    /// Envoie un ping et mesure le délai de réponse
    Ping,
    /// Informations de l'invité : distribution, noyau, nom d'hôte, adresse IP de chaque carte
    /// (agent Linux ; pour Windows, l'identité annoncée par l'agent)
    Info,
    /// Place un texte dans le presse-papiers de l'invité (Windows ou Linux : assistant de session)
    ClipboardSet { text: String },
    /// Attend le prochain texte copié dans l'invité (événement `ClipboardChanged`) et l'affiche
    /// (test du sens invité vers Mac, sans toucher au presse-papiers du Mac)
    ClipboardWait {
        /// Délai maximal en secondes
        #[arg(long, default_value_t = 20)]
        timeout: u64,
    },
    /// Réglage « presse-papiers partagé » transmis à l'assistant de session Linux : `on` ou `off`
    ClipboardSharing {
        /// `on` (activé) ou `off` (désactivé)
        state: String,
    },
    /// Affiche les événements de l'agent jusqu'à Ctrl-C
    Watch,
    /// Rapport de diagnostic de l'affichage côté Windows (mode, adaptateur, service vgpusrv,
    /// DPI, journal de l'agent). L'app Ferrovisor peut rester ouverte (relais multi-clients).
    Diag,
    /// Demande une résolution à l'agent (repli SetResolution) et affiche le résultat
    Resolution { width: u32, height: u32 },
    /// Demande une échelle d'affichage Windows (100, 125, 150, 175, 200…) et affiche le résultat
    Scale { percent: u32 },
    /// Met l'agent invité à jour depuis l'hôte (envoi de fv-agent.exe au service Windows, ou de
    /// fv-agent-linux à l'agent Linux, qui vérifie taille, SHA-256 et architecture, remplace son
    /// exécutable et redémarre). Par défaut l'exécutable embarqué de la famille de l'invité
    /// (FV_AGENT_EXE / FV_AGENT_LINUX, Resources/, guest/).
    Update {
        /// Exécutable de l'agent à installer (fv-agent.exe ou fv-agent-linux)
        #[arg(long)]
        exe: Option<PathBuf>,
    },
    /// Affiche les fichiers copiés dans le presse-papiers de Windows (annoncés par l'agent :
    /// numéro de séquence, noms, tailles)
    ClipboardFiles,
    /// Test : fait créer dans Windows (dossier temporaire de l'utilisateur) un fichier de `size`
    /// octets pseudo-aléatoires avec un flux NTFS alternatif `:Zone.Identifier` (comme un fichier
    /// venu du réseau), l'annonce comme fichier du presse-papiers et affiche le numéro de
    /// séquence (pour `export`) et le SHA-256 attendu
    MakeTestFile {
        #[arg(default_value_t = 33)]
        size: u64,
        #[arg(long, default_value = "ferrovisor-flux.bin")]
        name: String,
    },
    /// Copie les fichiers du presse-papiers de Windows (numéro `seq` de `clipboard-files`) ou d'un
    /// glisser (`--drag`) dans la boîte d'envoi, puis les livre dans un dossier du Mac
    Export {
        seq: u64,
        /// Dossier du Mac où livrer les fichiers
        dest: PathBuf,
        /// `seq` est celui d'un glisser Windows → Mac (`drag-probe`) et non du presse-papiers
        #[arg(long)]
        drag: bool,
        /// Test : demande l'annulation de l'export au bout de ce nombre de millisecondes
        #[arg(long, value_name = "MS")]
        cancel_after: Option<u64>,
    },
    /// Linux → Mac : copie des fichiers ou dossiers de l'invité (chemins absolus, lus avec les droits
    /// de l'utilisateur principal) dans la boîte d'envoi, puis les livre dans un dossier du Mac
    Fetch {
        /// Dossier du Mac où livrer les fichiers
        dest: PathBuf,
        /// Chemins absolus dans l'invité
        #[arg(required = true)]
        paths: Vec<String>,
        /// Test : demande l'annulation au bout de ce nombre de millisecondes
        #[arg(long, value_name = "MS")]
        cancel_after: Option<u64>,
    },
    /// Glisser Windows → Mac (test) : place la cible de glisser-déposer de l'agent en (x, y) ;
    /// un glisser de fichiers doit être en cours dans Windows. Affiche les fichiers reconnus
    DragProbe {
        #[arg(allow_hyphen_values = true)]
        x: i32,
        #[arg(allow_hyphen_values = true)]
        y: i32,
        /// Numéro de séquence du glisser
        #[arg(long, default_value_t = 1)]
        seq: u64,
    },
    /// Test de bout en bout du glisser Windows → Mac sans souris : pose la cible en (x, y),
    /// lance dans Windows un glisser-déposer simulé des fichiers donnés (comme `drop`) vers cette
    /// cible, confirme le dépôt puis exporte les fichiers vers `dest` avec leurs empreintes SHA-256
    DragTest {
        #[arg(allow_hyphen_values = true)]
        x: i32,
        #[arg(allow_hyphen_values = true)]
        y: i32,
        /// Dossier du Mac où livrer les fichiers exportés
        dest: PathBuf,
        /// Fichiers ou dossiers du Mac servant de source au glisser simulé
        #[arg(required = true)]
        files: Vec<String>,
    },
    /// Copier-coller Mac → Windows (test) : place des fichiers du Mac dans le presse-papiers de
    /// Windows (Ctrl+V dans l'Explorateur les colle)
    ClipboardPut {
        #[arg(required = true)]
        files: Vec<String>,
    },
    /// Mode Cohérence (phase 6a, test) : liste les fenêtres de premier niveau vues par l'agent
    /// (id, pid, rectangle, ordre Z, nature, titre, application)
    Windows {
        /// Écrit dans ce dossier les icônes d'application (PNG) reçues de l'agent
        #[arg(long)]
        icons: Option<PathBuf>,
    },
    /// Mode Cohérence (test) : `on` masque la barre des tâches et règle la zone de travail ;
    /// `off` restaure. Sans l'app, le bail (`--lease-ms`) n'est pas renouvelé : l'agent restaure
    /// seul à son expiration (test de la restauration sur hôte perdu), sauf avec `--hold`.
    Coherence {
        /// `on` ou `off`
        state: String,
        /// Zone de travail `x,y,largeur,hauteur` (pixels Windows ; défaut : tout l'écran)
        #[arg(long, value_name = "X,Y,L,H")]
        work_area: Option<String>,
        /// Bail en millisecondes (défaut de l'agent : 8000 ; minimum 3000)
        #[arg(long, default_value_t = 60_000)]
        lease_ms: u32,
        /// Résolution à rétablir si le bail expire (`LxH`)
        #[arg(long, value_name = "LxH")]
        restore_size: Option<String>,
        /// Reste en vie ce nombre de secondes en renouvelant le bail toutes les 2 s (comme l'app),
        /// affiche les changements de fenêtres, puis laisse l'agent restaurer à l'arrêt du
        /// battement (sans `off`)
        #[arg(long, value_name = "SECONDES")]
        hold: Option<u64>,
    },
    /// Rend au Mac la place que la VM n'utilise plus sur son disque
    Reclaim,
    /// Test : lance un programme ou un document dans la session de Windows (ShellExecute)
    Launch { target: String },
    /// Test (phase 7a) : exécute une commande dans l'invité par le service de l'agent (Windows :
    /// LocalSystem, session 0, `cmd.exe /C` ; Linux : root, `sh -c`) et affiche sa sortie ; le
    /// code de sortie de la commande est affiché (`[code de sortie N]`).
    Exec {
        /// Commande (une seule chaîne, ex. « bcdedit /set testsigning on »)
        command: String,
        /// Délai maximal en secondes (défaut : 120 ; maximum 1800)
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// Linux : applique langue, fuseau horaire et clavier à une VM existante (paquets de langue
    /// compris, réseau nécessaire). Sans option : ceux du Mac. L'horloge matérielle reste en UTC.
    Regional {
        /// Langue (`fr_FR`…)
        #[arg(long)]
        locale: Option<String>,
        /// Fuseau horaire IANA (`Europe/Paris`)
        #[arg(long)]
        timezone: Option<String>,
        /// Disposition de clavier XKB (`fr`, `us`…)
        #[arg(long)]
        keyboard: Option<String>,
        /// Bureau installé (`gnome`, `xfce`) : ajoute les paquets de langue du bureau
        #[arg(long, default_value = "none")]
        desktop: String,
    },
    /// Pilote 3D (viogpu3d, expérimental) dans Windows : `status`, `install` ou `uninstall`.
    /// `install` envoie le paquet (target/guest/viogpu3d-arm64 ou Resources de l'app) et installe le
    /// pilote ; la VM doit tourner en mode 3D (`fvctl gpu <vm> virgl`, pile 3D). Le pilote livré est
    /// signé par Microsoft : ni certificat ni mode test, Secure Boot reste actif. Un paquet signé par
    /// un certificat de test (ancien pilote `target/guest/viogpu3d-arm64-precedent`, ou paquet
    /// construit soi-même) exige en plus ce certificat, ajouté par `install`, et le mode test de
    /// Windows (`--testsigning` la première fois, Secure Boot coupé). `uninstall` revient au pilote 2D
    /// (`--testsigning` retire aussi le mode test). `--reboot` redémarre Windows ensuite.
    GpuDriver {
        /// `status`, `install` ou `uninstall`
        action: String,
        /// Autorise l'activation (install, paquet signé par un certificat de test seulement) ou la
        /// désactivation (uninstall) du mode test de Windows
        #[arg(long)]
        testsigning: bool,
        /// Redémarre Windows après une opération réussie
        #[arg(long)]
        reboot: bool,
        /// Retire explicitement les politiques Code Integrity appliquées dans Windows (images issues
        /// d'essais antérieurs) qui empêchent le chargement du pilote 3D. Sans cette option,
        /// `install` échoue avec un message précis et ne modifie rien : une politique n'est jamais
        /// retirée silencieusement.
        #[arg(long)]
        remove_ci_policy: bool,
    },
    /// Test : commande sur une fenêtre (`id` de `windows`, décimal ou 0x…) :
    /// activate, close, minimize ou restore
    Window { id: String, action: String },
    /// Test : ouvre le menu Démarrer de Windows
    StartMenu,
    /// Glisser-déposer Mac → Windows (test) : clone les fichiers dans le partage de transfert
    /// puis les dépose au point (x, y) de l'écran Windows, en pixels
    Drop {
        #[arg(allow_hyphen_values = true)]
        x: i32,
        #[arg(allow_hyphen_values = true)]
        y: i32,
        /// Test : demande l'annulation du transfert au bout de ce nombre de millisecondes
        /// (agent Linux)
        #[arg(long, value_name = "MS")]
        cancel_after: Option<u64>,
        /// Fichiers ou dossiers du Mac (chemins ou URL file://)
        #[arg(required = true)]
        files: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ToolsCommand {
    /// Met l'ISO virtio-win en cache (téléchargement ~880 Mo, ou copie avec --from)
    Fetch {
        /// ISO virtio-win locale (SHA-256 vérifié) à utiliser au lieu de télécharger
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Attache le média des outils à une VM (à chaud si elle tourne)
    Attach {
        vm: String,
        /// ISO virtio-win locale à utiliser au lieu de télécharger
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Retire le média des outils d'une VM (à chaud si elle tourne)
    Detach { vm: String },
    /// Affiche l'état du cache et du média
    Status,
}

#[derive(Subcommand)]
enum InstallCommand {
    /// Étape, durée et état de l'installation automatique
    Status,
    /// Fin du journal série de l'installateur (avec `--previous` : celui de la séance précédente)
    Log {
        /// Nombre de lignes à afficher
        #[arg(short = 'n', long, default_value_t = 60)]
        lines: usize,
        /// Journal de la séance précédente (avant la dernière reprise)
        #[arg(long)]
        previous: bool,
    },
    /// Suit l'installation jusqu'au bout (éjection de l'ISO et redémarrage compris)
    Watch,
    /// Reprend après un échec, un délai dépassé ou une interruption : disque vierge, redémarrage
    Retry {
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Abandonne l'installation automatique et repasse en installation assistée (manuelle) :
    /// média de réponses effacé, disque vierge, ISO conservée
    Manual {
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Annule : arrête la VM, efface le média de réponses et le disque (même effet que `manual`)
    Cancel {
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

fn vm_json(v: &VmInfo) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// Attend la fin de l'extension de la partition du système que l'ouverture du lien a déclenchée :
/// partir avant perdrait son résultat.
struct WaitDiskGrow<'a>(&'a fv_core::agent::AgentLink);

impl Drop for WaitDiskGrow<'_> {
    fn drop(&mut self) {
        if !self.0.is_growing_disk() {
            return;
        }
        alerter!("Extension de la partition du système en cours (quelques minutes au plus)…");
        let end = std::time::Instant::now() + Duration::from_secs(1200);
        while self.0.is_growing_disk()
            && self.0.is_socket_connected()
            && std::time::Instant::now() < end
        {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Surveille l'installation automatique d'une VM en marche jusqu'au bout : à l'extinction par
/// Windows (fin réelle, voir `fv_core::install`), éjecte l'ISO et redémarre la VM dans sa
/// configuration normale, puis attend l'agent. Bloquant ; Ctrl-C n'arrête pas la VM, qui continue
/// (relancer `fvctl start <vm>` reprend la surveillance).
fn watch_install(manager: &Manager, name: &str, json_out: bool) -> Result<(), CoreError> {
    use fv_core::{InstallEvent, InstallOutcome};
    let linux = manager.get(name)?.config.is_linux();
    let os = if linux { "Linux" } else { "Windows" };
    let t0 = std::time::Instant::now();
    let stamp = move || {
        let s = t0.elapsed().as_secs();
        format!("[{:02}:{:02}]", s / 60, s % 60)
    };
    let say = |text: &str| {
        if !json_out {
            eprintln!("{} {}", stamp(), fv_i18n::tr(text));
        }
    };
    say(if linux {
        "Installation de Linux en cours… (l'installateur travaille seul, la VM s'éteint à la fin, \
         puis redémarre sur le disque ; la durée dépend du réseau)"
    } else {
        "Installation de Windows en cours… (Setup, redémarrages, pilotes et agent : ~6 min ; \
         la VM s'éteint seule à la fin, puis redémarre toute seule)"
    });
    let outcome = manager.supervise_install(
        name,
        Duration::from_secs(if linux { 5 } else { 1 }),
        &std::sync::atomic::AtomicBool::new(false),
        |ev| match ev {
            InstallEvent::Installing => {}
            InstallEvent::Progress(text) => say(&text),
            InstallEvent::Finalizing => {
                say(&format!(
                    "Installation terminée ({os} s'est éteint) : finalisation, éjection de l'ISO…"
                ));
            }
            InstallEvent::Restarting => {
                say("ISO et médias éjectés (média de réponses effacé) : redémarrage de la VM…");
            }
        },
    )?;
    match outcome {
        InstallOutcome::Completed => {
            say("VM redémarrée, attente de l'agent…");
            let agent = manager.wait_agent_seen(name, Duration::from_secs(180))?;
            let total = t0.elapsed().as_secs();
            if json_out {
                print_json(&json!({
                    "name": name, "install": "completed", "agent_connected": agent,
                    "elapsed_s": total,
                }));
            } else {
                eprintln!(
                    "{} {}",
                    stamp(),
                    if agent {
                        t!("Prête : {os} installé, agent connecté.")
                    } else {
                        t!(
                            "VM redémarrée, mais l'agent ne s'est pas annoncé en 3 min (fvctl agent \
                             <vm> status pour vérifier)."
                        )
                    }
                );
            }
            Ok(())
        }
        InstallOutcome::Interrupted => Err(CoreError::Install(if linux {
            format!(
                "installation de « {name} » interrompue (VM arrêtée avant la fin). `fvctl install \
                 {name} retry` ou `fvctl start {name}` la relance depuis le début (disque vierge) ; \
                 `fvctl install {name} manual` repasse en installation assistée."
            )
        } else {
            format!(
                "installation de « {name} » interrompue (VM arrêtée avant la fin : arrêt forcé ou \
                 plantage). L'ISO reste attachée ; `fvctl start {name}` relance l'installation depuis le \
                 début (Setup efface le disque)."
            )
        })),
        InstallOutcome::Failed | InstallOutcome::TimedOut => {
            let detail = manager.get(name)?.install_detail.unwrap_or_default();
            Err(CoreError::Install(format!(
                "{detail}. Journal : `fvctl install {name} log` ; reprise : `fvctl install {name} \
                 retry` ; en manuel : `fvctl install {name} manual`."
            )))
        }
        InstallOutcome::NotApplicable | InstallOutcome::Cancelled => Ok(()),
    }
}

/// Demande confirmation ; code de sortie si la réponse n'est pas oui.
fn declined(question: &str) -> Option<ExitCode> {
    match confirm_text(question) {
        Ok(true) => None,
        Ok(false) => {
            alerter!("Annulé.");
            Some(ExitCode::from(1))
        }
        Err(e) => {
            alerter!("fvctl : {e}");
            Some(ExitCode::from(2))
        }
    }
}

/// `fvctl install NOM …` : suivi, reprise et abandon d'une installation automatique Linux.
fn run_install(
    manager: &Manager,
    vm: &str,
    command: InstallCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let info = manager.get(vm)?;
    let b = fv_config::VmBundle::at(&info.path);
    match command {
        InstallCommand::Status => {
            if json_out {
                print_json(&json!({
                    "name": vm, "phase": info.install, "detail": info.install_detail,
                    "state": info.state.to_string(),
                }));
            } else {
                match &info.install_detail {
                    Some(d) => dire!("{d}"),
                    None => dire!("Pas d'installation automatique en cours pour « {vm} »."),
                }
            }
        }
        InstallCommand::Log { lines, previous } => {
            let path = if previous {
                b.install_previous_log()
            } else {
                b.serial_log()
            };
            let text = std::fs::read_to_string(&path).map_err(|e| CoreError::Io {
                context: format!("lecture de {}", path.display()),
                source: e,
            })?;
            let all: Vec<&str> = text.lines().collect();
            for l in &all[all.len().saturating_sub(lines)..] {
                println!("{l}");
            }
        }
        InstallCommand::Watch => {
            watch_install(manager, vm, json_out)?;
        }
        InstallCommand::Retry { yes } => {
            // Dans un autre état, le cœur refuse sans rien effacer.
            let erases = matches!(
                manager.install_phase(vm)?,
                fv_core::InstallPhase::Failed
                    | fv_core::InstallPhase::TimedOut
                    | fv_core::InstallPhase::Pending
            );
            let question = format!("Effacer le disque de « {vm} » et recommencer l'installation ?");
            if !yes && erases {
                if let Some(code) = declined(&question) {
                    return Ok(code);
                }
            }
            let r = manager.retry_install(vm)?;
            if json_out {
                print_json(&json!({ "name": vm, "running": r }));
            } else {
                dire!("Installation de « {vm} » relancée depuis le début (disque vierge).");
            }
            watch_install(manager, vm, json_out)?;
        }
        InstallCommand::Manual { yes } | InstallCommand::Cancel { yes } => {
            let cancel = matches!(command, InstallCommand::Cancel { .. });
            // Le disque n'est effacé que si une installation automatique est en cours : sinon le
            // cœur refuse, sans rien demander.
            let phase = manager.install_phase(vm)?;
            if !yes
                && !matches!(
                    phase,
                    fv_core::InstallPhase::None | fv_core::InstallPhase::Finalizing
                )
            {
                let question =
                    format!("Effacer le disque de « {vm} » et repasser en installation assistée ?");
                if let Some(code) = declined(&question) {
                    return Ok(code);
                }
            }
            manager.revert_to_manual(vm)?;
            if json_out {
                print_json(&json!({ "name": vm, "unattended": false }));
            } else if cancel {
                dire!(
                    "Installation de « {vm} » annulée : VM arrêtée, média de réponses effacé, \
                     disque vierge. L'ISO reste attachée : `fvctl start {vm}` ouvre l'installateur \
                     en mode assisté."
                );
            } else {
                dire!(
                    "« {vm} » repasse en installation assistée : média de réponses effacé, disque \
                     vierge, ISO conservée. `fvctl start {vm}` ouvre l'installateur."
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Une opération 3D (installation, vérification, désinstallation) est-elle armée ?
fn gpu3d_armed(manager: &Manager, name: &str) -> Result<bool, CoreError> {
    Ok(manager.get(name)?.config.display.gpu_driver_task != fv_config::GpuDriverTask::None)
}

/// Lignes « 3D » de `fvctl status` et `fvctl gpu`.
fn print_gpu3d_state(v: &VmInfo) {
    let d = &v.config.display;
    if let Some(label) = v.gpu3d.label(d.gpu_driver_task) {
        println!("3D       : {}", fv_i18n::tr(label));
    }
    if let Some(e) = &d.gpu_driver_error {
        dire!("3D       : ÉCHEC de l'opération automatique : {e}");
    }
    if d.gpu == fv_core::GpuMode::Virgl && v.config.is_linux() {
        // Linux (étape 20c) : pas de pilote à installer, les pilotes DRM/Mesa de la distribution
        // suffisent ; moteur OpenGL (virgl) et Vulkan (Venus) de `fv-vmm`.
        dire!(
            "3D       : expérimental (OpenGL par virgl, Vulkan par Venus ; au prochain démarrage)"
        );
        dire!("           aucun pilote à installer ; noyau invité 7.2 ou plus récent pour Venus (blob_alignment)");
    } else if d.gpu == fv_core::GpuMode::Virgl {
        dire!(
            "Pilote 3D: {}",
            if d.gpu_driver_installed {
                "installé dans Windows"
            } else {
                "pas encore installé"
            }
        );
    }
    if d.gpu3d_after_install {
        dire!("3D       : s'activera toute seule une fois Windows installé");
    }
    if d.restore_secure_boot && d.gpu == fv_core::GpuMode::Virtio && !v.config.firmware.secure_boot
    {
        dire!(
            "Secure Boot : coupé par l'activation de la 3D ; fvctl gpu {} virtio --auto-driver \
             --restore-secure-boot (ou fvctl firmware {} secure-boot on) le réactive.",
            v.config.name,
            v.config.name
        );
    }
}

/// Ligne « Arrêt inattendu » de `fvctl status` (plantage du moteur pendant la dernière séance).
fn print_unexpected_stop(v: &VmInfo) {
    if let Some(u) = &v.unexpected_stop {
        dire!("ATTENTION: la machine virtuelle s'est arrêtée de façon inattendue.");
        dire!("Erreur   : {}", u.detail);
        dire!("Journal  : {}", u.log.display());
    }
}

/// `fvctl gpu <vm> virgl|virtio --auto-driver` (voir l'aide de la commande).
fn gpu_auto_driver(
    manager: &Manager,
    name: &str,
    mode: fv_core::GpuMode,
    restore_secure_boot: bool,
    json_out: bool,
) -> Result<(), CoreError> {
    match mode {
        fv_core::GpuMode::Virgl => {
            let before = manager.get(name)?;
            let had_sb = before.config.firmware.secure_boot;
            let info = manager.enable_3d(name, true)?;
            if json_out {
                print_json(&json!({
                    "name": name, "gpu": "virgl", "secure_boot_cut": had_sb && !info.config.firmware.secure_boot,
                    "gpu3d_phase": info.gpu3d,
                }));
            } else {
                if had_sb && !info.config.firmware.secure_boot {
                    dire!(
                        "Secure Boot coupé pour « {name} » (le pilote 3D exige le mode test de \
                         Windows : filigrane « Mode test » sur le bureau)."
                    );
                }
                let mode = if info.config.display.gpu_driver_signed {
                    "pilote signé par Microsoft"
                } else {
                    "mode test"
                };
                dire!(
                    "3D activée pour « {name} » : au prochain `fvctl start {name}`, dès que l'agent \
                     est connecté, le pilote s'installe tout seul ({mode}, redémarrage de Windows)."
                );
            }
            Ok(())
        }
        fv_core::GpuMode::Virtio => {
            let (info, pending) = manager.disable_3d(name)?;
            if pending {
                if matches!(info.state, fv_backend::VmState::Stopped) {
                    alerter!("Démarrage de « {name} » pour désinstaller le pilote 3D…");
                    manager.start(name)?;
                }
                watch_gpu3d(manager, name, json_out)?;
            } else if !json_out {
                dire!("3D désactivée pour « {name} » (retour en 2D).");
            }
            let info = manager.get(name)?;
            if info.config.display.gpu != fv_core::GpuMode::Virtio {
                return Err(CoreError::Gpu3d(format!(
                    "« {name} » est toujours en 3D : voir fvctl gpu {name}"
                )));
            }
            if restore_secure_boot && info.config.display.restore_secure_boot {
                manager.restore_secure_boot(name)?;
                if !json_out {
                    dire!("Secure Boot réactivé pour « {name} ».");
                }
            } else if !json_out {
                print_gpu3d_state(&info);
            }
            Ok(())
        }
    }
}

/// Mène l'opération 3D armée (voir `fv_core::gpu3d`) : attend l'agent, puis installe (mode test,
/// redémarrage de Windows, vérification) ou désinstalle (arrêt de Windows, retour en 2D).
/// Bloquant ; écrit les étapes horodatées sur stderr.
fn watch_gpu3d(manager: &Manager, name: &str, json_out: bool) -> Result<(), CoreError> {
    use fv_core::{Gpu3dEvent, Gpu3dOutcome, Gpu3dTimings};
    let t0 = std::time::Instant::now();
    let say = |text: &str| {
        if !json_out {
            let s = t0.elapsed().as_secs();
            eprintln!("[{:02}:{:02}] {}", s / 60, s % 60, fv_i18n::tr(text));
        }
    };
    let link = manager.open_agent(name, |_| {})?;
    let outcome = manager.run_gpu3d_task(
        name,
        &link,
        &std::sync::atomic::AtomicBool::new(false),
        Gpu3dTimings::default(),
        |ev| match ev {
            Gpu3dEvent::WaitingAgent => say("Attente de l'agent Ferrovisor dans Windows…"),
            Gpu3dEvent::Installing => {
                say("Installation du pilote 3D…");
            }
            Gpu3dEvent::Rebooting => say("Pilote installé : redémarrage de Windows…"),
            Gpu3dEvent::Verifying => say("Vérification : pilote « 3D controller » chargé ?"),
            Gpu3dEvent::Uninstalling => {
                say("Désinstallation du pilote 3D…");
            }
            Gpu3dEvent::ShuttingDown => say("Arrêt de Windows, puis retour en 2D…"),
        },
    );
    link.close();
    let outcome = outcome?;
    let elapsed = t0.elapsed().as_secs();
    let (state, message) = match &outcome {
        Gpu3dOutcome::Installed(a) => ("installed", format!("Pilote 3D actif : {a}")),
        Gpu3dOutcome::Uninstalled => (
            "uninstalled",
            "Pilote 3D désinstallé : VM arrêtée et repassée en 2D.".to_string(),
        ),
        Gpu3dOutcome::NothingToDo => ("nothing", "Rien à faire.".to_string()),
        Gpu3dOutcome::Busy => (
            "busy",
            "Une autre exécution (app ou fvctl) mène déjà l'opération.".to_string(),
        ),
        Gpu3dOutcome::Cancelled => (
            "cancelled",
            "Interrompue (VM arrêtée) : elle reprendra au prochain démarrage.".to_string(),
        ),
        Gpu3dOutcome::Failed(m) => ("failed", m.clone()),
    };
    if json_out {
        print_json(&json!({
            "name": name, "gpu3d": state, "message": message, "elapsed_s": elapsed,
        }));
    } else if matches!(outcome, Gpu3dOutcome::Failed(_)) {
        alerter!(
            "[{:02}:{:02}] ÉCHEC : {message}",
            elapsed / 60,
            elapsed % 60
        );
    } else {
        say(&message);
    }
    match outcome {
        Gpu3dOutcome::Failed(m) => Err(CoreError::Gpu3d(m)),
        _ => Ok(()),
    }
}

fn nics_json(nics: &[fv_core::network::NicInfo]) -> serde_json::Value {
    json!(nics
        .iter()
        .map(|n| json!({
            "index": n.index, "number": n.index + 1, "network": n.network, "mac": n.mac, "ip": n.ip.map(|i| i.to_string()),
            "link": if n.link_down { "down" } else { "up" },
            "firewall": n.firewall_template, "firewall_rules": n.firewall_rules,
            "shaping": n.shaping.profile_id(), "shaping_config": n.shaping,
            "egress": n.egress,
        }))
        .collect::<Vec<_>>())
}

/// Numéro de carte saisi (à partir de 1) -> index interne (à partir de 0). Choix : l'app affiche
/// « Carte 1 » pour la première carte, fvctl faisait « Carte 0 » ; on uniformise sur 1. Un 0 saisi
/// (anciens scripts, `--nic 0` était le défaut) reste accepté et désigne la première carte.
fn net_err(s: impl Into<String>) -> CoreError {
    CoreError::Network(s.into())
}

fn nic_index(n: usize) -> usize {
    n.saturating_sub(1)
}

/// IP d'une carte : l'adresse, « en attente d'adresse… » si la VM tourne sans bail encore, sinon « - ».
fn ip_text(n: &fv_core::network::NicInfo, running: bool) -> String {
    match (n.ip, running) {
        (Some(i), _) => i.to_string(),
        (None, true) => "en attente d'adresse…".to_string(),
        (None, false) => "-".to_string(),
    }
}

fn print_nics(nics: &[fv_core::network::NicInfo], running: bool) {
    if nics.is_empty() {
        dire!("Réseau : mode « user » historique (NAT du moteur, 10.0.2.15)");
        return;
    }
    for n in nics {
        dire!(
            "Carte {} : réseau {}, MAC {}, IP {}, câble {}, pare-feu : {}",
            n.index + 1,
            n.network,
            n.mac,
            ip_text(n, running),
            if n.link_down {
                "DÉBRANCHÉ"
            } else {
                "branché"
            },
            fw_label(n.firewall_template.as_deref(), n.firewall_rules)
        );
        if !n.shaping.is_none() {
            dire!("         lien dégradé : {}", shape_text(&n.shaping));
        }
        if !n.egress.is_default() {
            dire!("         sortie : {}", egress_text(&n.egress));
        }
    }
}

fn fmt_expiry(expires: u64, active: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if !active {
        t!("expiré")
    } else {
        let left = expires.saturating_sub(now);
        t!("expire dans {} h {:02} min", left / 3600, left % 3600 / 60)
    }
}

fn print_leases(s: &fv_core::network::ShowInfo) {
    if s.leases.is_empty() {
        dire!("  (aucun bail)");
    }
    for l in &s.leases {
        println!(
            "  {:<15} {}  {:<18} VM {:<14} {}",
            l.ip.to_string(),
            l.mac,
            l.hostname
                .as_deref()
                .map(|h| format!("{h}.ferrovisor"))
                .unwrap_or_default(),
            l.vm.as_deref().unwrap_or("-"),
            if l.orphan {
                t!(
                    "{} (orphelin : la carte n'existe plus)",
                    fmt_expiry(l.expires, l.active)
                )
            } else {
                fmt_expiry(l.expires, l.active)
            }
        );
    }
}

fn fw_label(template: Option<&str>, rules: usize) -> String {
    match template {
        Some(t) => fv_core::network::template_label(t).unwrap_or(t).to_string(),
        None => format!("personnalisé ({rules} règle(s))"),
    }
}

fn fmt_bytes(n: u64) -> String {
    const FR: [&str; 5] = ["o", "Kio", "Mio", "Gio", "Tio"];
    const EN: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    #[allow(non_snake_case)]
    let U = if fv_i18n::english() { EN } else { FR };
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} {}", U[0])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn fmt_bps(bps: u64) -> String {
    let v = bps as f64;
    if v >= 1e9 {
        format!("{:.2} Gbit/s", v / 1e9)
    } else if v >= 1e6 {
        format!("{:.1} Mbit/s", v / 1e6)
    } else if v >= 1e3 {
        format!("{:.1} kbit/s", v / 1e3)
    } else {
        format!("{bps} bit/s")
    }
}

fn print_forward_status(network: &str, st: &fv_core::network::FwdStatus) {
    let f = &st.forward;
    println!(
        "{:<10} {:<4} {}:{} -> {}:{}  {}{}",
        network,
        f.proto.label(),
        f.listen,
        f.port,
        f.target,
        f.target_port,
        st.target_ip.map_or(String::new(), |i| format!("[{i}] ")),
        fv_i18n::tr(st.message.clone())
    );
    if let Some(l) = &f.label {
        dire!("           (créée pour {l} ; se supprime avec le tunnel)");
    }
    if st.accepted > 0 || st.active_conns > 0 {
        dire!(
            "           {} connexion(s) acceptée(s), {} en cours, {} vers la VM, {} depuis la VM",
            st.accepted,
            st.active_conns,
            fmt_bytes(st.bytes_in),
            fmt_bytes(st.bytes_out)
        );
    }
}

fn print_firewall(
    c: &fv_core::network::FirewallConfig,
    stats: Option<&fv_core::network::FirewallStats>,
) {
    use fv_core::network::FwAction;
    dire!(
        "Modèle : {}   par défaut : entrant {}, sortant {}   autres protocoles (IPv6…) : {}",
        fw_label(
            c.template.as_deref().or(if c.is_allow_all() {
                Some("allow_all")
            } else {
                None
            }),
            c.rules.len()
        ),
        c.default_in.label(),
        c.default_out.label(),
        if c.block_other {
            "bloqués"
        } else {
            "autorisés"
        }
    );
    if c.rules.is_empty() {
        dire!("(aucune règle)");
    }
    for (i, r) in c.rules.iter().enumerate() {
        let hits = stats
            .and_then(|s| s.rules.get(i))
            .map_or(String::new(), |x| {
                if r.action == FwAction::Block {
                    t!("  [{} bloqué(s)]", x.hits)
                } else {
                    t!("  [{} autorisé(s)]", x.hits)
                }
            });
        println!(
            "{:>3}. {}{}{}",
            i + 1,
            fv_i18n::tr(r.describe()),
            r.comment
                .as_deref()
                .map_or(String::new(), |c| format!("   # {c}")),
            hits
        );
    }
    if let Some(s) = stats {
        dire!(
            "Bloqués par la politique par défaut : {} entrant, {} sortant ; autres protocoles : {} ; total bloqué : {}",
            s.default_in_blocked, s.default_out_blocked, s.other_blocked, s.blocked_total
        );
    }
}

fn print_interfaces(l: &[fv_core::network::IfaceInfo]) {
    if l.is_empty() {
        dire!("Aucune interface réseau utilisable.");
        return;
    }
    println!(
        "{:<8} {:<26} {:<10} {:<10} {}",
        t!("Nom"),
        t!("Type"),
        t!("État"),
        t!("Défaut"),
        t!("Adresses")
    );
    for i in l {
        println!(
            "{:<8} {:<26} {:<10} {:<10} {}",
            i.name,
            fv_i18n::tr(i.label.clone()),
            if i.up { t!("actif") } else { t!("sans lien") },
            if i.is_default {
                t!("route par défaut")
            } else {
                String::new()
            },
            i.addrs
                .iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

fn dir_shape_text(d: &fv_core::network::DirShape) -> String {
    if d.is_none() {
        return t!("aucune dégradation");
    }
    let mut v = Vec::new();
    if d.latency_ms > 0 || d.jitter_ms > 0 {
        v.push(t!("latence {} ms ± {} ms", d.latency_ms, d.jitter_ms));
    }
    if d.loss_pct > 0.0 {
        v.push(t!("perte {} %", d.loss_pct));
    }
    if d.rate_kbit > 0 {
        v.push(t!("débit {} kbit/s", d.rate_kbit));
    }
    if d.duplicate_pct > 0.0 {
        v.push(t!("duplication {} %", d.duplicate_pct));
    }
    if d.reorder_pct > 0.0 {
        v.push(t!("réordonnancement {} %", d.reorder_pct));
    }
    v.join(", ")
}

fn shape_text(c: &fv_core::network::ShapeConfig) -> String {
    if c.is_none() {
        return "Aucun".into();
    }
    format!(
        "{} — sortant (VM -> réseau) : {} ; entrant (réseau -> VM) : {}",
        fv_core::network::shape_profile_label(&c.profile_id()),
        dir_shape_text(&c.out),
        dir_shape_text(&c.inn)
    )
}

fn egress_text(e: &fv_core::network::EgressConfig) -> String {
    e.label()
}

fn print_egress_status(s: &fv_core::network::EgressStatus) {
    dire!(
        "  sortie : {} — {}   flux ouverts {}, refusés {}, coupés {}",
        s.label,
        if s.ok {
            "active".to_string()
        } else {
            format!("COUPÉE (coupure de sécurité : {})", s.reason)
        },
        s.opened,
        s.refused,
        format!(
            "{}{}",
            s.cut,
            match s.udp {
                Some(true) => t!(", UDP par le proxy"),
                Some(false) => t!(", UDP bloqué (proxy sans UDP ASSOCIATE)"),
                None => String::new(),
            }
        )
    );
}

fn print_shape_stats(s: &fv_core::network::ShapeStats) {
    dire!("  lien dégradé : {}", shape_text(&s.config));
    for (n, l) in [("sortant", &s.out), ("entrant", &s.inn)] {
        dire!(
            "    {n} : {} retardés, {} perdus volontairement, {} perdus (file du débit pleine), {} dupliqués, {} réordonnés, {} en file",
            l.delayed, l.lost, l.lost_rate, l.duplicated, l.reordered, l.queued
        );
    }
}

fn print_card_stats(c: &fv_core::network::CardStats) {
    dire!(
        "VM {} carte {} ({}) réseau {}  IP {}  câble {}",
        c.vm,
        c.nic + 1,
        c.mac,
        c.network,
        c.ip.map_or_else(|| "-".into(), |i| i.to_string()),
        if c.link_up { "branché" } else { "DÉBRANCHÉ" }
    );
    dire!(
        "  sortant (VM -> réseau) : {:>12}   {} trames, {}",
        fmt_bps(c.out_bps),
        c.out_frames,
        fmt_bytes(c.out_bytes)
    );
    dire!(
        "  entrant (réseau -> VM) : {:>12}   {} trames, {}",
        fmt_bps(c.in_bps),
        c.in_frames,
        fmt_bytes(c.in_bytes)
    );
    dire!(
        "  pertes : file pleine {}, câble débranché {}, pare-feu {}   connexions NAT actives : {}",
        c.drops_queue,
        c.drops_link,
        c.drops_firewall,
        c.connections
    );
    if !c.flows.is_empty() {
        dire!("  principaux flux :");
        for f in c.flows.iter().take(8) {
            dire!(
                "    {} {:<21} sortant {:>10}  entrant {:>10}  ({} s)",
                if f.tcp { "tcp" } else { "udp" },
                format!("{}:{}", f.dst, f.dst_port),
                fmt_bytes(f.out_bytes),
                fmt_bytes(f.in_bytes),
                f.age_secs
            );
        }
    }
    if c.firewall.blocked_total > 0 || !c.firewall.rules.is_empty() {
        dire!(
            "  pare-feu : {} paquet(s) bloqué(s) ({})",
            c.firewall.blocked_total,
            fw_label(c.firewall.template.as_deref(), c.firewall.rules.len())
        );
    }
    if let Some(s) = &c.shaping {
        print_shape_stats(s);
    }
    if let Some(e) = &c.egress {
        print_egress_status(e);
    }
}

struct ShapeArgs {
    profile: Option<String>,
    latency: Option<u32>,
    jitter: Option<u32>,
    loss: Option<f32>,
    rate: Option<u32>,
    duplicate: Option<f32>,
    reorder: Option<f32>,
    inbound: bool,
    out: bool,
    profiles: bool,
}

/// Réglages personnalisés fusionnés dans la configuration actuelle, pour les sens choisis.
fn merged_shape(
    cur: &fv_core::network::ShapeConfig,
    a: &ShapeArgs,
) -> fv_core::network::ShapeConfig {
    let mut c = cur.clone();
    let (do_out, do_in) = match (a.out, a.inbound) {
        (true, false) => (true, false),
        (false, true) => (false, true),
        _ => (true, true),
    };
    let apply = |d: &mut fv_core::network::DirShape| {
        if let Some(v) = a.latency {
            d.latency_ms = v;
        }
        if let Some(v) = a.jitter {
            d.jitter_ms = v;
        }
        if let Some(v) = a.loss {
            d.loss_pct = v;
        }
        if let Some(v) = a.rate {
            d.rate_kbit = v;
        }
        if let Some(v) = a.duplicate {
            d.duplicate_pct = v;
        }
        if let Some(v) = a.reorder {
            d.reorder_pct = v;
        }
    };
    if do_out {
        apply(&mut c.out);
    }
    if do_in {
        apply(&mut c.inn);
    }
    c.profile = Some("custom".into());
    c
}

fn run_shape(
    manager: &Manager,
    vm: &str,
    nic: usize,
    a: ShapeArgs,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    if a.profiles {
        if json_out {
            print_json(&json!(fv_core::network::SHAPE_PROFILES
                .iter()
                .map(|(id, label, d)| json!({ "id": id, "label": label, "description": d }))
                .collect::<Vec<_>>()));
        } else {
            for (id, label, d) in fv_core::network::SHAPE_PROFILES {
                println!("{id:<10} {:<22} {}", fv_i18n::tr(*label), fv_i18n::tr(*d));
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let custom = a.latency.is_some()
        || a.jitter.is_some()
        || a.loss.is_some()
        || a.rate.is_some()
        || a.duplicate.is_some()
        || a.reorder.is_some();
    if a.profile.is_some() && (a.inbound || a.out) {
        return Err(net_err(
            "--profile s'applique aux deux sens : retirez --in et --out",
        ));
    }
    if a.profile.is_some() && custom {
        return Err(net_err(
            "donnez soit --profile, soit des réglages (--latency, --jitter, --loss, --rate…), pas les deux",
        ));
    }
    let cfg = if let Some(p) = &a.profile {
        manager.nic_shaping_profile(vm, nic, p)?
    } else if custom {
        let cur = manager.nic_shaping(vm, nic)?;
        manager.nic_shaping_set(vm, nic, merged_shape(&cur, &a))?
    } else {
        manager.nic_shaping(vm, nic)?
    };
    let live = manager
        .network_stats(None, Some(vm))
        .ok()
        .and_then(|v| v.into_iter().find(|c| c.nic as usize == nic))
        .and_then(|c| c.shaping);
    if json_out {
        print_json(
            &json!({ "vm": vm, "nic": nic + 1, "profile": cfg.profile_id(), "config": cfg, "live": live }),
        );
    } else {
        dire!(
            "« {vm} » carte {} : qualité du lien : {}",
            nic + 1,
            shape_text(&cfg)
        );
        if let Some(s) = live {
            print_shape_stats(&s);
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)] // arguments de la ligne de commande
fn run_egress(
    manager: &Manager,
    vm: &str,
    nic: usize,
    mode: Vec<String>,
    user: Option<String>,
    password_stdin: bool,
    dns: Option<String>,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::network::EgressConfig;
    let dns = match dns {
        Some(d) => Some(
            d.parse::<std::net::Ipv4Addr>()
                .map_err(|_| net_err(format!("--dns : adresse IPv4 invalide « {d} »")))?,
        ),
        None => None,
    };
    let hp = |s: Option<&String>| -> Result<(String, u16), CoreError> {
        let s = s.ok_or_else(|| net_err("attendu : hôte:port"))?;
        fv_net::egress::parse_host_port(s).map_err(net_err)
    };
    let new_cfg = match mode.first().map(String::as_str) {
        None => None,
        Some("default" | "normal" | "none") => Some(EgressConfig::Default),
        Some("interface") => Some(EgressConfig::Interface {
            name: mode
                .get(1)
                .cloned()
                .ok_or_else(|| net_err("attendu : interface NOM (voir `network interfaces`)"))?,
            dns,
        }),
        Some("socks5") => {
            let (host, port) = hp(mode.get(1))?;
            Some(EgressConfig::Socks5 {
                host,
                port,
                user: user.clone(),
                dns,
            })
        }
        Some("http") => {
            let (host, port) = hp(mode.get(1))?;
            Some(EgressConfig::Http {
                host,
                port,
                user: user.clone(),
                dns,
            })
        }
        Some(o) => {
            return Err(net_err(format!(
                "mode « {o} » inconnu (default, interface NOM, socks5 HÔTE:PORT, http HÔTE:PORT)"
            )))
        }
    };
    let cfg = match new_cfg {
        Some(c) => {
            let password = if c.user().is_some() {
                if password_stdin {
                    let mut l = String::new();
                    std::io::stdin()
                        .read_line(&mut l)
                        .map_err(|e| net_err(e.to_string()))?;
                    let p = l.trim_end_matches(['\r', '\n']).to_string();
                    if p.is_empty() {
                        return Err(net_err("mot de passe vide sur l'entrée standard"));
                    }
                    Some(p)
                } else {
                    std::env::var("FV_PROXY_PASSWORD")
                        .ok()
                        .filter(|p| !p.is_empty())
                }
            } else {
                None
            };
            manager.nic_egress_set(vm, nic, c, password.as_deref())?
        }
        None => manager.nic_egress(vm, nic)?,
    };
    let live = manager
        .network_stats(None, Some(vm))
        .ok()
        .and_then(|v| v.into_iter().find(|c| c.nic as usize == nic))
        .and_then(|c| c.egress);
    if json_out {
        print_json(&json!({
            "vm": vm, "nic": nic + 1, "config": cfg, "label": cfg.label(),
            "password_in_keychain": manager.nic_egress_has_password(vm, nic).unwrap_or(false),
            "live": live,
        }));
    } else {
        dire!(
            "« {vm} » carte {} : sortie : {}",
            nic + 1,
            egress_text(&cfg)
        );
        if cfg.user().is_some() {
            dire!(
                "  utilisateur {} ; mot de passe {} dans le Trousseau",
                cfg.user().unwrap_or(""),
                if manager.nic_egress_has_password(vm, nic).unwrap_or(false) {
                    "présent"
                } else {
                    "ABSENT"
                }
            );
        }
        if let Some(s) = live {
            print_egress_status(&s);
        } else if !cfg.is_default() {
            dire!("  (VM arrêtée : l'état de la sortie s'affichera au démarrage)");
        }
    }
    Ok(ExitCode::SUCCESS)
}

static STOP_LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
extern "C" fn on_sigint(_: libc::c_int) {
    STOP_LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Capture de `capture live` : arrêtée et retirée sur toute sortie (erreur, tube fermé, fin).
struct LiveCapture<'a> {
    manager: &'a Manager,
    id: u32,
}

impl Drop for LiveCapture<'_> {
    fn drop(&mut self) {
        let _ = self.manager.capture_stop(self.id);
        let _ = self.manager.capture_remove(self.id);
    }
}

fn dir_text(d: fv_core::capture::CaptureDir) -> &'static str {
    match d {
        fv_core::capture::CaptureDir::FromVm => "VM→",
        fv_core::capture::CaptureDir::ToVm => "→VM",
        fv_core::capture::CaptureDir::FromGateway => "GW→",
        fv_core::capture::CaptureDir::FromUplink => "NET→",
    }
}

/// Une ligne de paquet : `   12  12:34:56.123456  VM→  app3d carte 1  10.0.2.15:5000 → 10.0.2.3:53  DNS  70  Requête…`.
fn packet_line(r: &fv_core::capture::PacketRow, with_iface: bool) -> String {
    let mark = match r.verdict {
        fv_core::capture::CaptureVerdict::Pass => String::new(),
        v => format!("  [{}]", fv_i18n::tr(v.label()).to_uppercase()),
    };
    format!(
        "{:>6}  {}  {:<3} {}{} → {}  {:<6} {:>5}  {}{}",
        r.seq,
        fv_core::capture::clock_text(r.ts_ns),
        dir_text(r.dir),
        if with_iface {
            format!("{}  ", r.iface)
        } else {
            String::new()
        },
        r.src,
        r.dst,
        r.proto,
        r.len,
        fv_i18n::tr(r.info.clone()),
        mark
    )
}

fn print_tree(nodes: &[fv_core::capture::TreeNode], depth: usize) {
    for n in nodes {
        println!("{}{}", "  ".repeat(depth), fv_i18n::tr(n.label.clone()));
        print_tree(&n.children, depth + 1);
    }
}

fn capture_line(c: &fv_core::capture::CaptureInfo) -> String {
    let file = c
        .file
        .as_ref()
        .map(|f| t!(", fichier {f} ({} paquets)", c.file_packets))
        .unwrap_or_default();
    let error = c
        .file_error
        .as_ref()
        .map(|e| t!(" [ERREUR fichier : {e}]"))
        .unwrap_or_default();
    t!(
        "Capture {} : {} — {} — filtre : {} — {} vus, {} retenus ({} bloqués), tampon {} paquets / {} (écartés {}){}",
        c.id,
        fv_i18n::tr(c.target_text.clone()),
        if c.running { t!("en cours") } else { t!("arrêtée") },
        if c.filter.is_empty() { t!("aucun") } else { c.filter.clone() },
        c.seen,
        c.matched,
        c.blocked,
        c.stored,
        fmt_bytes(c.stored_bytes),
        c.overwritten,
        format!("{file}{error}")
    )
}

/// Flux TCP reconstitué : seuls les titres sont traduits, jamais les données échangées.
fn stream_text(s: String) -> String {
    s.split_inclusive('\n')
        .map(|l| {
            let body = l.trim_end_matches('\n');
            if ["Flux TCP ", "[... ", "--- "]
                .iter()
                .any(|p| body.starts_with(p))
            {
                format!("{}{}", fv_i18n::tr(body), &l[body.len()..])
            } else {
                l.to_string()
            }
        })
        .collect()
}

fn run_capture(
    manager: &Manager,
    command: CaptureCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::capture::{CaptureSpec, Filter};
    let net_err = |s: String| CoreError::Network(s);
    let filter_of = |f: &Option<String>| -> Result<Filter, CoreError> {
        let t = f.as_deref().unwrap_or("");
        Filter::parse(t).map_err(|e| net_err(e.explain(t)))
    };
    let spec_of = |target: &str,
                   nic: Option<usize>,
                   filter: Option<String>,
                   file: Option<PathBuf>,
                   overwrite: bool,
                   snaplen: u32,
                   buffer_mb: u64|
     -> Result<CaptureSpec, CoreError> {
        filter_of(&filter)?;
        let mut s =
            CaptureSpec::new(manager.capture_target(target, nic.map(|n| nic_index(n) as u32))?);
        s.filter = filter.unwrap_or_default();
        s.file = file.map(|f| f.to_string_lossy().into_owned());
        s.overwrite = overwrite;
        s.snaplen = snaplen;
        s.buffer_bytes = buffer_mb.saturating_mul(1 << 20);
        Ok(s)
    };
    match command {
        CaptureCommand::Start {
            target,
            nic,
            filter,
            file,
            overwrite,
            snaplen,
            buffer_mb,
        } => {
            let spec = spec_of(&target, nic, filter, file, overwrite, snaplen, buffer_mb)?;
            let c = manager.capture_start(spec)?;
            if json_out {
                print_json(&serde_json::to_value(&c).unwrap_or_default());
            } else {
                println!("{}", capture_line(&c));
                dire!(
                    "Lire : fvctl capture show {0} (--packet N, --follow N) ; arrêter : fvctl capture stop {0}",
                    c.id
                );
            }
        }
        CaptureCommand::List => {
            let l = manager.capture_list()?;
            if json_out {
                print_json(&serde_json::to_value(&l).unwrap_or_default());
            } else if l.is_empty() {
                dire!("Aucune capture.");
            }
            if !json_out {
                for c in &l {
                    println!("{}", capture_line(c));
                }
            }
        }
        CaptureCommand::Stop { id, remove } => {
            let c = manager.capture_stop(id)?;
            if remove {
                manager.capture_remove(id)?;
            }
            if json_out {
                print_json(&serde_json::to_value(&c).unwrap_or_default());
            } else {
                println!("{}", capture_line(&c));
                dire!(
                    "{}",
                    if remove {
                        "Capture arrêtée et libérée."
                    } else {
                        "Capture arrêtée ; le tampon reste lisible (fvctl capture show/export), `fvctl capture remove` le libère."
                    }
                );
            }
        }
        CaptureCommand::Remove { id } => {
            manager.capture_remove(id)?;
            if !json_out {
                dire!("Capture {id} libérée.");
            }
        }
        CaptureCommand::Show {
            id,
            count,
            from,
            filter,
            packet,
            follow,
            hex,
        } => {
            if let Some(seq) = follow {
                let s = manager.capture_follow(id, seq)?;
                if json_out {
                    print_json(&serde_json::to_value(&s).unwrap_or_default());
                } else {
                    print!("{}", stream_text(fv_core::capture::render_stream(&s, hex)));
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(seq) = packet {
                let d = manager.capture_packet(id, seq)?;
                if json_out {
                    print_json(&serde_json::to_value(&d).unwrap_or_default());
                } else {
                    println!("{}", packet_line(&d.row, true));
                    dire!(
                        "Longueur {} octets (conservés : {}){}",
                        d.row.len,
                        d.row.caplen,
                        match d.row.verdict {
                            fv_core::capture::CaptureVerdict::Pass => String::new(),
                            v => format!(" — {}", fv_i18n::tr(v.label()).to_uppercase()),
                        }
                    );
                    // Même explication que dans la fenêtre « Capture » de l'app.
                    if let Some(why) = fv_core::logic::capture::verdict_explanation(
                        fv_core::logic::capture::verdict_key(d.row.verdict),
                    ) {
                        dire!("{why}");
                    }
                    print_tree(&d.tree, 0);
                    println!();
                    print!(
                        "{}",
                        fv_core::capture::hexdump(
                            &fv_core::capture::hex_decode(&d.hex).unwrap_or_default()
                        )
                    );
                }
                return Ok(ExitCode::SUCCESS);
            }
            let f = filter.unwrap_or_default();
            let page = match from {
                Some(n) => manager.capture_read(id, n, count as u32, &f)?,
                None => {
                    // Les dernières lignes : on lit tout (par pages), on garde la fin.
                    let mut all = vec![];
                    let mut after = 1;
                    let mut last = manager.capture_read(id, 1, 1, &f)?;
                    loop {
                        let p = manager.capture_read(id, after, 2000, &f)?;
                        let done = p.rows.is_empty() || p.next > p.last;
                        after = p.next;
                        all.extend(p.rows);
                        if done {
                            last.next = p.next;
                            last.first = p.first;
                            last.last = p.last;
                            last.running = p.running;
                            break;
                        }
                    }
                    let skip = all.len().saturating_sub(count);
                    last.rows = all.split_off(skip);
                    last
                }
            };
            if json_out {
                print_json(&serde_json::to_value(&page).unwrap_or_default());
            } else {
                for r in &page.rows {
                    println!("{}", packet_line(r, true));
                }
                dire!(
                    "({} ligne(s) ; paquets {}–{} dans le tampon ; capture {})",
                    page.rows.len(),
                    page.first,
                    page.last,
                    if page.running {
                        "en cours"
                    } else {
                        "arrêtée"
                    }
                );
            }
        }
        CaptureCommand::Export {
            id,
            file,
            filter,
            overwrite,
        } => {
            let f = filter.unwrap_or_default();
            filter_of(&Some(f.clone()))?;
            let n = manager.capture_export(id, &file, &f, overwrite)?;
            if json_out {
                print_json(&json!({ "packets": n, "file": file }));
            } else {
                dire!(
                    "{n} paquet(s) écrit(s) dans {} (pcapng).",
                    fv_core::capture::absolute(&file)?.display()
                );
            }
        }
        CaptureCommand::Live {
            target,
            nic,
            filter,
            snaplen,
            file,
            count,
            seconds,
        } => {
            let spec = spec_of(&target, nic, filter, file, false, snaplen, 8)?;
            let c = manager.capture_start(spec)?;
            let live = LiveCapture { manager, id: c.id };
            // SAFETY: gestionnaire minimal (drapeau atomique).
            unsafe {
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    libc::signal(signal, on_sigint as *const () as usize);
                }
            }
            if !json_out {
                // `writeln!` : un tube fermé (`| head`) ne doit pas faire paniquer.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}",
                    t!("{} — Ctrl-C pour arrêter.", c.target_text)
                );
            }
            let start = std::time::Instant::now();
            let (mut after, mut shown) = (1u64, 0usize);
            while !STOP_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
                let p = manager.capture_read(c.id, after, 500, "")?;
                after = p.next;
                for r in &p.rows {
                    let line = if json_out {
                        let value = serde_json::to_value(r).unwrap_or_default();
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    } else {
                        packet_line(r, false)
                    };
                    if writeln!(std::io::stdout(), "{line}").is_err() {
                        STOP_LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                    shown += 1;
                    if count.is_some_and(|n| shown >= n) {
                        STOP_LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                }
                if seconds.is_some_and(|s| start.elapsed() >= Duration::from_secs(s)) {
                    break;
                }
                if p.rows.is_empty() {
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
            let end = manager.capture_stop(c.id);
            drop(live);
            if !json_out {
                if let Ok(e) = end {
                    let _ = writeln!(
                        std::io::stderr(),
                        "{}",
                        t!(
                            "{shown} paquet(s) affiché(s) ; {} retenus, {} bloqués.",
                            e.matched,
                            e.blocked
                        )
                    );
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_stats(
    manager: &Manager,
    target: &str,
    watch: bool,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let is_net = manager.network_list()?.iter().any(|n| n.def.name == target);
    loop {
        let st = if is_net {
            manager.network_stats(Some(target), None)?
        } else {
            manager.get(target)?; // VM inconnue : erreur claire
            manager.network_stats(None, Some(target))?
        };
        if json_out {
            print_json(&serde_json::to_value(&st).unwrap_or_default());
        } else {
            if watch {
                print!("\x1b[2J\x1b[H");
            }
            if st.is_empty() {
                dire!(
                    "Aucune carte connectée pour « {target} » (VM arrêtée, ou VM en mode « user » historique)."
                );
            }
            for c in &st {
                print_card_stats(c);
            }
        }
        if !watch {
            return Ok(ExitCode::SUCCESS);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn run_forward(
    manager: &Manager,
    command: ForwardCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::network::FwdProto;
    let net_err = |s: String| CoreError::Network(s);
    let protos = |p: &str| -> Result<Vec<FwdProto>, CoreError> {
        match p {
            "both" | "tcp+udp" => Ok(vec![FwdProto::Tcp, FwdProto::Udp]),
            o => FwdProto::parse(o)
                .map(|x| vec![x])
                .ok_or_else(|| net_err(format!("protocole « {o} » inconnu (tcp, udp, both)"))),
        }
    };
    match command {
        ForwardCommand::List { network } => {
            let l = manager.forward_list(network.as_deref())?;
            if json_out {
                print_json(
                    &serde_json::to_value(
                        l.iter()
                            .map(|(n, s)| json!({"network": n, "status": s}))
                            .collect::<Vec<_>>(),
                    )
                    .unwrap_or_default(),
                );
            } else if l.is_empty() {
                dire!("Aucune redirection de port.");
            } else {
                for (n, s) in &l {
                    print_forward_status(n, s);
                }
            }
        }
        ForwardCommand::Add {
            network,
            port,
            target,
            target_port,
            proto,
            listen,
            confirm_exposure,
        } => {
            let listen = match listen.as_deref() {
                None => None,
                Some(l) => Some(
                    l.parse::<std::net::Ipv4Addr>()
                        .map_err(|_| net_err(format!("adresse d'écoute invalide : {l}")))?,
                ),
            };
            let mut added = Vec::new();
            for p in protos(&proto)? {
                added.push(manager.forward_add(
                    &network,
                    p,
                    port,
                    &target,
                    target_port,
                    listen,
                    confirm_exposure,
                )?);
            }
            if json_out {
                print_json(&serde_json::to_value(&added).unwrap_or_default());
            } else {
                for f in &added {
                    dire!("Redirection ajoutée : {}", f.describe());
                    if f.listen.is_unspecified() {
                        dire!("  ATTENTION : le port {} est joignable depuis tout le réseau local du Mac.", f.port);
                    }
                }
                dire!("(active tant que fv-netd tourne et que la VM visée est démarrée ; la VM doit avoir une adresse. Une VM en mode « user » historique n'est pas concernée.)");
            }
        }
        ForwardCommand::Remove { port, proto } => {
            for p in protos(&proto)? {
                match manager.forward_remove(p, port) {
                    Ok(f) => {
                        if !json_out {
                            dire!("Redirection supprimée : {}", f.describe());
                        }
                    }
                    // « both » : une seule des deux peut exister.
                    Err(_) if proto == "both" => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_firewall(
    manager: &Manager,
    vm: &str,
    nic: usize,
    command: FirewallCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::network::{FwAction, FwDirection, FwProto, FwRule};
    let net_err = |s: String| CoreError::Network(s);
    let cfg = match command {
        FirewallCommand::Templates => {
            if json_out {
                print_json(&json!(fv_core::network::FW_TEMPLATES
                    .iter()
                    .map(|(id, label)| json!({ "id": id, "label": label }))
                    .collect::<Vec<_>>()));
                return Ok(ExitCode::SUCCESS);
            }
            for (id, label) in fv_core::network::FW_TEMPLATES {
                println!("{id:<14} {}", fv_i18n::tr(label));
            }
            return Ok(ExitCode::SUCCESS);
        }
        FirewallCommand::Show => {
            let c = manager.nic_firewall(vm, nic)?;
            let stats = manager
                .network_stats(None, Some(vm))
                .ok()
                .and_then(|v| v.into_iter().find(|s| s.nic as usize == nic))
                .map(|s| s.firewall);
            if json_out {
                print_json(&json!({ "config": c, "stats": stats }));
            } else {
                print_firewall(&c, stats.as_ref());
            }
            return Ok(ExitCode::SUCCESS);
        }
        FirewallCommand::Template { name } => manager.nic_firewall_template(vm, nic, &name)?,
        FirewallCommand::Add {
            dir,
            action,
            proto,
            net,
            ports,
            comment,
            at,
        } => {
            let mut r = FwRule::new(
                FwDirection::parse(&dir)
                    .ok_or_else(|| net_err(format!("sens « {dir} » inconnu (in, out)")))?,
                FwAction::parse(&action).ok_or_else(|| {
                    net_err(format!("action « {action} » inconnue (allow, block)"))
                })?,
            )
            .proto(FwProto::parse(&proto).ok_or_else(|| {
                net_err(format!(
                    "protocole « {proto} » inconnu (tcp, udp, icmp, any)"
                ))
            })?);
            r.net = net;
            r.ports = ports;
            r.comment = comment;
            if at == Some(0) {
                return Err(net_err("--at : les positions commencent à 1".into()));
            }
            manager.nic_firewall_add_rule(vm, nic, r, at.map(|a| a - 1))?
        }
        FirewallCommand::Remove { n } => {
            if n == 0 {
                return Err(net_err("les règles sont numérotées à partir de 1".into()));
            }
            manager.nic_firewall_remove_rule(vm, nic, n - 1)?
        }
        FirewallCommand::Default {
            inbound,
            out,
            block_other,
        } => {
            let p = |s: Option<String>| -> Result<Option<FwAction>, CoreError> {
                s.map(|x| {
                    FwAction::parse(&x)
                        .ok_or_else(|| net_err(format!("« {x} » : allow ou block attendu")))
                })
                .transpose()
            };
            manager.nic_firewall_defaults(vm, nic, p(inbound)?, p(out)?, block_other)?
        }
    };
    if json_out {
        print_json(&serde_json::to_value(&cfg).unwrap_or_default());
    } else {
        dire!(
            "Pare-feu de « {vm} » carte {} (appliqué à chaud si la VM tourne) :",
            nic + 1
        );
        print_firewall(&cfg, None);
    }
    Ok(ExitCode::SUCCESS)
}

/// Dossier qui contient `install-net-helper.sh` et le binaire : à côté de l'app (`Resources`) ou
/// dans le dépôt (`scripts/` et `target/release/`). Aucun de ces chemins n'est exécuté ici.
fn net_helper_dirs() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let exe_dir = exe.parent()?.to_path_buf();
    let mut dir = exe_dir.clone();
    // dans l'app : Contents/MacOS/fvctl -> Contents/Resources/net-helper
    let res = dir.parent()?.join("Resources/net-helper");
    if res.join("install-net-helper.sh").is_file() {
        return Some((res.clone(), res));
    }
    // dans le dépôt : target/release/fvctl -> <dépôt>/scripts, <dépôt>/target/release
    for _ in 0..4 {
        let scripts = dir.parent()?.join("scripts");
        if scripts.join("install-net-helper.sh").is_file() {
            return Some((scripts, exe_dir));
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

fn tunnel_line(t: &fv_core::tunnel::TunnelInfo) -> String {
    use fv_core::tunnel::TunnelKind;
    let what = match &t.def.kind {
        TunnelKind::CloudflareQuick => t!("Cloudflare rapide"),
        TunnelKind::CloudflareNamed { hostname } => t!("Cloudflare nommé ({hostname})"),
        TunnelKind::TailscaleServe { mode, funnel, .. } => format!(
            "Tailscale {} {}",
            if *funnel { "Funnel (PUBLIC)" } else { "serve" },
            mode.label()
        ),
    };
    let state = match t.state.as_str() {
        "connected" => t!("connecté"),
        "starting" => t!("démarrage"),
        "waiting" => t!("attente"),
        "error" => t!("ERREUR"),
        _ => t!("arrêté"),
    };
    let mut l = format!(
        "{}  {} {} port {}  {}  [{}] {}",
        t.def.id,
        t.def.vm,
        t!("carte {}", t.def.nic + 1),
        t.def.port,
        what,
        state,
        if t.def.autostart {
            t!("toujours")
        } else {
            t!("à la demande")
        },
    );
    if let Some(u) = &t.url {
        l.push_str(&format!("  {u}"));
    }
    if !t.detail.is_empty() {
        l.push_str(&format!("\n      {}", fv_i18n::tr(t.detail.clone())));
    }
    if !t.tool_ok {
        l.push_str("\n      ");
        l.push_str(&t!(
            "outil manquant : {}",
            t.tool_problem.as_deref().unwrap_or("?")
        ));
    }
    l
}

fn copy_to_clipboard(text: &str) -> Result<(), CoreError> {
    use std::io::Write;
    let mut c = std::process::Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| net_err(format!("pbcopy : {e}")))?;
    if let Some(mut i) = c.stdin.take() {
        let _ = i.write_all(text.as_bytes());
    }
    let _ = c.wait();
    Ok(())
}

/// Attend qu'un tunnel soit connecté (ou en erreur), jusqu'à 30 s.
fn wait_tunnel(manager: &Manager, id: &str) -> Result<fv_core::tunnel::TunnelInfo, CoreError> {
    let t0 = std::time::Instant::now();
    loop {
        let t = manager.tunnel_get(id)?;
        if matches!(t.state.as_str(), "connected" | "error")
            || t0.elapsed() > std::time::Duration::from_secs(30)
        {
            return Ok(t);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

fn read_token(token_stdin: bool) -> Result<Option<String>, CoreError> {
    if token_stdin {
        let mut l = String::new();
        std::io::stdin()
            .read_line(&mut l)
            .map_err(|e| net_err(e.to_string()))?;
        return Ok(Some(l.trim().to_string()).filter(|t| !t.is_empty()));
    }
    Ok(std::env::var("FV_TUNNEL_TOKEN")
        .ok()
        .filter(|t| !t.is_empty()))
}

fn run_tunnel(
    manager: &Manager,
    command: TunnelCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::tunnel::{TsMode, TunnelKind, TunnelSpec};
    match command {
        TunnelCommand::List { vm } => {
            let l = manager.tunnel_list(vm.as_deref())?;
            if json_out {
                print_json(&serde_json::to_value(&l).unwrap_or_default());
            } else if l.is_empty() {
                dire!("Aucun tunnel. Ajout : fvctl tunnel add <vm> cloudflare-quick --port 80 --confirm-public");
            } else {
                for t in &l {
                    println!("{}", tunnel_line(t));
                }
            }
        }
        TunnelCommand::Tools { set, clear } => {
            if let Some(s) = set {
                let (tool, path) = s
                    .split_once('=')
                    .ok_or_else(|| net_err("--set attend outil=chemin (cloudflared=/chemin)"))?;
                manager.tunnel_set_tool_path(tool, Some(path))?;
            }
            if let Some(c) = clear {
                manager.tunnel_set_tool_path(&c, None)?;
            }
            let tools = manager.tunnel_tools()?;
            if json_out {
                print_json(&serde_json::to_value(&tools).unwrap_or_default());
            } else {
                for t in &tools {
                    match &t.path {
                        Some(p) => {
                            println!(
                                "{} : {}{}{}",
                                t.name,
                                p,
                                t.version
                                    .as_ref()
                                    .map_or(String::new(), |v| format!(" ({v})")),
                                if t.configured {
                                    t!(" [chemin choisi]")
                                } else {
                                    String::new()
                                }
                            );
                            if let Some(pb) = &t.problem {
                                dire!("  attention : {pb}");
                            }
                            if let Some(ts) = &t.tailscale {
                                dire!(
                                    "  état : {}, nom {}, adresses {}",
                                    ts.backend,
                                    ts.dns_name,
                                    ts.ips.join(", ")
                                );
                            }
                        }
                        None => dire!(
                            "{} : introuvable. {}",
                            t.name,
                            t.problem.as_deref().unwrap_or("")
                        ),
                    }
                }
            }
        }
        TunnelCommand::Add {
            vm,
            kind,
            port,
            hostname,
            token_stdin,
            mode,
            listen_port,
            funnel,
            https,
            nic,
            on_demand,
            confirm_public,
        } => {
            let kind = match kind.as_str() {
                "cloudflare-quick" | "quick" => TunnelKind::CloudflareQuick,
                "cloudflare-named" | "named" => TunnelKind::CloudflareNamed {
                    hostname: hostname
                        .clone()
                        .ok_or_else(|| net_err("cloudflare-named exige --hostname"))?,
                },
                "tailscale-serve" | "tailscale" => TunnelKind::TailscaleServe {
                    mode: match mode.as_deref() {
                        None if funnel => TsMode::Https,
                        None => TsMode::Tcp,
                        Some(m) => TsMode::parse(m)
                            .ok_or_else(|| net_err("--mode : tcp, https ou http"))?,
                    },
                    listen_port,
                    funnel,
                },
                o => {
                    return Err(net_err(format!(
                        "type « {o} » inconnu (cloudflare-quick, cloudflare-named, tailscale-serve)"
                    )))
                }
            };
            let token = if matches!(kind, TunnelKind::CloudflareNamed { .. }) {
                read_token(token_stdin)?
            } else {
                None
            };
            let t = manager.tunnel_add(
                &vm,
                TunnelSpec {
                    kind,
                    port,
                    nic: nic_index(nic) as u32,
                    https_backend: https,
                    autostart: !on_demand,
                },
                token.as_deref(),
                confirm_public,
            )?;
            if json_out {
                print_json(&serde_json::to_value(&t).unwrap_or_default());
            } else {
                dire!("Tunnel {} créé.", t.def.id);
                if let Some(w) = &t.warning {
                    dire!("{w}");
                }
                if let Some(h) = &t.service_hint {
                    dire!(
                        "Cloudflare : dans le tableau de bord Zero Trust, le nom d'hôte public doit pointer vers le service {h} (HTTP)."
                    );
                }
                if t.vm_running && t.def.autostart {
                    let t = wait_tunnel(manager, &t.def.id)?;
                    println!("{}", tunnel_line(&t));
                } else if t.def.autostart {
                    dire!("Il sera lancé au prochain démarrage de la VM.");
                } else {
                    dire!("À la demande : fvctl tunnel start {}", t.def.id);
                }
            }
        }
        TunnelCommand::Remove { id } => {
            manager.tunnel_remove(&id)?;
            if !json_out {
                dire!("Tunnel {id} supprimé.");
            }
        }
        TunnelCommand::Start { id, no_wait, copy } => {
            manager.tunnel_start(&id)?;
            let t = if no_wait {
                manager.tunnel_get(&id)?
            } else {
                wait_tunnel(manager, &id)?
            };
            if json_out {
                print_json(&serde_json::to_value(&t).unwrap_or_default());
            } else {
                println!("{}", tunnel_line(&t));
            }
            if copy {
                if let Some(u) = &t.url {
                    copy_to_clipboard(u)?;
                }
            }
            if t.state == "error" {
                return Ok(ExitCode::from(1));
            }
        }
        TunnelCommand::Stop { id } => {
            manager.tunnel_stop(&id)?;
            if !json_out {
                dire!("Tunnel {id} arrêté.");
            }
        }
        TunnelCommand::Url { id, copy } => {
            let t = manager.tunnel_get(&id)?;
            let Some(u) = t.url.clone() else {
                return Err(net_err(format!(
                    "le tunnel {id} n'a pas d'URL (état : {})",
                    t.state
                )));
            };
            println!("{u}");
            if copy {
                copy_to_clipboard(&u)?;
            }
        }
        TunnelCommand::Logs { id, lines } => {
            for l in manager.tunnel_logs(&id, lines)? {
                println!("{l}");
            }
        }
        TunnelCommand::SetToken { id, token_stdin } => {
            let t = read_token(token_stdin)?
                .ok_or_else(|| net_err("jeton absent (--token-stdin ou FV_TUNNEL_TOKEN)"))?;
            manager.tunnel_set_token(&id, &t)?;
            if !json_out {
                dire!("Jeton du tunnel {id} enregistré au Trousseau.");
            }
        }
        TunnelCommand::Mode { id, mode } => {
            let always = match mode.as_str() {
                "always" | "toujours" => true,
                "on-demand" | "demande" | "à-la-demande" => false,
                o => return Err(net_err(format!("mode « {o} » inconnu (always, on-demand)"))),
            };
            manager.tunnel_set_autostart(&id, always)?;
            if !json_out {
                dire!(
                    "Tunnel {id} : {}.",
                    if always { "toujours" } else { "à la demande" }
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_net_helper(command: NetHelperCommand, json_out: bool) -> Result<ExitCode, CoreError> {
    let q = |p: &std::path::Path| fv_core::logic::network::shell_quote(&p.display().to_string());
    match command {
        NetHelperCommand::Status => {
            let st = fv_core::network::helper_state();
            if json_out {
                print_json(&serde_json::to_value(&st).unwrap_or_default());
            } else {
                dire!("{}", st.describe());
                if !st.is_ready() {
                    dire!("Installation : fvctl net-helper install-command");
                }
            }
            return Ok(if st.is_ready() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            });
        }
        NetHelperCommand::InstallCommand { no_sandbox } => {
            let Some((scripts, bin_dir)) = net_helper_dirs() else {
                return Err(CoreError::Network(
                    "scripts d'installation introuvables (lancer scripts/build-net-helper.sh dans le dépôt, \
                     ou utiliser l'app)"
                        .into(),
                ));
            };
            let bin = bin_dir.join("fv-net-helper");
            if !bin.is_file() {
                return Err(CoreError::Network(format!(
                    "binaire {} introuvable : lancer scripts/build-net-helper.sh d'abord",
                    bin.display()
                )));
            }
            // SAFETY: lecture de l'uid, sans effet de bord.
            let uid = unsafe { libc::getuid() };
            // Programme Rust (sans shell) s'il est livré ; sinon le script d'origine, en repli.
            // L'uid est toujours explicite : plus de dépendance à SUDO_UID.
            let setup = bin_dir.join("fv-net-helper-setup");
            let cmd = if setup.is_file() {
                format!(
                    "sudo {} install --binary {} --uid {uid}{}",
                    q(&setup),
                    q(&bin),
                    if no_sandbox { " --no-sandbox" } else { "" }
                )
            } else {
                format!(
                    "sudo {} --binary {} --uid {uid}{}",
                    q(&scripts.join("install-net-helper.sh")),
                    q(&bin),
                    if no_sandbox { " --no-sandbox" } else { "" }
                )
            };
            if json_out {
                print_json(&serde_json::json!({ "command": cmd }));
            } else {
                dire!("À lancer vous-même dans un Terminal (fvctl n'exécute jamais sudo) :\n\n  {cmd}\n");
                dire!("L'assistant est un démon root (launchd) qui ouvre vmnet ou BPF pour fv-netd, rien d'autre.");
                dire!("Modèle de menace : docs/phase-15e.md. Retrait : fvctl net-helper uninstall-command");
            }
        }
        NetHelperCommand::UninstallCommand { purge_logs } => {
            let Some((scripts, bin_dir)) = net_helper_dirs() else {
                return Err(CoreError::Network("scripts introuvables".into()));
            };
            let setup = bin_dir.join("fv-net-helper-setup");
            let cmd = if setup.is_file() {
                format!(
                    "sudo {} uninstall{}",
                    q(&setup),
                    if purge_logs { " --purge-logs" } else { "" }
                )
            } else {
                format!(
                    "sudo {}{}",
                    q(&scripts.join("uninstall-net-helper.sh")),
                    if purge_logs { " --purge-logs" } else { "" }
                )
            };
            if json_out {
                print_json(&serde_json::json!({ "command": cmd }));
            } else {
                dire!("À lancer vous-même dans un Terminal :\n\n  {cmd}\n");
            }
        }
        NetHelperCommand::Interfaces => {
            let l = fv_core::network::bridgeable_interfaces();
            if json_out {
                print_json(&serde_json::to_value(&l).unwrap_or_default());
            } else {
                println!(
                    "{:<6} {:<10} {:<5} {:<5} {:<34} {}",
                    t!("NOM"),
                    t!("TYPE"),
                    "USB",
                    t!("ACTIF"),
                    t!("LIBELLÉ"),
                    t!("ADRESSES")
                );
                for i in l {
                    println!(
                        "{:<6} {:<10} {:<5} {:<5} {:<34} {}{}",
                        i.name,
                        i.kind,
                        if i.usb { t!("oui") } else { t!("non") },
                        if i.up { t!("oui") } else { t!("non") },
                        fv_i18n::tr(i.label.clone()),
                        i.addrs
                            .iter()
                            .map(|a| a.to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                        if i.is_default {
                            t!("  (route par défaut du Mac : pont déconseillé)")
                        } else {
                            String::new()
                        }
                    );
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `fvctl network topology` : le graphe de l'éditeur de topologie (`fv_core::logic::topology`),
/// décrit en texte ou en JSON. Les débits en direct ne sont pas lus (aucune VM n'est contactée).
fn run_network_topology(manager: &Manager, json_out: bool) -> Result<(), CoreError> {
    use fv_core::logic::topology as topo;
    let nets = manager.network_list()?;
    let mut input = topo::Input {
        networks: nets.iter().map(topo::Net::from_info).collect(),
        interfaces: manager
            .network_interfaces()
            .iter()
            .map(topo::Iface::from_info)
            .collect(),
        helper_ready: fv_core::network::helper_state().is_ready(),
        ..topo::Input::default()
    };
    for n in &nets {
        input
            .forwards
            .extend(n.def.forwards.iter().map(|_| n.def.name.clone()));
    }
    for vm in manager.list()? {
        let name = vm.config.name.clone();
        let nics = manager.vm_nics(&name).unwrap_or_default();
        input.nics.insert(
            name.clone(),
            nics.iter().map(topo::Nic::from_info).collect(),
        );
        input.vms.push(topo::Vm {
            name,
            state: vm.state.clone(),
        });
    }
    for t in manager.tunnel_list(None).unwrap_or_default() {
        input
            .tunnels
            .entry(t.def.vm.clone())
            .or_default()
            .push(topo::Tunnel::from_info(&t));
    }
    let g = topo::build(&input);
    let low = |x: &dyn std::fmt::Debug| format!("{x:?}").to_lowercase();
    if json_out {
        let nodes: Vec<_> = g
            .nodes
            .iter()
            .map(|n| {
                serde_json::json!({
                    "id": n.id, "kind": low(&n.kind), "title": n.title, "subtitle": n.subtitle,
                    "state": low(&n.state), "badges": n.badges, "column": n.column,
                })
            })
            .collect();
        let edges: Vec<_> = g
            .edges
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.id, "from": e.from, "to": e.to, "label": e.label, "dashed": e.dashed,
                    "cable_up": e.cable_up, "description": e.accessibility,
                })
            })
            .collect();
        print_json(&serde_json::json!({ "nodes": nodes, "edges": edges }));
        return Ok(());
    }
    let columns = [
        "Internet, interfaces du Mac et sorties imposées",
        "Réseaux",
        "Machines virtuelles",
        "Tunnels",
    ];
    for (col, title) in columns.iter().enumerate() {
        let list: Vec<_> = g
            .nodes
            .iter()
            .filter(|n| n.column as usize == col)
            .collect();
        if list.is_empty() {
            continue;
        }
        dire!("{title}");
        for n in list {
            let mark = match n.state {
                topo::State::On => "●",
                topo::State::Off => "○",
                topo::State::Starting => "◐",
                topo::State::Warning => "▲",
                topo::State::Error => "✖",
            };
            let sub = if n.subtitle.is_empty() {
                String::new()
            } else {
                format!(" — {}", n.subtitle)
            };
            let badges = if n.badges.is_empty() {
                String::new()
            } else {
                format!("  [{}]", n.badges.join(", "))
            };
            println!("  {mark} {}{sub}{badges}", n.title);
        }
    }
    if !g.edges.is_empty() {
        dire!("Liens");
        for e in &g.edges {
            println!("  {}", e.accessibility);
        }
    }
    Ok(())
}

fn run_network(
    manager: &Manager,
    command: NetworkCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::network::NetKind;
    let net_err = |s: String| CoreError::Network(s);
    match command {
        NetworkCommand::List => {
            let l = manager.network_list()?;
            if json_out {
                print_json(&serde_json::to_value(&l).unwrap_or_default());
            } else {
                println!(
                    "{:<14} {:<15} {:<16} {:<6} {:>6} {:>5}",
                    t!("RÉSEAU"),
                    t!("TYPE"),
                    t!("SOUS-RÉSEAU"),
                    "DHCP",
                    t!("CARTES"),
                    t!("BAUX")
                );
                for n in l {
                    println!(
                        "{:<14} {:<15} {:<16} {:<6} {:>6} {:>5}",
                        n.def.name,
                        fv_i18n::tr(n.def.kind.label()),
                        match (&n.def.interface, n.def.subnet.is_empty()) {
                            (Some(i), _) => t!("sur {i}"),
                            (None, true) => "(vmnet)".to_string(),
                            _ => n.def.subnet.clone(),
                        },
                        if n.def.dhcp { t!("oui") } else { t!("non") },
                        n.cards,
                        n.leases
                    );
                }
                if !manager.netd_running() {
                    dire!("(fv-netd arrêté : il démarre avec la première VM qui l'utilise)");
                }
            }
        }
        NetworkCommand::Create {
            name,
            kind,
            interface,
            bpf_fallback,
            subnet,
            dhcp,
            no_dhcp,
        } => {
            let k = NetKind::parse(&kind).ok_or_else(|| {
                net_err(format!(
                    "type inconnu « {kind} » (shared, internal, isolated, bridge, host-only)"
                ))
            })?;
            let d = manager.network_create_ext(
                &name,
                k,
                subnet.as_deref(),
                if dhcp {
                    Some(true)
                } else if no_dhcp {
                    Some(false)
                } else {
                    None
                },
                interface.as_deref(),
                bpf_fallback,
            )?;
            if k.is_passive() && !json_out && !fv_core::network::helper_state().is_ready() {
                alerter!(
                    "Attention : {}. Le réseau ne sera utilisable qu'une fois l'assistant installé \
                     (`fvctl net-helper install-command`).",
                    fv_core::network::helper_state().describe()
                );
            }
            if json_out {
                print_json(&serde_json::to_value(&d).unwrap_or_default());
            } else {
                match (&d.interface, d.kind.is_passive()) {
                    (Some(i), _) => dire!("Réseau « {} » créé : pont sur {i}.", d.name),
                    (None, true) => dire!(
                        "Réseau « {} » créé : hôte seul, {} (DHCP de vmnet).",
                        d.name,
                        if d.subnet.is_empty() {
                            "sous-réseau choisi par vmnet"
                        } else {
                            &d.subnet
                        }
                    ),
                    _ => dire!(
                        "Réseau « {} » créé : {}, {}, DHCP {}.",
                        d.name,
                        d.kind.label(),
                        d.subnet,
                        if d.dhcp { "oui" } else { "non" }
                    ),
                }
            }
        }
        NetworkCommand::Delete { name } => {
            manager.network_delete(&name)?;
            if !json_out {
                dire!("Réseau « {name} » supprimé.");
            }
        }
        NetworkCommand::Topology => run_network_topology(manager, json_out)?,
        NetworkCommand::Show { network } => {
            let s = manager.network_show(&network)?;
            if json_out {
                print_json(&serde_json::to_value(&s).unwrap_or_default());
            } else {
                dire!("Réseau : {} ({})", s.def.name, s.def.kind.label());
                if s.def.kind.is_passive() {
                    match &s.def.interface {
                        Some(i) => dire!("Pont sur l'interface {i} : adresses du réseau réel (ni DHCP ni NAT de Ferrovisor)."),
                        None => dire!("Hôte seul : le Mac a une adresse sur l'interface vmnet ; DHCP de vmnet, pas d'Internet."),
                    }
                    if let Some(u) = &s.uplink {
                        if u.connected {
                            dire!(
                                "Interface ouverte ({}, MAC {}, MTU {}){} : reçu {} trames / {} o, émis {} trames / {} o, perdues {}",
                                u.backend.as_deref().unwrap_or("?"),
                                u.mac.as_deref().unwrap_or("?"),
                                u.mtu,
                                match (&u.start_address, &u.end_address, &u.subnet_mask) {
                                    (Some(a), Some(b), Some(m)) => format!(", plage {a}-{b} masque {m}"),
                                    _ => String::new(),
                                },
                                u.rx_frames, u.rx_bytes, u.tx_frames, u.tx_bytes, u.dropped
                            );
                        } else {
                            dire!("Interface non ouverte : {}", u.message);
                        }
                    }
                } else {
                    dire!(
                        "Sous-réseau : {}   passerelle {}   DNS {}   DHCP : {}",
                        s.def.subnet,
                        s.gateway,
                        s.dns,
                        if s.def.dhcp { "oui" } else { "non" }
                    );
                }
                if s.def.has_nat() {
                    dire!("Internet : par le Mac (NAT) ; Samba des VM : 10.0.2.4 (adresse .4 du réseau)");
                } else {
                    dire!("Internet : non");
                }
                for (m, ip) in &s.def.reservations {
                    dire!("Réservation : {m} -> {ip}");
                }
                dire!("Baux :");
                print_leases(&s);
                dire!(
                    "Cartes connectées{} :",
                    if s.running { "" } else { " (fv-netd arrêté)" }
                );
                for c in &s.cards {
                    dire!(
                        "  VM {} carte {}  {}  IP {}  reçu {} trames / {} o, émis {} trames / {} o, perdues {}",
                        c.vm, c.nic + 1, c.mac, c.ip.map_or_else(|| "-".into(), |i| i.to_string()),
                        c.rx_frames, c.rx_bytes, c.tx_frames, c.tx_bytes, c.dropped
                    );
                }
                if !s.forwards.is_empty() {
                    dire!("Redirections de ports :");
                    for f in &s.forwards {
                        print_forward_status(&s.def.name, f);
                    }
                }
            }
        }
        NetworkCommand::Leases {
            network,
            all,
            purge,
        } => {
            if purge {
                let n = manager.network_purge_orphans(&network)?;
                if !json_out {
                    dire!("{n} bail(s) orphelin(s) libéré(s) sur « {network} ».");
                }
            }
            let s = manager.network_show_all(&network, all && !purge)?;
            if json_out {
                print_json(&serde_json::to_value(&s.leases).unwrap_or_default());
            } else {
                print_leases(&s);
            }
        }
        NetworkCommand::Reserve { network, mac, ip } => {
            let ip: std::net::Ipv4Addr = ip
                .parse()
                .map_err(|_| net_err(format!("adresse IP invalide : {ip}")))?;
            manager.network_reserve(&network, &mac, Some(ip))?;
            if !json_out {
                dire!("Adresse {ip} réservée à {mac} sur « {network} » (prise en compte au prochain renouvellement du bail ou démarrage de la VM).");
            }
        }
        NetworkCommand::Unreserve { network, mac } => {
            manager.network_reserve(&network, &mac, None)?;
            if !json_out {
                dire!("Réservation de {mac} retirée sur « {network} ».");
            }
        }
        NetworkCommand::Use { vm, network } => {
            let n = manager.network_use(&vm, &network)?;
            if json_out {
                print_json(&nics_json(&[n]));
            } else {
                dire!(
                    "« {vm} » : une carte sur « {} » (MAC {}). Son adresse IP changera.",
                    n.network,
                    n.mac
                );
            }
        }
        NetworkCommand::Legacy { vm } => {
            manager.network_use_legacy(&vm)?;
            if !json_out {
                dire!("« {vm} » : retour au mode « user » historique.");
            }
        }
        NetworkCommand::Forward { command } => return run_forward(manager, command, json_out),
        NetworkCommand::Cut { vm, nic } => {
            let nic = nic_index(nic);
            let n = manager.nic_set_link(&vm, nic, false)?;
            if json_out {
                print_json(&nics_json(&[n]));
            } else {
                dire!("« {vm} » carte {} : câble DÉBRANCHÉ (Windows voit « câble réseau débranché »).", nic + 1);
            }
        }
        NetworkCommand::Reconnect { vm, nic } => {
            let nic = nic_index(nic);
            let n = manager.nic_set_link(&vm, nic, true)?;
            if json_out {
                print_json(&nics_json(&[n]));
            } else {
                dire!("« {vm} » carte {} : câble rebranché.", nic + 1);
            }
        }
        NetworkCommand::Shape {
            vm,
            nic,
            profile,
            latency,
            jitter,
            loss,
            rate,
            duplicate,
            reorder,
            inbound,
            out,
            profiles,
        } => {
            return run_shape(
                manager,
                &vm,
                nic_index(nic),
                ShapeArgs {
                    profile,
                    latency,
                    jitter,
                    loss,
                    rate,
                    duplicate,
                    reorder,
                    inbound,
                    out,
                    profiles,
                },
                json_out,
            )
        }
        NetworkCommand::Egress {
            vm,
            nic,
            mode,
            user,
            password_stdin,
            dns,
        } => {
            return run_egress(
                manager,
                &vm,
                nic_index(nic),
                mode,
                user,
                password_stdin,
                dns,
                json_out,
            )
        }
        NetworkCommand::Interfaces => {
            let l = manager.network_interfaces();
            if json_out {
                print_json(&serde_json::to_value(&l).unwrap_or_default());
            } else {
                print_interfaces(&l);
            }
        }
        NetworkCommand::Stats { target, watch } => {
            return run_stats(manager, &target, watch, json_out)
        }
        NetworkCommand::Daemon { action } => match action.as_str() {
            "status" => {
                let up = manager.netd_running();
                if json_out {
                    print_json(&json!({ "running": up }));
                } else {
                    dire!("fv-netd : {}", if up { "en marche" } else { "arrêté" });
                }
            }
            "start" => {
                fv_net::client::ensure_daemon(&manager.data_home()).map_err(CoreError::Network)?;
                if !json_out {
                    dire!("fv-netd : en marche.");
                }
            }
            "stop" => {
                let home = manager.data_home();
                if fv_net::client::is_running(&home) {
                    fv_net::client::request::<serde_json::Value>(
                        &home,
                        fv_net::proto::Request::Shutdown,
                    )
                    .map_err(CoreError::Network)?;
                }
                if !json_out {
                    dire!("fv-netd : arrêt demandé.");
                }
            }
            o => {
                return Err(net_err(format!(
                    "action inconnue « {o} » (status, start, stop)"
                )))
            }
        },
    }
    Ok(ExitCode::SUCCESS)
}

fn print_json(value: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

fn print_vm(v: &VmInfo) {
    let c = &v.config;
    dire!("Nom      : {}", c.name);
    dire!("Identité : {}", c.id);
    dire!("État     : {}", v.state);
    if let Some(label) = v.install_detail.as_deref().or_else(|| v.install.label()) {
        dire!("Install. : {label}");
    }
    print_gpu3d_state(v);
    print_unexpected_stop(v);
    dire!(
        "Moteur   : {}",
        match c.backend {
            fv_config::BackendKind::Native => "natif (fv-vmm, Hypervisor.framework)".to_string(),
            fv_config::BackendKind::Qemu => format!(
                "ancien moteur, ne démarre plus ; à convertir avec la version 1.0.0-alpha.1 : {}",
                fv_config::convert_command(&c.name)
            ),
        }
    );
    dire!("vCPU     : {}", c.cpus);
    dire!("Mémoire  : {} Mio", c.memory_mib);
    dire!("Disque   : {} Gio", c.disk_gib);
    dire!(
        "Écran    : {}",
        match c.display.frontend {
            DisplayFrontend::App => "fenêtre Ferrovisor (VNC)",
        }
    );
    dire!(
        "Clavier  : {}",
        match c.keyboard.mode {
            fv_core::KeyboardMode::Translate if c.is_linux() =>
                "traduction des caractères (clavier français)",
            fv_core::KeyboardMode::Translate => "traduction des caractères (Windows Français)",
            fv_core::KeyboardMode::Physical => "positions physiques",
        }
    );
    if let Some(iso) = &c.install_iso {
        dire!("ISO      : {}", iso.display());
    }
    for f in &c.sharing.folders {
        let target = share_target(c.is_linux(), f, c.sharing.drive_letter);
        println!(
            "{}",
            if f.read_only {
                t!(
                    "Partage  : {} → {} (lecture seule)",
                    f.path.display(),
                    target
                )
            } else {
                t!("Partage  : {} → {}", f.path.display(), target)
            }
        );
    }
    if c.tools_media {
        dire!("Outils   : média « Outils Ferrovisor » attaché (lecteur FV_TOOLS)");
    }
    dire!("Bundle   : {}", v.path.display());
}

fn confirm(name: &str) -> Result<bool, String> {
    confirm_text(&format!(
        "Supprimer définitivement la VM « {name} » et son disque ?"
    ))
}

fn confirm_text(question: &str) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err(t!(
            "confirmation impossible hors terminal. Question : {} Pour accepter, relancez avec --yes",
            fv_i18n::tr(question)
        ));
    }
    print!("{} {} ", fv_i18n::tr(question), t!("[o/N]"));
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(matches!(
        line.trim().to_lowercase().as_str(),
        "o" | "oui" | "y" | "yes"
    ))
}

const AGENT_WAIT: Duration = Duration::from_secs(4);
/// Délai d'attente des commandes lentes de l'agent (diagnostic, changement de résolution).
const AGENT_SLOW_WAIT: Duration = Duration::from_secs(20);
/// Délai d'attente d'un glisser-déposer (le glisser simulé dure < 1 s, mais le repli copie).
const AGENT_DROP_WAIT: Duration = Duration::from_secs(60);

/// Délai d'attente d'un export de fichiers de Windows (copie réseau éventuellement volumineuse).
/// Test : annulation de l'export après ce délai (0 : jamais).
static CANCEL_AFTER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const AGENT_EXPORT_WAIT: Duration = Duration::from_secs(600);

/// Attente du redémarrage de l'agent après une mise à jour (arrêt du service, relance, Hello).
const AGENT_RESTART_WAIT: Duration = Duration::from_secs(60);

/// Message affiché quand le relais de la VM est joignable mais que l'agent reste muet.
const AGENT_MUTE_HINT: &str = "L'agent ne répond pas. Le relais de la VM est joignable (plusieurs \
clients peuvent s'y connecter, l'app Ferrovisor n'est pas en cause) : l'agent n'est pas installé \
ou pas démarré dans Windows (service « FerrovisorAgent » : voir Installer.cmd du média des \
outils ; « fvctl agent <vm> diag » après démarrage), ou la VM a été lancée avant la mise à jour \
du canal (arrêtez puis redémarrez-la).";

/// Attend (au plus `timeout`) un événement pour lequel `pick` renvoie une valeur.
fn wait_event<T>(
    events: &std::sync::Mutex<Vec<fv_core::agent::AgentEvent>>,
    timeout: Duration,
    pick: impl Fn(&fv_core::agent::AgentEvent) -> Option<T>,
) -> Option<T> {
    let end = std::time::Instant::now() + timeout;
    loop {
        {
            let mut g = events.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(i) = g.iter().position(|e| pick(e).is_some()) {
                return pick(&g.remove(i));
            }
        }
        if std::time::Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Lignes « session graphique » de `fvctl agent info` (Linux, étape 16d).
fn session_text(s: &fv_agent_proto::SessionInfo) -> String {
    let mut t = String::new();
    if s.assistant {
        t.push_str(&t!(
            "Session graphique : {} ({}, bureau {}, serveur {}) ; écran {}x{} à {} %\n",
            "assistant relié",
            if s.user.is_empty() { "?" } else { &s.user },
            if s.desktop.is_empty() {
                "inconnu"
            } else {
                &s.desktop
            },
            if s.server.is_empty() {
                "inconnu"
            } else {
                &s.server
            },
            s.width,
            s.height,
            s.scale_percent
        ));
        t.push_str(&t!(
            "Presse-papiers : {} (voie {}) ; redimensionnement : {} ; échelle : {}\n",
            if s.clipboard_ok {
                "actif"
            } else {
                "indisponible"
            },
            if s.clipboard.is_empty() {
                "aucune"
            } else {
                &s.clipboard
            },
            if s.resize { "oui" } else { "non" },
            if s.scale { "oui" } else { "non" }
        ));
    } else {
        t.push_str(&t!("Session graphique : aucun assistant relié\n"));
    }
    if !s.note.is_empty() {
        t.push_str(&t!("Remarque : {}\n", s.note));
    }
    let step = |state: String, detail: &str| {
        if detail.is_empty() {
            state
        } else {
            format!("{state} ({detail})")
        }
    };
    if !s.provision.is_empty() && s.provision != "none" {
        let state = match s.provision.as_str() {
            "running" => t!("en cours"),
            "done" => t!("terminée"),
            "failed" => t!("ÉCHEC (média cidata conservé)"),
            other => other.to_string(),
        };
        t.push_str(&t!(
            "Première configuration : {}\n",
            step(state, &s.provision_detail)
        ));
    }
    if s.install_state != "none" && !s.install_state.is_empty() {
        let state = match s.install_state.as_str() {
            "pending" => t!("en attente"),
            "installing" => t!("en cours"),
            "done" => t!("terminée"),
            "failed" => t!("ÉCHEC"),
            other => other.to_string(),
        };
        t.push_str(&t!(
            "Installation du bureau : {}\n",
            step(state, &s.install_detail)
        ));
    }
    t
}

fn agent_info_json(i: &fv_core::agent::AgentInfo) -> serde_json::Value {
    json!({
        "agent_version": i.agent_version, "os_version": i.os_version,
        "hostname": i.hostname, "user": i.user, "agent_build": i.agent_build,
        "os": i.os,
    })
}

/// Attend que `cond` devienne vraie (au plus `AGENT_WAIT`).
/// Dimensions d'un PNG (en-tête IHDR) ; `None` si le fichier n'en est pas un.
fn png_size(path: &std::path::Path) -> Option<(u32, u32)> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 24 || b[..8] != [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return None;
    }
    let u = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Some((u(16), u(20)))
}

/// Taille actuelle de l'écran d'une VM en marche, mesurée par une capture (fichier temporaire
/// supprimé aussitôt).
fn screen_size(manager: &Manager, name: &str) -> Option<(u32, u32)> {
    let f = std::env::temp_dir().join(format!("fvctl-display-{}-{name}.png", std::process::id()));
    let r = manager
        .screenshot(name, &f)
        .ok()
        .and_then(|()| png_size(&f));
    let _ = std::fs::remove_file(&f);
    r
}

/// Attend (au plus `secs` s) que l'écran atteigne `want`.
fn wait_screen(manager: &Manager, name: &str, want: (u32, u32), secs: u64) -> Option<(u32, u32)> {
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let got = screen_size(manager, name);
        if got == Some(want) || std::time::Instant::now() >= end {
            return got;
        }
        std::thread::sleep(Duration::from_millis(700));
    }
}

#[allow(clippy::too_many_arguments)]
fn run_display(
    manager: &Manager,
    name: &str,
    mode: Option<String>,
    resolution: Option<String>,
    retina: Option<String>,
    scale: Option<String>,
    no_apply: bool,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let bad = |m: String| CoreError::Display(m);
    let mode = match mode.as_deref() {
        None => None,
        Some("fit" | "auto") => Some(fv_core::ResizeMode::Auto),
        Some("fixed" | "fixe") => Some(fv_core::ResizeMode::Fixed),
        Some(o) => return Err(bad(format!("mode inconnu : « {o} » (fit ou fixed)"))),
    };
    let res = match resolution.as_deref() {
        None => None,
        Some(t) => {
            let r = fv_config::Resolution::parse(t)
                .ok_or_else(|| bad(format!("résolution illisible : « {t} » (ex. 1920x1080)")))?;
            Some((r.width, r.height))
        }
    };
    let retina = match retina.as_deref() {
        None => None,
        Some("on" | "oui") => Some(true),
        Some("off" | "non") => Some(false),
        Some(o) => return Err(bad(format!("--retina : on ou off (reçu « {o} »)"))),
    };
    let scale_percent = match scale.as_deref() {
        None => None,
        Some("auto") => Some(None),
        Some(t) => Some(Some(t.trim_end_matches('%').parse().map_err(|_| {
            bad(format!(
                "échelle illisible : « {t} » (100, 125, 150, 200 ou auto)"
            ))
        })?)),
    };
    let changing = mode.is_some() || res.is_some() || retina.is_some() || scale_percent.is_some();
    // Une résolution sans mode : la donner, c'est vouloir une résolution fixe.
    let mode = mode.or(res.map(|_| fv_core::ResizeMode::Fixed));
    let before = manager.get(name)?;
    let info = if changing {
        manager.update_display(
            name,
            &fv_core::DisplayUpdate {
                mode,
                resolution: res,
                scale_percent,
                retina,
                require_resolution: true,
            },
        )?
    } else {
        before
    };
    let d = info.config.display.clone();
    let running = info.state == fv_backend::VmState::Running;
    let mut applied = serde_json::Map::new();
    let mut lines: Vec<String> = Vec::new();
    if changing && running && !no_apply {
        if let Some(r) = manager.apply_display_live(name)? {
            let want = (r.width, r.height);
            let mut got = wait_screen(manager, name, want, 6);
            let mut via = "GPU virtio";
            if got != Some(want) {
                // Repli : l'agent règle la résolution de l'invité (Windows 2D, Linux X11/GNOME).
                if let Ok(link) = manager.open_agent(name, |_| {}) {
                    if wait_for(|| link.is_socket_connected()) {
                        let _ = link.request_resolution(r.width, r.height);
                        got = wait_screen(manager, name, want, 15);
                        via = "agent";
                    }
                }
            }
            let ok = got == Some(want);
            applied.insert(
                "resolution".into(),
                json!({ "wanted": r.to_string(), "ok": ok,
                "screen": got.map(|(w, h)| format!("{w}x{h}")), "via": via }),
            );
            lines.push(match (ok, got) {
                (true, _) => format!("Résolution appliquée à chaud : {r} (par {via})"),
                (false, Some((w, h))) => format!(
                    "Résolution {r} demandée, écran actuel {w}x{h} (l'invité ne l'a pas prise : \
                     essayez après la connexion, ou redémarrez la VM)"
                ),
                (false, None) => format!("Résolution {r} demandée ; écran illisible"),
            });
        }
        if scale_percent.is_some() {
            if let Some(p) = d.scale_percent {
                let ok = match manager.open_agent(name, |_| {}) {
                    Ok(link) if wait_for(|| link.is_socket_connected()) => {
                        let sent = link.set_display_scale(p).is_ok();
                        std::thread::sleep(Duration::from_secs(2));
                        sent
                    }
                    _ => false,
                };
                applied.insert("scale".into(), json!({ "wanted": p, "sent": ok }));
                lines.push(if ok {
                    format!("Échelle {p} % envoyée à l'agent")
                } else {
                    format!("Échelle {p} % : agent injoignable (sera reprise par l'app)")
                });
            }
        }
    } else if changing && !running {
        lines.push("VM arrêtée : réglage pris au prochain démarrage.".into());
    }
    let fixed = d.resize == fv_core::ResizeMode::Fixed;
    let res_text = d
        .fixed_resolution
        .map_or_else(|| "non définie".to_string(), |r| r.to_string());
    if json_out {
        print_json(&json!({
            "name": name,
            "mode": if fixed { "fixed" } else { "fit" },
            "resolution": d.fixed_resolution.map(|r| r.to_string()),
            "retina": d.retina,
            "scale_percent": d.scale_percent,
            "running": running,
            "applied": applied,
        }));
    } else {
        dire!(
            "Écran de « {name} » : mode {} ; résolution fixe {res_text} ; Retina {} ; échelle {}",
            if fixed {
                "fixed (résolution fixe)"
            } else {
                "fit (ajusté à la fenêtre)"
            },
            if d.retina { "on" } else { "off" },
            d.scale_percent
                .map_or("auto".to_string(), |p| format!("{p} %")),
        );
        for l in lines {
            dire!("{l}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn wait_for(cond: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + AGENT_WAIT;
    while std::time::Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cond()
}

fn run_agent(
    manager: &Manager,
    vm: &str,
    command: AgentCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::agent::AgentEvent;
    use std::sync::{Arc, Mutex};
    // `regional` : même chemin que `exec`, avec une ligne de commande construite ici à partir de
    // valeurs validées (jamais de texte libre dans le shell de l'invité).
    let command = match command {
        AgentCommand::Regional {
            locale,
            timezone,
            keyboard,
            desktop,
        } => {
            let r = fv_core::regional::choose(
                locale.as_deref(),
                timezone.as_deref(),
                keyboard.as_deref(),
            )
            .map_err(CoreError::BackendChoice)?;
            if !matches!(desktop.as_str(), "none" | "gnome" | "xfce") {
                return Err(CoreError::BackendChoice(format!(
                    "bureau inconnu : « {desktop} » (none, gnome ou xfce)"
                )));
            }
            let variant = if r.variant.is_empty() {
                String::new()
            } else {
                format!(" --variant {}", r.variant)
            };
            AgentCommand::Exec {
                command: format!(
                    "{}/{} regional apply --locale {} --timezone {} --keyboard {}{variant} --desktop {desktop}",
                    "/usr/local/sbin",
                    "fv-agent",
                    r.locale,
                    r.timezone,
                    r.keyboard
                ),
                timeout: 900,
            }
        }
        other => other,
    };
    let events: Arc<Mutex<Vec<AgentEvent>>> = Arc::default();
    let watching = matches!(command, AgentCommand::Watch);
    let sink = events.clone();
    let link = manager.open_agent(vm, move |e| {
        if watching {
            println!("{e:?}");
        } else {
            sink.lock().unwrap_or_else(|p| p.into_inner()).push(e);
        }
    })?;
    let report = |ok: bool, detail: serde_json::Value, text: String| {
        if json_out {
            print_json(&detail);
        } else if ok {
            println!("{text}");
        } else {
            eprintln!("{text}");
        }
        Ok(ExitCode::from(u8::from(!ok)))
    };
    // Déclaré après `link` : libéré avant lui, quelle que soit la sortie.
    let _grow = WaitDiskGrow(&link);
    if !wait_for(|| link.is_socket_connected()) {
        return report(
            false,
            json!({ "connected": false, "reason": "canal absent" }),
            t!("Canal de l'agent indisponible : la VM « {vm} » est-elle en marche ?"),
        );
    }
    match command {
        AgentCommand::Status => {
            if wait_for(|| link.agent_info().is_some()) {
                let i = link.agent_info().expect("agent annoncé");
                report(
                    true,
                    json!({ "connected": true, "agent": agent_info_json(&i) }),
                    t!(
                        "Agent connecté : version {}, {} {}, machine {}, utilisateur {}, \
                         empreinte {}",
                        i.agent_version,
                        if i.is_linux() { "Linux" } else { "Windows" },
                        i.os_version,
                        i.hostname,
                        i.user,
                        if i.agent_build.is_empty() {
                            "inconnue (agent antérieur à la mise à jour par l'hôte)"
                        } else {
                            &i.agent_build
                        }
                    ),
                )
            } else {
                report(
                    false,
                    json!({ "connected": false, "reason": "agent muet" }),
                    t!(
                        "Agent non connecté (absent de l'invité, ou service FerrovisorAgent / \
                     ferrovisor-agent.service non démarré)."
                    ),
                )
            }
        }
        AgentCommand::Ping => {
            let t = std::time::Instant::now();
            let id = match link.ping() {
                Ok(id) => id,
                Err(e) => {
                    return report(
                        false,
                        json!({ "error": e.to_string() }),
                        fv_i18n::tr(e.to_string()),
                    );
                }
            };
            let got = wait_for(|| {
                events
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(&AgentEvent::Pong(id))
            });
            let ms = t.elapsed().as_millis() as u64;
            if got {
                report(true, json!({ "pong": id, "ms": ms }), t!("Pong en {ms} ms"))
            } else {
                report(
                    false,
                    json!({ "pong": null }),
                    t!("Pas de réponse de l'agent."),
                )
            }
        }
        AgentCommand::ClipboardSet { text } => match link.set_clipboard(&text) {
            Ok(()) => report(
                true,
                json!({ "sent": true }),
                t!("Texte envoyé au presse-papiers de l'invité."),
            ),
            Err(e) => report(
                false,
                json!({ "error": e.to_string() }),
                fv_i18n::tr(e.to_string()),
            ),
        },
        AgentCommand::ClipboardWait { timeout } => {
            // L'attente commence avant toute action dans l'invité : lancer cette commande, puis copier.
            let got = wait_event(&events, Duration::from_secs(timeout), |e| match e {
                AgentEvent::Clipboard(t) => Some(t.clone()),
                _ => None,
            });
            match got {
                Some(t) => report(true, json!({ "text": t, "bytes": t.len() }), t),
                None => report(
                    false,
                    json!({ "text": null }),
                    t!("Aucun texte copié dans l'invité avant le délai."),
                ),
            }
        }
        AgentCommand::ClipboardSharing { state } => {
            let on = match state.as_str() {
                "on" | "oui" | "true" => true,
                "off" | "non" | "false" => false,
                other => {
                    return report(
                        false,
                        json!({ "error": "valeur" }),
                        t!("valeur inconnue : « {other} » (on ou off)"),
                    )
                }
            };
            match link.set_clipboard_sharing(on) {
                Ok(()) => report(
                    true,
                    json!({ "enabled": on }),
                    t!(
                        "Presse-papiers partagé : {}.",
                        if on { "activé" } else { "désactivé" }
                    ),
                ),
                Err(e) => report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                ),
            }
        }
        AgentCommand::Diag
        | AgentCommand::Resolution { .. }
        | AgentCommand::Scale { .. }
        | AgentCommand::Drop { .. }
        | AgentCommand::Export { .. }
        | AgentCommand::Fetch { .. }
        | AgentCommand::DragProbe { .. }
        | AgentCommand::DragTest { .. }
        | AgentCommand::ClipboardPut { .. }
        | AgentCommand::MakeTestFile { .. }
        | AgentCommand::Windows { .. }
        | AgentCommand::Coherence { .. }
        | AgentCommand::Launch { .. }
        | AgentCommand::Exec { .. }
        | AgentCommand::GpuDriver { .. }
        | AgentCommand::Window { .. }
        | AgentCommand::StartMenu
        | AgentCommand::Reclaim
        | AgentCommand::Update { .. }
        | AgentCommand::Info
            if !wait_for(|| link.agent_info().is_some()) =>
        {
            report(
                false,
                json!({ "connected": false, "reason": "agent muet" }),
                fv_i18n::tr(AGENT_MUTE_HINT),
            )
        }
        AgentCommand::Info => {
            let i = link.agent_info().expect("agent annoncé");
            let os_name = if i.is_linux() { "Linux" } else { "Windows" };
            match link.guest_info(Duration::from_secs(3)) {
                Ok(Some(g)) => {
                    let nics: Vec<serde_json::Value> = g
                        .interfaces
                        .iter()
                        .map(|n| {
                            json!({ "name": n.name, "mac": n.mac, "up": n.up,
                                    "ipv4": n.ipv4, "ipv6": n.ipv6 })
                        })
                        .collect();
                    let mut text = t!(
                        "Distribution : {} ({})\nNoyau : {} ({})\nNom d'hôte : {}\n\
                         En marche depuis : {} s\nAgent : version {}, {} Kio de mémoire\n",
                        g.distro,
                        g.distro_id,
                        g.kernel,
                        g.arch,
                        g.hostname,
                        g.uptime_s,
                        i.agent_version,
                        g.agent_rss_kib
                    );
                    if let Some(se) = &g.session {
                        text.push_str(&session_text(se));
                    }
                    for n in &g.interfaces {
                        text.push_str(&t!(
                            "Carte {} ({}, {}) : {}\n",
                            n.name,
                            if n.mac.is_empty() {
                                "MAC inconnue"
                            } else {
                                &n.mac
                            },
                            if n.up { "active" } else { "inactive" },
                            n.ipv4
                                .iter()
                                .chain(n.ipv6.iter())
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    report(
                        true,
                        json!({
                            "os": g.os, "distro": g.distro, "distro_id": g.distro_id,
                            "kernel": g.kernel, "arch": g.arch, "hostname": g.hostname,
                            "uptime_s": g.uptime_s, "agent_rss_kib": g.agent_rss_kib,
                            "interfaces": nics, "agent": agent_info_json(&i),
                            "session": g.session.as_ref().map(|s| json!({
                                "assistant": s.assistant, "user": s.user, "desktop": s.desktop,
                                "server": s.server, "clipboard": s.clipboard,
                                "clipboard_ok": s.clipboard_ok, "resize": s.resize,
                                "scale": s.scale, "width": s.width, "height": s.height,
                                "scale_percent": s.scale_percent,
                                "install_state": s.install_state,
                                "install_detail": s.install_detail, "provision": s.provision,
                                "provision_detail": s.provision_detail, "note": s.note,
                            })),
                        }),
                        text.trim_end().to_string(),
                    )
                }
                Ok(None) => report(
                    true,
                    json!({ "os": i.os, "hostname": i.hostname, "os_version": i.os_version,
                            "agent": agent_info_json(&i), "interfaces": null }),
                    t!(
                        "{os_name} {} (machine {}, utilisateur {}) ; cet agent ne fournit pas \
                         les cartes réseau.",
                        i.os_version,
                        i.hostname,
                        i.user
                    ),
                ),
                Err(e) => report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                ),
            }
        }
        AgentCommand::Diag => {
            if let Err(e) = link.diagnose() {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::Diagnostics(t) => Some(t.clone()),
                _ => None,
            });
            match got {
                Some(text) => report(true, json!({ "diagnostics": text }), text),
                None => report(
                    false,
                    json!({ "diagnostics": null }),
                    t!(
                        "Pas de rapport de l'agent (agent trop ancien pour « Diagnose » ? \
                     Réinstallez-le depuis le média des outils)."
                    ),
                ),
            }
        }
        AgentCommand::Resolution { width, height } => {
            if let Err(e) = link.request_resolution(width, height) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::ResolutionResult {
                    ok,
                    width,
                    height,
                    message,
                } => Some((*ok, *width, *height, message.clone())),
                _ => None,
            });
            match got {
                Some((ok, w, h, message)) => report(
                    ok,
                    json!({ "ok": ok, "width": w, "height": h, "message": message }),
                    if ok {
                        t!("Résolution appliquée : {w}×{h}")
                    } else if w == 0 || h == 0 {
                        t!("Résolution non appliquée : {message}")
                    } else {
                        t!(
                            "Résolution non appliquée (en vigueur : {w}×{h}) : {}",
                            if message.is_empty() {
                                "raison inconnue"
                            } else {
                                &message
                            }
                        )
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    t!("Pas de ResolutionResult de l'agent dans les 20 s."),
                ),
            }
        }
        AgentCommand::Scale { percent } => {
            if let Err(e) = link.set_display_scale(percent) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::ScaleResult { ok, percent } => Some((*ok, *percent)),
                _ => None,
            });
            match got {
                Some((ok, p)) => report(
                    ok,
                    json!({ "ok": ok, "percent": p }),
                    if ok {
                        t!("Échelle en vigueur : {p} % (demandé : {percent} %)")
                    } else {
                        "Échelle non appliquée (voir « fvctl agent <vm> diag » et le journal \
                         de l'agent)."
                            .to_string()
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    t!("Pas de ScaleResult de l'agent dans les 20 s."),
                ),
            }
        }
        AgentCommand::GpuDriver {
            action,
            testsigning,
            reboot,
            remove_ci_policy,
        } => {
            use fv_agent_proto::GpuDriverAction;
            let act = match action.as_str() {
                "status" => GpuDriverAction::Status,
                "install" => GpuDriverAction::Install,
                "uninstall" => GpuDriverAction::Uninstall,
                other => {
                    return report(
                        false,
                        json!({ "error": "action inconnue" }),
                        t!("action inconnue : « {other} » (status, install ou uninstall)"),
                    )
                }
            };
            // Retrait demandé : on vérifie d'abord que l'agent lit bien les politiques (un agent
            // antérieur à la détection répond « aucune » sans rien avoir lu).
            if remove_ci_policy && act == GpuDriverAction::Install {
                match link.gpu_driver_with_options(GpuDriverAction::Status, None, false, false) {
                    Ok(r) if !r.status.ci_read => {
                        let msg = t!(
                            "L'agent ne lit pas les politiques Code Integrity (agent plus ancien que \
                             la détection, ou sortie de citool illisible ; fichiers .cip actifs : {}). \
                             Rien n'a été modifié. Mettez l'agent à jour : fvctl agent {vm} update",
                            if r.status.ci_files.is_empty() {
                                t!("aucun lu")
                            } else {
                                r.status.ci_files.join(", ")
                            }
                        );
                        return report(
                            false,
                            json!({ "ok": false, "step": "politique-ci", "message": msg }),
                            msg,
                        );
                    }
                    Ok(_) => {}
                    Err(e) => {
                        return report(
                            false,
                            json!({ "error": e.to_string() }),
                            fv_i18n::tr(e.to_string()),
                        )
                    }
                }
            }
            // L'activation automatique (ou une autre commande) tient l'agent un court instant :
            // il répond « occupé » avec un état vide. On réessaie au lieu d'afficher cet état.
            let mut outcome =
                link.gpu_driver_with_options(act, None, testsigning, remove_ci_policy);
            for _ in 0..8 {
                match &outcome {
                    Ok(r) if !r.ok && r.step == "occupé" => {
                        std::thread::sleep(std::time::Duration::from_secs(3));
                        outcome =
                            link.gpu_driver_with_options(act, None, testsigning, remove_ci_policy);
                    }
                    _ => break,
                }
            }
            match outcome {
                Ok(r) if !r.ok && r.step == "occupé" => report(
                    false,
                    json!({ "ok": false, "step": "occupé", "message": r.message }),
                    "Une opération sur le pilote 3D est en cours dans Windows (installation \
                     automatique ?) : `fvctl gpu <vm>` montre son état ; réessayez ensuite."
                        .replace("<vm>", vm),
                ),
                Ok(r) => {
                    if r.ok && act != GpuDriverAction::Status {
                        let _ =
                            manager.set_gpu_driver_installed(vm, act == GpuDriverAction::Install);
                    }
                    // Pilote constaté chargé : l'échec mémorisé d'une tentative précédente est périmé.
                    if act != GpuDriverAction::Uninstall && fv_core::gpu3d::driver_loaded(&r.status)
                    {
                        let _ = manager.confirm_gpu_driver_loaded(vm);
                    }
                    let st = &r.status;
                    let ci = if !st.ci_read {
                        t!("non lue (agent ancien ou citool illisible : fvctl agent <vm> update)")
                    } else if st.ci_policies.is_empty() {
                        "aucune".to_string()
                    } else {
                        st.ci_policies
                            .iter()
                            .map(|p| format!("{} ({})", p.name, p.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    let message = fv_i18n::tr(r.message.clone());
                    let head = if r.ok {
                        message
                    } else {
                        t!("ÉCHEC (étape « {} ») : {message}", r.step)
                    };
                    let text = t!(
                        "{head}\nMode test : {} ; Secure Boot : {} ; certificat : {} ; pilote publié : {} ; adaptateur : {} ; politique Code Integrity : {ci}",
                        if st.testsigning { "actif" } else { "inactif" },
                        match st.secure_boot { Some(true) => "actif", Some(false) => "inactif", None => "inconnu" },
                        if st.certificate { "oui" } else { "non" },
                        st.published_name.as_deref().unwrap_or("aucun"),
                        if st.adapter.is_empty() { "?" } else { &st.adapter },
                    );
                    let detail = json!({
                        "ok": r.ok, "step": r.step, "message": r.message,
                        "reboot_required": r.reboot_required,
                        "testsigning": st.testsigning, "secure_boot": st.secure_boot,
                        "certificate": st.certificate, "published_name": st.published_name,
                        "adapter": st.adapter,
                        "ci_read": st.ci_read, "ci_files": st.ci_files,
                        "ci_policies": st.ci_policies.iter().map(|p| json!({"id": p.id, "name": p.name, "signed": p.signed, "on_disk": p.on_disk})).collect::<Vec<_>>(),
                    });
                    // Politique CI retirée : le redémarrage est la suite attendue (puis relancer).
                    let ci_reboot = r.step == "politique-ci-redemarrage";
                    if (r.ok || ci_reboot) && reboot && act != GpuDriverAction::Status {
                        let _ = link.shutdown(true);
                    }
                    report(r.ok, detail, text)
                }
                Err(e) => report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                ),
            }
        }
        AgentCommand::Update { exe } => {
            let before = link.agent_info().map(|i| i.agent_build).unwrap_or_default();
            let target = exe
                .clone()
                .or_else(|| {
                    fv_core::agent::embedded_agent(link.agent_info().is_some_and(|i| i.is_linux()))
                })
                .and_then(|p| fv_backend::tools_media::sha256_file(&p).ok());
            if !before.is_empty() && target.as_deref() == Some(before.as_str()) {
                return report(
                    true,
                    json!({ "ok": true, "up_to_date": true, "agent_build": before }),
                    t!("Agent déjà à jour (empreinte {before})."),
                );
            }
            match link.update_agent(exe.as_deref()) {
                Ok(message) => {
                    // L'agent redémarre : on attend sa nouvelle empreinte pour confirmer.
                    let end = std::time::Instant::now() + AGENT_RESTART_WAIT;
                    let mut after = None;
                    while std::time::Instant::now() < end {
                        if let Some(i) = link.agent_info() {
                            if i.agent_build != before {
                                after = Some(i);
                                break;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    match after {
                        Some(i) => report(
                            true,
                            json!({ "ok": true, "message": message, "restarted": true,
                                    "agent": agent_info_json(&i) }),
                            t!(
                                "Agent mis à jour et redémarré : empreinte {} ({message})",
                                i.agent_build
                            ),
                        ),
                        None => report(
                            false,
                            json!({ "ok": true, "message": message, "restarted": false }),
                            t!(
                                "Mise à jour installée ({message}) mais l'agent ne s'est pas \
                                 ré-annoncé dans les {} s : « fvctl agent {vm} status », puis \
                                 service.log dans Windows.",
                                AGENT_RESTART_WAIT.as_secs()
                            ),
                        ),
                    }
                }
                Err(e) => report(
                    false,
                    json!({ "ok": false, "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                ),
            }
        }
        AgentCommand::Drop {
            x,
            y,
            files,
            cancel_after,
        } => {
            let inputs = absolute_inputs(&files);
            let ticket = match link.prepare_drop(&inputs) {
                Ok(t) => t,
                Err(e) => {
                    return report(
                        false,
                        json!({ "error": e.to_string() }),
                        fv_i18n::tr(e.to_string()),
                    )
                }
            };
            if let Err(e) = link.drop_files(&ticket.id, x, y, ticket.unc_paths.clone()) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let id = ticket.id.clone();
            let t0 = std::time::Instant::now();
            let mut cancelled = false;
            let got = loop {
                let r = wait_event(&events, Duration::from_millis(100), |e| match e {
                    AgentEvent::DropResult {
                        id: got,
                        ok,
                        effect,
                        message,
                    } if *got == id => Some((*ok, *effect, message.clone())),
                    _ => None,
                });
                if r.is_some() || t0.elapsed() >= AGENT_DROP_WAIT {
                    break r;
                }
                if let (Some(ms), false) = (cancel_after, cancelled) {
                    if t0.elapsed() >= Duration::from_millis(ms) {
                        cancelled = true;
                        alerter!("  annulation demandée");
                        let _ = link.export_cancel(&id);
                    }
                }
            };
            match got {
                Some((ok, effect, message)) => report(
                    ok,
                    json!({ "id": id, "ok": ok, "effect": effect, "message": message,
                            "paths": ticket.unc_paths }),
                    t!(
                        "{} (effet {effect}) : {message}",
                        if ok && effect == 0 {
                            "Repli sur le Bureau"
                        } else if ok {
                            "Déposé"
                        } else {
                            "Échec"
                        }
                    ),
                ),
                None => report(
                    false,
                    json!({ "id": id, "ok": null }),
                    t!(
                        "Pas de DropResult de l'agent dans les {} s (agent trop ancien ? \
                         Réinstallez-le depuis le média des outils).",
                        AGENT_DROP_WAIT.as_secs()
                    ),
                ),
            }
        }
        AgentCommand::ClipboardFiles => {
            // L'agent ré-annonce l'état au Hello de chaque nouveau lien.
            let got = wait_event(&events, AGENT_WAIT, |e| match e {
                AgentEvent::ClipboardFiles {
                    seq,
                    items,
                    total_size,
                    ..
                } => Some((*seq, items.clone(), *total_size)),
                _ => None,
            });
            match got {
                Some((seq, items, total)) if !items.is_empty() => {
                    let lines: Vec<String> = items
                        .iter()
                        .map(|i| {
                            t!(
                                "  {} {} ({} octets)",
                                if i.is_dir {
                                    t!("[dossier]")
                                } else {
                                    t!("[fichier]")
                                },
                                i.name,
                                i.size
                            )
                        })
                        .collect();
                    report(
                        true,
                        json!({ "seq": seq, "total_size": total, "items": items.iter().map(|i|
                            json!({ "name": i.name, "is_dir": i.is_dir, "size": i.size })).collect::<Vec<_>>() }),
                        t!(
                            "Presse-papiers de Windows : {} élément(s), {total} octets (séquence {seq})\n{}",
                            items.len(),
                            lines.join("\n")
                        ),
                    )
                }
                _ => report(
                    true,
                    json!({ "items": [] }),
                    t!("Aucun fichier dans le presse-papiers de Windows (copiez des fichiers dans \
                     l'Explorateur avec Ctrl+C)."),
                ),
            }
        }
        AgentCommand::Windows { icons } => {
            if let Err(e) = link.list_windows() {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let got = wait_event(&events, AGENT_WAIT, |e| match e {
                AgentEvent::WindowsUpdate { windows, .. } => Some(windows.clone()),
                _ => None,
            });
            // Les icônes d'application suivent la liste (une par application, hors Cohérence).
            let mut saved_icons: Vec<String> = Vec::new();
            if let (Some(dir), Some(_)) = (&icons, &got) {
                let _ = std::fs::create_dir_all(dir);
                let end = std::time::Instant::now() + Duration::from_secs(3);
                while std::time::Instant::now() < end {
                    let icon = wait_event(&events, Duration::from_millis(600), |e| match e {
                        AgentEvent::AppIcon {
                            app_id,
                            exe_path,
                            png,
                        } => Some((app_id.clone(), exe_path.clone(), png.clone())),
                        _ => None,
                    });
                    let Some((app_id, exe_path, png)) = icon else {
                        break;
                    };
                    let stem = std::path::Path::new(&exe_path.replace('\\', "/"))
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let file = dir.join(format!("{}-{}.png", saved_icons.len(), stem));
                    if std::fs::write(&file, &png).is_ok() {
                        saved_icons.push(t!(
                            "{} ({} octets, app_id « {app_id} »)",
                            file.display(),
                            png.len()
                        ));
                    }
                }
            }
            match got {
                Some(windows) => {
                    let text = windows
                        .iter()
                        .map(|w| {
                            format!(
                                "{:#010x} pid {:>5} z{:<2} {:?}{}{}{} {}×{} @ {},{} « {} »{}",
                                w.id,
                                w.pid,
                                w.z,
                                w.kind,
                                if w.foreground { t!(" [premier plan]") } else { String::new() },
                                if w.topmost { t!(" [toujours dessus]") } else { String::new() },
                                if w.minimized { t!(" [réduite]") } else { String::new() },
                                w.rect.width,
                                w.rect.height,
                                w.rect.x,
                                w.rect.y,
                                w.title,
                                if w.exe_path.is_empty() {
                                    String::new()
                                } else {
                                    t!(
                                        "\n    app « {} » exe {} app_id « {} »",
                                        w.app_name, w.exe_path, w.app_id
                                    )
                                }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let text = if windows.is_empty() {
                        "Aucune fenêtre.".to_string()
                    } else if saved_icons.is_empty() {
                        text
                    } else {
                        format!("{text}\n{}\n  {}", t!("Icônes :"), saved_icons.join("\n  "))
                    };
                    let detail: Vec<serde_json::Value> = windows
                        .iter()
                        .map(|w| {
                            json!({
                                "id": w.id, "pid": w.pid, "title": w.title, "z": w.z,
                                "kind": format!("{:?}", w.kind).to_lowercase(),
                                "owner": w.owner, "topmost": w.topmost,
                                "foreground": w.foreground, "minimized": w.minimized,
                                "exe_path": w.exe_path, "app_name": w.app_name,
                                "app_id": w.app_id,
                                "rect": { "x": w.rect.x, "y": w.rect.y,
                                          "width": w.rect.width, "height": w.rect.height },
                            })
                        })
                        .collect();
                    report(true, json!({ "windows": detail }), text)
                }
                None => report(
                    false,
                    json!({ "windows": null }),
                    t!("Pas de liste de fenêtres de l'agent (agent trop ancien ? « fvctl agent <vm> \
                     update »)."),
                ),
            }
        }
        AgentCommand::Coherence {
            state,
            work_area,
            lease_ms,
            restore_size,
            hold,
        } => {
            let parse = |t: &str, sep: char, n: usize| -> Option<Vec<i64>> {
                let v: Option<Vec<i64>> = t.split(sep).map(|p| p.trim().parse().ok()).collect();
                v.filter(|v| v.len() == n)
            };
            let area = match work_area.as_deref().map(|t| parse(t, ',', 4)) {
                None => None,
                Some(Some(v)) => Some(fv_agent_proto::Rect {
                    x: v[0] as i32,
                    y: v[1] as i32,
                    width: v[2].max(0) as u32,
                    height: v[3].max(0) as u32,
                }),
                Some(None) => {
                    return report(
                        false,
                        json!({ "error": "work-area invalide" }),
                        "--work-area attend « x,y,largeur,hauteur ».".to_string(),
                    )
                }
            };
            let restore = match restore_size.as_deref().map(|t| parse(t, 'x', 2)) {
                None => None,
                Some(Some(v)) => Some(fv_agent_proto::Size {
                    width: v[0].max(0) as u32,
                    height: v[1].max(0) as u32,
                }),
                Some(None) => {
                    return report(
                        false,
                        json!({ "error": "restore-size invalide" }),
                        t!("--restore-size attend « LxH »."),
                    )
                }
            };
            let enabled = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => {
                    return report(
                        false,
                        json!({ "error": "état invalide" }),
                        t!("L'état doit être « on » ou « off »."),
                    )
                }
            };
            let send = |on: bool| link.set_coherence(on, area, lease_ms, restore);
            if let Err(e) = send(enabled) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::CoherenceResult {
                    ok,
                    enabled,
                    message,
                } => Some((*ok, *enabled, message.clone())),
                _ => None,
            });
            let Some((ok, now_enabled, message)) = got else {
                return report(
                    false,
                    json!({ "ok": null }),
                    t!(
                        "Pas de CoherenceResult de l'agent : renouvellement sans changement d'une \
                     Cohérence déjà active, ou agent trop ancien (« fvctl agent <vm> update »)."
                    ),
                );
            };
            if let (true, true, Some(secs)) = (ok, enabled, hold) {
                let end = std::time::Instant::now() + Duration::from_secs(secs);
                while std::time::Instant::now() < end {
                    std::thread::sleep(Duration::from_secs(2));
                    let _ = send(true);
                    let mut g = events.lock().unwrap_or_else(|p| p.into_inner());
                    for e in g.drain(..) {
                        if let AgentEvent::WindowsUpdate { seq, windows } = e {
                            dire!("fenêtres #{seq} : {}", windows.len());
                        }
                    }
                }
            }
            report(
                ok,
                json!({ "ok": ok, "enabled": now_enabled, "message": message }),
                if ok {
                    let state = if now_enabled {
                        t!("activée")
                    } else {
                        t!("désactivée")
                    };
                    let detail = if message.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", fv_i18n::tr(message.clone()))
                    };
                    t!("Cohérence {}", format!("{state}{detail}"))
                } else {
                    t!("Cohérence refusée : {message}")
                },
            )
        }
        AgentCommand::Launch { target } => {
            if let Err(e) = link.launch_app(&target) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            match wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::LaunchResult { ok, message } => Some((*ok, message.clone())),
                _ => None,
            }) {
                Some((ok, message)) => report(
                    ok,
                    json!({ "ok": ok, "message": message }),
                    fv_i18n::tr(message),
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    t!("Pas de LaunchResult de l'agent."),
                ),
            }
        }
        AgentCommand::Regional { .. } => unreachable!("réécrit en exec plus haut"),
        AgentCommand::Exec { command, timeout } => {
            let timeout = timeout.min(1800);
            let wait = Duration::from_secs(timeout + 15);
            let exec_id = u64::from(std::process::id());
            if let Err(e) = link.exec(exec_id, &command, timeout * 1000) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            match wait_event(&events, wait, |e| match e {
                AgentEvent::ExecResult {
                    id,
                    ok,
                    exit_code,
                    timed_out,
                    output,
                } if *id == exec_id => Some((*ok, *exit_code, *timed_out, output.clone())),
                _ => None,
            }) {
                Some((ok, exit_code, timed_out, output)) => report(
                    ok,
                    json!({ "ok": ok, "exit_code": exit_code, "timed_out": timed_out,
                            "output": output }),
                    if timed_out {
                        format!("{output}\n{}", t!("[délai dépassé]"))
                    } else {
                        format!("{output}\n{}", t!("[code de sortie {exit_code}]"))
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    t!("Pas de ExecResult de l'agent (agent trop ancien : « fvctl agent <vm> update » ?)."),
                ),
            }
        }
        AgentCommand::Window { id, action } => {
            let parsed = id
                .strip_prefix("0x")
                .map_or_else(|| id.parse::<u64>(), |h| u64::from_str_radix(h, 16));
            let Ok(wid) = parsed else {
                return report(
                    false,
                    json!({ "error": "id invalide" }),
                    t!("Identifiant de fenêtre invalide : « {id} »."),
                );
            };
            let r = match action.as_str() {
                "activate" => link.window_activate(wid),
                "close" => link.window_close(wid),
                "minimize" => link.window_minimize(wid),
                "restore" => link.window_restore(wid),
                _ => {
                    return report(
                        false,
                        json!({ "error": "action invalide" }),
                        t!("Action : activate, close, minimize ou restore."),
                    )
                }
            };
            match r {
                Ok(()) => report(true, json!({ "sent": true }), t!("{action} envoyé.")),
                Err(e) => report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                ),
            }
        }
        AgentCommand::Reclaim => {
            let before = manager.disk_usage(vm)?;
            match link.reclaim_space() {
                Ok(()) => {
                    let after = manager.disk_usage(vm)?;
                    let freed = before.saturating_sub(after);
                    report(
                        true,
                        json!({ "before": before, "after": after, "freed": freed }),
                        t!(
                            "Place rendue au Mac : {}. Le disque de la VM occupe {}.",
                            human_bytes(freed),
                            human_bytes(after)
                        ),
                    )
                }
                Err(e) => report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                ),
            }
        }
        AgentCommand::StartMenu => match link.start_menu() {
            Ok(()) => report(true, json!({ "sent": true }), t!("Menu Démarrer demandé.")),
            Err(e) => report(
                false,
                json!({ "error": e.to_string() }),
                fv_i18n::tr(e.to_string()),
            ),
        },
        AgentCommand::MakeTestFile { size, name } => {
            if let Err(e) = link.send(&fv_agent_proto::HostMessage::TestStreamFile {
                name: name.clone(),
                size,
            }) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                // Une annonce déjà connue (rejouée au Hello) peut précéder : même nom, taille voulue.
                AgentEvent::ClipboardFiles { seq, items, .. }
                    if *seq >= 0xFFFF_0000
                        && items.len() == 1
                        && items[0].name == name
                        && items[0].size == size =>
                {
                    Some(*seq)
                }
                _ => None,
            });
            let Some(seq) = got else {
                return report(
                    false,
                    json!({ "ok": false }),
                    t!("Fichier de test non annoncé par l'agent (agent à jour ?)."),
                );
            };
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            let mut buf = Vec::with_capacity(1 << 20);
            let mut i = 0u64;
            while i < size {
                buf.clear();
                let n = (size - i).min(1 << 20);
                buf.extend((i..i + n).map(fv_agent_proto::test_file_byte));
                h.update(&buf);
                i += n;
            }
            let sha: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            report(
                true,
                json!({ "seq": seq, "name": name, "size": size, "sha256": sha }),
                t!("Fichier de test « {name} » ({size} octets) : séquence {seq}, SHA-256 attendu {sha}"),
            )
        }
        AgentCommand::Export {
            seq,
            dest,
            drag,
            cancel_after,
        } => {
            CANCEL_AFTER_MS.store(
                cancel_after.unwrap_or(0),
                std::sync::atomic::Ordering::SeqCst,
            );
            let source = if drag {
                fv_core::agent::ExportSource::Drag(seq)
            } else {
                fv_core::agent::ExportSource::Clipboard(seq)
            };
            match export_to(&link, &events, ExportStart::Source(source), &dest, json_out) {
                Ok(done) => report(true, done.json(), done.text()),
                Err(e) => report(false, json!({ "ok": false, "error": e }), fv_i18n::tr(e)),
            }
        }
        AgentCommand::Fetch {
            dest,
            paths,
            cancel_after,
        } => {
            CANCEL_AFTER_MS.store(
                cancel_after.unwrap_or(0),
                std::sync::atomic::Ordering::SeqCst,
            );
            match export_to(&link, &events, ExportStart::Paths(paths), &dest, json_out) {
                Ok(done) => report(true, done.json(), done.text()),
                Err(e) => report(false, json!({ "ok": false, "error": e }), fv_i18n::tr(e)),
            }
        }
        AgentCommand::DragProbe { x, y, seq } => {
            if let Err(e) = link.drag_probe(seq, x, y) {
                return report(
                    false,
                    json!({ "error": e.to_string() }),
                    fv_i18n::tr(e.to_string()),
                );
            }
            match wait_event(&events, AGENT_WAIT, |e| match e {
                AgentEvent::DragFiles { seq: s, items, .. } if *s == seq => Some(items.clone()),
                _ => None,
            }) {
                Some(items) if !items.is_empty() => report(
                    true,
                    json!({ "seq": seq, "items": items.iter().map(|i| i.name.clone()).collect::<Vec<_>>() }),
                    t!(
                        "Glisser {seq} : {} élément(s) ({}). La cible reste posée jusqu'à \
                         drag_finish ou 2 min ; exportez avec « export --drag {seq} <dossier> ».",
                        items.len(),
                        items
                            .iter()
                            .map(|i| i.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ),
                Some(_) => report(
                    false,
                    json!({ "seq": seq, "items": [] }),
                    t!(
                        "Aucun glisser de fichiers sous le pointeur (un glisser OLE doit être en \
                     cours dans Windows)."
                    ),
                ),
                None => report(
                    false,
                    json!({ "seq": seq, "ok": null }),
                    t!("Pas de DragFiles de l'agent (agent trop ancien ?)."),
                ),
            }
        }
        AgentCommand::DragTest { x, y, dest, files } => {
            drag_test(&link, &events, x, y, &dest, &files, json_out, &report)
        }
        AgentCommand::ClipboardPut { files } => {
            let inputs = absolute_inputs(&files);
            let id = match link.put_clipboard_files(&inputs) {
                Ok(id) => id,
                Err(e) => {
                    return report(
                        false,
                        json!({ "error": e.to_string() }),
                        fv_i18n::tr(e.to_string()),
                    )
                }
            };
            match wait_event(&events, AGENT_WAIT, |e| match e {
                AgentEvent::ClipboardPutResult {
                    id: got,
                    ok,
                    message,
                } if *got == id => Some((*ok, message.clone())),
                _ => None,
            }) {
                Some((ok, message)) => report(
                    ok,
                    json!({ "id": id, "ok": ok, "message": message }),
                    if ok {
                        t!(
                            "{} élément(s) placé(s) dans le presse-papiers de Windows.",
                            inputs.len()
                        )
                    } else {
                        t!("Échec : {message}")
                    },
                ),
                None => report(
                    false,
                    json!({ "id": id, "ok": null }),
                    t!("Pas de ClipboardPutResult de l'agent."),
                ),
            }
        }
        AgentCommand::Watch => {
            alerter!("Écoute des événements de l'agent (Ctrl-C pour quitter)...");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }
}

/// Chemins absolus (ou URL `file://` laissées telles quelles) pour les commandes de test.
fn absolute_inputs(files: &[String]) -> Vec<String> {
    files
        .iter()
        .map(|f| {
            if f.starts_with("file://") {
                f.clone()
            } else {
                std::fs::canonicalize(f)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| f.clone())
            }
        })
        .collect()
}

/// Fichiers livrés par un export : chemin relatif, taille et SHA-256 de chacun.
struct Delivered {
    id: String,
    message: String,
    files: Vec<(String, u64, String)>,
    elapsed: Duration,
}

impl Delivered {
    fn json(&self) -> serde_json::Value {
        json!({ "ok": true, "id": self.id, "message": self.message,
                "seconds": self.elapsed.as_secs_f64(),
                "files": self.files.iter().map(|(p, n, h)| json!({ "path": p, "size": n, "sha256": h })).collect::<Vec<_>>() })
    }

    fn text(&self) -> String {
        let mut out = t!(
            "Export {} livré en {:.1} s{}",
            self.id,
            self.elapsed.as_secs_f64(),
            if self.message.is_empty() {
                String::new()
            } else {
                format!(" ({})", self.message)
            }
        );
        for (p, n, h) in &self.files {
            out.push_str(&format!("\n  {h}  {n:>10}  {p}"));
        }
        out
    }
}

/// Empreintes de tous les fichiers sous `path` (dossier ou fichier), chemins relatifs à `base`.
fn hash_tree(base: &std::path::Path, path: &std::path::Path, out: &mut Vec<(String, u64, String)>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        let mut kids: Vec<_> = std::fs::read_dir(path)
            .map(|rd| rd.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        kids.sort();
        for k in kids {
            hash_tree(base, &k, out);
        }
    } else if meta.is_file() {
        let sha = fv_backend::tools_media::sha256_file(path).unwrap_or_else(|e| e.to_string());
        let rel = path.strip_prefix(base).unwrap_or(path);
        out.push((rel.display().to_string(), meta.len(), sha));
    }
}

/// Exporte `source` (boîte d'envoi), attend la fin (progression sur stderr), livre dans `dest`
/// puis supprime l'export.
/// Ce qui déclenche un export : un contenu annoncé par l'agent Windows, ou des chemins de l'invité
/// (Linux).
enum ExportStart {
    Source(fv_core::agent::ExportSource),
    Paths(Vec<String>),
}

fn export_to(
    link: &fv_core::agent::AgentLink,
    events: &std::sync::Mutex<Vec<fv_core::agent::AgentEvent>>,
    source: ExportStart,
    dest: &std::path::Path,
    quiet: bool,
) -> Result<Delivered, String> {
    use fv_core::agent::AgentEvent;
    let started = std::time::Instant::now();
    let id = match source {
        ExportStart::Source(s) => link.export_files(s),
        ExportStart::Paths(p) => link.fetch_files(&p),
    }
    .map_err(|e| e.to_string())?;
    let end = started + AGENT_EXPORT_WAIT;
    let mut last_progress = std::time::Instant::now();
    let mut cancelled = false;
    let (ok, message, items) = loop {
        let got = wait_event(events, Duration::from_millis(500), |e| match e {
            AgentEvent::ExportResult {
                id: got,
                ok,
                message,
                items,
            } if *got == id => Some((*ok, message.clone(), items.clone())),
            _ => None,
        });
        if let Some(r) = got {
            break r;
        }
        // Progression : le dernier point reçu, au plus une ligne par seconde. Tous sont retirés.
        let progress = std::iter::from_fn(|| {
            wait_event(events, Duration::ZERO, |e| match e {
                AgentEvent::ExportProgress {
                    id: got,
                    done_bytes,
                    total_bytes,
                } if *got == id => Some((*done_bytes, *total_bytes)),
                _ => None,
            })
        })
        .last();
        if let (Some((done, total)), false) = (progress, quiet) {
            if last_progress.elapsed() >= Duration::from_secs(1) {
                alerter!("  copie : {done} / {total} octets");
                last_progress = std::time::Instant::now();
            }
        }
        let cancel_after = CANCEL_AFTER_MS.load(std::sync::atomic::Ordering::SeqCst);
        if cancel_after > 0
            && !cancelled
            && started.elapsed() >= Duration::from_millis(cancel_after)
        {
            cancelled = true;
            alerter!("  annulation demandée");
            let _ = link.export_cancel(&id);
        }
        if std::time::Instant::now() >= end {
            let _ = link.export_cancel(&id);
            return Err(format!(
                "Pas de ExportResult de l'agent dans les {} s (agent trop ancien ?).",
                AGENT_EXPORT_WAIT.as_secs()
            ));
        }
    };
    if !ok {
        return Err(format!("Export refusé par l'agent : {message}"));
    }
    let paths = link
        .deliver_export(&id, &items, dest)
        .map_err(|e| e.to_string())?;
    let _ = link.discard_export(&id);
    let mut files = Vec::new();
    for p in &paths {
        hash_tree(dest, p, &mut files);
    }
    Ok(Delivered {
        id,
        message,
        files,
        elapsed: started.elapsed(),
    })
}

/// Test de bout en bout du glisser Windows → Mac, sans souris.
#[allow(clippy::too_many_arguments)]
fn drag_test(
    link: &fv_core::agent::AgentLink,
    events: &std::sync::Mutex<Vec<fv_core::agent::AgentEvent>>,
    x: i32,
    y: i32,
    dest: &std::path::Path,
    files: &[String],
    json_out: bool,
    report: &dyn Fn(bool, serde_json::Value, String) -> Result<ExitCode, CoreError>,
) -> Result<ExitCode, CoreError> {
    use fv_core::agent::AgentEvent;
    let fail = |e: String| {
        report(
            false,
            json!({ "ok": false, "error": e }),
            fv_i18n::tr(e.clone()),
        )
    };
    let inputs = absolute_inputs(files);
    let ticket = match link.prepare_drop(&inputs) {
        Ok(t) => t,
        Err(e) => return fail(e.to_string()),
    };
    // Numéro de glisser : l'horloge (unique d'un essai à l'autre).
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_secs());
    // La cible d'abord (elle doit exister avant la fenêtre de départ du glisser simulé, qui se
    // place au-dessus d'elle), puis le glisser simulé vers le même point.
    if let Err(e) = link.drag_probe(seq, x, y) {
        return fail(e.to_string());
    }
    if let Err(e) = link.drop_files(&ticket.id, x, y, ticket.unc_paths.clone()) {
        return fail(e.to_string());
    }
    let items = wait_event(events, Duration::from_secs(10), |e| match e {
        AgentEvent::DragFiles { seq: s, items, .. } if *s == seq => Some(items.clone()),
        _ => None,
    });
    let Some(items) = items.filter(|i| !i.is_empty()) else {
        return fail("la cible n'a reçu aucun glisser de fichiers (voir agent.log)".into());
    };
    alerter!(
        "Glisser {seq} reconnu par la cible : {}",
        items
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    // Comme l'app après une session Mac réussie : verdict « déposé » avant le relâchement.
    if let Err(e) = link.drag_finish(seq, true) {
        return fail(e.to_string());
    }
    let dropped = wait_event(events, AGENT_DROP_WAIT, |e| match e {
        AgentEvent::DropResult {
            id,
            ok,
            effect,
            message,
        } if *id == ticket.id => Some((*ok, *effect, message.clone())),
        _ => None,
    });
    match dropped {
        Some((true, 1, _)) => alerter!("Windows a livré le dépôt à la cible (effet copie)."),
        other => {
            return fail(format!(
                "le glisser simulé n'a pas abouti à la cible : {other:?} (repli Bureau possible : \
                 vérifiez le Bureau de la VM)"
            ))
        }
    }
    match export_to(
        link,
        events,
        ExportStart::Source(fv_core::agent::ExportSource::Drag(seq)),
        dest,
        json_out,
    ) {
        Ok(d) => report(true, d.json(), d.text()),
        Err(e) => fail(e),
    }
}

/// Montage signalé par l'agent : ouvre un lien temporaire sur le relais (le `Hello` rejoué
/// déclenche une demande de montage idempotente).
fn is_linux_vm(manager: &Manager, vm: &str) -> bool {
    manager.get(vm).is_ok_and(|i| i.config.is_linux())
}

/// Linux : applique le réglage de dossier partagé à l'invité en marche (montage ou démontage à
/// chaud par l'agent) et affiche le résultat. `true` : réussi.
/// `name` : dossier à démonter ; vide, tous.
fn guest_share_sync(manager: &Manager, vm: &str, mount: bool, name: &str) -> bool {
    let Ok(link) = manager.open_agent(vm, |_| {}) else {
        dire!("Agent indisponible : le dossier sera monté à la prochaine connexion de l'agent.");
        return false;
    };
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < end && link.agent_info().is_none() {
        std::thread::sleep(Duration::from_millis(100));
    }
    if link.agent_info().is_none() {
        dire!("Agent non connecté : le dossier sera monté à la prochaine connexion de l'agent.");
        return false;
    }
    // Le résultat d'un Hello précédent ne compte pas : seul celui de cette demande.
    let before = link.mount_state();
    let sent = if mount {
        link.mount_share().inspect(|sent| {
            if !sent {
                dire!(
                    "Aucun dossier à monter (réglage absent ou VM démarrée sans le partage SMB)."
                );
            }
        })
    } else {
        link.unmount_share(name, 'Z').map(|()| true)
    };
    match sent {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            dire!("{e}");
            return false;
        }
    }
    let started = std::time::Instant::now();
    let end = started + Duration::from_secs(45);
    while std::time::Instant::now() < end {
        let now = link.mount_state();
        let unchanged_ok = now == before && started.elapsed() > Duration::from_secs(4);
        let changed = now != before || before.is_none() || !mount || unchanged_ok;
        if let Some(m) = now.filter(|_| changed) {
            let name = if m.ok { "réussi" } else { "échec" };
            dire!(
                "{} dans l'invité : {name} ({})",
                if mount { "Montage" } else { "Démontage" },
                m.message
            );
            return m.ok;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    dire!("Pas de résultat de l'agent à temps (le montage continue en tâche de fond).");
    false
}

/// Montages signalés par l'agent, un par dossier ; vide s'il ne répond pas.
fn reported_mounts(manager: &Manager, vm: &str, count: usize) -> Vec<fv_core::agent::MountState> {
    let Ok(link) = manager.open_agent(vm, |_| {}) else {
        return Vec::new();
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < deadline && link.mount_states().len() < count {
        std::thread::sleep(Duration::from_millis(100));
    }
    link.mount_states()
}

/// Où l'invité voit le dossier.
fn share_target(linux: bool, f: &fv_config::SharedFolder, first: char) -> String {
    if linux {
        format!("/media/ferrovisor-{}", f.name)
    } else {
        format!("{}:", f.letter.unwrap_or(first))
    }
}

fn run_share(
    manager: &Manager,
    vm: &str,
    command: ShareCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    // La redirection SMB est créée par le moteur de la VM (`fv-vmm`).
    let engine = "fv-vmm";
    match command {
        ShareCommand::Set { .. } | ShareCommand::Add { .. } => {
            let (folder, read_only, add) = match command {
                ShareCommand::Add { folder, read_only } => (folder, read_only, true),
                ShareCommand::Set { folder, read_only } => (folder, read_only, false),
                _ => unreachable!(),
            };
            let folder = std::fs::canonicalize(&folder).unwrap_or(folder);
            let ch = if add {
                manager.add_share(vm, &folder, read_only)?
            } else {
                manager.set_share(vm, &folder, read_only)?
            };
            if json_out {
                print_json(&serde_json::to_value(&ch).unwrap_or_default());
            } else {
                dire!(
                    "Dossier partagé de « {vm} » : {}",
                    format!(
                        "{}{}",
                        folder.display(),
                        if read_only {
                            t!(" (lecture seule)")
                        } else {
                            String::new()
                        }
                    )
                );
                if ch.samba_missing {
                    dire!("{}", fv_core::SAMBA_MISSING);
                }
                if is_linux_vm(manager, vm) && ch.info.state == fv_backend::VmState::Running {
                    guest_share_sync(manager, vm, true, "");
                }
                if ch.restart_needed {
                    dire!(
                        "La VM tourne sans la redirection SMB : le partage sera actif après \
                         son redémarrage (la ligne de commande de {engine} ne change pas à chaud)."
                    );
                } else if ch.info.state == fv_backend::VmState::Running {
                    dire!("Le serveur SMB relit sa configuration à chaque connexion : pris en compte.");
                } else {
                    dire!("Actif au prochain démarrage de la VM.");
                }
            }
        }
        ShareCommand::Clear | ShareCommand::Remove { .. } => {
            let folders = manager.get(vm)?.config.sharing.folders;
            let (ch, name) = match &command {
                ShareCommand::Remove { share } => (manager.remove_share(vm, share)?, share.clone()),
                _ => (manager.clear_share(vm)?, String::new()),
            };
            let gone = folders.iter().filter(|f| name.is_empty() || f.name == name);
            let gone: Vec<_> = gone.map(|f| (f.name.clone(), f.letter)).collect();
            if json_out {
                print_json(&serde_json::to_value(&ch).unwrap_or_default());
            } else {
                dire!("Dossier partagé retiré de « {vm} ».");
                if is_linux_vm(manager, vm) && ch.info.state == fv_backend::VmState::Running {
                    guest_share_sync(manager, vm, false, &name);
                } else if ch.info.state == fv_backend::VmState::Running {
                    if let Ok(link) = manager.open_agent(vm, |_| {}) {
                        let end = std::time::Instant::now() + Duration::from_secs(5);
                        while link.agent_info().is_none() && std::time::Instant::now() < end {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        let first = ch.info.config.sharing.drive_letter;
                        for (name, letter) in &gone {
                            let _ = link.unmount_share(name, letter.unwrap_or(first));
                        }
                    }
                }
            }
        }
        ShareCommand::Backend {
            backend,
            guest_uid,
            guest_gid,
        } => {
            if !is_linux_vm(manager, vm) {
                // Windows : serveur SMB `rust` (fv-smbd) ou `samba` (repli).
                if guest_uid.is_some() || guest_gid.is_some() {
                    alerter!("--guest-uid/--guest-gid : réservés aux VM Linux (virtio-fs)");
                    return Ok(ExitCode::from(2));
                }
                if let Some(b) = backend {
                    let b: fv_config::WindowsShareBackend = match b.parse() {
                        Ok(b) => b,
                        Err(e) => {
                            alerter!("{e}");
                            return Ok(ExitCode::from(2));
                        }
                    };
                    let ch = manager.set_windows_share_backend(vm, b)?;
                    if ch.samba_missing {
                        dire!("{}", fv_core::SAMBA_MISSING);
                    }
                }
                let info = manager.get(vm)?;
                let cfg = &info.config.sharing;
                let running = info.state == fv_backend::VmState::Running;
                if json_out {
                    print_json(&json!({
                        "backend": cfg.windows_backend.as_str(),
                        "default": fv_config::DEFAULT_WINDOWS_BACKEND.as_str(),
                    }));
                } else {
                    dire!(
                        "Serveur SMB des dossiers partagés de « {vm} » : {} (rust = fv-smbd, \
                         samba = smbd de Homebrew)",
                        cfg.windows_backend.as_str()
                    );
                    if running {
                        dire!("Effectif au prochain démarrage de la VM.");
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(b) = backend {
                let b: fv_config::LinuxShareBackend = match b.parse() {
                    Ok(b) => b,
                    Err(e) => {
                        alerter!("{e}");
                        return Ok(ExitCode::from(2));
                    }
                };
                manager.set_linux_share_backend(vm, b, guest_uid, guest_gid)?;
            } else if guest_uid.is_some() || guest_gid.is_some() {
                let b = manager.get(vm)?.config.sharing.linux_backend;
                manager.set_linux_share_backend(vm, b, guest_uid, guest_gid)?;
            }
            let info = manager.get(vm)?;
            let bundle = fv_config::VmBundle::at(&info.path);
            let cfg = &info.config.sharing;
            let effective = if fv_backend::sharing::linux_uses_virtiofs(&bundle, &info.config) {
                "virtiofs"
            } else {
                "cifs"
            };
            if json_out {
                print_json(&json!({
                    "backend": cfg.linux_backend.as_str(),
                    "effective": effective,
                    "guest_uid": cfg.guest_uid,
                    "guest_gid": cfg.guest_gid,
                    "agent_virtiofs": bundle.virtiofs_support_marker().exists(),
                    "running_virtiofs": bundle.virtiofs_active_marker().exists(),
                }));
            } else {
                dire!(
                    "Pile des dossiers partagés de « {vm} » : {} (au prochain démarrage : {effective})",
                    cfg.linux_backend.as_str()
                );
                dire!(
                    "Propriétaire présenté par virtio-fs : {}:{}",
                    cfg.guest_uid,
                    cfg.guest_gid
                );
                dire!(
                    "Agent de l'invité avec virtio-fs : {}",
                    if bundle.virtiofs_support_marker().exists() {
                        "oui"
                    } else {
                        "non annoncé (mettez l'agent à jour : fvctl agent <vm> update)"
                    }
                );
            }
        }
        ShareCommand::Mount | ShareCommand::Unmount => {
            if !is_linux_vm(manager, vm) {
                alerter!(
                    "mount/unmount : réservé aux VM Linux (Windows : lecteur Z: géré par l'app)"
                );
                return Ok(ExitCode::from(1));
            }
            let mount = matches!(command, ShareCommand::Mount);
            let ok = guest_share_sync(manager, vm, mount, "");
            return Ok(ExitCode::from(u8::from(!ok)));
        }
        ShareCommand::Status => {
            let st = manager.share_state(vm)?;
            let linux = is_linux_vm(manager, vm);
            let mounts = if st.running && st.forwarded && !st.folders.is_empty() {
                reported_mounts(manager, vm, st.folders.len())
            } else {
                Vec::new()
            };
            let mount_of = |f: &fv_config::SharedFolder| {
                let key = if linux {
                    f.name.clone()
                } else {
                    f.letter.unwrap_or(st.drive_letter).to_string()
                };
                mounts.iter().find(|m| m.letter == key)
            };
            if json_out {
                print_json(&json!({
                    "samba_installed": st.samba_installed,
                    "server_available": st.samba_installed,
                    "server": st.server,
                    "folders": st.folders.iter().map(|f| json!({
                        "name": f.name,
                        "path": f.path,
                        "read_only": f.read_only,
                        "letter": f.letter.unwrap_or(st.drive_letter).to_string(),
                        "mount": mount_of(f).map(|m| json!({ "ok": m.ok, "message": m.message })),
                    })).collect::<Vec<_>>(),
                    "drive_letter": st.drive_letter.to_string(),
                    "running": st.running,
                    "forwarded": st.forwarded,
                    "transfer_available": st.running && st.forwarded,
                }));
            } else {
                let yn = |b: bool| if b { "oui" } else { "non" };
                let label = match st.server.as_str() {
                    "rust" => "Serveur SMB Ferrovisor (fv-smbd) disponible",
                    "none" => "Serveur SMB nécessaire",
                    _ => "Samba installé",
                };
                if st.server != "none" {
                    dire!("{label} : {}", yn(st.samba_installed));
                }
                if !st.samba_installed && st.server != "none" {
                    println!("  {}", fv_i18n::tr(fv_core::SAMBA_MISSING));
                }
                if st.running {
                    let availability = if st.forwarded {
                        "disponible"
                    } else if st.samba_installed {
                        "indisponible (redémarrez la VM)"
                    } else {
                        "indisponible (serveur SMB absent)"
                    };
                    dire!("Glisser-déposer (partage de transfert) : {availability}");
                    dire!("Fichiers de la VM vers le Mac (boîte d'envoi) : {availability}");
                }
                if st.folders.is_empty() {
                    dire!("Dossier partagé : aucun");
                } else if st.running {
                    let stack = if st.virtiofs {
                        "Périphérique virtio-fs"
                    } else {
                        "Redirection SMB"
                    };
                    dire!("{stack} dans {engine} : {}", yn(st.forwarded));
                    if !st.forwarded {
                        dire!("  (redémarrez la VM pour activer le partage)");
                    }
                }
                for f in &st.folders {
                    let target = share_target(linux, f, st.drive_letter);
                    dire!(
                        "Dossier partagé « {} » : {} → {target}",
                        f.name,
                        format!(
                            "{}{}",
                            f.path.display(),
                            if f.read_only {
                                t!(" (lecture seule)")
                            } else {
                                String::new()
                            }
                        ),
                    );
                    match mount_of(f) {
                        Some(m) => {
                            dire!("  {} : {}", if m.ok { "monté" } else { "échec" }, m.message)
                        }
                        None if st.running && st.forwarded => {
                            dire!("  pas encore monté (agent absent, ou VM à redémarrer)")
                        }
                        None => {}
                    }
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Affiche la progression d'une opération longue sur stderr (rien en mode JSON).
fn progress_printer(json_out: bool) -> impl Fn(fv_core::Progress) + Sync {
    let last = std::sync::Mutex::new(String::new());
    move |p: fv_core::Progress| {
        if json_out {
            return;
        }
        let line = match p.fraction {
            Some(f) if f > 0.0 => format!(
                "{}{}{:.0} %",
                fv_i18n::tr(p.phase.clone()),
                t!(" : "),
                f.min(1.0) * 100.0
            ),
            _ => fv_i18n::tr(p.phase.clone()),
        };
        let mut g = last.lock().unwrap_or_else(|e| e.into_inner());
        // Une ligne par palier de 10 % pour ne pas inonder le terminal.
        let key = match p.fraction {
            Some(f) => format!("{}#{}", p.phase, (f * 10.0) as u32),
            None => p.phase.clone(),
        };
        if *g != key {
            eprintln!("{line}");
            *g = key;
        }
    }
}

fn human_bytes(b: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if b == 0 {
        "-".into()
    } else if (b as f64) < 1024.0 * MIB {
        format!("{:.0} {}", b as f64 / MIB, t!("Mio"))
    } else {
        format!("{:.1} {}", b as f64 / (1024.0 * MIB), t!("Gio"))
    }
}

fn snapshot_json(e: &fv_core::SnapshotEntry) -> serde_json::Value {
    serde_json::to_value(e).unwrap_or(serde_json::Value::Null)
}

fn run_snapshot(
    manager: &Manager,
    vm: &str,
    command: SnapshotCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let progress = progress_printer(json_out);
    match command {
        SnapshotCommand::Auto { every, keep } => {
            let mut auto = manager.get(vm)?.config.auto_snapshots;
            if every.is_some() || keep.is_some() {
                let hours = match every.as_deref() {
                    Some("hourly") => 1,
                    Some("daily") => 24,
                    Some("weekly") => 168,
                    Some(_) => 0,
                    None => auto.every_hours,
                };
                auto = manager
                    .set_auto_snapshots(vm, hours, keep.unwrap_or(auto.keep))?
                    .config
                    .auto_snapshots;
            }
            if json_out {
                print_json(&json!({ "every_hours": auto.every_hours, "keep": auto.keep }));
            } else if auto.every_hours == 0 {
                dire!("Instantanés automatiques désactivés.");
            } else {
                dire!(
                    "Un instantané automatique toutes les {} h, avant un démarrage ou pendant la marche si \
                     l'app est ouverte ; les {} derniers sont gardés.",
                    auto.every_hours,
                    auto.keep
                );
            }
        }
        SnapshotCommand::List => {
            let list = manager.snapshots(vm)?;
            if json_out {
                print_json(&json!(list.iter().map(snapshot_json).collect::<Vec<_>>()));
            } else if list.is_empty() {
                dire!("Aucun instantané.");
            } else {
                println!(
                    "{:<9} {:<28} {:<17} {:<12} {:>9}",
                    "ID",
                    t!("NOM"),
                    "DATE",
                    t!("TYPE"),
                    t!("MÉMOIRE")
                );
                for e in &list {
                    let local = e.meta.created_at.with_timezone(&chrono::Local);
                    println!(
                        "{:<9} {:<28} {:<17} {:<12} {:>9}{}{}",
                        e.meta.id,
                        e.meta.name,
                        local.format("%d/%m/%Y %H:%M"),
                        match e.meta.kind {
                            _ if e.meta.while_running => t!("disque seul"),
                            fv_core::SnapshotKind::Cold => t!("à froid"),
                            fv_core::SnapshotKind::Live => t!("avec mémoire"),
                        },
                        human_bytes(e.vm_state_bytes),
                        if e.current {
                            t!("  (état courant)")
                        } else {
                            String::new()
                        },
                        if e.disk_present {
                            String::new()
                        } else {
                            t!("  (disque manquant)")
                        },
                    );
                    if let Some(o) = &e.meta.converted_from {
                        println!("          ({})", fv_i18n::tr(o.describe()));
                    }
                    if !e.meta.description.is_empty() {
                        println!("          {}", e.meta.description);
                    }
                }
            }
        }
        SnapshotCommand::Take {
            name,
            description,
            shutdown,
            restart,
            disk_only,
        } => {
            let snap = if disk_only {
                manager.take_snapshot_disk_only(vm, &name, &description, &progress)
            } else if shutdown {
                manager.take_snapshot_after_shutdown(vm, &name, &description, restart, &progress)
            } else {
                manager.take_snapshot(vm, &name, &description, &progress)
            };
            let snap = match snap {
                Ok(s) => s,
                Err(CoreError::LiveUnsupported(m)) => {
                    alerter!("fvctl : {m}");
                    alerter!("Relancez avec --disk-only (disque seul, VM en marche) ou --shutdown (arrêt puis instantané à froid).");
                    return Ok(ExitCode::from(1));
                }
                Err(e) => return Err(e),
            };
            if json_out {
                print_json(&serde_json::to_value(&snap).unwrap_or_default());
            } else {
                dire!(
                    "Instantané « {} » pris ({}, id {}).",
                    snap.name,
                    match snap.kind {
                        _ if snap.while_running => "disque seul",
                        fv_core::SnapshotKind::Cold => "à froid",
                        fv_core::SnapshotKind::Live => "avec la mémoire",
                    },
                    snap.id
                );
            }
        }
        SnapshotCommand::Restore {
            snapshot,
            restore_config,
            disk_only,
            yes,
        } => {
            manager.find_snapshot(vm, &snapshot)?;
            if !yes {
                let extra = if disk_only {
                    " Seul le disque est restauré : l'invité redémarrera comme après une coupure de courant."
                } else {
                    ""
                };
                match confirm_text(&format!(
                    "Revenir à l'instantané « {snapshot} » ? L'état actuel non sauvegardé de « {vm} » sera perdu.{extra}"
                )) {
                    Ok(true) => {}
                    Ok(false) => {
                        alerter!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        alerter!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            let out = manager.restore_snapshot(
                vm,
                &snapshot,
                fv_core::RestoreOptions {
                    restore_config,
                    resume_memory: !disk_only,
                },
                &progress,
            )?;
            if json_out {
                print_json(&json!({
                    "snapshot": out.snapshot,
                    "resumed_memory": out.resumed_memory,
                    "warning": out.warning,
                }));
            } else {
                dire!(
                    "VM « {vm} » revenue à l'instantané « {} »{}.",
                    out.snapshot.name,
                    if out.resumed_memory {
                        " (mémoire rechargée, le système n'a pas redémarré)"
                    } else {
                        ""
                    }
                );
                if let Some(w) = &out.warning {
                    alerter!("Attention : {w}");
                }
            }
        }
        SnapshotCommand::Delete { snapshot, yes } => {
            manager.find_snapshot(vm, &snapshot)?;
            if !yes {
                match confirm_text(&format!("Supprimer l'instantané « {snapshot} » ?")) {
                    Ok(true) => {}
                    Ok(false) => {
                        alerter!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        alerter!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            manager.delete_snapshot(vm, &snapshot)?;
            if json_out {
                print_json(&json!({ "snapshot": snapshot, "deleted": true }));
            } else {
                dire!("Instantané « {snapshot} » supprimé.");
                let native = manager
                    .get(vm)
                    .is_ok_and(|i| i.config.backend == fv_config::BackendKind::Native);
                if native {
                    dire!("(clone APFS du disque supprimé : sa place est rendue.)");
                } else {
                    dire!(
                        "(qcow2 ne rend pas toujours la place disque tout de suite : elle est \
                         réutilisée par le disque.)"
                    );
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "oui"
    } else {
        "non"
    }
}

/// Ligne de résumé dans `fvctl status`.
fn print_secure_boot_line(r: &fv_core::SecureBootReport, native: bool) {
    let fw = if native {
        // Le moteur natif (fv-vmm) ne démarre que le firmware Ferrovisor.
        "Ferrovisor (moteur natif fv-vmm)".to_string()
    } else if r.ferrovisor_firmware {
        format!(
            "Ferrovisor{}",
            r.firmware_version
                .as_ref()
                .map(|v| format!(" ({v})"))
                .unwrap_or_default()
        )
    } else {
        "EDK2 de Homebrew".to_string()
    };
    let sb = if r.effective {
        "actif"
    } else if r.configured {
        "configuré mais non effectif"
    } else {
        "inactif"
    };
    dire!("Firmware : {fw} ; Secure Boot : {sb}");
    for n in &r.notes {
        println!("           ! {}", fv_i18n::tr(n.clone()));
    }
}

fn print_secure_boot_report(r: &fv_core::SecureBootReport) {
    print_secure_boot_line(r, false);
    dire!(
        "Firmware Ferrovisor construit : {}",
        yes_no(r.firmware_available)
    );
    if let Some(v) = &r.vars {
        dire!(
            "Variables UEFI : PK enrôlée : {} ; Secure Boot actif dans les variables : {} ; \
             révocations (dbx) : {}",
            yes_no(v.pk_enrolled),
            yes_no(v.active),
            v.dbx_entries
        );
        for (label, list) in [("PK", &v.pk), ("KEK", &v.kek), ("db", &v.db)] {
            for e in list {
                println!("  {label:<4} {}  {}", &e.sha256[..16], e.name);
            }
        }
    } else {
        dire!("Variables UEFI : illisibles ou absentes");
    }
}

/// VM jetable sous le VMM natif : crée, démarre, atteint le shell UEFI, mesure, supprime.
fn run_native_smoke(
    cpus: u32,
    memory: u64,
    timeout: u64,
    keep: bool,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_backend::{native, NativeBackend};
    // Dossier court : le chemin de la socket Unix est limité à 103 octets.
    let root = PathBuf::from(format!("/tmp/fv-native-{}", std::process::id()));
    // Créé ici et à nous seuls : un dossier préparé par un autre compte est refusé.
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&root)
        .map_err(|source| CoreError::Io {
            context: root.display().to_string(),
            source,
        })?;
    let manager = Manager::with_backend(root.clone(), Box::new(NativeBackend::new()));
    let name = "native-smoke";
    manager.create(CreateRequest {
        name: name.into(),
        cpus: Some(cpus),
        memory_mib: Some(memory),
        disk_gib: Some(1),
        secure_boot: fv_core::SecureBootChoice::Off,
        // Le firmware « shell » ne démarre pas avec un disque.
        no_disk: true,
        ..Default::default()
    })?;
    let info = manager.get(name)?;
    let result = (|| -> Result<native::ShellTimings, CoreError> {
        let t0 = std::time::Instant::now();
        let vm = manager.start(name)?;
        let started = t0.elapsed();
        if !json_out {
            dire!(
                "VM jetable native démarrée (fv-vmm pid {}) en {:.2} s.",
                vm.engine_pid,
                started.as_secs_f64()
            );
        }
        let bundle = fv_config::VmBundle::at(&info.path);
        let timings = native::wait_for_shell(&bundle, Duration::from_secs(timeout))?;
        Ok(native::ShellTimings {
            bds: timings.bds + started,
            shell: timings.shell + started,
        })
    })();
    let _ = manager.stop(name, false);
    let log = fv_backend::native::strip_vt100(
        &std::fs::read(info.path.join("logs/serial.log")).unwrap_or_default(),
    );
    if !keep {
        let _ = std::fs::remove_dir_all(&root);
    }
    match result {
        Ok(t) => {
            if json_out {
                print_json(&json!({
                    "backend": "native",
                    "bds_seconds": t.bds.as_secs_f64(),
                    "shell_seconds": t.shell.as_secs_f64(),
                    "cpus": cpus,
                    "memory_mib": memory,
                }));
            } else {
                dire!(
                    "Invite BDS à {:.2} s, shell UEFI (Shell>) à {:.2} s après le lancement.",
                    t.bds.as_secs_f64(),
                    t.shell.as_secs_f64()
                );
                if keep {
                    dire!("VM conservée dans {}", root.display());
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            let tail: String = log
                .chars()
                .rev()
                .take(600)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            alerter!("Fin de la console série :");
            eprintln!("{tail}");
            Err(e)
        }
    }
}

fn run_keys(command: KeysCommand, json_out: bool) -> Result<ExitCode, CoreError> {
    use fv_secureboot::{keys, ms};
    let sb = |e: fv_secureboot::SbError| CoreError::SecureBoot(e.to_string());
    let dir = keys::keys_dir();
    match command {
        KeysCommand::Init => {
            let created = keys::ensure_all(&dir).map_err(sb)?;
            let offline = std::env::var_os("FV_SB_OFFLINE_DIR").map(std::path::PathBuf::from);
            ms::load_all(&ms::cache_dir(), offline.as_deref()).map_err(sb)?;
            if json_out {
                print_json(&json!({ "dir": dir, "created": created, "microsoft": "vérifiés" }));
            } else {
                dire!("Dossier des clés : {} (droits 0700)", dir.display());
                if created.is_empty() {
                    dire!("Clés Ferrovisor : déjà présentes (inchangées).");
                } else {
                    dire!("Clés Ferrovisor créées : {}.", created.join(", "));
                }
                dire!(
                    "Certificats et révocations Microsoft : {} objets vérifiés par SHA-256.",
                    ms::OBJECTS.len()
                );
            }
        }
        KeysCommand::Status => {
            let mut items = Vec::new();
            for spec in keys::ALL {
                let der = std::fs::read(spec.cert_path(&dir)).ok();
                items.push(json!({
                    "id": spec.id,
                    "name": spec.common_name,
                    "present": der.is_some() && spec.key_path(&dir).exists(),
                    "sha256": der.as_deref().map(ms::sha256_of),
                }));
            }
            let msn: Vec<_> = ms::OBJECTS
                .iter()
                .map(|o| {
                    let ok = std::fs::read(ms::cache_dir().join(o.file))
                        .map(|b| ms::verify(o, &b).is_ok())
                        .unwrap_or(false);
                    json!({ "name": o.name, "sha256": o.sha256, "cached_and_verified": ok })
                })
                .collect();
            let issues = keys::audit_permissions(&dir);
            if json_out {
                print_json(
                    &json!({ "dir": dir, "keys": items, "microsoft": msn, "permission_issues": issues }),
                );
            } else {
                dire!("Dossier des clés : {}", dir.display());
                for i in &items {
                    println!(
                        "  {:<32} {}  {}",
                        i["name"].as_str().unwrap_or(""),
                        if i["present"] == true {
                            t!("présente")
                        } else {
                            t!("ABSENTE ")
                        },
                        i["sha256"].as_str().map(|s| &s[..16]).unwrap_or("")
                    );
                }
                for m in &msn {
                    println!(
                        "  {:<66} {}",
                        m["name"].as_str().unwrap_or(""),
                        if m["cached_and_verified"] == true {
                            t!("vérifié")
                        } else {
                            t!("à télécharger (fvctl keys init)")
                        }
                    );
                }
                for p in &issues {
                    dire!("  ! droits : {p}");
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run(cli: Cli) -> Result<ExitCode, CoreError> {
    let json_out = cli.json;
    // Le diagnostic doit fonctionner même si le dossier des VM n'existe pas.
    let manager = Manager::new();
    match cli.command {
        Command::List => {
            let vms = manager.list()?;
            if json_out {
                print_json(&json!(vms.iter().map(vm_json).collect::<Vec<_>>()));
            } else if vms.is_empty() {
                dire!("Aucune VM.");
            } else {
                println!(
                    "{:<24} {:<14} {:<9} {:>5} {:>9} {:>8}",
                    t!("NOM"),
                    t!("ÉTAT"),
                    t!("MOTEUR"),
                    "VCPU",
                    t!("MÉMOIRE"),
                    t!("DISQUE")
                );
                let vms_legacy: Vec<String> = vms
                    .iter()
                    .filter(|v| v.config.backend == fv_config::BackendKind::Qemu)
                    .map(|v| v.config.name.clone())
                    .collect();
                for v in vms {
                    println!(
                        "{:<24} {:<14} {:<9} {:>5} {:>6} {} {:>5} {}",
                        v.config.name,
                        if v.config.template {
                            t!("modèle")
                        } else if v.suspended {
                            t!("suspendue")
                        } else if v.paused {
                            t!("en pause")
                        } else {
                            fv_i18n::tr(v.state.to_string())
                        },
                        match v.config.backend {
                            fv_config::BackendKind::Native => t!("natif"),
                            fv_config::BackendKind::Qemu => t!("ancien moteur"),
                        },
                        v.config.cpus,
                        v.config.memory_mib,
                        t!("Mio"),
                        v.config.disk_gib,
                        t!("Gio")
                    );
                }
                let legacy: Vec<&str> = vms_legacy.iter().map(String::as_str).collect();
                if !legacy.is_empty() {
                    dire!(
                        "\n{} VM de l'ancien moteur (elles ne démarrent plus ; à convertir avec la version \
                         1.0.0-alpha.1) : {}",
                        legacy.len(),
                        legacy
                            .iter()
                            .map(|n| fv_config::convert_command(n))
                            .collect::<Vec<_>>()
                            .join(" ; ")
                    );
                }
            }
        }
        Command::Create {
            name,
            iso,
            cpus,
            memory,
            disk,
            secure_boot,
            gpu3d,
            unattended,
            os,
            image,
            cloud,
            distro_version,
            distro,
            desktop,
            no_autologin,
            locale,
            timezone,
            keyboard,
            no_regional,
            user,
            password_stdin,
            password_file,
        } => {
            let linux = match os.as_str() {
                "windows" | "win" => {
                    if image.is_some()
                        || cloud
                        || user.is_some()
                        || password_stdin
                        || password_file.is_some()
                        || desktop != "none"
                    {
                        return Err(CoreError::BackendChoice(
                            "--image, --user, --desktop et --password-* ne concernent que --os linux"
                                .into(),
                        ));
                    }
                    None
                }
                "linux" => {
                    let distro = fv_config::LinuxDistro::parse(&distro).ok_or_else(|| {
                        CoreError::BackendChoice(format!(
                            "distribution inconnue : « {distro} » (ubuntu, debian, fedora, kali, \
                             alpine, other)"
                        ))
                    })?;
                    let desktop = match desktop.as_str() {
                        "none" | "aucun" => fv_config::LinuxDesktop::None,
                        "default" | "defaut" | "défaut" => distro.default_desktop(),
                        "gnome" => fv_config::LinuxDesktop::Gnome,
                        "xfce" => fv_config::LinuxDesktop::Xfce,
                        other => {
                            return Err(CoreError::BackendChoice(format!(
                                "valeur inconnue pour --desktop : « {other} » (none, default, \
                                 gnome ou xfce)"
                            )))
                        }
                    };
                    let password = if password_stdin {
                        let mut s = String::new();
                        std::io::stdin()
                            .read_line(&mut s)
                            .map_err(|e| CoreError::Io {
                                context: "lecture du mot de passe".into(),
                                source: e,
                            })?;
                        Some(s.trim_end_matches(['\n', '\r']).to_string())
                    } else if let Some(f) = password_file {
                        let s = std::fs::read_to_string(&f).map_err(|e| CoreError::Io {
                            context: format!("lecture de {}", f.display()),
                            source: e,
                        })?;
                        Some(s.lines().next().unwrap_or("").to_string())
                    } else {
                        None
                    };
                    let catalog = if cloud {
                        Some(images::prepare_cloud(
                            &manager,
                            distro,
                            distro_version.as_deref(),
                            user.as_deref(),
                            password.as_deref(),
                            json_out,
                        )?)
                    } else {
                        None
                    };
                    Some(fv_core::LinuxCreate {
                        distro,
                        catalog,
                        image,
                        username: user,
                        password: password.map(fv_core::Secret::new),
                        desktop,
                        no_autologin,
                        regional: if no_regional {
                            None
                        } else {
                            Some(
                                fv_core::regional::choose(
                                    locale.as_deref(),
                                    timezone.as_deref(),
                                    keyboard.as_deref(),
                                )
                                .map_err(CoreError::BackendChoice)?,
                            )
                        },
                    })
                }
                other => {
                    return Err(CoreError::BackendChoice(format!(
                        "valeur inconnue pour --os : « {other} » (windows ou linux)"
                    )))
                }
            };
            let secure_boot = match secure_boot.as_str() {
                "auto" => fv_core::SecureBootChoice::Auto,
                "on" => fv_core::SecureBootChoice::On,
                "off" => fv_core::SecureBootChoice::Off,
                other => {
                    return Err(CoreError::SecureBoot(format!(
                        "valeur inconnue pour --secure-boot : « {other} » (auto, on ou off)"
                    )))
                }
            };
            let gpu3d = match gpu3d.as_str() {
                "auto" => linux.is_none() && fv_core::gpu3d::default_on(),
                "off" => false,
                "on" if linux.is_some() => {
                    return Err(CoreError::Gpu3d(
                        "--gpu3d on ne concerne que Windows ; Linux : fvctl gpu <vm> virgl".into(),
                    ))
                }
                "on" if fv_core::gpu3d::default_on() => true,
                "on" => {
                    return Err(CoreError::Gpu3d(
                        fv_core::gpu3d::host_problem().unwrap_or_else(|| {
                            "le pilote 3D trouvé n'est pas signé par Microsoft".into()
                        }),
                    ))
                }
                other => {
                    return Err(CoreError::Gpu3d(format!(
                        "valeur inconnue pour --gpu3d : « {other} » (auto, on ou off)"
                    )))
                }
            };
            let request = CreateRequest {
                gpu3d,
                name,
                iso,
                cpus,
                memory_mib: memory,
                disk_gib: disk,
                secure_boot,
                unattended,
                linux,
                ..Default::default()
            };
            let mut info = manager.create(request)?;
            if unattended && info.config.is_windows() {
                // L'agent et les pilotes viennent du média des outils, branché dès le premier
                // démarrage (virtio-win : cache de données, voir `fvctl tools fetch`).
                info = manager.attach_tools(&info.config.name, None)?;
            }
            if json_out {
                print_json(&vm_json(&info));
            } else {
                dire!("VM « {} » créée.", info.config.name);
                print_vm(&info);
            }
        }
        Command::Start {
            name,
            dry_run,
            no_autokey,
            no_wait,
            yes,
        } => {
            let opts = StartOptions::default();
            if !yes && !dry_run && manager.start_erases_disk(&name)? {
                let question =
                    format!("Effacer le disque de « {name} » et recommencer l'installation ?");
                if let Some(code) = declined(&question) {
                    return Ok(code);
                }
            }
            if dry_run {
                let lines = manager.start_dry_run(&name, &opts)?;
                if json_out {
                    print_json(&json!({ "dry_run": true, "commands": lines }));
                } else {
                    for l in lines {
                        println!("{l}");
                    }
                }
            } else if manager.install_phase(&name)? == fv_core::InstallPhase::Installing {
                // L'installation automatique tourne déjà (un autre `fvctl start` interrompu, ou
                // l'app) : on reprend sa surveillance au lieu de refuser.
                alerter!(
                    "VM « {name} » : installation automatique déjà en cours, reprise de la \
                     surveillance."
                );
                if !no_wait {
                    watch_install(&manager, &name, json_out)?;
                }
            } else {
                if manager.install_phase(&name)? == fv_core::InstallPhase::Finalizing {
                    alerter!(
                        "L'installation de « {name} » est terminée mais n'a pas été finalisée : \
                         éjection de l'ISO, de l'autounattend et des outils avant le démarrage."
                    );
                }
                let r = manager.start_with(&name, &opts)?;
                if json_out {
                    print_json(&json!({ "name": name, "running": r }));
                } else {
                    dire!("VM « {name} » démarrée (fv-vmm pid {}).", r.engine_pid);
                }
                if !no_autokey && manager.needs_autokey(&name)? {
                    // 12 s couvrent l'invite « Press any key to boot from CD » (qui apparaît
                    // dans les premières secondes) sans atteindre l'interface de l'installateur,
                    // où des appuis sur Espace actionneraient des boutons.
                    alerter!(
                        "Installateur détecté : appui automatique sur une touche pendant 12 s \
                         (« Press any key to boot from CD »)..."
                    );
                    manager.autokey(&name, Duration::from_secs(12), Duration::from_millis(500))?;
                }
                if !no_wait && manager.install_phase(&name)? == fv_core::InstallPhase::Installing {
                    watch_install(&manager, &name, json_out)?;
                }
                if !no_wait && gpu3d_armed(&manager, &name)? {
                    watch_gpu3d(&manager, &name, json_out)?;
                }
            }
        }
        Command::Stop { name, force } => {
            let via = if force {
                manager.stop(&name, false)?;
                None
            } else {
                // Par l'agent invité s'il répond, sinon extinction ACPI.
                Some(manager.stop_via_agent(&name, Duration::from_secs(60))?)
            };
            let how = match via {
                Some(fv_core::StopMethod::Agent) => "agent",
                Some(fv_core::StopMethod::Acpi) => "acpi",
                None => "forcé",
            };
            if json_out {
                print_json(&json!({ "name": name, "state": "stopped", "method": how }));
            } else {
                dire!("VM « {name} » arrêtée (méthode : {how}).");
            }
        }
        Command::Status { name } => {
            let info = manager.get(&name)?;
            let sb = manager.secure_boot_report(&name)?;
            let nics = manager.vm_nics(&name)?;
            if json_out {
                let mut v = vm_json(&info);
                v["secure_boot"] = serde_json::to_value(&sb).unwrap_or_default();
                v["network_mode"] = json!(if nics.is_empty() { "user" } else { "netd" });
                v["nics"] = nics_json(&nics);
                print_json(&v);
            } else {
                print_vm(&info);
                print_secure_boot_line(&sb, info.config.backend == fv_config::BackendKind::Native);
                print_nics(
                    &nics,
                    matches!(
                        info.state,
                        fv_backend::VmState::Running | fv_backend::VmState::Starting
                    ),
                );
            }
        }
        Command::Images { command } => return images::run(&manager, command, json_out),
        Command::Serial { name, lines, plain } => {
            let info = manager.get(&name)?;
            let raw = std::fs::read(info.path.join("logs/serial.log")).unwrap_or_default();
            let text = if plain {
                fv_backend::native::strip_vt100(&raw)
            } else {
                String::from_utf8_lossy(&raw).into_owned()
            };
            let all: Vec<&str> = text.lines().collect();
            let from = if lines == 0 {
                0
            } else {
                all.len().saturating_sub(lines)
            };
            for l in &all[from..] {
                println!("{l}");
            }
        }
        Command::Network { command } => return run_network(&manager, command, json_out),
        Command::NetHelper { command } => return run_net_helper(command, json_out),
        Command::Tunnel { command } => return run_tunnel(&manager, command, json_out),
        Command::Capture { command } => return run_capture(&manager, command, json_out),
        Command::Firewall { vm, nic, command } => {
            return run_firewall(&manager, &vm, nic_index(nic), command, json_out)
        }
        Command::VmNic { vm, command } => {
            match command {
                NicCommand::List => {}
                NicCommand::Add { network } => {
                    let n = manager.vm_nic_add(&vm, &network)?;
                    if !json_out {
                        dire!(
                            "Carte {} ajoutée à « {vm} » : réseau {}, MAC {}.",
                            n.index + 1,
                            n.network,
                            n.mac
                        );
                    }
                }
                NicCommand::Remove { n } => {
                    manager.vm_nic_remove(&vm, nic_index(n))?;
                    if !json_out {
                        dire!("Carte {} retirée de « {vm} ».", nic_index(n) + 1);
                    }
                }
                NicCommand::Set { n, network } => {
                    manager.vm_nic_set(&vm, nic_index(n), &network)?;
                    if !json_out {
                        dire!(
                            "Carte {} de « {vm} » branchée sur « {network} ».",
                            nic_index(n) + 1
                        );
                    }
                }
            }
            let nics = manager.vm_nics(&vm)?;
            if json_out {
                print_json(&nics_json(&nics));
            } else {
                let running = manager.get(&vm).is_ok_and(|i| {
                    matches!(
                        i.state,
                        fv_backend::VmState::Running | fv_backend::VmState::Starting
                    )
                });
                print_nics(&nics, running);
            }
        }
        Command::Firmware { vm, command } => {
            let FirmwareCommand::SecureBoot { action } = command;
            match action.as_str() {
                "on" | "off" => {
                    let on = action == "on";
                    manager.set_secure_boot(&vm, on)?;
                    let rep = manager.secure_boot_report(&vm)?;
                    if json_out {
                        print_json(&serde_json::to_value(&rep).unwrap_or_default());
                    } else {
                        dire!(
                            "Secure Boot de « {vm} » : {}",
                            if on { "activé" } else { "désactivé" }
                        );
                        print_secure_boot_report(&rep);
                    }
                }
                "status" => {
                    let rep = manager.secure_boot_report(&vm)?;
                    if json_out {
                        print_json(&serde_json::to_value(&rep).unwrap_or_default());
                    } else {
                        print_secure_boot_report(&rep);
                    }
                }
                other => {
                    return Err(CoreError::SecureBoot(format!(
                        "action inconnue : « {other} » (on, off ou status)"
                    )))
                }
            }
        }
        Command::Keys { command } => return run_keys(command, json_out),
        Command::NativeSmoke {
            cpus,
            memory,
            timeout,
            keep,
        } => return run_native_smoke(cpus, memory, timeout, keep, json_out),
        Command::Eject { name } => {
            let info = manager.eject(&name)?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                dire!("ISO d'installation et média unattend retirés de « {name} ».");
            }
        }
        Command::Pause { name } => {
            manager.pause(&name)?;
            if json_out {
                print_json(&vm_json(&manager.get(&name)?));
            } else {
                dire!("« {name} » est en pause.");
            }
        }
        Command::Resume { name } => {
            if manager.get(&name)?.suspended {
                manager.start(&name)?;
            } else {
                manager.unpause(&name)?;
            }
            if json_out {
                print_json(&vm_json(&manager.get(&name)?));
            } else {
                dire!("« {name} » a repris.");
            }
        }
        Command::Suspend { name, discard } => {
            if discard {
                manager.discard_suspended(&name)?;
            } else {
                manager.suspend(&name, &|_| {})?;
            }
            if json_out {
                print_json(&vm_json(&manager.get(&name)?));
            } else if discard {
                dire!("État suspendu de « {name} » abandonné : elle démarrera normalement.");
            } else {
                dire!("« {name} » est suspendue : `fvctl start {name}` la reprend.");
            }
        }
        Command::Hardware {
            name,
            cpus,
            memory,
            disk,
        } => {
            let info = manager.update_hardware(
                &name,
                &fv_core::HardwareUpdate {
                    cpus,
                    memory_mib: memory,
                    disk_gib: disk,
                },
            )?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                let c = &info.config;
                dire!(
                    "« {name} » : {} vCPU, {} Mio de mémoire, disque de {} Gio",
                    c.cpus,
                    c.memory_mib,
                    c.disk_gib
                );
                match &info.disk_grow {
                    fv_core::GrowState::None => {}
                    fv_core::GrowState::Pending => {
                        dire!("La partition du système sera étendue au prochain démarrage.")
                    }
                    fv_core::GrowState::Failed(reason) => {
                        dire!("Partition du système non étendue : {}", fv_i18n::tr(reason))
                    }
                }
            }
        }
        Command::Diagnostic { file } => match file {
            None => print!("{}", manager.diagnostic()),
            Some(f) => {
                manager.export_diagnostic(&f)?;
                dire!(
                    "Rapport écrit : {}. Relisez-le avant de le publier.",
                    f.display()
                );
            }
        },
        Command::Update { download } => {
            let found = fv_catalog::release::check(env!("CARGO_PKG_VERSION"))?;
            let file = match (&found, download) {
                (Some(r), true) => {
                    let last = std::cell::Cell::new(-1);
                    let progress = |p: &fv_catalog::Progress| {
                        let pc = (p.fraction().unwrap_or(0.0) * 10.0) as i32;
                        if !json_out && p.phase == fv_catalog::Phase::Downloading && pc > last.get()
                        {
                            last.set(pc);
                            eprintln!("{} %", pc * 10);
                        }
                    };
                    Some(manager.fetch_update(
                        r,
                        &fv_catalog::FetchOptions {
                            progress: &progress,
                            cancel: &std::sync::atomic::AtomicBool::new(false),
                            test_base: None,
                        },
                    )?)
                }
                _ => None,
            };
            if json_out {
                print_json(&serde_json::json!({
                    "installed": env!("CARGO_PKG_VERSION"),
                    "available": found.as_ref().map(|r| &r.version),
                    "url": found.as_ref().map(|r| &r.url),
                    "file": file,
                }));
            } else if let Some(r) = &found {
                dire!("Ferrovisor {} est disponible : {}", r.version, r.url);
                if let Some(f) = &file {
                    dire!("Image vérifiée : {}", f.display());
                }
            } else {
                dire!("Ferrovisor {} est à jour.", env!("CARGO_PKG_VERSION"));
            }
        }
        Command::LoginStart { name, state } => {
            let info = match state.as_deref() {
                None => manager.get(&name)?,
                Some(s) => manager.set_start_at_login(&name, s == "on")?,
            };
            let on = info.config.start_at_login;
            if json_out {
                print_json(&serde_json::json!({ "name": name, "start_at_login": on }));
            } else if on {
                dire!("« {name} » démarre à l'ouverture de session, si Ferrovisor s'ouvre aussi.");
            } else {
                dire!("« {name} » ne démarre pas à l'ouverture de session.");
            }
        }
        Command::Template { vm, state } => {
            let info = match state.as_deref() {
                None => manager.get(&vm)?,
                Some(s) => manager.set_template(&vm, s == "on")?,
            };
            let on = info.config.template;
            if json_out {
                print_json(&serde_json::json!({ "name": vm, "template": on }));
            } else if on {
                dire!("« {vm} » est un modèle : créez des VM avec `fvctl clone {vm} <nom>`.");
            } else {
                dire!("« {vm} » est une VM ordinaire.");
            }
        }
        Command::Audio { name, state } => {
            let info = match state.as_deref() {
                None => manager.get(&name)?,
                Some(s) => manager.set_audio(&name, s == "on")?,
            };
            let on = info.config.audio;
            if json_out {
                print_json(&serde_json::json!({ "name": name, "audio": on }));
            } else {
                dire!("Son de « {name} » : {}", if on { "actif" } else { "coupé" });
            }
        }
        Command::Usb(c) => usb(&manager, c, json_out)?,
        Command::Nested { name, state } => {
            let info = match state.as_deref() {
                None => manager.get(&name)?,
                Some(s) => manager.set_nested(&name, s == "on")?,
            };
            let on = info.config.nested;
            if json_out {
                print_json(&serde_json::json!({ "name": name, "nested": on }));
            } else {
                let shown = if on { "active" } else { "coupée" };
                dire!("Virtualisation imbriquée de « {name} » : {shown}");
            }
        }
        Command::Microphone { name, state } => {
            let info = match state.as_deref() {
                None => manager.get(&name)?,
                Some(s) => manager.set_mic(&name, s == "on")?,
            };
            let on = info.config.mic;
            if json_out {
                print_json(&serde_json::json!({ "name": name, "microphone": on }));
            } else {
                dire!(
                    "Micro de « {name} » : {}",
                    if on { "actif" } else { "coupé" }
                );
            }
        }
        Command::Gpu {
            name,
            mode,
            auto_driver,
            restore_secure_boot,
        } => {
            if mode.as_deref() == Some("retry") {
                manager.retry_3d(&name)?;
                watch_gpu3d(&manager, &name, json_out)?;
                return Ok(ExitCode::SUCCESS);
            }
            if mode.as_deref() == Some("resume") {
                if !gpu3d_armed(&manager, &name)? {
                    return Err(CoreError::Gpu3d(format!(
                        "aucune opération 3D en attente pour « {name} » (fvctl gpu {name})"
                    )));
                }
                watch_gpu3d(&manager, &name, json_out)?;
                return Ok(ExitCode::SUCCESS);
            }
            let gpu = match mode.as_deref() {
                None => manager.get(&name)?.config.display.gpu,
                Some(m) => {
                    let Some(g) = fv_core::GpuMode::parse(m) else {
                        return Err(CoreError::Snapshot(format!(
                            "mode GPU inconnu : « {m} » (virtio, virgl ou resume)"
                        )));
                    };
                    if auto_driver {
                        gpu_auto_driver(&manager, &name, g, restore_secure_boot, json_out)?;
                        return Ok(ExitCode::SUCCESS);
                    }
                    manager.set_display_gpu(&name, g)?;
                    if g == fv_core::GpuMode::Virgl && fv_backend::host3d::prefix_3d().is_none() {
                        alerter!(
                            "Attention : pile 3D introuvable ({}) : la VM ne démarrera pas en 3D.",
                            fv_backend::host3d::HINT_3D_STACK
                        );
                    }
                    g
                }
            };
            let label = match gpu {
                fv_core::GpuMode::Virtio => "virtio",
                fv_core::GpuMode::Virgl => "virgl",
            };
            let info = manager.get(&name)?;
            let d = &info.config.display;
            if json_out {
                print_json(&json!({
                    "name": name, "gpu": label, "driver_installed": d.gpu_driver_installed,
                    "gpu3d_phase": info.gpu3d, "gpu3d_error": d.gpu_driver_error,
                    "restore_secure_boot": d.restore_secure_boot,
                }));
            } else {
                dire!("GPU de « {name} » : {label} (effet au prochain démarrage)");
                print_gpu3d_state(&info);
            }
        }
        Command::Display {
            name,
            mode,
            resolution,
            retina,
            scale,
            no_apply,
        } => {
            return run_display(
                &manager, &name, mode, resolution, retina, scale, no_apply, json_out,
            )
        }
        Command::Screenshot { name, file } => {
            let abs = std::path::absolute(&file).map_err(|e| CoreError::Io {
                context: format!("chemin {}", file.display()),
                source: e,
            })?;
            manager.screenshot(&name, &abs)?;
            if json_out {
                print_json(&json!({ "name": name, "file": abs }));
            } else {
                dire!("Capture enregistrée : {}", abs.display());
            }
        }
        Command::SendKey { name, keys } => {
            manager.send_keys(&name, &keys)?;
            if json_out {
                print_json(&json!({ "name": name, "keys": keys }));
            } else {
                dire!("Touches envoyées : {}", keys.join(" + "));
            }
        }
        Command::Delete { name, yes } => {
            manager.get(&name)?;
            if !yes {
                match confirm(&name) {
                    Ok(true) => {}
                    Ok(false) => {
                        alerter!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        alerter!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            manager.delete(&name)?;
            if json_out {
                print_json(&json!({ "name": name, "deleted": true }));
            } else {
                dire!("VM « {name} » supprimée.");
            }
        }
        Command::Tools { command } => match command {
            ToolsCommand::Fetch { from } => {
                let iso = manager.fetch_tools(from.as_deref())?;
                if json_out {
                    print_json(&json!({ "virtio_win_iso": iso }));
                } else {
                    dire!("ISO virtio-win en cache : {}", iso.display());
                }
            }
            ToolsCommand::Attach { vm, from } => {
                if !json_out && !manager.get(&vm)?.config.is_linux() {
                    alerter!("Préparation du média (le premier téléchargement pèse ~880 Mo)...");
                }
                let info = manager.attach_tools(&vm, from)?;
                if json_out {
                    print_json(&vm_json(&info));
                } else if info.config.is_linux() {
                    dire!(
                        "Média FVTOOLS-LINUX attaché à « {vm} » (pris en compte au prochain \
                         démarrage de la VM)."
                    );
                    dire!(
                        "Dans la VM, en root : mount -o ro /dev/disk/by-label/FVTOOLS-LINUX /mnt \
                         && /mnt/fv-agent install ; umount /mnt"
                    );
                } else {
                    let how = if info.state == fv_backend::VmState::Running {
                        "branché à chaud"
                    } else {
                        "pris en compte au prochain démarrage"
                    };
                    dire!("Média des outils attaché à « {vm} » ({how}).");
                    dire!("Dans Windows, ouvrez le lecteur FV_TOOLS et lancez Installer.cmd.");
                }
            }
            ToolsCommand::Detach { vm } => {
                let info = manager.detach_tools(&vm)?;
                if json_out {
                    print_json(&vm_json(&info));
                } else {
                    dire!("Média des outils retiré de « {vm} ».");
                }
            }
            ToolsCommand::Status => {
                let st = manager.tools_status();
                let attached: Vec<String> = manager
                    .list()?
                    .into_iter()
                    .filter(|v| v.config.tools_media)
                    .map(|v| v.config.name)
                    .collect();
                if json_out {
                    print_json(&json!({ "status": st, "attached_to": attached }));
                } else {
                    let yn = |b: bool| if b { "oui" } else { "non" };
                    dire!(
                        "virtio-win {} en cache : {} ({})",
                        st.virtio_win_version,
                        yn(st.virtio_win_cached),
                        st.virtio_win_iso.display()
                    );
                    dire!(
                        "Média des outils construit : {} ({}, générateur v{})",
                        yn(st.tools_iso_built),
                        st.tools_iso.display(),
                        st.generator_version
                    );
                    if attached.is_empty() {
                        dire!("Attaché à : aucune VM");
                    } else {
                        dire!("Attaché à : {}", attached.join(", "));
                    }
                }
            }
        },
        Command::Snapshot { vm, command } => return run_snapshot(&manager, &vm, command, json_out),
        Command::Screens { vm, count } => {
            let info = match count {
                Some(n) => manager.set_extra_screens(&vm, n - 1)?,
                None => manager.get(&vm)?,
            };
            let count = info.config.extra_screens + 1;
            if json_out {
                print_json(&json!({ "name": vm, "screens": count }));
            } else {
                dire!("Écrans de « {vm} » : {count}");
            }
        }
        Command::Export { vm, file } => {
            let file = file
                .unwrap_or_else(|| PathBuf::from(format!("{vm}.{}", fv_core::EXPORT_EXTENSION)));
            if file.exists() {
                alerter!("{} existe déjà", file.display());
                return Ok(ExitCode::from(1));
            }
            let size = manager.export_vm(&vm, &file, &progress_printer(json_out))?;
            if json_out {
                print_json(&json!({ "path": file, "bytes": size }));
            } else {
                dire!(
                    "VM « {vm} » exportée : {} ({})",
                    file.display(),
                    human_bytes(size)
                );
            }
        }
        Command::Import { file, name } => {
            let name = match name {
                Some(n) => n,
                None => manager.free_name(&fv_core::inspect_export(&file)?.name),
            };
            let info = manager.import_vm(&file, &name, &progress_printer(json_out))?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                dire!("VM « {name} » importée.");
            }
        }
        Command::Clone {
            vm,
            new_name,
            keep_snapshots,
            fresh_tpm,
            snapshot,
            template,
        } => {
            let progress = progress_printer(json_out);
            let info = manager.clone_vm(
                &vm,
                &new_name,
                fv_core::CloneOptions {
                    keep_snapshots,
                    fresh_tpm,
                    snapshot,
                    template,
                },
                &progress,
            )?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                dire!("VM « {vm} » clonée sous « {new_name} ».");
                if info.config.is_linux() {
                    let b = fv_config::VmBundle::at(&info.path);
                    match fv_config::CloneIdentityRequest::read(&b.clone_identity_request()) {
                        Some(r) => {
                            dire!(
                                "Au premier démarrage, le clone prend le nom d'hôte « {} », un \
                                 nouvel identifiant machine{} ; le compte et son mot de passe sont \
                                 ceux de l'original.",
                                r.hostname,
                                if r.ssh_keys || b.cidata_iso().is_file() {
                                    " et de nouvelles clés SSH"
                                } else {
                                    ""
                                }
                            );
                            dire!(
                                "(appliqué par l'agent invité : sans agent, ou avec un agent \
                                 ancien, mettez-le à jour avec `fvctl agent {new_name} update`)"
                            );
                        }
                        None => dire!(
                            "Le clone garde le nom de machine et l'identifiant machine de \
                             l'original : changez-les si les deux VM se côtoient sur un même réseau."
                        ),
                    }
                } else {
                    let b = fv_config::VmBundle::at(&info.path);
                    if let Some(r) =
                        fv_config::CloneIdentityRequest::read(&b.clone_identity_request())
                    {
                        dire!(
                            "Windows s'appellera « {} » après le premier redémarrage du clone. Son \
                             identifiant (SID) reste celui de l'original : à éviter si les deux VM \
                             rejoignent un même domaine.",
                            r.hostname
                        );
                    }
                }
                if fresh_tpm {
                    dire!(
                        "TPM réinitialisé : si BitLocker est actif, Windows demandera la clé de \
                         récupération au premier démarrage."
                    );
                }
            }
        }
        Command::Cidata { vm, command } => {
            let st = manager.cidata_status(&vm)?;
            match command {
                CidataCommand::Status => {
                    if json_out {
                        print_json(
                            &json!({"attached": st.attached, "finished": st.finished, "running": st.running}),
                        );
                    } else if !st.attached {
                        dire!("Aucun média cidata : première configuration terminée et média détaché.");
                    } else if st.finished {
                        dire!("Média cidata présent ; première configuration terminée : il sera détaché à l'arrêt ou au prochain démarrage.");
                    } else {
                        dire!("Média cidata présent ; première configuration non terminée (ou non signalée par l'agent) : il est conservé.");
                    }
                }
                CidataCommand::Detach { force } => {
                    let detached = manager.finish_cidata(&vm, force)?;
                    if json_out {
                        print_json(&json!({ "name": vm, "detached": detached }));
                        return Ok(ExitCode::from(u8::from(!detached && st.attached)));
                    }
                    if detached {
                        dire!("Média cidata détaché et supprimé.");
                    } else if !st.attached {
                        dire!("Rien à faire : pas de média cidata.");
                    } else {
                        alerter!("Média conservé : la première configuration n'est pas signalée comme terminée (--force pour passer outre, après vérification).");
                        return Ok(ExitCode::from(1));
                    }
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        Command::IsoInfo { iso } => {
            let i = fv_core::inspect_iso(&iso).map_err(|e| CoreError::InvalidIso {
                path: iso.clone(),
                reason: e.to_string(),
            })?;
            if json_out {
                print_json(&json!({
                    "label": i.label, "description": i.description,
                    "installer": i.installer.map(|x| x.key()),
                    "arch": match i.arch {
                        fv_core::IsoArch::Aarch64 => "aarch64",
                        fv_core::IsoArch::X86_64 => "x86_64",
                        fv_core::IsoArch::Unknown => "inconnue",
                    },
                    "kernel": i.kernel, "initrd": i.initrd,
                    "supported": i.supported(), "blockers": i.blockers,
                    "message": i.message(),
                }));
            } else {
                dire!("{}", i.message());
                if let (Some(k), Some(r)) = (&i.kernel, &i.initrd) {
                    dire!("Noyau    : {k}\nInitrd   : {r}");
                }
            }
            return Ok(if i.supported() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            });
        }
        Command::Install { vm, command } => return run_install(&manager, &vm, command, json_out),
        Command::Share { vm, command } => return run_share(&manager, &vm, command, json_out),
        Command::Agent { vm, command } => return run_agent(&manager, &vm, command, json_out),
        Command::Doctor => {
            let checks = manager.doctor();
            let all_ok = checks.iter().all(|c| c.ok);
            if json_out {
                print_json(&json!({ "ok": all_ok, "checks": checks }));
            } else {
                for c in &checks {
                    // Traduits avant la mise en colonnes : complétés d'espaces, ils ne seraient plus reconnus.
                    let name = fv_i18n::tr(c.name.clone());
                    let hint = fv_i18n::tr(c.hint.clone().unwrap_or_default());
                    match (&c.path, c.ok) {
                        (Some(p), true) => println!("[ok]       {name:<24} {}", p.display()),
                        (None, true) if c.name.starts_with("VM de l'ancien moteur") => {
                            println!("{}{name:<24} {hint}", t!("[ancien moteur] "))
                        }
                        (None, true) => println!("{}{name:<24} {hint}", t!("[absent]   ")),
                        _ => println!("{}{name:<24} {hint}", t!("[manquant] ")),
                    }
                }
                if all_ok {
                    dire!("Tout est en ordre.");
                } else {
                    dire!("Des éléments manquent : corrigez-les avant de démarrer une VM.");
                    // Même règle que le bandeau « Outils manquants » de l'app (étape 19h).
                    let missing: Vec<&str> = checks
                        .iter()
                        .filter(|c| !c.ok)
                        .map(|c| c.name.as_str())
                        .collect();
                    let command = fv_backend::missing_tools_command(&missing);
                    if !command.is_empty() {
                        dire!("Commande suggérée : {command}");
                    }
                }
            }
            if !all_ok {
                return Ok(ExitCode::from(1));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Lancé par un lien (`/usr/local/bin/fvctl` -> `Ferrovisor.app/Contents/MacOS/fvctl`), macOS
/// indique le chemin du lien comme exécutable courant : les composants de l'app (`fv-vmm`, firmware,
/// agents…) ne seraient pas trouvés. On se relance donc une fois avec le vrai chemin.
fn reexec_through_real_path() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("FV_FVCTL_REEXEC").is_some() {
        // Déjà relancé : on ne passe pas la variable aux programmes lancés ensuite.
        std::env::remove_var("FV_FVCTL_REEXEC");
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Ok(real) = exe.canonicalize() else {
        return;
    };
    if real == exe {
        return;
    }
    let err = std::process::Command::new(&real)
        .args(std::env::args_os().skip(1))
        .env("FV_FVCTL_REEXEC", "1")
        .exec();
    alerter!("fvctl : relance impossible ({err}), composants de l'app peut-être introuvables");
}

fn main() -> ExitCode {
    fv_i18n::set_english(langue::english_wanted());
    reexec_through_real_path();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = match localized_command()
        .try_get_matches()
        .and_then(|m| Cli::from_arg_matches(&m))
    {
        Ok(c) => c,
        Err(e) => e.exit(),
    };
    let json_out = cli.json;
    if json_out {
        // La sortie `--json` est la même dans les deux langues, textes du cœur compris.
        fv_i18n::set_english(false);
    }
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            if json_out {
                eprintln!("{}", json!({ "error": e.to_string() }));
            } else {
                alerter!("fvctl : {e}");
            }
            ExitCode::from(1)
        }
    }
}

fn usb(manager: &Manager, c: UsbCommand, json_out: bool) -> Result<(), CoreError> {
    match c {
        UsbCommand::List { name } => {
            let used = match &name {
                Some(n) => manager.usb_attached(n)?,
                None => Vec::new(),
            };
            let all = fv_usb::list();
            if json_out {
                print_json(&serde_json::json!({ "devices": all, "attached": used }));
                return Ok(());
            }
            if all.is_empty() {
                dire!("Aucun appareil USB ni manette.");
            }
            for d in all {
                let kind = match d.kind {
                    fv_usb::Kind::Gamepad => "manette",
                    fv_usb::Kind::Disk => "disque",
                    fv_usb::Kind::Direct => "appareil",
                    fv_usb::Kind::Blocked => "réservé à macOS",
                };
                let here = if used.contains(&d.id) {
                    "branché à la VM"
                } else {
                    ""
                };
                let kind = fv_i18n::tr(kind);
                let here = fv_i18n::tr(here);
                println!("{:<18} {:<32} {kind:<16} {here}", d.id, d.name);
            }
        }
        UsbCommand::Attach { name, id } => {
            manager.usb_attach(&name, &id)?;
            if json_out {
                print_json(&json!({ "name": name, "id": id, "attached": true }));
            } else {
                dire!("Appareil branché à « {name} ».");
            }
        }
        UsbCommand::Detach { name, id } => {
            manager.usb_detach(&name, &id)?;
            if json_out {
                print_json(&json!({ "name": name, "id": id, "attached": false }));
            } else {
                dire!("Appareil rendu au Mac.");
            }
        }
        UsbCommand::Ports { name, state } => {
            let info = match state.as_deref() {
                None => manager.get(&name)?,
                Some(s) => manager.set_usb_ports(&name, s == "on")?,
            };
            let on = info.config.usb_ports;
            if json_out {
                print_json(&serde_json::json!({ "name": name, "usb": on }));
            } else {
                let shown = if on { "actives" } else { "coupées" };
                dire!("Prises USB de « {name} » : {shown}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests_numerotation_cartes {
    use super::{ip_text, nic_index};
    use fv_core::network::NicInfo;

    fn nic(ip: Option<&str>) -> NicInfo {
        NicInfo {
            index: 0,
            network: "partage".into(),
            mac: "52:54:00:00:00:01".into(),
            ip: ip.map(|i| i.parse().unwrap()),
            link_down: false,
            firewall_template: None,
            firewall_rules: 0,
            shaping: Default::default(),
            egress: Default::default(),
        }
    }

    #[test]
    fn numerotation_a_partir_de_un_avec_zero_toleree() {
        // Les arguments se comptent à partir de 1 comme l'affichage ; 0 (ancien défaut) reste
        // accepté et désigne la première carte.
        assert_eq!(nic_index(1), 0);
        assert_eq!(nic_index(2), 1);
        assert_eq!(nic_index(0), 0);
    }

    #[test]
    fn adresse_en_attente() {
        assert_eq!(ip_text(&nic(Some("10.0.2.5")), true), "10.0.2.5");
        assert_eq!(ip_text(&nic(None), true), "en attente d'adresse…");
        assert_eq!(ip_text(&nic(None), false), "-");
    }
}

#[cfg(test)]
mod aide_tests {
    use super::*;

    /// Tout texte d'aide passé à la traduction a une entrée anglaise (`crates/fv-i18n/en/`).
    #[test]
    fn chaque_texte_d_aide_a_sa_traduction() {
        let seen = std::cell::RefCell::new(std::collections::BTreeSet::new());
        localized_command_with(&|s| {
            seen.borrow_mut().insert(s.to_string());
            s.to_string()
        });
        let seen = seen.into_inner();
        let catalog = fv_i18n::shipped().expect("catalogue lisible");
        assert!(seen.len() > 300, "l'arbre clap n'a pas été parcouru");
        let missing: Vec<&String> = seen.iter().filter(|s| !catalog.has_entry(s)).collect();
        assert!(
            missing.is_empty(),
            "aide sans traduction anglaise :\n{missing:#?}"
        );
    }

    /// Visite toutes les commandes : aide non vide, aucun reste d'anglais de clap.
    fn walk(cmd: &clap::Command, path: &str, out: &mut Vec<String>) {
        let name = format!("{path} {}", cmd.get_name());
        if name.trim() != "fvctl"
            && cmd
                .get_about()
                .map_or(true, |a| a.to_string().trim().is_empty())
        {
            out.push(format!("{name} : commande sans description"));
        }
        for a in cmd.get_arguments() {
            let id = a.get_id().as_str();
            if a.get_help()
                .map_or(true, |h| h.to_string().trim().is_empty())
            {
                out.push(format!("{name} : argument « {id} » sans description"));
            }
        }
        let mut c = cmd.clone();
        let text = c.render_long_help().to_string();
        for bad in ["Print ", "Usage:", "Commands:", "Options: ", "Arguments: "] {
            if text.contains(bad) {
                out.push(format!("{name} : texte anglais « {bad} »"));
            }
        }
        for s in cmd.get_subcommands().filter(|s| s.get_name() != "help") {
            walk(s, &name, out);
        }
    }

    /// La traduction de l'aide ne doit pas changer l'analyse des arguments (régression : les
    /// positionnels modifiés après `build()` étaient décalés).
    #[test]
    fn traduction_sans_effet_sur_l_analyse() {
        let parse = |args: &[&str]| {
            let m = localized_command()
                .try_get_matches_from(std::iter::once("fvctl").chain(args.iter().copied()))
                .unwrap_or_else(|e| panic!("{args:?} : {e}"));
            Cli::from_arg_matches(&m).unwrap_or_else(|e| panic!("{args:?} : {e}"))
        };
        assert!(
            matches!(parse(&["status", "vm1"]).command, Command::Status { name } if name == "vm1")
        );
        let c = parse(&["--json", "status", "vm1"]);
        assert!(c.json);
        assert!(parse(&["status", "vm1", "--json"]).json);
        assert!(matches!(
            parse(&["clone", "a", "b", "--keep-snapshots"]).command,
            Command::Clone { vm, new_name, keep_snapshots: true, .. } if vm == "a" && new_name == "b"
        ));
        assert!(matches!(
            parse(&["clone", "a", "b"]).command,
            Command::Clone {
                keep_snapshots: false,
                ..
            }
        ));
        for args in [
            &["network", "list"][..],
            &["vm-nic", "vm1", "list"],
            &["vm-nic", "vm1", "add", "partage"],
            &["tunnel", "list"],
            &["capture", "list"],
            &["firewall", "vm1", "show"],
            &["stop", "vm1"],
            &["delete", "vm1", "--yes"],
        ] {
            let m = localized_command()
                .try_get_matches_from(std::iter::once("fvctl").chain(args.iter().copied()));
            if let Err(e) = m {
                // Seules les erreurs d'usage propres à la commande sont tolérées, jamais un
                // positionnel pris pour la valeur d'une option.
                assert!(!e.to_string().contains("values required"), "{args:?} : {e}");
            }
        }
    }

    #[test]
    fn aide_entierement_en_francais_et_complete() {
        let cmd = localized_command();
        let mut problems = Vec::new();
        walk(&cmd, "", &mut problems);
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn network_help_cite_toutes_les_fonctions() {
        let mut cmd = localized_command();
        let net = cmd.find_subcommand_mut("network").unwrap();
        let text = net.render_long_help().to_string();
        for w in [
            "forward",
            "shape",
            "egress",
            "stats",
            "cut",
            "interfaces",
            "topology",
            "Commandes",
        ] {
            assert!(
                text.contains(w),
                "« {w} » absent de `network --help` : {text}"
            );
        }
    }
}

#[cfg(test)]
mod tests_display_20a {
    use super::*;

    #[test]
    fn png_size_lit_l_en_tete() {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&1920u32.to_be_bytes());
        b.extend_from_slice(&1080u32.to_be_bytes());
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("x.png");
        std::fs::write(&f, &b).unwrap();
        assert_eq!(png_size(&f), Some((1920, 1080)));
        std::fs::write(&f, b"pas un png du tout, trop court").unwrap();
        assert_eq!(png_size(&f), None);
    }

    #[test]
    fn display_options_et_reglage_persiste() {
        let cli = Cli::try_parse_from([
            "fvctl",
            "display",
            "vm",
            "--resolution",
            "1366x768",
            "--scale",
            "150",
            "--retina",
            "off",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Display {
                resolution: Some(_),
                retina: Some(_),
                scale: Some(_),
                ..
            }
        ));
        // Sans option : affichage seul, rien n'est modifié ; avec : persisté (VM arrêtée).
        let d = tempfile::tempdir().unwrap();
        let m = Manager::with_backend(
            d.path().join("VMs"),
            Box::new(fv_backend::NativeBackend::new()),
        );
        let mk = |n: &str| {
            let dir = d.path().join("VMs").join(format!("{n}.fvm"));
            std::fs::create_dir_all(&dir).unwrap();
            fv_config::VmBundle::at(dir)
                .save(&fv_config::VmConfig::new(n))
                .unwrap();
        };
        mk("v");
        let run = |mode: Option<&str>, res: Option<&str>, scale: Option<&str>| {
            run_display(
                &m,
                "v",
                mode.map(Into::into),
                res.map(Into::into),
                None,
                scale.map(Into::into),
                false,
                true,
            )
        };
        let _ = run(None, None, None).unwrap();
        assert_eq!(
            m.get("v").unwrap().config.display.resize,
            fv_core::ResizeMode::Auto
        );
        let _ = run(None, Some("1366x768"), Some("150")).unwrap();
        let c = m.get("v").unwrap().config.display;
        assert_eq!(c.resize, fv_core::ResizeMode::Fixed);
        assert_eq!(c.fixed_resolution.unwrap().to_string(), "1360x768");
        assert_eq!(c.scale_percent, Some(150));
        assert!(run(None, Some("100x100"), None).is_err());
        assert!(run(None, Some("abc"), None).is_err());
        assert!(run(Some("zzz"), None, None).is_err());
        let _ = run(Some("fit"), None, Some("auto")).unwrap();
        let c = m.get("v").unwrap().config.display;
        assert_eq!(
            (c.resize, c.scale_percent),
            (fv_core::ResizeMode::Auto, None)
        );
        // Mode fixe sans aucune résolution connue : refusé.
        mk("w");
        assert!(run_display(&m, "w", Some("fixed".into()), None, None, None, false, true).is_err());
    }
}
