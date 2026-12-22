# Phase 25 : relecture de sécurité et nouvelle interface

## 25a. Relecture de sécurité

Relecture interne de tout le code (ce n'est **pas** un audit indépendant). Attaquants considérés : une VM
hostile, un utilisateur standard dans la VM, un autre compte du Mac, un dossier de VM piégé.

### Corrigé

| Sujet | Défaut | Correction |
|---|---|---|
| Fichiers VM → Mac | l'invité pouvait remplacer le dossier d'un export par un lien vers un dossier du Mac | l'élément est sorti de la boîte d'envoi par descripteur, sans suivre de lien, puis contrôlé hors de sa portée |
| Fichiers VM → Mac | noms annoncés non contrôlés avant le Finder ; pas de quarantaine | noms validés, `com.apple.quarantine` posé sur tout l'arbre |
| Instantanés | identifiant lu dans `meta.json` utilisé comme chemin à supprimer | ignoré s'il n'est pas le nom du dossier |
| Liste des VM | dossier copié dont la configuration porte le nom d'une autre VM | ignoré, avec un avertissement au journal |
| NAT | une VM joignait 127.0.0.1 et les adresses réservées en les visant directement | refusées avant tout socket ; reste l'adresse de la passerelle, voulue |
| Pare-feu « Internet seulement » et « Réseau local bloqué » | 0/8, 100.64/10 (Tailscale) et 198.18/15 passaient | bloqués. Règles enregistrées inchangées : réappliquer le modèle aux VM existantes |
| Sortie imposée | contournée en changeant de MAC | la carte d'entrée décide, plus la MAC annoncée |
| Réseau | flux, pings, processus `fv-smbd` et table du commutateur sans limite | plafonds par carte |
| Noms | une VM prenait le nom d'une autre par DHCP | le nom de VM prime |
| Moteur | mémoire du Mac épuisable par le GPU, la console, le réseau, les disques ; boucle infinie NVMe | plafonds, transferts par blocs, liste bornée |
| TPM | état et socket lisibles par le groupe | 0600 |
| Agent Windows | dossiers de `%ProgramData%` que l'utilisateur pouvait créer d'avance, et dont SYSTEM exécutait le contenu | dossiers privés, vérifiés à chaque usage ; un dossier non sûr est écarté |
| Agent Windows | l'utilisateur pouvait créer une instance du tube de l'agent | droit retiré, propriétaire du tube vérifié |
| Agent Linux | root écrivait dans le dossier personnel en suivant ses liens | écrit sous l'identité de l'utilisateur |
| Assistant réseau | descripteurs reçus non bornés ; adresses MAC apprises sans contrôle | bornés, restreintes |
| Scripts | dossier de travail commun dans `/tmp` ; `PATH` hérité par root ; sources 3D sans révision notée | refus, `PATH` fixe, révisions notées |

### Règles d'usurpation sur le réseau de Ferrovisor

- Carte avec sortie imposée ou pare-feu : MAC et IP doivent être celles de la carte. Changer de MAC y coupe le réseau.
- Autres cartes : changer de MAC (`macchanger`) et l'usurpation ARP entre ses propres VM restent possibles, pour
  les labos. Seules la MAC d'une autre carte connectée et celle de la passerelle sont refusées.

### Limites connues

Voir `SECURITY.md`. Principalement : moteur sans bac à sable, bibliothèques C de la 3D, passerelle ouverte vers les
services locaux du Mac, dossiers `.fvm` d'autrui à traiter comme des programmes, absence de certificat Apple.

## 25b. Interface

- La fiche d'une VM était une seule longue page. Elle a maintenant un en-tête fixe (état, action principale) et cinq
  onglets : Résumé, Écran et son, Réseau, Partage, Avancé (⌘1 à ⌘5).
- Seul l'onglet affiché existe : les relevés à la seconde du réseau et des tunnels s'arrêtent quand on le quitte.
- Les outils des tunnels, rarement réglés, sont repliés.
- Barre latérale : icône du système, état, clic droit (démarrer, écran, arrêter, instantanés, cloner) et double-clic.
- Une VM est toujours sélectionnée au lancement ; l'arrêt forcé demande confirmation.
- Fluidité : la liste n'est redessinée que si elle a changé, les contrôles de l'installation (partage, 3D) ne se font
  plus sur le fil de l'interface, et la liste s'affiche sans attendre le diagnostic.
