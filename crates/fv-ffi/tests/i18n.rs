//! Traduction de messages représentatifs du cœur, tels que `fv-ffi` les rend à l'app.

#[test]
fn messages_du_coeur_en_anglais() {
    let cases: &[(&str, &str)] = &[
        ("VM « Arrêtée » introuvable", "VM “Arrêtée” not found"),
        (
            "une VM nommée « réseau » existe déjà",
            "A VM named “réseau” already exists",
        ),
        (
            "la VM « En attente » est en cours d'exécution ; arrêtez-la d'abord",
            "VM “En attente” is running; stop it first",
        ),
        (
            "instantané « Terminé » introuvable",
            "Snapshot “Terminé” not found",
        ),
        (
            "réseau : réseau « Pont » inconnu",
            "Network: Unknown network “Pont”",
        ),
        (
            "Secure Boot : firmware Ferrovisor introuvable : construisez-le avec scripts/build-firmware.sh",
            "Secure Boot: Ferrovisor firmware not found: build it with scripts/build-firmware.sh",
        ),
        (
            "nom de VM invalide « ../x » : 1 à 64 caractères parmi A-Z a-z 0-9 espace _ -",
            "invalid VM name “../x”: 1 to 64 characters among A-Z a-z 0-9 space _ -",
        ),
        (
            "création de /tmp/réseau : permission denied",
            "could not create /tmp/réseau: permission denied",
        ),
        ("Personnalisé (1 règle)", "Custom (1 rule)"),
        ("Personnalisé (3 règles)", "Custom (3 rules)"),
        ("Personnalisé (0 règle)", "Custom (0 rules)"),
        (
            "2 paquets retardés · 1 perdu volontairement",
            "2 packets delayed · 1 dropped on purpose",
        ),
        (
            "Sortant · Bloquer · TCP · 10.0.0.0/8 · ports 80,443",
            "Outbound · Block · TCP · 10.0.0.0/8 · ports 80,443",
        ),
        ("En marche · 10.0.1.5", "Running · 10.0.1.5"),
        ("sortie imposée · Arrêtée", "forced egress · Arrêtée"),
        ("Utilisé par : Pont, Interne.", "Used by: Pont, Interne."),
        (
            "La carte 1 porte le tunnel « web » : supprimez-le d'abord.",
            "Adapter 1 carries the tunnel “web”: delete it first.",
        ),
        (
            "« Démarrage… » est en marche : arrêtez-la pour ajouter une carte. Le réseau d'une carte ne change pas à chaud.",
            "“Démarrage…” is running: stop it to add an adapter. A network adapter's network can't be changed live.",
        ),
        (
            "Téléchargement : 1.0 GiB sur 2.0 GiB (50 %) · 5 MiB/s · reste 3 min 0 s",
            "Downloading: 1.0 GiB of 2.0 GiB (50%) · 5 MiB/s · 3 min 0 s left",
        ),
        (
            "Erreur : port occupé (2 relances)",
            "Error: port occupé (2 restarts)",
        ),
        (
            "installation automatique de Linux : l'installateur a démarré (disque, réseau, paquets), environ 10 % (1 min 02 s)",
            "Automatic installation of Linux: Installer started (disk, network, packages), about 10% (1 min 02 s)",
        ),
        (
            "le moteur natif (fv-vmm) ne pourrait pas démarrer sur ce Mac, il manque : firmware",
            "The native (fv-vmm) engine could not start on this Mac. Missing: firmware",
        ),
        (
            "Impossible de copier les fichiers depuis Windows",
            "Couldn't copy the files from Windows",
        ),
        (
            "l'agent a quitté la Cohérence (message invalide : x)",
            "The guest agent left Coherence (Invalid message: x)",
        ),
        (
            "connexion à l'écran : bannière RFB invalide",
            "Screen connection: invalid RFB banner",
        ),
        (
            "mémoire invalide : 90000 Mio (attendu entre 1 et 24576 Mio, soit 75 % de la RAM de l'hôte)",
            "invalid memory: 90000 MiB (expected between 1 and 24576 MiB, i.e. 75% of the host's RAM)",
        ),
        ("Câble débranché", "Cable unplugged"),
        ("Pare-feu : Personnalisé (2 règles)", "Firewall: Custom (2 rules)"),
    ];
    let catalog = fv_i18n::shipped().expect("dictionnaire lisible");
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(fr, en)| {
            let got = catalog.translate(fr, 0);
            (got != *en).then(|| format!("{fr}\n  obtenu  : {got}\n  attendu : {en}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
