# Phase 14 : la 3D au quotidien

Objectif : malgré l'obligation du mode test de Windows (donc de couper Secure Boot, voir phase 8), rendre la 3D
utilisable avec **un seul interrupteur**, sous le moteur natif comme sous QEMU. Décision actée : pas de signature
Microsoft du pilote.

## 1. Comportement

**App** (section « Accélération 3D (expérimental) » de la fiche, `Gpu3dFlow.swift`, `AppModel`, `DetailView`) :

- Activer, VM arrêtée, avec Secure Boot : boîte de dialogue (Secure Boot sera coupé, mode test, filigrane « Mode test »,
  installation automatique, Windows redémarre). Confirmée : le cœur coupe Secure Boot, passe en virgl et arme
  l'installation. Sans Secure Boot : activation directe. Refus propre si la pile 3D ou le paquet du pilote manquent
  (message sous l'interrupteur).
- Au démarrage suivant, dès que l'agent est connecté, l'app lance l'opération (une tentative par armement) ; le bandeau
  de la fiche affiche l'étape (installation, redémarrage, vérification). Un échec s'affiche avec son explication et
  « Réessayer l'installation » (jamais de boucle).
- Désactiver : pilote installé, boîte de confirmation, désinstallation (VM démarrée au besoin), arrêt de Windows, retour
  en 2D, puis proposition de réactiver Secure Boot (boîte de dialogue et bouton). Le contrôle « Avancé » garde la
  réinstallation manuelle.

**fvctl** :

```
fvctl gpu <vm> virgl --auto-driver     # coupe Secure Boot, passe en 3D, arme l'installation (VM arrêtée)
fvctl start <vm>                       # attend l'agent, installe, redémarre Windows, vérifie, sort quand c'est prêt
fvctl gpu <vm> virtio --auto-driver [--restore-secure-boot]   # désinstalle, arrête Windows, repasse en 2D
fvctl gpu <vm> resume | retry          # reprend l'opération armée / relance après un échec (VM en marche)
fvctl gpu <vm>                         # réglage, pilote, étape, dernier échec ; fvctl status les montre aussi
```

`--auto-driver` implique la coupure de Secure Boot (c'est la confirmation côté CLI, rappelée à l'écran).

## 2. Architecture (cœur Rust)

- `fv-config` : `display.gpu_driver_task` (`none|install|verify|uninstall`), `gpu_driver_error`, `restore_secure_boot`.
  L'état est dans la configuration du bundle : l'app, `fvctl` ou un autre processus peuvent reprendre, même après un
  redémarrage du Mac.
- `fv-core/src/gpu3d.rs` : `Manager::enable_3d` (refus si VM en marche, pile absente ; erreur `Gpu3dNeedsSecureBootOff`
  tant que la coupure n'est pas confirmée), `disable_3d`, `retry_3d`, `restore_secure_boot`, et l'exécuteur
  `run_gpu3d_task` (verrou `run/gpu3d.lock`, `flock`, un seul exécutant à la fois). `Gpu3dPhase` (`pending`, `installing`,
  `verifying`, `uninstalling`, `failed`) est calculée à chaque lecture (`VmInfo.gpu3d`, FFI : `gpu3dPhase`,
  `gpu3dLabel`, `gpu3dError`, `restoreSecureBoot`), comme l'installation de la phase 12b. L'exécuteur est écrit
  contre un trait `Gpu3dGuest` (l'agent réel, ou un faux dans les tests).
- Installation : `Install` (certificat, mode test, `pnputil`) puis redémarrage, `Verify` jusqu'à « 3D controller | OK |
  0 ». **Découverte** : `bcdedit /set testsigning on` n'est effectif qu'au démarrage suivant, et `pnputil` refuse alors le
  catalogue (« l'éditeur d'un catalogue signé Authenticode n'était pas défini comme approuvé ») : sur une image neuve la
  première passe échoue forcément. L'exécuteur redémarre Windows une fois (identifiant de démarrage lu par `exec`) et
  rejoue `Install` ; un deuxième refus est un vrai échec.
- Désinstallation : `Uninstall` avec retrait du mode test (Secure Boot pourra être réactivé), arrêt de Windows, puis
  `gpu_driver_installed = false` et retour en `virtio`.
- Agent côté hôte (`fv-core/src/agent.rs`) : `AgentLink::exec_sync`, délai court (45 s) pour la lecture d'état du pilote.
  L'agent invité n'a pas changé (pas de `build-guest.sh` nécessaire).
- **Code Integrity (phase 10 §15.3)** : l'agent s'arrête déjà à l'étape `politique-ci` sans rien modifier ; l'exécuteur
  traduit cet échec en message clair (cause, commande `--remove-ci-policy` pour une VM jetable). La vérification
  finale lit les événements Code Integrity 3077/3004 (`wevtutil`) : si `viogpu3d` y figure, le message nomme la politique
  comme cause. Aucun retrait silencieux. Chemin joué en test unitaire uniquement (aucune image réelle avec politique).
- Moteur natif : rien de spécial côté backend (`--gpu virgl --3d-prefix` déduit du lanceur 3D) ; le refus « pile 3D
  absente » est fait à l'activation (`host_problem`), avant de couper Secure Boot.

## 3. Correctif `fv-vmm` : faute de traduction dans la fenêtre de blobs

Pendant le premier essai réel, le redémarrage qui suit l'installation a **arrêté `fv-vmm`** : « abandon de données non
décodable (ISV=0), instruction 0x2d004510 (stp SIMD), esr=0x92000046 (faute de traduction niveau 2), ipa dans la
fenêtre hostmem ». Cause probable (non prouvée, course) : le fil GPU démappe/remappe des blobs voisins (`hv_vm_unmap`
partiel du fond) pendant qu'un vCPU écrit dans un blob déjà mappé. Correctif (`hostmem.rs::heal`, `vm.rs`,
`esr.rs`) : sur une faute de traduction dont l'IPA tombe dans la fenêtre, prendre le verrou de la fenêtre (attend
l'opération en cours), remapper la page fautive (blob ou fond) et rejouer l'instruction (8 essais au plus par couple
pc/IPA et par seconde, sinon comportement d'avant). Les 20 premières réparations sont journalisées dans `vmm.log`
(« faute de traduction @… »). Tests unitaires (`esr`, `hostmem`). **Le correctif n'a pas été vu à l'œuvre** : la
faute ne s'est plus reproduite (trois redémarrages de plus sans aucune réparation journalisée). `fv-vmm` réinstallé
(`scripts/build-vmm.sh --install`).

## 3 bis. Plantage après la vérification du pilote

**Symptôme** (vu dans l'app, VM `app3d`, natif, 3D) : environ 2 s après la vérification du pilote, `fv-vmm : erreur fatale :
vCPU 0 : abandon de données non décodable (ISV=0) : instruction 0x2d004510 non prise en charge (pc=0x7ffe9190d580
esr=0x92000046 ec=0x24 far=0x153f779d100 ipa=0xbf82271100)`. `0x2d004510` = `stp s16, s17, [x8]` en mode utilisateur ;
DFSC 0x06 = faute de traduction du stage 2.

**Cause établie.** Journal ajouté (permanent, sobre) : chaque changement de base de la fenêtre hostmem (`hostmem +T :
base A -> B`), chaque changement de commande ou de BAR du GPU 3D (`pci gpu3d +T : commande … BAR …`), et, dans l'erreur
fatale d'une faute de données en fenêtre PCI, le BAR qui sert l'adresse et la base/taille de la fenêtre. Lecture des
journaux réels :

- Windows place le BAR hostmem (BAR 2, 4 Gio) en `0xbf00000000` (`BAR [0,0,c,bf,…]`, BAR 4 de 32 Kio juste en dessous,
  en `0xbeffff8000`) : l'IPA fautive `0xbf82271100` est bien dans `[0xbf00000000, 0xc000000000)`, à +0x82271100.
- À chaque redémarrage ou désactivation de l'adaptateur (`pnputil /restart-device`, `/disable-device`), Windows coupe le
  décodage mémoire (`commande 0x0416 -> 0x0410`) : `hostmem +…s : base 0xbf00000000 -> aucune`, puis le rétablit
  (`0x0410 -> 0x0416`, `base aucune -> 0xbf00000000`) 30 à 180 ms plus tard. Pendant ce laps, le pilote noyau lui-même
  écrit encore dans le BAR 4 (`pci +…s : écriture de 1 o à 0xbeffff8014 sans BAR actif : absorbée`).
- Pendant ce laps rien ne sert la fenêtre (`base = None`) : `heal` rend faux sans rien journaliser (c'est le silence
  observé), et un processus qui écrit encore dans un blob qu'il avait mappé fait une faute de traduction. Les accès
  décodés par le matériel allaient déjà au bus (écriture perdue, lecture à 1) ; **seules les instructions sans ISV**
  (toute instruction SIMD/FP : le matériel ne les décode jamais) tuaient la machine, parce que `insn.rs` ne connaissait
  que les registres entiers. L'hypothèse initiale (`set_base` qui démappe pendant la réaffectation) est donc exacte,
  l'agent déclencheur étant la coupure du décodage mémoire plutôt qu'un dimensionnement des BAR (ceux-ci se font avec
  le décodage coupé : le journal montre les écritures `0xffffffff` à `commande 0x0000`/`0x0400`, sans effet).
- Non reproduit tel quel : le fautif (écriture SIMD utilisateur dans un blob au moment exact de la coupure) ; la sonde
  `d3d11_mapstress.exe` (`guest/3d-probes`) écrit en boucle (`stp s16,s17`, `stp d`, `stp q`, `ldp q`) dans une texture
  « staging » mappée pendant les redémarrages : son mappage n'est pas dans le BAR (elle meurt en 0xC0000005 quand le
  pilote repart, sans toucher la fenêtre). Les accès absorbés du noyau (octet de statut virtio) montrent en revanche le
  même cas (BAR coupé) pris en charge.

**Correctifs.**

1. `insn.rs` : chargements/rangements SIMD&FP — `LDR/STR/LDUR/STUR` de B, H, S, D, Q (décalage non signé, non mis à
   l'échelle, pré/post-indexé, registre décalé UXTW/SXTW/LSL/SXTX) et `LDP/STP/LDNP/STNP` de S, D, Q (décalage,
   pré/post-indexé), registres V lus/écrits par `hv_vcpu_get/set_simd_fp_reg` (`Vcpu::simd_reg`/`set_simd_reg`),
   Q en deux accès de 8 octets, chargement qui remet à zéro les bits hauts. Tests : `0x2d004510`, paires Q avec
   écriture de la base, registre unique, forme à registre d'index, instructions refusées.
2. `vm.rs`/`pci.rs` : un accès à une adresse de fenêtre PCI (32 ou 64 bits) qu'aucun BAR ne sert n'arrête plus jamais la
   machine : écriture ignorée, lecture à 1 (`PciHost::mmio_read/write`, journal limité à 20 lignes « absorbée ») ; si
   l'instruction n'est pas décodable, elle est sautée (`pc += 4`, journal « instruction non décodable … sautée »).
   Ailleurs (RAM ordinaire, autre région) le comportement d'avant demeure (fatal avec contexte). Test `pci` :
   décodage coupé puis BAR déplacé.
3. `hostmem::heal` est **conservé** : il ne sert pas dans ce cas (base `None`), mais couvre la course théorique
   (remappage d'un blob voisin par le fil GPU) que le SIMD émulé ne saurait réparer (une écriture absorbée serait
   perdue alors que la page existe). Rien n'indique qu'il soit inutile ; il n'a toujours pas été vu à l'œuvre.

**App et `fvctl`** (arrêt inattendu). `fv_backend::crash` : le backend ajoute un en-tête de séance au journal du
moteur (`vmm.log` ou `qemu.log`) avant chaque lancement ; `unexpected_stop` regarde, VM arrêtée et **sans**
`run/stop-requested`, la dernière ligne `fv-vmm : erreur fatale : …` (ou `panicked at`, ou une erreur `qemu-system-aarch64:`
hors avertissements) **de la séance courante**. Une extinction normale de Windows ne laisse aucune de ces lignes ; un
arrêt demandé (`fvctl stop`, app) pose le marqueur. `VmInfo.unexpected_stop` (JSON de `fvctl status` aussi), FFI
`unexpectedStopDetail`/`unexpectedStopLog`, `fvctl status` : « ATTENTION: la machine virtuelle s'est arrêtée de façon
inattendue », la ligne d'erreur et le chemin du journal. Fiche de l'app : bandeau orange « La machine virtuelle s'est
arrêtée de façon inattendue », la ligne d'erreur, boutons « Afficher le journal dans le Finder » et « Ouvrir dans
Console » (`UnexpectedStop.swift`, `UnexpectedStopTests`). Limites : un `fv-vmm` tué sans message (SIGKILL, signal) ou un
QEMU mort sur signal ne laisse aucune ligne : non détecté (on ne le distingue pas d'une extinction de Windows).

**Validation réelle** (`app3d`, natif, Secure Boot actif au départ, 3 cycles complets sans arrêt de `fv-vmm`) : activation
3D automatique (coupure de Secure Boot, installation, redémarrages, vérification « 3D controller | OK | 0 », 53 à 57 s)
→ bureau 3D → `dxdiag /t` (« Red Hat VirtIO GPU 3D controller », DDI 11.1, niveaux 11_1…9_1, « No Problem ») → charge
(`d3d11_probe` x4, `d3d11_mapstress`) avec `pnputil /scan-devices`, `/restart-device`, `/disable-device`, `/enable-device`
→ désactivation (`--auto-driver --restore-secure-boot`) → Secure Boot « actif », GPU `virtio`. Chaque réinitialisation de
l'adaptateur produit les lignes « base 0xbf00000000 -> aucune » et « écriture … sans BAR actif : absorbée ».

**Point ouvert, côté invité (non corrigé).** Après **cinq** réinitialisations consécutives de l'adaptateur (essais :
12 redémarrages rapprochés ; 3 redémarrages + désactivation/activation ; 5 redémarrages à 4 s d'intervalle), Windows se
fige : vCPU 0 en boucle dans le noyau (compteur de programme alternant entre deux adresses, interruptions autorisées, aucune
sortie vers le VMM), vCPU 1 à 3 au repos, fil GPU 3D inactif, agent muet, écran figé ; `fv-vmm` ne meurt pas, `stop
--force` rétablit. Quatre réinitialisations passent toujours. Cause non établie (boucle du pilote d'affichage ou de Windows
après des redémarrages répétés ; non attribuée à `fv-vmm`) : à reprendre avec un débogueur noyau. Hors de ce scénario
d'abus (cycles ci-dessus : au plus trois réinitialisations par séance) rien d'anormal.

## 4. Test réel de bout en bout (VM neuve `gpu3d`, natif, Secure Boot actif par défaut, sans app)

| Étape | Durée |
|---|---|
| `create --unattended` + `start` jusqu'à Windows installé, redémarré, agent connecté | 6 min 51 s (extinction à 6:46, agent 5 s après) |
| Avant : `Confirm-SecureBootUEFI` = True, mode test inactif, « Red Hat VirtIO GPU DOD controller » | |
| `stop` + `gpu … virgl --auto-driver` (Secure Boot coupé) | 4 s |
| `start` : agent, install, 2 redémarrages, vérification (essai propre) | **87 s** |
| `gpu … virtio --auto-driver --restore-secure-boot` : désinstallation, arrêt, 2D, Secure Boot réactivé | 12 s |
| Redémarrage en 2D jusqu'à l'agent | 5 s |

Vérifications (avant la désactivation) : pilote « Red Hat VirtIO GPU 3D controller | OK | 0 | 100.6.101.58000 » ;
`dxdiag /t` : carte « Red Hat VirtIO GPU 3D controller », DDI 11.1, **niveaux 11_1, 11_0, 10_1, 10_0, 9_3, 9_2, 9_1**, WDDM 2.2, 4096 Mo
dédiés, « Device Problem Code : No Problem » (D12 non listé par la carte virtio ; la carte « Basic Display » de session 0
affiche 12_1) ; `d3d11_probe.exe` : `D3D11CreateDevice` = 0, rendu et relecture du pixel OK ; `vk_probe.exe` (ICD chargé
par chemin dans le magasin de pilotes : `vulkan_virtio.dll` n'est pas dans le chemin de recherche) : « Virtio-GPU Venus
(Apple M5) », Vulkan 1.1, triangle rendu et relu, OK. Bureau 3D 3840x2400 avec le filigrane « Mode test »
(capture temporaire). Après désactivation : adaptateur DOD OK, pas d'erreur 43, mode test inactif, certificat retiré,
`Confirm-SecureBootUEFI` = **True**. Les sondes ont été copiées dans `C:\fvprobe` par `exec` (base64) ; les
exécutables viennent de `target/guest/3d` (`scripts/build-3d-probes.sh`).

Premier essai (état sale) : 1) refus `pnputil` en première passe (voir § 2), 2) arrêt de `fv-vmm` (§ 3), 3) reprise
par `fvctl start` (tâche `verify` conservée) : vérification en 13 s. La reprise après arrêt a donc aussi été exercée.

Ce que l'app afficherait : après confirmation, la fiche indique « pilote 3D à installer : l'installation commence dès que
Windows tourne… » (VM arrêtée), puis au démarrage le bandeau « Installation du pilote 3D dans Windows (mode test,
certificat), puis redémarrage… », « Vérification du pilote 3D après le redémarrage… », puis « Pilote 3D : installé dans
Windows » ; à la désactivation, « Désinstallation du pilote 3D, arrêt de Windows puis retour à l'affichage 2D… »,
puis la boîte « Réactiver Secure Boot ? ». **Non vérifié à l'écran** (pas de pilotage de l'app).

## 5. Mesures de base (natif, 3D, 3840x2400, `vnc_perf` 10 s, pas de 16 ms)

- **56,4 à 57,0 images/s** (plafond de la mesure), latence moyenne **5 ms**, maximale 17 ms.
- CPU de `fv-vmm` : ~20 à 24 % au repos ; pendant la mesure, échantillons `top` de 76 %, 111 % et 193 % (≈ 125 %
  en moyenne). RSS ≈ 7,3 Gio (invité 6 Gio). Le `win11-test` de l'utilisateur tournait en parallèle sur le même GPU.
- Repères : phase 10 §15.3 : 59,9 images/s, 11 ms, ~175 % de CPU à 1024x768 ; phase 7a QEMU : ~33 images/s, 4 ms.
  Résolutions et machines différentes : comparaison indicative.

## 6. Étude (sans implémentation) : OpenGL et Direct3D 12 dans l'invité

Basée sur les sources locales (virglrenderer, Mesa/utmapp, DXMT dans `~/Library/Caches/Ferrovisor/3d*`), la phase 7a
et la connaissance publique de Mesa et de vkd3d-proton ; **rien n'a été téléchargé ni construit pour cette étude** et les
faits sur Mesa/vkd3d-proton hors de ces dépôts sont à revérifier avant de s'engager.

### OpenGL

- État : le pilote expose Neptune (D3D11, capset 7) et Venus (Vulkan, capset 4). Pas d'ICD OpenGL ; `opengl32.dll`
  de Windows ARM64 n'accélère pas sans ICD (le « OpenGL Compatibility Pack » de Microsoft passe par D3D12 : inutile ici).
- Piste : **Mesa zink sur Venus** dans l'invité. Zink traduit OpenGL en Vulkan ; Venus fournit le Vulkan. Windows
  charge un ICD OpenGL déclaré dans l'INF du pilote (valeurs `OpenGLDriverName`/`OpenGLVersion` de la clé de
  périphérique), donc `opengl32` → client WGL (ICD `libgl-gdi` de Mesa avec zink, ou `wgl` de Mesa) → zink → ICD
  `vulkan_virtio.dll`.
- Obstacles : (a) construire Mesa pour Windows ARM64 (et ARM64X si les jeux x64 émulés comptent) avec MSVC ou clang-cl,
  `-Dgallium-drivers=zink`, les en-têtes WDK non nécessaires pour le WGL gdi mais le dépôt `utmapp/mesa@neptune` a ses
  propres modifications à rebaser ; (b) zink exige des extensions Vulkan (transform feedback, `VK_EXT_custom_border_color`,
  etc.) : le Vulkan 1.1 de Venus sur MoltenVK en manque probablement (MoltenVK est lui-même limité : pas de geometry
  shader, tessellation partielle), ce qui plafonne OpenGL à un niveau 3.x/4.x bas, voire à du GL compatible ; (c) double
  traduction GL→Vk→Metal, coût CPU et latence ; (d) un ICD WGL nécessite une surface de présentation : zink sous
  Windows s'appuie sur le swapchain Vulkan de WGL gdi (copie logicielle par `SwapBuffers`), peu performant ; (e) l'INF
  est signée par notre certificat de test, donc rien de nouveau côté signature.
- Effort estimé : prototype (GL 3.3 zink, un exécutable de test) 2 à 3 semaines ; utilisable pour des applications
  réelles (WGL complet, ARM64X, présentation correcte) 6 à 10 semaines, avec risque élevé sur les extensions MoltenVK.
  Alternative évaluée et écartée : Mesa virgl invité (pas d'UMD Windows virgl, le KMD ne parle pas virgl), llvmpipe
  (logiciel).

### Direct3D 12

- État : Neptune annonce « pas de D3D12 » (DXMT n'a pas de `D3D12CreateDevice` exporté ; sa branche D3D12
  `-Denable_d3d12=true`, ~6500 lignes dans `src/d3d12`, est expérimentale et ne compile pas à la révision figée, voir
  phase 7a-d3d11 §5). L'adaptateur virtio affiche pourtant `D3D12_GRAPHICS` dans ses attributs dxdiag : les applications
  tentent D3D12 puis échouent à `D3D12CreateDevice`.
- Piste A, **vkd3d-proton dans l'invité sur Venus** : vkd3d-proton traduit D3D12 vers Vulkan 1.3 (utilise
  massivement `VK_KHR_dynamic_rendering`, descripteurs indexables, buffer device address, mutable descriptors, etc.).
  Obstacles : vkd3d-proton cible Linux/Wine (pas de build Windows natif officiel, dépendance à `winevulkan`/au chargeur
  Vulkan Windows, API Win32 à adapter) ; il exige des fonctionnalités Vulkan que MoltenVK n'a pas ou a partiellement
  (descripteurs « bindless » complets, `VK_EXT_descriptor_indexing` complet, geometry/tessellation, ROV) ; DXIL → SPIR-V
  par dxil-spirv ; et il faudrait enregistrer un `d3d12.dll` utilisateur chargé par le runtime, que Windows ne
  laisse pas remplacer (`d3d12.dll` système, protégé) : il faudrait un UMD D3D12 (Neptune a un squelette D3D12, `triton`)
  ou un redirecteur par application. Effort : 3 à 6 mois, risque très élevé, résultat probablement limité aux titres
  tolérants.
- Piste B, **D3D12 côté hôte** : Neptune sérialise déjà les appels D3D11 ; faire de même pour D3D12 exige un moteur D3D12→Metal
  sur l'hôte. DXMT D3D12 (WIP) ou Metal « sur » le travail de MoltenVK/vkd3d. Obstacles : DXIL → Metal (compilateur
  `metal` d'Xcode installé requis, déjà nécessaire pour DXMT), modèle de racine/descripteurs, barrières,
  exécution indirecte, protocole Neptune D3D12 à finir côté invité (UMD D3D12 de `utmapp/mesa` à compiler et
  valider). Effort : 4 à 8 mois dont l'essentiel est le moteur hôte ; dépend de l'avancement amont de DXMT (suivre
  son dépôt, qui est la voie la moins chère si elle aboutit).
- Recommandation : OpenGL via zink d'abord (borné, et utile à beaucoup d'applications anciennes) ; D3D12 par la piste B
  en suivant DXMT amont, sans lancer de développement propre avant qu'il compile ; la piste A seulement si Venus gagne
  les extensions nécessaires sur MoltenVK.

## 7. Points douteux et à valider dans l'app

- Toute l'interface (dialogues, bandeau, « Réessayer », proposition Secure Boot, démarrage automatique de la VM à la
  désactivation) : compilée et testée en logique pure (`Gpu3dFlowTests`), jamais vue à l'écran.
- L'app embarquée n'est pas candidate pour `virgl::find_prefix` (phase 10 §15.4) et le paquet du pilote doit être dans
  ses Resources : `host_problem` le dit si absent, à vérifier dans un bundle construit par `build-app.sh`.
- Chemin « politique Code Integrity » : message testé en unitaire, jamais joué dans une VM réelle.
- Le correctif `heal` de `fv-vmm` : course non reproduite ; la vraie cause du plantage (décodage mémoire coupé) est traitée en § 3 bis.
- Gel de Windows après cinq réinitialisations consécutives de l'adaptateur (§ 3 bis) : non élucidé.
- Sous QEMU : même cœur Rust, mais l'exécuteur n'a pas été essayé sous ce moteur ici (seul le natif a été testé).
- Une activation sur une VM conservant l'ancien état (pilote noté installé, par ex. après un essai manuel) arme
  `verify` et non `install`.
