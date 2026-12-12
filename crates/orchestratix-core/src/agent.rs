//! Agents (les employés) et leurs postes.

use std::fmt;

/// Identifiant unique d'un agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AgentId(pub u64);

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "agent-{}", self.0)
    }
}

/// Poste occupé par un agent dans l'équipe de développement agile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Écrit et priorise le backlog, planifie les sprints, remonte les métriques.
    ProjectManager,
    /// Prend un ticket, crée une branche, code et ouvre une pull request.
    Developer,
    /// Relit chaque PR, demande des changements ou approuve.
    Reviewer,
    /// Écrit et lance les tests, vérifie les critères d'acceptation.
    Tester,
    /// Maintient la CI/CD, fusionne les PR approuvées et testées.
    Integrator,
    /// Résume les fils, tient la mémoire partagée et la documentation.
    Secretary,
}

impl Role {
    /// Tous les postes connus, dans l'ordre de l'organigramme.
    pub const ALL: [Role; 6] = [
        Role::ProjectManager,
        Role::Developer,
        Role::Reviewer,
        Role::Tester,
        Role::Integrator,
        Role::Secretary,
    ];

    /// Équipe minimale de la première étape de la feuille de route.
    pub const MINIMAL_TEAM: [Role; 4] = [
        Role::ProjectManager,
        Role::Developer,
        Role::Reviewer,
        Role::Tester,
    ];

    /// Intitulé du poste, en français.
    pub fn title(self) -> &'static str {
        match self {
            Role::ProjectManager => "Chef de projet",
            Role::Developer => "Développeur",
            Role::Reviewer => "Relecteur",
            Role::Tester => "Testeur",
            Role::Integrator => "Intégrateur",
            Role::Secretary => "Secrétaire",
        }
    }

    /// Résumé du rôle, en français.
    pub fn summary(self) -> &'static str {
        match self {
            Role::ProjectManager => {
                "Écrit et priorise le backlog, découpe en tickets, planifie les sprints, remonte les métriques"
            }
            Role::Developer => "Prend un ticket, crée une branche, code, ouvre une pull request",
            Role::Reviewer => "Relit chaque PR, commente, demande des changements ou approuve",
            Role::Tester => {
                "Écrit et lance les tests, vérifie les critères d'acceptation, signale les anomalies"
            }
            Role::Integrator => "Maintient la CI/CD, fusionne les PR approuvées et testées",
            Role::Secretary => "Résume les fils, tient la mémoire partagée et la documentation",
        }
    }

    /// Indique si ce poste peut refuser un livrable.
    pub fn can_reject_deliverable(self) -> bool {
        !matches!(self, Role::Developer | Role::Secretary)
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// Fiche de poste d'un agent (version minimale, enrichie au fil des étapes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfile {
    /// Identifiant unique.
    pub id: AgentId,
    /// Nom affiché.
    pub name: String,
    /// Poste occupé.
    pub role: Role,
    /// Modèle utilisé, tel que le connaît le moteur (par exemple `qwen2.5-coder:7b`).
    pub model: String,
    /// Responsable direct dans l'organigramme ; `None` si l'agent rend compte à Hugo.
    pub manager: Option<AgentId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_developer_and_secretary_cannot_reject() {
        let cannot: Vec<Role> = Role::ALL
            .into_iter()
            .filter(|r| !r.can_reject_deliverable())
            .collect();
        assert_eq!(cannot, vec![Role::Developer, Role::Secretary]);
    }

    #[test]
    fn minimal_team_is_subset_of_all_roles() {
        for role in Role::MINIMAL_TEAM {
            assert!(Role::ALL.contains(&role));
        }
    }
}
