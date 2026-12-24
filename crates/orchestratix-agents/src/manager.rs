//! Agent chef de projet : découpe les objectifs du chef d'orchestre en tickets, reprend
//! les tickets bloqués et décide de l'ordre de travail.
//!
//! - **Objectif** : le chef d'orchestre dépose un objectif en une phrase ou un paragraphe.
//!   Le chef de projet lit le dépôt et le découpe en tickets courts, chacun
//!   réalisable en une pull request, avec des critères d'acceptation
//!   vérifiables. Les tickets sont planifiés dans l'ordre où ils doivent être
//!   faits. L'objectif est terminé quand toutes ses tâches le sont.
//! - **Ticket bloqué** : une PR en conflit avec la branche principale est
//!   fermée et le ticket relancé depuis la branche principale, sans appel au
//!   modèle. Sinon (trois renvois, réponse invalide du développeur…), le
//!   modèle choisit entre relancer le ticket réécrit plus clairement et le
//!   redécouper en tâches plus petites. Au-delà de deux relances, ou pour une
//!   tâche déjà issue d'un redécoupage, le ticket attend le chef d'orchestre.
//! - **Ordre de travail** : priorité d'abord, puis ordre de découpage (les
//!   tâches d'un ticket redécoupé prennent sa place dans la file).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use orchestratix_core::{
    ChatMessage, Engine, Priority, Role, SkillSet, Ticket, TicketId, TicketStatus, project_kinds,
};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, RepoRef};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{DossierKind, NewTicket, Order, OrderKind, Store, StoreError};
use serde::Deserialize;
use tracing::{info, warn};

use crate::developer::repository_context;
use crate::{llm, skills};

/// Début de la note laissée à chaque relance : sert à compter les relances.
const RESTART_NOTE: &str = "Chef de projet : ticket relancé";
/// Le chef d'orchestre relance un ticket : le compte des relances repart de zéro.
const CONDUCTOR_RELAUNCH_NOTE: &str = "Le chef d'orchestre relance le ticket";
/// Remise à plat automatique : le compte des relances repart de zéro.
const FLATTEN_NOTE: &str =
    "Chef de projet : remise à plat, relances et redécoupages épuisés, le ticket repart de zéro";
/// Notes après lesquelles les relances sont recomptées (l'ancienne attente
/// du chef d'orchestre comprise, pour reprendre les tickets qui l'attendaient).
const RESET_NOTES: [&str; 3] = [CONDUCTOR_RELAUNCH_NOTE, FLATTEN_NOTE, NEEDS_CONDUCTOR_NOTE];
/// Note des anciennes versions, quand le chef de projet passait la main à
/// Le chef d'orchestre : ces tickets sont repris comme les autres.
const NEEDS_CONDUCTOR_NOTE: &str = "Chef de projet : à arbitrer par le chef d'orchestre";

/// Réglages de l'agent chef de projet.
#[derive(Debug, Clone)]
pub struct ManagerConfig {
    /// Modèle utilisé.
    pub model: String,
    /// Fenêtre de contexte demandée au moteur, en tokens.
    pub context_tokens: u32,
    /// Longueur maximale d'une réponse du modèle, en tokens.
    pub max_answer_tokens: u32,
    /// Température.
    pub temperature: f32,
    /// Nombre d'essais si la réponse du modèle est invalide.
    pub attempts: u32,
    /// Budget de caractères pour le contenu du dépôt montré au modèle.
    pub max_context_chars: usize,
    /// Nombre maximal de tickets par objectif.
    pub max_tickets: usize,
    /// Nombre de relances d'un même ticket avant de passer la main au chef d'orchestre.
    pub max_restarts: usize,
    /// Nombre maximal d'exigences écrites d'un coup.
    pub max_requirements: usize,
    /// Questions de cadrage au plus pour un objectif ; `None` : sans limite.
    pub max_framing_questions: Option<usize>,
    /// Compétences de l'équipe : chaque appel ajoute celles du poste qui
    /// travaille (chef de projet, responsable dev…).
    pub skills: SkillSet,
    /// Recherche web en lecture seule (coupée si SearXNG n'est pas
    /// configuré, ou par poste).
    pub web: crate::web::WebAccess,
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            // Choisi par la ligne de commande (config.toml).
            model: String::new(),
            context_tokens: 16_384,
            max_answer_tokens: 4_096,
            temperature: 0.2,
            attempts: 3,
            max_context_chars: 24_000,
            max_tickets: 8,
            max_restarts: 2,
            max_requirements: 12,
            max_framing_questions: Some(20),
            skills: SkillSet::default(),
            web: crate::web::WebAccess::default(),
        }
    }
}

/// Découpage d'un objectif.
#[derive(Debug, Clone)]
pub struct GoalPlan {
    /// L'objectif.
    pub goal: TicketId,
    /// Résumé du plan par le chef de projet.
    pub summary: String,
    /// Tickets créés, dans l'ordre de réalisation.
    pub tickets: Vec<TicketId>,
    /// Tokens lus, tous essais compris.
    pub prompt_tokens: u32,
    /// Tokens générés, tous essais compris.
    pub completion_tokens: u32,
}

/// Ce que le chef de projet a fait d'un ticket bloqué.
#[derive(Debug, Clone)]
pub enum Resolution {
    /// Ticket relancé depuis la branche principale (PR fermée s'il y en avait
    /// une), éventuellement réécrit.
    Restarted {
        /// PR fermée.
        closed_pull_request: Option<u64>,
        /// Vrai si le titre, la description ou les critères ont été réécrits.
        rewritten: bool,
        /// Raison donnée.
        reason: String,
    },
    /// Ticket abandonné et remplacé par des tâches plus petites.
    Split {
        /// Nouvelles tâches, dans l'ordre.
        into: Vec<TicketId>,
        /// Raison donnée.
        reason: String,
    },
    /// Objectif bloqué au découpage, découpé à nouveau.
    Planned(GoalPlan),
}

/// Échec du chef de projet.
#[derive(Debug, thiserror::Error)]
pub enum ManagerError {
    /// Le ticket ne relève pas du chef de projet maintenant.
    #[error("ticket non prêt : {0}")]
    NotReady(String),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
    /// Le modèle n'a pas pu répondre.
    #[error("modèle : {0}")]
    Model(String),
    /// La réponse du modèle reste invalide après tous les essais.
    #[error("réponse du modèle refusée : {0}")]
    Rejected(String),
    /// L'agent a posé des questions au chef d'orchestre : le ticket attend ses réponses.
    #[error("{}", crate::llm::question_message(.0))]
    Question(Vec<orchestratix_store::QuestionId>),
}

impl From<llm::AskError> for ManagerError {
    fn from(e: llm::AskError) -> Self {
        match e {
            llm::AskError::Store(e) => ManagerError::Store(e),
            llm::AskError::Model(e) => ManagerError::Model(e),
            llm::AskError::Rejected(e) => ManagerError::Rejected(e),
            llm::AskError::Question(q) => ManagerError::Question(q),
        }
    }
}

/// Enregistre un objectif du chef d'orchestre, prêt à être découpé.
pub fn create_goal(
    store: &mut Store,
    text: &str,
    repository: &str,
    priority: Priority,
) -> Result<TicketId, StoreError> {
    let text = text.trim();
    let first_line = text.lines().next().unwrap_or_default().trim();
    let title = if first_line.chars().count() > 80 {
        let mut t: String = first_line.chars().take(79).collect();
        t.push('…');
        t
    } else {
        first_line.to_string()
    };
    let mut goal = store.create_ticket(NewTicket {
        title,
        description: text.to_string(),
        priority,
        repository: Some(repository.to_string()),
        goal: true,
        ..Default::default()
    })?;
    store.transition(
        &mut goal,
        TicketStatus::Planned,
        "Objectif déposé, à découper par le chef de projet",
    )?;
    Ok(goal.id)
}

/// Découpe un objectif en tickets planifiés.
pub async fn plan_goal<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<GoalPlan, ManagerError> {
    let mut goal = store.ticket(id)?;
    if !goal.goal {
        return Err(ManagerError::NotReady(format!(
            "le ticket {} n'est pas un objectif",
            goal.reference()
        )));
    }
    if goal.parent.is_some() {
        // Ticket global issu du cadrage : c'est le responsable dev qui le
        // découpe en tâches.
        return crate::dev_lead::split_global(queue, forge, store, id, config).await;
    }
    if !matches!(goal.status(), TicketStatus::Planned | TicketStatus::Blocked)
        || !store.children(id)?.is_empty()
    {
        return Err(ManagerError::NotReady(format!(
            "l'objectif {} est déjà découpé (état « {} »)",
            goal.reference(),
            goal.status()
        )));
    }
    if store.framing(id)? != orchestratix_store::Framing::Off {
        return Err(ManagerError::NotReady(format!(
            "l'objectif {} passe par le cadrage (questions, exigences, versions)",
            goal.reference()
        )));
    }
    let repo = repo_of(&goal)?;
    info!(goal = id.0, repo = %repo, "chef de projet : découpage");

    let result = plan(queue, forge, store, &goal, &repo, config).await;
    let (summary, tasks, prompt_tokens, completion_tokens) = match result {
        Ok(r) => r,
        Err(e @ ManagerError::Question(_)) => return Err(e),
        Err(e) => {
            warn!(goal = id.0, error = %e, "découpage impossible");
            let note = format!("Chef de projet : découpage impossible ({e})");
            if goal.status() == TicketStatus::Blocked {
                store.add_note(id, &note)?;
            } else {
                store.transition(&mut goal, TicketStatus::Blocked, &note)?;
            }
            return Err(e);
        }
    };

    let tickets = create_tasks(store, &goal, &tasks, "Planifié par le chef de projet")?;
    let requirements = store.ticket_requirements(id)?;
    for t in &tickets {
        store.link_ticket_requirements(*t, &requirements)?;
    }
    store.transition(
        &mut goal,
        TicketStatus::InProgress,
        &format!(
            "Chef de projet ({}) : découpé en {} ticket(s) : {}. {summary}",
            config.model,
            tickets.len(),
            store.references(&tickets)
        ),
    )?;
    Ok(GoalPlan {
        goal: id,
        summary,
        tickets,
        prompt_tokens,
        completion_tokens,
    })
}

async fn plan<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    goal: &Ticket,
    repo: &RepoRef,
    config: &ManagerConfig,
) -> Result<(String, Vec<Task>, u32, u32), ManagerError> {
    let info = forge.repository(repo).await?;
    let (context, kinds) = if info.empty {
        ("(dépôt vide)".to_string(), Vec::new())
    } else {
        let tree = forge.tree(repo, &info.default_branch).await?;
        let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
        let context = repository_context(
            forge,
            repo,
            &info.default_branch,
            &tree,
            config.max_context_chars,
            &skills::ticket_text(goal),
        )
        .await?;
        (context, kinds)
    };
    let others: Vec<Ticket> = store
        .tickets()?
        .into_iter()
        .filter(|t| t.id != goal.id && !t.goal && t.repository == goal.repository)
        .filter(|t| t.status() != TicketStatus::Abandoned)
        .collect();

    let mut prompt = format!(
        "# Objectif {}\n\n{}\n\n",
        goal.reference(),
        goal.description
    );
    if !goal.acceptance_criteria.is_empty() {
        prompt.push_str("# Exigences à satisfaire\n\n");
        for c in &goal.acceptance_criteria {
            prompt.push_str(&format!("- {c}\n"));
        }
        prompt.push('\n');
    }
    if !others.is_empty() {
        prompt.push_str("# Tickets déjà connus (ne les recrée pas)\n\n");
        for t in others.iter().take(40) {
            prompt.push_str(&format!(
                "- {} [{}] {}\n",
                t.reference(),
                t.status(),
                t.title
            ));
        }
        prompt.push('\n');
    }
    prompt.push_str(&format!("# Dépôt {repo}\n\n{context}"));

    let max = config.max_tickets;
    let system = skills::system_with_skills(
        store,
        goal.id,
        &config.skills,
        skills::Usage {
            role: Role::ProjectManager,
            step: "plan",
            kinds: &kinds,
            text: &skills::ticket_text(goal),
        },
        plan_system_prompt(max),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: Some(&tasks_schema(&["plan"])),
            attempts: config.attempts,
            priority: goal.priority,
            ticket: goal.id,
            role: Some(Role::ProjectManager),
            web: config.web.for_role(Role::ProjectManager),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| {
            let (_, reason, tasks) = parse_decision(raw, &["plan"])?;
            check_tasks(&tasks, 1, max)?;
            Ok((reason, tasks))
        },
    )
    .await?;
    let (summary, tasks) = answer.value;
    Ok((
        summary,
        tasks,
        answer.prompt_tokens,
        answer.completion_tokens,
    ))
}

/// Reprend un ticket bloqué.
pub async fn resolve_blocked<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<Resolution, ManagerError> {
    let mut ticket = store.ticket(id)?;
    if ticket.status() != TicketStatus::Blocked {
        return Err(ManagerError::NotReady(format!(
            "état « {} »",
            ticket.status()
        )));
    }
    if ticket.goal {
        if store.children(id)?.is_empty() {
            return plan_goal(queue, forge, store, id, config)
                .await
                .map(Resolution::Planned);
        }
        // Déjà découpé : le travail est dans ses tickets, l'objectif repart.
        let reason = "objectif déjà découpé, il reprend avec ses tickets";
        store.transition(
            &mut ticket,
            TicketStatus::InProgress,
            &format!("Chef de projet : {reason}"),
        )?;
        return Ok(Resolution::Restarted {
            closed_pull_request: None,
            rewritten: false,
            reason: reason.into(),
        });
    }
    let mut events = store.events(id)?;
    let repo = repo_of(&ticket)?;
    // Plus rien à tenter (relances et redécoupages épuisés) : remise à plat,
    // le compte des relances repart de zéro. Aucun ticket n'attend le chef d'orchestre.
    let restarts_since = |events: &[orchestratix_store::TicketEvent]| {
        let from = events
            .iter()
            .rposition(|e| RESET_NOTES.iter().any(|n| e.note.starts_with(n)))
            .map_or(0, |i| i + 1);
        events[from..]
            .iter()
            .filter(|e| e.note.starts_with(RESTART_NOTE))
            .count()
    };
    let can_split = split_depth(store, &ticket)? < MAX_SPLIT_DEPTH;
    if restarts_since(&events) >= config.max_restarts && !can_split {
        store.add_note(id, FLATTEN_NOTE)?;
        // Un ticket qui résiste à tout met souvent l'architecture en cause :
        // le chef de projet en demande la révision (chef de projet et le chef d'orchestre
        // la revalident), pendant que le ticket repart de zéro.
        let facts: Vec<String> = events
            .iter()
            .rev()
            .filter(|e| !e.note.is_empty())
            .take(3)
            .map(|e| cut(&e.note, 300))
            .collect();
        crate::architect::request_revision(
            store,
            id,
            &format!(
                "ticket {} « {} » bloqué malgré les relances et redécoupages. Derniers faits : {}",
                ticket.reference(),
                ticket.title,
                facts.join(" / ")
            ),
        )?;
        events = store.events(id)?;
    }
    let restarts = restarts_since(&events);
    let can_restart = restarts < config.max_restarts;

    // Conflit de fusion : pas besoin du modèle, on repart de zéro.
    if let Some(n) = ticket.pull_request
        && can_restart
    {
        let pr = forge.pull_request(&repo, n).await?;
        if pr.open && !pr.mergeable {
            let reason = format!(
                "la pull request n° {n} est en conflit avec {}",
                pr.base_branch
            );
            return restart(forge, store, &mut ticket, &repo, &reason, None).await;
        }
    }

    // Réponses coupées (trop longues ou en boucle) : le même ticket, même
    // réécrit, échouerait encore ; seul un découpage réduit le travail.
    let too_long = events
        .iter()
        .rev()
        .take(12)
        .any(|e| e.note.contains(llm::CUT_ANSWER));
    let mut allowed = Vec::new();
    if can_restart && !(too_long && can_split) {
        allowed.push("retry");
    }
    if can_split {
        allowed.push("split");
    }
    if allowed.is_empty() {
        // Réponses coupées sur un ticket qui ne se redécoupe plus : on
        // relance quand même, réécrit.
        allowed.push("retry");
    }

    info!(ticket = id.0, "chef de projet : reprise d'un ticket bloqué");
    let tree = match forge.repository(&repo).await? {
        info if info.empty => Vec::new(),
        info => forge.tree(&repo, &info.default_branch).await?,
    };
    let mut prompt = format!(
        "# Ticket bloqué {} : {}\n\n",
        ticket.reference(),
        ticket.title
    );
    if !ticket.description.is_empty() {
        prompt.push_str(&ticket.description);
        prompt.push_str("\n\n");
    }
    if !ticket.acceptance_criteria.is_empty() {
        prompt.push_str("Critères d'acceptation :\n");
        for c in &ticket.acceptance_criteria {
            prompt.push_str(&format!("- {c}\n"));
        }
        prompt.push('\n');
    }
    if let Some(f) = &ticket.review_feedback {
        prompt.push_str(&format!(
            "# Derniers retours au développeur\n\n{}\n\n",
            cut(f, 4_000)
        ));
    }
    if too_long {
        prompt.push_str(
            "Attention : les réponses du développeur ont été coupées (trop longues ou en boucle). \
Le travail demandé doit être nettement plus petit : moins de fichiers, des fichiers plus courts.\n\n",
        );
    }
    prompt.push_str("# Journal du ticket (fin)\n\n");
    let skip = events.len().saturating_sub(15);
    for e in &events[skip..] {
        prompt.push_str(&format!("- {}\n", cut(&e.note, 400)));
    }
    prompt.push_str(&format!("\n# Fichiers du dépôt {repo}\n\n"));
    for f in tree.iter().take(200) {
        prompt.push_str(&format!("- {}\n", f.path));
    }

    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    let system = skills::system_with_skills(
        store,
        id,
        &config.skills,
        skills::Usage {
            role: Role::ProjectManager,
            step: "deblocage",
            kinds: &kinds,
            text: &skills::ticket_text(&ticket),
        },
        blocked_system_prompt(&allowed),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: Some(&tasks_schema(&allowed)),
            attempts: config.attempts,
            priority: ticket.priority,
            ticket: id,
            role: Some(Role::ProjectManager),
            web: config.web.for_role(Role::ProjectManager),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| {
            // Le nombre de tickets décide, pas le mot choisi : un petit modèle
            // annonce souvent « split » avec un seul ticket réécrit.
            let (_, reason, tasks) = parse_decision(raw, &["retry", "split"])?;
            let decision = match (tasks.len(), allowed.contains(&"retry")) {
                (1, true) => "retry",
                _ => "split",
            };
            if decision == "split" && !allowed.contains(&"split") {
                return Err(format!(
                    "{} ticket(s) proposé(s) : ce ticket ne peut plus être redécoupé, \
réécris-le en un seul ticket",
                    tasks.len()
                ));
            }
            check_tasks(&tasks, 1, if decision == "retry" { 1 } else { 4 })?;
            Ok((decision.to_string(), reason, tasks))
        },
    )
    .await;
    let (decision, reason, tasks) = match answer {
        Ok(a) => a.value,
        Err(e) => {
            // Le modèle ne répond pas correctement : le ticket repart quand
            // même de la branche principale, tel quel.
            let e = ManagerError::from(e);
            let reason = format!("reprise sans le modèle ({e})");
            return restart(forge, store, &mut ticket, &repo, &reason, None).await;
        }
    };

    if decision == "retry" {
        let task = tasks.into_iter().next().expect("un ticket vérifié");
        return restart(forge, store, &mut ticket, &repo, &reason, Some(task)).await;
    }

    let into = create_tasks(
        store,
        &ticket,
        &tasks,
        &format!(
            "Chef de projet : issu du redécoupage de {}",
            ticket.reference()
        ),
    )?;
    close_pull_request(
        forge,
        &ticket,
        &repo,
        &format!(
            "Le chef de projet redécoupe le ticket {} en {} : {reason}",
            ticket.reference(),
            store.references(&into)
        ),
    )
    .await?;
    store.transition(
        &mut ticket,
        TicketStatus::Abandoned,
        &format!(
            "Chef de projet ({}) : redécoupé en {} ({reason})",
            config.model,
            store.references(&into)
        ),
    )?;
    Ok(Resolution::Split { into, reason })
}

/// Clôt les objectifs dont toutes les tâches sont finies. Renvoie les
/// objectifs terminés.
pub fn close_finished_goals(store: &mut Store) -> Result<Vec<TicketId>, StoreError> {
    let all = store.tickets()?;
    let mut children: HashMap<TicketId, Vec<&Ticket>> = HashMap::new();
    for t in &all {
        if let Some(p) = t.parent {
            children.entry(p).or_default().push(t);
        }
    }
    let mut closed = Vec::new();
    for goal in all
        .iter()
        .filter(|t| t.goal && t.status() == TicketStatus::InProgress)
    {
        let mut done = 0;
        let mut finished = true;
        let mut stack: Vec<&Ticket> = children.get(&goal.id).cloned().unwrap_or_default();
        if stack.is_empty() {
            continue;
        }
        while let Some(t) = stack.pop() {
            match t.status() {
                TicketStatus::Done => done += 1,
                TicketStatus::Abandoned => {}
                _ => finished = false,
            }
            stack.extend(children.get(&t.id).into_iter().flatten());
        }
        if !finished {
            continue;
        }
        let mut goal = goal.clone();
        if done == 0 {
            store.transition(
                &mut goal,
                TicketStatus::Abandoned,
                "Chef de projet : toutes les tâches de l'objectif ont été abandonnées",
            )?;
            continue;
        }
        store.transition(
            &mut goal,
            TicketStatus::InReview,
            "Chef de projet : toutes les tâches sont finies, vérification de l'objectif",
        )?;
        store.transition(
            &mut goal,
            TicketStatus::Done,
            &format!("Chef de projet : objectif atteint ({done} ticket(s) terminé(s))"),
        )?;
        closed.push(goal.id);
    }
    Ok(closed)
}

/// Tickets d'un autre projet que le projet en cours (`proprietaire/nom`) :
/// l'équipe les laisse de côté tant que le chef d'orchestre n'y revient pas. Sans projet en
/// cours (le projet a été archivé ou supprimé), elle n'en prend aucun. Un
/// ticket sans dépôt reste dans tous les projets.
pub fn outside_project(
    store: &Store,
    project: Option<&str>,
) -> Result<HashSet<TicketId>, StoreError> {
    Ok(store
        .tickets()?
        .into_iter()
        .filter(|t| t.repository.as_deref().is_some_and(|r| Some(r) != project))
        .map(|t| t.id)
        .collect())
}

/// Prochain ticket sur lequel faire travailler l'équipe : le plus prioritaire,
/// puis le premier dans l'ordre de découpage. Les objectifs, les tickets
/// bloqués ou finis et ceux de `skip` sont ignorés.
pub fn next_ticket(
    store: &Store,
    skip: &HashSet<TicketId>,
) -> Result<Option<TicketId>, StoreError> {
    Ok(open_tasks(store, skip)?.into_iter().next())
}

/// Tâches à faire, dans l'ordre où l'équipe les prendra (voir
/// [`next_ticket`]).
pub fn open_tasks(store: &Store, skip: &HashSet<TicketId>) -> Result<Vec<TicketId>, StoreError> {
    let all = store.tickets()?;
    let parents: HashMap<TicketId, Option<TicketId>> =
        all.iter().map(|t| (t.id, t.parent)).collect();
    let path = |mut id: TicketId| {
        let mut p = vec![id.0];
        while let Some(Some(parent)) = parents.get(&id) {
            if p.len() > 64 {
                break;
            }
            p.push(parent.0);
            id = *parent;
        }
        p.reverse();
        p
    };
    let mut open: Vec<&Ticket> = all
        .iter()
        .filter(|t| !t.goal && !skip.contains(&t.id))
        .filter(|t| {
            matches!(
                t.status(),
                TicketStatus::New
                    | TicketStatus::Planned
                    | TicketStatus::InProgress
                    | TicketStatus::InReview
            )
        })
        .collect();
    // Priorité d'abord ; à priorité égale, les anomalies passent avant
    // les nouvelles tâches (choix du responsable dev).
    open.sort_by_cached_key(|t| {
        (
            std::cmp::Reverse(t.priority),
            std::cmp::Reverse(t.anomaly),
            path(t.id),
        )
    });
    Ok(open.into_iter().map(|t| t.id).collect())
}

/// Prochaine action décidée par le chef de projet. Après chaque action d'un
/// agent, la main lui revient et il choisit la suivante par des règles
/// fixes : le modèle n'est appelé que pour découper un objectif ou débloquer
/// un ticket, jamais pour cet aiguillage (un 7B à chaque étape coûterait
/// trop de temps GPU).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Ranger la forge d'un dépôt et y chercher des failles évidentes
    /// (responsable qualité, sans modèle).
    Tidy(String),
    /// Répondre aux questions des agents sur un ticket, ou les transmettre au
    /// chef d'orchestre (chef de projet, avec le modèle).
    Answer(TicketId),
    /// Reprendre un ticket bloqué (chef de projet, avec le modèle).
    Unblock(TicketId),
    /// Cadrer un objectif : questions au chef d'orchestre, exigences, versions (chef de
    /// projet ; le contrôle de forme se fait sans modèle).
    Frame(TicketId),
    /// Relire les exigences d'un objectif : forme puis SMART (responsable
    /// qualité, avec le modèle).
    Qualify(TicketId),
    /// Écrire ou réécrire un dossier d'un objectif, ou poser d'abord ses
    /// questions au chef d'orchestre (son auteur, avec le modèle) : document de game
    /// design d'un jeu dont le cadrage est fini (game designer), dossier
    /// d'architecture d'un objectif dont les versions sont planifiées
    /// (architecte).
    Design(DossierKind, TicketId),
    /// Relire un dossier proposé (chef de projet, avec le modèle) avant
    /// qu'il parte chez le chef d'orchestre.
    ReviewDossier(DossierKind, TicketId),
    /// Découper un objectif en tickets (chef de projet, avec le modèle).
    Plan(TicketId),
    /// Découper un ticket global en tâches liées aux exigences (responsable
    /// dev, avec le modèle).
    Split(TicketId),
    /// Écrire le plan de vérification des exigences validées d'un objectif
    /// (chef testeur, avec le modèle).
    PlanVerification(TicketId),
    /// Relire le plan de vérification (responsable qualité, avec le modèle).
    ReviewVerifications(TicketId),
    /// Vérifier les exigences d'un ticket global terminé (testeur ; le
    /// modèle seulement pour les inspections et analyses).
    Campaign(TicketId),
    /// Écrire les tests du ticket avant le code (testeur).
    WriteTests(TicketId),
    /// Écrire ou corriger le code (développeur).
    Develop(TicketId),
    /// Attendre le verdict de la CI (testeur, sans modèle).
    CheckCi(TicketId),
    /// Relire la pull request (relecteur).
    Review(TicketId),
    /// Fusionner (intégrateur, sans modèle).
    Integrate(TicketId),
}

impl Step {
    /// Poste de l'agent qui fait cette étape.
    pub fn role(&self) -> Role {
        match self {
            Step::Answer(_)
            | Step::Unblock(_)
            | Step::Frame(_)
            | Step::Plan(_)
            | Step::ReviewDossier(..) => Role::ProjectManager,
            Step::Design(kind, _) => crate::dossier::spec(*kind).author,
            Step::Split(_) => Role::DevLead,
            Step::Develop(_) => Role::Developer,
            Step::Review(_) => Role::Reviewer,
            Step::WriteTests(_) | Step::CheckCi(_) => Role::DevTester,
            Step::PlanVerification(_) => Role::TestLead,
            Step::Campaign(_) => Role::Tester,
            Step::Tidy(_) | Step::Qualify(_) | Step::ReviewVerifications(_) => Role::QualityManager,
            // La fusion passe par le compte « integrateur », celui du
            // responsable release.
            Step::Integrate(_) => Role::ReleaseManager,
        }
    }

    /// Ticket concerné, s'il y en a un.
    pub fn ticket(&self) -> Option<TicketId> {
        match self {
            Step::Tidy(_) => None,
            Step::Answer(id)
            | Step::Unblock(id)
            | Step::Frame(id)
            | Step::Qualify(id)
            | Step::Design(_, id)
            | Step::ReviewDossier(_, id)
            | Step::ReviewVerifications(id)
            | Step::Plan(id)
            | Step::Split(id)
            | Step::PlanVerification(id)
            | Step::Campaign(id)
            | Step::WriteTests(id)
            | Step::Develop(id)
            | Step::CheckCi(id)
            | Step::Review(id)
            | Step::Integrate(id) => Some(*id),
        }
    }
}

impl Step {
    /// Phrase montrée au chef d'orchestre ; le ticket y est désigné par son numéro dans
    /// le projet (`n° 3`), lu en base.
    pub fn describe(&self, store: &Store) -> String {
        let id = match self.ticket() {
            Some(t) => store
                .ticket(t)
                .map(|t| t.reference())
                .unwrap_or_else(|_| format!("d'identifiant interne {}", t.0)),
            None => String::new(),
        };
        let mut f = String::new();
        let _ = self.write(&mut f, &id);
        f
    }

    fn write(&self, f: &mut impl fmt::Write, id: &str) -> fmt::Result {
        match self {
            Step::Tidy(repo) => {
                write!(f, "dépôt {repo} → responsable qualité (ménage et sécurité)")
            }
            Step::Answer(_) => write!(f, "ticket {id} : je réponds aux questions de l'équipe"),
            Step::Unblock(_) => write!(f, "ticket {id} bloqué, je le reprends"),
            Step::Frame(_) => write!(f, "objectif {id} à cadrer"),
            Step::Qualify(_) => write!(
                f,
                "objectif {id} → responsable qualité (relecture SMART des exigences)"
            ),
            Step::ReviewVerifications(_) => write!(
                f,
                "objectif {id} → responsable qualité (relecture du plan de vérification)"
            ),
            Step::Design(kind, _) => {
                let spec = crate::dossier::spec(*kind);
                write!(
                    f,
                    "objectif {id} → {} ({})",
                    spec.author_label.to_lowercase(),
                    spec.document
                )
            }
            Step::ReviewDossier(kind, _) => {
                write!(
                    f,
                    "objectif {id} : je relis le {}",
                    crate::dossier::spec(*kind).document
                )
            }
            Step::Plan(_) => write!(f, "objectif {id} à découper"),
            Step::PlanVerification(_) => {
                write!(f, "objectif {id} → chef testeur (plan de vérification)")
            }
            Step::Campaign(_) => {
                write!(f, "ticket global {id} → testeur (campagne de vérification)")
            }
            Step::Split(_) => write!(
                f,
                "ticket global {id} → responsable dev (découpage en tâches)"
            ),
            Step::WriteTests(_) => write!(f, "ticket {id} → testeur (tests d'abord)"),
            Step::Develop(_) => write!(f, "ticket {id} → développeur"),
            Step::CheckCi(_) => write!(f, "ticket {id} → testeur (verdict de la CI)"),
            Step::Review(_) => write!(f, "ticket {id} → relecteur"),
            Step::Integrate(_) => write!(f, "ticket {id} → intégrateur"),
        }
    }
}

/// Étape suivante d'un ticket à faire, d'après son état.
pub fn step_of(ticket: &Ticket) -> Step {
    let id = ticket.id;
    if crate::tester::needs_tests_first(ticket) {
        Step::WriteTests(id)
    } else if ticket.status() != TicketStatus::InReview {
        Step::Develop(id)
    } else if ticket.tested_commit.is_none() {
        Step::CheckCi(id)
    } else if ticket.approved_commit.is_none() {
        Step::Review(id)
    } else {
        Step::Integrate(id)
    }
}

/// Objectifs déposés mais pas encore découpés.
pub fn goals_to_plan(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if t.goal
            && t.status() == TicketStatus::Planned
            && store.children(t.id)?.is_empty()
            && store.framing(t.id)? == orchestratix_store::Framing::Off
            && crate::architect::cleared(store, t.id)?
        {
            out.push(t.id);
        }
    }
    Ok(out)
}

/// Décide de l'action suivante : ménage d'abord s'il reste des branches ou
/// des PR à ranger, puis questions des agents, tickets bloqués, cadrage des objectifs (sauf ce qui
/// attend le chef d'orchestre), dossier d'architecture, objectifs à découper (une fois
/// l'architecture validée), et enfin
/// l'étape suivante du ticket le plus prioritaire (un ticket à la fois,
/// jusqu'à sa fusion). `skip` écarte les tickets mis de côté pour la séance.
pub fn next_step(
    store: &Store,
    skip: &HashSet<TicketId>,
    untidy: &BTreeSet<String>,
) -> Result<Option<Step>, StoreError> {
    Ok(pending_steps(store, skip, untidy)?.into_iter().next())
}

/// Toutes les étapes qui attendent un agent, dans l'ordre où le chef de
/// projet les donnera : la première est [`next_step`]. L'interface s'en sert
/// pour montrer qui a du travail en attente.
pub fn pending_steps(
    store: &Store,
    skip: &HashSet<TicketId>,
    untidy: &BTreeSet<String>,
) -> Result<Vec<Step>, StoreError> {
    let mut steps: Vec<Step> = untidy.iter().cloned().map(Step::Tidy).collect();
    // Les questions des agents d'abord : leurs tickets attendent.
    steps.extend(
        crate::arbitration::tickets_to_answer(store)?
            .into_iter()
            .filter(|id| !skip.contains(id))
            .map(Step::Answer),
    );
    // Un ticket dont un agent attend la réponse à une question est
    // laissé de côté ; l'équipe continue le reste.
    let waiting: HashSet<TicketId> = store
        .questions(None)?
        .into_iter()
        .filter(|q| q.answer.is_none())
        .map(|q| q.ticket)
        .collect();
    let keep = |id: &TicketId| !skip.contains(id) && !waiting.contains(id);
    steps.extend(
        blocked_tickets(store)?
            .into_iter()
            .filter(keep)
            .map(Step::Unblock),
    );
    // Cadrage : seulement ce que le chef de projet peut faire sans le chef d'orchestre ;
    // l'équipe continue les autres tickets pendant que le chef d'orchestre répond.
    steps.extend(
        crate::framing::framed_goals(store)?
            .into_iter()
            .filter(|(id, phase)| {
                keep(id)
                    && !phase.waits_for_conductor()
                    && *phase != crate::framing::Phase::GameDesign
            })
            .map(|(id, phase)| {
                if matches!(phase, crate::framing::Phase::Check(_)) {
                    Step::Qualify(id)
                } else {
                    Step::Frame(id)
                }
            }),
    );
    // Game design d'un jeu : les exigences attendent que le chef de projet
    // puis le chef d'orchestre aient validé le document.
    steps.extend(
        crate::game_designer::objectives_to_design(store)?
            .into_iter()
            .filter(keep)
            .map(|id| Step::Design(DossierKind::GameDesign, id)),
    );
    // Architecture : rien de l'objectif n'est découpé avant que le chef de
    // projet puis le chef d'orchestre aient validé le dossier.
    steps.extend(
        crate::architect::objectives_to_design(store)?
            .into_iter()
            .filter(keep)
            .map(|id| Step::Design(DossierKind::Architecture, id)),
    );
    for kind in DossierKind::ALL {
        steps.extend(
            crate::dossier::to_review(store, kind)?
                .into_iter()
                .filter(keep)
                .map(|id| Step::ReviewDossier(kind, id)),
        );
    }
    steps.extend(
        crate::test_team::objectives_to_verify(store)?
            .into_iter()
            .filter(keep)
            .map(Step::PlanVerification),
    );
    steps.extend(
        crate::quality::verifications_to_review(store)?
            .into_iter()
            .filter(keep)
            .map(Step::ReviewVerifications),
    );
    for id in goals_to_plan(store)?.into_iter().filter(keep) {
        steps.push(if store.ticket(id)?.parent.is_some() {
            Step::Split(id)
        } else {
            Step::Plan(id)
        });
    }
    steps.extend(
        crate::test_team::globals_to_check(store)?
            .into_iter()
            .filter(keep)
            .map(Step::Campaign),
    );
    for id in open_tasks(store, skip)?.into_iter().filter(keep) {
        steps.push(step_of(&store.ticket(id)?));
    }
    Ok(steps)
}

/// Étape à faire pour un ordre du chef d'orchestre, d'après l'état actuel du ticket.
/// `None` si l'ordre n'a plus d'objet (ticket fini, rien à faire).
pub fn order_step(store: &Store, order: &Order) -> Result<Option<Step>, StoreError> {
    let ticket = match order.ticket {
        Some(id) => Some(store.ticket(id)?),
        None => None,
    };
    if ticket.as_ref().is_some_and(|t| t.status().is_final()) {
        return Ok(None);
    }
    Ok(match (order.kind, ticket) {
        (OrderKind::Tidy, _) => order.repository.clone().map(Step::Tidy),
        (_, None) => None,
        (OrderKind::Develop, Some(t)) => Some(Step::Develop(t.id)),
        (OrderKind::Review, Some(t)) => Some(Step::Review(t.id)),
        (OrderKind::Test, Some(t)) => Some(if crate::tester::needs_tests_first(&t) {
            Step::WriteTests(t.id)
        } else {
            Step::CheckCi(t.id)
        }),
        (OrderKind::Integrate, Some(t)) => Some(Step::Integrate(t.id)),
        (OrderKind::Unblock, Some(t)) => Some(Step::Unblock(t.id)),
        (OrderKind::Advance, Some(t)) => pending_steps(store, &HashSet::new(), &BTreeSet::new())?
            .into_iter()
            .find(|s| s.ticket() == Some(t.id)),
    })
}

/// Tickets bloqués que le chef de projet peut encore reprendre (ceux qui
/// attendent déjà le chef d'orchestre sont exclus).
pub fn blocked_tickets(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if t.status() != TicketStatus::Blocked {
            continue;
        }
        out.push(t.id);
    }
    Ok(out)
}

/// Redécoupages successifs au-delà desquels un ticket n'est plus redécoupé.
const MAX_SPLIT_DEPTH: usize = 2;

/// Nombre de redécoupages dont le ticket est issu (ancêtres qui ne sont pas
/// des objectifs).
fn split_depth(store: &Store, ticket: &Ticket) -> Result<usize, StoreError> {
    let mut depth = 0;
    let mut parent = ticket.parent;
    while let Some(p) = parent {
        let t = store.ticket(p)?;
        if t.goal {
            break;
        }
        depth += 1;
        parent = t.parent;
    }
    Ok(depth)
}

/// Décision du chef d'orchestre sur un ticket bloqué : il repart de zéro depuis la
/// branche principale (PR fermée), avec de nouveau deux relances possibles.
pub async fn relaunch_by_conductor(
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
) -> Result<Resolution, ManagerError> {
    let mut ticket = store.ticket(id)?;
    if ticket.status() != TicketStatus::Blocked {
        return Err(ManagerError::NotReady(format!(
            "état « {} »",
            ticket.status()
        )));
    }
    let repo = repo_of(&ticket)?;
    let r = restart(
        forge,
        store,
        &mut ticket,
        &repo,
        "décision du chef d'orchestre",
        None,
    )
    .await?;
    store.add_note(id, CONDUCTOR_RELAUNCH_NOTE)?;
    Ok(r)
}

async fn restart(
    forge: &ForgejoClient,
    store: &mut Store,
    ticket: &mut Ticket,
    repo: &RepoRef,
    reason: &str,
    rewrite: Option<Task>,
) -> Result<Resolution, ManagerError> {
    let closed_pull_request = close_pull_request(
        forge,
        ticket,
        repo,
        &format!(
            "Le chef de projet relance le ticket {} depuis la branche principale : {reason}",
            ticket.reference()
        ),
    )
    .await?;
    let rewritten = rewrite.is_some();
    if let Some(task) = rewrite {
        ticket.title = task.title;
        ticket.description = task.description;
        ticket.acceptance_criteria = task.acceptance_criteria;
    }
    ticket.branch = None;
    ticket.pull_request = None;
    ticket.review_feedback = None;
    ticket.approved_commit = None;
    ticket.tested_commit = None;
    store.update(ticket)?;
    ticket.review_rejections = 0;
    let what = if rewritten { ", réécrit" } else { "" };
    store.transition(
        ticket,
        TicketStatus::Planned,
        &format!("{RESTART_NOTE}{what} ({reason})"),
    )?;
    Ok(Resolution::Restarted {
        closed_pull_request,
        rewritten,
        reason: reason.to_string(),
    })
}

/// Ferme la PR du ticket si elle est encore ouverte.
async fn close_pull_request(
    forge: &ForgejoClient,
    ticket: &Ticket,
    repo: &RepoRef,
    message: &str,
) -> Result<Option<u64>, ForgejoError> {
    let Some(n) = ticket.pull_request else {
        return Ok(None);
    };
    if !forge.pull_request(repo, n).await?.open {
        return Ok(None);
    }
    let body = format!("{message}\n\n---\nAgent chef de projet d'Orchestratix.");
    forge.close_pull_request(repo, n, &body).await?;
    Ok(Some(n))
}

pub(crate) fn create_tasks(
    store: &mut Store,
    parent: &Ticket,
    tasks: &[Task],
    note: &str,
) -> Result<Vec<TicketId>, StoreError> {
    let mut ids = Vec::new();
    for task in tasks {
        let mut t = store.create_ticket(NewTicket {
            title: task.title.clone(),
            description: task.description.clone(),
            acceptance_criteria: task.acceptance_criteria.clone(),
            priority: parent.priority,
            repository: parent.repository.clone(),
            parent: Some(parent.id),
            goal: false,
            anomaly: parent.anomaly,
        })?;
        store.transition(&mut t, TicketStatus::Planned, note)?;
        ids.push(t.id);
    }
    Ok(ids)
}

pub(crate) fn repo_of(ticket: &Ticket) -> Result<RepoRef, ManagerError> {
    ticket
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| ManagerError::NotReady("aucun dépôt « proprietaire/nom » associé".into()))
}

pub(crate) fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Une tâche proposée par le modèle.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Task {
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) acceptance_criteria: Vec<String>,
    /// Exigences servies (`EXG-…`), demandées au responsable dev.
    #[serde(default)]
    pub(crate) requirements: Vec<String>,
}

fn tasks_schema(decisions: &[&str]) -> String {
    format!(
        r#"{{
  "type": "object",
  "properties": {{
    "decision": {{"type": "string", "enum": {}}},
    "reason": {{"type": "string"}},
    "tickets": {{
      "type": "array",
      "items": {{
        "type": "object",
        "properties": {{
          "title": {{"type": "string"}},
          "description": {{"type": "string"}},
          "acceptance_criteria": {{"type": "array", "items": {{"type": "string"}}}}
        }},
        "required": ["title", "description", "acceptance_criteria"]
      }}
    }}
  }},
  "required": ["decision", "reason", "tickets"]
}}"#,
        serde_json::to_string(decisions).expect("liste de textes")
    )
}

/// Lit la réponse du modèle. Renvoie la raison du refus.
pub(crate) fn parse_decision(
    raw: &str,
    allowed: &[&str],
) -> Result<(String, String, Vec<Task>), String> {
    #[derive(Deserialize)]
    struct Raw {
        decision: String,
        reason: String,
        tickets: Vec<Task>,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    if !allowed.contains(&r.decision.as_str()) {
        return Err(format!(
            "decision « {} » inconnue : choisis parmi {}",
            r.decision,
            allowed.join(", ")
        ));
    }
    if r.reason.trim().is_empty() {
        return Err("reason est vide".into());
    }
    let tasks = r
        .tickets
        .into_iter()
        .map(|t| Task {
            requirements: t.requirements,
            title: t.title.trim().to_string(),
            description: t.description.trim().to_string(),
            acceptance_criteria: t
                .acceptance_criteria
                .into_iter()
                .map(|c| c.trim().to_string())
                .collect(),
        })
        .collect();
    Ok((
        r.decision,
        r.reason.trim().to_string(),
        without_test_tasks(tasks),
    ))
}

/// Retire les tickets qui ne font qu'écrire des tests (le testeur le fait
/// déjà pour chaque ticket), tant qu'il en reste un autre : un petit modèle
/// en propose souvent malgré la consigne.
fn without_test_tasks(tasks: Vec<Task>) -> Vec<Task> {
    const TEST_ONLY: [&str; 7] = [
        "écrire les tests",
        "écrire des tests",
        "écrire un test",
        "écrire le test",
        "ajouter des tests",
        "ajouter les tests",
        "tester ",
    ];
    let is_test = |t: &Task| {
        let title = t.title.to_lowercase();
        TEST_ONLY.iter().any(|p| title.starts_with(p))
    };
    if tasks.iter().all(is_test) {
        return tasks;
    }
    tasks.into_iter().filter(|t| !is_test(t)).collect()
}

/// Garde-fous sur les tickets proposés.
pub(crate) fn check_tasks(tasks: &[Task], min: usize, max: usize) -> Result<(), String> {
    if tasks.len() < min || tasks.len() > max {
        return Err(if min == max {
            format!(
                "{} ticket(s) proposé(s), il en faut exactement {min}",
                tasks.len()
            )
        } else {
            format!(
                "{} ticket(s) proposé(s), il en faut entre {min} et {max}",
                tasks.len()
            )
        });
    }
    let mut titles = HashSet::new();
    for (i, t) in tasks.iter().enumerate() {
        let n = i + 1;
        if t.title.is_empty() {
            return Err(format!("le ticket {n} n'a pas de titre"));
        }
        if t.title.chars().count() > 100 {
            return Err(format!("le titre du ticket {n} dépasse 100 caractères"));
        }
        if !titles.insert(t.title.to_lowercase()) {
            return Err(format!("le titre « {} » apparaît deux fois", t.title));
        }
        if t.acceptance_criteria.is_empty() || t.acceptance_criteria.len() > 6 {
            return Err(format!(
                "le ticket « {} » doit avoir entre 1 et 6 critères d'acceptation",
                t.title
            ));
        }
        if t.acceptance_criteria.iter().any(|c| c.is_empty()) {
            return Err(format!("le ticket « {} » a un critère vide", t.title));
        }
    }
    Ok(())
}

pub(crate) const TASK_RULES: &str = "\
- Chaque ticket est réalisable par un seul développeur en une pull request qui touche peu de \
fichiers (idéalement 1 à 3).
- title : court, à l'infinitif (« Afficher le score »). description : ce qu'il faut faire et où, \
en quelques phrases. acceptance_criteria : 1 à 4 critères concrets, chacun vérifiable par un test \
automatique (l'équipe travaille en TDD : le testeur écrit un test par critère avant le code). \
Nomme les scripts, fonctions et valeurs attendues (« score.gd : add_point() ajoute 1 à score »).
- Petits incréments : chaque ticket apporte une seule chose qui fonctionne et sera fusionnée seule, \
dans l'ordre ; un ticket peut s'appuyer sur ce que les précédents ont fusionné.
- Pas de ticket pour écrire des tests, relire, configurer la CI ou fusionner : l'équipe le fait \
déjà pour chaque ticket. Pas d'action manuelle dans un éditeur : tout se fait par des fichiers texte.
- Tout est écrit en français.";

fn plan_system_prompt(max: usize) -> String {
    format!(
        "Tu es chef de projet dans une équipe logicielle autonome composée d'un développeur, d'un \
relecteur et d'un testeur. Le chef d'orchestre te donne un objectif ; tu le découpes en tickets.

Règles :
- Réponds uniquement avec un objet JSON de la forme \
{{\"decision\": \"plan\", \"reason\": \"…\", \"tickets\": [{{\"title\": \"…\", \"description\": \"…\", \
\"acceptance_criteria\": [\"…\"]}}]}}.
- reason : le plan en une ou deux phrases.
- Au plus {max} tickets, dans l'ordre où ils doivent être faits : un ticket ne dépend que des \
précédents. Commence par le strict minimum qui fonctionne.
{TASK_RULES}"
    )
}

fn blocked_system_prompt(allowed: &[&str]) -> String {
    let mut s = String::from(
        "Tu es chef de projet dans une équipe logicielle autonome. Un ticket est bloqué : le \
développeur n'y arrive pas, ou la relecture et les tests l'ont renvoyé plusieurs fois. Tu décides \
comment le débloquer.

Réponds uniquement avec un objet JSON de la forme \
{\"decision\": \"…\", \"reason\": \"…\", \"tickets\": [{\"title\": \"…\", \"description\": \"…\", \
\"acceptance_criteria\": [\"…\"]}]}.

Décisions possibles :",
    );
    if allowed.contains(&"retry") {
        s.push_str(
            "
- \"retry\" : le ticket est faisable mais mal posé. Réécris-le plus clairement (un seul ticket \
dans tickets), en levant l'ambiguïté qui a provoqué les renvois ; il repartira de zéro.",
        );
    }
    if allowed.contains(&"split") {
        s.push_str(
            "
- \"split\" : le ticket est trop gros. Remplace-le par 2 à 4 tickets plus petits, dans l'ordre \
de réalisation. S'il ne se découpe pas (renommer un fichier, une seule fonction…), donne un seul \
ticket réécrit plus simplement.",
        );
    }
    s.push_str(&format!(
        "

reason : pourquoi, en une phrase.
{TASK_RULES}"
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::{ChatRequest, ChatResponse};
    use orchestratix_scheduler::QueueConfig;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn the_team_only_works_on_the_current_project() {
        let mut store = Store::open_in_memory().unwrap();
        let mut ticket = |repo: Option<&str>| {
            store
                .create_ticket(NewTicket {
                    title: "Balle".into(),
                    repository: repo.map(Into::into),
                    ..Default::default()
                })
                .unwrap()
                .id
        };
        let here = ticket(Some("hugo/cb"));
        let there = ticket(Some("hugo/jeu"));
        let nowhere = ticket(None);
        assert_eq!(
            outside_project(&store, Some("hugo/cb")).unwrap(),
            HashSet::from([there])
        );
        // Sans projet en cours (archivé ou supprimé), l'équipe attend.
        assert_eq!(
            outside_project(&store, None).unwrap(),
            HashSet::from([here, there])
        );
        let skip = outside_project(&store, Some("hugo/cb")).unwrap();
        let steps = pending_steps(&store, &skip, &BTreeSet::new()).unwrap();
        let tickets: Vec<_> = steps.iter().filter_map(Step::ticket).collect();
        assert!(tickets.contains(&here) && tickets.contains(&nowhere));
        assert!(!tickets.contains(&there));
    }

    #[test]
    fn conductor_orders_become_steps_of_the_current_ticket_state() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        let mut order = |kind, ticket, repo: Option<&str>| {
            store.create_order(kind, ticket, repo, "test").unwrap()
        };
        let test = order(OrderKind::Test, Some(t.id), None);
        let advance = order(OrderKind::Advance, Some(t.id), None);
        let tidy = order(OrderKind::Tidy, None, Some("hugo/cb"));
        let orphan = order(OrderKind::Review, None, None);
        // Ticket neuf : tests d'abord.
        assert_eq!(
            order_step(&store, &test).unwrap(),
            Some(Step::WriteTests(t.id))
        );
        assert_eq!(
            order_step(&store, &advance).unwrap(),
            Some(Step::WriteTests(t.id))
        );
        assert_eq!(
            order_step(&store, &tidy).unwrap(),
            Some(Step::Tidy("hugo/cb".into()))
        );
        assert_eq!(order_step(&store, &orphan).unwrap(), None);
        // Ticket abandonné entre-temps : l'ordre n'a plus d'objet.
        let mut t = store.ticket(t.id).unwrap();
        store
            .transition(&mut t, TicketStatus::Abandoned, "Le chef d'orchestre")
            .unwrap();
        assert_eq!(order_step(&store, &test).unwrap(), None);
    }

    #[derive(Clone)]
    struct Scripted(Arc<Mutex<VecDeque<String>>>);

    #[derive(Debug, thiserror::Error)]
    #[error("plus de réponse préparée")]
    struct Exhausted;

    impl Engine for Scripted {
        type Error = Exhausted;
        async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Exhausted> {
            let content = self.0.lock().unwrap().pop_front().ok_or(Exhausted)?;
            Ok(ChatResponse {
                message: ChatMessage::assistant(content),
                prompt_tokens: 100,
                completion_tokens: 10,
                duration: Duration::ZERO,
                stop: Default::default(),
            })
        }
        async fn unload(&self, _: &str) -> Result<(), Exhausted> {
            Ok(())
        }
    }

    async fn forge_mock() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"full_name": "hugo/jeu", "default_branch": "main", "empty": false}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/git/trees/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [{"path": "project.godot", "type": "blob", "size": 12, "sha": "s1"}],
                "truncated": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/contents/project.godot"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"content": "W2FwcGxpY2F0aW9uXQo="})),
            )
            .mount(&server)
            .await;
        server
    }

    async fn mock_pr(server: &MockServer, number: u64, mergeable: bool) {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/hugo/jeu/pulls/{number}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": number, "html_url": "http://x", "state": "open", "merged": false,
                "mergeable": mergeable,
                "head": {"ref": "orchestratix/ticket-2-1", "sha": "abc"},
                "base": {"ref": "main", "sha": "def"}
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v1/repos/hugo/jeu/issues/{number}/comments"
            )))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(format!("/api/v1/repos/hugo/jeu/pulls/{number}")))
            .and(body_json(json!({"state": "closed"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(server)
            .await;
    }

    fn cfg() -> ManagerConfig {
        ManagerConfig {
            model: "test".into(),
            ..Default::default()
        }
    }

    async fn with_queue<T>(answers: &[&str], f: impl AsyncFnOnce(&GpuQueue<Scripted>) -> T) -> T {
        let engine = Scripted(Arc::new(Mutex::new(
            answers.iter().map(|s| s.to_string()).collect(),
        )));
        let (queue, worker) = GpuQueue::new(engine, QueueConfig::default());
        let work = async move {
            let r = f(&queue).await;
            drop(queue);
            r
        };
        let (r, ()) = tokio::join!(work, worker.run());
        r
    }

    fn task(title: &str) -> serde_json::Value {
        json!({"title": title, "description": "Faire ceci", "acceptance_criteria": ["Ça marche"]})
    }

    fn blocked_task(store: &mut Store, parent: Option<TicketId>) -> TicketId {
        let mut t = store
            .create_ticket(NewTicket {
                title: "Faire tout le jeu".into(),
                acceptance_criteria: vec!["Le jeu marche".into()],
                repository: Some("hugo/jeu".into()),
                parent,
                ..Default::default()
            })
            .unwrap();
        for s in [TicketStatus::Planned, TicketStatus::InProgress] {
            store.transition(&mut t, s, "").unwrap();
        }
        t.pull_request = Some(4);
        t.branch = Some("orchestratix/ticket-2-1".into());
        t.review_feedback = Some("Rien ne marche".into());
        store.update(&t).unwrap();
        for _ in 0..3 {
            store
                .transition(&mut t, TicketStatus::InReview, "")
                .unwrap();
            store
                .transition(&mut t, TicketStatus::InProgress, "renvoi")
                .unwrap();
        }
        store
            .transition(&mut t, TicketStatus::Blocked, "trop de renvois")
            .unwrap();
        t.id
    }

    #[test]
    fn project_manager_picks_the_next_step() {
        let mut store = Store::open_in_memory().unwrap();
        let none = HashSet::new();
        let clean = BTreeSet::new();
        assert_eq!(next_step(&store, &none, &clean).unwrap(), None);

        let goal = create_goal(&mut store, "Un pong", "hugo/jeu", Priority::Normal).unwrap();
        assert_eq!(
            next_step(&store, &none, &clean).unwrap(),
            Some(Step::Plan(goal))
        );
        let mut t = store
            .create_ticket(NewTicket {
                title: "Score".into(),
                repository: Some("hugo/jeu".into()),
                parent: Some(goal),
                ..Default::default()
            })
            .unwrap();
        store.transition(&mut t, TicketStatus::Planned, "").unwrap();
        let id = t.id;
        let step = || next_step(&store, &none, &clean).unwrap();
        assert_eq!(step(), Some(Step::WriteTests(id)));

        let mut t = store.ticket(id).unwrap();
        t.branch = Some("orchestratix/ticket-2-1".into());
        store.update(&t).unwrap();
        store
            .transition(&mut t, TicketStatus::InProgress, "")
            .unwrap();
        assert_eq!(
            next_step(&store, &none, &clean).unwrap(),
            Some(Step::Develop(id))
        );

        t.pull_request = Some(3);
        store.update(&t).unwrap();
        store
            .transition(&mut t, TicketStatus::InReview, "")
            .unwrap();
        assert_eq!(
            next_step(&store, &none, &clean).unwrap(),
            Some(Step::CheckCi(id))
        );
        t.tested_commit = Some("c".into());
        store.update(&t).unwrap();
        assert_eq!(
            next_step(&store, &none, &clean).unwrap(),
            Some(Step::Review(id))
        );
        t.approved_commit = Some("c".into());
        store.update(&t).unwrap();
        assert_eq!(
            next_step(&store, &none, &clean).unwrap(),
            Some(Step::Integrate(id))
        );

        // Le ménage passe avant tout ; un ticket bloqué avant le travail courant.
        let untidy = BTreeSet::from(["hugo/jeu".to_string()]);
        assert_eq!(
            next_step(&store, &none, &untidy).unwrap(),
            Some(Step::Tidy("hugo/jeu".into()))
        );
        let blocked = blocked_task(&mut store, Some(goal));
        assert_eq!(
            next_step(&store, &none, &clean).unwrap(),
            Some(Step::Unblock(blocked))
        );
        let skip = HashSet::from([blocked]);
        assert_eq!(
            next_step(&store, &skip, &clean).unwrap(),
            Some(Step::Integrate(id))
        );
    }

    #[test]
    fn task_guards() {
        let ok = |n: usize| -> Vec<Task> {
            (0..n)
                .map(|i| Task {
                    title: format!("T{i}"),
                    description: String::new(),
                    acceptance_criteria: vec!["c".into()],
                    requirements: Vec::new(),
                })
                .collect()
        };
        assert!(check_tasks(&ok(3), 1, 8).is_ok());
        assert!(
            check_tasks(&ok(0), 1, 8)
                .unwrap_err()
                .contains("entre 1 et 8")
        );
        assert!(
            check_tasks(&ok(2), 1, 1)
                .unwrap_err()
                .contains("exactement 1")
        );
        let mut dup = ok(2);
        dup[1].title = "t0".into();
        assert!(check_tasks(&dup, 1, 8).unwrap_err().contains("deux fois"));
        let mut empty = ok(1);
        empty[0].acceptance_criteria.clear();
        assert!(check_tasks(&empty, 1, 8).unwrap_err().contains("critères"));

        let raw = json!({"decision": "split", "reason": "x", "tickets": []}).to_string();
        assert!(
            parse_decision(&raw, &["retry"])
                .unwrap_err()
                .contains("inconnue")
        );
        assert!(parse_decision("pas du json", &["plan"]).is_err());
    }

    #[tokio::test]
    async fn goal_becomes_ordered_tickets_after_one_retry() {
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = create_goal(
            &mut store,
            "Un pong à deux joueurs\nAvec un score.",
            "hugo/jeu",
            Priority::High,
        )
        .unwrap();
        let bad = json!({"decision": "plan", "reason": "x", "tickets": [
            {"title": "Sans critère", "description": "", "acceptance_criteria": []}
        ]})
        .to_string();
        let good = json!({"decision": "plan", "reason": "Raquettes puis balle", "tickets": [
            task("Ajouter les raquettes"), task("Ajouter la balle")
        ]})
        .to_string();
        let plan = with_queue(&[&bad, &good], async |q| {
            plan_goal(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert_eq!(plan.tickets.len(), 2);
        assert_eq!(plan.prompt_tokens, 200);
        let g = store.ticket(goal).unwrap();
        assert_eq!(g.title, "Un pong à deux joueurs");
        assert_eq!(g.status(), TicketStatus::InProgress);
        let kids = store.children(goal).unwrap();
        assert_eq!(kids[0].title, "Ajouter les raquettes");
        assert_eq!(kids[0].status(), TicketStatus::Planned);
        assert_eq!(kids[0].priority, Priority::High);
        assert_eq!(kids[0].repository.as_deref(), Some("hugo/jeu"));
        // Déjà découpé : on ne recommence pas.
        let again = with_queue(&[], async |q| {
            plan_goal(q, &client, &mut store, goal, &cfg()).await
        })
        .await;
        assert!(matches!(again, Err(ManagerError::NotReady(_))));
    }

    #[tokio::test]
    async fn failed_planning_blocks_the_goal_and_can_be_resumed() {
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = create_goal(&mut store, "Un pong", "hugo/jeu", Priority::Normal).unwrap();
        let config = ManagerConfig {
            attempts: 1,
            ..cfg()
        };
        let r = with_queue(&["n'importe quoi"], async |q| {
            plan_goal(q, &client, &mut store, goal, &config).await
        })
        .await;
        assert!(matches!(r, Err(ManagerError::Rejected(_))));
        assert_eq!(store.ticket(goal).unwrap().status(), TicketStatus::Blocked);
        assert_eq!(blocked_tickets(&store).unwrap(), vec![goal]);

        let good =
            json!({"decision": "plan", "reason": "ok", "tickets": [task("Balle")]}).to_string();
        let r = with_queue(&[&good], async |q| {
            resolve_blocked(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(matches!(r, Resolution::Planned(p) if p.tickets.len() == 1));
    }

    #[tokio::test]
    async fn conflict_restarts_without_the_model() {
        let forge = forge_mock().await;
        mock_pr(&forge, 4, false).await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let id = blocked_task(&mut store, None);
        let r = with_queue(&[], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(
            r,
            Resolution::Restarted {
                closed_pull_request: Some(4),
                rewritten: false,
                ..
            }
        ));
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::Planned);
        assert_eq!(t.pull_request, None);
        assert_eq!(t.branch, None);
        assert_eq!(t.review_feedback, None);
        assert_eq!(t.review_rejections, 0);
        assert_eq!(t.title, "Faire tout le jeu");
    }

    #[tokio::test]
    async fn too_big_ticket_is_split_in_place() {
        let forge = forge_mock().await;
        mock_pr(&forge, 4, true).await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = create_goal(&mut store, "Un pong", "hugo/jeu", Priority::Normal).unwrap();
        let id = blocked_task(&mut store, Some(goal));
        let after = store
            .create_ticket(NewTicket {
                title: "Ticket suivant".into(),
                repository: Some("hugo/jeu".into()),
                parent: Some(goal),
                ..Default::default()
            })
            .unwrap()
            .id;
        let split = json!({"decision": "split", "reason": "Trop gros", "tickets": [
            task("Raquettes"), task("Balle")
        ]})
        .to_string();
        let r = with_queue(&[&split], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        let Resolution::Split { into, .. } = r else {
            panic!("redécoupage attendu : {r:?}");
        };
        assert_eq!(into.len(), 2);
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Abandoned);
        // Les tâches issues du redécoupage passent avant le ticket suivant.
        assert_eq!(next_ticket(&store, &HashSet::new()).unwrap(), Some(into[0]));
        let skip: HashSet<_> = into.iter().copied().collect();
        assert_eq!(next_ticket(&store, &skip).unwrap(), Some(after));
    }

    #[tokio::test]
    async fn cut_answers_force_a_split_instead_of_a_retry() {
        let forge = forge_mock().await;
        mock_pr(&forge, 4, true).await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = create_goal(&mut store, "Un pong", "hugo/jeu", Priority::Normal).unwrap();
        let id = blocked_task(&mut store, Some(goal));
        store
            .add_note(
                id,
                "Essai 2 : réponse du modèle refusée (réponse coupée à la longueur maximale (8192 tokens) : JSON illisible)",
            )
            .unwrap();
        let retry = json!({"decision": "retry", "reason": "Mal posé", "tickets": [task("Tout")]})
            .to_string();
        let split = json!({"decision": "split", "reason": "Trop gros", "tickets": [
            task("Raquettes"), task("Balle")
        ]})
        .to_string();
        let r = with_queue(&[&retry, &split], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(r, Resolution::Split { .. }), "{r:?}");
    }

    /// Tâche bloquée, issue de `depth` redécoupages, déjà relancée deux fois.
    fn exhausted_task(store: &mut Store, depth: usize) -> TicketId {
        let mut parent = None;
        for i in 0..depth {
            parent = Some(
                store
                    .create_ticket(NewTicket {
                        title: format!("Ancien ticket {i}"),
                        parent,
                        ..Default::default()
                    })
                    .unwrap()
                    .id,
            );
        }
        let id = blocked_task(store, parent);
        let mut t = store.ticket(id).unwrap();
        t.pull_request = None;
        store.update(&t).unwrap();
        for _ in 0..2 {
            store
                .transition(
                    &mut t,
                    TicketStatus::Planned,
                    &format!("{RESTART_NOTE} (x)"),
                )
                .unwrap();
            store
                .transition(&mut t, TicketStatus::Blocked, "encore")
                .unwrap();
        }
        id
    }

    #[tokio::test]
    async fn exhausted_task_is_flattened_and_restarted() {
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        // Relancé deux fois et déjà redécoupé deux fois : remise à plat, le
        // modèle réécrit le ticket qui repart de la branche principale.
        let id = exhausted_task(&mut store, 2);
        let retry =
            json!({"decision": "retry", "reason": "Plus clair", "tickets": [task("Petit")]})
                .to_string();
        let r = with_queue(&[&retry], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        assert!(
            matches!(
                r,
                Resolution::Restarted {
                    rewritten: true,
                    ..
                }
            ),
            "{r:?}"
        );
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::Planned);
        assert_eq!(t.title, "Petit");
        assert!(
            store
                .events(id)
                .unwrap()
                .iter()
                .any(|e| e.note == FLATTEN_NOTE)
        );
    }

    #[tokio::test]
    async fn flattening_requests_an_architecture_revision() {
        use orchestratix_store::{DossierStatus, Framing};
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal =
            create_goal(&mut store, "Un casse-briques", "hugo/cb", Priority::Normal).unwrap();
        store.set_framing(goal, Framing::Written).unwrap();
        store
            .propose_dossier(
                orchestratix_store::DossierKind::Architecture,
                goal,
                "hugo/cb",
                "# Architecture",
                None,
            )
            .unwrap();
        store
            .set_dossier_status(
                orchestratix_store::DossierKind::Architecture,
                goal,
                DossierStatus::Approved,
                None,
            )
            .unwrap();
        let id = exhausted_task(&mut store, 2);
        // Le plus ancien ancêtre de la tâche dépend de l'objectif.
        let mut root = store.ticket(id).unwrap();
        while let Some(p) = root.parent {
            root = store.ticket(p).unwrap();
        }
        root.parent = Some(goal);
        store.update(&root).unwrap();
        let retry =
            json!({"decision": "retry", "reason": "Plus clair", "tickets": [task("Petit")]})
                .to_string();
        with_queue(&[&retry], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        let a = store
            .dossier(orchestratix_store::DossierKind::Architecture, goal)
            .unwrap()
            .unwrap();
        assert_eq!(a.status, DossierStatus::ToWrite);
        assert!(
            a.note.contains(&format!("ticket {}", store.reference(id))),
            "{}",
            a.note
        );
    }

    #[tokio::test]
    async fn refused_answers_still_restart_the_ticket() {
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let id = exhausted_task(&mut store, 0);
        let bad = json!({"decision": "split", "reason": "x", "tickets": []}).to_string();
        let r = with_queue(&[&bad, &bad, &bad], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        assert!(
            matches!(
                r,
                Resolution::Restarted {
                    rewritten: false,
                    ..
                }
            ),
            "{r:?}"
        );
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Planned);
    }

    #[tokio::test]
    async fn old_waiting_for_conductor_tickets_are_taken_back() {
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let id = exhausted_task(&mut store, 2);
        store
            .add_note(id, &format!("{NEEDS_CONDUCTOR_NOTE} (ancienne version)"))
            .unwrap();
        assert_eq!(blocked_tickets(&store).unwrap(), [id]);
        let retry =
            json!({"decision": "retry", "reason": "Plus clair", "tickets": [task("Petit")]})
                .to_string();
        let r = with_queue(&[&retry], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(r, Resolution::Restarted { .. }), "{r:?}");
        // L'ancienne attente remet le compte à zéro : pas de remise à plat.
        assert!(
            !store
                .events(id)
                .unwrap()
                .iter()
                .any(|e| e.note == FLATTEN_NOTE)
        );
    }

    #[tokio::test]
    async fn single_rewritten_ticket_replaces_a_task_that_cannot_restart() {
        // Le cas « Renommer balle.gd » : plus de relance possible, le modèle
        // propose un seul ticket au lieu de 2 à 4.
        let forge = forge_mock().await;
        let client = ForgejoClient::new(&forge.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let id = exhausted_task(&mut store, 0);
        let one = json!({"decision": "split", "reason": "Rien à découper", "tickets": [
            task("Renommer balle.gd en ball.gd"), task("Écrire les tests du renommage")
        ]})
        .to_string();
        let r = with_queue(&[&one], async |q| {
            resolve_blocked(q, &client, &mut store, id, &cfg()).await
        })
        .await
        .unwrap();
        let Resolution::Split { into, .. } = r else {
            panic!("{r:?}")
        };
        // Le ticket de tests seul est retiré : le testeur s'en charge déjà.
        assert_eq!(into.len(), 1);
        assert_eq!(
            store.ticket(into[0]).unwrap().title,
            "Renommer balle.gd en ball.gd"
        );
    }

    #[test]
    fn goals_close_when_all_tasks_are_finished() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = create_goal(&mut store, "Un pong", "hugo/jeu", Priority::Normal).unwrap();
        let mut g = store.ticket(goal).unwrap();
        store
            .transition(&mut g, TicketStatus::InProgress, "découpé")
            .unwrap();
        let mut a = store
            .create_ticket(NewTicket {
                title: "A".into(),
                parent: Some(goal),
                ..Default::default()
            })
            .unwrap();
        let mut b = store
            .create_ticket(NewTicket {
                title: "B".into(),
                parent: Some(goal),
                ..Default::default()
            })
            .unwrap();
        for s in [
            TicketStatus::Planned,
            TicketStatus::InProgress,
            TicketStatus::InReview,
            TicketStatus::Done,
        ] {
            store.transition(&mut a, s, "").unwrap();
        }
        assert!(close_finished_goals(&mut store).unwrap().is_empty());
        store
            .transition(&mut b, TicketStatus::Abandoned, "inutile")
            .unwrap();
        assert_eq!(close_finished_goals(&mut store).unwrap(), vec![goal]);
        assert_eq!(store.ticket(goal).unwrap().status(), TicketStatus::Done);
        assert_eq!(next_ticket(&store, &HashSet::new()).unwrap(), None);
    }
}
