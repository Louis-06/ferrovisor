//! Logique des textes et des règles de l'app, descendue de Swift (étape 19h, lot 1 : voir
//! `docs/phase-19h.md`). Fonctions pures, sans entrée-sortie, exposées à Swift par `fv-ffi` et
//! partagées avec `fvctl` quand la règle est la même (une seule source de vérité).

pub mod catalog;
pub mod engine;
pub mod linux_creation;
pub mod network;
pub mod snapshot;
pub mod text;
pub mod topology;
pub mod topology_actions;
pub mod topology_layout;
pub mod tunnel;

#[cfg(test)]
mod topology_reference;
