//! Modèle métier d'Orchestratix.
//!
//! Ce crate ne dépend d'aucun moteur de modèle, d'aucune forge ni d'aucune
//! interface : il décrit l'« entreprise » (postes, agents, tickets) et les
//! règles qui la gouvernent. Le service de fond, la ligne de commande et,
//! plus tard, l'interface graphique s'appuient tous sur lui.

pub mod agent;
pub mod engine;
pub mod ticket;

pub use agent::{AgentId, AgentProfile, Role};
pub use engine::{ChatMessage, ChatRequest, ChatResponse, ChatRole, Engine, StopReason};
pub use ticket::{Priority, Ticket, TicketId, TicketStatus, TransitionError};
