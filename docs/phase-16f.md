# Étape 16f : installation automatique depuis une ISO (Linux)

Document tenu à jour au fil de l'étape. **Temps 1** (sans aucune ISO d'installateur : rien n'a été
téléchargé) : tout le code, testé sur de petites ISO factices produites par `fv-image`. **Temps 2**
(essais réels sur les ISO que l'utilisateur fournira) : à faire ; chaque point à vérifier est
marqué **[à vérifier]** et repris dans la section « Hypothèses ».

## 1. Choix : comment lancer l'installateur sans intervention

Il faut trois choses : que l'installateur trouve ses réponses, qu'il démarre sans menu ni
question, qu'il s'éteigne à la fin. Aucune n'est possible avec l'ISO seule : les installateurs ne
lisent leur fichier de réponses que si le noyau reçoit des paramètres (`auto=true`, `autoinstall`,
`inst.ks=`), sauf Fedora (volume `OEMDRV`, lu sans paramètre, mais dont le menu GRUB attend 60 s).

Options étudiées :

| Option | Verdict |
|---|---|
| Frappe au clavier dans le menu GRUB de l'ISO (touche `e`, édition de la ligne `linux`) | Écartée : aveugle, dépend du menu de chaque version, casse au moindre changement de thème. |
| Modifier l'ISO de l'utilisateur (réécrire `grub.cfg`, ajouter un initrd) | Écartée : on ne modifie jamais un fichier de l'utilisateur ; casse la signature de l'ISO et ses sommes. |
| Média de réponses seul (`cidata`, `OEMDRV`) | Insuffisant : Subiquity demande confirmation sans `autoinstall` au noyau ; Debian n'a pas d'équivalent. |
| **Un média d'amorçage généré par Ferrovisor** (retenu) | Voir ci-dessous. |

**Retenu : un seul petit média `answers.iso` par VM**, généré en Rust, branché **avant** l'ISO
(le firmware démarre le premier lecteur) :

- amorçable en UEFI (El Torito, image FAT16 écrite par `fv-image::fatimg`) ;
- l'image FAT contient `shim` et `GRUB` **signés, extraits de l'ISO de l'utilisateur** (aucun
  binaire tiers dans le dépôt) à `EFI/BOOT/` et un `grub.cfg` généré, posé à tous les endroits où
  le GRUB signé d'une distribution peut le chercher (`EFI/BOOT`, `EFI/debian`, `EFI/ubuntu`,
  `EFI/fedora`, `EFI/kali`, `boot/grub`) ;
- Secure Boot reste valable : la chaîne est celle de l'ISO (shim signé Microsoft, GRUB signé
  par la distribution, noyau signé, chargé depuis l'ISO) ; le `grub.cfg` n'est pas signé mais
  n'est pas vérifié non plus (c'est une configuration, comme celle d'une installation normale) ;
- `grub.cfg` : `timeout=0`, cherche l'ISO par le **chemin de son noyau** (`search --file`), charge
  noyau et initrd depuis l'ISO avec les paramètres de l'installateur, sans menu ;
- la **charge utile** est dans le même média : fichiers de réponses (`user-data`/`meta-data` pour
  Subiquity, étiquette `cidata` ; `ks.cfg` pour Anaconda, étiquette `OEMDRV` ; `preseed.cfg` et
  un script dans un initrd supplémentaire pour Debian et Kali), et l'agent Ferrovisor ;
- le hachage du mot de passe n'est jamais sur la ligne de commande du noyau (visible dans
  `/proc/cmdline` et dans le journal série) : seulement dans les fichiers du média.

Debian et Kali : `preseed.cfg` et `fv.sh` sont glissés dans un **second initrd** (archive `cpio`
newc compressée, `fv-image::cpio`) que GRUB passe à la suite du premier (`initrd a b`) ; le
noyau concatène les deux, `debian-installer` charge `/preseed.cfg` de la racine de l'initrd.
Aucun octet de l'initrd d'origine n'est modifié.

## 2. Reconnaissance de l'ISO (`fv-image::isoread`, `fv-image::linuxinstall`)

Lecteur ISO 9660 en lecture seule (Rock Ridge, Joliet, El Torito), borné : taille de répertoire,
nombre d'entrées, profondeur, extents vérifiés contre la taille du fichier, jamais de lien suivi.
Mêmes garde-fous pour le lecteur FAT de l'image EFI de l'ISO (chaînes de clusters bornées, pas de
boucle). Des tests nourrissent les deux avec des fichiers tronqués et mensongers.


## 3. Résultats des essais réels (moteur natif, ISO officielles, VM `t16f-*`)

Mesures : création + démarrage jusqu'à « agent connecté », sans aucune intervention.

| Distribution | Reconnue | Durée | Compte/mdp | Nom d'hôte | fr_FR, clavier fr, Paris | Agent | root | SSH | Secure Boot | ISO/média |
|---|---|---|---|---|---|---|---|---|---|---|
| Debian 13.8 netinst | oui | 2 min 13 s (2 min 38 s à deux VM) | oui (hachage conforme, vérifié sans affichage) | oui | oui (après correction du clavier) | relié | verrouillé | actif | actif | éjectés, `answers.iso` effacé |
| Kali 2026.3 netinst | oui | ~3 min 20 s | oui | oui | oui | relié | verrouillé | à activer (corrigé, à revérifier) | inactif (voulu) | idem |
| Ubuntu Server 26.04.1 | oui | 4 min 50 s | oui | oui | oui | relié | verrouillé | actif | actif | idem |
| Fedora Everything 45 | oui | 6 min 04 s | oui | oui | oui | relié | verrouillé | actif, SELinux Enforcing | actif | idem |
| Alpine 3.25 | non reconnue, message clair, assisté possible | | | | | | | | | |

Secrets : le sel du hachage n'apparaît dans l'invité que dans `/etc/shadow` (Debian, Ubuntu à revérifier) et, pour
Fedora, dans `/root/anaconda-ks.cfg` et `/root/original-ks.cfg` (0600 root) ; aucune lecture possible par le compte
ordinaire. Rien dans le dossier de la VM ni dans les journaux côté Mac après finalisation.

## 4. Défauts trouvés en réel et corrigés

1. GRUB signé cherche sa configuration sur le CD (`(cd0)/EFI/debian/grub.cfg`), pas dans l'image FAT El Torito :
   tout l'arbre d'amorçage est dupliqué dans l'arbre ISO, répertoires de distribution en minuscules (GRUB sensible à la casse).
2. d-i sur console série : la langue préconfigurée `fr` est ignorée (seuls C et English) : langue d'installateur `en`,
   la locale `fr_FR.UTF-8` reste celle du système.
3. d-i `apt-setup` analyse `/dev/sr0` : le média de réponses fait échouer « apt configuration problem ». L'agent est copié
   en mémoire à l'étape `part`, puis le lecteur est retiré (`/sys/block/srN/device/delete`).
4. `say()` du script écrasait la variable `t` (cible) : `late` installait dans `/dev/ttyAMA0`. Variable renommée + test.
5. Nom de la carte réseau (enp0s5 puis enp0s4 sans lecteur optique) : réseau absent au premier démarrage.
   Fichier `.link` par pilote (pas par MAC, pour que les clones gardent leur réseau).
6. Clavier non appliqué : `regional setup` enregistre désormais `keyboard=`/`variant=`.
7. Kali : dépôt « security » inexistant : `apt-setup/services-select` vide. SSH installé mais désactivé : activé en fin d'installation.
8. Fedora : `@^minimal-environment` absent (avertissement qui bloque le hub Anaconda) : `@core`.

## 4 bis. Essais complémentaires (réels)

- Réseau coupé en cours d'installation Debian (`network cut`) : l'installateur affiche une erreur et attend ; aucun
  marqueur d'échec n'existe côté d-i, l'état reste « en cours » jusqu'au délai de 2 h (limite connue). `install cancel` :
  VM arrêtée, `answers.iso` effacé, disque vierge, ISO conservée ; `start` ouvre alors le menu Debian assisté.
- Arrêt forcé en cours d'installation : état « interrompue », `install retry` relance depuis le début et aboutit (5 min 53 s).
- Création depuis une image cloud Debian : inchangée (cloud-init terminé, compte créé).
- Windows : empreintes SHA-256 de `autounattend_full_xml()` et `autounattend_xml()` figées dans un test ; `unattend.rs` identique à HEAD.
- Ubuntu : durée très variable (4 min 50 s puis 17 min 47 s) à cause de `unattended-upgrades` pendant l'installation.
- Le sel du hachage n'apparaît dans `/var/log/syslog` que par les lignes `exec` de l'agent (commandes de test) ; l'agent
  journalise les lignes de commande exécutées.

## 5. Reste à faire / vérifier

Revérifier Kali (SSH) et Ubuntu (fuites, langue) après ces corrections ; échec provoqué (réseau coupé), annulation,
reprise manuelle, installation assistée sans `--unattended`, image cloud, FFI/Swift (fait : swift test et build de l'app OK).
Points douteux : sudo demande un mot de passe (défaut des installateurs) ; Anaconda peut s'arrêter au hub si un spoke
avertit (l'état reste « en cours » jusqu'au délai de 2 h).

## 6. Contre-vérification (code final, 2026-12-18)

- Kali : 2 min 49 s ; Fedora : 3 min 35 s (les deux en parallèle, 3 vCPU). Compte, français, clavier, heure de
  Paris, root verrouillé, SSH actif, agent relié, Secure Boot actif sous Fedora (SELinux Enforcing), lecteurs
  retirés, `answers.iso` effacé, aucun hachage lisible par le compte ordinaire ni côté Mac.
- Deux démarrages de plus avec une **seconde carte réseau** : la première garde toujours le nom et la
  configuration de l'installateur ; la seconde reste `eth1` (renommage refusé par udev, sans effet). Fedora la
  configure seule ; sous Kali et Debian (`ifupdown`) elle est à déclarer dans `/etc/network/interfaces`.
- Installateur muet depuis 10 min : le texte de progression invite à regarder l'écran de la VM (il n'y a toujours
  pas d'état « échec » avant 2 h si l'installateur attend une réponse sans l'annoncer).
- Jamais essayé : bureau graphique avec une installation depuis une ISO ; feuille de création de l'app à l'écran.
