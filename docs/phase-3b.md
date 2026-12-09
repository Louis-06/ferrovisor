# Phase 3b — Fiabilisation du canal de l'agent

Objectif : un canal hôte ↔ agent qui marche sans manipulation (pas de « lancer en administrateur »,
app et `fvctl` en même temps) et dont aucun message ne peut bloquer la lecture.

## Constats (tests réels sur la VM Windows 11 ARM, virtio-win 0.1.302)

1. **Accès refusé non élevé.** L'agent lancé normalement dans la session (clé Run, double-clic)
   échoue à `CreateFileW(\\.\Global\io.github.ferrovisor.agent.0)` avec le code 5
   (`ERROR_ACCESS_DENIED`), en boucle. Lancé « en tant qu'administrateur », il ouvre le port et
   répond au ping : le pilote vioserial ne donne l'accès qu'aux administrateurs et à SYSTEM.
2. **Un seul client hôte à la fois.** QEMU (chardev socket serveur) n'accepte qu'un client ;
   après un client, des connexions ont été refusées (`ECONNREFUSED`) tant que le descripteur
   accepté restait ouvert, y compris avec l'agent invité en train de lire. L'app Ferrovisor se
   reconnecte seule et a probablement tenu le lien pendant une partie de ces tests : on ne
   conclut pas à un bogue de QEMU. Vérification faite pour cette phase, **sans invité**, sur
   QEMU 11.1.4 avec l'ancienne ligne `server=on,wait=off` (VM de test 1 vCPU / 1 Gio) :
   - un client qui se connecte puis se ferme (inactif 3 s, avec 50 lignes envoyées, ou fermeture
     brutale `SO_LINGER 0`) est suivi d'une **nouvelle connexion acceptée** ;
   - il existe seulement une fenêtre de quelques ms juste après la fermeture où `connect`
     renvoie `ECONNREFUSED` (deux connexions successives sans délai : la deuxième échoue
     — « 0 ok, 1 refusé, 2 ok, 3 refusé ») ;
   - un second client connecté pendant que le premier est ouvert entre dans la file d'attente du
     noyau mais n'est pas servi tant que le premier ne part pas.
   Le blocage permanent observé dans Windows n'est donc **pas reproduit** sans invité ; il
   n'est pas expliqué (client de l'app, ou comportement propre à un port virtio ouvert côté
   invité ?). La vraie contrainte, elle, est établie : **QEMU ne sert qu'un client à la fois**, et
   deux clients hôtes se gênent. D'où le relais.
3. **Diagnose ne répond jamais** (ping répond). Le diagnostic s'exécutait sur le fil de lecture
   du port : un appel système bloquant dans une section figeait ce fil sans réponse. Les
   suspects sont les appels qui parlent au pilote d'affichage (`CreateDCW`,
   `D3DKMTOpenAdapterFromHdc`, `D3DKMTEscape` du pilote viogpudo) et `QueryDisplayConfig` /
   `DisplayConfigGetDeviceInfo` ; le coupable exact n'est pas identifié et se verra dans le
   nouveau rapport (section marquée « délai dépassé »).

## Conception

### A. Service Windows + assistant de session

`fv-agent.exe` a deux rôles :

- `fv-agent.exe --service` — service `FerrovisorAgent` (LocalSystem, démarrage automatique,
  redémarrage automatique en cas d'échec via `sc failure`). API de service par windows-sys
  (`StartServiceCtrlDispatcherW`, `RegisterServiceCtrlHandlerExW`, `SERVICE_CONTROL_STOP`,
  `SHUTDOWN`, `SESSIONCHANGE`). Il possède le port virtio-série, traite `Ping`, `Shutdown`,
  `Hello` (sans assistant) et la partie système de `Diagnose`, relaie le reste. Journal :
  `%ProgramData%\Ferrovisor\service.log`.
- `fv-agent.exe` (sans argument) — assistant, dans la session de l'utilisateur, non élevé :
  presse-papiers, résolution et échelle (sur un fil dédié, jamais sur le fil de lecture),
  montage SMB (`WNetAddConnection2W`, visible dans l'Explorateur), diagnostic de la session.
  Instance unique par session (`Local\FerrovisorAgent`), se reconnecte au service toutes les 2 s.
  Journal : `%LOCALAPPDATA%\Ferrovisor\agent.log`.

**Tube nommé** `\\.\pipe\FerrovisorAgent`, une ligne JSON par message (même protocole). ACL SDDL
`D:(A;;GA;;;SY)(A;;GRGW;;;IU)` (SYSTEM + utilisateurs interactifs), clients distants refusés,
première instance créée avec `FILE_FLAG_FIRST_PIPE_INSTANCE` (anti-squat). Un seul assistant :
le plus récent remplace l'ancien. Le service n'accepte que la session de la console active (le
tube étant ouvert aux « IU », un autre utilisateur interactif ne peut pas se faire passer pour
l'assistant et recevoir presse-papiers ou identifiants de montage).

**Routage** (`guest/fv-agent/src/logic.rs::route_host_message`, testé sur l'hôte) :

| Message de l'hôte | Avec assistant | Sans assistant |
|---|---|---|
| `Ping` | service : `Pong` | idem |
| `Shutdown` | service (`ExitWindowsEx`) | idem |
| `Diagnose` | service + assistant, rapports fusionnés | service seul, raison de l'absence indiquée |
| `Hello` | transmis (l'assistant répond avec l'utilisateur) | service : `Hello` (utilisateur de la console) |
| `ClipboardSet` | assistant | `Log` Warn explicite |
| `SetResolution` / `SetDisplayScale` | assistant | `ResolutionResult` / `ScaleResult` en échec + `Log` |
| `MountShare` / `UnmountShare` | assistant | `MountResult { ok: false, message }` |

`Hello` : envoyé par le service à l'ouverture du port, complété par celui de l'assistant à sa
connexion (utilisateur) ; la session est indiquée par un `Log` à la connexion de l'assistant
(le protocole n'a pas de champ « session »).

**Lancement de l'assistant par le service** : `WTSGetActiveConsoleSessionId`,
`WTSQueryUserToken`, jeton lié (`TokenLinkedToken`) si le jeton est élevé
(`TokenElevationTypeFull`) — jamais d'assistant élevé —, `DuplicateTokenEx` en jeton primaire,
`CreateEnvironmentBlock`, `CreateProcessAsUserW` sur `winsta0\default`. Déclenché au démarrage,
sur `SESSION_LOGON` / connexion console / déverrouillage (`SERVICE_CONTROL_SESSIONCHANGE`) et
par un filet toutes les 3 s (au plus un lancement par 15 s, jamais si un assistant est connecté
ou si le processus lancé tourne). La clé Run `HKLM\…\Run\FerrovisorAgent` reste comme filet
supplémentaire ; l'instance unique par session évite les doublons.

**Installer.cmd** (élevé, idempotent) : `sc stop` + `taskkill` + `sc delete` de l'ancien service
et des anciennes instances, copie dans `%ProgramFiles%\Ferrovisor`, clé Run, puis
`sc create FerrovisorAgent binPath= "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\" --service" start= auto obj= LocalSystem DisplayName= "Ferrovisor Agent"`,
`sc failure FerrovisorAgent reset= 86400 actions= restart/5000/restart/5000/restart/30000`,
`sc start`. `Desinstaller-agent.cmd` arrête et supprime le service, tue les instances, retire la
clé Run et le dossier. `GENERATOR_VERSION` passe à 4 (le média est régénéré).

### B. Relais hôte par VM

`fv-agent-relay <bundle>` (binaire du workspace, logique et tests dans `fv-backend::relay`) :

- lancé par `QemuBackend::start` après swtpm et avant QEMU, détaché (`setsid`), journal
  `logs/agent-relay.log`, pid `run/agent-relay.pid` ; le démarrage attend les deux sockets et le
  pid ;
- écoute `run/agent-qemu.sock` (QEMU ; la connexion la plus récente remplace l'ancienne) et
  `run/agent.sock` (clients hôtes, nombre quelconque) ; sockets en 0600 ;
- diffuse chaque ligne de l'invité à tous les clients, transmet chaque ligne client à l'invité
  (perdue si QEMU n'est pas connecté) ; mémorise le dernier `Hello` et le rejoue à tout nouveau
  client (oublié quand la connexion de QEMU tombe) ; un client lent (file de 512 lignes pleine ou
  écriture > 5 s) est déconnecté sans gêner les autres ;
- s'arrête sur SIGTERM/SIGINT, ou seul quand le processus de `qemu.pid` a disparu (ou n'est
  jamais apparu après 60 s) ; retire sockets et pid ; `stop` et `status` l'arrêtent aussi
  (orphelin) ;
- le binaire se trouve par `FV_AGENT_RELAY`, sinon à côté de l'exécutable courant (fvctl ;
  `Ferrovisor.app/Contents/MacOS/fv-agent-relay`, copié et signé par `scripts/build-app.sh`).

**QEMU** : `-chardev socket,id=fvagent,path=<run>/agent-qemu.sock,reconnect-ms=1000`
(QEMU 11.1.4 : l'option s'appelle `reconnect-ms` ; `-chardev socket,help` la liste) ; le
`virtserialport` est inchangé. Le chemin `agent-qemu.sock` est ajouté à la vérification de
longueur des sockets (103 octets sur macOS).

`AgentLink` (fv-core), l'app (FFI) et `fvctl` ne changent pas de protocole : ils se connectent
à `run/agent.sock`. Un `Hello` rejoué déclenche leur demande de montage (idempotente côté
assistant).

### C. Diagnose non bloquant

- Le service ne bloque jamais le fil de lecture du port : `Ping` et les réponses d'échec sont
  immédiats ; `Diagnose` et `Shutdown` ont leur fil ; côté assistant, résolution/échelle passent
  par un fil de travail, montage et diagnostic ont chacun leur fil.
- `logic::run_sections` lance chaque section du rapport sur **son propre fil, en parallèle**, et
  attend chacune au plus 3 s : une section qui dépasse est marquée « délai dépassé (3 s) » (son
  fil est abandonné) ; une panique est signalée ; les autres sections sont rendues normalement.
  Pire cas ≈ 3 s.
- Le service ajoute la partie système (service `vgpusrv`, processus, journaux), demande
  l'autre moitié à l'assistant (8 s au plus) et envoie **un seul** `Diagnostics` fusionné.

## Tests

- Relais (`fv-backend::relay`, faux QEMU et faux clients sur sockets Unix) : diffusion à
  plusieurs clients, retour vers QEMU, `Hello` mémorisé et rejoué, oubli à la reconnexion de
  QEMU, 20 clients qui vont et viennent, remplacement de la connexion de QEMU, client lent coupé
  sans gêner les autres, arrêt propre (sockets et pid retirés), arrêt seul à la mort de QEMU.
- Agent (`guest/fv-agent`, logique sans Windows) : routage avec/sans assistant (jamais de
  silence, mot de passe absent des réponses), SDDL du tube, fusion des diagnostics, sections avec
  délai (une section bloquée n'empêche pas les suivantes), décision de lancement de l'assistant.
- Backend : ligne QEMU (client + `reconnect-ms`, plus de `server=on`), longueur des sockets,
  `Installer.cmd` / `Desinstaller-agent.cmd` (lignes `sc` exactes et leur ordre).
- Réel, VM de test sans invité : QEMU démarre avec le chardev client, le relais tourne
  (détaché, ppid 1), 60 cycles de connexion rapides dont 12 clients simultanés sans aucun refus
  (l'ancien chemin en refusait), QEMU se reconnecte à un relais relancé en < 1 s, arrêt de la VM
  = arrêt du relais, mort brutale de QEMU = arrêt du relais en < 1,5 s.

## À valider dans Windows

- Service démarré après `Installer.cmd` (`sc query FerrovisorAgent`), port ouvert sans élevation
  (`service.log` : « port virtio-série ouvert »), `fvctl agent <vm> status` affiche l'agent et
  l'utilisateur ; l'assistant apparaît dans le Gestionnaire des tâches, session de l'utilisateur,
  non élevé.
- Lancement par `CreateProcessAsUserW` avec le jeton lié (compte administrateur avec UAC), après
  déconnexion/reconnexion, changement de session, redémarrage de Windows.
- Presse-papiers dans les deux sens ; montage `Z:` visible dans l'Explorateur (non élevé).
- **Résolution et échelle depuis un assistant non élevé** : l'escape `D3DKMTEscape` de viogpudo et
  `SetDisplayConfig` fonctionnaient avec l'agent élevé ; à confirmer sans élévation (sinon il
  faudra un chemin via `vgpusrv`/`viogpuap`).
- `fvctl agent <vm> diag` répond en ≈ 3-10 s et désigne la section qui bloquait (« délai
  dépassé »).
- Arrêt/redémarrage depuis l'hôte (`ExitWindowsEx` depuis le service).
- App et `fvctl` simultanés ; blocage permanent du constat 2 absent avec le relais.

## Mise à jour d'une VM existante (ancien agent + clé Run)

1. Mettre à jour Ferrovisor (app et `fvctl`, avec `fv-agent-relay`). **Arrêter puis redémarrer la
   VM** (un démarrage à l'ancienne laisse QEMU en serveur sur `agent.sock`, sans relais) : le
   relais est lancé avec elle et QEMU est reconfiguré en client.
2. Régénérer le média des outils (la version du générateur a changé : 3 → 4), le rattacher
   (`fvctl tools …` ou l'app) puis, dans Windows, **Installer.cmd** (élevé) : il arrête l'ancien
   `fv-agent.exe` (taskkill), remplace le binaire, crée et démarre le service, conserve la clé Run
   comme filet. Aucune désinstallation préalable nécessaire (idempotent).
3. Vérifier : `sc query FerrovisorAgent`, `%ProgramData%\Ferrovisor\service.log`, puis
   `fvctl agent <vm> status` et `fvctl agent <vm> diag`.
