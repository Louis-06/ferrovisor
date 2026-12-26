# Étape 30 : préparer la version 1

## 30a. Modèles de VM et clonage

**Modèle.** Une VM arrêtée devient un modèle (`Manager::set_template`, champ `template` de `config.json`) : elle ne démarre plus et sert à
en créer d'autres. Rien n'est copié ni effacé, et l'opération se défait. Refusé pour une VM suspendue ou en cours d'installation. L'app
range les modèles à part dans la liste ; double-cliquer sur l'un d'eux propose une nouvelle VM. `fvctl template <vm> on|off`.

**Clonage** (`CloneOptions`) : depuis l'état actuel ou depuis un instantané (disque, TPM et réglages, sans la mémoire), vers une VM ou vers un
modèle. `fvctl clone <vm> <nom> --snapshot <instantané> --template`.

**Nom d'ordinateur.** Deux Windows du même nom se gênent sur un réseau. L'agent donne au clone un nom tiré de celui de la VM (15 caractères au
plus), en vigueur au redémarrage suivant (`fv-agent/src/identity.rs`). Un ordinateur membre d'un domaine garde le sien. Le SID n'est pas
changé : seul `sysprep` sait le faire, et il efface les comptes.

**Essayé** sur Windows 11 : modèle refusé au démarrage, deux clones (état actuel, instantané) au bon contenu et au bon nom.
