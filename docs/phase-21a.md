# Étape 21a : débit d'écriture des dossiers partagés

Trois lenteurs mesurées, trois causes trouvées. Aucune n'était celle qu'on soupçonnait au départ : tout est venu de la mesure.

Mesures faites sur des clones de test (Windows 11 ARM : clone de `base-sb` ; Linux : clone de `bureau-ubuntu`), 4 vCPU, M5.
« Avant » = le code du dernier commit, « après » = le code de cette étape. Les nombres varient d'une exécution à l'autre
(plusieurs essais par ligne : on donne la fourchette).

## Résultats

| Mesure | Avant | Après |
|---|---|---|
| Linux, virtio-fs : écriture de 1 Gio (`dd bs=1M`) | 207 à 594 Mo/s | 3 200 à 4 400 Mo/s |
| Linux, virtio-fs : écriture de 512 Mio de données aléatoires | 207 à 528 Mo/s | 3 000 à 3 400 Mo/s |
| Linux, virtio-fs : écriture 1 Gio avec `fsync` | 218 à 594 Mo/s | 3 500 à 4 250 Mo/s |
| Linux, virtio-fs : lecture de 1 Gio | 4 850 Mo/s | 4 400 à 5 000 Mo/s (inchangé) |
| Linux, virtio-fs : copie partage vers disque | 3 700 Mo/s | 3 700 Mo/s (inchangé) |
| Linux, virtio-fs : 1000 fichiers de 4 Kio (écriture) | 0,91 s | 0,91 s (le disque local de l'invité : 0,66 s) |
| Windows, `fv-smbd` : écriture de 1 Gio vers Z: | 61 à 65 Mo/s | 390 à 430 Mo/s |
| Windows, `fv-smbd` : lecture de 1 Gio Z: vers la mémoire | 52 Mo/s | 200 à 250 Mo/s (parfois 80 à 120) |
| Windows : copie Z: vers C: (1 Gio) | 3 Mo/s (342 s) | 250 à 330 Mo/s (parfois 100 à 130) |
| Windows : copie C: vers Z: (1 Gio) | 84 Mo/s | 260 à 330 Mo/s |
| Windows : 1000 fichiers de 4 Kio, écriture / lecture sur Z: | 1,0 s / 2,2 s | 0,8 s / 1,6 s |
| Linux, TCP hôte vers invité (curl) par le NAT | 85 Mo/s | 85 Mo/s (inchangé) |
| `fv-smbd` seul, banc interne (écriture / lecture en série, signature CMAC) | 48 / 48 Mo/s | 721 / 725 Mo/s |
| Signature AES-CMAC seule (1 Mio par message) | 99 Mo/s | 2 900 Mo/s |

Intégrité : un fichier de 1 Gio aléatoire copié de Z: vers C: puis de C: vers Z: dans Windows a la même empreinte SHA-256
que l'original sur le Mac.

## 1. virtio-fs : l'invité envoyait une requête par page de 4 Kio

Le serveur FUSE n'acceptait pas `FUSE_BIG_WRITES` dans sa réponse à `INIT`. Sans cet accord, le noyau Linux découpe chaque écriture en
requêtes de 4 Kio : 254 000 requêtes pour 1 Gio, chacune avec sa sortie de la VM et son interruption. Le serveur lui-même ne
travaillait que 0,7 s sur 2 s (2,8 µs par requête) : tout le reste était du va-et-vient.

Correctif : `FUSE_BIG_WRITES` ajouté aux fonctions acceptées (`fuse_server.rs`, un test vérifie l'accord). Les écritures partent
maintenant en requêtes de près de 1 Mio.

Pistes de la demande examinées et **non retenues**, car la mesure montre qu'elles ne serviraient plus à rien : le serveur passe
environ 0,1 s par Gio (copie depuis l'invité 40 ms, `pwrite` 50 ms) pour un total de 0,25 à 0,3 s, le reste est la copie de l'invité
lui-même. Un fil de service par file, `pwritev` sans copie, des requêtes plus grosses gagneraient moins de 30 % pour un risque réel
(état de FUSE partagé, instantanés à chaud, `reset`). `FUSE_WRITEBACK_CACHE` n'est pas activé non plus : il change la cohérence
avec les modifications faites côté Mac. À reprendre si un jour la mesure l'exige. La sécurité du serveur FUSE n'a pas été touchée
(`openat` relatif, `O_NOFOLLOW`, `valid_name`, contrôles `dev/ino`, bornes).

## 2. `fv-smbd` : le calcul logiciel de la signature

La signature SMB est obligatoire. Le crate `aes` n'utilise les instructions AES du processeur que si le drapeau de compilation
`--cfg aes_armv8` est donné : sans lui, tout est calculé en logiciel. L'AES-CMAC (calcul en chaîne, impossible à paralléliser)
tournait à 99 Mo/s, donc chaque écriture de 1 Mio coûtait 10 ms de signature à vérifier. (L'AES-GMAC n'avait pas ce défaut : il
tourne à 1 250 Mo/s, mais reste plus lent que le CMAC matériel. Le défaut reste donc le CMAC.)

Correctif : `.cargo/config.toml` donne `--cfg aes_armv8` pour `aarch64` sous macOS (tous les Mac Apple Silicon ont l'extension AES).
Gain mesuré : CMAC 99 vers 2 900 Mo/s, écriture Windows vers Mac 65 vers 400 Mo/s.

Un banc interne est ajouté (`cargo test --release -p fv-smbd --test protocol -- --ignored --nocapture debit`).

Pistes non retenues, faute de preuve qu'elles servent : crédits plus généreux, MaxWriteSize à 8 Mio, traitement de plusieurs
requêtes en parallèle. Le serveur traite encore une requête à la fois ; après le correctif, le plafond vient du TCP du NAT et de
l'invité. À reprendre avec des mesures si on veut dépasser 400 Mo/s.

## 3. Copie Z: vers C: : récupération de pertes du TCP du NAT

Cause cherchée à la trace (journal des segments dans les deux sens, retiré ensuite) : la pile TCP de Windows annonce une fenêtre de
16 Mio mais, quand l'application (la copie, qui écrit sur C:) lit moins vite que le réseau, elle cesse d'accepter des octets bien
avant. Le NAT envoyait donc 1 Mio d'un coup, Windows en gardait une partie, jetait le reste, répondait par des ACK en double.
Le NAT retransmettait alors toute la fenêtre d'un coup ; ces doublons étaient jetés aussi, et seul le délai de retransmission
(300 ms) débloquait quelques dizaines de segments : environ 1 Mio par 300 ms, soit 3 Mo/s.

Correctifs dans `crates/fv-net/src/nat.rs` :

1. **Fenêtre de congestion** (`cwnd`, `ssthresh`) par flux : démarrage lent depuis 32 Kio, croissance linéaire ensuite, divisée par deux
   à la première perte constatée (ACK en double ou délai). Le flux apprend ce que l'invité absorbe vraiment. Plafond inchangé : 1 Mio en vol.
2. **ACK en double** compté seulement si la fenêtre annoncée ne change pas (RFC 5681), et plus du tout pendant une récupération
   en cours : les doublons renvoyés ne relancent plus de retransmission.
3. **Réponses immédiates** : les segments produits en traitant les trames de l'invité (ACK, retransmissions) étaient remis au
   virtio-net seulement au prochain tour du `poll` (jusqu'à 20 ms). Ils partent maintenant tout de suite (`Nat::run`). Seul ce
   correctif a fait passer la lecture Z: vers mémoire de 52 à environ 80 Mo/s, avant la fenêtre de congestion.

Trois tests ajoutés ou étendus dans `nat.rs` : mises à jour de fenêtre ne déclenchent pas de retransmission ; trois vrais ACK en
double déclenchent une seule retransmission rapide, et les suivants rien ; la fenêtre de congestion baisse après une perte.
Les anciens tests TCP du NAT restent verts.

### Risques (NAT)

Le NAT est commun à toutes les VM (Windows et Linux, réseau NAT interne). Ce qui peut changer pour elles :

- Le débit hôte vers invité démarre en démarrage lent : une connexion toute neuve met quelques millisecondes à atteindre son plein
  régime (fenêtre initiale 32 Kio, doublée à chaque aller-retour). Sans effet visible sur les transferts mesurés.
- Un flux qui perd des segments ralentit (divise sa fenêtre par deux, puis remonte) au lieu de tout renvoyer d'un coup : plus lent
  qu'avant sur un lien qui perdrait réellement beaucoup, mais ce lien est virtuel et sans perte réelle.
- Mesure de non-régression faite : Linux (`curl` de 512 Mio depuis le Mac, passe par le même NAT) : 85 Mo/s avant et après.
- Pas de SACK : en cas de pertes multiples dans une fenêtre, la récupération reste par ACK partiels (NewReno).
- Les mesures de Windows restent variables (de 80 à 330 Mo/s d'une copie à l'autre) : des pertes subsistent par moments, et se
  résorbent maintenant en quelques millisecondes au lieu de rester bloquées.

Essais de réglage faits : plafond en vol de 256 Kio, 512 Kio, 1 Mio : pas de différence nette au-delà du bruit de mesure. Lire
plusieurs segments à la fois pour le NAT hors mode débit (`READ_BURST`) : aucun gain (Linux, 85 Mo/s), non retenu.

## Ce qui reste

- Débit TCP hôte vers invité de Linux par le NAT : 85 Mo/s, plafonné ailleurs que dans les points ci-dessus (une sortie de VM par ACK de l'invité).
- `fv-smbd` : requêtes en parallèle, crédits, MaxReadSize/MaxWriteSize de 8 Mio, si on veut dépasser 400 Mo/s ; GMAC sans intérêt (plus lent que le CMAC matériel).
- SACK dans le NAT.
- Variabilité de la lecture Z: de Windows (80 à 250 Mo/s).

## Procédure de mesure

Clones `t21-ubu` (de `bureau-ubuntu`) et `t21-win` (de `base-sb`, converti au moteur natif), supprimés à la fin ; `FV_HOME` des essais.
Binaires « avant » construits depuis le dernier commit dans un dossier de travail et signés ad hoc ; `FV_VMM` et `FV_SMBD`
choisissent le binaire. Linux : script `dd` / `cp` lancé par `fvctl agent exec`. Windows : script PowerShell lancé dans la session
de l'utilisateur (`fvctl agent launch`), résultats écrits sur Z:.
