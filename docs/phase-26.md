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

Essai du 2026-12-23, VM jetable, macOS 27.3, **sans mode test** : bureau affiché, périphérique « OK », Direct3D 11
niveau 11_0 matériel, pixel relu exact. Le pilote signé n'est pas livré dans l'app : décision à prendre.
