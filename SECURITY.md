# Politique de sécurité

*English summary: Ferrovisor is alpha software and has not been independently audited. Do not use it to
contain hostile code or malware, or to hold sensitive data. Please report vulnerabilities privately through
GitHub (**Security → Report a vulnerability**), in French or English, never in a public issue.*

## État du projet

Ferrovisor est en **version alpha**. Il n'a fait l'objet d'**aucun audit de sécurité indépendant**.

- N'y exécutez pas de logiciel malveillant et ne comptez pas sur lui pour contenir un système hostile.
- N'y gardez pas de données sensibles sans sauvegarde ailleurs.
- Les garanties ci-dessous sont des objectifs de conception, testés par l'auteur, pas des certitudes.

## Versions suivies

| Version | Correctifs de sécurité |
|---|---|
| Branche `main` | oui, au mieux |
| Toute autre version | non |

## Signaler une vulnérabilité

Utilisez le signalement privé de GitHub : onglet **Security**, puis **Report a vulnerability**.
**N'ouvrez pas d'issue publique** pour une faille.

Indiquez si possible :

- le commit utilisé, la version de macOS, la puce du Mac et le système de la VM ;
- ce que la faille permet, et depuis où (VM, réseau, autre compte du Mac) ;
- les étapes ou un exemple minimal pour la reproduire.

Retirez des journaux et des captures les mots de passe, clés et données personnelles. N'envoyez ni disque de
VM ni état de mémoire.

Le projet est tenu par une seule personne, sur son temps libre : les réponses se font **au mieux, sans délai
garanti**. Merci de laisser un délai raisonnable pour corriger avant toute publication ; un délai de 90 jours
est une bonne base. Il n'y a pas de prime. Les personnes qui signalent une faille sont citées si elles le
souhaitent.

Ne testez que sur vos propres machines et vos propres VM.

## Modèle de menace

### Ce qui est considéré comme non fiable

- **Le contenu de la VM**, y compris son noyau et l'agent invité : ses messages, fichiers et trames réseau
  sont traités comme hostiles.
- **Les fichiers fournis** : images ISO et images disque.
- **Le réseau.**

### Ce qui est considéré comme fiable

- macOS, le compte utilisateur qui lance Ferrovisor et les programmes qui tournent sous ce compte.
- **L'hôte vis-à-vis de la VM** : l'agent invité exécute, avec les droits administrateur de la VM, ce que le
  Mac lui demande. Qui contrôle votre compte sur le Mac contrôle donc vos VM.

### Ce qui nous intéresse en priorité

- sortir de la VM, ou lire ou écrire la mémoire du Mac depuis la VM ;
- lire ou écrire sur le Mac hors du dossier partagé ou du dossier de transfert choisi ;
- obtenir des droits root sur le Mac par l'un des assistants privilégiés ;
- contourner l'isolation entre réseaux virtuels ou le pare-feu d'une VM ;
- faire fuir un secret (mot de passe, jeton de tunnel, identifiant de partage) dans un journal, un argument de
  commande ou un fichier lisible par d'autres ;
- prendre plus de droits dans la VM par l'agent invité ;
- tromper la vérification des images téléchargées.

### Hors périmètre

- un attaquant qui contrôle déjà votre compte macOS ou root ;
- les failles propres au système invité, à macOS ou aux dépendances (à signaler à leurs auteurs ; dites-le-nous
  aussi si Ferrovisor les rend exploitables) ;
- une VM qui se bloque elle-même ou consomme les ressources qui lui ont été données ;
- les réglages affaiblis volontairement.

## Protections en place

- Le moteur natif `fv-vmm` est écrit en Rust et tourne sous votre compte, sans droits root ni extension noyau.
- Les partages de fichiers n'écoutent que sur `127.0.0.1`, exigent des identifiants et ne suivent pas les liens
  vers l'extérieur du dossier partagé.
- Les fichiers venus de la VM sont contrôlés avant d'être livrés : noms validés, liens symboliques refusés,
  jamais d'écrasement.
- L'assistant privilégié du réseau est facultatif et s'installe avec votre accord. Il vérifie qui l'appelle et
  limite les opérations permises.
- Les images du catalogue sont vérifiées par leur empreinte SHA-256.
- Les mots de passe des VM Linux ne sont enregistrés que hachés ; le média qui porte ce hachage est supprimé une
  fois la configuration terminée.
- Secure Boot est actif par défaut quand le système invité le permet et que le firmware Ferrovisor est installé.

## Limites connues

- **Le processus du moteur n'est pas enfermé dans un bac à sable.** Une évasion de VM donnerait les droits de
  votre compte macOS.
- **L'accélération 3D est expérimentale et désactivée par défaut.** Elle fait traiter des commandes de la VM par
  de grosses bibliothèques C et C++. Sous Windows, elle exige le mode test et la coupure de Secure Boot.
  Sous Linux (étape 20c), le décodeur OpenGL de virglrenderer tourne dans le processus du moteur lui-même et les
  shaders de la VM sont compilés par le pilote OpenGL d'Apple : voir `docs/phase-20c.md`, § Sécurité.
  Ne l'activez pas pour une VM à laquelle vous ne faites pas confiance.
- **Les disques, les instantanés et la mémoire enregistrée des VM ne sont pas chiffrés** par Ferrovisor. Activez
  FileVault. L'effacement d'un fichier n'est pas garanti sur APFS.
- **L'installation automatique de Windows crée un compte local sans mot de passe.** Ajoutez-en un.
- **Les bureaux Linux préparés par Ferrovisor ouvrent la session automatiquement** par défaut, et SSH peut y être
  actif. Choisissez un mot de passe solide.
- **Kali** démarre sans Secure Boot.
- **Le presse-papiers partagé** est lisible par la VM tant que l'option est active.
- **Un tunnel Cloudflare rend le service visé public sur Internet.**
- **Une capture réseau** peut contenir des données sensibles en clair.
- **L'application n'est ni signée par un compte développeur Apple ni notariée.** Compilez-la vous-même depuis ce
  dépôt ; ne faites pas confiance à une copie venue d'ailleurs.
- Certaines fonctions passent encore par des logiciels tiers (Samba, MoltenVK, et `glib`/`json-glib` pour swtpm ; swtpm, libtpms et OpenSSL sont compilés depuis les sources, étape 19g) : gardez-les à jour.
