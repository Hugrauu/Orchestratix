//! Modèle métier d'Orchestratix.
//!
//! Ce crate ne dépend d'aucun moteur de modèle, d'aucune forge ni d'aucune
//! interface : il décrit l'« entreprise » (postes, agents, tickets) et les
//! règles qui la gouvernent. Le service de fond, la ligne de commande et,
//! plus tard, l'interface graphique s'appuient tous sur lui.

pub mod agent;
pub mod documents;
pub mod engine;
pub mod requirement;
pub mod skill;
pub mod ticket;

/// Modèle utilisé par défaut par tous les agents : Qwen3.6 35B-A3B, un
/// mélange d'experts (35 milliards de paramètres, 3 milliards actifs par
/// token). Sur une carte de 8 Go, Ollama place les couches communes sur la
/// carte et les experts en mémoire vive.
pub const DEFAULT_MODEL: &str = "qwen3.6:35b-a3b";

pub use agent::{AgentId, AgentProfile, Role, Team};
pub use engine::{
    ChatMessage, ChatRequest, ChatResponse, ChatRole, Engine, StopReason, ToolCall, ToolSpec,
};
pub use requirement::{
    Conformity, ConformityRow, Moscow, Requirement, RequirementId, RequirementStatus, Verification,
    VerificationId, VerificationMethod, VerificationResult, conformity_matrix,
};
pub use skill::{
    DEFAULT_SKILL_BUDGET, DISABLED_FILE, STEPS, Skill, SkillContext, SkillOrigin, SkillSelection,
    SkillSet, edit_disabled, parse_disabled, project_kinds,
};
pub use ticket::{Priority, Ticket, TicketId, TicketStatus, TransitionError};
