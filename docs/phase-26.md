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

## 26e. Pilote signé livré dans l'app

L'app embarque le paquet publié par UTM (viogpu-wddm v0.6) sans le modifier. Il installe dans Windows un service
LocalSystem (`vgpusrv`, résolution de l'écran) : décision prise le 2026-12-23, annoncée dans l'app et dans `SECURITY.md`.

- `cargo xtask gpu-driver ARCHIVE` contrôle l'empreinte de l'archive et de chaque fichier, puis range le paquet dans
  `target/guest/viogpu3d-arm64`. Un paquet construit par `scripts/build-viogpu3d.sh` est mis de côté.
- `cargo xtask dmg` et `cargo xtask verify` refusent tout autre contenu.
- Une VM qui a déjà l'ancien pilote de test le garde : désactiver puis réactiver la 3D pour passer au pilote signé.
- Pour essayer un autre paquet : `FV_GPU_DRIVER_DIR=<dossier du paquet>`.

Essai du 2026-12-23 avec l'app du `.dmg`, VM jetable : ancien pilote de test (mode test, Secure Boot coupé), 3D
désactivée (pilote et mode test retirés, Secure Boot réactivé), puis réactivée. Le pilote signé est chargé (empreinte
et signature relues dans Windows), Secure Boot actif, Direct3D 11 dessine, aucun blob refusé.

## 26f. 3D et Secure Boot par défaut

Une nouvelle VM Windows a Secure Boot et la 3D dès le départ, sauf si l'utilisateur décoche la 3D à la création
(`fvctl create --gpu3d off`).

- Windows s'installe en 2D. Au premier démarrage qui suit (`Manager::start_with`), la VM passe en 3D et l'agent installe
  le pilote signé, puis Windows redémarre une fois (`display.gpu3d_after_install`).
- Installation à la main : même chose au premier démarrage après que l'agent a été vu.
- La 3D par défaut exige la pile 3D, le pilote signé et la version de macOS demandée par la pile (lue dans
  `libvirglrenderer`, 27.2 aujourd'hui). Sinon la VM reste en 2D avec Secure Boot. Un refus n'empêche jamais le démarrage.
- Les VM existantes et Linux ne changent pas. Une VM qui a l'ancien pilote de test l'affiche dans sa fiche, avec la marche à
  suivre.
- Contrepartie : pas d'instantané à chaud quand la 3D est active.

## 26g. Conversion des anciennes VM retirée

Fin de la décision D7 : `fvctl convert-backend`, son code (cœur, FFI, app) et ses textes sont supprimés.

- Une VM `backend:"qemu"` (ou sans champ `backend`) reste listée « ancien moteur » et peut être supprimée. Son
  démarrage et ses instantanés sont refusés ; le message renvoie à la version 1.0.0-alpha.1
  (`fvctl convert-backend <vm> --to native`), la dernière à savoir convertir.
- Un dossier `conversion-backup/` laissé par une conversion non validée n'est plus géré ici (le valider ou l'annuler
  avec la 1.0.0-alpha.1, ou le supprimer à la main). Un clone ne l'emporte pas.
- Les instantanés issus d'une conversion restent lisibles et gardent leur provenance.
- Le lecteur qcow2 de `fv-image` reste : il sert aux images cloud Linux.
