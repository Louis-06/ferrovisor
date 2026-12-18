# Étape 16d : écran et presse-papiers sous un bureau Linux

Suite de `phase-16c.md`. Moteur natif `fv-vmm` uniquement. Essais dans `~/Library/Application Support/Ferrovisor-tests`
(VM `bureau-ubuntu` Ubuntu 26.04 / GNOME 50 Wayland et `bureau-kali` Kali / Xfce X11, conservées ; `t16d-debian` et le clone
Windows de `base-sb` supprimés).

## 1. Choix et justification

| Sujet | Choix | Pourquoi |
|---|---|---|
| Résolution | EDID de `virtio-gpu` modifié par l'hôte ; le bureau suit seul | aucun agent ni invite ; même chemin que Windows. L'assistant n'est qu'un repli (`SetResolution`) |
| Échelle Retina | l'assistant règle 200 % (Mutter `ApplyMonitorsConfig` temporaire, ou Xfce) et la rétablit après chaque changement de mode (3 essais au plus, espacés de 0,5 s) | l'EDID seul ne fait pas choisir 200 % à Mutter |
| Assistant | `fv-agent session`, même binaire statique, lancé par `/etc/xdg/autostart/ferrovisor-session.desktop` | sans unité systemd utilisateur (l'environnement graphique n'y est pas toujours importé) ; GNOME 50 ignore la clé `X-GNOME-Autostart-Phase` |
| Presse-papiers X11 (Xfce) | `x11rb` direct | Rust pur, aucune commande externe |
| Presse-papiers GNOME Wayland | extension GNOME Shell + D-Bus de session (`zbus` côté Rust) | Mutter n'offre pas `ext-data-control` ; le portail `RemoteDesktop` exige une autorisation et affiche en permanence l'indicateur de partage d'écran |
| Lien service/assistant | socket Unix `/run/ferrovisor/agent.sock`, lignes JSON du protocole hôte | le service (root) ne voit pas la session de l'utilisateur |
| Session active | lue dans l'état de logind (`/run/systemd/seats/seat0`, `sessions/<id>`), sans D-Bus | seul l'utilisateur de la session graphique active (classe `user`, pas l'écran de connexion) est accepté |

Le texte copié est limité à `MAX_LINE_BYTES` (8 Mio) par le protocole : un texte plus long est tronqué à une frontière de caractère côté
invité ; l'extension GNOME ne transmet pas plus de 4 Mio. Les échos (texte posé par l'hôte puis revu côté invité) sont consommés une fois ;
les doublons de moins de 600 ms sont fusionnés.

## 2. Relecture de sécurité et durcissements de cette étape

1. **Socket** : mode 0666 dans un dossier 0755 root (les droits du fichier ne protègent rien, c'est voulu : l'utilisateur de la session
   change). Contrôles du service, dans l'ordre : `SO_PEERCRED` doit donner l'uid de la session graphique active de `seat0` ; **nouveau** :
   `/proc/<pid>/exe` du pair doit être `/usr/local/sbin/fv-agent` (appartenant à root, lié statiquement donc insensible à `LD_PRELOAD`,
   le suffixe « (deleted) » d'après une mise à jour est accepté). Un autre utilisateur, l'écran de connexion, ou un processus quelconque
   de l'utilisateur sont refusés (essai réel : `python3` en `louis` connecté, la socket se ferme et le service journalise le refus).
   L'uid est revérifié à chaque message de l'hôte.
2. **Ce que l'assistant peut émettre** (**nouveau**) : seulement `Session`, `ClipboardChanged`, `ResolutionResult`, `ScaleResult`, `MountResult`,
   `Log` ; tout autre message (résultat d'exécution, de mise à jour, `Pong`…) est ignoré par le service.
3. **Réglage « presse-papiers désactivé »** : appliqué par l'assistant et (**nouveau**) par le service, qui ne remet plus `ClipboardSet` à
   l'assistant et abandonne les `ClipboardChanged`. Essai réel : désactivé, le texte envoyé par l'hôte n'arrive pas dans l'invité.
4. **Journaux** : seules les tailles en octets sont journalisées (niveau DEBUG) ; aucun contenu. Vérifié dans le journal d'Ubuntu après des
   copies d'essai : zéro occurrence du texte. Aucun journal dans l'extension (testé dans `install.rs`).
5. **Extension GNOME** (réécrite) : elle exporte `io.github.ferrovisor.Clipboard` sur le bus de session, ouvert à tous les processus de
   l'utilisateur. Avant : n'importe lequel pouvait appeler `SetText` et écouter le signal `Changed` diffusé (donc lire le presse-papiers
   que GNOME protège pourtant des applications en arrière-plan). Maintenant :
   - `Subscribe()` n'est accepté que si le démon du bus (`GetConnectionUnixProcessID`) désigne un processus dont `/proc/<pid>/exe` est l'agent
     installé ; sinon `AccessDenied` ;
   - `Changed` est envoyé en direct au seul abonné (`emit_signal` avec destination), jamais diffusé : une règle de correspondance d'un autre
     client ne le reçoit pas ;
   - `SetText` n'est accepté que de l'abonné ; textes de plus de 4 Mio ignorés ;
   - une application Flatpak n'atteint pas ce nom (son proxy D-Bus ne laisse passer que les noms autorisés).
   Essai réel sous Ubuntu : `Subscribe` et `SetText` depuis un `python3` de l'utilisateur renvoient `AccessDenied`.
   **Limite restante** : un processus de l'utilisateur non confiné qui pourrait injecter du code dans le processus de l'assistant (`ptrace`
   permis entre processus de même uid selon `kernel.yama.ptrace_scope`), ou qui lirait la mémoire de GNOME Shell, garde un accès au
   presse-papiers ; c'est la frontière habituelle « même utilisateur, hors bac à sable » de Linux. Un utilisateur d'une autre session ne gagne rien.
6. **X11 (Xfce)** : le presse-papiers X11 est global à l'affichage ; tout client X du même utilisateur le lit déjà sans notre aide. Aucune surface ajoutée.

## 3. Essais réels (cette session, moteur natif)

- **Ubuntu 26.04 / GNOME 50 Wayland**, redémarrage complet de la VM (arrêt par l'agent puis démarrage) : assistant relié, presse-papiers actif
  (voie `gnome-extension`), nouvel EDID 2560x1600 envoyé par le protocole RFB `SetDesktopSize` sur `vnc.sock` : l'écran passe à 2560x1600 et reste à
  200 % (capture vérifiée) ; `fvctl agent scale 200` : « 200 % ». Presse-papiers hôte vers invité et invité vers hôte avec accents, `é à ç —`,
  émojis `😀🚀🎉`, plusieurs lignes, tabulation et guillemets typographiques : identiques à l'octet près (lecture et écriture réelles par une fenêtre GTK 4
  de l'utilisateur). Réglage désactivé puis réactivé : respecté.
- **Kali / Xfce X11**, agent mis à jour puis redémarrage complet : assistant relié, EDID 2560x1600 suivi, échelle 200 %, presse-papiers dans les deux sens
  (texte accentué, émoji, deux lignes ; lecture par `xclip`).
- **Debian sans bureau** (agent mis à jour) : agent connecté, `info` (« aucun assistant relié »), `exec` (root, socket présente), `clipboard-set`, `scale` et
  `resolution` échouent proprement avec « aucune session graphique reliée », arrêt par l'agent.
- **Windows** (clone de `base-sb`, converti en natif, média des outils détaché) : agent existant puis agent reconstruit connectés ; `exec`,
  résolutions 1600x900 et 1920x1080 appliquées, `clipboard-sharing`/`clipboard-set` acceptés. Clone supprimé.
- **Bug trouvé et corrigé** : l'agent Windows ne compilait plus (`HostMessage::ClipboardSharing` non couvert dans `win.rs` et `service.rs`) ; il est
  ignoré côté Windows.

## 4. Limites et non vérifié

- Délais de suivi de l'EDID (75 à 160 ms) : valeurs de l'étape précédente, **non remesurées** ici ; la nouvelle mesure n'a vérifié que le résultat.
- L'extension se charge à l'ouverture de session : une extension mise à jour n'est prise en compte qu'à la session suivante (sous Wayland, pas de
  rechargement à chaud) ; l'état annoncé à l'hôte l'explique.
- Windows : sens invité vers hôte non vérifié (`exec` s'exécute en session 0 sans presse-papiers interactif) ; lecture du presse-papiers Windows après
  `clipboard-set` non vérifiée ici.
- Presse-papiers texte seulement (pas d'images ni de fichiers : 16e). KDE, Sway : « au mieux » via X11/Xwayland, non essayés. Fedora et dispositions
  clavier XKB : non faits.
- Installation du bureau Kali (4 à 5 min, 850 Mo) : mesure de l'étape précédente, non refaite.
