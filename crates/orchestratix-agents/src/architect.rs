//! Architecte logiciel : propose la solution technique d'un objectif cadré,
//! à partir des exigences et des versions écrites par le chef de projet.
//!
//! 0. **Questions** : avant d'écrire, l'architecte peut poser à Hugo autant
//!    de questions qu'il veut (choix techniques, plateforme, contraintes) ;
//!    elles s'affichent avec celles du chef de projet et il attend les
//!    réponses.
//! 1. **Dossier** : quand le chef de projet a rangé les exigences validées en
//!    tickets globaux, l'architecte écrit `docs/architecture.md` : vue
//!    d'ensemble, diagrammes de classes, de séquence et d'état (Mermaid,
//!    affiché par Forgejo), prévision de déploiement (mémoire, CPU, GPU,
//!    disque), décisions et traçabilité exigences → composants. Il le
//!    propose en pull request sur une branche à lui.
//! 2. **Relecture** : le chef de projet approuve ou demande des corrections ;
//!    après [`MAX_REFUSALS`] refus, la proposition suivante passe chez Hugo
//!    (qui tranche).
//! 3. **Validation d'Hugo** : il fusionne la PR pour valider, ou la ferme avec
//!    un commentaire pour la refuser (ou `orchestratix architecture
//!    valider/refuser`). C'est la seule attente voulue dans le flux : rien de
//!    l'objectif n'est découpé (tâches de dev, plan de vérification) avant.
//! 4. Le responsable dev et le chef testeur écrivent ensuite leurs tickets à
//!    partir du dossier validé.
//! 5. **Révision** : le dossier évolue avec le projet. Quand un ticket reste
//!    bloqué malgré les relances et redécoupages (remise à plat), ou qu'une
//!    vérification échoue [`REVISION_AFTER_FAILURES`] fois, le chef de projet
//!    demande une révision ([`request_revision`]) : l'architecte reprend son
//!    dossier avec le constat, qui repasse par le chef de projet et Hugo. Le
//!    travail déjà découpé continue ; les nouveaux découpages attendent.

use orchestratix_core::{
    ChatMessage, Engine, Requirement, RequirementId, RequirementStatus, Role, Ticket, TicketId,
    project_kinds,
};
use orchestratix_forgejo::{
    Commit, FileChange, ForgejoClient, ForgejoError, MergeRequest, MergeStyle, RepoRef,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Architecture, ArchitectureStatus, Framing, Question, Store, StoreError};
use serde::Deserialize;
use tracing::info;

use crate::manager::{ManagerConfig, ManagerError, cut, repo_of};
use crate::{llm, skills};

/// Chemin du dossier d'architecture dans le dépôt du projet.
pub const ARCHITECTURE_PATH: &str = "docs/architecture.md";

/// Refus du chef de projet après lesquels la proposition suivante passe
/// directement chez Hugo : rien ne tourne en rond.
pub const MAX_REFUSALS: u32 = 2;

/// Échecs d'une même vérification après lesquels le chef de projet demande
/// une révision de l'architecture.
pub const REVISION_AFTER_FAILURES: usize = 3;

/// Marque des commentaires d'Orchestratix sur la PR d'architecture : les
/// autres sont ceux d'Hugo.
const MARKER: &str = "<!-- orchestratix-architecture -->";

/// Sections obligatoires du dossier, dans l'ordre.
const SECTIONS: [&str; 7] = [
    "## Vue d'ensemble",
    "## Composants",
    "## Séquences",
    "## États",
    "## Prévision de déploiement",
    "## Décisions",
    "## Traçabilité",
];

/// Branche de la proposition d'architecture d'un objectif (sans « / » :
/// Forgejo lit mal les arborescences de ces branches).
pub fn branch_of(objective: TicketId) -> String {
    format!("orchestratix-architecture-{}", objective.0)
}

/// Objectif racine d'un ticket (lui-même s'il n'a pas de parent).
pub fn objective_of(store: &Store, id: TicketId) -> Result<Ticket, StoreError> {
    let mut t = store.ticket(id)?;
    while let Some(p) = t.parent {
        t = store.ticket(p)?;
    }
    Ok(t)
}

/// Vrai si l'objectif passe par l'architecte : objectif cadré (exigences
/// écrites par le chef de projet). Un objectif lancé `--sans-cadrage` est
/// découpé directement.
fn requires_architecture(store: &Store, objective: &Ticket) -> Result<bool, StoreError> {
    Ok(objective.goal
        && objective.parent.is_none()
        && store.framing(objective.id)? == Framing::Written)
}

/// Objectif dont l'architecture couvre un ticket : son objectif racine s'il
/// passe par l'architecte ; pour une anomalie (sans parent), l'objectif cadré
/// du même dépôt qui porte l'une de ses exigences.
fn covering_objective(store: &Store, id: TicketId) -> Result<Option<Ticket>, StoreError> {
    let root = objective_of(store, id)?;
    if requires_architecture(store, &root)? {
        return Ok(Some(root));
    }
    let ticket = store.ticket(id)?;
    let reqs = store.ticket_requirements(id)?;
    if reqs.is_empty() {
        return Ok(None);
    }
    for t in store.tickets()? {
        if t.repository == ticket.repository
            && requires_architecture(store, &t)?
            && store
                .ticket_requirements(t.id)?
                .iter()
                .any(|r| reqs.contains(r))
        {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

/// Le chef de projet demande une révision du dossier validé qui couvre un
/// ticket en difficulté. Renvoie l'objectif concerné, ou `None` si aucun
/// dossier validé ne le couvre (pas d'architecture, ou révision déjà en
/// cours).
pub fn request_revision(
    store: &mut Store,
    id: TicketId,
    reason: &str,
) -> Result<Option<TicketId>, StoreError> {
    let Some(objective) = covering_objective(store, id)? else {
        return Ok(None);
    };
    let approved = store
        .architecture(objective.id)?
        .is_some_and(|a| a.status == ArchitectureStatus::Approved);
    if !approved {
        return Ok(None);
    }
    let reason = reason.trim();
    store.set_architecture_status(
        objective.id,
        ArchitectureStatus::ToWrite,
        Some(&format!(
            "Révision demandée par le chef de projet après un blocage : {reason}"
        )),
    )?;
    store.add_note(
        objective.id,
        &format!("Chef de projet : révision de l'architecture demandée ({reason})"),
    )?;
    if id != objective.id {
        store.add_note(
            id,
            &format!(
                "Chef de projet : révision de l'architecture de l'objectif {} demandée",
                objective.id
            ),
        )?;
    }
    Ok(Some(objective.id))
}

/// Vrai si le découpage d'un ticket (ou de son objectif) peut commencer :
/// l'objectif ne passe pas par l'architecte, ou son dossier est validé.
pub fn cleared(store: &Store, id: TicketId) -> Result<bool, StoreError> {
    let objective = objective_of(store, id)?;
    if !requires_architecture(store, &objective)? {
        return Ok(true);
    }
    Ok(store
        .architecture(objective.id)?
        .is_some_and(|a| a.status == ArchitectureStatus::Approved))
}

/// Dossier validé de l'objectif d'un ticket, à donner aux responsables.
pub fn approved_text(store: &Store, id: TicketId) -> Result<Option<String>, StoreError> {
    let objective = objective_of(store, id)?;
    Ok(store
        .architecture(objective.id)?
        .filter(|a| a.status == ArchitectureStatus::Approved)
        .map(|a| a.content))
}

/// Objectifs dont l'architecte doit écrire (ou réécrire) le dossier : les
/// versions sont planifiées (tickets globaux créés) et le dossier manque ou
/// a été refusé.
pub fn objectives_to_design(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if !requires_architecture(store, &t)?
            || t.status().is_final()
            || store.children(t.id)?.is_empty()
        {
            continue;
        }
        let todo = match store.architecture(t.id)? {
            None => true,
            Some(a) => a.status == ArchitectureStatus::ToWrite,
        };
        // Questions sans réponse : l'architecte attend Hugo.
        if todo && !has_open_questions(store, t.id)? {
            out.push(t.id);
        }
    }
    Ok(out)
}

fn has_open_questions(store: &Store, objective: TicketId) -> Result<bool, StoreError> {
    Ok(store
        .questions(Some(objective))?
        .iter()
        .any(|q| q.answer.is_none()))
}

/// Objectifs dont l'architecte attend les réponses d'Hugo à ses questions.
pub fn questions_waiting(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for a in store.questions(None)? {
        if a.asked_by == Role::Architect && a.answer.is_none() && !out.contains(&a.ticket) {
            out.push(a.ticket);
        }
    }
    Ok(out)
}

/// Objectifs dont le dossier attend la relecture du chef de projet.
pub fn architectures_to_review(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    with_status(store, ArchitectureStatus::Proposed)
}

/// Objectifs dont le dossier attend la validation d'Hugo.
pub fn awaiting_hugo(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    with_status(store, ArchitectureStatus::AwaitingHugo)
}

fn with_status(store: &Store, status: ArchitectureStatus) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for a in store.architectures()? {
        if a.status == status && !store.ticket(a.objective)?.status().is_final() {
            out.push(a.objective);
        }
    }
    Ok(out)
}

/// Exigences validées d'un objectif.
fn baselined(store: &Store, objective: TicketId) -> Result<Vec<Requirement>, StoreError> {
    Ok(store
        .ticket_requirements(objective)?
        .into_iter()
        .map(|r| store.requirement(r))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|r| r.status == RequirementStatus::Baselined)
        .collect())
}

/// Exigences et tickets globaux de l'objectif, en Markdown, pour le modèle.
fn needs_prompt(store: &Store, objective: &Ticket) -> Result<String, StoreError> {
    let mut prompt = format!(
        "# Objectif {} : {}\n\n{}\n\n# Exigences validées par Hugo\n\n",
        objective.id, objective.title, objective.description
    );
    for r in baselined(store, objective.id)? {
        prompt.push_str(&format!(
            "- {} [{}, {}] {} (critère : {})\n",
            r.id,
            r.version.as_deref().unwrap_or("?"),
            r.priority,
            r.statement,
            r.criterion
        ));
    }
    prompt.push_str("\n# Versions et tickets globaux du chef de projet\n\n");
    for c in store.children(objective.id)? {
        let reqs: Vec<String> = store
            .ticket_requirements(c.id)?
            .iter()
            .map(ToString::to_string)
            .collect();
        prompt.push_str(&format!(
            "- {} {} ({}) : {}\n",
            c.id,
            c.title,
            reqs.join(", "),
            c.description
        ));
    }
    Ok(prompt)
}

/// Ce qu'a fait l'architecte.
#[derive(Debug, Clone)]
pub enum DesignOutcome {
    /// Questions posées à Hugo : le dossier attend ses réponses.
    Asked(Vec<Question>),
    /// Dossier proposé.
    Proposed(Architecture),
}

/// L'architecte pose ses questions à Hugo s'il en a, sinon écrit (ou
/// réécrit) le dossier d'un objectif et le propose en pull request.
pub async fn design<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<DesignOutcome, ManagerError> {
    if !objectives_to_design(store)?.contains(&id) {
        return Err(ManagerError::NotReady(format!(
            "l'objectif {id} n'attend pas de dossier d'architecture"
        )));
    }
    let objective = store.ticket(id)?;
    let repo = repo_of(&objective)?;
    let previous = store.architecture(id)?;
    let info = forge.repository(&repo).await?;
    let base = info.default_branch.clone();
    let branch = branch_of(id);
    let tree = if info.empty {
        Vec::new()
    } else {
        forge.tree(&repo, &base).await?
    };

    let mut prompt = needs_prompt(store, &objective)?;
    let questions = store.questions(Some(id))?;
    if !questions.is_empty() {
        prompt.push_str(&format!(
            "\n# Questions déjà posées et réponses d'Hugo\n\n{}",
            crate::framing::transcript(&questions)
        ));
    }
    match &previous {
        Some(a) if !a.content.is_empty() => {
            prompt.push_str(&format!(
                "\n# Ton dossier précédent\n\n{}\n\n# Remarques à prendre en compte\n\n{}\n",
                cut(&a.content, 12_000),
                a.note
            ));
        }
        _ => {
            if tree.iter().any(|f| f.path == ARCHITECTURE_PATH) {
                let current = forge.read_file(&repo, ARCHITECTURE_PATH, &base).await?;
                prompt.push_str(&format!(
                    "\n# Dossier d'architecture actuel du dépôt (à compléter pour cet objectif, \
garde ce qui reste valable)\n\n{}\n",
                    cut(&current, 12_000)
                ));
            }
        }
    }
    prompt.push_str("\n# Fichiers du dépôt\n\n");
    if tree.is_empty() {
        prompt.push_str("(dépôt vide)\n");
    }
    for f in tree.iter().take(200) {
        prompt.push_str(&format!("- {}\n", f.path));
    }

    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    if let Some(asked) = interview(
        queue, store, &objective, &prompt, &questions, &kinds, config,
    )
    .await?
    {
        crate::framing::publish_questions(forge, &repo, &objective, Role::Architect, &asked).await;
        return Ok(DesignOutcome::Asked(asked));
    }

    let reqs: Vec<RequirementId> = baselined(store, id)?.iter().map(|r| r.id).collect();
    info!(objective = %id, repo = %repo, "architecte : dossier d'architecture");
    let system = skills::system_with_skills(
        store,
        id,
        &config.skills,
        skills::Usage {
            role: Role::Architect,
            step: "architecture",
            kinds: &kinds,
            text: &skills::ticket_text(&objective),
        },
        design_system_prompt(),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: None,
            attempts: config.attempts,
            priority: objective.priority,
            ticket: id,
            role: None,
            web: config.web.for_role(Role::Architect),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| parse_architecture(raw, &reqs),
    )
    .await;
    let text = match answer {
        Ok(a) => a.value,
        Err(e) => {
            let e = ManagerError::from(e);
            store.add_note(
                id,
                &format!("Architecte : dossier d'architecture impossible ({e})"),
            )?;
            return Err(e);
        }
    };

    let number = if info.empty {
        // Pas encore de branche principale : le dossier la crée, sans PR ;
        // Hugo valide avec `orchestratix architecture valider`.
        forge
            .commit(
                &repo,
                &Commit {
                    branch: base.clone(),
                    new_branch: None,
                    message: "Dossier d'architecture proposé par l'architecte".into(),
                    changes: vec![FileChange::Create {
                        path: ARCHITECTURE_PATH.into(),
                        content: text.clone(),
                    }],
                },
            )
            .await?;
        None
    } else {
        let open = match previous.as_ref().and_then(|a| a.pull_request) {
            Some(n) => forge.pull_request(&repo, n).await?.open.then_some(n),
            None => None,
        };
        commit_on_branch(forge, &repo, &base, &branch, &text, open.is_some()).await?;
        Some(open_pull_request(forge, &repo, &objective, open, &branch, &base).await?)
    };
    let proposal = store.propose_architecture(id, &repo.to_string(), &text, number)?;
    store.add_note(
        id,
        &format!(
            "Architecte ({}) : dossier d'architecture proposé (proposition {}{})",
            config.model,
            proposal.proposals,
            number.map(|n| format!(", PR {n}")).unwrap_or_default()
        ),
    )?;
    Ok(DesignOutcome::Proposed(proposal))
}

/// Questions de l'architecte à Hugo avant d'écrire, sans limite de nombre
/// ni de tours. `None` quand il en sait assez.
async fn interview<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    objective: &Ticket,
    context: &str,
    asked: &[Question],
    kinds: &[&str],
    config: &ManagerConfig,
) -> Result<Option<Vec<Question>>, ManagerError> {
    let allowed: &[&str] = &["ask", "ready"];
    let system = skills::system_with_skills(
        store,
        objective.id,
        &config.skills,
        skills::Usage {
            role: Role::Architect,
            step: "questions-architecture",
            kinds,
            text: &skills::ticket_text(objective),
        },
        INTERVIEW_SYSTEM_PROMPT.to_string(),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens.min(2_048),
            schema: Some(&crate::framing::questions_schema(allowed)),
            attempts: config.attempts,
            priority: objective.priority,
            ticket: objective.id,
            role: Some(Role::Architect),
            web: config.web.for_role(Role::Architect),
        },
        vec![
            ChatMessage::system(system),
            ChatMessage::user(context.to_string()),
        ],
        |raw| crate::framing::parse_questions(raw, allowed, asked),
    )
    .await?;
    let Some(texts) = answer.value else {
        return Ok(None);
    };
    let round = asked.iter().map(|q| q.round).max().unwrap_or(0) + 1;
    let questions = store.ask_questions_as(Role::Architect, objective.id, round, &texts)?;
    store.add_note(
        objective.id,
        &format!(
            "Architecte ({}) : {} question(s) pour Hugo ({})",
            config.model,
            questions.len(),
            questions
                .iter()
                .map(|q| q.id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )?;
    Ok(Some(questions))
}

const INTERVIEW_SYSTEM_PROMPT: &str = "Tu es l'architecte logiciel d'une équipe de développement \
autonome. Avant d'écrire le dossier d'architecture, tu peux poser à Hugo, le directeur, toutes \
les questions dont tu as besoin : contraintes techniques, plateforme et machine visées, \
performances attendues, choix à trancher entre deux solutions. Les exigences et les réponses \
déjà données sont fournies.

Réponds uniquement avec un objet JSON {\"decision\": \"ask\" ou \"ready\", \"reason\": \"…\", \
\"questions\": [\"…\"]}.
- \"ask\" : autant de questions courtes qu'il en faut, une idée par question, chacune terminée \
par « ? », avec la réponse que tu proposes par défaut quand c'est possible.
- \"ready\" avec une liste vide : tu en sais assez pour écrire le dossier. Ne demande pas ce que \
les exigences ou les réponses disent déjà.
- Tout est écrit en français.";

/// Pose le dossier sur la branche de l'architecte. Sans PR ouverte
/// (première proposition, ou révision après fusion ou refus), la branche
/// repart de la branche principale : une ancienne branche est supprimée.
async fn commit_on_branch(
    forge: &ForgejoClient,
    repo: &RepoRef,
    base: &str,
    branch: &str,
    text: &str,
    reuse: bool,
) -> Result<(), ForgejoError> {
    let mut exists = forge.branch_exists(repo, branch).await?;
    if exists && !reuse {
        forge.delete_branch(repo, branch).await?;
        exists = false;
    }
    let from = if exists { branch } else { base };
    let sha = forge
        .tree(repo, from)
        .await?
        .into_iter()
        .find(|f| f.path == ARCHITECTURE_PATH)
        .map(|f| f.sha);
    let change = match sha {
        Some(sha) => FileChange::Update {
            path: ARCHITECTURE_PATH.into(),
            content: text.to_string(),
            sha,
        },
        None => FileChange::Create {
            path: ARCHITECTURE_PATH.into(),
            content: text.to_string(),
        },
    };
    forge
        .commit(
            repo,
            &Commit {
                branch: from.to_string(),
                new_branch: (!exists).then(|| branch.to_string()),
                message: "Dossier d'architecture proposé par l'architecte".into(),
                changes: vec![change],
            },
        )
        .await?;
    Ok(())
}

/// PR de la proposition : la précédente si elle est encore ouverte (le
/// nouveau commit la met à jour), sinon une nouvelle.
async fn open_pull_request(
    forge: &ForgejoClient,
    repo: &RepoRef,
    objective: &Ticket,
    open: Option<u64>,
    branch: &str,
    base: &str,
) -> Result<u64, ForgejoError> {
    if let Some(n) = open {
        forge
            .comment(
                repo,
                n,
                &format!(
                    "{MARKER}\nArchitecte : dossier réécrit avec les remarques reçues, à relire."
                ),
            )
            .await?;
        return Ok(n);
    }
    let body = format!(
        "{MARKER}\nDossier d'architecture de l'objectif {} ({}), écrit par l'agent architecte.\n\n\
Le chef de projet le relit d'abord. Ensuite, **Hugo** :\n\
- **fusionne** cette PR pour valider l'architecture : le découpage en tâches et le plan de \
vérification commencent ;\n\
- ou la **ferme** avec un commentaire qui dit ce qui ne va pas : l'architecte la réécrit.",
        objective.id, objective.title
    );
    let pr = forge
        .create_pull_request(
            repo,
            &format!("Architecture : {}", objective.title),
            &body,
            branch,
            base,
        )
        .await?;
    Ok(pr.number)
}

/// Vérifie la forme du dossier, sans modèle.
pub fn parse_architecture(raw: &str, requirements: &[RequirementId]) -> Result<String, String> {
    let mut text = raw.trim();
    // Un modèle entoure parfois le document d'un bloc de code.
    if let Some(inner) = text
        .strip_prefix("```markdown")
        .or_else(|| text.strip_prefix("```md"))
        && let Some(inner) = inner.trim_end().strip_suffix("```")
    {
        text = inner.trim();
    }
    if !text.starts_with("# Architecture") {
        return Err("le document doit commencer par « # Architecture »".into());
    }
    let lines = text.lines().count();
    if lines > 400 || text.len() > 24_000 {
        return Err(format!(
            "dossier trop long ({lines} lignes) : 300 lignes au plus, reste à l'essentiel"
        ));
    }
    if !text.matches("```").count().is_multiple_of(2) {
        return Err("un bloc de code n'est pas fermé (```)".into());
    }
    let mut missing = Vec::new();
    for s in SECTIONS {
        if section(text, s).is_none() {
            missing.push(s);
        }
    }
    if !missing.is_empty() {
        return Err(format!("sections manquantes : {}", missing.join(", ")));
    }
    for (s, diagram) in [
        ("## Composants", "classDiagram"),
        ("## Séquences", "sequenceDiagram"),
        ("## États", "stateDiagram"),
    ] {
        let body = section(text, s).unwrap_or_default();
        if !body.contains("```mermaid") || !body.contains(diagram) {
            return Err(format!(
                "la section « {s} » doit contenir un bloc ```mermaid avec un {diagram}"
            ));
        }
    }
    let deployment = section(text, "## Prévision de déploiement")
        .unwrap_or_default()
        .to_lowercase();
    for word in ["mémoire", "cpu", "disque"] {
        if !deployment.contains(word) {
            return Err(format!(
                "la prévision de déploiement doit chiffrer : mémoire, CPU, disque (manque « {word} »)"
            ));
        }
    }
    let traced = section(text, "## Traçabilité").unwrap_or_default();
    let untraced: Vec<String> = requirements
        .iter()
        .map(ToString::to_string)
        .filter(|id| !traced.contains(id.as_str()))
        .collect();
    if !untraced.is_empty() {
        return Err(format!(
            "exigences absentes de la traçabilité : {}",
            untraced.join(", ")
        ));
    }
    Ok(format!("{text}\n"))
}

/// Contenu d'une section `## …` (jusqu'à la suivante), si elle existe.
fn section<'a>(text: &'a str, heading: &str) -> Option<&'a str> {
    let start = text
        .lines()
        .scan(0usize, |pos, line| {
            let at = *pos;
            *pos += line.len() + 1;
            Some((at, line))
        })
        .find(|(_, line)| line.trim_end().starts_with(heading))
        .map(|(at, line)| at + line.len())?;
    let rest = text.get(start..)?;
    let end = rest
        .match_indices("\n## ")
        .next()
        .map_or(rest.len(), |(i, _)| i);
    Some(&rest[..end])
}

fn design_system_prompt() -> String {
    format!(
        "Tu es l'architecte logiciel d'une équipe de développement autonome. Le chef de projet te \
donne les exigences validées par Hugo, le directeur, et les versions prévues. Tu proposes une \
solution simple qui y répond : c'est à partir de ton dossier que le responsable dev écrira les \
tâches des développeurs et que le chef testeur écrira le plan de vérification.

Réponds uniquement avec un document Markdown en français, de 300 lignes au plus, qui commence \
par « # Architecture » et contient ces sections, dans cet ordre :
{}
- Vue d'ensemble : le principe de la solution en quelques phrases.
- Composants : un diagramme de classes UML dans un bloc ```mermaid (classDiagram), puis le rôle \
de chaque composant en une ligne et le fichier où il vit.
- Séquences : au moins un diagramme de séquence ```mermaid (sequenceDiagram) pour le scénario \
principal.
- États : au moins un diagramme d'état ```mermaid (stateDiagram-v2) pour le cycle de vie \
principal.
- Prévision de déploiement : un tableau qui chiffre la consommation prévue en mémoire, CPU, \
GPU et disque (avec l'unité), la cible visée (par exemple les images par seconde), et les \
hypothèses de calcul.
- Décisions : chaque choix technique et sa raison, en une ligne.
- Traçabilité : un tableau exigence → composants, qui cite chaque exigence (EXG-…) donnée.

Reste à ce qu'il faut pour les versions prévues, sans rien inventer au-delà des exigences. \
Syntaxe Mermaid simple et valide (pas de parenthèses ni d'accents dans les identifiants).",
        SECTIONS.join("\n")
    )
}

// --- Relecture du chef de projet -----------------------------------------

const REVIEW_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "decision": {"type": "string", "enum": ["approve", "changes"]},
    "reason": {"type": "string"},
    "remarks": {"type": "array", "items": {"type": "string"}}
  },
  "required": ["decision", "reason", "remarks"]
}"#;

#[derive(Debug, Deserialize)]
struct ReviewAnswer {
    decision: String,
    reason: String,
    #[serde(default)]
    remarks: Vec<String>,
}

fn parse_review(raw: &str) -> Result<(bool, String), String> {
    let r: ReviewAnswer =
        serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    let note = if r.remarks.is_empty() {
        r.reason.trim().to_string()
    } else {
        format!(
            "{}\n{}",
            r.reason.trim(),
            r.remarks
                .iter()
                .map(|m| format!("- {}", m.trim()))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    match r.decision.as_str() {
        "approve" => Ok((true, note)),
        "changes" if r.remarks.is_empty() => {
            Err("decision « changes » sans remarques : dis ce qu'il faut corriger".into())
        }
        "changes" => Ok((false, note)),
        other => Err(format!(
            "decision « {other} » inconnue : approve ou changes"
        )),
    }
}

const REVIEW_SYSTEM_PROMPT: &str = "Tu es chef de projet. L'architecte te propose le dossier \
d'architecture d'un objectif ; tu vérifies qu'il répond aux exigences validées par Hugo avant \
qu'Hugo ne le valide à son tour.

Vérifie : chaque exigence est servie par un composant ; la solution est assez simple pour les \
versions prévues ; les diagrammes sont cohérents entre eux ; la prévision de déploiement est \
chiffrée et réaliste.

Réponds uniquement avec un objet JSON {\"decision\": \"approve\" ou \"changes\", \"reason\": \
\"…\", \"remarks\": [\"…\"]}. Avec « changes », chaque remarque dit précisément quoi corriger. \
N'exige pas la perfection : refuse seulement pour un vrai manque.";

/// Ce qu'a décidé le chef de projet sur le dossier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// Approuvé : il attend Hugo.
    Approved,
    /// Passé chez Hugo sans relecture, après trop de refus.
    ForwardedToHugo,
    /// Corrections demandées à l'architecte.
    ChangesRequested(String),
}

/// Le chef de projet relit le dossier proposé.
pub async fn review<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<ReviewOutcome, ManagerError> {
    let Some(proposal) = store
        .architecture(id)?
        .filter(|a| a.status == ArchitectureStatus::Proposed)
    else {
        return Err(ManagerError::NotReady(format!(
            "aucun dossier d'architecture à relire pour l'objectif {id}"
        )));
    };
    let objective = store.ticket(id)?;
    let repo = repo_of(&objective)?;
    let (outcome, note) = if proposal.refusals >= MAX_REFUSALS {
        (
            ReviewOutcome::ForwardedToHugo,
            format!(
                "Chef de projet : après {} refus, je transmets cette proposition à Hugo, qui tranchera.",
                proposal.refusals
            ),
        )
    } else {
        let prompt = format!(
            "{}\n# Dossier proposé par l'architecte\n\n{}",
            needs_prompt(store, &objective)?,
            proposal.content
        );
        // Le type de projet se lit dans le dossier (chemins des fichiers).
        let kinds = project_kinds(proposal.content.split_whitespace());
        let system = skills::system_with_skills(
            store,
            id,
            &config.skills,
            skills::Usage {
                role: Role::ProjectManager,
                step: "revue-architecture",
                kinds: &kinds,
                text: &skills::ticket_text(&objective),
            },
            REVIEW_SYSTEM_PROMPT.to_string(),
        )?;
        let answer = llm::ask(
            queue,
            store,
            llm::Ask {
                model: &config.model,
                temperature: config.temperature,
                context_tokens: config.context_tokens,
                max_tokens: config.max_answer_tokens.min(2_048),
                schema: Some(REVIEW_SCHEMA),
                attempts: config.attempts,
                priority: objective.priority,
                ticket: id,
                role: Some(Role::ProjectManager),
                web: config.web.for_role(Role::ProjectManager),
            },
            vec![ChatMessage::system(system), ChatMessage::user(prompt)],
            parse_review,
        )
        .await?;
        let (approved, text) = answer.value;
        if approved {
            (
                ReviewOutcome::Approved,
                format!(
                    "Chef de projet ({}) : architecture approuvée. {text}",
                    config.model
                ),
            )
        } else {
            (
                ReviewOutcome::ChangesRequested(text.clone()),
                format!(
                    "Chef de projet ({}) : corrections demandées à l'architecte.\n{text}",
                    config.model
                ),
            )
        }
    };
    let waiting_hugo = !matches!(outcome, ReviewOutcome::ChangesRequested(_));
    if waiting_hugo {
        store.set_architecture_status(id, ArchitectureStatus::AwaitingHugo, None)?;
    } else if let ReviewOutcome::ChangesRequested(text) = &outcome {
        store.set_architecture_status(
            id,
            ArchitectureStatus::ToWrite,
            Some(&format!("Chef de projet : {text}")),
        )?;
    }
    store.add_note(id, &note)?;
    if let Some(n) = proposal.pull_request {
        let mut body = format!("{MARKER}\n{note}");
        if waiting_hugo {
            body.push_str(
                "\n\n**Hugo** : fusionnez cette PR pour valider l'architecture, ou fermez-la \
avec un commentaire qui explique ce qui ne va pas.",
            );
        }
        forge.comment(&repo, n, &body).await?;
    }
    Ok(outcome)
}

// --- Décision d'Hugo ------------------------------------------------------

/// Décision d'Hugo lue dans Forgejo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HugoDecision {
    /// PR fusionnée : architecture validée.
    Approved(TicketId),
    /// PR fermée sans fusion : à réécrire, avec son commentaire.
    Rejected(TicketId, String),
}

/// Lit dans Forgejo les décisions d'Hugo sur les PR d'architecture d'un
/// dépôt : fusionnée = validée, fermée = refusée (son dernier commentaire
/// donne le motif).
pub async fn import_decisions(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
) -> Result<Vec<HugoDecision>, crate::framing::ImportError> {
    let Some(repo) = RepoRef::parse(repository) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for a in store.architectures()? {
        if a.repository != repository
            || !matches!(
                a.status,
                ArchitectureStatus::Proposed | ArchitectureStatus::AwaitingHugo
            )
        {
            continue;
        }
        let Some(n) = a.pull_request else { continue };
        let pr = forge.pull_request(&repo, n).await?;
        if pr.merged {
            store.set_architecture_status(a.objective, ArchitectureStatus::Approved, None)?;
            store.add_note(
                a.objective,
                &format!("Hugo a validé l'architecture (PR {n} fusionnée)"),
            )?;
            out.push(HugoDecision::Approved(a.objective));
        } else if !pr.open {
            let reason = forge
                .comments(&repo, n)
                .await?
                .into_iter()
                .rev()
                .find(|c| !c.contains(MARKER) && !c.trim().is_empty())
                .unwrap_or_else(|| {
                    "PR fermée sans commentaire : propose une autre solution".into()
                });
            reject_with(store, a.objective, &reason)?;
            out.push(HugoDecision::Rejected(a.objective, reason));
        }
    }
    Ok(out)
}

fn reject_with(store: &mut Store, id: TicketId, reason: &str) -> Result<(), StoreError> {
    store.set_architecture_status(
        id,
        ArchitectureStatus::ToWrite,
        Some(&format!("Hugo : {}", reason.trim())),
    )?;
    store.add_note(
        id,
        &format!("Hugo a refusé l'architecture : {}", reason.trim()),
    )?;
    Ok(())
}

/// Dossier à décider par Hugo (proposé ou approuvé par le chef de projet).
fn pending_for_hugo(store: &Store, id: TicketId) -> Result<Architecture, ManagerError> {
    store
        .architecture(id)?
        .filter(|a| {
            matches!(
                a.status,
                ArchitectureStatus::Proposed | ArchitectureStatus::AwaitingHugo
            )
        })
        .ok_or_else(|| {
            ManagerError::NotReady(format!(
                "aucun dossier d'architecture en attente de décision pour l'objectif {id}"
            ))
        })
}

/// Hugo valide le dossier (`orchestratix architecture valider`) : la PR est
/// fusionnée avec le compte `forge` (celui de l'intégrateur).
pub async fn approve(
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
) -> Result<(), ManagerError> {
    let a = pending_for_hugo(store, id)?;
    if let Some(n) = a.pull_request {
        let repo = RepoRef::parse(&a.repository)
            .ok_or_else(|| ManagerError::NotReady(format!("dépôt « {} »", a.repository)))?;
        let pr = forge.pull_request(&repo, n).await?;
        if pr.open {
            forge
                .merge_pull_request(
                    &repo,
                    n,
                    &MergeRequest {
                        style: MergeStyle::Squash,
                        title: &format!("Architecture de l'objectif {id} validée par Hugo"),
                        message: "",
                        head_sha: &pr.head_sha,
                        delete_branch: true,
                    },
                )
                .await?;
        } else if !pr.merged {
            return Err(ManagerError::NotReady(format!(
                "la PR {n} a été fermée : l'architecte doit d'abord la réécrire"
            )));
        }
    }
    store.set_architecture_status(id, ArchitectureStatus::Approved, None)?;
    store.add_note(id, "Hugo a validé l'architecture")?;
    Ok(())
}

/// Hugo refuse le dossier (`orchestratix architecture refuser`) : la PR est
/// fermée avec son motif, l'architecte le réécrit.
pub async fn reject(
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    reason: &str,
) -> Result<(), ManagerError> {
    let a = pending_for_hugo(store, id)?;
    if let Some(n) = a.pull_request
        && let Some(repo) = RepoRef::parse(&a.repository)
        && forge.pull_request(&repo, n).await?.open
    {
        forge
            .close_pull_request(
                &repo,
                n,
                &format!("{MARKER}\nRefusée par Hugo : {}", reason.trim()),
            )
            .await?;
    }
    reject_with(store, id, reason)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use orchestratix_core::{Priority, TicketStatus};
    use orchestratix_store::{NewRequirement, NewTicket};
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Objectif cadré, deux exigences validées, un ticket global v0.1.
    fn objective(store: &mut Store) -> (TicketId, TicketId) {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_framing(goal, Framing::Written).unwrap();
        let mut reqs = Vec::new();
        for s in ["Le jeu doit donner 3 vies", "La raquette doit bouger"] {
            let r = store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: s.into(),
                    criterion: "mesurable".into(),
                    version: Some("v0.1".into()),
                    ..Default::default()
                })
                .unwrap();
            store
                .set_requirement_status(r.id, RequirementStatus::Reviewed, None)
                .unwrap();
            store
                .set_requirement_status(r.id, RequirementStatus::Baselined, None)
                .unwrap();
            reqs.push(r.id);
        }
        store.link_ticket_requirements(goal, &reqs).unwrap();
        let mut g = store
            .create_ticket(NewTicket {
                title: "[v0.1] Règles".into(),
                description: "Vies et raquette".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(goal),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        store.link_ticket_requirements(g.id, &reqs).unwrap();
        store.transition(&mut g, TicketStatus::Planned, "").unwrap();
        (goal, g.id)
    }

    pub(crate) const DOSSIER: &str = "# Architecture

## Vue d'ensemble
Une scène principale.

## Composants
```mermaid
classDiagram
  class Jeu
  class Raquette
  Jeu --> Raquette
```

## Séquences
```mermaid
sequenceDiagram
  Joueur->>Raquette: fleche
```

## États
```mermaid
stateDiagram-v2
  [*] --> EnJeu
  EnJeu --> Perdu
```

## Prévision de déploiement
| Ressource | Prévision |
|---|---|
| Mémoire | 150 Mo |
| CPU | 5 % d'un cœur |
| GPU | 64 Mo |
| Disque | 40 Mo |

## Décisions
- GDScript seul.

## Traçabilité
| Exigence | Composants |
|---|---|
| EXG-001 | Jeu |
| EXG-002 | Raquette |
";

    const READY: &str = r#"{"decision": "ready", "reason": "ok", "questions": []}"#;

    #[tokio::test]
    async fn architect_asks_hugo_first_and_waits_for_answers() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        let ask = json!({"decision": "ask", "reason": "plateforme",
            "questions": ["Résolution 1280×720, ça te va ?", "Jouable à la souris ?",
                          "Sauvegarde du score ?", "Linux seulement ?", "60 images/s ?",
                          "Sons ?"]})
        .to_string();
        let out = with_queue(&[&ask], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        // Six questions d'un coup : pas de limite.
        let DesignOutcome::Asked(asked) = out else {
            panic!("{out:?}")
        };
        assert_eq!(asked.len(), 6);
        assert!(asked.iter().all(|q| q.asked_by == Role::Architect));
        // Il attend les réponses d'Hugo.
        assert!(objectives_to_design(&store).unwrap().is_empty());
        assert_eq!(questions_waiting(&store).unwrap(), [goal]);
        for q in &asked {
            store.answer_question(q.id, "oui").unwrap();
        }
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
        assert!(questions_waiting(&store).unwrap().is_empty());
    }

    fn reqs() -> Vec<RequirementId> {
        vec!["EXG-001".parse().unwrap(), "EXG-002".parse().unwrap()]
    }

    #[test]
    fn format_is_checked_without_model() {
        assert!(parse_architecture(DOSSIER, &reqs()).is_ok());
        let fenced = format!("```markdown\n{DOSSIER}\n```");
        assert!(parse_architecture(&fenced, &reqs()).is_ok());
        assert!(parse_architecture("Voici le dossier", &reqs()).is_err());
        let no_states = DOSSIER.replace("stateDiagram-v2", "flowchart");
        assert!(
            parse_architecture(&no_states, &reqs())
                .unwrap_err()
                .contains("stateDiagram")
        );
        let no_cpu = DOSSIER.replace("| CPU |", "| Processeur |");
        assert!(
            parse_architecture(&no_cpu, &reqs())
                .unwrap_err()
                .contains("cpu")
        );
        let untraced = DOSSIER.replace("| EXG-002 | Raquette |", "");
        assert!(
            parse_architecture(&untraced, &reqs())
                .unwrap_err()
                .contains("EXG-002")
        );
        let no_decisions = DOSSIER.replace("## Décisions", "## Divers");
        assert!(
            parse_architecture(&no_decisions, &reqs())
                .unwrap_err()
                .contains("## Décisions")
        );
    }

    #[test]
    fn nothing_is_split_before_hugo_validates() {
        use crate::manager::{Step, next_step};
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        let none = Default::default();
        let next = |s: &Store| next_step(s, &none, &Default::default()).unwrap();
        assert!(!cleared(&store, global).unwrap());
        assert_eq!(next(&store), Some(Step::Design(goal)));
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        assert_eq!(next(&store), Some(Step::ReviewArchitecture(goal)));
        store
            .set_architecture_status(goal, ArchitectureStatus::AwaitingHugo, None)
            .unwrap();
        // Hugo n'a pas encore décidé : ni découpage, ni plan de vérification.
        assert_eq!(next(&store), None);
        assert_eq!(awaiting_hugo(&store).unwrap(), [goal]);
        store
            .set_architecture_status(goal, ArchitectureStatus::Approved, None)
            .unwrap();
        assert!(cleared(&store, global).unwrap());
        assert_eq!(next(&store), Some(Step::PlanVerification(goal)));
        assert_eq!(
            approved_text(&store, global).unwrap().as_deref(),
            Some(DOSSIER)
        );
    }

    #[test]
    fn unframed_goals_skip_the_architect() {
        let mut store = Store::open_in_memory().unwrap();
        let goal =
            crate::manager::create_goal(&mut store, "Vite", "hugo/cb", Priority::Normal).unwrap();
        assert!(cleared(&store, goal).unwrap());
        assert!(objectives_to_design(&store).unwrap().is_empty());
    }

    async fn forge() -> MockServer {
        let server = MockServer::start().await;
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
        server
    }

    #[tokio::test]
    async fn architect_proposes_in_a_pull_request() {
        let server = forge().await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-architecture-1",
            ))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "absente"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({
                "branch": "main",
                "new_branch": "orchestratix-architecture-1",
                "files": [{"operation": "create", "path": "docs/architecture.md"}]
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "a1"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/pulls"))
            .and(body_partial_json(json!({
                "head": "orchestratix-architecture-1", "base": "main"
            })))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"number": 9, "html_url": "http://f/pr/9"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        // Premier essai sans diagramme d'état, puis le bon dossier.
        let bad = DOSSIER.replace("stateDiagram-v2", "flowchart");
        let out = with_queue(&[READY, &bad, DOSSIER], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        let DesignOutcome::Proposed(a) = out else {
            panic!("{out:?}")
        };
        assert_eq!(a.status, ArchitectureStatus::Proposed);
        assert_eq!(a.pull_request, Some(9));
        assert_eq!(a.content, DOSSIER);
    }

    async fn pr_server(state: &str, merged: bool, comments: serde_json::Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 5, "html_url": "http://f/pr/5", "state": state, "merged": merged,
                "mergeable": true,
                "head": {"ref": "orchestratix-architecture-1", "sha": "h1"},
                "base": {"ref": "main", "sha": "b1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/issues/5/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues/5/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;
        server
    }

    #[test]
    fn a_blocked_ticket_requests_a_revision() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        // Pas encore de dossier validé : rien à réviser.
        assert_eq!(request_revision(&mut store, global, "x").unwrap(), None);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_architecture_status(goal, ArchitectureStatus::Approved, None)
            .unwrap();
        let task = store
            .create_ticket(NewTicket {
                title: "Raquette".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(global),
                ..Default::default()
            })
            .unwrap()
            .id;
        assert_eq!(
            request_revision(&mut store, task, "la raquette sort de l'écran").unwrap(),
            Some(goal)
        );
        let a = store.architecture(goal).unwrap().unwrap();
        assert_eq!(a.status, ArchitectureStatus::ToWrite);
        assert!(a.note.contains("la raquette sort de l'écran"));
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
        assert!(!cleared(&store, global).unwrap());
        // Déjà en révision : pas de seconde demande.
        assert_eq!(request_revision(&mut store, task, "y").unwrap(), None);
    }

    #[test]
    fn an_anomaly_finds_its_objective_by_requirement() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, None)
            .unwrap();
        store
            .set_architecture_status(goal, ArchitectureStatus::Approved, None)
            .unwrap();
        let anomaly = store
            .create_ticket(NewTicket {
                title: "[TST-001] Vies : non conforme".into(),
                repository: Some("hugo/cb".into()),
                anomaly: true,
                ..Default::default()
            })
            .unwrap()
            .id;
        store
            .link_ticket_requirements(anomaly, &["EXG-002".parse().unwrap()])
            .unwrap();
        assert_eq!(
            request_revision(&mut store, anomaly, "échec").unwrap(),
            Some(goal)
        );
    }

    #[tokio::test]
    async fn a_revision_starts_a_fresh_branch_and_pull_request() {
        let server = forge().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 5, "html_url": "http://f/pr/5", "state": "closed", "merged": true,
                "mergeable": false,
                "head": {"ref": "orchestratix-architecture-1", "sha": "h1"},
                "base": {"ref": "main", "sha": "b1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-architecture-1",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "orchestratix-architecture-1", "commit": {"id": "h1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-architecture-1",
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({
                "branch": "main", "new_branch": "orchestratix-architecture-1"
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "a2"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/pulls"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"number": 12, "html_url": "http://f/pr/12"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_architecture_status(goal, ArchitectureStatus::Approved, None)
            .unwrap();
        request_revision(&mut store, global, "blocage").unwrap();
        let out = with_queue(&[READY, DOSSIER], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        let DesignOutcome::Proposed(a) = out else {
            panic!("{out:?}")
        };
        assert_eq!(a.pull_request, Some(12));
        assert_eq!(a.status, ArchitectureStatus::Proposed);
        assert_eq!(a.proposals, 2);
    }

    #[tokio::test]
    async fn project_manager_reviews_then_forwards_to_hugo() {
        let server = pr_server("open", false, json!([])).await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        let changes = json!({"decision": "changes", "reason": "Incomplet",
            "remarks": ["Ajoute la balle"]})
        .to_string();
        let out = with_queue(&[&changes], async |q| {
            review(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        assert!(matches!(out, ReviewOutcome::ChangesRequested(_)));
        let a = store.architecture(goal).unwrap().unwrap();
        assert_eq!(a.status, ArchitectureStatus::ToWrite);
        assert!(a.note.contains("Ajoute la balle"));
        // Deux refus : la proposition suivante passe chez Hugo sans modèle.
        for _ in 0..MAX_REFUSALS - 1 {
            store
                .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
                .unwrap();
            store
                .set_architecture_status(goal, ArchitectureStatus::ToWrite, Some("non"))
                .unwrap();
        }
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        let out = with_queue(&[], async |q| {
            review(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        assert_eq!(out, ReviewOutcome::ForwardedToHugo);
        assert_eq!(awaiting_hugo(&store).unwrap(), [goal]);
    }

    #[tokio::test]
    async fn approval_by_the_project_manager_waits_for_hugo() {
        let server = pr_server("open", false, json!([])).await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        let ok = json!({"decision": "approve", "reason": "Complet", "remarks": []}).to_string();
        let out = with_queue(&[&ok], async |q| {
            review(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        assert_eq!(out, ReviewOutcome::Approved);
        assert!(!cleared(&store, goal).unwrap());
    }

    #[tokio::test]
    async fn hugo_merges_to_validate() {
        let server = pr_server("closed", true, json!([])).await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_architecture_status(goal, ArchitectureStatus::AwaitingHugo, None)
            .unwrap();
        let got = import_decisions(&client, &mut store, "hugo/cb")
            .await
            .unwrap();
        assert_eq!(got, [HugoDecision::Approved(goal)]);
        assert!(cleared(&store, global).unwrap());
    }

    #[tokio::test]
    async fn hugo_closes_with_a_comment_to_reject() {
        let server = pr_server(
            "closed",
            false,
            json!([
                {"body": format!("{MARKER}\nChef de projet : approuvée")},
                {"body": "Trop compliqué, une seule scène suffit"}
            ]),
        )
        .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_architecture_status(goal, ArchitectureStatus::AwaitingHugo, None)
            .unwrap();
        let got = import_decisions(&client, &mut store, "hugo/cb")
            .await
            .unwrap();
        assert!(
            matches!(&got[..], [HugoDecision::Rejected(g, r)] if *g == goal && r.contains("une seule scène"))
        );
        let a = store.architecture(goal).unwrap().unwrap();
        assert_eq!(a.status, ArchitectureStatus::ToWrite);
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
    }

    #[tokio::test]
    async fn hugo_validates_from_the_command_line() {
        let server = pr_server("open", false, json!([])).await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5/merge"))
            .and(body_partial_json(
                json!({"Do": "squash", "head_commit_id": "h1"}),
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_architecture(goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_architecture_status(goal, ArchitectureStatus::AwaitingHugo, None)
            .unwrap();
        approve(&client, &mut store, goal).await.unwrap();
        assert!(cleared(&store, goal).unwrap());
        assert!(approve(&client, &mut store, goal).await.is_err());
    }
}
