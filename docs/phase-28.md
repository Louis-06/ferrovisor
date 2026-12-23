# Étape 28 : usage quotidien

## 28a. Processeurs, mémoire et disque après la création

App : *Résumé › Matériel › Modifier…* ; ligne de commande : `fvctl hardware <vm> [--cpus N] [--memory Mio] [--disk Gio]`. La VM
doit être arrêtée. Le disque ne fait que grandir : le rétrécir détruirait des données.

Au démarrage suivant, l'agent donne l'espace ajouté à la partition du système (`crates/fv-core/src/hardware.rs`). La demande reste
dans `disk-grow` jusqu'à un résultat : un arrêt au milieu ne la perd pas.

| Système | Obstacle après la partition | Traitement |
|---|---|---|
| Windows | partition de récupération | recréée en fin de disque (procédure Microsoft KB5028997), WinRE réactivé |
| Linux (ext4) | éventuel swap | déplacé en fin de disque avec le même UUID |

Autre disposition (LVM, btrfs, partition de données) : rien n'est modifié, l'app l'indique.

| Essai (clones jetables) | Résultat |
|---|---|
| Windows 64 vers 80 Gio | `C:` agrandi, WinRE actif, volume sain (3 min 30) |
| Ubuntu 32 vers 40 puis 44 Gio | racine agrandie |
| Ubuntu avec swap, 46 vers 60 Gio | swap déplacé, `sfdisk --verify` sans erreur |

## 28b. Pause et suspension

| | Pause | Suspension |
|---|---|---|
| Commande | `fvctl pause` / `resume` | `fvctl suspend`, puis `start` ou `resume` |
| Processeur du Mac | libéré | libéré |
| Mémoire du Mac | gardée | libérée (écrite sur le disque) |
| Survit à un redémarrage du Mac | non | oui |
| Avec la 3D | oui | non |

La suspension est un instantané à chaud dont la VM ne repart pas (`crates/fv-core/src/suspend.rs`). Le fichier `suspended` du
bundle en garde l'identifiant. Tant qu'il existe, instantanés, clones et matériel sont refusés : la mémoire décrit le disque tel
qu'il est. Une reprise en échec garde l'état ; `fvctl suspend --discard` l'abandonne.

La reprise utilise la configuration du démarrage de la séance (`run/session.json`) et ses dossiers virtio-fs. Un réglage modifié
entre-temps compte au démarrage suivant. L'agent remet ensuite l'horloge à l'heure, sous Windows aussi.

| Essai (clones jetables, sans 3D) | Résultat |
|---|---|
| Windows : Bloc-notes et Explorateur ouverts | fenêtres et texte non enregistré retrouvés |
| Ubuntu | même processus après reprise, écriture 3,8 s, reprise 2,4 s, heure juste |
| Ubuntu : agent mis à jour et son coupé pendant la séance | reprise correcte, réglage gardé |

### Pourquoi pas avec la 3D

L'état du moteur de rendu (textures, programmes Metal) ne se sauvegarde pas. Deux contournements essayés sous Windows, abandonnés :

- mise en veille prolongée de Windows : l'extinction réussit, la reprise échoue (`0xC0000225`) ;
- désactiver la carte graphique le temps de la suspension : l'image revient, mais les logiciels ouverts plantent dans le pilote
  signé (`neptune_umd_arm64.dll`), que nous ne pouvons pas modifier sans perdre sa signature.

## 28c. Barre des menus et ouverture de session

L'icône de la barre des menus donne l'état des VM et les commande sans fenêtre ; l'app reste ouverte tant qu'elle est affichée
(menu *Ferrovisor › Icône dans la barre des menus*).

*Démarrer à l'ouverture de session* (ou `fvctl login-start <vm> on`) inscrit Ferrovisor dans les éléments d'ouverture du Mac et
démarre les VM choisies, une par une, une seule fois par session. Une VM suspendue reprend. Un clone ne garde pas ce choix.
Le lancement par macOS à l'ouverture de session n'a pas encore été essayé en vrai : il faut fermer la session du Mac.

## 28d. Mises à jour depuis GitHub

L'app affiche les nouveautés, télécharge l'image disque à la demande, compare sa somme à celle publiée à côté d'elle, la marque
« téléchargée » (Gatekeeper la contrôle comme un téléchargement du navigateur) et l'ouvre. Rien n'est installé tout seul : sans
compte développeur Apple, c'est à l'utilisateur d'approuver la nouvelle app.

La somme protège d'un fichier abîmé, pas d'un compte GitHub volé.

Essai : avec `FV_UPDATE_FROM=1.0.0-alpha.2`, l'app propose, télécharge et ouvre la vraie version alpha.3.

## 28f. Diagnostic à joindre à un signalement

*Aide › Exporter un diagnostic…* (ou `fvctl diagnostic rapport.txt`) écrit un fichier texte : versions, modèle du Mac, composants,
réglages techniques de chaque VM, fin des journaux du moteur et de l'agent, cause des derniers plantages de nos programmes.

N'y entrent jamais : le nom des VM, les dossiers partagés, la console série et le journal réseau. Le reste passe par un nettoyage
qui retire comptes, noms du Mac, chemins, adresses IP, MAC et web, courriels, jetons et mots de passe. Un nettoyage automatique
peut laisser passer un cas imprévu : l'app demande de relire le fichier avant de le publier.

## 28g. Essai complet avant une version

```sh
cargo build --release -p fvctl && cargo xtask vmm
FV_HOME=<dossier d'essai> cargo xtask trial <vm-windows> <vm-linux> <vm-3d>
```

Chaque VM est clonée et seul le clone démarre. L'essai met l'agent à jour, ouvre une fenêtre (Windows) ou lance une commande
(Linux), compare l'écran à celui du dernier essai accepté, suspend et reprend (pause avec la 3D), arrête et supprime le clone. Il échoue
aussi si un de nos programmes a planté pendant ce temps. Les images de référence restent dans `~/.ferrovisor/trial`, hors du dépôt.
