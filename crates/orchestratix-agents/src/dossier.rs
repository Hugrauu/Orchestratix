//! Dossiers à validation : un agent auteur écrit un document pour un
//! objectif (l'architecte son dossier d'architecture, …), le propose en pull
//! request, le chef de projet le relit, puis le chef d'orchestre le valide.
//!
//! 1. **Questions** : avant d'écrire, l'auteur peut poser au chef d'orchestre autant de
//!    questions qu'il veut ; il attend les réponses.
//! 2. **Proposition** : le document part sur une branche de l'auteur, en PR
//!    (ou directement sur la branche principale d'un dépôt vide).
//! 3. **Relecture** : le chef de projet approuve ou demande des corrections ;
//!    après [`MAX_REFUSALS`] refus, la proposition suivante passe chez le chef d'orchestre.
//! 4. **Validation du chef d'orchestre** : il fusionne la PR pour valider, ou la ferme
//!    avec un commentaire pour refuser (ou par la ligne de commande). C'est
//!    une attente voulue : la suite de l'objectif attend sa décision.
//!
//! Ce qui change d'un dossier à l'autre (auteur, chemin, consignes) est
//! décrit par un [`DossierSpec`].

use orchestratix_core::{ChatMessage, Engine, Role, Ticket, TicketId};
use orchestratix_forgejo::{
    Commit, FileChange, ForgejoClient, ForgejoError, MergeRequest, MergeStyle, RepoRef, Repository,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Dossier, DossierKind, DossierStatus, Question, Store, StoreError};
use serde::Deserialize;

use crate::manager::{ManagerConfig, ManagerError, repo_of};
use crate::{llm, skills};

/// Refus du chef de projet après lesquels la proposition suivante passe
/// directement chez le chef d'orchestre : rien ne tourne en rond.
pub const MAX_REFUSALS: u32 = 2;

/// Ce qui distingue une sorte de dossier.
#[derive(Debug)]
pub struct DossierSpec {
    /// Sorte de dossier en base.
    pub kind: DossierKind,
    /// Poste de l'auteur.
    pub author: Role,
    /// Auteur dans les notes du journal, par exemple « Architecte ».
    pub author_label: &'static str,
    /// Auteur avec son article, par exemple « l'architecte ».
    pub author_name: &'static str,
    /// Chemin du document dans le dépôt du projet.
    pub path: &'static str,
    /// Début du nom de la branche de l'auteur (suivi du numéro d'objectif,
    /// sans « / » : Forgejo lit mal les arborescences de ces branches).
    pub branch_prefix: &'static str,
    /// Marque des commentaires d'Orchestratix sur la PR : les autres sont
    /// ceux du chef d'orchestre.
    pub marker: &'static str,
    /// Nom du document, par exemple « dossier d'architecture ».
    pub document: &'static str,
    /// Ce que valide le chef d'orchestre, par exemple « l'architecture ».
    pub subject: &'static str,
    /// Début du titre de la PR, par exemple « Architecture ».
    pub title: &'static str,
    /// Commande d'Orchestratix qui valide ou refuse le dossier, par exemple
    /// « architecture » (`orchestratix architecture valider N`).
    pub command: &'static str,
    /// Ce qui commence quand le chef d'orchestre valide.
    pub next: &'static str,
    /// Étape des compétences pour les questions de l'auteur.
    pub questions_step: &'static str,
    /// Consignes de l'auteur pour ses questions.
    pub interview_prompt: &'static str,
    /// Étape des compétences pour la relecture du chef de projet.
    pub review_step: &'static str,
    /// Consignes du chef de projet pour la relecture.
    pub review_prompt: &'static str,
    /// Ce que le chef de projet relit avec le document (besoin de
    /// l'objectif).
    pub context: fn(&Store, &Ticket) -> Result<String, StoreError>,
}

/// Ce qu'a fait l'auteur d'un dossier.
#[derive(Debug, Clone)]
pub enum DesignOutcome {
    /// Questions posées au chef d'orchestre : le dossier attend ses réponses.
    Asked(Vec<Question>),
    /// Dossier proposé.
    Proposed(Dossier),
}

/// Description d'une sorte de dossier.
pub fn spec(kind: DossierKind) -> &'static DossierSpec {
    match kind {
        DossierKind::Architecture => &crate::architect::SPEC,
        DossierKind::GameDesign => &crate::game_designer::SPEC,
    }
}

/// Branche de la proposition d'un objectif.
pub fn branch_of(spec: &DossierSpec, objective: TicketId) -> String {
    format!("{}{}", spec.branch_prefix, objective.0)
}

/// Objectif racine d'un ticket (lui-même s'il n'a pas de parent).
pub fn objective_of(store: &Store, id: TicketId) -> Result<Ticket, StoreError> {
    let mut t = store.ticket(id)?;
    while let Some(p) = t.parent {
        t = store.ticket(p)?;
    }
    Ok(t)
}

/// Vrai si le dossier de l'objectif est validé par le chef d'orchestre.
pub fn approved(store: &Store, kind: DossierKind, objective: TicketId) -> Result<bool, StoreError> {
    Ok(store
        .dossier(kind, objective)?
        .is_some_and(|d| d.status == DossierStatus::Approved))
}

/// Dossier validé de l'objectif d'un ticket.
pub fn approved_text(
    store: &Store,
    kind: DossierKind,
    id: TicketId,
) -> Result<Option<String>, StoreError> {
    let objective = objective_of(store, id)?;
    Ok(store
        .dossier(kind, objective.id)?
        .filter(|d| d.status == DossierStatus::Approved)
        .map(|d| d.content))
}

/// Vrai si le dossier de l'objectif manque ou est à réécrire.
pub fn to_write(store: &Store, kind: DossierKind, objective: TicketId) -> Result<bool, StoreError> {
    Ok(match store.dossier(kind, objective)? {
        None => true,
        Some(d) => d.status == DossierStatus::ToWrite,
    })
}

/// Vrai si l'objectif a des questions sans réponse.
pub fn has_open_questions(store: &Store, objective: TicketId) -> Result<bool, StoreError> {
    Ok(store
        .questions(Some(objective))?
        .iter()
        .any(|q| q.answer.is_none()))
}

/// Objectifs dont un auteur attend les réponses du chef d'orchestre à ses questions.
pub fn questions_waiting(store: &Store, author: Role) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for q in store.questions(None)? {
        if q.asked_by == author && q.answer.is_none() && !out.contains(&q.ticket) {
            out.push(q.ticket);
        }
    }
    Ok(out)
}

/// Objectifs dont le dossier attend la relecture du chef de projet.
pub fn to_review(store: &Store, kind: DossierKind) -> Result<Vec<TicketId>, StoreError> {
    with_status(store, kind, DossierStatus::Proposed)
}

/// Objectifs dont le dossier attend la validation du chef d'orchestre.
pub fn awaiting_conductor(store: &Store, kind: DossierKind) -> Result<Vec<TicketId>, StoreError> {
    with_status(store, kind, DossierStatus::AwaitingConductor)
}

fn with_status(
    store: &Store,
    kind: DossierKind,
    status: DossierStatus,
) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for d in store.dossiers(kind)? {
        if d.status == status && !store.ticket(d.objective)?.status().is_final() {
            out.push(d.objective);
        }
    }
    Ok(out)
}

/// Contexte commun à l'auteur : questions déjà posées, document précédent
/// ou actuel du dépôt, fichiers du dépôt.
pub async fn author_context(
    forge: &ForgejoClient,
    store: &Store,
    spec: &DossierSpec,
    objective: &Ticket,
    info: &Repository,
    tree: &[orchestratix_forgejo::TreeFile],
) -> Result<String, ManagerError> {
    let repo = repo_of(objective)?;
    let mut prompt = String::new();
    let questions = store.questions(Some(objective.id))?;
    if !questions.is_empty() {
        prompt.push_str(&format!(
            "\n# Questions déjà posées et réponses du chef d'orchestre\n\n{}",
            crate::framing::transcript(&questions)
        ));
    }
    match store.dossier(spec.kind, objective.id)? {
        Some(d) if !d.content.is_empty() => {
            prompt.push_str(&format!(
                "\n# Ton {} précédent\n\n{}\n\n# Remarques à prendre en compte\n\n{}\n",
                spec.document,
                crate::manager::cut(&d.content, 12_000),
                d.note
            ));
        }
        _ => {
            if tree.iter().any(|f| f.path == spec.path) {
                let current = forge
                    .read_file(&repo, spec.path, &info.default_branch)
                    .await?;
                prompt.push_str(&format!(
                    "\n# {} actuel du dépôt (à compléter pour cet objectif, garde ce qui reste \
valable)\n\n{}\n",
                    capitalize(spec.document),
                    crate::manager::cut(&current, 12_000)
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
    Ok(prompt)
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Questions de l'auteur au chef d'orchestre avant d'écrire, sans limite de nombre ni de
/// tours. `None` quand il en sait assez ; sinon les questions sont posées et
/// publiées dans Forgejo.
#[allow(clippy::too_many_arguments)]
pub async fn interview<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    spec: &DossierSpec,
    objective: &Ticket,
    context: &str,
    kinds: &[&str],
    config: &ManagerConfig,
) -> Result<Option<Vec<Question>>, ManagerError> {
    let asked = store.questions(Some(objective.id))?;
    let allowed: &[&str] = &["ask", "ready"];
    let system = skills::system_with_skills(
        store,
        objective.id,
        &config.skills,
        skills::Usage {
            role: spec.author,
            step: spec.questions_step,
            kinds,
            text: &skills::ticket_text(objective),
        },
        spec.interview_prompt.to_string(),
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
            role: Some(spec.author),
            web: config.web.for_role(spec.author),
        },
        vec![
            ChatMessage::system(system),
            ChatMessage::user(context.to_string()),
        ],
        |raw| crate::framing::parse_questions(raw, allowed, &asked),
    )
    .await?;
    let Some(texts) = answer.value else {
        return Ok(None);
    };
    let round = asked.iter().map(|q| q.round).max().unwrap_or(0) + 1;
    let questions = store.ask_questions_as(spec.author, objective.id, round, &texts)?;
    store.add_note(
        objective.id,
        &format!(
            "{} ({}) : {} question(s) pour le chef d'orchestre, publiée(s) en tickets Forgejo (étiquette question)",
            spec.author_label,
            config.model,
            questions.len(),
        ),
    )?;
    Ok(Some(questions))
}

/// Propose le document écrit par l'auteur : sur la branche principale d'un
/// dépôt vide (sans PR), sinon sur sa branche, dans la PR encore ouverte ou
/// une nouvelle. Le dossier part en relecture chez le chef de projet.
pub async fn propose(
    forge: &ForgejoClient,
    store: &mut Store,
    spec: &DossierSpec,
    objective: &Ticket,
    info: &Repository,
    text: &str,
    model: &str,
) -> Result<Dossier, ManagerError> {
    let id = objective.id;
    let repo = repo_of(objective)?;
    let base = info.default_branch.clone();
    let message = format!(
        "{} proposé par {}",
        capitalize(spec.document),
        spec.author_name
    );
    let number = if info.empty {
        // Pas encore de branche principale : le document la crée, sans PR ;
        // Le chef d'orchestre valide par la ligne de commande.
        forge
            .commit(
                &repo,
                &Commit {
                    branch: base.clone(),
                    new_branch: None,
                    message,
                    changes: vec![FileChange::Create {
                        path: spec.path.into(),
                        content: text.to_string(),
                    }],
                },
            )
            .await?;
        None
    } else {
        let previous = store.dossier(spec.kind, id)?;
        let open = match previous.and_then(|d| d.pull_request) {
            Some(n) => forge.pull_request(&repo, n).await?.open.then_some(n),
            None => None,
        };
        let branch = branch_of(spec, id);
        commit_on_branch(
            forge,
            &repo,
            spec,
            &base,
            &branch,
            text,
            &message,
            open.is_some(),
        )
        .await?;
        Some(open_pull_request(forge, &repo, spec, objective, open, &branch, &base).await?)
    };
    let proposal = store.propose_dossier(spec.kind, id, &repo.to_string(), text, number)?;
    store.add_note(
        id,
        &format!(
            "{} ({model}) : {} proposé (proposition {}{})",
            spec.author_label,
            spec.document,
            proposal.proposals,
            number.map(|n| format!(", PR {n}")).unwrap_or_default()
        ),
    )?;
    Ok(proposal)
}

/// Pose le document sur la branche de l'auteur. Sans PR ouverte (première
/// proposition, ou révision après fusion ou refus), la branche repart de la
/// branche principale : une ancienne branche est supprimée.
#[allow(clippy::too_many_arguments)]
async fn commit_on_branch(
    forge: &ForgejoClient,
    repo: &RepoRef,
    spec: &DossierSpec,
    base: &str,
    branch: &str,
    text: &str,
    message: &str,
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
        .find(|f| f.path == spec.path)
        .map(|f| f.sha);
    let change = match sha {
        Some(sha) => FileChange::Update {
            path: spec.path.into(),
            content: text.to_string(),
            sha,
        },
        None => FileChange::Create {
            path: spec.path.into(),
            content: text.to_string(),
        },
    };
    forge
        .commit(
            repo,
            &Commit {
                branch: from.to_string(),
                new_branch: (!exists).then(|| branch.to_string()),
                message: message.to_string(),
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
    spec: &DossierSpec,
    objective: &Ticket,
    open: Option<u64>,
    branch: &str,
    base: &str,
) -> Result<u64, ForgejoError> {
    let marker = spec.marker;
    if let Some(n) = open {
        forge
            .comment(
                repo,
                n,
                &format!(
                    "{marker}\n{} : document réécrit avec les remarques reçues, à relire.",
                    spec.author_label
                ),
            )
            .await?;
        return Ok(n);
    }
    let body = format!(
        "{marker}\n{} de l'objectif {} ({}), écrit par l'agent {}.\n\n\
Le chef de projet le relit d'abord. Ensuite, **le chef d'orchestre** :\n\
- **fusionne** cette PR pour valider {} : {} ;\n\
- ou la **ferme** avec un commentaire qui dit ce qui ne va pas : {} la réécrit.",
        capitalize(spec.document),
        objective.reference(),
        objective.title,
        spec.author_label.to_lowercase(),
        spec.subject,
        spec.next,
        spec.author_name,
    );
    let pr = forge
        .create_pull_request(
            repo,
            &format!("{} : {}", spec.title, objective.title),
            &body,
            branch,
            base,
        )
        .await?;
    Ok(pr.number)
}

/// Retire le bloc de code dont un modèle entoure parfois un document.
pub fn strip_fence(raw: &str) -> &str {
    let text = raw.trim();
    if let Some(inner) = text
        .strip_prefix("```markdown")
        .or_else(|| text.strip_prefix("```md"))
        && let Some(inner) = inner.trim_end().strip_suffix("```")
    {
        return inner.trim();
    }
    text
}

/// Contenu d'une section `## …` (jusqu'à la suivante), si elle existe.
pub fn section<'a>(text: &'a str, heading: &str) -> Option<&'a str> {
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

/// Fin commune des consignes de relecture du chef de projet.
pub const REVIEW_ANSWER_RULES: &str = "Réponds uniquement avec un objet JSON {\"decision\": \
\"approve\" ou \"changes\", \"reason\": \"…\", \"remarks\": [\"…\"]}. Avec « changes », chaque \
remarque dit précisément quoi corriger. N'exige pas la perfection : refuse seulement pour un \
vrai manque.";

/// Ce qu'a décidé le chef de projet sur le dossier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// Approuvé : il attend le chef d'orchestre.
    Approved,
    /// Passé chez le chef d'orchestre sans relecture, après trop de refus.
    ForwardedToConductor,
    /// Corrections demandées à l'auteur.
    ChangesRequested(String),
}

/// Le chef de projet relit le dossier proposé.
pub async fn review<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    spec: &DossierSpec,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<ReviewOutcome, ManagerError> {
    let Some(proposal) = store
        .dossier(spec.kind, id)?
        .filter(|d| d.status == DossierStatus::Proposed)
    else {
        return Err(ManagerError::NotReady(format!(
            "aucun {} à relire pour l'objectif {}",
            spec.document,
            store.reference(id)
        )));
    };
    let objective = store.ticket(id)?;
    let repo = repo_of(&objective)?;
    let (outcome, note) = if proposal.refusals >= MAX_REFUSALS {
        (
            ReviewOutcome::ForwardedToConductor,
            format!(
                "Chef de projet : après {} refus, je transmets cette proposition au chef d'orchestre, qui tranchera.",
                proposal.refusals
            ),
        )
    } else {
        let prompt = format!(
            "{}\n# Document proposé par {}\n\n{}",
            (spec.context)(store, &objective)?,
            spec.author_name,
            proposal.content
        );
        // Le type de projet se lit dans le document (chemins des fichiers).
        let kinds = orchestratix_core::project_kinds(proposal.content.split_whitespace());
        let system = skills::system_with_skills(
            store,
            id,
            &config.skills,
            skills::Usage {
                role: Role::ProjectManager,
                step: spec.review_step,
                kinds: &kinds,
                text: &skills::ticket_text(&objective),
            },
            format!("{}\n\n{REVIEW_ANSWER_RULES}", spec.review_prompt),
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
                    "Chef de projet ({}) : {} approuvé. {text}",
                    config.model, spec.document
                ),
            )
        } else {
            (
                ReviewOutcome::ChangesRequested(text.clone()),
                format!(
                    "Chef de projet ({}) : corrections demandées à {}.\n{text}",
                    config.model, spec.author_name
                ),
            )
        }
    };
    match &outcome {
        ReviewOutcome::ChangesRequested(text) => {
            store.set_dossier_status(
                spec.kind,
                id,
                DossierStatus::ToWrite,
                Some(&format!("Chef de projet : {text}")),
            )?;
        }
        _ => {
            store.set_dossier_status(spec.kind, id, DossierStatus::AwaitingConductor, None)?;
        }
    }
    store.add_note(id, &note)?;
    if let Some(n) = proposal.pull_request {
        let mut body = format!("{}\n{note}", spec.marker);
        if !matches!(outcome, ReviewOutcome::ChangesRequested(_)) {
            body.push_str(&format!(
                "\n\n**le chef d'orchestre** : fusionnez cette PR pour valider {}, ou fermez-la avec un \
commentaire qui explique ce qui ne va pas.",
                spec.subject
            ));
        }
        forge.comment(&repo, n, &body).await?;
    }
    Ok(outcome)
}

// --- Décision du chef d'orchestre ------------------------------------------------------

/// Décision du chef d'orchestre lue dans Forgejo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConductorDecision {
    /// PR fusionnée : dossier validé.
    Approved(DossierKind, TicketId),
    /// PR fermée sans fusion : à réécrire, avec son commentaire.
    Rejected(DossierKind, TicketId, String),
}

/// Lit dans Forgejo les décisions du chef d'orchestre sur les PR des dossiers d'un
/// dépôt : fusionnée = validé, fermée = refusé (son dernier commentaire
/// donne le motif).
pub async fn import_decisions(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
) -> Result<Vec<ConductorDecision>, crate::framing::ImportError> {
    let Some(repo) = RepoRef::parse(repository) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for kind in DossierKind::ALL {
        let spec = spec(kind);
        for d in store.dossiers(kind)? {
            if d.repository != repository
                || !matches!(
                    d.status,
                    DossierStatus::Proposed | DossierStatus::AwaitingConductor
                )
            {
                continue;
            }
            let Some(n) = d.pull_request else { continue };
            let pr = forge.pull_request(&repo, n).await?;
            if pr.merged {
                store.set_dossier_status(kind, d.objective, DossierStatus::Approved, None)?;
                store.add_note(
                    d.objective,
                    &format!(
                        "Le chef d'orchestre a validé {} (PR {n} fusionnée)",
                        spec.subject
                    ),
                )?;
                out.push(ConductorDecision::Approved(kind, d.objective));
            } else if !pr.open {
                let reason = forge
                    .comments(&repo, n)
                    .await?
                    .into_iter()
                    .rev()
                    .find(|c| !c.contains(spec.marker) && !c.trim().is_empty())
                    .unwrap_or_else(|| {
                        "PR fermée sans commentaire : propose une autre solution".into()
                    });
                reject_with(store, spec, d.objective, &reason)?;
                out.push(ConductorDecision::Rejected(kind, d.objective, reason));
            }
        }
    }
    Ok(out)
}

fn reject_with(
    store: &mut Store,
    spec: &DossierSpec,
    id: TicketId,
    reason: &str,
) -> Result<(), StoreError> {
    store.set_dossier_status(
        spec.kind,
        id,
        DossierStatus::ToWrite,
        Some(&format!("Le chef d'orchestre : {}", reason.trim())),
    )?;
    store.add_note(
        id,
        &format!(
            "Le chef d'orchestre a refusé {} : {}",
            spec.subject,
            reason.trim()
        ),
    )?;
    Ok(())
}

/// Dossier à décider par le chef d'orchestre (proposé ou approuvé par le chef de projet).
fn pending_for_conductor(
    store: &Store,
    spec: &DossierSpec,
    id: TicketId,
) -> Result<Dossier, ManagerError> {
    let dossier = store.dossier(spec.kind, id)?;
    match dossier {
        Some(d)
            if matches!(
                d.status,
                DossierStatus::Proposed | DossierStatus::AwaitingConductor
            ) =>
        {
            Ok(d)
        }
        other => Err(ManagerError::NotReady(format!(
            "aucun {} en attente de décision pour l'objectif {} ({}) : {}",
            spec.document,
            store.reference(id),
            store.ticket(id).map(|t| t.title).unwrap_or_default(),
            match other {
                Some(d) => format!("il est « {} »", d.status.label()),
                None => format!("{} ne l'a pas encore écrit", spec.author_name),
            }
        ))),
    }
}

/// Le chef d'orchestre valide le dossier par la ligne de commande : la PR est fusionnée
/// avec le compte `forge` (celui de l'intégrateur).
pub async fn approve(
    forge: &ForgejoClient,
    store: &mut Store,
    spec: &DossierSpec,
    id: TicketId,
) -> Result<(), ManagerError> {
    let d = pending_for_conductor(store, spec, id)?;
    if let Some(n) = d.pull_request {
        let repo = RepoRef::parse(&d.repository)
            .ok_or_else(|| ManagerError::NotReady(format!("dépôt « {} »", d.repository)))?;
        let pr = forge.pull_request(&repo, n).await?;
        if pr.open {
            forge
                .merge_pull_request(
                    &repo,
                    n,
                    &MergeRequest {
                        style: MergeStyle::Squash,
                        title: &format!(
                            "{} de l'objectif {} validé par le chef d'orchestre",
                            capitalize(spec.document),
                            store.reference(id)
                        ),
                        message: "",
                        head_sha: &pr.head_sha,
                        delete_branch: true,
                    },
                )
                .await?;
        } else if !pr.merged {
            return Err(ManagerError::NotReady(format!(
                "la PR {n} a été fermée : {} doit d'abord la réécrire",
                spec.author_name
            )));
        }
    }
    store.set_dossier_status(spec.kind, id, DossierStatus::Approved, None)?;
    store.add_note(
        id,
        &format!("Le chef d'orchestre a validé {}", spec.subject),
    )?;
    Ok(())
}

/// Le chef d'orchestre refuse le dossier par la ligne de commande : la PR est fermée avec
/// son motif, l'auteur le réécrit.
pub async fn reject(
    forge: &ForgejoClient,
    store: &mut Store,
    spec: &DossierSpec,
    id: TicketId,
    reason: &str,
) -> Result<(), ManagerError> {
    let d = pending_for_conductor(store, spec, id)?;
    if let Some(n) = d.pull_request
        && let Some(repo) = RepoRef::parse(&d.repository)
        && forge.pull_request(&repo, n).await?.open
    {
        forge
            .close_pull_request(
                &repo,
                n,
                &format!(
                    "{}\nRefusée par le chef d'orchestre : {}",
                    spec.marker,
                    reason.trim()
                ),
            )
            .await?;
    }
    reject_with(store, spec, id, reason)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_its_spec() {
        for kind in DossierKind::ALL {
            let s = spec(kind);
            assert_eq!(s.kind, kind);
            assert!(s.path.starts_with("docs/") && s.path.ends_with(".md"));
            assert!(!s.branch_prefix.contains('/'));
            assert!(s.marker.starts_with("<!-- orchestratix-"));
        }
    }

    #[test]
    fn fences_and_sections() {
        assert_eq!(strip_fence("```markdown\n# A\n```"), "# A");
        assert_eq!(strip_fence("  # A  "), "# A");
        let text = "# A\n## Un\nx\n## Deux\ny";
        assert_eq!(section(text, "## Un"), Some("\nx"));
        assert_eq!(section(text, "## Deux"), Some("\ny"));
        assert_eq!(section(text, "## Trois"), None);
    }
}
