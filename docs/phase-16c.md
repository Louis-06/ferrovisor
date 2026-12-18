# Étape 16c : agent invité Linux

Suite de `phase-16b.md`. Tout sur le moteur natif `fv-vmm`. Essais réels dans `~/Library/Application Support/Ferrovisor-tests`
(images du cache, VM `t16c-*` supprimées à la fin ; `base-sb` n'a servi que de modèle de clone).

## 1. Ce qui a été fait

| Élément | Détail |
|---|---|
| `guest/fv-agent-core` (nouveau) | Partagé avec l'agent Windows, sans changement de comportement : `UpdateAssembly` et contrôle ELF AArch64, `exec::collect` (délai, sortie limitée à 256 Kio, code de sortie), réponses « session absente », texte de l'unité systemd. 11 tests. |
| `guest/fv-agent-linux` (nouveau) | Binaire statique `aarch64-unknown-linux-musl` (924 Ko, rust-lld, `+crt-static`, `.cargo/config.toml` limité à cette cible). Service systemd root qui possède `/dev/virtio-ports/io.github.ferrovisor.agent.0` (lien udev, repli sur `/sys/class/virtio-ports`). Ping/version, `Info`, `Exec` (`sh -c`, groupe de processus tué au délai), arrêt et redémarrage (`systemctl poweroff|reboot`, repli `shutdown`), `Diagnose`, mise à jour par l'hôte, reconnexion toutes les 2 s, trames invalides ignorées. 21 tests. |
| Installateur intégré | `fv-agent install [--force] [--no-start]`, `uninstall`, `status`, `secure-console`, `version`. Version comparée (plus ancienne : remplacée ; identique : rien ; plus récente : gardée sans `--force`). |
| Médias | `cidata.iso` contient l'agent et un `runcmd` d'installation (choix : un seul lecteur, fonctionne sans Internet, suit les clones). Média **FVTOOLS-LINUX** (ISO par `fv-image`) via `fvctl tools attach <vm>` pour une VM existante. |
| Protocole | `Info`, champ `os` dans `Hello`. Les anciens agents Windows (sans `os`) restent reconnus. |
| Arrêt | `Manager::stop_via_agent` (agent d'abord, ACPI en repli) utilisé par `fvctl stop` et par l'app ; `fvctl` affiche la méthode. |
| `fvctl` | `fvctl agent <vm> info` (nouveau, `--json`), `status` et `update` selon le système, message de clone Linux, instructions de `tools attach` pour Linux. |
| App | Fiche de VM Linux : état de l'agent, distribution, noyau, nom d'hôte, IP ; libellé du clavier sans « Windows » ; messages d'agent neutres. |
| Build | `scripts/build-guest-linux.sh` (erreur claire si la cible Rust manque) ; `scripts/build-app.sh` embarque `fv-agent-linux`. |

## 2. Essais réels (moteur natif, VM de 2 vCPU / 2 Gio, `fvctl create --os linux --distro <d> --cloud`)

Délai « agent » : de `fvctl start` au premier `Pong`, premier démarrage (cloud-init compris).

| | Kali | Fedora 45 | Debian 13 | Ubuntu 26.04 |
|---|---|---|---|---|
| Création (s) | 8,5 | 2,7 | 2,4 | 6,5 |
| Agent connecté au 1er démarrage (s) | 7,0 | 9,6 | 4,9 | 7,5 |
| Ping (ms) | 55 | 55 | 53 | 50 |
| IP de `info` = bail vu par `fvctl network leases` | oui | oui | oui | oui |
| exec (sortie, `exit 7`, délai 2 s) | ok, 7, délai | ok, 7, délai | ok, 7, délai | ok, 7, délai |
| `fvctl stop` par l'agent (s) | 5,2 | 3,1 | 2,9 | 3,9 |
| Agent revenu après redémarrage (s) | 6,4 | 7,1 | 5,0 | 5,1 |
| Mémoire de l'agent (RSS) | 984 Kio | 984 Kio | 984 Kio | 988 Kio |
| `systemctl is-active` / `is-enabled` | active / enabled | idem | idem | idem |

- **Fedora** : `getenforce` = Enforcing (et `sestatus` : politique ciblée, mode enforcing), binaire `bin_t`, unité `systemd_unit_file_t`,
  service `unconfined_service_t`, `ausearch -m avc` : aucune correspondance, aucun refus AVC dans le journal. Une mise à jour d'agent
  par l'hôte (binaire de taille différente) remplace l'exécutable en gardant le contexte `bin_t` et redémarre le service.
- **Kali** : après `fv-agent secure-console` (lancé par cloud-init au premier démarrage), plus d'`autologin` ; la console série affiche
  `t16c-kali login:`. Essais : `root` sans mot de passe, `-f root`, `root`/`kali`, `louis`/mauvais mot de passe sont refusés ;
  `louis` avec son mot de passe ouvre une session (uid 1000, groupe sudo). Les 3 autres distributions n'ont aucune surcharge d'autologin
  (`secure-console --check` : 0). Le service getty reste actif.
- **Mise à jour** : refus d'un fichier non ELF, d'un ELF x86-64 (« architecture ELF 62 au lieu d'AArch64 »), de `fv-agent.exe` ; l'agent
  reste joignable après chaque refus.
- **Installation manuelle** (VM Debian créée sans agent embarqué, `fvctl tools attach`, redémarrage) : `mount -o ro /dev/disk/by-label/FVTOOLS-LINUX /mnt && /mnt/fv-agent install`
  démarre l'agent, qui se connecte sans autre action ; un second `install` répond « déjà à jour » ; `fv-agent uninstall` supprime
  l'unité et le binaire, arrête le service (`inactive`, `not-found`) et l'agent ne répond plus.
- **Clone** (Fedora arrêtée, `fvctl clone`) : agent connecté en 6 s, `info` et `exec` fonctionnent, SELinux Enforcing.
  Le clone garde le nom d'hôte de l'original (noté dans le message de `fvctl clone`).

## 3. Non-régression Windows

Clone de `base-sb` (jamais démarrée), `convert-backend --to native`, `tools detach` (l'ISO des outils n'est pas dans le cache de test, le
démarrage la réclamait), démarrage : agent connecté (ancien agent, sans champ `os`, reconnu comme Windows) en 8 s ; `exec` (sortie, code 3) et délai
corrects ; `fvctl agent update --exe target/guest/fv-agent.exe` : agent remplacé et redémarré (empreinte 9947f2e0…), `exec` et `ping` ensuite ;
`agent info` (repli sur l'identité du Hello) ; `fvctl stop` : arrêt par l'agent en 4,1 s. Clone supprimé.

## 4. Critères

- `cargo fmt --all --check`, `cargo clippy --workspace --exclude fv-display --all-targets -- -D warnings` et clippy de l'agent Linux
  pour sa cible : sans avertissement.
- `FV_VMM_REQUIRE=1 cargo test --workspace --exclude fv-display` : tout passe ; `swift test` x3 : passe ; `scripts/build-app.sh` réussit.
- Tests ajoutés : proto (aller-retour, champs absents, `os`), `fv-agent-core`, `fv-agent-linux` (installation dans une racine temporaire,
  versions, console, trames invalides, exec), média FVTOOLS-LINUX, `runcmd` d'installation, arguments du moteur natif, dialogue d'hôte avec un agent Linux factice.

## 5. Limites

- Pas de synchronisation d'horloge (non prévue par le protocole), pas de transfert de fichiers (16e), assistant de session non écrit (16d).
- Mise à jour authentifiée par SHA-256, taille et architecture seulement.
- Les images Kali ouvrant une session sans mot de passe : seules les VM créées par Ferrovisor sont corrigées ; une VM Kali existante l'est
  après `fv-agent secure-console` (manuel).
- Non vérifié : Linux x86 (hors périmètre), Alpine (OpenRC, pas de systemd : l'installateur refuse proprement), mise à jour d'un agent en cours de reboot.
