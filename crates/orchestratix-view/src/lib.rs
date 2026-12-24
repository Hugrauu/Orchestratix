//! Ce que montre l'interface d'Orchestratix.
//!
//! Un [`Snapshot`] est construit à partir de la base, en lecture seule, avec
//! les mêmes fonctions que celles qu'utilise le chef de projet pour décider
//! (par exemple [`manager::pending_steps`]) : l'interface ne refait aucune
//! règle de son côté. S'y ajoute le relevé de la machine ([`machine`]).

pub mod command;
pub mod machine;

use std::collections::BTreeSet;

use orchestratix_agents::manager::{self, Step};
use orchestratix_core::{Conformity, Role, TicketStatus};
use orchestratix_store::{Activity, Busy, CiRecord, FeedItem, Order, Store, StoreError};

pub use machine::{MachineSampler, MachineStats};

/// Ce que fait un agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentState {
    /// À son bureau : il travaille (ou son modèle génère).
    Busy(Activity),
    /// Du travail l'attend, mais ce n'est pas son tour : il patiente à la
    /// machine à café. Les étapes sont dans l'ordre où elles viendront,
    /// chacune avec la référence de son ticket dans le projet (`n° 3`).
    Waiting(Vec<(Step, String)>),
    /// Rien à faire pour lui.
    Free,
}

impl AgentState {
    /// Où il est et ce qu'il fait, en une ligne.
    pub fn summary(&self) -> String {
        match self {
            AgentState::Busy(act) => {
                let verb = match act.busy {
                    Busy::Working => "au bureau",
                    Busy::Generating => "au bureau, le modèle génère",
                };
                let tokens = if act.tokens > 0 {
                    format!(", {} tokens", act.tokens)
                } else {
                    String::new()
                };
                format!(
                    "{verb} : {} (depuis {}{tokens})",
                    act.step,
                    orchestratix_agents::metrics::human_duration(act.seconds as f64)
                )
            }
            AgentState::Waiting(steps) => {
                let ids: Vec<&str> = steps.iter().map(|(_, r)| r.as_str()).collect();
                format!(
                    "à la machine à café, {} étape(s) en attente ({})",
                    steps.len(),
                    ids.join(", ")
                )
            }
            AgentState::Free => "rien à faire".into(),
        }
    }
}

/// Un agent de l'équipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentView {
    /// Son poste.
    pub role: Role,
    /// Ce qu'il fait.
    pub state: AgentState,
}

/// Séance de travail et carte graphique.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TeamView {
    /// Vrai si `orchestratix equipe` tourne.
    pub running: bool,
    /// Heure locale de début de la séance.
    pub since: Option<String>,
    /// Dernier modèle utilisé.
    pub model: Option<String>,
    /// Vrai pendant qu'un modèle génère.
    pub gpu_busy: bool,
    /// Appels en attente dans la file GPU.
    pub gpu_waiting: u32,
    /// Débit du dernier appel.
    pub tokens_per_second: Option<f64>,
    /// Énergie consommée pendant la séance en cours ou la dernière (Wh,
    /// estimation).
    pub energy_wh: Option<f64>,
    /// Énergie cumulée sur toutes les séances (Wh, estimation).
    pub total_energy_wh: Option<f64>,
}

/// Nombre de tâches par état (objectifs exclus).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TicketCounts {
    /// Nouvelles ou planifiées.
    pub todo: usize,
    /// En cours ou en revue.
    pub in_progress: usize,
    /// Bloquées.
    pub blocked: usize,
    /// Terminées.
    pub done: usize,
}

/// Exigences du cahier des charges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementCounts {
    /// Exigences dans la matrice de conformité.
    pub total: usize,
    /// Exigences conformes (toutes leurs vérifications réussies).
    pub compliant: usize,
}

/// Tout ce que l'interface affiche, à un instant donné.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// Projet en cours (dépôt `proprietaire/nom`), s'il y en a un.
    pub project: Option<String>,
    /// Séance et carte graphique.
    pub team: TeamView,
    /// Un agent par poste, dans l'ordre de l'organigramme.
    pub agents: Vec<AgentView>,
    /// Tâches.
    pub tickets: TicketCounts,
    /// Questions des agents qui attendent la réponse du chef d'orchestre.
    pub open_questions: usize,
    /// Exigences.
    pub requirements: RequirementCounts,
    /// Dernières entrées du journal, de la plus récente à la plus ancienne.
    pub feed: Vec<FeedItem>,
    /// Ordres du chef d'orchestre en attente ou en cours, du plus ancien au plus récent.
    pub orders: Vec<Order>,
    /// Dernier état connu de la CI : branches principales puis PR ouvertes
    /// (relevé par `orchestratix equipe` toutes les 30 secondes).
    pub ci: Vec<CiRecord>,
}

/// Nom court d'un relevé de CI : « main » ou « PR 3 Titre ».
pub fn ci_name(r: &CiRecord) -> String {
    if r.is_main() {
        return r.title.clone();
    }
    format!("PR {} {}", r.pull_request, r.title)
}

/// Entrées gardées dans le fil d'actualité.
pub const FEED_LENGTH: usize = 20;

impl Snapshot {
    /// Lit l'état courant dans la base, sans rien y écrire. Avec un projet
    /// en cours (`proprietaire/nom`), seuls ses tickets et ses exigences
    /// sont comptés, comme l'équipe ne travaille que sur lui (sans projet,
    /// elle attend).
    pub fn load(store: &Store, project: Option<&str>) -> Result<Self, StoreError> {
        let outside = manager::outside_project(store, project)?;
        let status = store.team_status()?;
        let running = status.pid.is_some_and(machine::process_alive);
        // Une séance arrêtée brutalement laisse des lignes : on les ignore.
        let activities = if running {
            store.activities()?
        } else {
            Vec::new()
        };
        let pending = manager::pending_steps(store, &outside, &BTreeSet::new())?;
        let agents = Role::ALL
            .into_iter()
            .map(|role| {
                let state = if let Some(a) = activities.iter().find(|a| a.role == role) {
                    AgentState::Busy(a.clone())
                } else {
                    let mine: Vec<(Step, String)> = pending
                        .iter()
                        .filter(|s| s.role() == role)
                        // L'étape en cours n'attend plus.
                        .filter(|s| {
                            !activities
                                .iter()
                                .any(|a| a.role == role && a.ticket == s.ticket())
                        })
                        .map(|s| {
                            let reference = match s.ticket() {
                                Some(id) => store.reference(id),
                                None => "ménage".into(),
                            };
                            (s.clone(), reference)
                        })
                        .collect();
                    if mine.is_empty() {
                        AgentState::Free
                    } else {
                        AgentState::Waiting(mine)
                    }
                };
                AgentView { role, state }
            })
            .collect();

        let mut tickets = TicketCounts::default();
        for t in store
            .tickets()?
            .iter()
            .filter(|t| !t.goal && !outside.contains(&t.id))
        {
            match t.status() {
                TicketStatus::New | TicketStatus::Planned => tickets.todo += 1,
                TicketStatus::InProgress | TicketStatus::InReview => tickets.in_progress += 1,
                TicketStatus::Blocked => tickets.blocked += 1,
                TicketStatus::Done => tickets.done += 1,
                TicketStatus::Abandoned => {}
            }
        }

        let mut requirements = RequirementCounts::default();
        let repos: BTreeSet<String> = store
            .requirements(None)?
            .into_iter()
            .map(|r| r.repository)
            .filter(|r| project == Some(r.as_str()))
            .collect();
        for repo in repos {
            for row in store.conformity(&repo)? {
                requirements.total += 1;
                if row.conformity == Conformity::Compliant {
                    requirements.compliant += 1;
                }
            }
        }

        Ok(Snapshot {
            project: project.map(Into::into),
            team: TeamView {
                running,
                since: running.then_some(status.started_at).flatten(),
                model: status.model,
                gpu_busy: running && status.gpu_busy,
                gpu_waiting: if running { status.gpu_waiting } else { 0 },
                tokens_per_second: status.tokens_per_second,
                energy_wh: status.energy_wh,
                total_energy_wh: status.total_energy_wh,
            },
            agents,
            tickets,
            open_questions: store
                .questions(None)?
                .iter()
                .filter(|q| q.waits_for_conductor())
                .count(),
            requirements,
            feed: store.recent_events(FEED_LENGTH)?,
            orders: store.orders(false)?,
            ci: store.ci_records()?,
        })
    }

    /// L'agent de ce poste.
    pub fn agent(&self, role: Role) -> &AgentView {
        self.agents
            .iter()
            .find(|a| a.role == role)
            .expect("un agent par poste")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::TicketId;
    use orchestratix_store::NewTicket;

    #[test]
    fn waiting_agents_are_those_with_pending_steps() {
        let mut s = Store::open_in_memory().unwrap();
        let a = s
            .create_ticket(NewTicket {
                title: "Balle".into(),
                acceptance_criteria: vec!["rebondit".into()],
                ..Default::default()
            })
            .unwrap();
        let snap = Snapshot::load(&s, None).unwrap();
        assert!(!snap.team.running);
        assert_eq!(snap.tickets.todo, 1);
        // Un ticket neuf : les tests d'abord (TDD), donc le testeur dev.
        let first = manager::step_of(&s.ticket(a.id).unwrap());
        let role = first.role();
        assert_eq!(
            snap.agent(role).state,
            AgentState::Waiting(vec![(first.clone(), "n° 1".to_string())])
        );
        assert_eq!(snap.agent(Role::Reviewer).state, AgentState::Free);
        assert_eq!(snap.feed[0].note, "Ticket créé");

        // Séance en cours (ce processus) : l'agent passe à son bureau.
        s.start_team(std::process::id()).unwrap();
        s.begin_step(role, Some(a.id), &first.describe(&s)).unwrap();
        s.gpu_started("qwen", 0).unwrap();
        let snap = Snapshot::load(&s, None).unwrap();
        assert!(snap.team.running && snap.team.gpu_busy);
        match &snap.agent(role).state {
            AgentState::Busy(act) => {
                assert_eq!(act.busy, Busy::Generating);
                assert_eq!(act.ticket, Some(TicketId(a.id.0)));
            }
            other => panic!("attendu au bureau : {other:?}"),
        }
    }

    #[test]
    fn only_the_current_project_is_counted() {
        let mut s = Store::open_in_memory().unwrap();
        for repo in ["hugo/cb", "hugo/jeu", "hugo/jeu"] {
            s.create_ticket(NewTicket {
                title: "Balle".into(),
                repository: Some(repo.into()),
                ..Default::default()
            })
            .unwrap();
        }
        let snap = Snapshot::load(&s, Some("hugo/cb")).unwrap();
        assert_eq!(snap.project.as_deref(), Some("hugo/cb"));
        assert_eq!(snap.tickets.todo, 1);
        let waiting: usize = snap
            .agents
            .iter()
            .map(|a| match &a.state {
                AgentState::Waiting(steps) => steps.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(waiting, 1);
        assert_eq!(Snapshot::load(&s, None).unwrap().tickets.todo, 0);
    }

    #[test]
    fn dead_team_process_shows_nobody_at_work() {
        let mut s = Store::open_in_memory().unwrap();
        // Aucun processus n'a ce numéro (au-delà de pid_max).
        s.start_team(u32::MAX - 1).unwrap();
        s.begin_step(Role::Developer, None, "code").unwrap();
        let snap = Snapshot::load(&s, None).unwrap();
        assert!(!snap.team.running);
        assert_eq!(snap.agent(Role::Developer).state, AgentState::Free);
    }
}
