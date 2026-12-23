//! `fvctl` : CLI de pilotage de Ferrovisor.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use fv_core::{CoreError, CreateRequest, DisplayFrontend, Manager, StartOptions, VmInfo};
use serde_json::json;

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
            "action" => "Action : `status`, `start` ou `stop`",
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
    fn walk(cmd: clap::Command, root: bool) -> clap::Command {
        let mut cmd = cmd
            .help_template("{about-with-newline}\nUtilisation : {usage}\n\n{all-args}{after-help}")
            .subcommand_help_heading("Commandes")
            .subcommand_value_name("COMMANDE")
            .mut_arg("help", |a| {
                a.help("Affiche l'aide (résumé)")
                    .long_help("Affiche l'aide complète")
            });
        if root {
            cmd = cmd.mut_arg("version", |a| a.help("Affiche la version"));
        }
        let names: Vec<String> = cmd
            .get_subcommands()
            .map(|s| s.get_name().to_string())
            .collect();
        for n in names {
            cmd = if n == "help" {
                cmd.mut_subcommand(n, |s| {
                    s.about("Affiche cette aide ou celle d'une sous-commande")
                })
            } else {
                cmd.mut_subcommand(n, |s| walk(s, false))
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
    let mut cmd = fill_defaults(Cli::command());
    cmd.build();
    walk(cmd, true)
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
    /// Convertit une VM « à migrer » (ancien moteur) arrêtée vers le moteur natif (phase 11, étape 17e) :
    /// disque qcow2 → brut par `fv-image`, ancien disque gardé dans `conversion-backup/`. `--revert`
    /// annule, `--discard-backup` valide. Le retour vers l'ancien moteur n'existe pas.
    /// Si le disque a des instantanés internes, choisir `--drop-snapshots` ou `--keep-snapshot`.
    ConvertBackend {
        name: String,
        /// Moteur cible : `native` (seul moteur accepté ; `qemu`, l'ancien moteur, est refusé avec une explication)
        #[arg(long)]
        to: Option<String>,
        /// Annule la dernière conversion (ancien disque, configuration, variables UEFI, TPM et
        /// instantanés d'avant) : ce qui a été fait dans Windows depuis la conversion est perdu
        #[arg(long, conflicts_with_all = ["to", "discard_backup"])]
        revert: bool,
        /// Valide la dernière conversion : supprime l'ancien disque conservé (et avec lui les
        /// instantanés abandonnés)
        #[arg(long, conflicts_with_all = ["to", "revert"])]
        discard_backup: bool,
        /// Ne relit pas les disques pour les comparer avant de basculer (par défaut : comparaison
        /// complète, quelques dizaines de secondes pour 64 Gio)
        #[arg(long)]
        no_verify: bool,
        /// Abandonne les instantanés internes du disque qcow2 (un disque brut n'en a pas) ; le
        /// qcow2 d'origine reste dans conversion-backup/ jusqu'à --discard-backup
        #[arg(long)]
        drop_snapshots: bool,
        /// Garde cet instantané (identifiant ou nom) : son disque devient un instantané à froid
        /// natif, état mémoire perdu s'il était à chaud. Répétable. Les autres instantanés
        /// exigent alors --drop-snapshots
        #[arg(long = "keep-snapshot", value_name = "ID_OU_NOM")]
        keep_snapshot: Vec<String>,
        /// Affichage de la VM après conversion : `virtio` (2D) au lieu de la 3D `virgl` quand la
        /// pile 3D n'est pas installée sur ce Mac
        #[arg(long, value_name = "virtio")]
        gpu: Option<String>,
        /// Montre ce que ferait la conversion, sans rien modifier
        #[arg(long)]
        dry_run: bool,
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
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
    },
    /// Retire l'ISO d'installation et le média unattend (VM arrêtée)
    Eject { name: String },
    /// Accélération 3D (expérimental) : `virtio` (2D, défaut) ou `virgl` (3D : pile virglrenderer,
    /// DXMT et MoltenVK, pilote viogpu3d et mode test de Windows : voir
    /// `fvctl agent <vm> gpu-driver`). VM arrêtée ; effet au prochain démarrage. Sans argument,
    /// affiche le réglage et l'état de l'opération automatique. `resume` reprend sur une VM en
    /// marche l'opération armée (installation ou désinstallation) restée en plan ; `retry` relance
    /// l'installation après un échec (VM en marche, agent connecté).
    ///
    /// `--auto-driver` (l'équivalent de l'interrupteur de l'app) : avec `virgl`, COUPE Secure Boot
    /// (le pilote n'est signé que par notre certificat de test : mode test de Windows, filigrane
    /// « Mode test »), passe en 3D et arme l'installation du pilote, qu'un `fvctl start` mène
    /// seul dès que l'agent est connecté. Avec `virtio`, désinstalle le pilote (la VM est
    /// démarrée si besoin), arrête Windows et repasse en 2D.
    Gpu {
        name: String,
        /// `virtio`, `virgl`, `resume` ou `retry`
        mode: Option<String>,
        /// Installe / désinstalle le pilote 3D tout seul (voir ci-dessus)
        #[arg(long)]
        auto_driver: bool,
        /// Avec `virtio --auto-driver` : réactive Secure Boot une fois la 3D coupée
        #[arg(long)]
        restore_secure_boot: bool,
    },
    /// Carte son de la VM (sortie sur les haut-parleurs du Mac, pas de micro) : `on` ou `off`, VM
    /// arrêtée. Sans argument, affiche le réglage.
    Audio {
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
    /// Partage ce dossier (remplace le précédent ; actif au prochain démarrage de la VM)
    Set {
        folder: PathBuf,
        /// Accès en lecture seule pour Windows
        #[arg(long)]
        read_only: bool,
    },
    /// Retire le dossier partagé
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
    /// `install` envoie le paquet (target/guest/viogpu3d-arm64 ou Resources de l'app), installe le
    /// certificat de test, active le mode test de Windows (`--testsigning`, nécessaire la première
    /// fois : Windows n'accepte sinon pas ce pilote) et le pilote ; la VM doit tourner en mode 3D
    /// (`fvctl gpu <vm> virgl`, pile 3D). `uninstall` revient au pilote 2D (`--testsigning` retire
    /// aussi le mode test). `--reboot` redémarre Windows ensuite.
    GpuDriver {
        /// `status`, `install` ou `uninstall`
        action: String,
        /// Autorise l'activation (install) ou la désactivation (uninstall) du mode test de Windows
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
    Retry,
    /// Abandonne l'installation automatique et repasse en installation assistée (manuelle) :
    /// média de réponses effacé, disque vierge, ISO conservée
    Manual,
    /// Annule : arrête la VM, efface le média de réponses et le disque (même effet que `manual`)
    Cancel,
}

fn vm_json(v: &VmInfo) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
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
            eprintln!("{} {text}", stamp());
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
                        format!("Prête : {os} installé, agent connecté.")
                    } else {
                        "VM redémarrée, mais l'agent ne s'est pas annoncé en 3 min (fvctl agent \
                         <vm> status pour vérifier)."
                            .to_string()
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
                    Some(d) => println!("{d}"),
                    None => println!("Pas d'installation automatique en cours pour « {vm} »."),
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
        InstallCommand::Retry => {
            let r = manager.retry_install(vm)?;
            if json_out {
                print_json(&json!({ "name": vm, "running": r }));
            } else {
                println!("Installation de « {vm} » relancée depuis le début (disque vierge).");
            }
            watch_install(manager, vm, json_out)?;
        }
        InstallCommand::Manual | InstallCommand::Cancel => {
            let cancel = matches!(command, InstallCommand::Cancel);
            manager.revert_to_manual(vm)?;
            if json_out {
                print_json(&json!({ "name": vm, "unattended": false }));
            } else if cancel {
                println!(
                    "Installation de « {vm} » annulée : VM arrêtée, média de réponses effacé, \
                     disque vierge. L'ISO reste attachée : `fvctl start {vm}` ouvre l'installateur \
                     en mode assisté."
                );
            } else {
                println!(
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
        println!("3D       : {label}");
    }
    if let Some(e) = &d.gpu_driver_error {
        println!("3D       : ÉCHEC de l'opération automatique : {e}");
    }
    if d.gpu == fv_core::GpuMode::Virgl && v.config.is_linux() {
        // Linux (étape 20c) : pas de pilote à installer, les pilotes DRM/Mesa de la distribution
        // suffisent ; moteur OpenGL (virgl) et Vulkan (Venus) de `fv-vmm`.
        println!(
            "3D       : expérimental (OpenGL par virgl, Vulkan par Venus ; au prochain démarrage)"
        );
        println!("           aucun pilote à installer ; noyau invité 7.2 ou plus récent pour Venus (blob_alignment)");
    } else if d.gpu == fv_core::GpuMode::Virgl {
        println!(
            "Pilote 3D: {}",
            if d.gpu_driver_installed {
                "installé dans Windows"
            } else {
                "pas encore installé"
            }
        );
    }
    if d.gpu3d_after_install {
        println!("3D       : s'activera toute seule une fois Windows installé");
    }
    if d.restore_secure_boot && d.gpu == fv_core::GpuMode::Virtio && !v.config.firmware.secure_boot
    {
        println!(
            "Secure Boot : coupé par l'activation de la 3D ; fvctl gpu {} virtio --auto-driver \
             --restore-secure-boot (ou fvctl firmware {} secure-boot on) le réactive.",
            v.config.name, v.config.name
        );
    }
}

/// Ligne « Arrêt inattendu » de `fvctl status` (plantage du moteur pendant la dernière séance).
fn print_unexpected_stop(v: &VmInfo) {
    if let Some(u) = &v.unexpected_stop {
        println!("ATTENTION: la machine virtuelle s'est arrêtée de façon inattendue.");
        println!("Erreur   : {}", u.detail);
        println!("Journal  : {}", u.log.display());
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
                    println!(
                        "Secure Boot coupé pour « {name} » (le pilote 3D exige le mode test de \
                         Windows : filigrane « Mode test » sur le bureau)."
                    );
                }
                let mode = if info.config.display.gpu_driver_signed {
                    "pilote signé par Microsoft"
                } else {
                    "mode test"
                };
                println!(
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
                    eprintln!("Démarrage de « {name} » pour désinstaller le pilote 3D…");
                    manager.start(name)?;
                }
                watch_gpu3d(manager, name, json_out)?;
            } else if !json_out {
                println!("3D désactivée pour « {name} » (retour en 2D).");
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
                    println!("Secure Boot réactivé pour « {name} ».");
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
            eprintln!("[{:02}:{:02}] {text}", s / 60, s % 60);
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
                say("Désinstallation du pilote 3D (et du mode test)…");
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
        eprintln!(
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
        println!("Réseau : mode « user » historique (NAT du moteur, 10.0.2.15)");
        return;
    }
    for n in nics {
        println!(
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
            println!("         lien dégradé : {}", shape_text(&n.shaping));
        }
        if !n.egress.is_default() {
            println!("         sortie : {}", egress_text(&n.egress));
        }
    }
}

fn fmt_expiry(expires: u64, active: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if !active {
        "expiré".to_string()
    } else {
        let left = expires.saturating_sub(now);
        format!("expire dans {} h {:02} min", left / 3600, left % 3600 / 60)
    }
}

fn print_leases(s: &fv_core::network::ShowInfo) {
    if s.leases.is_empty() {
        println!("  (aucun bail)");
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
                format!(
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
    const U: [&str; 5] = ["o", "Kio", "Mio", "Gio", "Tio"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} o")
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
        st.message
    );
    if let Some(l) = &f.label {
        println!("           (créée pour {l} ; se supprime avec le tunnel)");
    }
    if st.accepted > 0 || st.active_conns > 0 {
        println!(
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
    println!(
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
        println!("(aucune règle)");
    }
    for (i, r) in c.rules.iter().enumerate() {
        let hits = stats
            .and_then(|s| s.rules.get(i))
            .map_or(String::new(), |x| {
                if r.action == FwAction::Block {
                    format!("  [{} bloqué(s)]", x.hits)
                } else {
                    format!("  [{} autorisé(s)]", x.hits)
                }
            });
        println!(
            "{:>3}. {}{}{}",
            i + 1,
            r.describe(),
            r.comment
                .as_deref()
                .map_or(String::new(), |c| format!("   # {c}")),
            hits
        );
    }
    if let Some(s) = stats {
        println!(
            "Bloqués par la politique par défaut : {} entrant, {} sortant ; autres protocoles : {} ; total bloqué : {}",
            s.default_in_blocked, s.default_out_blocked, s.other_blocked, s.blocked_total
        );
    }
}

fn print_interfaces(l: &[fv_core::network::IfaceInfo]) {
    if l.is_empty() {
        println!("Aucune interface réseau utilisable.");
        return;
    }
    println!(
        "{:<8} {:<26} {:<10} {:<10} Adresses",
        "Nom", "Type", "État", "Défaut"
    );
    for i in l {
        println!(
            "{:<8} {:<26} {:<10} {:<10} {}",
            i.name,
            i.label,
            if i.up { "actif" } else { "sans lien" },
            if i.is_default {
                "route par défaut"
            } else {
                ""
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
        return "aucune dégradation".into();
    }
    let mut v = Vec::new();
    if d.latency_ms > 0 || d.jitter_ms > 0 {
        v.push(format!("latence {} ms ± {} ms", d.latency_ms, d.jitter_ms));
    }
    if d.loss_pct > 0.0 {
        v.push(format!("perte {} %", d.loss_pct));
    }
    if d.rate_kbit > 0 {
        v.push(format!("débit {} kbit/s", d.rate_kbit));
    }
    if d.duplicate_pct > 0.0 {
        v.push(format!("duplication {} %", d.duplicate_pct));
    }
    if d.reorder_pct > 0.0 {
        v.push(format!("réordonnancement {} %", d.reorder_pct));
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
    println!(
        "  sortie : {} — {}   flux ouverts {}, refusés {}, coupés {}{}",
        s.label,
        if s.ok {
            "active".to_string()
        } else {
            format!("COUPÉE (coupure de sécurité : {})", s.reason)
        },
        s.opened,
        s.refused,
        s.cut,
        match s.udp {
            Some(true) => ", UDP par le proxy".to_string(),
            Some(false) => ", UDP bloqué (proxy sans UDP ASSOCIATE)".to_string(),
            None => String::new(),
        }
    );
}

fn print_shape_stats(s: &fv_core::network::ShapeStats) {
    println!("  lien dégradé : {}", shape_text(&s.config));
    for (n, l) in [("sortant", &s.out), ("entrant", &s.inn)] {
        println!(
            "    {n} : {} retardés, {} perdus volontairement, {} perdus (file du débit pleine), {} dupliqués, {} réordonnés, {} en file",
            l.delayed, l.lost, l.lost_rate, l.duplicated, l.reordered, l.queued
        );
    }
}

fn print_card_stats(c: &fv_core::network::CardStats) {
    println!(
        "VM {} carte {} ({}) réseau {}  IP {}  câble {}",
        c.vm,
        c.nic + 1,
        c.mac,
        c.network,
        c.ip.map_or_else(|| "-".into(), |i| i.to_string()),
        if c.link_up { "branché" } else { "DÉBRANCHÉ" }
    );
    println!(
        "  sortant (VM -> réseau) : {:>12}   {} trames, {}",
        fmt_bps(c.out_bps),
        c.out_frames,
        fmt_bytes(c.out_bytes)
    );
    println!(
        "  entrant (réseau -> VM) : {:>12}   {} trames, {}",
        fmt_bps(c.in_bps),
        c.in_frames,
        fmt_bytes(c.in_bytes)
    );
    println!(
        "  pertes : file pleine {}, câble débranché {}, pare-feu {}   connexions NAT actives : {}",
        c.drops_queue, c.drops_link, c.drops_firewall, c.connections
    );
    if !c.flows.is_empty() {
        println!("  principaux flux :");
        for f in c.flows.iter().take(8) {
            println!(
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
        println!(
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
                println!("{id:<10} {label:<22} {d}");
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
        println!(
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
                    Some(l.trim_end_matches(['\r', '\n']).to_string())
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
        println!(
            "« {vm} » carte {} : sortie : {}",
            nic + 1,
            egress_text(&cfg)
        );
        if cfg.user().is_some() {
            println!(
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
            println!("  (VM arrêtée : l'état de la sortie s'affichera au démarrage)");
        }
    }
    Ok(ExitCode::SUCCESS)
}

static STOP_LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
extern "C" fn on_sigint(_: libc::c_int) {
    STOP_LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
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
        v => format!("  [{}]", v.label().to_uppercase()),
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
        r.info,
        mark
    )
}

fn print_tree(nodes: &[fv_core::capture::TreeNode], depth: usize) {
    for n in nodes {
        println!("{}{}", "  ".repeat(depth), n.label);
        print_tree(&n.children, depth + 1);
    }
}

fn capture_line(c: &fv_core::capture::CaptureInfo) -> String {
    format!(
        "Capture {} : {} — {} — filtre : {} — {} vus, {} retenus ({} bloqués), tampon {} paquets / {} (écartés {}){}{}",
        c.id,
        c.target_text,
        if c.running { "en cours" } else { "arrêtée" },
        if c.filter.is_empty() { "aucun" } else { &c.filter },
        c.seen,
        c.matched,
        c.blocked,
        c.stored,
        fmt_bytes(c.stored_bytes),
        c.overwritten,
        c.file
            .as_ref()
            .map(|f| format!(", fichier {f} ({} paquets)", c.file_packets))
            .unwrap_or_default(),
        c.file_error.as_ref().map(|e| format!(" [ERREUR fichier : {e}]")).unwrap_or_default()
    )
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
                println!(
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
                println!("Aucune capture.");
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
                println!(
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
                println!("Capture {id} libérée.");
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
                    print!("{}", fv_core::capture::render_stream(&s, hex));
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(seq) = packet {
                let d = manager.capture_packet(id, seq)?;
                if json_out {
                    print_json(&serde_json::to_value(&d).unwrap_or_default());
                } else {
                    println!("{}", packet_line(&d.row, true));
                    println!(
                        "Longueur {} octets (conservés : {}){}",
                        d.row.len,
                        d.row.caplen,
                        match d.row.verdict {
                            fv_core::capture::CaptureVerdict::Pass => String::new(),
                            v => format!(" — {}", v.label().to_uppercase()),
                        }
                    );
                    // Même explication que dans la fenêtre « Capture » de l'app.
                    if let Some(why) = fv_core::logic::capture::verdict_explanation(
                        fv_core::logic::capture::verdict_key(d.row.verdict),
                    ) {
                        println!("{why}");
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
                println!(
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
                println!(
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
            // SAFETY: gestionnaire minimal (drapeau atomique).
            unsafe {
                libc::signal(libc::SIGINT, on_sigint as *const () as usize);
            }
            if !json_out {
                eprintln!("{} — Ctrl-C pour arrêter.", c.target_text);
            }
            let start = std::time::Instant::now();
            let (mut after, mut shown) = (1u64, 0usize);
            while !STOP_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
                let p = manager.capture_read(c.id, after, 500, "")?;
                after = p.next;
                for r in &p.rows {
                    if json_out {
                        print_json(&serde_json::to_value(r).unwrap_or_default());
                    } else {
                        println!("{}", packet_line(r, false));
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
            let _ = manager.capture_remove(c.id);
            if !json_out {
                if let Ok(e) = end {
                    eprintln!(
                        "{shown} paquet(s) affiché(s) ; {} retenus, {} bloqués.",
                        e.matched, e.blocked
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
                println!(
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
                println!("Aucune redirection de port.");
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
                    println!("Redirection ajoutée : {}", f.describe());
                    if f.listen.is_unspecified() {
                        println!("  ATTENTION : le port {} est joignable depuis tout le réseau local du Mac.", f.port);
                    }
                }
                println!("(active tant que fv-netd tourne et que la VM visée est démarrée ; la VM doit avoir une adresse. Une VM en mode « user » historique n'est pas concernée.)");
            }
        }
        ForwardCommand::Remove { port, proto } => {
            for p in protos(&proto)? {
                match manager.forward_remove(p, port) {
                    Ok(f) => {
                        if !json_out {
                            println!("Redirection supprimée : {}", f.describe());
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
            for (id, label) in fv_core::network::FW_TEMPLATES {
                println!("{id:<14} {label}");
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
        println!(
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
        TunnelKind::CloudflareQuick => "Cloudflare rapide".to_string(),
        TunnelKind::CloudflareNamed { hostname } => format!("Cloudflare nommé ({hostname})"),
        TunnelKind::TailscaleServe { mode, funnel, .. } => format!(
            "Tailscale {} {}",
            if *funnel { "Funnel (PUBLIC)" } else { "serve" },
            mode.label()
        ),
    };
    let state = match t.state.as_str() {
        "connected" => "connecté",
        "starting" => "démarrage",
        "waiting" => "attente",
        "error" => "ERREUR",
        _ => "arrêté",
    };
    let mut l = format!(
        "{}  {} carte {} port {}  {}  [{}] {}",
        t.def.id,
        t.def.vm,
        t.def.nic + 1,
        t.def.port,
        what,
        state,
        if t.def.autostart {
            "toujours"
        } else {
            "à la demande"
        },
    );
    if let Some(u) = &t.url {
        l.push_str(&format!("  {u}"));
    }
    if !t.detail.is_empty() {
        l.push_str(&format!("\n      {}", t.detail));
    }
    if !t.tool_ok {
        l.push_str(&format!(
            "\n      outil manquant : {}",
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
                println!("Aucun tunnel. Ajout : fvctl tunnel add <vm> cloudflare-quick --port 80 --confirm-public");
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
                                if t.configured { " [chemin choisi]" } else { "" }
                            );
                            if let Some(pb) = &t.problem {
                                println!("  attention : {pb}");
                            }
                            if let Some(ts) = &t.tailscale {
                                println!(
                                    "  état : {}, nom {}, adresses {}",
                                    ts.backend,
                                    ts.dns_name,
                                    ts.ips.join(", ")
                                );
                            }
                        }
                        None => println!(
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
                println!("Tunnel {} créé.", t.def.id);
                if let Some(w) = &t.warning {
                    println!("{w}");
                }
                if let Some(h) = &t.service_hint {
                    println!(
                        "Cloudflare : dans le tableau de bord Zero Trust, le nom d'hôte public doit pointer vers le service {h} (HTTP)."
                    );
                }
                if t.vm_running && t.def.autostart {
                    let t = wait_tunnel(manager, &t.def.id)?;
                    println!("{}", tunnel_line(&t));
                } else if t.def.autostart {
                    println!("Il sera lancé au prochain démarrage de la VM.");
                } else {
                    println!("À la demande : fvctl tunnel start {}", t.def.id);
                }
            }
        }
        TunnelCommand::Remove { id } => {
            manager.tunnel_remove(&id)?;
            if !json_out {
                println!("Tunnel {id} supprimé.");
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
                println!("Tunnel {id} arrêté.");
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
                println!("Jeton du tunnel {id} enregistré au Trousseau.");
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
                println!(
                    "Tunnel {id} : {}.",
                    if always { "toujours" } else { "à la demande" }
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_net_helper(command: NetHelperCommand, json_out: bool) -> Result<ExitCode, CoreError> {
    let q = |p: &std::path::Path| format!("'{}'", p.display());
    match command {
        NetHelperCommand::Status => {
            let st = fv_core::network::helper_state();
            if json_out {
                print_json(&serde_json::to_value(&st).unwrap_or_default());
            } else {
                println!("{}", st.describe());
                if !st.is_ready() {
                    println!("Installation : fvctl net-helper install-command");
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
                println!("À lancer vous-même dans un Terminal (fvctl n'exécute jamais sudo) :\n\n  {cmd}\n");
                println!("L'assistant est un démon root (launchd) qui ouvre vmnet ou BPF pour fv-netd, rien d'autre.");
                println!("Modèle de menace : docs/phase-15e.md. Retrait : fvctl net-helper uninstall-command");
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
                println!("À lancer vous-même dans un Terminal :\n\n  {cmd}\n");
            }
        }
        NetHelperCommand::Interfaces => {
            let l = fv_core::network::bridgeable_interfaces();
            if json_out {
                print_json(&serde_json::to_value(&l).unwrap_or_default());
            } else {
                println!(
                    "{:<6} {:<10} {:<5} {:<5} {:<34} ADRESSES",
                    "NOM", "TYPE", "USB", "ACTIF", "LIBELLÉ"
                );
                for i in l {
                    println!(
                        "{:<6} {:<10} {:<5} {:<5} {:<34} {}{}",
                        i.name,
                        i.kind,
                        if i.usb { "oui" } else { "non" },
                        if i.up { "oui" } else { "non" },
                        i.label,
                        i.addrs
                            .iter()
                            .map(|a| a.to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                        if i.is_default {
                            "  (route par défaut du Mac : pont déconseillé)"
                        } else {
                            ""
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
        println!("{title}");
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
        println!("Liens");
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
                    "RÉSEAU", "TYPE", "SOUS-RÉSEAU", "DHCP", "CARTES", "BAUX"
                );
                for n in l {
                    println!(
                        "{:<14} {:<15} {:<16} {:<6} {:>6} {:>5}",
                        n.def.name,
                        n.def.kind.label(),
                        match (&n.def.interface, n.def.subnet.is_empty()) {
                            (Some(i), _) => format!("sur {i}"),
                            (None, true) => "(vmnet)".to_string(),
                            _ => n.def.subnet.clone(),
                        },
                        if n.def.dhcp { "oui" } else { "non" },
                        n.cards,
                        n.leases
                    );
                }
                if !manager.netd_running() {
                    println!("(fv-netd arrêté : il démarre avec la première VM qui l'utilise)");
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
                eprintln!(
                    "Attention : {}. Le réseau ne sera utilisable qu'une fois l'assistant installé \
                     (`fvctl net-helper install-command`).",
                    fv_core::network::helper_state().describe()
                );
            }
            if json_out {
                print_json(&serde_json::to_value(&d).unwrap_or_default());
            } else {
                match (&d.interface, d.kind.is_passive()) {
                    (Some(i), _) => println!("Réseau « {} » créé : pont sur {i}.", d.name),
                    (None, true) => println!(
                        "Réseau « {} » créé : hôte seul, {} (DHCP de vmnet).",
                        d.name,
                        if d.subnet.is_empty() {
                            "sous-réseau choisi par vmnet"
                        } else {
                            &d.subnet
                        }
                    ),
                    _ => println!(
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
                println!("Réseau « {name} » supprimé.");
            }
        }
        NetworkCommand::Topology => run_network_topology(manager, json_out)?,
        NetworkCommand::Show { network } => {
            let s = manager.network_show(&network)?;
            if json_out {
                print_json(&serde_json::to_value(&s).unwrap_or_default());
            } else {
                println!("Réseau : {} ({})", s.def.name, s.def.kind.label());
                if s.def.kind.is_passive() {
                    match &s.def.interface {
                        Some(i) => println!("Pont sur l'interface {i} : adresses du réseau réel (ni DHCP ni NAT de Ferrovisor)."),
                        None => println!("Hôte seul : le Mac a une adresse sur l'interface vmnet ; DHCP de vmnet, pas d'Internet."),
                    }
                    if let Some(u) = &s.uplink {
                        if u.connected {
                            println!(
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
                            println!("Interface non ouverte : {}", u.message);
                        }
                    }
                } else {
                    println!(
                        "Sous-réseau : {}   passerelle {}   DNS {}   DHCP : {}",
                        s.def.subnet,
                        s.gateway,
                        s.dns,
                        if s.def.dhcp { "oui" } else { "non" }
                    );
                }
                if s.def.has_nat() {
                    println!("Internet : par le Mac (NAT) ; Samba des VM : 10.0.2.4 (adresse .4 du réseau)");
                } else {
                    println!("Internet : non");
                }
                for (m, ip) in &s.def.reservations {
                    println!("Réservation : {m} -> {ip}");
                }
                println!("Baux :");
                print_leases(&s);
                println!(
                    "Cartes connectées{} :",
                    if s.running { "" } else { " (fv-netd arrêté)" }
                );
                for c in &s.cards {
                    println!(
                        "  VM {} carte {}  {}  IP {}  reçu {} trames / {} o, émis {} trames / {} o, perdues {}",
                        c.vm, c.nic + 1, c.mac, c.ip.map_or_else(|| "-".into(), |i| i.to_string()),
                        c.rx_frames, c.rx_bytes, c.tx_frames, c.tx_bytes, c.dropped
                    );
                }
                if !s.forwards.is_empty() {
                    println!("Redirections de ports :");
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
                    println!("{n} bail(s) orphelin(s) libéré(s) sur « {network} ».");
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
                println!("Adresse {ip} réservée à {mac} sur « {network} » (prise en compte au prochain renouvellement du bail ou démarrage de la VM).");
            }
        }
        NetworkCommand::Unreserve { network, mac } => {
            manager.network_reserve(&network, &mac, None)?;
            if !json_out {
                println!("Réservation de {mac} retirée sur « {network} ».");
            }
        }
        NetworkCommand::Use { vm, network } => {
            let n = manager.network_use(&vm, &network)?;
            if json_out {
                print_json(&nics_json(&[n]));
            } else {
                println!(
                    "« {vm} » : une carte sur « {} » (MAC {}). Son adresse IP changera.",
                    n.network, n.mac
                );
            }
        }
        NetworkCommand::Legacy { vm } => {
            manager.network_use_legacy(&vm)?;
            if !json_out {
                println!("« {vm} » : retour au mode « user » historique.");
            }
        }
        NetworkCommand::Forward { command } => return run_forward(manager, command, json_out),
        NetworkCommand::Cut { vm, nic } => {
            let nic = nic_index(nic);
            let n = manager.nic_set_link(&vm, nic, false)?;
            if json_out {
                print_json(&nics_json(&[n]));
            } else {
                println!("« {vm} » carte {} : câble DÉBRANCHÉ (Windows voit « câble réseau débranché »).", nic + 1);
            }
        }
        NetworkCommand::Reconnect { vm, nic } => {
            let nic = nic_index(nic);
            let n = manager.nic_set_link(&vm, nic, true)?;
            if json_out {
                print_json(&nics_json(&[n]));
            } else {
                println!("« {vm} » carte {} : câble rebranché.", nic + 1);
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
                    println!("fv-netd : {}", if up { "en marche" } else { "arrêté" });
                }
            }
            "start" => {
                fv_net::client::ensure_daemon(&manager.data_home()).map_err(CoreError::Network)?;
                if !json_out {
                    println!("fv-netd : en marche.");
                }
            }
            "stop" => {
                let home = manager.data_home();
                if fv_net::client::is_running(&home) {
                    let _ = fv_net::client::request::<serde_json::Value>(
                        &home,
                        fv_net::proto::Request::Shutdown,
                    );
                }
                if !json_out {
                    println!("fv-netd : arrêt demandé.");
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
    println!("Nom      : {}", c.name);
    println!("Identité : {}", c.id);
    println!("État     : {}", v.state);
    if let Some(label) = v.install_detail.as_deref().or_else(|| v.install.label()) {
        println!("Install. : {label}");
    }
    print_gpu3d_state(v);
    print_unexpected_stop(v);
    println!(
        "Moteur   : {}",
        match c.backend {
            fv_config::BackendKind::Native => "natif (fv-vmm, Hypervisor.framework)".to_string(),
            fv_config::BackendKind::Qemu => format!(
                "à migrer (ancien moteur, ne démarre plus) : {}",
                fv_config::convert_command(&c.name)
            ),
        }
    );
    if v.path.join("conversion-backup").is_dir() {
        println!(
            "Conversion : ancien disque conservé (fvctl convert-backend {} --discard-backup pour \
             valider, --revert pour annuler)",
            c.name
        );
    }
    println!("vCPU     : {}", c.cpus);
    println!("Mémoire  : {} Mio", c.memory_mib);
    println!("Disque   : {} Gio", c.disk_gib);
    println!(
        "Écran    : {}",
        match c.display.frontend {
            DisplayFrontend::App => "fenêtre Ferrovisor (VNC)",
        }
    );
    println!(
        "Clavier  : {}",
        match c.keyboard.mode {
            fv_core::KeyboardMode::Translate if c.is_linux() =>
                "traduction des caractères (clavier français)",
            fv_core::KeyboardMode::Translate => "traduction des caractères (Windows Français)",
            fv_core::KeyboardMode::Physical => "positions physiques",
        }
    );
    if let Some(iso) = &c.install_iso {
        println!("ISO      : {}", iso.display());
    }
    if let Some(f) = c.sharing.folder() {
        println!(
            "Partage  : {} → {}{}",
            f.path.display(),
            if c.is_linux() {
                "/media/ferrovisor-Mac".to_string()
            } else {
                format!("{}:", c.sharing.drive_letter)
            },
            if f.read_only { " (lecture seule)" } else { "" }
        );
    }
    if c.tools_media {
        println!("Outils   : média « Outils Ferrovisor » attaché (lecteur FV_TOOLS)");
    }
    println!("Bundle   : {}", v.path.display());
}

fn confirm(name: &str) -> Result<bool, String> {
    confirm_text(&format!(
        "Supprimer définitivement la VM « {name} » et son disque ?"
    ))
}

fn confirm_text(question: &str) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err("confirmation impossible hors terminal : utilisez --yes".into());
    }
    print!("{question} [o/N] ");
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
        t.push_str(&format!(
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
        t.push_str(&format!(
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
        t.push_str("Session graphique : aucun assistant relié\n");
    }
    if !s.note.is_empty() {
        t.push_str(&format!("Remarque : {}\n", s.note));
    }
    if !s.provision.is_empty() && s.provision != "none" {
        t.push_str(&format!(
            "Première configuration : {}{}\n",
            match s.provision.as_str() {
                "running" => "en cours",
                "done" => "terminée",
                "failed" => "ÉCHEC (média cidata conservé)",
                other => other,
            },
            if s.provision_detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", s.provision_detail)
            }
        ));
    }
    if s.install_state != "none" && !s.install_state.is_empty() {
        t.push_str(&format!(
            "Installation du bureau : {}{}\n",
            match s.install_state.as_str() {
                "pending" => "en attente",
                "installing" => "en cours",
                "done" => "terminée",
                "failed" => "ÉCHEC",
                other => other,
            },
            if s.install_detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", s.install_detail)
            }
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
    if changing
        && res.is_some()
        && info.config.is_windows()
        && d.gpu == fv_config::GpuMode::Virgl
        && (!running || no_apply)
    {
        lines.push(
            "Windows 3D : Windows retient la taille de l'écran de connexion par moniteur (elle \
             est enregistrée à la première ouverture de session à cette taille). Au premier \
             démarrage à une nouvelle taille jamais utilisée, l'écran de connexion peut rester \
             en 1024x768 jusqu'à cette ouverture de session (docs/phase-20b.md)."
                .into(),
        );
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
        println!(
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
            println!("{l}");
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
    if !wait_for(|| link.is_socket_connected()) {
        return report(
            false,
            json!({ "connected": false, "reason": "canal absent" }),
            format!("Canal de l'agent indisponible : la VM « {vm} » est-elle en marche ?"),
        );
    }
    match command {
        AgentCommand::Status => {
            if wait_for(|| link.agent_info().is_some()) {
                let i = link.agent_info().expect("agent annoncé");
                report(
                    true,
                    json!({ "connected": true, "agent": agent_info_json(&i) }),
                    format!(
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
                    "Agent non connecté (absent de l'invité, ou service FerrovisorAgent / \
                     ferrovisor-agent.service non démarré)."
                        .to_string(),
                )
            }
        }
        AgentCommand::Ping => {
            let t = std::time::Instant::now();
            let id = match link.ping() {
                Ok(id) => id,
                Err(e) => {
                    return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                report(
                    true,
                    json!({ "pong": id, "ms": ms }),
                    format!("Pong en {ms} ms"),
                )
            } else {
                report(
                    false,
                    json!({ "pong": null }),
                    "Pas de réponse de l'agent.".to_string(),
                )
            }
        }
        AgentCommand::ClipboardSet { text } => match link.set_clipboard(&text) {
            Ok(()) => report(
                true,
                json!({ "sent": true }),
                "Texte envoyé au presse-papiers de l'invité.".to_string(),
            ),
            Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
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
                    "Aucun texte copié dans l'invité avant le délai.".to_string(),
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
                        format!("valeur inconnue : « {other} » (on ou off)"),
                    )
                }
            };
            match link.set_clipboard_sharing(on) {
                Ok(()) => report(
                    true,
                    json!({ "enabled": on }),
                    format!(
                        "Presse-papiers partagé : {}.",
                        if on { "activé" } else { "désactivé" }
                    ),
                ),
                Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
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
        | AgentCommand::Update { .. }
        | AgentCommand::Info
            if !wait_for(|| link.agent_info().is_some()) =>
        {
            report(
                false,
                json!({ "connected": false, "reason": "agent muet" }),
                AGENT_MUTE_HINT.to_string(),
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
                    let mut text = format!(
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
                        text.push_str(&format!(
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
                    format!(
                        "{os_name} {} (machine {}, utilisateur {}) ; cet agent ne fournit pas \
                         les cartes réseau.",
                        i.os_version, i.hostname, i.user
                    ),
                ),
                Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
            }
        }
        AgentCommand::Diag => {
            if let Err(e) = link.diagnose() {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                    "Pas de rapport de l'agent (agent trop ancien pour « Diagnose » ? \
                     Réinstallez-le depuis le média des outils)."
                        .to_string(),
                ),
            }
        }
        AgentCommand::Resolution { width, height } => {
            if let Err(e) = link.request_resolution(width, height) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                        format!("Résolution appliquée : {w}×{h}")
                    } else {
                        format!(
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
                    "Pas de ResolutionResult de l'agent dans les 20 s.".to_string(),
                ),
            }
        }
        AgentCommand::Scale { percent } => {
            if let Err(e) = link.set_display_scale(percent) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                        format!("Échelle en vigueur : {p} % (demandé : {percent} %)")
                    } else {
                        "Échelle non appliquée (voir « fvctl agent <vm> diag » et le journal \
                         de l'agent)."
                            .to_string()
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    "Pas de ScaleResult de l'agent dans les 20 s.".to_string(),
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
                        format!("action inconnue : « {other} » (status, install ou uninstall)"),
                    )
                }
            };
            // Retrait demandé : on vérifie d'abord que l'agent lit bien les politiques (un agent
            // antérieur à la détection répond « aucune » sans rien avoir lu).
            if remove_ci_policy && act == GpuDriverAction::Install {
                match link.gpu_driver_with_options(GpuDriverAction::Status, None, false, false) {
                    Ok(r) if !r.status.ci_read => {
                        let msg = format!(
                            "L'agent ne lit pas les politiques Code Integrity (agent plus ancien que \
                             la détection, ou sortie de citool illisible ; fichiers .cip actifs : {}). \
                             Rien n'a été modifié. Mettez l'agent à jour : fvctl agent {vm} update",
                            if r.status.ci_files.is_empty() {
                                "aucun lu".to_string()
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
                        return report(false, json!({ "error": e.to_string() }), e.to_string())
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
                    "Une opération sur le pilote 3D est en cours dans Windows (installation                      automatique ?) : `fvctl gpu <vm>` montre son état ; réessayez ensuite."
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
                        "non lue (agent ancien ou citool illisible : fvctl agent <vm> update)"
                            .to_string()
                    } else if st.ci_policies.is_empty() {
                        "aucune".to_string()
                    } else {
                        st.ci_policies
                            .iter()
                            .map(|p| format!("{} ({})", p.name, p.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    let text = format!(
                        "{}{}\nMode test : {} ; Secure Boot : {} ; certificat : {} ; pilote publié : {} ; adaptateur : {} ; politique Code Integrity : {ci}",
                        if r.ok { "" } else { "ÉCHEC (étape « " },
                        if r.ok { r.message.clone() } else { format!("{} ») : {}", r.step, r.message) },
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
                Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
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
                    format!("Agent déjà à jour (empreinte {before})."),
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
                            format!(
                                "Agent mis à jour et redémarré : empreinte {} ({message})",
                                i.agent_build
                            ),
                        ),
                        None => report(
                            false,
                            json!({ "ok": true, "message": message, "restarted": false }),
                            format!(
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
                    e.to_string(),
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
                Err(e) => return report(false, json!({ "error": e.to_string() }), e.to_string()),
            };
            if let Err(e) = link.drop_files(&ticket.id, x, y, ticket.unc_paths.clone()) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                        eprintln!("  annulation demandée");
                        let _ = link.export_cancel(&id);
                    }
                }
            };
            match got {
                Some((ok, effect, message)) => report(
                    ok,
                    json!({ "id": id, "ok": ok, "effect": effect, "message": message,
                            "paths": ticket.unc_paths }),
                    format!(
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
                    format!(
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
                            format!(
                                "  {} {} ({} octets)",
                                if i.is_dir { "[dossier]" } else { "[fichier]" },
                                i.name,
                                i.size
                            )
                        })
                        .collect();
                    report(
                        true,
                        json!({ "seq": seq, "total_size": total, "items": items.iter().map(|i|
                            json!({ "name": i.name, "is_dir": i.is_dir, "size": i.size })).collect::<Vec<_>>() }),
                        format!(
                            "Presse-papiers de Windows : {} élément(s), {total} octets (séquence {seq})\n{}",
                            items.len(),
                            lines.join("\n")
                        ),
                    )
                }
                _ => report(
                    true,
                    json!({ "items": [] }),
                    "Aucun fichier dans le presse-papiers de Windows (copiez des fichiers dans \
                     l'Explorateur avec Ctrl+C)."
                        .to_string(),
                ),
            }
        }
        AgentCommand::Windows { icons } => {
            if let Err(e) = link.list_windows() {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                        saved_icons.push(format!(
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
                                if w.foreground { " [premier plan]" } else { "" },
                                if w.topmost { " [toujours dessus]" } else { "" },
                                if w.minimized { " [réduite]" } else { "" },
                                w.rect.width,
                                w.rect.height,
                                w.rect.x,
                                w.rect.y,
                                w.title,
                                if w.exe_path.is_empty() {
                                    String::new()
                                } else {
                                    format!(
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
                        format!("{text}\nIcônes :\n  {}", saved_icons.join("\n  "))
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
                    "Pas de liste de fenêtres de l'agent (agent trop ancien ? « fvctl agent <vm> \
                     update »)."
                        .to_string(),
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
                        "--restore-size attend « LxH ».".to_string(),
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
                        "L'état doit être « on » ou « off ».".to_string(),
                    )
                }
            };
            let send = |on: bool| link.set_coherence(on, area, lease_ms, restore);
            if let Err(e) = send(enabled) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                    "Pas de CoherenceResult de l'agent : renouvellement sans changement d'une \
                     Cohérence déjà active, ou agent trop ancien (« fvctl agent <vm> update »)."
                        .to_string(),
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
                            println!("fenêtres #{seq} : {}", windows.len());
                        }
                    }
                }
            }
            report(
                ok,
                json!({ "ok": ok, "enabled": now_enabled, "message": message }),
                if ok {
                    format!(
                        "Cohérence {}{}",
                        if now_enabled {
                            "activée"
                        } else {
                            "désactivée"
                        },
                        if message.is_empty() {
                            String::new()
                        } else {
                            format!(" ({message})")
                        }
                    )
                } else {
                    format!("Cohérence refusée : {message}")
                },
            )
        }
        AgentCommand::Launch { target } => {
            if let Err(e) = link.launch_app(&target) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
            }
            match wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::LaunchResult { ok, message } => Some((*ok, message.clone())),
                _ => None,
            }) {
                Some((ok, message)) => report(ok, json!({ "ok": ok, "message": message }), message),
                None => report(
                    false,
                    json!({ "ok": null }),
                    "Pas de LaunchResult de l'agent.".to_string(),
                ),
            }
        }
        AgentCommand::Regional { .. } => unreachable!("réécrit en exec plus haut"),
        AgentCommand::Exec { command, timeout } => {
            let timeout = timeout.min(1800);
            let wait = Duration::from_secs(timeout + 15);
            let exec_id = u64::from(std::process::id());
            if let Err(e) = link.exec(exec_id, &command, timeout * 1000) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                        format!("{output}\n[délai dépassé]")
                    } else {
                        format!("{output}\n[code de sortie {exit_code}]")
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    "Pas de ExecResult de l'agent (agent trop ancien : « fvctl agent <vm> update » ?)."
                        .to_string(),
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
                    format!("Identifiant de fenêtre invalide : « {id} »."),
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
                        "Action : activate, close, minimize ou restore.".to_string(),
                    )
                }
            };
            match r {
                Ok(()) => report(true, json!({ "sent": true }), format!("{action} envoyé.")),
                Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
            }
        }
        AgentCommand::StartMenu => match link.start_menu() {
            Ok(()) => report(
                true,
                json!({ "sent": true }),
                "Menu Démarrer demandé.".into(),
            ),
            Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
        },
        AgentCommand::MakeTestFile { size, name } => {
            if let Err(e) = link.send(&fv_agent_proto::HostMessage::TestStreamFile {
                name: name.clone(),
                size,
            }) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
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
                    "Fichier de test non annoncé par l'agent (agent à jour ?).".to_string(),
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
                format!("Fichier de test « {name} » ({size} octets) : séquence {seq}, SHA-256 attendu {sha}"),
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
                Err(e) => report(false, json!({ "ok": false, "error": e }), e),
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
                Err(e) => report(false, json!({ "ok": false, "error": e }), e),
            }
        }
        AgentCommand::DragProbe { x, y, seq } => {
            if let Err(e) = link.drag_probe(seq, x, y) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
            }
            match wait_event(&events, AGENT_WAIT, |e| match e {
                AgentEvent::DragFiles { seq: s, items, .. } if *s == seq => Some(items.clone()),
                _ => None,
            }) {
                Some(items) if !items.is_empty() => report(
                    true,
                    json!({ "seq": seq, "items": items.iter().map(|i| i.name.clone()).collect::<Vec<_>>() }),
                    format!(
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
                    "Aucun glisser de fichiers sous le pointeur (un glisser OLE doit être en \
                     cours dans Windows)."
                        .to_string(),
                ),
                None => report(
                    false,
                    json!({ "seq": seq, "ok": null }),
                    "Pas de DragFiles de l'agent (agent trop ancien ?).".to_string(),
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
                Err(e) => return report(false, json!({ "error": e.to_string() }), e.to_string()),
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
                        format!(
                            "{} élément(s) placé(s) dans le presse-papiers de Windows.",
                            inputs.len()
                        )
                    } else {
                        format!("Échec : {message}")
                    },
                ),
                None => report(
                    false,
                    json!({ "id": id, "ok": null }),
                    "Pas de ClipboardPutResult de l'agent.".to_string(),
                ),
            }
        }
        AgentCommand::Watch => {
            eprintln!("Écoute des événements de l'agent (Ctrl-C pour quitter)...");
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
        let mut out = format!(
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
        // Progression : le dernier point reçu, au plus une ligne par seconde.
        let progress = wait_event(events, Duration::ZERO, |e| match e {
            AgentEvent::ExportProgress {
                id: got,
                done_bytes,
                total_bytes,
            } if *got == id => Some((*done_bytes, *total_bytes)),
            _ => None,
        });
        if let (Some((done, total)), false) = (progress, quiet) {
            if last_progress.elapsed() >= Duration::from_secs(1) {
                eprintln!("  copie : {done} / {total} octets");
                last_progress = std::time::Instant::now();
            }
        }
        let cancel_after = CANCEL_AFTER_MS.load(std::sync::atomic::Ordering::SeqCst);
        if cancel_after > 0
            && !cancelled
            && started.elapsed() >= Duration::from_millis(cancel_after)
        {
            cancelled = true;
            eprintln!("  annulation demandée");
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
    let fail = |e: String| report(false, json!({ "ok": false, "error": e }), e.clone());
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
    eprintln!(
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
        Some((true, 1, _)) => eprintln!("Windows a livré le dépôt à la cible (effet copie)."),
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
fn guest_share_sync(manager: &Manager, vm: &str, mount: bool) -> bool {
    let Ok(link) = manager.open_agent(vm, |_| {}) else {
        println!("Agent indisponible : le dossier sera monté à la prochaine connexion de l'agent.");
        return false;
    };
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < end && link.agent_info().is_none() {
        std::thread::sleep(Duration::from_millis(100));
    }
    if link.agent_info().is_none() {
        println!("Agent non connecté : le dossier sera monté à la prochaine connexion de l'agent.");
        return false;
    }
    // Le résultat d'un Hello précédent ne compte pas : seul celui de cette demande.
    let before = link.mount_state();
    let sent = if mount {
        link.mount_share().inspect(|sent| {
            if !sent {
                println!(
                    "Aucun dossier à monter (réglage absent ou VM démarrée sans le partage SMB)."
                );
            }
        })
    } else {
        link.unmount_share('Z').map(|()| true)
    };
    match sent {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            println!("{e}");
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
            println!(
                "{} dans l'invité : {name} ({})",
                if mount { "Montage" } else { "Démontage" },
                m.message
            );
            return m.ok;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("Pas de résultat de l'agent à temps (le montage continue en tâche de fond).");
    false
}

fn reported_mount(manager: &Manager, vm: &str) -> Option<fv_core::agent::MountState> {
    let link = manager.open_agent(vm, |_| {}).ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if let Some(m) = link.mount_state() {
            return Some(m);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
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
        ShareCommand::Set { folder, read_only } => {
            let folder = std::fs::canonicalize(&folder).unwrap_or(folder);
            let ch = manager.set_share(vm, &folder, read_only)?;
            if json_out {
                print_json(&serde_json::to_value(&ch).unwrap_or_default());
            } else {
                println!(
                    "Dossier partagé de « {vm} » : {}{}",
                    folder.display(),
                    if read_only { " (lecture seule)" } else { "" }
                );
                if ch.samba_missing {
                    println!("{}", fv_core::SAMBA_MISSING);
                }
                if is_linux_vm(manager, vm) && ch.info.state == fv_backend::VmState::Running {
                    guest_share_sync(manager, vm, true);
                }
                if ch.restart_needed {
                    println!(
                        "La VM tourne sans la redirection SMB : le partage sera actif après \
                         son redémarrage (la ligne de commande de {engine} ne change pas à chaud)."
                    );
                } else if ch.info.state == fv_backend::VmState::Running {
                    println!("Le serveur SMB relit sa configuration à chaque connexion : pris en compte.");
                } else {
                    println!("Actif au prochain démarrage de la VM.");
                }
            }
        }
        ShareCommand::Clear => {
            let ch = manager.clear_share(vm)?;
            if json_out {
                print_json(&serde_json::to_value(&ch).unwrap_or_default());
            } else {
                println!("Dossier partagé retiré de « {vm} ».");
                if is_linux_vm(manager, vm) && ch.info.state == fv_backend::VmState::Running {
                    guest_share_sync(manager, vm, false);
                } else if ch.info.state == fv_backend::VmState::Running {
                    println!(
                        "Le lecteur reste monté dans Windows jusqu'au prochain démarrage de la \
                         VM (ou son démontage par l'app)."
                    );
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
                    eprintln!("--guest-uid/--guest-gid : réservés aux VM Linux (virtio-fs)");
                    return Ok(ExitCode::from(2));
                }
                if let Some(b) = backend {
                    let b: fv_config::WindowsShareBackend = match b.parse() {
                        Ok(b) => b,
                        Err(e) => {
                            eprintln!("{e}");
                            return Ok(ExitCode::from(2));
                        }
                    };
                    let ch = manager.set_windows_share_backend(vm, b)?;
                    if ch.samba_missing {
                        println!("{}", fv_core::SAMBA_MISSING);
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
                    println!(
                        "Serveur SMB des dossiers partagés de « {vm} » : {} (rust = fv-smbd, \
                         samba = smbd de Homebrew)",
                        cfg.windows_backend.as_str()
                    );
                    if running {
                        println!("Effectif au prochain démarrage de la VM.");
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(b) = backend {
                let b: fv_config::LinuxShareBackend = match b.parse() {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("{e}");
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
                println!(
                    "Pile des dossiers partagés de « {vm} » : {} (au prochain démarrage : {effective})",
                    cfg.linux_backend.as_str()
                );
                println!(
                    "Propriétaire présenté par virtio-fs : {}:{}",
                    cfg.guest_uid, cfg.guest_gid
                );
                println!(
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
                eprintln!(
                    "mount/unmount : réservé aux VM Linux (Windows : lecteur Z: géré par l'app)"
                );
                return Ok(ExitCode::from(1));
            }
            let mount = matches!(command, ShareCommand::Mount);
            let ok = guest_share_sync(manager, vm, mount);
            return Ok(ExitCode::from(u8::from(!ok)));
        }
        ShareCommand::Status => {
            let st = manager.share_state(vm)?;
            let mount = (st.running && st.forwarded && st.folder.is_some())
                .then(|| reported_mount(manager, vm))
                .flatten();
            if json_out {
                print_json(&json!({
                    "samba_installed": st.samba_installed,
                    "server_available": st.samba_installed,
                    "server": st.server,
                    "folder": st.folder,
                    "drive_letter": st.drive_letter.to_string(),
                    "running": st.running,
                    "forwarded": st.forwarded,
                    "transfer_available": st.running && st.forwarded,
                    "mount": mount.as_ref().map(|m| json!({
                        "ok": m.ok, "letter": m.letter, "message": m.message,
                    })),
                }));
            } else {
                let yn = |b: bool| if b { "oui" } else { "non" };
                let label = match st.server.as_str() {
                    "rust" => "Serveur SMB Ferrovisor (fv-smbd) disponible",
                    "none" => "Serveur SMB nécessaire",
                    _ => "Samba installé",
                };
                if st.server != "none" {
                    println!("{label} : {}", yn(st.samba_installed));
                }
                if !st.samba_installed && st.server != "none" {
                    println!("  {}", fv_core::SAMBA_MISSING);
                }
                if st.running {
                    let availability = if st.forwarded {
                        "disponible"
                    } else if st.samba_installed {
                        "indisponible (redémarrez la VM)"
                    } else {
                        "indisponible (serveur SMB absent)"
                    };
                    println!("Glisser-déposer (partage de transfert) : {availability}");
                    println!("Fichiers de la VM vers le Mac (boîte d'envoi) : {availability}");
                }
                match &st.folder {
                    None => println!("Dossier partagé : aucun"),
                    Some(f) => {
                        let target = if is_linux_vm(manager, vm) {
                            "/media/ferrovisor-Mac".to_string()
                        } else {
                            format!("{}:", st.drive_letter)
                        };
                        println!(
                            "Dossier partagé : {}{} → {target}",
                            f.path.display(),
                            if f.read_only { " (lecture seule)" } else { "" },
                        );
                        if st.running {
                            let stack = if st.virtiofs {
                                "Périphérique virtio-fs"
                            } else {
                                "Redirection SMB"
                            };
                            println!("{stack} dans {engine} : {}", yn(st.forwarded));
                            if !st.forwarded {
                                println!("  (redémarrez la VM pour activer le partage)");
                            }
                        }
                        match &mount {
                            Some(m) => println!(
                                "Montage signalé par l'agent : {} ({}: {})",
                                if m.ok { "monté" } else { "échec" },
                                m.letter,
                                m.message
                            ),
                            None if st.running && st.forwarded => println!(
                                "Montage signalé par l'agent : aucun (agent absent ou assistant de \
                                 session non lancé)"
                            ),
                            None => {}
                        }
                    }
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

struct ConvertArgs {
    to: Option<String>,
    revert: bool,
    discard_backup: bool,
    no_verify: bool,
    drop_snapshots: bool,
    keep_snapshot: Vec<String>,
    gpu: Option<String>,
    dry_run: bool,
    yes: bool,
}

/// `fvctl convert-backend` : conversion, annulation ou validation (phase 11).
fn run_convert_backend(
    manager: &Manager,
    name: &str,
    a: ConvertArgs,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let progress = progress_printer(json_out);
    let say = |s: &str| {
        if !json_out {
            println!("{s}");
        }
    };
    let ask = |q: &str, yes: bool| -> Result<bool, CoreError> {
        if yes {
            return Ok(true);
        }
        confirm_text(q).map_err(CoreError::Convert)
    };
    if a.revert {
        let bk = manager.conversion_backup(name)?.ok_or_else(|| {
            CoreError::Convert(format!("« {name} » n'a pas de conversion à annuler"))
        })?;
        if a.dry_run {
            say(&format!(
                "Annulerait la conversion {} → {} de « {name} »",
                bk.from.label(),
                bk.to.label()
            ));
            return Ok(ExitCode::SUCCESS);
        }
        let q = format!(
            "Revenir au moteur {} pour « {name} » ? Le nouveau disque est supprimé : tout ce qui a \
             été fait dans Windows depuis la conversion est perdu.",
            bk.from.label()
        );
        if !ask(&q, a.yes)? {
            say("Annulé.");
            return Ok(ExitCode::from(2));
        }
        manager.revert_conversion(name, &progress)?;
        if json_out {
            print_json(&json!({ "name": name, "reverted": true, "backend": bk.from.as_str() }));
        } else {
            println!(
                "« {name} » est revenue au moteur {} (disque, configuration, variables UEFI et TPM \
                 d'avant la conversion).",
                bk.from.label()
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    if a.discard_backup {
        let bk = manager.conversion_backup(name)?.ok_or_else(|| {
            CoreError::Convert(format!("« {name} » n'a pas de sauvegarde de conversion"))
        })?;
        let q = format!(
            "Supprimer l'ancien disque de « {name} » ({}) ? Le retour arrière ne sera plus possible \
             et les instantanés abandonnés à la conversion seront perdus pour de bon.",
            human_bytes(bk.old_disk_bytes)
        );
        if !a.dry_run && !ask(&q, a.yes)? {
            say("Annulé.");
            return Ok(ExitCode::from(2));
        }
        if a.dry_run {
            say(&q);
            return Ok(ExitCode::SUCCESS);
        }
        let freed = manager.discard_conversion_backup(name)?;
        if json_out {
            print_json(&json!({ "name": name, "discarded": true, "freed_bytes": freed }));
        } else {
            println!(
                "Ancien disque supprimé ({} libérés) : la conversion est définitive.",
                human_bytes(freed)
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let to = a.to.as_deref().ok_or_else(|| {
        CoreError::Convert(
            "indiquez le moteur cible : --to native (ou --revert / --discard-backup)".into(),
        )
    })?;
    let to = fv_config::BackendKind::parse(to)
        .ok_or_else(|| CoreError::Convert(format!("moteur inconnu : « {to} » (native ou qemu)")))?;
    let gpu_virtio = match a.gpu.as_deref() {
        None => false,
        Some("virtio" | "2d") => true,
        Some(other) => {
            return Err(CoreError::Convert(format!(
                "--gpu « {other} » : seul « virtio » (2D) est proposé à la conversion"
            )))
        }
    };
    // Ctrl-C annule la copie des disques : rien n'est modifié tant que la bascule n'a pas eu lieu.
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opts = fv_core::ConvertOptions {
        verify: !a.no_verify,
        drop_snapshots: a.drop_snapshots,
        keep_snapshots: a.keep_snapshot.clone(),
        gpu_virtio,
        cancel: Some(cancel.clone()),
    };
    let plan = manager.convert_plan(name, to, &opts)?;
    if json_out && a.dry_run {
        print_json(&serde_json::to_value(&plan).unwrap_or_default());
        return Ok(if plan.possible() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }
    if !json_out {
        println!(
            "Conversion de « {name} » : {} → {}",
            plan.from.label(),
            plan.to.label()
        );
        println!(
            "  Disque : {} → {} ({} occupés, {} libres sur le volume)",
            plan.source_disk
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            plan.target_disk
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            human_bytes(plan.source_bytes),
            human_bytes(plan.free_bytes)
        );
        for u in &plan.unchanged {
            println!("  = {u}");
        }
        for c in &plan.changed {
            println!("  ~ {c}");
        }
        for w in &plan.warnings {
            println!("  ! {w}");
        }
        for sn in &plan.snapshots {
            println!(
                "  Instantané {} « {} » : {}",
                sn.id,
                sn.name,
                if sn.keep {
                    "gardé (instantané à froid natif)"
                } else {
                    "abandonné"
                }
            );
        }
        for u in &plan.untracked_snapshots {
            println!("  Instantané du disque sans fiche {u} : abandonné");
        }
    }
    if !plan.possible() {
        return Err(CoreError::Convert(format!(
            "conversion impossible :\n  - {}",
            plan.blockers.join("\n  - ")
        )));
    }
    if a.dry_run {
        say("(simulation : rien n'a été modifié)");
        return Ok(ExitCode::SUCCESS);
    }
    let q = format!(
        "Convertir « {name} » vers {} ? L'ancien disque est conservé (retour : --revert ; validation : --discard-backup).",
        plan.to.label()
    );
    if !ask(&q, a.yes)? {
        say("Annulé.");
        return Ok(ExitCode::from(2));
    }
    // SAFETY: gestionnaire minimal (drapeau atomique) ; un fil relaie le drapeau vers l'annulation.
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as *const () as usize);
    }
    let relay_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let relay = {
        let (cancel, done) = (cancel.clone(), relay_done.clone());
        std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if STOP_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
    };
    let result = manager.convert_backend(name, to, opts, &progress);
    relay_done.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = relay.join();
    let out = result?;
    if json_out {
        print_json(&serde_json::to_value(&out).unwrap_or_default());
    } else {
        println!(
            "« {name} » utilise maintenant le moteur {} (en {:.0} s ; nouveau disque : {}).",
            out.to.label(),
            out.seconds,
            human_bytes(out.new_disk_bytes)
        );
        if !out.kept_snapshots.is_empty() {
            println!(
                "Instantané(s) converti(s) en instantané(s) à froid natif(s) : {}.",
                out.kept_snapshots.join(", ")
            );
        }
        if !out.dropped_snapshots.is_empty() {
            println!(
                "Instantané(s) abandonné(s) : {} (dans le qcow2 d'origine conservé).",
                out.dropped_snapshots.join(", ")
            );
        }
        println!(
            "Ancien disque conservé ({}) dans {} : `fvctl convert-backend {name} --discard-backup` \
             une fois Windows vérifié (les instantanés abandonnés disparaissent alors pour de \
             bon), ou `--revert` pour tout annuler.",
            human_bytes(out.backup_bytes),
            out.backup.display()
        );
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
            Some(f) if f > 0.0 => format!("{} : {:.0} %", p.phase, f.min(1.0) * 100.0),
            _ => p.phase.clone(),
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
        format!("{:.0} Mio", b as f64 / MIB)
    } else {
        format!("{:.1} Gio", b as f64 / (1024.0 * MIB))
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
        SnapshotCommand::List => {
            let list = manager.snapshots(vm)?;
            if json_out {
                print_json(&json!(list.iter().map(snapshot_json).collect::<Vec<_>>()));
            } else if list.is_empty() {
                println!("Aucun instantané.");
            } else {
                println!(
                    "{:<9} {:<28} {:<17} {:<12} {:>9}",
                    "ID", "NOM", "DATE", "TYPE", "MÉMOIRE"
                );
                for e in &list {
                    let local = e.meta.created_at.with_timezone(&chrono::Local);
                    println!(
                        "{:<9} {:<28} {:<17} {:<12} {:>9}{}{}",
                        e.meta.id,
                        e.meta.name,
                        local.format("%d/%m/%Y %H:%M"),
                        match e.meta.kind {
                            fv_core::SnapshotKind::Cold => "à froid",
                            fv_core::SnapshotKind::Live => "avec mémoire",
                        },
                        human_bytes(e.vm_state_bytes),
                        if e.current { "  (état courant)" } else { "" },
                        if e.disk_present {
                            ""
                        } else {
                            "  (disque manquant)"
                        },
                    );
                    if let Some(o) = &e.meta.converted_from {
                        println!("          ({})", o.describe());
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
        } => {
            let snap = if shutdown {
                manager.take_snapshot_after_shutdown(vm, &name, &description, restart, &progress)
            } else {
                manager.take_snapshot(vm, &name, &description, &progress)
            };
            let snap = match snap {
                Ok(s) => s,
                Err(CoreError::LiveUnsupported(m)) => {
                    eprintln!("fvctl : {m}");
                    eprintln!("Relancez avec --shutdown pour arrêter la VM puis prendre un instantané à froid.");
                    return Ok(ExitCode::from(1));
                }
                Err(e) => return Err(e),
            };
            if json_out {
                print_json(&serde_json::to_value(&snap).unwrap_or_default());
            } else {
                println!(
                    "Instantané « {} » pris ({}, id {}).",
                    snap.name,
                    match snap.kind {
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
                        eprintln!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        eprintln!("fvctl : {e}");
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
                println!(
                    "VM « {vm} » revenue à l'instantané « {} »{}.",
                    out.snapshot.name,
                    if out.resumed_memory {
                        " (mémoire rechargée, le système n'a pas redémarré)"
                    } else {
                        ""
                    }
                );
                if let Some(w) = &out.warning {
                    eprintln!("Attention : {w}");
                }
            }
        }
        SnapshotCommand::Delete { snapshot, yes } => {
            if !yes {
                match confirm_text(&format!("Supprimer l'instantané « {snapshot} » ?")) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        eprintln!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            manager.delete_snapshot(vm, &snapshot)?;
            if json_out {
                print_json(&json!({ "snapshot": snapshot, "deleted": true }));
            } else {
                println!("Instantané « {snapshot} » supprimé.");
                let native = manager
                    .get(vm)
                    .is_ok_and(|i| i.config.backend == fv_config::BackendKind::Native);
                if native {
                    println!("(clone APFS du disque supprimé : sa place est rendue.)");
                } else {
                    println!(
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
    println!("Firmware : {fw} ; Secure Boot : {sb}");
    for n in &r.notes {
        println!("           ! {n}");
    }
}

fn print_secure_boot_report(r: &fv_core::SecureBootReport) {
    print_secure_boot_line(r, false);
    println!(
        "Firmware Ferrovisor construit : {}",
        yes_no(r.firmware_available)
    );
    if let Some(v) = &r.vars {
        println!(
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
        println!("Variables UEFI : illisibles ou absentes");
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
            println!(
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
                println!(
                    "Invite BDS à {:.2} s, shell UEFI (Shell>) à {:.2} s après le lancement.",
                    t.bds.as_secs_f64(),
                    t.shell.as_secs_f64()
                );
                if keep {
                    println!("VM conservée dans {}", root.display());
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
            eprintln!("Fin de la console série :\n{tail}");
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
                println!("Dossier des clés : {} (droits 0700)", dir.display());
                if created.is_empty() {
                    println!("Clés Ferrovisor : déjà présentes (inchangées).");
                } else {
                    println!("Clés Ferrovisor créées : {}.", created.join(", "));
                }
                println!(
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
                println!("Dossier des clés : {}", dir.display());
                for i in &items {
                    println!(
                        "  {:<32} {}  {}",
                        i["name"].as_str().unwrap_or(""),
                        if i["present"] == true {
                            "présente"
                        } else {
                            "ABSENTE "
                        },
                        i["sha256"].as_str().map(|s| &s[..16]).unwrap_or("")
                    );
                }
                for m in &msn {
                    println!(
                        "  {:<66} {}",
                        m["name"].as_str().unwrap_or(""),
                        if m["cached_and_verified"] == true {
                            "vérifié"
                        } else {
                            "à télécharger (fvctl keys init)"
                        }
                    );
                }
                for p in &issues {
                    println!("  ! droits : {p}");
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
                println!("Aucune VM.");
            } else {
                println!(
                    "{:<24} {:<14} {:<9} {:>5} {:>9} {:>8}",
                    "NOM", "ÉTAT", "MOTEUR", "VCPU", "MÉMOIRE", "DISQUE"
                );
                let vms_legacy: Vec<String> = vms
                    .iter()
                    .filter(|v| v.config.backend == fv_config::BackendKind::Qemu)
                    .map(|v| v.config.name.clone())
                    .collect();
                for v in vms {
                    println!(
                        "{:<24} {:<14} {:<9} {:>5} {:>6} Mio {:>5} Gio",
                        v.config.name,
                        v.state.to_string(),
                        match v.config.backend {
                            fv_config::BackendKind::Native => "natif",
                            fv_config::BackendKind::Qemu => "à migrer",
                        },
                        v.config.cpus,
                        v.config.memory_mib,
                        v.config.disk_gib
                    );
                }
                let legacy: Vec<&str> = vms_legacy.iter().map(String::as_str).collect();
                if !legacy.is_empty() {
                    println!(
                        "\n{} VM à migrer (elles ne démarrent plus avant conversion) : {}",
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
                println!("VM « {} » créée.", info.config.name);
                print_vm(&info);
            }
        }
        Command::ConvertBackend {
            name,
            to,
            revert,
            discard_backup,
            no_verify,
            drop_snapshots,
            keep_snapshot,
            gpu,
            dry_run,
            yes,
        } => {
            return run_convert_backend(
                &manager,
                &name,
                ConvertArgs {
                    to,
                    revert,
                    discard_backup,
                    no_verify,
                    drop_snapshots,
                    keep_snapshot,
                    gpu,
                    dry_run,
                    yes,
                },
                json_out,
            );
        }
        Command::Start {
            name,
            dry_run,
            no_autokey,
            no_wait,
        } => {
            let opts = StartOptions::default();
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
                eprintln!(
                    "VM « {name} » : installation automatique déjà en cours, reprise de la \
                     surveillance."
                );
                if !no_wait {
                    watch_install(&manager, &name, json_out)?;
                }
            } else {
                if manager.install_phase(&name)? == fv_core::InstallPhase::Finalizing {
                    eprintln!(
                        "L'installation de « {name} » est terminée mais n'a pas été finalisée : \
                         éjection de l'ISO, de l'autounattend et des outils avant le démarrage."
                    );
                }
                let r = manager.start_with(&name, &opts)?;
                if json_out {
                    print_json(&json!({ "name": name, "running": r }));
                } else {
                    println!("VM « {name} » démarrée (fv-vmm pid {}).", r.engine_pid);
                }
                if !no_autokey && manager.needs_autokey(&name)? {
                    // 12 s couvrent l'invite « Press any key to boot from CD » (qui apparaît
                    // dans les premières secondes) sans atteindre l'interface de l'installateur,
                    // où des appuis sur Espace actionneraient des boutons.
                    eprintln!(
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
                println!("VM « {name} » arrêtée (méthode : {how}).");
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
                        println!(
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
                        println!("Carte {} retirée de « {vm} ».", nic_index(n) + 1);
                    }
                }
                NicCommand::Set { n, network } => {
                    manager.vm_nic_set(&vm, nic_index(n), &network)?;
                    if !json_out {
                        println!(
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
                        println!(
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
                println!("ISO d'installation et média unattend retirés de « {name} ».");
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
                println!("Son de « {name} » : {}", if on { "actif" } else { "coupé" });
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
                        eprintln!(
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
                println!("GPU de « {name} » : {label} (effet au prochain démarrage)");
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
                println!("Capture enregistrée : {}", abs.display());
            }
        }
        Command::SendKey { name, keys } => {
            manager.send_keys(&name, &keys)?;
            if json_out {
                print_json(&json!({ "name": name, "keys": keys }));
            } else {
                println!("Touches envoyées : {}", keys.join(" + "));
            }
        }
        Command::Delete { name, yes } => {
            manager.get(&name)?;
            if !yes {
                match confirm(&name) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        eprintln!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            manager.delete(&name)?;
            if json_out {
                print_json(&json!({ "name": name, "deleted": true }));
            } else {
                println!("VM « {name} » supprimée.");
            }
        }
        Command::Tools { command } => match command {
            ToolsCommand::Fetch { from } => {
                let iso = manager.fetch_tools(from.as_deref())?;
                if json_out {
                    print_json(&json!({ "virtio_win_iso": iso }));
                } else {
                    println!("ISO virtio-win en cache : {}", iso.display());
                }
            }
            ToolsCommand::Attach { vm, from } => {
                if !json_out && !manager.get(&vm)?.config.is_linux() {
                    eprintln!("Préparation du média (le premier téléchargement pèse ~880 Mo)...");
                }
                let info = manager.attach_tools(&vm, from)?;
                if json_out {
                    print_json(&vm_json(&info));
                } else if info.config.is_linux() {
                    println!(
                        "Média FVTOOLS-LINUX attaché à « {vm} » (pris en compte au prochain \
                         démarrage de la VM)."
                    );
                    println!(
                        "Dans la VM, en root : mount -o ro /dev/disk/by-label/FVTOOLS-LINUX /mnt \
                         && /mnt/fv-agent install ; umount /mnt"
                    );
                } else {
                    let how = if info.state == fv_backend::VmState::Running {
                        "branché à chaud"
                    } else {
                        "pris en compte au prochain démarrage"
                    };
                    println!("Média des outils attaché à « {vm} » ({how}).");
                    println!("Dans Windows, ouvrez le lecteur FV_TOOLS et lancez Installer.cmd.");
                }
            }
            ToolsCommand::Detach { vm } => {
                let info = manager.detach_tools(&vm)?;
                if json_out {
                    print_json(&vm_json(&info));
                } else {
                    println!("Média des outils retiré de « {vm} ».");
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
                    println!(
                        "virtio-win {} en cache : {} ({})",
                        st.virtio_win_version,
                        yn(st.virtio_win_cached),
                        st.virtio_win_iso.display()
                    );
                    println!(
                        "Média des outils construit : {} ({}, générateur v{})",
                        yn(st.tools_iso_built),
                        st.tools_iso.display(),
                        st.generator_version
                    );
                    if attached.is_empty() {
                        println!("Attaché à : aucune VM");
                    } else {
                        println!("Attaché à : {}", attached.join(", "));
                    }
                }
            }
        },
        Command::Snapshot { vm, command } => return run_snapshot(&manager, &vm, command, json_out),
        Command::Clone {
            vm,
            new_name,
            keep_snapshots,
            fresh_tpm,
        } => {
            let progress = progress_printer(json_out);
            let info = manager.clone_vm(
                &vm,
                &new_name,
                fv_core::CloneOptions {
                    keep_snapshots,
                    fresh_tpm,
                },
                &progress,
            )?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                println!("VM « {vm} » clonée sous « {new_name} ».");
                if info.config.is_linux() {
                    let b = fv_config::VmBundle::at(&info.path);
                    match fv_config::CloneIdentityRequest::read(&b.clone_identity_request()) {
                        Some(r) => {
                            println!(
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
                            println!(
                                "(appliqué par l'agent invité : sans agent, ou avec un agent \
                                 ancien, mettez-le à jour avec `fvctl agent {new_name} update`)"
                            );
                        }
                        None => println!(
                            "Le clone garde le nom de machine et l'identifiant machine de \
                             l'original : changez-les si les deux VM se côtoient sur un même réseau."
                        ),
                    }
                } else {
                    println!(
                        "Windows est en double (même nom de machine et même SID) : à éviter si les \
                         deux VM rejoignent un même domaine."
                    );
                }
                if fresh_tpm {
                    println!(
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
                        println!("Aucun média cidata : première configuration terminée et média détaché.");
                    } else if st.finished {
                        println!("Média cidata présent ; première configuration terminée : il sera détaché à l'arrêt ou au prochain démarrage.");
                    } else {
                        println!("Média cidata présent ; première configuration non terminée (ou non signalée par l'agent) : il est conservé.");
                    }
                }
                CidataCommand::Detach { force } => {
                    if manager.finish_cidata(&vm, force)? {
                        println!("Média cidata détaché et supprimé.");
                    } else if !st.attached {
                        println!("Rien à faire : pas de média cidata.");
                    } else {
                        eprintln!("Média conservé : la première configuration n'est pas signalée comme terminée (--force pour passer outre, après vérification).");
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
                println!("{}", i.message());
                if let (Some(k), Some(r)) = (&i.kernel, &i.initrd) {
                    println!("Noyau    : {k}\nInitrd   : {r}");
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
                    match (&c.path, c.ok) {
                        (Some(p), true) => println!("[ok]       {:<24} {}", c.name, p.display()),
                        (None, true) if c.name.starts_with("VM à migrer") => println!(
                            "[à migrer] {:<24} {}",
                            c.name,
                            c.hint.as_deref().unwrap_or("")
                        ),
                        (None, true) => println!(
                            "[absent]   {:<24} {}",
                            c.name,
                            c.hint.as_deref().unwrap_or("")
                        ),
                        _ => println!(
                            "[manquant] {:<24} {}",
                            c.name,
                            c.hint.as_deref().unwrap_or("")
                        ),
                    }
                }
                if all_ok {
                    println!("Tout est en ordre.");
                } else {
                    println!("Des éléments manquent : corrigez-les avant de démarrer une VM.");
                    // Même règle que le bandeau « Outils manquants » de l'app (étape 19h).
                    let missing: Vec<&str> = checks
                        .iter()
                        .filter(|c| !c.ok)
                        .map(|c| c.name.as_str())
                        .collect();
                    let command = fv_backend::missing_tools_command(&missing);
                    if !command.is_empty() {
                        println!("Commande suggérée : {command}");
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
    eprintln!("fvctl : relance impossible ({err}), composants de l'app peut-être introuvables");
}

fn main() -> ExitCode {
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
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            if json_out {
                eprintln!("{}", json!({ "error": e.to_string() }));
            } else {
                eprintln!("fvctl : {e}");
            }
            ExitCode::from(1)
        }
    }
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
