//! Cadrage d'un objectif par le chef de projet.
//!
//! 1. **Questions** : le chef de projet interroge le chef d'orchestre par
//!    tours de questions courtes, sans limite de tours ni de questions (au
//!    moins un tour), jusqu'à ce que les réponses suffisent. Chaque question
//!    devient un ticket Forgejo assigné au chef d'orchestre (étiquette `question`, voir
//!    [`crate::sync`]) ; le chef d'orchestre y répond en commentaire. L'équipe continue
//!    les autres tickets en attendant.
//! 2. **Exigences** : quand les réponses suffisent, il écrit les exigences du
//!    cahier des charges (énoncé, capacité, scénarios QUAND/ALORS, priorité,
//!    version), publiées au format OpenSpec (voir [`crate::documents`]).
//! 3. **Contrôle de forme**, sans modèle : une exigence incomplète ou vague
//!    est renvoyée au chef de projet, qui la réécrit avec le motif.
//! 4. **Référence** : le chef d'orchestre valide les exigences dans un ticket de
//!    validation (voir [`crate::validation`]).
//! 5. **Versions** : le chef de projet range les exigences validées en
//!    tickets globaux (contours fonctionnels), chacun dans une version et
//!    relié à ses exigences ; chaque ticket global est ensuite découpé en
//!    tâches.

use std::collections::{BTreeSet, HashSet};
use std::fmt;

use orchestratix_core::{
    ChatMessage, Engine, Moscow, Requirement, RequirementId, RequirementStatus, Role, Scenario,
    Ticket, TicketId, TicketStatus, capability_slug,
};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, RepoRef};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{
    Framing, NewRequirement, NewTicket, Question, QuestionId, Store, StoreError,
};
use serde::Deserialize;
use tracing::{info, warn};

use crate::manager::{ManagerConfig, ManagerError};
use crate::{llm, skills};

/// Où en est le cadrage d'un objectif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Pas de cadrage en cours (objectif non cadré, déjà découpé ou fini).
    None,
    /// Le chef de projet doit poser des questions ou écrire les exigences.
    Interview,
    /// Questions sans réponse : le chef d'orchestre doit répondre.
    AwaitingAnswers(Vec<QuestionId>),
    /// Pour un jeu : le document de game design est en cours (game
    /// designer, relecture du chef de projet, validation du chef d'orchestre).
    GameDesign,
    /// Document de game design validé : le chef de projet écrit les
    /// exigences à partir de lui.
    WriteRequirements,
    /// Exigences en brouillon : contrôle de forme à faire (sans modèle).
    Check(Vec<RequirementId>),
    /// Exigences à reprendre : le chef de projet doit les réécrire.
    Rewrite(Vec<RequirementId>),
    /// Exigences relues : le chef d'orchestre doit valider la référence.
    AwaitingBaseline(Vec<RequirementId>),
    /// Toutes les exigences sont validées : à ranger en versions.
    PlanVersions,
}

impl Phase {
    /// Vrai si l'étape attend le chef d'orchestre.
    pub fn waits_for_conductor(&self) -> bool {
        matches!(self, Phase::AwaitingAnswers(_) | Phase::AwaitingBaseline(_))
    }
}

/// Ce qu'a fait une étape de cadrage.
#[derive(Debug, Clone)]
pub enum FramingOutcome {
    /// Questions posées au chef d'orchestre.
    Asked(Vec<Question>),
    /// Questions finies pour un jeu : le game designer écrit le document
    /// avant les exigences.
    HandedToGameDesign,
    /// Exigences écrites (brouillons, contrôlées à l'étape suivante).
    Written(Vec<RequirementId>),
    /// Contrôle de forme : exigences acceptées et refusées (avec le motif).
    Checked {
        /// Passées à « relue ».
        accepted: Vec<RequirementId>,
        /// Passées à « à reprendre ».
        rejected: Vec<(RequirementId, String)>,
    },
    /// Exigences réécrites par le chef de projet.
    Rewritten(Vec<RequirementId>),
    /// Tickets globaux créés.
    Planned(Vec<TicketId>),
    /// Rien à faire sans le chef d'orchestre.
    Waiting(Phase),
}

impl fmt::Display for FramingOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids = |v: &[RequirementId]| {
            v.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        match self {
            FramingOutcome::Asked(q) => {
                write!(f, "{} question(s) posée(s) au chef d'orchestre", q.len())
            }
            FramingOutcome::HandedToGameDesign => {
                write!(f, "questions finies, le game designer écrit le document")
            }
            FramingOutcome::Written(r) => write!(f, "exigences écrites : {}", ids(r)),
            FramingOutcome::Checked { accepted, rejected } => write!(
                f,
                "relecture SMART : {} acceptée(s), {} à reprendre",
                accepted.len(),
                rejected.len()
            ),
            FramingOutcome::Rewritten(r) => write!(f, "exigences réécrites : {}", ids(r)),
            FramingOutcome::Planned(t) => write!(f, "tickets globaux créés : {}", t.len()),
            FramingOutcome::Waiting(p) => match p {
                Phase::AwaitingAnswers(q) => {
                    write!(f, "{} question(s) attendent le chef d'orchestre", q.len())
                }
                Phase::AwaitingBaseline(r) => {
                    write!(
                        f,
                        "exigences à valider par le chef d'orchestre : {}",
                        ids(r)
                    )
                }
                Phase::GameDesign => write!(f, "document de game design en cours"),
                _ => write!(f, "rien à faire"),
            },
        }
    }
}

/// Étape du cadrage d'un objectif, d'après la base.
pub fn phase(store: &Store, id: TicketId) -> Result<Phase, StoreError> {
    let t = store.ticket(id)?;
    let framing = store.framing(id)?;
    if !t.goal
        || framing == Framing::Off
        || t.status() != TicketStatus::Planned
        || !store.children(id)?.is_empty()
    {
        return Ok(Phase::None);
    }
    if framing == Framing::Interview {
        let open: Vec<QuestionId> = store
            .questions(Some(id))?
            .into_iter()
            .filter(|q| q.answer.is_none())
            .map(|q| q.id)
            .collect();
        return Ok(if open.is_empty() {
            Phase::Interview
        } else {
            Phase::AwaitingAnswers(open)
        });
    }
    if framing == Framing::GameDesign {
        return Ok(
            if crate::dossier::approved(store, orchestratix_store::DossierKind::GameDesign, id)? {
                Phase::WriteRequirements
            } else {
                Phase::GameDesign
            },
        );
    }
    let reqs = requirements_of(store, id)?;
    let with = |s: RequirementStatus| -> Vec<RequirementId> {
        reqs.iter()
            .filter(|r| r.status == s)
            .map(|r| r.id)
            .collect()
    };
    let drafts = with(RequirementStatus::Draft);
    if !drafts.is_empty() {
        return Ok(Phase::Check(drafts));
    }
    let rejected = with(RequirementStatus::Rejected);
    if !rejected.is_empty() {
        return Ok(Phase::Rewrite(rejected));
    }
    let reviewed = with(RequirementStatus::Reviewed);
    if !reviewed.is_empty() {
        return Ok(Phase::AwaitingBaseline(reviewed));
    }
    Ok(if with(RequirementStatus::Baselined).is_empty() {
        // Tout a été retiré : rien à planifier.
        Phase::None
    } else {
        Phase::PlanVersions
    })
}

/// Objectifs en cours de cadrage, avec leur étape.
pub fn framed_goals(store: &Store) -> Result<Vec<(TicketId, Phase)>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if t.goal && t.parent.is_none() {
            let p = phase(store, t.id)?;
            if p != Phase::None {
                out.push((t.id, p));
            }
        }
    }
    Ok(out)
}

pub(crate) fn requirements_of(store: &Store, id: TicketId) -> Result<Vec<Requirement>, StoreError> {
    store
        .ticket_requirements(id)?
        .into_iter()
        .map(|r| store.requirement(r))
        .collect()
}

/// Fait avancer le cadrage d'un objectif d'une étape.
pub async fn frame<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<FramingOutcome, ManagerError> {
    let goal = store.ticket(id)?;
    let repo = goal
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| ManagerError::NotReady("aucun dépôt « proprietaire/nom » associé".into()))?;
    let result = match phase(store, id)? {
        Phase::None => Err(ManagerError::NotReady(format!(
            "l'objectif {} n'est pas en cours de cadrage",
            goal.reference()
        ))),
        p @ (Phase::AwaitingAnswers(_) | Phase::AwaitingBaseline(_) | Phase::GameDesign) => {
            Ok(FramingOutcome::Waiting(p))
        }
        Phase::Interview => interview(queue, forge, store, &goal, &repo, config).await,
        Phase::WriteRequirements => write_requirements(queue, store, &goal, &repo, config).await,
        Phase::Check(ids) => check(queue, store, &goal, &ids, config).await,
        Phase::Rewrite(ids) => rewrite(queue, store, &goal, &ids, config).await,
        Phase::PlanVersions => plan_versions(queue, store, &goal, config).await,
    };
    if let Err(e) = &result {
        store.add_note(id, &format!("Chef de projet : cadrage impossible ({e})"))?;
    }
    result
}

/// Ajout aux demandes en roue libre.
pub(crate) const FREE_WHEEL_BRIEF: &str = "# Décisions\n\nLe chef d'orchestre te confie toutes \
les décisions et ne répondra pas à des questions : pour tout ce que l'objectif ne dit pas, choisis \
toi-même des valeurs simples et raisonnables.\n\n";

/// Questions et réponses déjà échangées, pour le modèle.
pub(crate) fn transcript(questions: &[Question]) -> String {
    let mut s = String::new();
    for q in questions {
        let by = if q.asked_by == Role::ProjectManager {
            String::new()
        } else {
            format!(" ({})", q.asked_by.title().to_lowercase())
        };
        s.push_str(&format!(
            "- {}{by} {}\n  Réponse du {} : {}\n",
            q.id,
            q.text,
            q.answered_by(),
            q.answer.as_deref().unwrap_or("(pas de réponse)")
        ));
    }
    s
}

fn known_requirements(store: &Store, repo: &str) -> Result<Vec<Requirement>, StoreError> {
    Ok(store
        .requirements(Some(repo))?
        .into_iter()
        .filter(|r| r.status != RequirementStatus::Withdrawn)
        .collect())
}

fn requirement_lines(reqs: &[Requirement]) -> String {
    reqs.iter()
        .map(|r| {
            format!(
                "- {} [{}, {}] {} (scénarios : {})\n",
                r.id,
                r.version.as_deref().unwrap_or("?"),
                r.capability,
                r.statement,
                r.scenarios_text()
            )
        })
        .collect()
}

/// Contexte du chef de projet : objectif, dialogue avec le chef d'orchestre, exigences
/// déjà écrites.
fn interview_context(goal: &Ticket, questions: &[Question], known: &[Requirement]) -> String {
    let mut context = format!(
        "# Objectif {}\n\n{}\n\n",
        goal.reference(),
        goal.description
    );
    if !questions.is_empty() {
        context.push_str(&format!(
            "# Questions déjà posées et réponses reçues\n\n{}\n",
            transcript(questions)
        ));
    }
    if !known.is_empty() {
        context.push_str(&format!(
            "# Exigences déjà au cahier des charges (ne les réécris pas)\n\n{}\n",
            requirement_lines(known)
        ));
    }
    context
}

async fn interview<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    goal: &Ticket,
    repo: &RepoRef,
    config: &ManagerConfig,
) -> Result<FramingOutcome, ManagerError> {
    let questions = store.questions(Some(goal.id))?;
    let rounds = questions.iter().map(|q| q.round).max().unwrap_or(0);
    let known = known_requirements(store, &repo.to_string())?;
    let context = interview_context(goal, &questions, &known);

    // Au moins un tour de questions : le chef de projet arrête quand les
    // réponses suffisent, ou quand il a posé toutes les questions permises
    // (réglage equipe.questions_cadrage).
    // En roue libre, il n'en pose aucune : il décide.
    let left = if store.free_wheel() {
        Some(0)
    } else {
        config
            .max_framing_questions
            .map(|max| max.saturating_sub(questions.len()))
    };
    if left != Some(0) {
        let allowed: &[&str] = if rounds == 0 {
            &["ask"]
        } else {
            &["ask", "ready"]
        };
        let mut prompt = format!("{context}Tour de questions {}.", rounds + 1);
        if let Some(left) = left {
            prompt.push_str(&format!(
                " Il te reste {left} question(s) au plus : garde les plus utiles, puis tu \
écriras les exigences avec les réponses reçues."
            ));
        }
        let system = with_skills(
            store,
            goal,
            config,
            "questions",
            questions_system_prompt(allowed),
        )?;
        let answer = llm::ask(
            queue,
            store,
            ask_params(config, goal, Some(&questions_schema(allowed))),
            vec![ChatMessage::system(system), ChatMessage::user(prompt)],
            |raw| parse_questions(raw, allowed, &questions),
        )
        .await?;
        if let Some(mut texts) = answer.value {
            texts.truncate(left.unwrap_or(usize::MAX));
            let asked = store.ask_questions(goal.id, rounds + 1, &texts)?;
            store.add_note(
                goal.id,
                &format!(
                    "Chef de projet : {} question(s) pour le chef d'orchestre, publiée(s) en tickets Forgejo (étiquette question)",
                    asked.len(),
                ),
            )?;
            return Ok(FramingOutcome::Asked(asked));
        }
    } else if store.free_wheel() {
        store.add_note(
            goal.id,
            "Chef de projet : roue libre, je décide moi-même de ce que l'objectif ne précise pas",
        )?;
    } else {
        store.add_note(
            goal.id,
            &format!(
                "Chef de projet : {} question(s) posée(s), le plafond du cadrage est atteint : \
il écrit avec les réponses reçues",
                questions.len()
            ),
        )?;
    }

    // Les réponses suffisent. Pour un jeu, le game designer écrit d'abord
    // son document : les exigences en découleront.
    if is_game(forge, store, goal, repo).await? {
        store.set_framing(goal.id, Framing::GameDesign)?;
        store.add_note(
            goal.id,
            "Chef de projet : questions finies ; c'est un jeu, le game designer écrit le \
document de game design avant les exigences",
        )?;
        return Ok(FramingOutcome::HandedToGameDesign);
    }
    write_requirements(queue, store, goal, repo, config).await
}

/// Vrai si l'objectif est un jeu : marqué comme tel au dépôt de l'objectif
/// (`--jeu`), ou dépôt Godot (il est alors marqué). Un dépôt illisible
/// n'empêche pas le cadrage : l'objectif est traité comme un logiciel.
async fn is_game(
    forge: &ForgejoClient,
    store: &mut Store,
    goal: &Ticket,
    repo: &RepoRef,
) -> Result<bool, StoreError> {
    if store.is_game(goal.id)? {
        return Ok(true);
    }
    let godot = match forge.repository(repo).await {
        Ok(info) if !info.empty => match forge.tree(repo, &info.default_branch).await {
            Ok(tree) => orchestratix_core::project_kinds(tree.iter().map(|f| f.path.as_str()))
                .contains(&"godot"),
            Err(e) => {
                warn!(repo = %repo, "type de projet illisible : {e}");
                false
            }
        },
        Ok(_) => false,
        Err(e) => {
            warn!(repo = %repo, "type de projet illisible : {e}");
            false
        }
    };
    if godot {
        store.set_game(goal.id, true)?;
    }
    Ok(godot)
}

/// Le chef de projet écrit les exigences du cahier des charges, à partir
/// des réponses du chef d'orchestre et, pour un jeu, du document de game design validé.
async fn write_requirements<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    goal: &Ticket,
    repo: &RepoRef,
    config: &ManagerConfig,
) -> Result<FramingOutcome, ManagerError> {
    let questions = store.questions(Some(goal.id))?;
    let repository = repo.to_string();
    let known = known_requirements(store, &repository)?;
    let mut context = interview_context(goal, &questions, &known);
    if store.free_wheel() {
        context.push_str(FREE_WHEEL_BRIEF);
    }
    if let Some(design) = crate::game_designer::approved_text(store, goal.id)? {
        context.push_str(&format!(
            "# Document de game design validé par le chef d'orchestre\n\n{design}\n\n\
Écris les exigences à partir de ce document : chaque ligne du tableau d'équilibrage devient une \
exigence dont le critère reprend la valeur et l'unité ; chaque point de « Ressenti à vérifier » \
devient une exigence dont le critère dit que le chef d'orchestre le constate en jouant.\n\n"
        ));
    }
    let max = config.max_requirements;
    let system = with_skills(
        store,
        goal,
        config,
        "exigences",
        requirements_system_prompt(max),
    )?;
    let answer = llm::ask(
        queue,
        store,
        ask_params(config, goal, Some(REQUIREMENTS_SCHEMA)),
        vec![ChatMessage::system(system), ChatMessage::user(context)],
        |raw| parse_requirements(raw, max, &known),
    )
    .await?;
    let origin = format!(
        "objectif {} ({})",
        goal.reference(),
        if questions.is_empty() {
            "sans question".to_string()
        } else {
            format!(
                "réponses {} à {}",
                questions[0].id,
                questions[questions.len() - 1].id
            )
        }
    );
    let mut ids = Vec::new();
    for r in answer.value {
        let created = store.create_requirement(NewRequirement {
            repository: repository.clone(),
            statement: r.statement,
            capability: r.capability,
            scenarios: r.scenarios,
            priority: r.priority,
            version: Some(r.version),
            origin: origin.clone(),
        })?;
        ids.push(created.id);
    }
    store.link_ticket_requirements(goal.id, &ids)?;
    store.set_framing(goal.id, Framing::Written)?;
    store.add_note(
        goal.id,
        &format!(
            "Chef de projet ({}) : cahier des charges écrit, {} exigence(s) : {}",
            config.model,
            ids.len(),
            ids.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )?;
    Ok(FramingOutcome::Written(ids))
}

/// Prompt système du chef de projet, avec ses compétences pour cette étape.
fn with_skills(
    store: &mut Store,
    goal: &Ticket,
    config: &ManagerConfig,
    step: &str,
    system: String,
) -> Result<String, StoreError> {
    skills::system_with_skills(
        store,
        goal.id,
        &config.skills,
        skills::Usage {
            role: Role::ProjectManager,
            step,
            kinds: &[],
            text: &skills::ticket_text(goal),
        },
        system,
    )
}

/// Paramètres d'un appel du chef de projet. Hors tour de questions, il peut
/// aussi poser une question au chef d'orchestre au lieu de répondre.
fn ask_params<'a>(
    config: &'a ManagerConfig,
    goal: &Ticket,
    schema: Option<&'a str>,
) -> llm::Ask<'a> {
    let questions_round = schema.is_some_and(|s| s.contains("\"questions\""));
    llm::Ask {
        model: &config.model,
        temperature: config.temperature,
        context_tokens: config.context_tokens,
        max_tokens: config.max_answer_tokens,
        schema,
        attempts: config.attempts,
        priority: goal.priority,
        ticket: goal.id,
        role: (!questions_round).then_some(Role::ProjectManager),
        web: config.web.for_role(Role::ProjectManager),
    }
}

/// Mots qui rendent un critère invérifiable.
const VAGUE_WORDS: [&str; 10] = [
    "rapide",
    "rapidement",
    "facile",
    "facilement",
    "intuitif",
    "convivial",
    "agréable",
    "joli",
    "fluide",
    "etc",
];

/// Contrôle de forme d'une exigence, sans modèle. Renvoie le motif du refus.
pub fn formal_check(r: &Requirement) -> Result<(), String> {
    let statement = r.statement.trim();
    if statement.chars().count() < 10 {
        return Err("énoncé trop court".into());
    }
    if !statement.to_lowercase().contains("doit") {
        return Err("l'énoncé doit être de la forme « Le jeu doit… »".into());
    }
    if r.scenarios.is_empty() {
        return Err("aucun scénario QUAND/ALORS".into());
    }
    for (i, s) in r.scenarios.iter().enumerate() {
        let n = i + 1;
        if s.when.trim().is_empty() || s.then.trim().is_empty() {
            return Err(format!(
                "scénario {n} : QUAND et ALORS doivent être remplis"
            ));
        }
        let low = s.then.to_lowercase();
        if let Some(w) = VAGUE_WORDS.iter().find(|w| {
            low.split(|c: char| !c.is_alphanumeric())
                .any(|word| word == **w)
        }) {
            return Err(format!(
                "scénario {n} : résultat vague (« {w} ») : donner une valeur ou un \
comportement observable"
            ));
        }
    }
    match r.version.as_deref() {
        Some(v) if is_version(v) => Ok(()),
        _ => Err("version cible manquante (vX.Y)".into()),
    }
}

fn is_version(v: &str) -> bool {
    v.strip_prefix('v')
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(a, b)| {
            !a.is_empty()
                && !b.is_empty()
                && a.chars().all(|c| c.is_ascii_digit())
                && b.chars().all(|c| c.is_ascii_digit())
        })
}

/// Relecture des exigences par le responsable qualité : contrôle de forme
/// sans modèle, puis jugement SMART par le modèle, une exigence à la fois.
async fn check<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    goal: &Ticket,
    ids: &[RequirementId],
    config: &ManagerConfig,
) -> Result<FramingOutcome, ManagerError> {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for id in ids {
        let r = store.requirement(*id)?;
        let verdict = match formal_check(&r) {
            Ok(()) => crate::quality::smart_review(queue, store, goal, &r, config).await?,
            Err(reason) => Err(reason),
        };
        match verdict {
            Ok(note) => {
                store.set_requirement_status(
                    *id,
                    RequirementStatus::Reviewed,
                    Some(&format!("SMART (responsable qualité) : {note}")),
                )?;
                accepted.push(*id);
            }
            Err(reason) => {
                store.set_requirement_status(*id, RequirementStatus::Rejected, Some(&reason))?;
                rejected.push((*id, reason));
            }
        }
    }
    let mut note = format!(
        "Responsable qualité : relecture SMART des exigences, {} acceptée(s)",
        accepted.len()
    );
    for (id, reason) in &rejected {
        note.push_str(&format!(", {id} à reprendre ({reason})"));
    }
    store.add_note(goal.id, &note)?;
    Ok(FramingOutcome::Checked { accepted, rejected })
}

async fn rewrite<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    goal: &Ticket,
    ids: &[RequirementId],
    config: &ManagerConfig,
) -> Result<FramingOutcome, ManagerError> {
    let mut done = Vec::new();
    let questions = store.questions(Some(goal.id))?;
    for id in ids {
        let mut req = store.requirement(*id)?;
        let others: Vec<Requirement> = known_requirements(store, &req.repository)?
            .into_iter()
            .filter(|r| r.id != req.id)
            .collect();
        let prompt = format!(
            "# Objectif {}\n\n{}\n\n# Réponses du chef d'orchestre\n\n{}\n# Exigence à réécrire : {}\n\n\
Énoncé : {}\nCapacité : {}\nScénarios : {}\nPriorité : {}\nVersion : {}\n\nMotif du refus : {}\n",
            goal.reference(),
            goal.description,
            transcript(&questions),
            req.id,
            req.statement,
            req.capability,
            req.scenarios_text(),
            req.priority.code(),
            req.version.as_deref().unwrap_or("?"),
            req.review_note.as_deref().unwrap_or("non précisé"),
        );
        let system = with_skills(store, goal, config, "reecriture", rewrite_system_prompt())?;
        let answer = llm::ask(
            queue,
            store,
            ask_params(config, goal, Some(REQUIREMENTS_SCHEMA)),
            vec![ChatMessage::system(system), ChatMessage::user(prompt)],
            |raw| {
                let mut list = parse_requirements(raw, 1, &others)?;
                Ok(list.remove(0))
            },
        )
        .await?;
        let new = answer.value;
        req.statement = new.statement;
        req.capability = new.capability;
        req.scenarios = new.scenarios;
        req.priority = new.priority;
        req.version = Some(new.version);
        store.rewrite_requirement(&mut req)?;
        done.push(*id);
    }
    store.add_note(
        goal.id,
        &format!(
            "Chef de projet : exigences réécrites ({})",
            done.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )?;
    Ok(FramingOutcome::Rewritten(done))
}

async fn plan_versions<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    goal: &Ticket,
    config: &ManagerConfig,
) -> Result<FramingOutcome, ManagerError> {
    let reqs: Vec<Requirement> = requirements_of(store, goal.id)?
        .into_iter()
        .filter(|r| r.status == RequirementStatus::Baselined)
        .collect();
    let prompt = format!(
        "# Objectif {}\n\n{}\n\n# Exigences validées par le chef d'orchestre\n\n{}",
        goal.reference(),
        goal.description,
        requirement_lines(&reqs)
    );
    let max = config.max_tickets;
    let system = with_skills(store, goal, config, "versions", globals_system_prompt(max))?;
    let answer = llm::ask(
        queue,
        store,
        ask_params(config, goal, Some(GLOBALS_SCHEMA)),
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| parse_globals(raw, max, &reqs),
    )
    .await?;
    let (reason, globals) = answer.value;
    let mut ids = Vec::new();
    for g in globals {
        let covered: Vec<&Requirement> = reqs
            .iter()
            .filter(|r| g.requirements.contains(&r.id))
            .collect();
        let mut t = store.create_ticket(NewTicket {
            title: format!("[{}] {}", g.version, g.title),
            description: g.description,
            acceptance_criteria: covered
                .iter()
                .map(|r| {
                    format!(
                        "{} : {} (scénarios : {})",
                        r.id,
                        r.statement,
                        r.scenarios_text()
                    )
                })
                .collect(),
            priority: goal.priority,
            repository: goal.repository.clone(),
            parent: Some(goal.id),
            goal: true,
            anomaly: false,
        })?;
        store.link_ticket_requirements(t.id, &g.requirements)?;
        store.transition(
            &mut t,
            TicketStatus::Planned,
            &format!(
                "Ticket global de la version {}, à découper en tâches",
                g.version
            ),
        )?;
        ids.push(t.id);
    }
    let mut goal = store.ticket(goal.id)?;
    store.transition(
        &mut goal,
        TicketStatus::InProgress,
        &format!(
            "Chef de projet ({}) : {} ticket(s) global(aux) : {}. {reason}",
            config.model,
            ids.len(),
            store.references(&ids)
        ),
    )?;
    info!(goal = goal.id.0, tickets = ids.len(), "versions planifiées");
    Ok(FramingOutcome::Planned(ids))
}

/// Signature des commentaires d'un agent dans Forgejo.
pub(crate) fn signature(role: Role) -> String {
    format!("Agent {} d'Orchestratix.", role.title().to_lowercase())
}

/// Vrai si le commentaire est signé par un agent (et pas écrit par le chef d'orchestre).
pub(crate) fn signed_by_an_agent(text: &str) -> bool {
    text.lines().any(|l| {
        let l = l.trim();
        l.starts_with("Agent ") && l.ends_with("d'Orchestratix.")
    })
}

/// Exigences relues d'un objectif, à valider par le chef d'orchestre (liste
/// Markdown).
pub(crate) fn reviewed_list(store: &Store, goal: TicketId) -> Result<String, StoreError> {
    let mut s = String::new();
    for r in requirements_of(store, goal)?
        .iter()
        .filter(|r| r.status == RequirementStatus::Reviewed)
    {
        s.push_str(&format!(
            "- **{}** [{}, {}, {}] {}\n",
            r.id,
            r.version.as_deref().unwrap_or("?"),
            r.capability,
            r.priority,
            r.statement,
        ));
        for sc in &r.scenarios {
            s.push_str(&format!("  - {sc}\n"));
        }
    }
    Ok(s)
}

/// Échec de l'import des réponses.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
}

// --- Dialogue avec le modèle ---------------------------------------------

pub(crate) fn questions_schema(decisions: &[&str]) -> String {
    format!(
        r#"{{
  "type": "object",
  "properties": {{
    "decision": {{"type": "string", "enum": {}}},
    "reason": {{"type": "string"}},
    "questions": {{"type": "array", "items": {{"type": "string"}}}}
  }},
  "required": ["decision", "reason", "questions"]
}}"#,
        serde_json::to_string(decisions).expect("liste de textes")
    )
}

fn questions_system_prompt(allowed: &[&str]) -> String {
    let mut s = String::from(
        "Tu es chef de projet dans une équipe logicielle. Le chef d'orchestre te confie un \
objectif. Avant d'écrire le cahier des charges, tu l'interroges pour lever les ambiguïtés et \
obtenir des exigences mesurables.

Réponds uniquement avec un objet JSON de la forme \
{\"decision\": \"ask\", \"reason\": \"…\", \"questions\": [\"…\"]}.

- decision \"ask\" : le moins de questions possible (au moins une, rarement plus de cinq), \
seulement celles dont la réponse change vraiment le produit ; décide toi-même des détails. Elles \
sont courtes, avec une seule idée chacune, et le chef d'orchestre peut y répondre en une phrase : valeurs chiffrées (nombre, taille, vitesse, durée), choix entre \
deux ou trois options que tu proposes, priorités, ce qui est hors du périmètre, plateforme et \
commandes. Termine chaque question par « ? ».
- Ne repose jamais une question déjà posée, et ne demande pas ce que la réponse du chef d'orchestre dit déjà.
- reason : en une phrase, ce qui manque encore."
    );
    if allowed.contains(&"ready") {
        s.push_str(
            "
- decision \"ready\" avec une liste questions vide : quand les réponses suffisent pour écrire \
des exigences précises et mesurables.",
        );
    }
    s.push_str("\n- Tout est écrit en français.");
    s
}

pub(crate) fn parse_questions(
    raw: &str,
    allowed: &[&str],
    asked: &[Question],
) -> Result<Option<Vec<String>>, String> {
    #[derive(Deserialize)]
    struct Raw {
        decision: String,
        #[serde(default)]
        questions: Vec<String>,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    if !allowed.contains(&r.decision.as_str()) {
        return Err(format!(
            "decision « {} » refusée : choisis parmi {}",
            r.decision,
            allowed.join(", ")
        ));
    }
    if r.decision == "ready" {
        return Ok(None);
    }
    let known: HashSet<String> = asked.iter().map(|q| norm(&q.text)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for q in r.questions {
        let q = q.trim().to_string();
        if q.is_empty() {
            continue;
        }
        if q.chars().count() > 300 {
            return Err("une question dépasse 300 caractères : fais plus court".into());
        }
        // Question déjà posée : ignorée plutôt que de refuser toute la
        // réponse (un petit modèle la repropose souvent tour après tour).
        if !known.contains(&norm(&q)) && seen.insert(norm(&q)) {
            out.push(q);
        }
    }
    // Rien de neuf à demander : les réponses suffisent, on écrit.
    if out.is_empty() && allowed.contains(&"ready") {
        return Ok(None);
    }
    if out.is_empty() {
        return Err("aucune question nouvelle : il en faut au moins une".into());
    }
    Ok(Some(out))
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

const REQUIREMENTS_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "requirements": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "statement": {"type": "string"},
          "capability": {"type": "string"},
          "scenarios": {
            "type": "array",
            "items": {
              "type": "object",
              "properties": {
                "name": {"type": "string"},
                "when": {"type": "string"},
                "then": {"type": "string"}
              },
              "required": ["name", "when", "then"]
            }
          },
          "priority": {"type": "string", "enum": ["must", "should", "could", "wont"]},
          "version": {"type": "string"}
        },
        "required": ["statement", "capability", "scenarios", "priority", "version"]
      }
    }
  },
  "required": ["requirements"]
}"#;

const REQUIREMENT_RULES: &str = "\
- statement : une seule exigence, de la forme « Le jeu doit… » (ou « Le logiciel doit… »), \
un seul comportement observable par exigence.
- capability : la partie du logiciel concernée, en un ou deux mots en minuscules (« balle », \
« score », « menu »). Garde le même nom pour les exigences d'une même partie.
- scenarios : 1 à 3 scénarios qui disent comment vérifier l'exigence. name : nom court ; when : \
la situation ou l'action de départ (« la balle touche la raquette ») ; then : le résultat \
observable, avec une valeur chiffrée ou un comportement précis (« la balle repart vers le haut \
avec le même angle », « 3 vies au départ », « 60 images par seconde »). Chaque scénario doit \
pouvoir devenir un test. Jamais de mot vague : rapide, facile, intuitif, fluide, joli, etc.
- priority : must (indispensable), should (importante), could (souhaitable), wont (pas dans \
cette version).
- version : v0.1 pour le minimum qui fonctionne, puis v0.2, v0.3… pour les ajouts.
- Utilise les réponses du chef d'orchestre ; quand une information manque, choisis une valeur simple et \
raisonnable.
- Tout est écrit en français.";

fn requirements_system_prompt(max: usize) -> String {
    format!(
        "Tu es chef de projet dans une équipe logicielle. À partir de l'objectif du chef d'orchestre et de ses \
réponses, tu écris les exigences du cahier des charges.

Réponds uniquement avec un objet JSON de la forme \
{{\"requirements\": [{{\"statement\": \"…\", \"capability\": \"balle\", \"scenarios\": \
[{{\"name\": \"…\", \"when\": \"…\", \"then\": \"…\"}}], \"priority\": \"must\", \"version\": \"v0.1\"}}]}}.

- 1 à {max} exigences, sans recopier celles déjà au cahier des charges.
{REQUIREMENT_RULES}"
    )
}

fn rewrite_system_prompt() -> String {
    format!(
        "Tu es chef de projet dans une équipe logicielle. Une exigence du cahier des charges a \
été refusée ; tu la réécris en corrigeant le motif du refus, sans changer son sens.

Réponds uniquement avec un objet JSON de la forme \
{{\"requirements\": [{{\"statement\": \"…\", \"capability\": \"balle\", \"scenarios\": \
[{{\"name\": \"…\", \"when\": \"…\", \"then\": \"…\"}}], \"priority\": \"must\", \"version\": \"v0.1\"}}]}} contenant exactement une exigence.
{REQUIREMENT_RULES}"
    )
}

/// Exigence proposée par le modèle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Proposed {
    statement: String,
    capability: String,
    scenarios: Vec<Scenario>,
    priority: Moscow,
    version: String,
}

/// Scénarios au plus par exigence.
const MAX_SCENARIOS: usize = 3;

fn parse_requirements(
    raw: &str,
    max: usize,
    known: &[Requirement],
) -> Result<Vec<Proposed>, String> {
    #[derive(Deserialize)]
    struct Raw {
        requirements: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        statement: String,
        #[serde(default)]
        capability: String,
        #[serde(default)]
        scenarios: Vec<RawScenario>,
        priority: String,
        version: String,
    }
    #[derive(Deserialize)]
    struct RawScenario {
        #[serde(default)]
        name: String,
        #[serde(default)]
        when: String,
        #[serde(default)]
        then: String,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    if r.requirements.is_empty() || r.requirements.len() > max {
        return Err(format!(
            "{} exigence(s), il en faut entre 1 et {max}",
            r.requirements.len()
        ));
    }
    let mut seen: HashSet<String> = known.iter().map(|k| norm(&k.statement)).collect();
    let mut out = Vec::new();
    for (i, item) in r.requirements.into_iter().enumerate() {
        let n = i + 1;
        let priority = Moscow::from_code(item.priority.trim())
            .ok_or_else(|| format!("exigence {n} : priorité « {} » inconnue", item.priority))?;
        if item.scenarios.len() > MAX_SCENARIOS {
            return Err(format!(
                "exigence {n} : {} scénarios, {MAX_SCENARIOS} au plus",
                item.scenarios.len()
            ));
        }
        let p = Proposed {
            statement: item.statement.trim().to_string(),
            capability: capability_slug(&item.capability),
            scenarios: item
                .scenarios
                .into_iter()
                .map(|s| {
                    let when = s.when.trim().to_string();
                    Scenario {
                        name: match s.name.trim() {
                            "" => when.clone(),
                            name => name.to_string(),
                        },
                        when,
                        then: s.then.trim().to_string(),
                    }
                })
                .collect(),
            priority,
            version: item.version.trim().to_string(),
        };
        let as_req = Requirement {
            id: RequirementId(1),
            repository: String::new(),
            statement: p.statement.clone(),
            capability: p.capability.clone(),
            scenarios: p.scenarios.clone(),
            priority,
            version: Some(p.version.clone()),
            origin: String::new(),
            status: RequirementStatus::Draft,
            review_note: None,
        };
        formal_check(&as_req).map_err(|e| format!("exigence {n} : {e}"))?;
        if p.statement.chars().count() > 300 {
            return Err(format!("exigence {n} : énoncé de plus de 300 caractères"));
        }
        if !seen.insert(norm(&p.statement)) {
            return Err(format!("exigence {n} : « {} » existe déjà", p.statement));
        }
        out.push(p);
    }
    Ok(out)
}

const GLOBALS_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "reason": {"type": "string"},
    "tickets": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "title": {"type": "string"},
          "description": {"type": "string"},
          "version": {"type": "string"},
          "requirements": {"type": "array", "items": {"type": "string"}}
        },
        "required": ["title", "description", "version", "requirements"]
      }
    }
  },
  "required": ["reason", "tickets"]
}"#;

fn globals_system_prompt(max: usize) -> String {
    format!(
        "Tu es chef de projet dans une équipe logicielle. Le chef d'orchestre a validé le cahier des charges. \
Tu ranges ses exigences en tickets globaux : chacun est un contour fonctionnel (par exemple « \
Raquette et commandes », « Briques et score ») qu'un responsable du développement découpera \
ensuite en tâches.

Réponds uniquement avec un objet JSON de la forme \
{{\"reason\": \"…\", \"tickets\": [{{\"title\": \"…\", \"description\": \"…\", \"version\": \
\"v0.1\", \"requirements\": [\"EXG-001\"]}}]}}.

- 1 à {max} tickets, dans l'ordre où ils doivent être faits, les versions les plus petites \
d'abord.
- Chaque exigence (sauf celles en priorité wont) est servie par au moins un ticket ; un ticket \
ne sert que des exigences de sa version.
- title : court, sans la version. description : le contour fonctionnel en deux ou trois phrases.
- reason : le plan en une phrase.
- Tout est écrit en français."
    )
}

/// Ticket global proposé par le modèle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Global {
    title: String,
    description: String,
    version: String,
    requirements: Vec<RequirementId>,
}

fn parse_globals(
    raw: &str,
    max: usize,
    reqs: &[Requirement],
) -> Result<(String, Vec<Global>), String> {
    #[derive(Deserialize)]
    struct Raw {
        reason: String,
        tickets: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        title: String,
        #[serde(default)]
        description: String,
        version: String,
        requirements: Vec<String>,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    if r.tickets.is_empty() || r.tickets.len() > max {
        return Err(format!(
            "{} ticket(s), il en faut entre 1 et {max}",
            r.tickets.len()
        ));
    }
    let mut covered = BTreeSet::new();
    let mut titles = HashSet::new();
    let mut out = Vec::new();
    for item in r.tickets {
        let title = item.title.trim().to_string();
        if title.is_empty() || !titles.insert(norm(&title)) {
            return Err(format!("titre vide ou en double : « {title} »"));
        }
        let version = item.version.trim().to_string();
        let mut ids = Vec::new();
        for s in &item.requirements {
            let id: RequirementId = s.parse()?;
            let req = reqs
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| format!("{id} n'est pas une exigence validée de l'objectif"))?;
            if req.version.as_deref() != Some(version.as_str()) {
                return Err(format!(
                    "« {title} » est en {version} mais {id} est en {}",
                    req.version.as_deref().unwrap_or("?")
                ));
            }
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err(format!("« {title} » ne sert aucune exigence"));
        }
        covered.extend(ids.iter().copied());
        out.push(Global {
            title,
            description: item.description.trim().to_string(),
            version,
            requirements: ids,
        });
    }
    let missing: Vec<String> = reqs
        .iter()
        .filter(|r| r.priority != Moscow::Wont && !covered.contains(&r.id))
        .map(|r| r.id.to_string())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "exigences servies par aucun ticket : {}",
            missing.join(", ")
        ));
    }
    // Les petites versions d'abord.
    out.sort_by_key(|g| version_key(&g.version));
    Ok((r.reason.trim().to_string(), out))
}

fn version_key(v: &str) -> (u64, u64) {
    let (a, b) = v
        .trim_start_matches('v')
        .split_once('.')
        .unwrap_or(("0", "0"));
    (a.parse().unwrap_or(0), b.parse().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use orchestratix_core::Priority;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn questions_already_asked_are_dropped_not_refused() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = crate::manager::create_goal(
            &mut store,
            "Un casse-briques",
            "hugo/cb",
            Priority::Normal,
        )
        .unwrap();
        store
            .ask_questions(goal, 1, &["Quelle taille pour le score ?".to_string()])
            .unwrap();
        let asked = store.questions(Some(goal)).unwrap();
        let raw = |qs: &[&str]| json!({"decision": "ask", "questions": qs}).to_string();
        // Rien de neuf : les réponses suffisent, on passe aux exigences.
        let only_old = raw(&["Quelle taille pour le score ?"]);
        assert_eq!(
            parse_questions(&only_old, &["ask", "ready"], &asked).unwrap(),
            None
        );
        let mixed = raw(&["quelle taille pour le SCORE", "Combien de vies ?"]);
        assert_eq!(
            parse_questions(&mixed, &["ask", "ready"], &asked).unwrap(),
            Some(vec!["Combien de vies ?".to_string()])
        );
        // Pas de limite au nombre de questions (choix retenu).
        let many = raw(&["A ?", "B ?", "C ?", "D ?", "E ?", "F ?", "G ?"]);
        assert_eq!(
            parse_questions(&many, &["ask"], &[])
                .unwrap()
                .unwrap()
                .len(),
            7
        );
    }

    fn cfg() -> ManagerConfig {
        ManagerConfig {
            model: "test".into(),
            ..Default::default()
        }
    }

    fn framed_goal(store: &mut Store) -> TicketId {
        let id =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_framing(id, Framing::Interview).unwrap();
        let mut t = store.ticket(id).unwrap();
        t.issue = Some(7);
        store.update(&t).unwrap();
        id
    }

    async fn forge() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues/7/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;
        server
    }

    fn req(statement: &str, then: &str, version: &str) -> serde_json::Value {
        json!({
            "statement": statement,
            "capability": "Jeu",
            "scenarios": [{"name": "Cas nominal", "when": "on lance le jeu", "then": then}],
            "priority": "must",
            "version": version
        })
    }

    #[tokio::test]
    async fn full_framing_from_questions_to_global_tickets() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        assert_eq!(phase(&store, goal).unwrap(), Phase::Interview);

        // Tour 1 : « ready » est refusé au premier tour, puis deux questions.
        let ready = json!({"decision": "ready", "reason": "x", "questions": []}).to_string();
        let ask = json!({"decision": "ask", "reason": "vies et commandes",
            "questions": ["Combien de vies ?", "Clavier ou souris ?"]})
        .to_string();
        let out = with_queue(&[&ready, &ask], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        let FramingOutcome::Asked(asked) = out else {
            panic!("questions attendues")
        };
        assert_eq!(asked.len(), 2);
        assert!(phase(&store, goal).unwrap().waits_for_conductor());

        store.answer_question(asked[0].id, "3 vies").unwrap();
        store.answer_question(asked[1].id, "Clavier").unwrap();

        // Tour 2 : assez d'informations, puis les exigences (une vague d'abord).
        let vague =
            json!({"requirements": [req("Le jeu doit être fluide", "rapide", "v0.1")]}).to_string();
        let good = json!({"requirements": [
            req("Le jeu doit donner 3 vies au joueur", "3 vies affichées au départ", "v0.1"),
            req("La raquette doit se déplacer au clavier", "flèches gauche et droite", "v0.1"),
            req("Le jeu doit afficher le meilleur score", "score maximal conservé entre parties", "v0.2"),
        ]})
        .to_string();
        let out = with_queue(&[&ready, &vague, &good], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        let FramingOutcome::Written(ids) = out else {
            panic!("exigences attendues")
        };
        assert_eq!(ids.len(), 3);
        let r = store.requirement(ids[0]).unwrap();
        assert_eq!(r.origin, "objectif n° 1 (réponses Q-1 à Q-2)");

        // Relecture SMART par la qualité, puis attente de la validation du chef d'orchestre.
        assert_eq!(phase(&store, goal).unwrap(), Phase::Check(ids.clone()));
        let ok = json!({"verdict": "ok", "reason": "mesurable"}).to_string();
        let out = with_queue(&[&ok, &ok, &ok], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(out, FramingOutcome::Checked { ref accepted, .. } if accepted.len() == 3));
        assert_eq!(
            phase(&store, goal).unwrap(),
            Phase::AwaitingBaseline(ids.clone())
        );

        // Le chef d'orchestre refuse une exigence : le chef de projet la réécrit.
        store
            .set_requirement_status(ids[2], RequirementStatus::Rejected, Some("plutôt en v0.1"))
            .unwrap();
        for id in &ids[..2] {
            store
                .set_requirement_status(*id, RequirementStatus::Baselined, None)
                .unwrap();
        }
        assert_eq!(phase(&store, goal).unwrap(), Phase::Rewrite(vec![ids[2]]));
        let rewritten = json!({"requirements": [
            req("Le jeu doit afficher le meilleur score", "score maximal conservé entre parties", "v0.1")
        ]})
        .to_string();
        with_queue(&[&rewritten], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert_eq!(
            store.requirement(ids[2]).unwrap().version.as_deref(),
            Some("v0.1")
        );
        assert_eq!(phase(&store, goal).unwrap(), Phase::Check(vec![ids[2]]));
        let ko =
            json!({"verdict": "ko", "reason": "« entre parties » n'est pas testable"}).to_string();
        let out = with_queue(&[&ko], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(out, FramingOutcome::Checked { ref rejected, .. } if rejected.len() == 1));
        assert_eq!(
            store.requirement(ids[2]).unwrap().review_note.as_deref(),
            Some("« entre parties » n'est pas testable")
        );
        // Réécrite une seconde fois, puis acceptée.
        with_queue(&[&rewritten, &ok], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await?;
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        store
            .set_requirement_status(ids[2], RequirementStatus::Baselined, None)
            .unwrap();
        assert_eq!(phase(&store, goal).unwrap(), Phase::PlanVersions);

        // Tickets globaux : une exigence oubliée est refusée.
        let missing = json!({"reason": "x", "tickets": [
            {"title": "Vies", "description": "", "version": "v0.1", "requirements": ["EXG-001"]}
        ]})
        .to_string();
        let plan = json!({"reason": "Commandes puis règles", "tickets": [
            {"title": "Raquette", "description": "Commandes", "version": "v0.1", "requirements": ["EXG-002"]},
            {"title": "Règles", "description": "Vies et score", "version": "v0.1", "requirements": ["EXG-001", "EXG-003"]}
        ]})
        .to_string();
        let out = with_queue(&[&missing, &plan], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        let FramingOutcome::Planned(globals) = out else {
            panic!("tickets globaux attendus")
        };
        assert_eq!(globals.len(), 2);
        let g = store.ticket(globals[1]).unwrap();
        assert_eq!(g.title, "[v0.1] Règles");
        assert!(g.goal);
        assert_eq!(g.parent, Some(goal));
        assert_eq!(g.status(), TicketStatus::Planned);
        assert_eq!(store.ticket_requirements(g.id).unwrap(), [ids[0], ids[2]]);
        assert!(g.acceptance_criteria[0].starts_with("EXG-001 : Le jeu doit donner 3 vies"));
        assert_eq!(store.framing(g.id).unwrap(), Framing::Off);
        assert_eq!(
            store.ticket(goal).unwrap().status(),
            TicketStatus::InProgress
        );
        assert_eq!(phase(&store, goal).unwrap(), Phase::None);
    }

    #[tokio::test]
    async fn many_rounds_until_the_answers_suffice() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        let config = cfg();
        // Quatre tours déjà faits : le chef de projet peut encore demander.
        for round in 1..=4 {
            let q = store
                .ask_questions(goal, round, &[format!("Question {round} ?")])
                .unwrap();
            store.answer_question(q[0].id, "oui").unwrap();
        }
        let more = json!({"decision": "ask", "reason": "x",
            "questions": ["Combien de niveaux ?"]})
        .to_string();
        let out = with_queue(&[&more], async |q| {
            frame(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(matches!(&out, FramingOutcome::Asked(q) if q[0].round == 5));
    }

    #[tokio::test]
    async fn in_free_wheel_the_requirements_come_without_any_question() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        store.set_free_wheel(true);
        let goal = framed_goal(&mut store);
        let reqs = json!({"requirements": [
            req("Le jeu doit avoir 3 niveaux", "3 niveaux disponibles", "v0.1")
        ]})
        .to_string();
        let out = with_queue(&[&reqs], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(&out, FramingOutcome::Written(_)), "{out:?}");
        assert!(store.questions(Some(goal)).unwrap().is_empty());
    }

    #[tokio::test]
    async fn framing_questions_stop_at_the_configured_limit() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        for round in 1..=4 {
            let q = store
                .ask_questions(goal, round, &[format!("Question {round} ?")])
                .unwrap();
            store.answer_question(q[0].id, "oui").unwrap();
        }
        // Une question de plus permise : les autres sont écartées.
        let mut config = cfg();
        config.max_framing_questions = Some(5);
        let more = json!({"decision": "ask", "reason": "x",
            "questions": ["Combien de niveaux ?", "Quelle musique ?", "Quelles couleurs ?"]})
        .to_string();
        let out = with_queue(&[&more], async |q| {
            frame(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(matches!(&out, FramingOutcome::Asked(q) if q.len() == 1));
        let last = store.questions(Some(goal)).unwrap().pop().unwrap();
        store.answer_question(last.id, "3").unwrap();

        // Plafond atteint : pas de nouveau tour, le chef de projet écrit.
        let reqs = json!({"requirements": [
            req("Le jeu doit avoir 3 niveaux", "3 niveaux disponibles", "v0.1")
        ]})
        .to_string();
        let out = with_queue(&[&reqs], async |q| {
            frame(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(
            matches!(&out, FramingOutcome::Written(ids) if ids.len() == 1),
            "{out:?}"
        );
        assert!(
            store
                .events(goal)
                .unwrap()
                .iter()
                .any(|e| e.note.contains("plafond du cadrage est atteint"))
        );
    }

    #[tokio::test]
    async fn a_game_goes_through_the_game_designer_before_requirements() {
        use crate::manager::{Step, next_step};
        use orchestratix_store::{DossierKind, DossierStatus};
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        store.set_game(goal, true).unwrap();
        let config = cfg();
        let q = store
            .ask_questions(goal, 1, &["Combien de vies ?".into()])
            .unwrap();
        store.answer_question(q[0].id, "3").unwrap();
        // Les réponses suffisent : la main passe au game designer, sans
        // exigence écrite.
        let ready = json!({"decision": "ready", "reason": "ok", "questions": []}).to_string();
        let out = with_queue(&[&ready], async |q| {
            frame(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(matches!(out, FramingOutcome::HandedToGameDesign));
        assert_eq!(store.framing(goal).unwrap(), Framing::GameDesign);
        assert!(store.ticket_requirements(goal).unwrap().is_empty());
        assert_eq!(phase(&store, goal).unwrap(), Phase::GameDesign);
        let none = Default::default();
        let next = |s: &Store| next_step(s, &none, &Default::default()).unwrap();
        assert_eq!(
            next(&store),
            Some(Step::Design(DossierKind::GameDesign, goal))
        );
        // Proposé, relu, puis attendu chez le chef d'orchestre : le chef de projet n'écrit rien.
        store
            .propose_dossier(
                DossierKind::GameDesign,
                goal,
                "hugo/cb",
                "# Game design",
                Some(3),
            )
            .unwrap();
        assert_eq!(
            next(&store),
            Some(Step::ReviewDossier(DossierKind::GameDesign, goal))
        );
        store
            .set_dossier_status(
                DossierKind::GameDesign,
                goal,
                DossierStatus::AwaitingConductor,
                None,
            )
            .unwrap();
        assert_eq!(next(&store), None);
        // Le chef d'orchestre valide : les exigences s'écrivent sans nouvelle question.
        store
            .set_dossier_status(DossierKind::GameDesign, goal, DossierStatus::Approved, None)
            .unwrap();
        assert_eq!(phase(&store, goal).unwrap(), Phase::WriteRequirements);
        assert_eq!(next(&store), Some(Step::Frame(goal)));
        let good = json!({"requirements": [
            req("La balle doit aller à 300 px/s", "vitesse mesurée de 300 px/s", "v0.1")
        ]})
        .to_string();
        let out = with_queue(&[&good], async |q| {
            frame(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(matches!(out, FramingOutcome::Written(ids) if ids.len() == 1));
        assert_eq!(store.framing(goal).unwrap(), Framing::Written);
    }

    #[tokio::test]
    async fn a_godot_repository_is_a_game() {
        let server = forge().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"full_name": "hugo/cb", "default_branch": "main", "empty": false}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/git/trees/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [{"path": "project.godot", "type": "blob", "size": 12, "sha": "s1"}],
                "truncated": false
            })))
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        let q = store.ask_questions(goal, 1, &["Vies ?".into()]).unwrap();
        store.answer_question(q[0].id, "3").unwrap();
        let ready = json!({"decision": "ready", "reason": "ok", "questions": []}).to_string();
        let out = with_queue(&[&ready], async |q| {
            frame(q, &client, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert!(matches!(out, FramingOutcome::HandedToGameDesign));
        assert!(store.is_game(goal).unwrap());
    }

    #[tokio::test]
    async fn ready_writes_requirements() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        let config = cfg();
        store
            .ask_questions(goal, 1, &["Combien de vies ?".into()])
            .unwrap();
        store.answer_question(QuestionId(1), "3").unwrap();
        let good = json!({"requirements": [
            req("Le jeu doit donner 3 vies", "3 vies au départ", "v0.1")
        ]})
        .to_string();
        let ready = json!({"decision": "ready", "reason": "ok", "questions": []}).to_string();
        let out = with_queue(&[&ready, &good], async |q| {
            frame(q, &client, &mut store, goal, &config).await
        })
        .await
        .unwrap();
        assert!(matches!(out, FramingOutcome::Written(ids) if ids.len() == 1));
    }

    #[test]
    fn project_manager_frames_but_never_waits_on_conductor() {
        use crate::manager::{Step, next_step};
        let mut store = Store::open_in_memory().unwrap();
        let goal = framed_goal(&mut store);
        let none = Default::default();
        assert_eq!(
            next_step(&store, &none, &none_repos()).unwrap(),
            Some(Step::Frame(goal))
        );
        store
            .ask_questions(goal, 1, &["Combien de vies ?".into()])
            .unwrap();
        // En attente du chef d'orchestre : rien pour le chef de projet, ni découpage direct.
        assert_eq!(next_step(&store, &none, &none_repos()).unwrap(), None);
        store.answer_question(QuestionId(1), "3").unwrap();
        assert_eq!(
            next_step(&store, &none, &none_repos()).unwrap(),
            Some(Step::Frame(goal))
        );
    }

    fn none_repos() -> std::collections::BTreeSet<String> {
        Default::default()
    }

    #[test]
    fn formal_check_rules() {
        let mut r = Requirement {
            id: RequirementId(1),
            repository: String::new(),
            statement: "Le jeu doit afficher le score".into(),
            capability: "score".into(),
            scenarios: vec![Scenario {
                name: "Score visible".into(),
                when: "une brique est cassée".into(),
                then: "visible en haut de l'écran".into(),
            }],
            priority: Moscow::Must,
            version: Some("v0.1".into()),
            origin: String::new(),
            status: RequirementStatus::Draft,
            review_note: None,
        };
        assert!(formal_check(&r).is_ok());
        r.version = Some("0.1".into());
        assert!(formal_check(&r).is_err());
        r.version = Some("v1.12".into());
        assert!(formal_check(&r).is_ok());
        r.scenarios[0].then = "affichage rapide".into();
        assert!(formal_check(&r).unwrap_err().contains("rapide"));
        r.scenarios[0].then = "en moins de 2 s".into();
        r.scenarios[0].when = " ".into();
        assert!(formal_check(&r).unwrap_err().contains("QUAND"));
        r.scenarios.clear();
        assert!(formal_check(&r).unwrap_err().contains("aucun scénario"));
        r.scenarios.push(Scenario {
            name: "n".into(),
            when: "w".into(),
            then: "t".into(),
        });
        r.statement = "Afficher le score en haut".into();
        assert!(formal_check(&r).is_err());
    }
}
