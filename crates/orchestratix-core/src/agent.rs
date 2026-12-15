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

/// Équipe de l'organigramme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Team {
    /// Direction : le chef de projet, qui rend compte au chef d'orchestre.
    Direction,
    /// Équipe de game design (projets de jeu).
    GameDesign,
    /// Équipe de développement.
    Development,
    /// Équipe de test (vérification des exigences).
    Test,
    /// Qualité et livraison.
    Quality,
}

impl Team {
    /// Toutes les équipes, dans l'ordre de l'organigramme.
    pub const ALL: [Team; 5] = [
        Team::Direction,
        Team::GameDesign,
        Team::Development,
        Team::Test,
        Team::Quality,
    ];

    /// Nom de l'équipe, en français.
    pub fn title(self) -> &'static str {
        match self {
            Team::Direction => "Direction",
            Team::GameDesign => "Équipe de game design",
            Team::Development => "Équipe de développement",
            Team::Test => "Équipe de test",
            Team::Quality => "Qualité",
        }
    }
}

impl fmt::Display for Team {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// Poste occupé par un agent. Le chef d'orchestre n'est pas un agent : il
/// répond aux questions du chef de projet et valide le cahier des charges et
/// la recette de chaque version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Interroge le chef d'orchestre, tient le cahier des charges, découpe le besoin en
    /// versions et tickets globaux, décide de l'action suivante.
    ProjectManager,
    /// Propose la solution technique à partir des exigences du chef de
    /// projet : documentation (classes, séquences, états) et prévision de
    /// déploiement. Le découpage attend sa validation.
    Architect,
    /// Pour un jeu : écrit le document de game design (boucle de jeu,
    /// mécaniques, progression, équilibrage chiffré, ressenti) avant les
    /// exigences du chef de projet.
    GameDesigner,
    /// Découpe un ticket global en tâches liées aux exigences, en suivant
    /// l'architecture, priorise les anomalies.
    DevLead,
    /// Prend une tâche, code et ouvre une pull request.
    Developer,
    /// Relit chaque PR, demande des changements ou approuve.
    Reviewer,
    /// Écrit les tests unitaires d'une tâche avant le code (TDD) et lit le
    /// verdict de la CI.
    DevTester,
    /// Écrit le plan de vérification (méthode I/A/D/T par exigence) et tient
    /// la traçabilité exigences/tests.
    TestLead,
    /// Exécute les campagnes de vérification, analyse les échecs et ouvre
    /// les anomalies.
    Tester,
    /// Vérifie que les exigences sont SMART, que les tests prouvent bien les
    /// exigences, la sécurité du code et la propreté du dépôt.
    QualityManager,
    /// Fusionne les PR approuvées et testées, tague les versions, tient le
    /// journal des versions.
    ReleaseManager,
}

impl Role {
    /// Tous les postes, dans l'ordre de l'organigramme.
    pub const ALL: [Role; 11] = [
        Role::ProjectManager,
        Role::GameDesigner,
        Role::Architect,
        Role::DevLead,
        Role::Developer,
        Role::Reviewer,
        Role::DevTester,
        Role::TestLead,
        Role::Tester,
        Role::QualityManager,
        Role::ReleaseManager,
    ];

    /// Équipe minimale pour faire avancer un ticket.
    pub const MINIMAL_TEAM: [Role; 4] = [
        Role::ProjectManager,
        Role::Developer,
        Role::Reviewer,
        Role::DevTester,
    ];

    /// Intitulé du poste, en français.
    pub fn title(self) -> &'static str {
        match self {
            Role::ProjectManager => "Chef de projet",
            Role::Architect => "Architecte logiciel",
            Role::GameDesigner => "Game designer",
            Role::DevLead => "Responsable dev",
            Role::Developer => "Développeur",
            Role::Reviewer => "Relecteur",
            Role::DevTester => "Testeur dev",
            Role::TestLead => "Chef testeur",
            Role::Tester => "Testeur",
            Role::QualityManager => "Responsable qualité",
            Role::ReleaseManager => "Responsable release",
        }
    }

    /// Équipe du poste.
    pub fn team(self) -> Team {
        match self {
            Role::ProjectManager | Role::Architect => Team::Direction,
            Role::GameDesigner => Team::GameDesign,
            Role::DevLead | Role::Developer | Role::Reviewer | Role::DevTester => Team::Development,
            Role::TestLead | Role::Tester => Team::Test,
            Role::QualityManager | Role::ReleaseManager => Team::Quality,
        }
    }

    /// Résumé du rôle, en français.
    pub fn summary(self) -> &'static str {
        match self {
            Role::ProjectManager => {
                "Interroge le chef d'orchestre, tient le cahier des charges (exigences SMART), découpe en versions et tickets globaux, décide de la suite"
            }
            Role::Architect => {
                "Propose la solution : diagrammes de classes, de séquence et d'état, prévision de déploiement (mémoire, CPU, GPU, disque)"
            }
            Role::GameDesigner => {
                "Pour un jeu : boucle de jeu, contrôles, mécaniques, progression, équilibrage chiffré et ressenti à vérifier"
            }
            Role::DevLead => {
                "Découpe les tickets globaux en tâches liées aux exigences et à l'architecture, priorise les anomalies"
            }
            Role::Developer => "Prend une tâche, code sur sa branche, ouvre une pull request",
            Role::Reviewer => "Relit chaque PR, commente, demande des changements ou approuve",
            Role::DevTester => {
                "Écrit les tests unitaires d'une tâche avant le code (TDD), lit le verdict de la CI"
            }
            Role::TestLead => {
                "Écrit le plan de vérification (I/A/D/T), tient la traçabilité exigences/tests"
            }
            Role::Tester => {
                "Exécute les campagnes de vérification, analyse les échecs, ouvre les anomalies"
            }
            Role::QualityManager => {
                "Exigences SMART, tests pertinents, sécurité du code, dépôt propre, audit de version"
            }
            Role::ReleaseManager => {
                "Fusionne les PR approuvées et testées, tague les versions, tient le journal des versions"
            }
        }
    }

    /// Indique si ce poste peut refuser un livrable.
    pub fn can_reject_deliverable(self) -> bool {
        !matches!(
            self,
            Role::Developer | Role::DevLead | Role::Architect | Role::GameDesigner
        )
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
    /// Modèle utilisé, tel que le connaît le moteur (par exemple `qwen3.6:35b-a3b`).
    pub model: String,
    /// Responsable direct dans l'organigramme ; `None` si l'agent rend compte au chef d'orchestre.
    pub manager: Option<AgentId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn producers_cannot_reject() {
        let cannot: Vec<Role> = Role::ALL
            .into_iter()
            .filter(|r| !r.can_reject_deliverable())
            .collect();
        assert_eq!(
            cannot,
            vec![
                Role::GameDesigner,
                Role::Architect,
                Role::DevLead,
                Role::Developer
            ]
        );
    }

    #[test]
    fn every_team_has_a_role() {
        for team in Team::ALL {
            assert!(Role::ALL.iter().any(|r| r.team() == team), "{team}");
        }
    }

    #[test]
    fn minimal_team_is_subset_of_all_roles() {
        for role in Role::MINIMAL_TEAM {
            assert!(Role::ALL.contains(&role));
        }
    }
}
