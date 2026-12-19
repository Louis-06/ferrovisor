# Phase 16h : clones et instantanés des VM Linux (moteur natif)

## Fait

- **Clone = nouvelle identité.** Au clonage d'une VM Linux, `fv-core/src/clone.rs` écrit
  `clone-identity.json` (nom d'hôte dérivé du nouveau nom, renouvellement de l'identifiant
  machine, des clés SSH sauf pour les VM cloud où cloud-init s'en charge). Pour une VM cloud, le
  `cidata.iso` est réécrit (`fv-image::cloudinit::rebrand_for_clone` : nouvel instance-id, nouveau
  nom d'hôte) ou créé s'il manquait (sans mot de passe). La carte réseau reçoit une nouvelle MAC.
- **Application par l'agent.** Le relais (`fv-backend/src/relay.rs`) envoie `SetIdentity` à
  chaque `Hello` de l'agent tant que la demande existe (au plus toutes les 20 s) et la supprime
  quand l'agent répond `IdentityResult ok`. L'agent (`guest/fv-agent-linux/src/identity.rs`) écrit
  `/etc/hostname`, `/etc/hosts` (ancien nom remplacé, jamais la première colonne), `/etc/machine-id`,
  régénère les clés d'hôte SSH et redémarre sshd. Le mot de passe n'est ni lu ni écrit.
- **Instantanés à froid** : le `cidata.iso` et la demande d'identité sont capturés
  (`SnapshotMedia`), restaurés de façon transactionnelle, effacés à la suppression. `answers.iso`
  n'est volontairement pas capturé. Instantané refusé pendant une installation automatique.
- **Instantanés à chaud** : l'état du contrôleur AHCI (CD-ROM) est maintenant sauvegardé
  (`dev/ahci.rs`) ; le blocage « CD-ROM » de `snap_info` est levé pour Linux. Refus net conservé
  pour virtio-blk et Virgl, et ajouté pour Linux en 3D expérimental (`run/linux-3d`,
  `FV_EXPERIMENTAL_LINUX_3D`).
- **fvctl et app** : textes neutres (plus de « Windows » pour Linux), feuille de clone adaptée à
  Linux (pas de TPM, note d'identité).

## Essais réels (moteur natif, FV_HOME de test)

Observé :
- Ubuntu (clone de bureau-ubuntu) : clone et référence lancés ensemble : noms d'hôte, machine-id,
  clés SSH, MAC et IP différents, /etc/hosts mis à jour, `cloud-init: done`. Samba : mots de passe
  différents, montage OK dans chacun avec son propre dossier. Presse-papiers dans les deux sens et
  partage lecture/écriture OK.
- Ubuntu, instantané à chaud : fichier modifié ensuite bien annulé, agent reconnecté, presse-papiers
  et partage fonctionnels, horloge invité = horloge hôte (écart 0 s) après 45 s d'attente.
- Ubuntu, cycle à froid (prise, modification, restauration, suppression) OK, cidata capturé puis
  effacé.
- Kali : clone d'une VM dont l'agent était ancien : demande ignorée, puis appliquée après
  `fvctl agent update` (nouveau Hello). Clone et référence : tout diffère. Instantané à chaud :
  fichier restauré, horloge juste, agent OK.
- Debian netinst installée automatiquement : instantané refusé pendant l'installation (message
  clair). Clone après installation : tout diffère (domaine `.ferrovisor` conservé dans /etc/hosts),
  clés SSH renouvelées, sshd actif. Instantanés à chaud et à froid OK.

## Limites et non vérifié

- Fedora non testé. Le refus 3D Linux n'est vérifié que par tests unitaires (pas de VM 3D lancée).
- Les IP différaient ici parce que le réseau « partage » (DHCP) attribue des baux distincts ; en
  NAT utilisateur simple (slirp) toutes les VM voient 10.0.2.15.
- L'arrêt par l'agent est retombé une fois sur l'ACPI juste après une restauration à chaud.
- Un agent ancien ne comprend pas `SetIdentity` : la demande reste en attente jusqu'à la mise à
  jour de l'agent. Il faut réinstaller `fv-vmm` et `fv-agent-relay` pour profiter des changements.
- Clipboard et partage vérifiés sur Ubuntu seulement (Kali/Debian : agent et horloge).
