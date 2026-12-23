English version: [ARCHITECTURE.md](en/ARCHITECTURE.md)

# Ferrovisor — Architecture

Ferrovisor est un logiciel de virtualisation open source pour Mac Apple Silicon,
centré sur Windows 11 ARM en invité, avec l'objectif d'une expérience intégrée
(mode Cohérence, partage, 3D, snapshots).

## Principes

- **Rust partout où c'est possible** : hyperviseur, périphériques, stockage, outils invité.
- **Swift/SwiftUI uniquement pour l'interface macOS** (fenêtres, Metal, intégration système).
- **Un seul moteur** : le trait `Backend` isole l'app du moteur d'exécution (et permet des doublures dans
  les tests). `NativeBackend` est le seul implémenteur de production : `fv-vmm`, notre propre VMM Rust sur
  Hypervisor.framework. QEMU a été retiré à l'étape 17j (`docs/plan-retrait-qemu.md`) ; une ancienne VM
  `backend:"qemu"` reste lisible et listée « ancien moteur » ; seule la version 1.0.0-alpha.1 sait la convertir.
- **Pont Rust ↔ Swift** via UniFFI.

![Windows 11 ARM exécuté par fv-vmm et affiché par l'application SwiftUI](images/windows-desktop.png)

## Carte des composants

| Crate / dossier          | Langage | Rôle |
|--------------------------|---------|------|
| `crates/fv-config`       | Rust    | Modèle de configuration d'une VM, bundle `.fvm` sur disque |
| `crates/fv-tpmd`         | Rust    | TPM 2.0 virtuel (libtpms + OpenSSL statiques), protocole de swtpm ; remplace swtpm |
| `crates/fv-backend`      | Rust    | Trait `Backend`, moteur natif (pilote `fv-vmm`, TPM `fv-tpmd`, protocole de contrôle QMP, relais d'agent, partage `fv-smbd`) |
| `crates/fv-display`      | Rust    | Client RFB (VNC), framebuffer partagé, table de touches macOS → XT |
| `crates/fv-core`         | Rust    | Façade haut niveau : créer/lister/démarrer/arrêter des VM, lien `AgentLink` vers l'agent invité |
| `crates/fv-agent-relay`  | Rust    | Relais hôte du canal de l'agent (un processus par VM, multi-clients) ; logique dans `fv-backend::relay` |
| `crates/fv-agent-proto`  | Rust    | Protocole JSON hôte ↔ agent (une ligne par message) |
| `crates/fv-ffi`          | Rust    | Bindings UniFFI exposés à Swift |
| `crates/fvctl`           | Rust    | CLI de pilotage (tests et scripts) |
| `app/`                   | Swift   | Application macOS SwiftUI |
| `guest/fv-agent`         | Rust    | Agent Windows : service `FerrovisorAgent` (`--service`) + assistant de session |
| `crates/fv-vmm`          | Rust    | Hyperviseur maison sur Hypervisor.framework : Windows et Linux, périphériques virtio, 3D (débuts : `docs/phase-10.md`) |
| `crates/fv-smbd`         | Rust    | Serveur SMB du dossier partagé (remplace Samba) |
| `crates/fv-net`, `fv-net-proto`, `fv-net-helper*` | Rust | Réseaux virtuels (DHCP, DNS, pare-feu, capture, tunnels) et assistant privilégié des ponts |
| `crates/fv-image`, `fv-catalog` | Rust | Lecture des images disque (qcow2, ISO) et catalogue des images Linux |
| `crates/fv-agent-linux`  | Rust    | Agent des VM Linux |

## Stockage d'une VM

`~/Library/Application Support/Ferrovisor/VMs/<nom>.fvm/`

```
config.json     configuration (fv-config)
disk.raw        disque système (fichier brut creux) ; une VM de l'ancien moteur a encore
                disk.qcow2, que Ferrovisor ne modifie pas
efi-vars.fd     variables UEFI (copie du gabarit EDK2, 64 Mio)
tpm/            état du TPM 2.0 émulé (format swtpm, lu par fv-tpmd)
snapshots/      instantanés : <id>/{meta.json, efi-vars.fd, tpm/, config.json} ; le disque est cloné
                (APFS) à côté, `current` = état courant
run/            sockets et PID à l'exécution (qmp.sock, tpm.sock, vnc.sock, agent.sock,
                agent-engine.sock, *.pid dont engine.pid et agent-relay.pid)
logs/           journaux fv-vmm (vmm.log) / TPM (fv-tpmd) / relais d'agent
conversion-backup/  sauvegarde d'une conversion de moteur (pour `--revert`)
```

Hors des bundles, `~/Library/Application Support/Ferrovisor/` (ou `$FV_HOME`) contient aussi
`cache/` (ISO virtio-win téléchargée) et `tools/` (média « Outils Ferrovisor » généré).

## Canal de l'agent invité (phase 3b)

```
 Windows                                         Mac (hôte)
 ┌──────────────────────────────┐
 │ service FerrovisorAgent      │  port virtio-série       ┌────────────┐ agent-engine.sock ┌─────────────────┐
 │ (LocalSystem, fv-agent       │◄────────────────────────►│   fv-vmm   │◄───────────────►│ fv-agent-relay  │
 │  --service)                  │  io.github.ferrovisor.   │ (client,   │  reconnect-ms   │ (1 par VM,      │
 │       ▲ tube nommé           │  agent.0                 │ reconnecte)│                 │  détaché)       │
 │       ▼ \\.\pipe\FerrovisorAgent│                          └────────────┘                 └──┬────┬─────────┘
 │ assistant (fv-agent, session)│                                                      agent.sock │    │ (multi-clients)
 └──────────────────────────────┘                                                         app ◄───┘    └──► fvctl
```

- `fv-vmm` est **client** du relais (socket `<run>/agent-engine.sock`, reconnexion automatique) ;
  le relais écoute aussi `run/agent.sock` pour autant de clients hôtes que nécessaire (l'app et
  `fvctl` fonctionnent en même temps). Il diffuse l'invité vers tous, transmet les clients vers
  l'invité, mémorise le dernier `Hello` pour le rejouer aux nouveaux clients. Lancé détaché avec
  la VM (comme `fv-tpmd`, `run/agent-relay.pid`), arrêté avec elle, et s'arrête seul si `fv-vmm` disparaît.
- Côté Windows, le pilote vioserial réserve le port aux administrateurs et à SYSTEM : un service
  LocalSystem le possède ; un assistant non élevé dans la session de l'utilisateur fait tout ce
  qui exige la session (presse-papiers, résolution, échelle, montage SMB visible dans l'Explorateur).
- Détails, constats et procédure de mise à jour : `docs/phase-3b.md`.
- Glisser-déposer Mac → Windows (partage de transfert Samba + `DoDragDrop` dans l'assistant) :
  `docs/phase-4a.md` (fenêtre de départ, chien de garde et **mise à jour de l'agent depuis
  l'hôte** : `fvctl agent <vm> update`, automatique dans l'app).

## Roadmap

0. Socle : workspace Rust, premier moteur (QEMU, retiré en 17j), CLI, app SwiftUI, installation de Windows 11 ARM.
1. Hyperviseur Rust natif : boot Linux, puis Windows 11 (UEFI, TPM, NVMe/virtio, réseau).
2. Outils invité : presse-papiers, résolution dynamique/Retina, dossiers partagés, glisser-déposer.
3. Snapshots, clones, réseau avancé.
4. Mode Cohérence.
5. Passthrough USB (phase 9 : `usb-host`, branchement à chaud, règles ; `docs/phase-9.md`) : abandonné et retiré à l'étape 17b. Remplacé à l'étape 28j par la bibliothèque `fv-usb` (manettes, disques, appareils sans pilote macOS).
6. Accélération 3D (pilote WDDM → Metal).
