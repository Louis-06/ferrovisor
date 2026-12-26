//! Outils invités de la 3D (étape 19j).
//!
//! - [`hostpage`] : correctif « page hôte de 16 Kio » des sources du pilote viogpu3d (remplace
//!   `guest-patch-viogpu3d-hostpage.ps1`), logique pure testée sur le Mac ;
//! - [`shaders`] : triangle SPIR-V de la sonde Vulkan ;
//! - programmes (dossier `bin`) : `d3d11_probe`, `d3d11_mapstress`, `vk_probe` (sondes) et
//!   `fv_build_viogpu3d` (construction du pilote, remplace `guest-build-viogpu3d.ps1`).
//!
//! Rien de tout cela ne tourne en service : ce sont des programmes lancés à la demande dans
//! l'invité (par `fvctl agent … exec` ou à la main), jamais installés.

pub mod dxil;
pub mod hostpage;
pub mod shaders;
pub mod stats;
