# Étape 18a : petits défauts connus

Essais faits avec `FV_HOME="$HOME/Library/Application Support/Ferrovisor-tests"`, un `fv-vmm` signé dans le scratchpad
(`FV_VMM`), sur des clones `t18a-*` des VM de test (`base-sb`, `bureau-ubuntu`, `bureau-kali`, jamais démarrées elles-mêmes).
Aucun téléchargement : l'ISO virtio-win était déjà en cache et le paquet du pilote 3D est dans `target/guest/viogpu3d-arm64`.
Rien n'a été commité.

## 1. Politique Code Integrity non détectée

### Cause (observée)

Ce n'était **pas** la langue de Windows. `citool.exe --list-policies --json` renvoie le même JSON (clés et valeurs non
traduites) sous Windows en français ; seule la sortie sans `--json` est traduite (« Stratégie : », « ID de stratégie : »).
Le JSON de l'image contient bien la politique `a0e4ef86-…` (« Ferrovisor drivers (signee) », `IsSystemPolicy:false`,
`IsEnforced:true`, signée).

La cause réelle : **l'agent Windows installé dans `base-sb` est plus ancien que la détection** (empreinte `d8337ae7…`).
Son compte rendu `GpuDriverStatus` n'a pas le champ `ci_policies` ; côté hôte il est lu avec `#[serde(default)]`, donc
une liste vide, et `fvctl` affichait « aucune » sans avoir rien lu. Après `fvctl agent t18a-win update`, la même commande
affiche la politique. Observé : avant la mise à jour « aucune », après « Ferrovisor drivers (signee) (a0e4ef86-…) ».

### Correctif

- `fv-agent-proto` : `GpuDriverStatus.ci_read` (« citool a répondu et sa sortie est comprise ») ; absent chez un agent ancien,
  donc faux : « non établi » au lieu de « aucune ». `parse_ci_policies_checked` distingue « aucune » de « illisible » ; elle
  ignore du texte avant ou après le JSON (stderr ajouté à la sortie : l'ancien analyseur échouait en silence).
  `ci_files` : fichiers `*.cip` de `CodeIntegrity\CiPolicies\Active`, lus quand `citool` est illisible (indépendant de la
  langue, diagnostic seulement : le dossier contient aussi les politiques système, et une politique signée peut vivre sur
  la partition EFI).
- `fvctl agent … gpu-driver` affiche « non lue (agent ancien ou citool illisible : fvctl agent <vm> update) » et, pour
  `install --remove-ci-policy`, **refuse d'abord** si l'agent ne lit pas les politiques (rien n'est modifié).
- Agent : `--remove-ci-policy` avec `citool` illisible échoue à l'étape `politique-ci` avec les fichiers `.cip` en message.

### Autre défaut trouvé pendant l'essai (corrigé)

Le retrait seul ne suffisait pas. Observé sur Windows 11 26300 : après `citool --remove-policy` (code 0), la politique
**signée** reste appliquée jusqu'au redémarrage (`IsOnDisk:false`, `IsEnforced:true`) et `pnputil /add-driver` échoue
(« L'éditeur d'un catalogue signé Authenticode n'était pas défini comme étant approuvé »). Une seconde exécution faisait
échouer `citool --remove-policy` avec `0x80070490` (introuvable). Correctif : `CiPolicy.on_disk` ; une politique déjà
retirée n'est plus retirée de nouveau ; après un retrait, l'agent prépare le mode test et les certificats puis répond à
l'étape `politique-ci-redemarrage` (`reboot_required`) : il faut redémarrer (`--reboot` le fait) puis relancer la même
commande. Message dédié dans `gpu3d::explain_failure`.

### Essai réel (observé)

Clone `t18a-win` de `base-sb`, conversion `convert-backend --to native --drop-snapshots --yes` (109 s, sans QEMU), `gpu virgl` :

1. agent ancien : « non lue » ; après `agent update` : politique `a0e4ef86-…` détectée ;
2. `gpu-driver install --testsigning --remove-ci-policy` : politique retirée (`citool` code 0), mode test actif,
   étape `politique-ci-redemarrage` ; `--reboot` ; après redémarrage : « politique Code Integrity : aucune » ;
3. même commande : « pilote 3D installé » (`oem14.inf`), redémarrage ;
4. `gpu-driver status` : **« Red Hat VirtIO GPU 3D controller | OK | 0 »**, politique : aucune.

Aucune commande n'a téléchargé quoi que ce soit.

### Reste

- Un agent déjà installé dans une VM doit être mis à jour pour lire les politiques ; l'app le fait seule (`update_agent_if_needed`),
  `fvctl` non (commande explicite `fvctl agent NOM update`, indiquée dans le message).
- Le texte « politique-ci » sans `--remove-ci-policy` n'a pas été rejoué en réel (couvert par les tests existants).

## 2. Résolution à 1024×768 avec le pilote 3D Windows

### Constat (observé), non reproduit

Sur `t18a-win` avec `viogpu3d` chargé :

- sans l'app, après redémarrage : mode courant **3840×2400** (le mode mémorisé par Windows ; 12 modes énumérés dont
  1024×768, 1920×1080 et 3840×2400) ;
- `SetDesktopSize` VNC (exemple `vnc_resize`, sans l'app) : 1280×800, 1920×1080, 2560×1440 appliqués par Windows en
  **1,1 à 1,7 s** (`fvctl agent … diag` : « Mode courant »). Aucune limite côté `fv-vmm` : l'événement de configuration,
  `GET_DISPLAY_INFO` et l'EDID suivent la taille demandée (déjà couvert par les tests de `virtio_gpu`).

### Cause supposée du 1024×768

Le suivi de taille du pilote 3D est fait par `follow_driver_size` (assistant de session dans la session de l'utilisateur,
phase 10) parce que `viogpu3d` n'a pas d'escape `SET_CUSTOM_RESOLUTION` et que `viogpuap` ne suffit pas. **Avant l'ouverture
d'une session** (écran de connexion, ou image sans connexion automatique), aucun assistant ne tourne : le journal de l'agent
dit « assistant non lancé : aucun utilisateur connecté (code 1008) ». Windows garde alors le mode initial du pilote
(1024×768 sur une installation neuve). Non vérifié sur un écran de connexion (la VM de test se connecte seule).

### Décision

Limite côté invité, pas côté `fv-vmm`. Une correction demande un assistant lancé dans la session de connexion (LocalSystem
sur le bureau Winlogon) : plus d'une demi-journée et un choix de produit (surface de sécurité d'un processus SYSTEM
interactif). **Non fait.** Contournement : la taille suit dès l'ouverture de session.

## 3. Arrêt par l'agent juste après une restauration à chaud (Ubuntu)

### Reproduction (observée)

Clone `t18a-ubu`, instantané à chaud puis `snapshot restore` et `fvctl stop` immédiat. Reproduit : « arrêt par l'agent sans
effet : repli ACPI », puis extinction ACPI ratée aussi (jusqu'à 131 s). Le point commun des échecs : la restauration a lieu
**plus de 3 minutes après la prise** de l'instantané ; les restaurations faites dans la minute suivante réussissaient
(d'où « retombé une fois »).

### Cause (observée)

À la restauration, `fv-vmm` fait **avancer le compteur virtuel de l'invité du temps réel écoulé** depuis la prise
(`vmsnap.rs`, voulu en phase 10 : l'heure de Windows reste juste). Pour Linux, l'horloge monotone saute donc de la durée
de l'absence : au journal série, `systemd[1]: systemd-networkd.service: Watchdog timeout (limit 3min)!` pour
networkd, logind, resolved, udevd, oomd, snapd… `systemd` croit ses services bloqués, les tue ou les redémarre, et
`systemctl poweroff` n'aboutit plus. Contrôle : `/proc/uptime` à 829 s dans l'invité alors que l'instantané avait été
pris à 48 s ; avec `FV_VMM_RESTORE_CLOCK_FROZEN=1`, uptime 48 s, aucun jeu de « Watchdog », arrêt par l'agent en 5 s.

### Correctif

- `fv-vmm --restore-clock-frozen` (fixe `FV_VMM_RESTORE_CLOCK_FROZEN`, lu à la restauration) : le compteur virtuel reprend à
  la valeur sauvegardée. Le moteur natif le passe pour les VM **Linux** à la restauration à chaud (`--paused`) ; Windows
  garde le rattrapage (l'heure suit déjà le Mac).
- Conséquence : l'heure murale de l'invité retarde de la durée de l'absence. `HostMessage::SyncClock { unix_ms }` : après
  le rechargement de la mémoire, `Manager::restore_snapshot` (`sync_linux_clock`) attend l'agent (15 s au plus) et lui
  envoie l'heure de l'hôte ; l'agent Linux fait `clock_settime(CLOCK_REALTIME)` si l'écart dépasse 1 s. Windows ignore ce
  message. Sans agent ou avec un agent ancien : l'heure se rattrape par chrony / timesyncd.

### Essai réel (observé)

Instantané pris à l'uptime 16 s (18:36:42 UTC), restauré 4 min plus tard (18:40:32 UTC) : uptime de l'invité **13 s** (pas
de saut), `date -u` de l'invité **18:40:35**, égal à l'hôte ; `fvctl stop` : « méthode : agent », **5 s**, 0 « Watchdog timeout » au
journal série. Trois cycles restauration + arrêt immédiat de suite : par l'agent à chaque fois (42 s une fois, la machine
compilait en parallèle, 5 à 6 s sinon).

### Reste

- Le délai de 2,5 s d'attente du `Hello` de l'agent dans `stop_via_agent` n'a pas été modifié : aucun échec n'est venu de là.
- Kali et Debian non rejoués après le correctif ; la cause (monotone + `systemd`) est la même pour toute distribution à `systemd`.
- Les instantanés **déjà pris** ne sont pas modifiés ; seule leur restauration l'est.

## 4. Deuxième carte réseau de Kali restée DOWN

### Cause

- Kali **installé depuis l'ISO** (16f) utilise `ifupdown` : `/etc/network/interfaces` ne connaît que la première carte, la
  seconde reste DOWN. `cloud-init` n'écrit sa configuration réseau qu'au premier démarrage (les images cloud ont donc la
  seconde carte seulement si NetworkManager la prend, ce qui est le cas de l'image `bureau-kali` : « Connexion filaire 2 »,
  observé).
- Le nom `eth1` : observé sur Kali, `ID_NET_NAME_PATH=enp0s6` mais Kali garde `eth0`/`eth1` par son `99-default.link`.
  Ce n'est pas un défaut de Ferrovisor : le nom suit l'ordre du bus. Le correctif ne dépend pas du nom.

### Correctif (agent Linux, `guest/fv-agent-linux/src/netcfg.rs`)

25 s puis 70 s après le démarrage de l'agent, chaque carte `virtio_net` avec câble branché et **sans adresse IPv4** est mise en
DHCP avec le gestionnaire de la distribution, dans cet ordre : NetworkManager (profil `fv-<carte>` créé par `nmcli`) ; sinon
`systemd-networkd` (fichier `/etc/systemd/network/90-ferrovisor-<carte>.network`, par nom et pilote, jamais par MAC) ; sinon
`ifupdown` (`/etc/network/interfaces.d/ferrovisor-<carte>`, `source` ajouté si absent, `ifup`) ; sinon client DHCP direct
(`dhclient`, `dhcpcd`, `udhcpc`). Une carte déjà adressée ou sans câble (`fvctl network cut`) n'est pas touchée. Un premier
essai avec un fichier `networkd` valable pour **toute** carte virtio-net a configuré aussi `eth0` déjà gérée par
NetworkManager (deux clients DHCP) : remplacé par un fichier par carte. Pas de changement de cloud-init ni du média
d'installation : l'agent est installé dans les deux cas.

### Essais réels (observés), clone `t18a-kali` + `fvctl vm-nic t18a-kali add partage`

- Image telle quelle : seconde carte déjà UP en DHCP (NetworkManager), l'agent n'y touche pas.
- NetworkManager : profil supprimé, carte déconnectée, adresse vidée : après redémarrage de l'agent, profil `fv-eth1` et
  `10.0.2.102/24`.
- `systemd-networkd` : carte non gérée par NetworkManager, DOWN, sans adresse : fichier `90-ferrovisor-eth1.network`,
  « configured », `10.0.2.101/24`.
- `ifupdown` (paquet `ifupdown`, 140 Ko, installé dans la VM depuis le dépôt Kali pour l'essai ; NetworkManager et networkd
  arrêtés et masqués) : fragment `interfaces.d/ferrovisor-eth1`, `dhcpcd` lancé par `ifup`, `10.0.2.101/24`.

### Reste

- Pas d'installation Kali ou Debian depuis l'ISO (le `netinst` télécharge des centaines de Mo de paquets : hors règles de
  l'essai). Le cas `ifupdown` a été reconstitué sur le clone, pas sur une vraie installation de l'ISO.
- Ubuntu (netplan) et Fedora (NetworkManager) non rejoués avec une seconde carte.
- Les fichiers écrits (`90-ferrovisor-<carte>.network`, fragments `interfaces.d`) ne sont pas supprimés si la carte disparaît.

## 5. Installation Linux sans surveillance bloquée sur une question

`crates/fv-core/src/linux_install.rs`. `detect_question` repère, dans les dernières lignes de la console série (VT100 retiré),
une question ou une erreur d'installateur : subiquity (`Continue with autoinstall? (yes|no)`), debian-installer / debconf
(boutons `<Go Back>` / `<Continue>`, `Installation step failed`), anaconda (`Please make your choice from above`,
`Press ENTER to continue`), invites génériques (`[Y/n]`, `(yes/no)`…).

- Silence ≥ 3 min avec une question affichée : le texte de progression la cite et invite à répondre à l'écran.
- Silence ≥ **20 min** (`STALL_SECS`) avec une question en dernier, VM en marche, sans résultat de l'installateur :
  `InstallPhase::Failed` avec un message clair (question citée, `fvctl install NOM log`, `retry`, `manual`).
- Justification des 20 min : une ligne ressemblant à une question peut apparaître dans un journal de paquets avant une étape
  longue et muette (mises à jour d'Ubuntu : plusieurs minutes de silence, observé en 16f) ; 20 min est bien au-dessus, bien
  en dessous des 2 h du délai général. Une console muette **sans** question reconnue ne déclenche rien avant 2 h.
- VM arrêtée : reste « interrompue » (`Pending`), pas en échec.

Tests unitaires : extraits de console Ubuntu, Debian (avec séquences VT100), Fedora, journal normal, ancienne question suivie
de sortie, caractères multi-octets, et les phases (silence court, long, sans question, VM arrêtée, résultat présent).
**Pas d'essai réel** (il faudrait une installation bloquée volontairement) ; les motifs viennent de la connaissance des
installateurs et non de captures : ils sont à enrichir avec de vraies sorties.

## 6. Test instable `boot_shell.rs::edk2_atteint_le_shell_uefi`

Cause (supposée, cohérente avec le symptôme `text.contains("UEFI firmware")` seul en échec) : « UEFI firmware (version … » est
la **toute première ligne** du firmware. `fv-vmm` n'a pas de tampon pour la socket série : ce qui est émis avant la connexion
du test est perdu, et sous forte charge le test se connecte un peu tard. Les lignes suivantes (menu, shell) arrivent, d'où
l'échec sur cette seule ligne.

Correctif : le test passe `--serial-log` (journal complet depuis le premier octet) et attend l'apparition du texte dans ce
journal (`wait_in_log`, 60 s, VT100 retiré) au lieu d'une lecture instantanée du tampon de la socket. La vérification est
inchangée (« UEFI firmware » est toujours exigé).

## 7. `docs/ROADMAP.md`

Réécrite à partir des docs de phase : Secure Boot natif fait (phase 13), réseau fait, VM Linux 16a à 16h faites, QEMU retiré
(17j), 3D Windows expérimentale, 3D Linux en pause (16g), prochain chantier « empaquetage v1 ».

## Fichiers modifiés

`crates/fv-agent-proto/src/lib.rs`, `crates/fv-core/src/{agent,gpu3d,snapshot,linux_install}.rs`,
`crates/fv-backend/src/native.rs`, `crates/fv-vmm/src/main.rs`, `crates/fv-vmm/tests/boot_shell.rs`,
`crates/fvctl/src/main.rs`, `guest/fv-agent/src/{gpudriver,service,win}.rs`, `guest/fv-agent-core/src/absent.rs`,
`guest/fv-agent-linux/src/{main,service,netcfg}.rs`, `docs/ROADMAP.md`, `docs/phase-18a.md`.
