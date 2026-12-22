# Étape 23 : essais de l'app installée et corrections

Essais faits le 2026-12-22 avec l'app copiée depuis l'image disque dans Applications, sur des clones de VM de test (Mac M5,
16 Go). Les VM de travail n'ont pas été touchées.

## 1. Défaut sérieux corrigé : deux mises à jour de l'agent en même temps

L'app met à jour l'agent invité dès sa connexion ; `fvctl agent VM update` aussi. Le relais diffuse à l'agent les messages de
tous ses clients. Lancées dans la même seconde, les deux mises à jour donnaient ceci dans `service.log` (Windows) :

1. premier envoi reçu dans `fv-agent.new`, validation demandée ;
2. second envoi : `fv-agent.new` est rouvert et vidé, pendant la mise en place du premier ;
3. `fv-agent.new` prend la place de `fv-agent.exe` : l'exécutable installé est incomplet, le service ne démarre plus, même après
   un redémarrage de Windows.

Corrections :

- **Mac** (`crates/fv-core/src/agent_update_lock.rs`) : `flock` sur `run/agent-update.lock`, un seul envoi à la fois par VM,
  tous programmes confondus. Celui qui a attendu constate que la version vient d'être installée et ne renvoie rien. Cela protège
  aussi les VM dont l'agent est ancien.
- **Agents Windows et Linux** : pendant la mise en place, tout nouvel envoi est ignoré.

Vérifié sur un clone neuf avec l'ancien agent 0.1.0 : quatre `fvctl agent update` simultanés, un seul envoi, quatre réussites,
agent joignable ensuite. Le blocage dans les agents n'a pas été rejoué sur une VM (le verrou du Mac empêche d'y arriver).

Réparer un agent déjà abîmé : `Installer.cmd` du média des outils, dans Windows.

## 2. Autres corrections

- Icône de l'app ; textes de la fiche affichés en entier ; conseil d'ouverture « Ouvrir quand même ».
- Menu Machine : « Arrêter la VM », « Redémarrer la VM » (et non « Windows »).
- Secure Boot : texte valable aussi pour Linux. Écran invité : « taille réglable ».
- Instantanés : message court quand la 3D empêche l'instantané avec la mémoire ; plus de texte de suppression affiché en permanence.

## 3. Résultats

| Essai | Résultat |
|---|---|
| Ubuntu, Kali : démarrage, dossier partagé (accents, copie comparée) | OK |
| Ubuntu, Kali : 3D (`eglinfo`) | `virgl (Apple M5)`, OpenGL 4.1 |
| Ubuntu : instantané à froid puis retour | OK |
| Kali : résolution à chaud, dès le démarrage | OK (4 sur 4) |
| Windows : TPM, BitLocker (chiffré, protégé, redémarrage sans clé) | OK |
| Windows : `Z:` vers `C:`, 1 Gio | 121 Mo/s |
| Windows : `C:` vers `Z:`, 1 Gio | 337 Mo/s |
| Windows : dépôt de fichier, résolution à chaud | OK |
| Windows : 3D (`d3d11_probe`, `vk_probe`) | niveau 11_0, triangle Vulkan OK |
| Interface : fiche, réglages, réseaux, carte, capture, instantanés, création, écran | OK |

Limites observées :

- Un jeu en plein écran sur le Mac fait passer toutes les autres apps en priorité basse : copies Windows à 20 à 51 Mo/s pendant ce
  temps, et un changement de résolution ignoré une fois par Kali (non reproduit ensuite).
- Le mode Cohérence s'active et se désactive par `fvctl` ; son affichage n'a pas été contrôlé dans cette série.
