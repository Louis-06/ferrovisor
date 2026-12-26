# Feuille de route

Décidée le 2026-12-16 (état mis à jour le 2026-12-19). L'USB par capture d'appareil est abandonné (il exige une
autorisation qu'Apple réserve aux développeurs inscrits) ; manettes et disques passent autrement depuis l'étape 28j.

## État au 2026-12-23

| Chantier | État | Référence |
|---|---|---|
| Moteur natif `fv-vmm` (Hypervisor.framework), Windows 11 ARM | fait | phases 10 à 12 |
| Secure Boot sous le moteur natif | **fait** (phase 13) : VM Windows installée et démarrée avec clés Ferrovisor, conversion sans perte, pas de coût mesurable à l'installation | `docs/phase-13.md` |
| Réseau avancé | fait (étapes 15a à 15g) ; reste à valider par l'utilisateur : pont sur un adaptateur Ethernet USB, tunnels avec les vrais `cloudflared` et `tailscale` | `docs/guide-reseau.md` |
| VM Linux (Ubuntu, Fedora, Debian, Kali) | **fait** (étapes 16a à 16h) : images cloud, installation depuis une ISO, agent, bureau, partage, clones et instantanés | `docs/phase-16*.md` |
| QEMU retiré | **fait** (étape 17j) : un seul moteur, plus de `qemu-system-*` ni de `qemu-img` ; une ancienne VM reste listée et se convertit avec la 1.0.0-alpha.1 (outil retiré ensuite, phase 26g) | `docs/plan-retrait-qemu.md` |
| Résolution de l'écran modifiable (Windows et Linux) | **fait** (étape 20a) : réglages « Écran » de l'app, `fvctl display`, application à chaud par le GPU virtio ; la 3D Windows est mesurée en 20b | `docs/phase-20a.md` |
| Petits défauts connus | corrigés ou documentés (étape 18a) | `docs/phase-18a.md` |
| Accélération 3D Windows | **expérimentale** : pilote viogpu3d signé par Microsoft, livré dans l'app, compatible avec Secure Boot ; pile 3D autonome (17c) ; Direct3D 11, Vulkan hors écran seulement (le pilote n'a pas `VK_KHR_swapchain`), et Direct3D 12 en première version (shaders jusqu’au modèle 6.6, essayé avec Godot) | `docs/phase-7a.md`, `docs/phase-26.md`, `docs/phase-27.md`, `docs/phase-28.md` |
| Accélération 3D Linux | **expérimentale, désactivée par défaut** (étape 20c) : OpenGL 4.1 par virgl (CGL, `vrend` dans `fv-vmm`) accélère le bureau Kali et Ubuntu (glmark2 6,6 fois plus vite que llvmpipe), Vulkan par Venus (noyau invité 7.2+) ; `fvctl gpu VM virgl` | `docs/phase-20c.md`, `docs/phase-16g.md` |
| Modèles, clonage, instantanés automatiques, dossiers partagés multiples, export et import, place rendue au Mac, plusieurs écrans, Cohérence Linux | **fait** (étapes 30a à 30h) ; reste à valider par l'utilisateur dans de vraies fenêtres | `docs/phase-30.md` |
| 3D de Windows : banc de mesure, jeux libres, atomiques de 64 bits, shaders de maillage, cadence d'affichage | **fait** (étapes 31a à 31e) ; restent une vraie partie de jeu, un jeu à shaders de maillage, les puces M1 à M4 ; pas de lancer de rayons avec le pilote signé actuel | `docs/phase-31.md` |

## Étape 24 : préparation de la publication

- **24a (fait)** : son des VM (carte Intel HD Audio, sortie seule). Voir `docs/phase-24.md`.
- **24b** : licences dans l'app, chemins personnels retirés de la pile 3D, README et SECURITY en anglais.

## Étape 20 : affichage

- **20a (fait)** : résolution modifiable dans les réglages des VM Windows et Linux (mode « ajusté à la fenêtre » ou
  « résolution fixe », échelle de l'invité, Retina), `fvctl display`. Voir `docs/phase-20a.md`.
- **20b (fait pour Windows)** : fiabilité de la 3D Windows mesurée (5 démarrages, charge D3D11, redimensionnements,
  instantané à froid : aucun plantage, TDR ni fuite), activation plus claire (échec Code Integrity annoncé en 30 s au
  lieu de 5 min, état « occupé » corrigé, échec périmé effacé), résolution avant connexion expliquée et mesurée (pas de
  solution sans nouveau programme système : options dans `docs/phase-20b.md`). Linux 3D reste en pause (`docs/phase-16g.md`).
  Voir `docs/phase-20b.md`.
- **20c (fait)** : 3D Linux : virgl (OpenGL) intégré à `fv-vmm` à côté de Venus, bureau accéléré sur Kali et Ubuntu, interrupteur
  dans l'app et `fvctl gpu`, bornes de sécurité, journal de commandes pour le blocage de Venus. Voir `docs/phase-20c.md`.
- **21a (fait)** : débit des dossiers partagés : virtio-fs (écriture 1 Gio : environ 250 Mo/s avant, 3 à 4 Go/s après), `fv-smbd`
  (écriture Windows vers Mac : 65 Mo/s avant, 400 Mo/s après), copie Z: vers C: de Windows (3 Mo/s avant, 250 Mo/s après, TCP du NAT).
  Voir `docs/phase-21a.md`.

## Empaquetage v1 : étape 22a faite (préversion `1.0.0-alpha.1`)

`cargo xtask dmg` construit `Ferrovisor.app` autonome (moteur `fv-vmm` signé avec l'entitlement hyperviseur, TPM, `fv-smbd`,
`fv-netd`, relais d'agent, `fvctl`, agents invités, pilote 3D, firmware de production, pile 3D, assistant réseau) puis
`dist/Ferrovisor-<version>-arm64.dmg`. Les composants de l'app passent avant `~/.ferrovisor` (`FV_DEV_DIR` pour le masquer),
`cargo xtask verify` contrôle l'app (signatures, dépendances, qemu, firmware). Voir `docs/phase-22a.md`.

Reste pour la v1 finale :

- choisir le numéro « 1.0.0 » et sortir de l'alpha après les grands tests de l'utilisateur sur l'installation complète ;
- notarisation et signature « Developer ID » si un compte développeur est disponible ;
- essai de l'image disque sur un Mac vierge ;
- l'outil de migration des anciennes VM QEMU (décision D7) est retiré : la version 1.0.0-alpha.1 est la dernière
  à savoir convertir (phase 26g).

## Reste à valider par l'utilisateur

- Secure Boot : un cycle complet sur la VM Windows réelle de l'utilisateur.
- 3D Linux (virgl) : usage quotidien sur une vraie VM ; blocage intermittent de Venus : voir `docs/phase-20c.md`.
- 3D Windows : usage quotidien ; Direct3D 12 avec des jeux du commerce (Godot, Unigine Valley et Paint.NET essayés, 28l). Écran de connexion à une taille neuve : corrigé (27b).
- Réseau : pont USB, tunnels.

## 3. Réseau avancé (façon VMware Workstation Pro) : terminé (étapes 15a à 15g)

À valider par l'utilisateur : pont sur un adaptateur Ethernet USB avec câble ; tunnels avec les vrais `cloudflared` et `tailscale`. Guide : `docs/guide-reseau.md`.

Demandé :
- serveur DHCP intégré ;
- VM reliées à des adaptateurs Ethernet USB du Mac ;
- sortie d'une VM par un tunnel Cloudflare ou Tailscale ;
- gestionnaire de redirections de ports ;
- capture de trafic intégrée (façon Wireshark).

Suggestions retenues :
- réseaux virtuels nommés (isolé, privé avec le Mac, NAT, pont) et plusieurs cartes réseau par VM ;
- DNS local (`nom-de-vm.ferrovisor`) et réservations DHCP par adresse MAC ;
- simulation de liens dégradés (latence, perte, débit) ;
- règles de pare-feu par VM et coupure réseau en un clic ;
- statistiques réseau en direct par VM ;
- routage d'une seule VM par un proxy ou le VPN du Mac ;
- éditeur graphique de la topologie (VM, réseaux, ponts, tunnels).

Conception : `docs/conception-reseau.md`.

À prévoir : le mode pont et les adaptateurs Ethernet USB exigent un petit service privilégié sur le Mac
(installation avec l'accord de l'utilisateur).

## 4. VM Linux : fait (étapes 16a à 16h)

Conception : `docs/conception-linux.md`. Distributions : Ubuntu, Fedora, Debian et **Kali Linux**.

## Décisions de l'utilisateur (2026-12-17)

- **Version finale sans QEMU : fait (étape 17j, 2026-12-19).** Un seul moteur, notre hyperviseur Rust
  `fv-vmm`. Le backend QEMU, ses scripts de construction et le correctif GPL ont été supprimés ; la v1
  n'a plus ni `qemu-system-*` ni `qemu-img`. Une ancienne VM `backend:"qemu"` reste listée (« ancien moteur ») et supprimable ;
  elle se convertit avec la 1.0.0-alpha.1. Voir `docs/plan-retrait-qemu.md` (« 17j fait »).
- **Dossiers partagés de Windows sans Samba : fait (étape 19k, 2026-12-22).** Serveur SMB 3 en Rust `fv-smbd`
  (défaut `windows_backend = rust`, Samba en repli explicite). Voir `docs/phase-19k.md`.
- **TPM sans glib : fait (étape 19l, 2026-12-22).** `fv-tpmd` (crate `crates/fv-tpmd`) remplace `swtpm` : démon Rust qui lie `libtpms`
  et OpenSSL en statique et ne dépend que de `libSystem`. Même ligne de commande, même protocole, même état (relu dans les deux
  sens avec l'ancien `swtpm`) ; l'app l'embarque (`Contents/MacOS`), l'ancien `swtpm` reste un repli (`FV_SWTPM`). Voir `docs/phase-19l.md`.
- **Logique de l'app descendue en Rust, lots 1, 2 et 3 : faits (étape 19h, 2026-12-22).** Lot 1 : création Linux, tunnels, réseau,
  catalogue d'images, instantanés, résumé du moteur et bandeau d'outils manquants (`fvctl doctor` propose la même commande
  d'installation). Lot 2 : la topologie du réseau (graphe, disposition, règles d'action) est dans `fv-core` (`logic::topology*`),
  exposée par `fv-ffi`, et décrite par `fvctl network topology` ; positions identiques à l'ancien code Swift sur 8 topologies de
  référence ; mise en page 0,1 / 0,5 / 2,2 ms pour 12 / 49 / 187 nœuds (plus longue qu'en Swift pur à cause de la liaison, sans
  lenteur perceptible). Lot 3 : le mode Cohérence (coordonnées, fenêtres, déroulement, souris, raccourcis), le redimensionnement,
  les groupes d'applications et relais du Dock, les règles des transferts de fichiers et du presse-papiers, et les textes, l'arbre,
  l'hexadécimal et les flux de la capture sont dans `fv-core` (`logic::coherence`, `resize`, `app_groups`, `file_transfer`,
  `capture`) ; 113 tests portés avec les mêmes valeurs, plus des références figées produites par l'ancien Swift (11 fichiers,
  comparés ligne à ligne) ; `AgentClient` n'était déjà qu'une enveloppe du protocole Rust ; part de Rust ≈ 91 % ; chaque appel
  coûte de 0,3 à 25 µs de plus qu'en Swift pur (0,18 ms pour 60 fenêtres), sans effet visible. Le mode Cohérence et le
  glisser-déposer restent à essayer à la main avec une VM Windows de test. Voir `docs/phase-19h.md`.
- **Assistant réseau sans code C : construit, essais réels à faire (étape 19i, 2026-12-22).** Le shim C de vmnet est
  remplacé par du Rust pur (blocs Objective-C écrits à la main, libdispatch en FFI) ; `build.rs` et `csrc/` sont
  supprimés. Testé sans root avec un faux vmnet ; l'installation avec `sudo` et l'essai de VM en pont/hôte seul restent
  à faire par l'utilisateur. Voir `docs/phase-19i.md`.
- **PowerShell et sondes C portés en Rust : fait (étape 19j, 2026-12-22).** Le correctif « page hôte » et l'outil de
  construction de viogpu3d (`fv_build_viogpu3d.exe`) remplacent les deux `.ps1` ; les sondes D3D11 (`d3d11_probe`,
  `d3d11_mapstress`), Vulkan (`vk_probe`, crate `ash`) et les essais DXMT du Mac sont en Rust. Dans Windows 11 ARM, sorties
  identiques octet pour octet à celles des sondes C. Reste en C : `virgl-neptune-probe.c`. Voir `docs/phase-19j.md`.
- **App en anglais, avis de nouvelle version, granule de 4 Kio pour la 3D Windows : fait (phase 26, 2026-12-23).**
  Pilote 3D signé par Microsoft pris en charge (Secure Boot actif, sans mode test) et livré dans l'app.
  Voir `docs/phase-26.md`.
- **Le maximum en Rust** : la logique, les services et les outils invités en Rust ; Swift limité à
  l'interface macOS.

## 5. Version pour Mac Intel (plus tard, si possible)

Non commencée : le moteur est écrit pour les processeurs ARM, il faudrait en réécrire une grande partie.

## Versions futures (après la v1)

- **Direct3D 12 : shaders de maillage, lancer de rayons, atomiques 64 bits** : demandés par une partie des jeux récents. Les modèles 6.0 à 6.6 sont faits (28l).
- **OpenGL dans Windows** : aucun pilote. Le pack de compatibilité gratuit de Microsoft (Store) suffit pour ouvrir Blender avec
  une option, à une quinzaine d'images/s (`phase-28.md`, § 28n et 28o).

Décidé le 2026-12-16 : hors v1.

- **Virtualisation imbriquée** (hyperviseur de Windows dans la VM : WSL2, Docker Desktop, Bac à sable,
  Hyper-V). Faisable sur M5 (`hv_vm_config_set_el2_enabled`), 2 à 4 semaines (voir `docs/etude-secure-launch.md`).
- **Secure Launch / custom kernel signers** (pilote 3D chargé avec Secure Boot, sans mode test) : d'abord un
  essai court du service DRTM d'Arm pour savoir si Windows exige les pièces Qualcomm ; chantier complet estimé
  à 4 à 8 mois si c'est possible.
