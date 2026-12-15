//! Tickets et leur cycle de vie.

use std::fmt;

use crate::agent::AgentId;

/// Identifiant unique d'un ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TicketId(pub u64);

/// Priorité d'un ticket, de la plus basse à la plus haute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Priority {
    /// Basse.
    Low,
    /// Normale.
    #[default]
    Normal,
    /// Haute.
    High,
    /// Urgente.
    Urgent,
}

impl Priority {
    /// Toutes les priorités, de la plus basse à la plus haute.
    pub const ALL: [Priority; 4] = [
        Priority::Low,
        Priority::Normal,
        Priority::High,
        Priority::Urgent,
    ];

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            Priority::Low => "basse",
            Priority::Normal => "normale",
            Priority::High => "haute",
            Priority::Urgent => "urgente",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// État d'un ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TicketStatus {
    /// Créé par le chef d'orchestre ou par un agent.
    #[default]
    New,
    /// Un responsable est choisi ; attend ses dépendances ou des ressources libres.
    Planned,
    /// L'agent travaille.
    InProgress,
    /// Il manque une information, une ressource ou une validation.
    Blocked,
    /// Le livrable est vérifié ; un refus renvoie en cours.
    InReview,
    /// Terminé.
    Done,
    /// Abandonné (avec une raison).
    Abandoned,
}

impl TicketStatus {
    /// Tous les états.
    pub const ALL: [TicketStatus; 7] = [
        TicketStatus::New,
        TicketStatus::Planned,
        TicketStatus::InProgress,
        TicketStatus::Blocked,
        TicketStatus::InReview,
        TicketStatus::Done,
        TicketStatus::Abandoned,
    ];

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            TicketStatus::New => "Nouveau",
            TicketStatus::Planned => "Planifié",
            TicketStatus::InProgress => "En cours",
            TicketStatus::Blocked => "Bloqué",
            TicketStatus::InReview => "En revue",
            TicketStatus::Done => "Terminé",
            TicketStatus::Abandoned => "Abandonné",
        }
    }

    /// Un état final ne peut plus changer.
    pub fn is_final(self) -> bool {
        matches!(self, TicketStatus::Done | TicketStatus::Abandoned)
    }

    /// Indique si le passage de `self` à `next` est autorisé.
    pub fn can_transition_to(self, next: TicketStatus) -> bool {
        use TicketStatus::*;
        if self.is_final() {
            return false;
        }
        match (self, next) {
            // Abandonner est possible depuis tout état non final.
            (_, Abandoned) => true,
            (New, Planned) => true,
            (Planned, InProgress | Blocked) => true,
            (InProgress, Blocked | InReview) => true,
            (Blocked, Planned | InProgress) => true,
            // Refus en revue : retour en cours avec un commentaire.
            (InReview, InProgress | Done) => true,
            // Revue impossible à terminer (conflit de fusion…).
            (InReview, Blocked) => true,
            _ => false,
        }
    }
}

impl fmt::Display for TicketStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Changement d'état refusé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionError {
    /// État de départ.
    pub from: TicketStatus,
    /// État demandé.
    pub to: TicketStatus,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "passage interdit de « {} » à « {} »", self.from, self.to)
    }
}

impl std::error::Error for TransitionError {}

/// Un ticket : une demande avec un seul responsable, un état et un historique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    /// Identifiant unique, interne à Orchestratix.
    pub id: TicketId,
    /// Numéro du ticket dans son projet, montré au chef d'orchestre : chaque projet
    /// compte ses tickets à partir de 1.
    pub number: u64,
    /// Titre court.
    pub title: String,
    /// Description libre.
    pub description: String,
    /// Critères d'acceptation (« c'est terminé quand… »).
    pub acceptance_criteria: Vec<String>,
    /// Priorité.
    pub priority: Priority,
    /// Responsable actuel ; `None` tant que le ticket n'est pas attribué.
    pub assignee: Option<AgentId>,
    /// Ticket parent, pour les sous-tâches.
    pub parent: Option<TicketId>,
    /// Dépôt de la forge où le travail se fait (`proprietaire/nom`).
    pub repository: Option<String>,
    /// Branche de travail créée pour ce ticket.
    pub branch: Option<String>,
    /// Numéro de la pull request ouverte pour ce ticket.
    pub pull_request: Option<u64>,
    /// Dernières demandes de changements du relecteur, à traiter par le développeur.
    pub review_feedback: Option<String>,
    /// Commit de la pull request approuvé par le relecteur.
    pub approved_commit: Option<String>,
    /// Commit de la pull request dont les tests ont réussi.
    pub tested_commit: Option<String>,
    /// Nombre de renvois en revue, pour l'escalade après trois retours.
    pub review_rejections: u32,
    /// Objectif déposé par le chef d'orchestre : le chef de projet le découpe en tickets, il
    /// n'est jamais confié directement au développeur.
    pub goal: bool,
    /// Numéro du ticket miroir dans Forgejo.
    pub issue: Option<u64>,
    /// Anomalie remontée par les tests : le responsable dev la traite avant
    /// les nouvelles tâches de même priorité.
    pub anomaly: bool,
    status: TicketStatus,
    history: Vec<TicketStatus>,
}

impl Ticket {
    /// Nombre de renvois en revue au-delà duquel le chef de projet redécoupe
    /// ou réattribue le ticket.
    pub const MAX_REVIEW_REJECTIONS: u32 = 3;

    /// Crée un ticket à l'état « Nouveau ».
    pub fn new(id: TicketId, title: impl Into<String>) -> Self {
        Self {
            id,
            number: id.0,
            title: title.into(),
            description: String::new(),
            acceptance_criteria: Vec::new(),
            priority: Priority::default(),
            assignee: None,
            parent: None,
            repository: None,
            branch: None,
            pull_request: None,
            review_feedback: None,
            approved_commit: None,
            tested_commit: None,
            review_rejections: 0,
            goal: false,
            issue: None,
            anomaly: false,
            status: TicketStatus::New,
            history: vec![TicketStatus::New],
        }
    }

    /// Référence montrée au chef d'orchestre : `n° 3`, le numéro dans le projet. Pas de
    /// `#3` : Forgejo en ferait un lien vers son propre ticket n° 3, qui
    /// n'est pas celui-ci.
    pub fn reference(&self) -> String {
        format!("n° {}", self.number)
    }

    /// État actuel.
    pub fn status(&self) -> TicketStatus {
        self.status
    }

    /// Recharge un ticket enregistré avec son état et son historique.
    ///
    /// Réservé au stockage : les règles de transition ne sont pas vérifiées.
    pub fn restore(mut self, status: TicketStatus, history: Vec<TicketStatus>) -> Self {
        self.status = status;
        self.history = history;
        self
    }

    /// États successifs du ticket, du premier au dernier.
    pub fn history(&self) -> &[TicketStatus] {
        &self.history
    }

    /// Fait passer le ticket dans un nouvel état, si la règle le permet.
    pub fn transition(&mut self, next: TicketStatus) -> Result<(), TransitionError> {
        if !self.status.can_transition_to(next) {
            return Err(TransitionError {
                from: self.status,
                to: next,
            });
        }
        if self.status == TicketStatus::InReview && next == TicketStatus::InProgress {
            self.review_rejections += 1;
        }
        self.status = next;
        self.history.push(next);
        Ok(())
    }

    /// Vrai quand le ticket a été renvoyé trop de fois et doit être repris
    /// par le chef de projet.
    pub fn needs_escalation(&self) -> bool {
        self.review_rejections >= Self::MAX_REVIEW_REJECTIONS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TicketStatus::*;

    #[test]
    fn happy_path() {
        let mut t = Ticket::new(TicketId(1), "Ajouter le menu principal");
        for s in [Planned, InProgress, InReview, Done] {
            t.transition(s).unwrap();
        }
        assert_eq!(t.status(), Done);
        assert_eq!(t.history(), &[New, Planned, InProgress, InReview, Done]);
    }

    #[test]
    fn final_states_are_frozen() {
        for s in TicketStatus::ALL {
            assert!(!Done.can_transition_to(s));
            assert!(!Abandoned.can_transition_to(s));
        }
    }

    #[test]
    fn cannot_skip_review() {
        let mut t = Ticket::new(TicketId(2), "x");
        t.transition(Planned).unwrap();
        t.transition(InProgress).unwrap();
        let err = t.transition(Done).unwrap_err();
        assert_eq!(
            err,
            TransitionError {
                from: InProgress,
                to: Done
            }
        );
        assert_eq!(t.status(), InProgress);
    }

    #[test]
    fn three_rejections_trigger_escalation() {
        let mut t = Ticket::new(TicketId(3), "x");
        t.transition(Planned).unwrap();
        t.transition(InProgress).unwrap();
        for _ in 0..Ticket::MAX_REVIEW_REJECTIONS {
            assert!(!t.needs_escalation());
            t.transition(InReview).unwrap();
            t.transition(InProgress).unwrap();
        }
        assert!(t.needs_escalation());
    }

    #[test]
    fn any_open_state_can_be_abandoned() {
        for s in TicketStatus::ALL.into_iter().filter(|s| !s.is_final()) {
            assert!(s.can_transition_to(Abandoned));
        }
    }
}
