//! Briques communes aux assistants privilégiés de Ferrovisor (USB, phase 9b ; réseau, étape 15e) :
//! transport JSON + descripteur (`wire`), journal (`logger`), bac à sable Seatbelt (`sandbox`),
//! socket protégé et vérification de l'appelant (`sock`), identité d'un programme signé (`codeid`).

pub mod codeid;
pub mod logger;
pub mod sandbox;
pub mod sock;
pub mod wire;

pub use sock::caller_allowed;
