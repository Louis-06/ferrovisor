# Phase 26 : préparer la publication (anglais, nouvelle version, formulaires) et 3D avec un pilote signé

## 26a. L'app en anglais

- Les textes français du code restent la référence. L'app s'affiche en français sur un Mac en français, en
  anglais dans toutes les autres langues.
- Swift : `app/Resources/en.lproj/Localizable.strings` (clé = texte français).
- Rust : dictionnaires `crates/fv-i18n/en/*.txt`, appliqués à la frontière `fv-ffi`.
- `cargo xtask i18n` échoue si un texte affiché n'a pas de traduction. Textes jamais affichés :
  `crates/fv-i18n/i18n-ignore.txt`.
- Restent en français : `fvctl`, les journaux et la documentation détaillée.
- L'installation automatique de Windows suit la langue de l'ISO, et le clavier et les formats du Mac.
  **Jamais essayé avec une ISO dans une autre langue que le français.**

## 26b. Avis de nouvelle version

Une question par jour à l'API publique de GitHub, sans identifiant ni information sur le Mac. Se coupe dans le
menu de l'app. Rien n'est téléchargé : le bouton ouvre la page de la version.

## 26c. 3D sous Windows : blobs placés à 4 Kio près

Le pilote viogpu3d publié par le projet UTM (v0.6, signé par Microsoft) ne lit pas `blob_alignment` : il place
les blobs dans la fenêtre partagée à 4 Kio près. Hypervisor.framework demande 16 Kio par défaut ; `fv-vmm`
refusait ces blobs, et Windows affichait un écran noir (erreur 43).

Correction : pour une VM Windows en 3D, l'espace d'adresses de l'invité est créé avec un granule de 4 Kio
(`hv_vm_config_set_ipa_granule`, **macOS 26 ou plus récent**, cherché à l'exécution). Les autres VM gardent 16 Kio.

## 26d. Pilote 3D signé par Microsoft

Un paquet de pilote **sans** `fv-test-signing.cer` est traité comme signé par Microsoft : ni certificat ajouté, ni
mode test, et Secure Boot reste actif. Un paquet non signé dont le certificat manquerait est refusé par Windows.
L'agent invité est mis à jour avant l'installation (un agent ancien ne connaît pas tous les fichiers).

Essais du 2026-12-23, VM jetables, macOS 27.3, Secure Boot actif, sans mode test :

| Essai | Résultat |
|---|---|
| Installation automatique, redémarrage, bureau | OK, périphérique « OK », aucun blob refusé |
| Direct3D 11 (niveau 11_0, GPU du Mac) | pixel relu exact |
| Certificats de test retirés de Windows | le pilote se charge toujours |
| Vulkan (Venus, `vk_probe`), avec le MoltenVK de Homebrew sur le Mac | API 1.1, « Apple M5 », triangle relu exact |
| Désinstallation, retour au 2D | OK, Secure Boot toujours actif |

À vérifier dans la fenêtre de l'app : sans elle (`fvctl` seul), Windows en 3D s'est mis en 3840×2400 à 100 %.

Pas essayé : jeux et logiciels 3D réels, longues séances, Direct3D 12.

Vulkan demande MoltenVK sur le Mac ; la pile livrée ne le contient pas. Suite possible : le compiler nous-mêmes et
l'embarquer. Direct3D 12 demande un Vulkan plus complet que celui-là (piste : KosmicKrisp de Mesa et vkd3d-proton), sans garantie.

**Le pilote signé n'est pas livré dans l'app** : il installe un service Windows à privilèges complets, la décision
reste à prendre. Pour l'essayer : `FV_GPU_DRIVER_DIR=<dossier du paquet>`.
