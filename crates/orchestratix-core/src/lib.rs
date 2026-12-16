//! Modèle métier d'Orchestratix.
//!
//! Ce crate ne dépend d'aucun moteur de modèle, d'aucune forge ni d'aucune
//! interface : il décrit l'« entreprise » (postes, agents, tickets) et les
//! règles qui la gouvernent. Le service de fond, la ligne de commande et,
//! plus tard, l'interface graphique s'appuient tous sur lui.

pub mod agent;
pub mod documents;
pub mod engine;
pub mod openspec;
pub mod requirement;
pub mod skill;
pub mod ticket;

pub use agent::{AgentId, AgentProfile, Role, Team};
pub use engine::{
    ChatMessage, ChatRequest, ChatResponse, ChatRole, Engine, StopReason, ToolCall, ToolSpec,
};
pub use requirement::{
    Conformity, ConformityRow, DEFAULT_CAPABILITY, Moscow, Requirement, RequirementId,
    RequirementStatus, Scenario, Verification, VerificationId, VerificationMethod,
    VerificationResult, capability_slug, conformity_matrix,
};
pub use skill::{
    DEFAULT_SKILL_BUDGET, DISABLED_FILE, STEPS, Skill, SkillContext, SkillOrigin, SkillSelection,
    SkillSet, edit_disabled, parse_disabled, project_kinds,
};
pub use ticket::{Priority, Ticket, TicketId, TicketStatus, TransitionError};
