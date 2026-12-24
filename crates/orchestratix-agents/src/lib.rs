//! Comportement des agents d'Orchestratix.
//!
//! Chaque poste est une fonction qui prend un ticket, prépare le contexte,
//! demande le travail au modèle via la file d'attente GPU, vérifie la réponse
//! avec des garde-fous techniques, puis agit sur la forge et note tout dans le
//! journal du ticket.

pub mod arbitration;
pub mod architect;
mod ci;
pub mod dev_lead;
pub mod developer;
pub mod documents;
pub mod dossier;
pub mod framing;
pub mod game_designer;
pub mod godot_ci;
mod guard;
pub mod integrator;
pub mod janitor;
mod llm;
pub mod manager;
pub mod metrics;
pub mod quality;
pub mod questions;
pub mod release;
pub mod reviewer;
mod skills;
pub mod sync;
pub mod test_team;
pub mod tester;
#[cfg(test)]
mod testing;
pub mod validation;
pub mod web;

pub use developer::{DeveloperConfig, DeveloperError, DeveloperOutcome, work_on_ticket};
pub use integrator::{IntegrationOutcome, IntegratorConfig, IntegratorError, integrate_ticket};
pub use manager::{GoalPlan, ManagerConfig, ManagerError, Resolution};
pub use reviewer::{ReviewOutcome, ReviewerConfig, ReviewerError, Verdict, review_ticket};
pub use tester::{
    TestOutcome, TestVerdict, TesterConfig, TesterError, TestsWritten, check_ci, needs_tests_first,
    write_tests,
};
