# Phase 24 : préparation de la première version publiée

## 24a. Son (22 décembre 2026)

Carte son **Intel HD Audio** émulée en Rust (`crates/fv-vmm/src/dev/hda.rs`), jouée sur les haut-parleurs du Mac par
AudioToolbox (`crates/fv-vmm/src/audio.rs`, sans dépendance nouvelle). Windows et Linux ont déjà le pilote : rien à installer.

- **Sortie seulement**, stéréo 16 bits, 44,1, 48 ou 96 kHz. Pas de micro (il demanderait une autorisation de macOS).
- Active par défaut, y compris pour les VM existantes au prochain démarrage. Réglage : interrupteur « Son » de l'app ou
  `fvctl audio VM on|off`, VM arrêtée.
- Carte ajoutée en dernier sur le bus PCI : aucun périphérique existant ne change de place.
- Instantanés à chaud : l'état de la carte est sauvegardé. Un instantané pris **avant** cette étape se recharge sans carte
  son ; le réglage passe alors à « coupé », à réactiver ensuite VM arrêtée.
- L'horloge de la carte émulée suit celle de la vraie sortie (correction de 0,5 % au plus) : l'avance ne dérive pas.
- La sortie du Mac n'est ouverte que pendant une lecture (rendue après 3 s).

Essais (clones Windows 11 et Kali, 1000 Hz à gauche, 500 Hz à droite, relevé par `FV_VMM_AUDIO_DUMP`) : pilote chargé sans
intervention, 8 s jouées en 8,0 s, fréquences exactes, aucune coupure ; instantané à chaud pendant la lecture puis
restauration : la note reprend où elle en était. Vraie sortie du Mac (silence, 20 s) : avance de 33 à 56 ms, sans manque.

**Non vérifié** : écoute à l'oreille, changement de sortie en cours de lecture (casque, AirPods), Ubuntu, Debian et Fedora
(les noyaux « cloud » de Debian n'ont pas de pilote son).

## 24b. Licences et chemins personnels

- `Contents/Resources/Licenses` : licence et NOTICE de Ferrovisor, et `THIRD-PARTY.txt` (composants natifs, puis les
  257 crates Rust livrées, texte compris), refait à chaque construction par `xtask/src/licenses.rs`. Menu
  « Licences des composants… ». `cargo xtask dmg` échoue si un texte manque ; `verify` exige le dossier.
- DXMT est sous **LGPL-2.1-or-later** (constaté à cette étape) : bibliothèque séparée, non modifiée, sources indiquées.
- Pile 3D : le dossier personnel de la machine de construction est masqué à longueur égale dans la copie embarquée
  (`app::mask_home`), puis les fichiers sont re-signés ; les originaux de `~/.ferrovisor/3d` ne changent pas.
- README et SECURITY réécrits en anglais.
- Firmware recompilé (mêmes sources, versions et options) dans `/tmp/ferrovisor-fw`, désormais le dossier par défaut de
  `scripts/build-firmware.sh` : EDK2 inscrit le chemin de compilation dans le firmware, y compris dans sa partie
  compressée. `verify` refuse maintenant tout fichier de l'app qui contient le dossier personnel, firmware compris.

Essais du nouveau firmware (clones) : Windows 11 démarre, redémarre, Secure Boot actif et TPM 2.0 présent ; Kali démarre et
redémarre ; l'installateur Debian démarre (console série) ; un instantané à chaud de Kali pris avec l'ancienne version se
recharge avec la nouvelle. BitLocker non essayé : les mesures du TPM changent avec le firmware.

## 24c. Redémarrage après la restauration d'un instantané à chaud

Une VM restaurée avec sa mémoire restait figée au redémarrage suivant : `fv-vmm --paused` recréait la machine en pause.
La pause ne vaut plus que pour le premier départ. Vérifié sous Windows (restauration, redémarrage, agent joignable).

## 24d. Écran des VM Linux dès le démarrage

Le firmware et GRUB étaient invisibles, et l'installateur Debian lancé à la main n'affichait rien. EDK2 numérote les BAR en
comptant chaque BAR 64 bits pour un seul : le BAR placé avant celui des registres virtio (réserve de 64 Mio pour le pilote
Windows en 2D, fenêtre des blobs en 3D) lui faisait manquer la carte.

- 2D : `--gpu-boot-screen` (VM Linux) retire la réserve, inutile à Linux.
- 3D Linux : registres en BAR 2 et fenêtre des blobs en BAR 4, comme QEMU.
- Windows : carte inchangée.

Essais (clones et VM neuve) : GRUB, installateurs Debian texte et graphique, menu puis bureau de Kali en 2D et en 3D, aussi
après redémarrage ; instantané à chaud pris avant la correction rechargé ; début de l'installation automatique d'Ubuntu ;
Windows 11 en 2D. Non essayé : Fedora, Windows en 3D depuis ce changement.
Assistant réseau et réseau « Hôte seul » validés par l'utilisateur (Kali joignable depuis le Mac) ; pont Ethernet USB reporté.
