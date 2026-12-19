# Feuille de route

Décidée le 2026-12-16, dans cet ordre. L'USB est abandonné (les appareils pilotés par macOS exigent une
autorisation qu'Apple réserve aux développeurs inscrits).

## 1. Secure Boot sous le moteur natif (phase 13, en cours)

Fonctionne déjà techniquement ; retrait des garde-fous qui renvoyaient Secure Boot vers QEMU.

## 2. Accélération 3D

Aujourd'hui expérimentale : pilote viogpu3d signé par un certificat de test, mode test de Windows,
incompatible avec Secure Boot. Chercher une solution utilisable au quotidien.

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

## 4. VM Linux

Conception : `docs/conception-linux.md`. Distributions : Ubuntu, Fedora, Debian et **Kali Linux**.

## Décisions de l'utilisateur (2026-12-17)

- **Version finale sans QEMU : fait (étape 17j, 2026-12-19).** Un seul moteur, notre hyperviseur Rust
  `fv-vmm`. Le backend QEMU, ses scripts de construction et le correctif GPL ont été supprimés ; la v1
  n'a plus ni `qemu-system-*` ni `qemu-img`. Une ancienne VM `backend:"qemu"` reste lisible et « à migrer »
  (`fvctl convert-backend`, sans QEMU). Voir `docs/plan-retrait-qemu.md` (« 17j fait »).
- **Le maximum en Rust** : la logique, les services et les outils invités en Rust ; Swift limité à
  l'interface macOS.

## 5. Version pour Mac Intel (plus tard, si possible)

## Versions futures (après la v1)

Décidé le 2026-12-16 : hors v1.

- **Virtualisation imbriquée** (hyperviseur de Windows dans la VM : WSL2, Docker Desktop, Bac à sable,
  Hyper-V). Faisable sur M5 (`hv_vm_config_set_el2_enabled`), 2 à 4 semaines (voir `docs/etude-secure-launch.md`).
- **Secure Launch / custom kernel signers** (pilote 3D chargé avec Secure Boot, sans mode test) : d'abord un
  essai court du service DRTM d'Arm pour savoir si Windows exige les pièces Qualcomm ; chantier complet estimé
  à 4 à 8 mois si c'est possible.
