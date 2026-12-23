# Étape 20b : 3D Windows, fiabilité et résolution avant connexion

Essais faits avec `FV_HOME="$HOME/Library/Application Support/Ferrovisor-tests"`, un `fv-vmm` signé dans `target/signed`
(`FV_VMM`), sur le clone `t20b-win` de `base-sb` (jamais démarrée elle-même), converti
(`convert-backend --to native --drop-snapshots --gpu virtio`, 110 s), passé en 3D (`fvctl gpu t20b-win virgl --auto-driver`
puis, comme en 20a, `gpu-driver install --testsigning --remove-ci-policy --reboot`). Pilote `viogpu3d` : paquet déjà
présent dans `target/guest/viogpu3d-arm64` (rien reconstruit, rien téléchargé). Pile 3D installée
(`~/.ferrovisor/3d`) en lecture seule. Rien n'a été commité.

## 1. État des lieux mesuré

| Essai | Résultat |
|---|---|
| 5 démarrages/arrêts consécutifs (arrêt par l'agent, 3 à 7 s) | 5 sur 5 : bureau à 3840x2400 (capture), pilote « 3D controller OK 0 », agent connecté en 10 s (démarrage rapide de Windows) |
| Processus après chaque arrêt (`fv-vmm`, `virgl_render_server`, `fv-netd`, `fv-smbd`, `swtpm`) | 0 au bout de 5 s ; juste après l'ordre d'arrêt `fv-vmm` finit de se terminer et le serveur de rendu part dans la seconde qui suit (transitoire, pas une fuite) |
| `d3d11_probe` dans Windows (session 0, par l'agent) | `D3D11CreateDevice` = 0, rendu et relecture du pixel OK, à chaque cycle |
| `d3d11_mapstress` (30 s de `Map` en boucle) | terminé, 0 événement 4101/4116 |
| 15 `d3d11_probe` à la suite | mémoire de `fv-vmm` stable (4710,5 puis 4714,1 puis 4714,5 Mio), 5 processus de rendu avant et après |
| Redimensionnements à chaud 1920x1080, 1280x800, 2560x1440, 3840x2400 puis retour (GPU virtio) | appliqués à chaque fois, sonde D3D11 OK après chacun |
| Mise en veille de l'écran (`powercfg monitor-timeout 1`, 100 s, `send-key` pour réveiller) | pas d'écran noir : l'image reste le bureau (le GPU virtuel n'éteint rien), sonde OK |
| Instantané à chaud en 3D | **refusé par conception** (l'état du moteur de rendu de l'hôte ne se sauvegarde pas) avec un message clair ; `snapshot take --shutdown` puis `restore` : OK, démarrage normal, sonde OK |
| Événements Windows 4101 (TDR), 4116, 141 | **0** sur tout l'essai |
| Plantages de `fv-vmm`, écrans noirs | aucun |

Conclusion : sur ce clone, la 3D est stable. Les défauts trouvés sont dans la procédure d'activation (§ 3), pas dans le
moteur, l'hôte 3D ou le pilote. Aucun correctif de virglrenderer ou de DXMT n'est donc nécessaire ni préparé
(les sources ne sont de toute façon pas présentes : pas de `~/.ferrovisor/build-3d`).

## 2. Résolution avant connexion

### Ce qui a été mesuré (écran de connexion réel)

Le clone est configuré pour ne pas se connecter seul (image de test : compte `Admin` sans mot de passe, donc connexion
automatique de Windows ; un mot de passe aléatoire, jamais noté, est posé sur le clone par `net user`). L'écran de
connexion est capturé par `fvctl screenshot` (la taille du PNG est celle du mode Windows).

| Taille voulue (`fvctl display --resolution`) | Écran de connexion, EDID actuelle | Écran de connexion, EDID filtrée (essai, abandonné) |
|---|---|---|
| 3840x2400, 3840x2160, 2560x1440, 1920x1200 | exactement la taille | exactement la taille |
| 1920x1080, 1680x1050, 1600x900, 1440x900, 1280x720, 1024x768 | **1920x1200** | **1024x768** |
| 2048x1152 | non mesuré | 1920x1080 |

- Windows retient, **par moniteur** (identifiant dérivé de l'EDID, donc propre à chaque taille), la configuration
  d'affichage dans `HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers\Configuration\FVM00010_01_07EA_xx^…`. L'écran de
  connexion l'utilise. L'assistant de session (`follow_driver_size`) enregistre déjà la taille avec
  `SDC_SAVE_TO_DATABASE`. Vérifié : après une session ouverte à 1920x1080, l'écran de connexion suivant à 1920x1080 est bien en
  1920x1080 (alors qu'avant cette session il était en 1024x768 avec l'EDID filtrée).
- Donc : un changement de taille **à chaud** (app ou `fvctl display` VM en marche, sessions ouvertes) est retenu par Windows
  pour la fois suivante. Le défaut ne reste que pour **le premier démarrage à une taille jamais utilisée** (taille changée
  VM arrêtée, ou image neuve) avant la première ouverture de session.
- Pour une taille neuve, Windows choisit seul : le mode annoncé en timing standard par l'EDID de `fv-vmm` (1920x1200 pour les
  petites tailles, ce qui est mieux que 1024x768 et que la fenêtre met à l'échelle), ou 1024x768 si l'EDID ne propose rien
  de plus grand. Les tailles qui ne sont pas dans la table interne du pilote (1920x1200, 2560x1440, 3840x2160, 3840x2400)
  sont prises exactement.

### Solutions essayées, dans l'ordre demandé

1. **Mode préféré de l'EDID / `display_info`** : déjà annoncé (descripteur de mode détaillé = la taille voulue). Windows ne
   le prend pas pour les petites tailles. Essais : EDID sans timings standard (toujours 1024x768) et EDID dont les timings
   ne dépassent pas la taille voulue (1024x768 : **pire** que 1920x1200). Code abandonné, `virtio_gpu.rs` inchangé.
2. **Valeur de registre posée par l'agent** : `HKLM\SYSTEM\CurrentControlSet\Control\Video\{GUID viogpu3d}\0000`,
   `DefaultSettings.XResolution`, `YResolution`, `BitsPerPel` posés (1280x800 puis démarrage avec une EDID 1280x720) :
   **sans effet**, l'écran de connexion reste à 1024x768. Un pilote WDDM ignore ces valeurs (réservées à l'ancien modèle). L'écriture
   directe dans la base `Configuration` demande l'identifiant du moniteur (hachage de l'EDID, non documenté) et plusieurs
   dizaines de valeurs binaires : fragile, et sans bénéfice (l'entrée n'existe qu'après le premier démarrage à cette taille,
   donc après l'affichage fautif ; la session la crée de toute façon).
3. **Option du pilote viogpu3d lue au démarrage** : suppose de modifier le pilote (marquer comme préféré le mode de
   `display_info` même s'il est dans la table interne). Les sources ne sont pas locales (compilées dans une VM Visual Studio,
   exclu ici). **Non fait.**

> **Corrigé à l'étape 27b (2026-12-23) :** variante réduite de l'option A, avec l'accord de l'utilisateur. Voir `docs/phase-27.md`.

### Options restantes (décision de l'utilisateur, rien n'est ajouté)

- **A. Assistant dans la session de connexion** : un programme SYSTEM qui appelle `SetDisplayConfig` sur le bureau Winlogon. Il
  tourne avec les droits les plus élevés sur l'écran où l'on tape le mot de passe : surface d'attaque réelle (entrée d'un
  utilisateur non connecté, canal avec l'agent). À proscrire sans accord.
- **B. Pilote reconstruit** (Visual Studio dans une VM, téléchargements) : le mode de `display_info` redevient préféré. Aucune
  surface d'attaque en plus, mais un pilote de plus à maintenir. À faire pendant la phase d'empaquetage.
- **C. Statu quo documenté** (retenu) : `fvctl display` prévient maintenant, pour une VM Windows 3D arrêtée, que le premier démarrage
  à une taille neuve montre un écran de connexion plus grand ou en 1024x768 ; changer la taille VM en marche l'évite.

## 3. Activation plus simple et plus fiable

Défauts observés pendant l'activation réelle (`fvctl gpu t20b-win virgl --auto-driver`, `fvctl start`) :

1. **Cinq minutes d'attente pour un échec certain.** Sans retrait de la politique Code Integrity (qui reste manuel : décision
   de sécurité inchangée), Windows répond « erreur 39 » et la vérification attendait le délai complet avant de lire le
   journal. Maintenant, si l'agent lit une politique appliquée (`ci_read`) et que l'adaptateur 3D reste en erreur 39 ou 52 pendant 30 s
   (`Gpu3dTimings.ci_early`), l'opération échoue tout de suite avec le message explicatif. Message complété : `--reboot`, et
   comment constater que ça a marché.
2. **« occupé » avec un état faux.** La vérification interroge l'agent toutes les 5 s ; une commande `fvctl agent … gpu-driver`
   lancée en même temps recevait « ÉCHEC (étape occupé) » suivi d'un état vide (« mode test inactif, certificat non… »), qui fait
   croire à une VM vierge. L'agent répond maintenant à `status` même pendant une opération (lecture seule, sans verrou), et
   `fvctl` réessaie (8 fois, 3 s) puis dit clairement qu'une opération est en cours au lieu d'afficher cet état. Vérifié :
   trois `status` simultanés répondent.
3. **Échec périmé.** Après avoir réparé à la main (retrait de la politique, redémarrage), la fiche et `fvctl gpu` affichaient
   encore « ÉCHEC de l'opération automatique ». `gpu-driver status` ou `install` qui constate le pilote chargé efface maintenant cet échec
   (`Manager::confirm_gpu_driver_loaded`, sans effet pendant une désinstallation armée). Vérifié sur le clone.
4. Rappel : un agent plus ancien que la détection des politiques ne les lit pas (`agent update`, déjà expliqué en 18a) ; l'app le met
   à jour seule, `fvctl` non.

La décision de sécurité est inchangée : mode test obligatoire, aucune politique Code Integrity retirée sans
`--remove-ci-policy` explicite.

## 4. Tests

- `fv-core` : `politique_ci_appliquee_et_code_39_abandonne_sans_attendre_le_delai_complet`,
  `code_39_sans_politique_lue_attend_le_delai_complet` (conditions de `ci_policy_blocks_driver`),
  `pilote_constate_charge_efface_l_echec_memorise`.
- L'agent (Windows) et `fvctl` : couverts par l'essai réel ci-dessus ; la logique du verrou `status` n'a pas de test unitaire
  (cible Windows uniquement).

## 5. Limites

- Linux 3D : non traité (en pause, `docs/phase-16g.md`).
- Instantané à chaud en 3D : impossible (limite du moteur de rendu hôte), message déjà clair.
- Un seul clone, une seule image Windows (26100) ; la compatibilité avec d'autres versions de Windows n'est pas mesurée.
- Écran de connexion : voir § 2, premier démarrage à une taille neuve.
- La mise en veille de l'écran ne coupe rien côté hôte : le risque d'écran noir au réveil n'est pas représentatif d'un vrai moniteur.
