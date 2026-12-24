//! Miroir des tickets dans Forgejo.
//!
//! La base d'Orchestratix reste la référence pour l'état fin des tickets, le
//! journal et les métriques ; Forgejo en montre une copie que le chef d'orchestre peut suivre
//! et piloter :
//!
//! - chaque ticket devient un ticket Forgejo, avec son état en étiquette
//!   exclusive (`état/En cours`…), ses critères en cases à cocher, les liens
//!   vers l'objectif, les sous-tickets et la pull request ;
//! - le journal est publié en commentaires, par lots, au fil des
//!   synchronisations ;
//! - un ticket ouvert dans Forgejo par quelqu'un d'autre qu'Orchestratix est
//!   importé : comme objectif à découper, ou comme tâche directe s'il porte
//!   l'étiquette `tâche` ;
//! - fermer à la main un ticket Forgejo abandonne le ticket d'Orchestratix ;
//! - les liens entre tickets sont des dépendances natives de Forgejo
//!   (« bloqué par ») : un objectif est bloqué par ses tickets, et chaque
//!   tâche par son ticket « [Tests] … », la rédaction des tests par le
//!   testeur, qui se ferme quand les tests sont écrits (TDD) ;
//! - chaque question d'un agent devient un ticket Forgejo à l'étiquette
//!   `question`, assigné au chef d'orchestre (le propriétaire du dépôt), titré par le
//!   poste de l'agent et avec les liens des fichiers concernés : sa réponse en
//!   commentaire est transmise à l'agent, puis le ticket est fermé. Fermer
//!   la question sans répondre laisse l'agent faire au mieux : rien ne
//!   bloque l'équipe ;
//! - chaque décision du chef d'orchestre (dossier, cahier des charges,
//!   recette) est un ticket à l'étiquette `validation` (voir
//!   [`crate::validation`]).

use std::collections::{HashMap, HashSet};

use orchestratix_core::{Priority, Ticket, TicketId, TicketStatus};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, Issue, RepoRef};
use orchestratix_store::{NewTicket, QuestionId, Store, StoreError};
use tracing::{info, warn};

/// Marqueur caché placé dans le texte des tickets publiés par Orchestratix.
pub(crate) const MARKER: &str = "<!-- orchestratix ticket=";
/// Étiquette qui importe un ticket comme tâche directe plutôt que comme objectif.
pub const TASK_LABEL: &str = "tâche";
/// Étiquette des objectifs.
pub const GOAL_LABEL: &str = "objectif";
/// Étiquette des anomalies : importées comme tâches directes, prioritaires.
pub const ANOMALY_LABEL: &str = "anomalie";
/// Étiquette des tickets « rédaction des tests » d'une tâche.
pub const TESTS_LABEL: &str = "tests";
/// Marqueur caché des tickets « rédaction des tests » (suivi du numéro de
/// la tâche d'Orchestratix).
pub(crate) const TESTS_MARKER: &str = "<!-- orchestratix tests=";
/// Étiquette des questions des agents au chef d'orchestre.
pub const QUESTION_LABEL: &str = "question";
/// Marqueur caché des tickets de question (suivi du numéro interne).
pub(crate) const QUESTION_MARKER: &str = "<!-- orchestratix question=";
/// Réponse retenue quand le chef d'orchestre ferme une question sans répondre.
pub const NO_ANSWER: &str =
    "Le chef d'orchestre a fermé la question sans répondre : fais au mieux avec ce que tu sais.";

/// Bilan d'une synchronisation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Tickets publiés pour la première fois (ticket, numéro Forgejo).
    pub published: Vec<(TicketId, u64)>,
    /// Tickets importés depuis Forgejo.
    pub imported: Vec<TicketId>,
    /// Tickets abandonnés parce que leur ticket Forgejo a été fermé à la main.
    pub closed_by_hand: Vec<TicketId>,
    /// Tickets Forgejo mis à jour (état, texte ou journal).
    pub updated: usize,
    /// Questions publiées comme tickets Forgejo (question, numéro Forgejo).
    pub questions: Vec<(QuestionId, u64)>,
    /// Questions auxquelles le chef d'orchestre a répondu (ou qu'il a fermées) dans Forgejo.
    pub answers: Vec<QuestionId>,
    /// Tickets de validation du chef d'orchestre publiés, et décisions
    /// appliquées (dossiers, cahier des charges, recette), phrase par phrase.
    pub validations: Vec<String>,
}

/// Échec de la synchronisation.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// Nom de dépôt invalide.
    #[error("dépôt « {0} » invalide : attendu proprietaire/nom")]
    Repository(String),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
}

/// Synchronise les tickets d'un dépôt dans les deux sens.
pub async fn sync_repository(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
) -> Result<SyncReport, SyncError> {
    let repo =
        RepoRef::parse(repository).ok_or_else(|| SyncError::Repository(repository.into()))?;
    let labels = ensure_labels(forge, &repo).await?;
    let issues: HashMap<u64, Issue> = forge
        .issues(&repo, true)
        .await?
        .into_iter()
        .map(|i| (i.number, i))
        .collect();
    let mut report = SyncReport::default();

    // 1. Import des tickets ouverts par le chef d'orchestre (ou un autre compte).
    let linked: HashSet<u64> = store.tickets()?.iter().filter_map(|t| t.issue).collect();
    let mut new_issues: Vec<&Issue> = issues
        .values()
        .filter(|i| {
            i.open
                && !i.body.contains(MARKER)
                && !i.body.contains(TESTS_MARKER)
                && !i.body.contains(QUESTION_MARKER)
                && !i.body.contains(crate::validation::VALIDATION_MARKER)
                && !i.labels.iter().any(|l| l == QUESTION_LABEL)
                && !i
                    .labels
                    .iter()
                    .any(|l| l == crate::validation::VALIDATION_LABEL)
                && !linked.contains(&i.number)
        })
        .collect();
    new_issues.sort_by_key(|i| i.number);
    for issue in new_issues {
        let id = import(store, repository, issue)?;
        forge
            .comment(
                &repo,
                issue.number,
                &format!(
                    "Pris en charge par Orchestratix : ticket {}{}.\n\n---\nAgent chef de projet d'Orchestratix.",
                    store.reference(id),
                    if issue.labels.iter().any(|l| l == TASK_LABEL) {
                        ""
                    } else {
                        ", objectif à découper en tâches"
                    }
                ),
            )
            .await?;
        report.imported.push(id);
    }

    // Questions des agents : publiées comme tickets assignés au chef d'orchestre, et
    // ses réponses en commentaire transmises aux agents.
    sync_questions(
        forge,
        store,
        &repo,
        repository,
        &issues,
        &labels,
        &mut report,
    )
    .await?;
    // Validations du chef d'orchestre : tickets publiés, décisions appliquées.
    report.validations =
        crate::validation::sync_validations(forge, store, &repo, repository, &issues, &labels)
            .await?;

    // 2. Publication et mise à jour des tickets d'Orchestratix.
    let tickets: Vec<Ticket> = store
        .tickets()?
        .into_iter()
        .filter(|t| t.repository.as_deref() == Some(repository))
        .collect();
    // Les parents d'abord, pour pouvoir lier les enfants à leur numéro.
    let mut order: Vec<&Ticket> = tickets.iter().collect();
    order.sort_by_key(|t| t.id);
    let mut numbers: HashMap<TicketId, u64> = tickets
        .iter()
        .filter_map(|t| t.issue.map(|n| (t.id, n)))
        .collect();
    // Dépendances désactivées dans le dépôt : on n'insiste pas.
    let mut links = Links {
        repository,
        enabled: true,
    };
    for t in &order {
        let mut ticket = store.ticket(t.id)?;
        let number = match ticket.issue {
            Some(n) => n,
            None => {
                let body = render(store, &ticket, &numbers)?;
                let n = forge
                    .create_issue(
                        &repo,
                        &ticket.title,
                        &body,
                        &wanted_labels(&ticket, &labels),
                    )
                    .await?;
                ticket.issue = Some(n);
                store.update(&ticket)?;
                numbers.insert(ticket.id, n);
                report.published.push((ticket.id, n));
                info!(
                    ticket = ticket.id.0,
                    issue = n,
                    "ticket publié dans Forgejo"
                );
                n
            }
        };

        if let Some(issue) = issues.get(&number)
            && !issue.open
            && !ticket.status().is_final()
            && !merged_pull_request(forge, &repo, &ticket).await?
        {
            store.transition(
                &mut ticket,
                TicketStatus::Abandoned,
                &format!("Ticket Forgejo n° {number} fermé à la main : ticket abandonné"),
            )?;
            report.closed_by_hand.push(ticket.id);
        }

        let mut changed = false;
        // La rédaction des tests d'abord : son ticket doit être fermé avant
        // que Forgejo accepte de fermer la tâche qu'il bloque.
        if !ticket.goal
            && sync_test_issue(forge, store, &repo, &ticket, number, &issues, &labels).await?
        {
            changed = true;
        }
        // Pas de nouveau lien vers un ticket fermé : il a été retiré pour
        // pouvoir le fermer.
        if let Some(n) = store.test_issue(ticket.id)?
            && !ticket.status().is_final()
        {
            links.add(forge, store, &repo, number, n).await?;
        }
        if let Some(p) = ticket.parent
            && let parent_ticket = store.ticket(p)?
            && parent_ticket.goal
            && !parent_ticket.status().is_final()
            && let Some(&parent) = numbers.get(&p)
        {
            links.add(forge, store, &repo, parent, number).await?;
        }
        let body = render(store, &ticket, &numbers)?;
        let open = !ticket.status().is_final();
        let wanted = wanted_labels(&ticket, &labels);
        match issues.get(&number) {
            Some(issue) => {
                if issue.title != ticket.title
                    || issue.body.trim() != body.trim()
                    || issue.open != open
                {
                    if issue.open && !open {
                        links.unblock(forge, store, &repo, number).await;
                    }
                    forge
                        .update_issue(&repo, number, &ticket.title, &body, open)
                        .await?;
                    changed = true;
                }
                let current: HashSet<&str> = issue.labels.iter().map(String::as_str).collect();
                let expected: HashSet<&str> = labels
                    .iter()
                    .filter(|(_, id)| wanted.contains(id))
                    .map(|(name, _)| name.as_str())
                    .collect();
                if current != expected {
                    forge.set_issue_labels(&repo, number, &wanted).await?;
                    changed = true;
                }
            }
            None if !report.published.iter().any(|(id, _)| *id == ticket.id) => {
                // Ticket Forgejo supprimé : on le recrée au prochain passage.
                ticket.issue = None;
                store.update(&ticket)?;
                continue;
            }
            None => {
                if !open {
                    links.unblock(forge, store, &repo, number).await;
                    forge
                        .update_issue(&repo, number, &ticket.title, &body, open)
                        .await?;
                }
            }
        }

        // Journal : les nouvelles entrées en un seul commentaire.
        let since = store.synced_event(ticket.id)?;
        let events: Vec<_> = store
            .events(ticket.id)?
            .into_iter()
            .filter(|e| e.id > since && !e.note.is_empty())
            .collect();
        if let Some(last) = events.last().map(|e| e.id) {
            let mut text = String::from("Journal :\n\n");
            for e in &events {
                let time = e.at.get(11..16).unwrap_or(&e.at);
                let status = e.status.map(|s| format!("**{s}** — ")).unwrap_or_default();
                text.push_str(&format!("- `{time}` {status}{}\n", one_line(&e.note)));
            }
            forge.comment(&repo, number, &text).await?;
            store.set_synced_event(ticket.id, last)?;
            changed = true;
        }
        if changed {
            report.updated += 1;
        }
    }
    Ok(report)
}

/// Pose les dépendances natives de Forgejo, une seule fois chacune.
struct Links<'a> {
    repository: &'a str,
    enabled: bool,
}

impl Links<'_> {
    /// `blocked` est bloqué par `blocker`.
    async fn add(
        &mut self,
        forge: &ForgejoClient,
        store: &mut Store,
        repo: &RepoRef,
        blocked: u64,
        blocker: u64,
    ) -> Result<(), StoreError> {
        if !self.enabled || store.has_issue_dependency(self.repository, blocked, blocker)? {
            return Ok(());
        }
        match forge.add_dependency(repo, blocked, blocker).await {
            Ok(()) => store.set_issue_dependency(self.repository, blocked, blocker, true),
            Err(e) => {
                warn!(
                    repository = self.repository,
                    error = %e,
                    "dépendances Forgejo indisponibles (activez-les dans les paramètres du dépôt)"
                );
                self.enabled = false;
                Ok(())
            }
        }
    }

    /// Retire les dépendances encore ouvertes d'un ticket avant de le
    /// fermer : Forgejo refuse sinon (objectif abandonné avant ses tickets).
    async fn unblock(&self, forge: &ForgejoClient, store: &mut Store, repo: &RepoRef, n: u64) {
        unblock(forge, store, self.repository, repo, n).await;
    }
}

/// Retire les dépendances encore ouvertes du ticket Forgejo `n`. Sans effet
/// si les dépendances sont désactivées.
pub(crate) async fn unblock(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
    repo: &RepoRef,
    n: u64,
) {
    let Ok(deps) = forge.dependencies(repo, n).await else {
        return;
    };
    for (blocker, open) in deps {
        if open && forge.remove_dependency(repo, n, blocker).await.is_ok() {
            let _ = store.set_issue_dependency(repository, n, blocker, false);
        }
    }
}

/// Ticket « [Tests] … » d'une tâche : ouvert tant que le testeur n'a pas
/// écrit les tests, fermé ensuite (rouvert si la tâche repart de zéro).
/// Renvoie vrai si Forgejo a été modifié.
async fn sync_test_issue(
    forge: &ForgejoClient,
    store: &mut Store,
    repo: &RepoRef,
    ticket: &Ticket,
    task_number: u64,
    issues: &HashMap<u64, Issue>,
    labels: &[(String, u64)],
) -> Result<bool, SyncError> {
    // Pas encore de branche : les tests restent à écrire (un ticket bloqué
    // avant ses tests garde aussi ce ticket ouvert).
    let not_started = ticket.branch.is_none() && ticket.pull_request.is_none();
    let open = not_started && !ticket.status().is_final();
    let state = if open {
        TicketStatus::Planned
    } else if ticket.status() == TicketStatus::Abandoned && not_started {
        TicketStatus::Abandoned
    } else {
        TicketStatus::Done
    };
    let title = format!("[Tests] {}", ticket.title);
    let body = format!(
        "Rédaction des tests GUT de #{task_number} par le testeur, avant le code (TDD) : les \
tests sont écrits sur la branche de la tâche, puis le développeur code jusqu'à ce qu'ils passent.\n\n\
Ce ticket se ferme dès que les tests sont écrits ; il bloque la tâche jusque-là.\n\n---\n\
Suivi par Orchestratix (ticket {}).\n{TESTS_MARKER}{} -->",
        ticket.reference(),
        ticket.id.0
    );
    let wanted: Vec<u64> = labels
        .iter()
        .filter(|(name, _)| *name == TESTS_LABEL || *name == status_label(state))
        .map(|(_, id)| *id)
        .collect();
    let existing = store.test_issue(ticket.id)?;
    let Some(n) = existing else {
        if !open {
            return Ok(false);
        }
        let n = forge.create_issue(repo, &title, &body, &wanted).await?;
        store.set_test_issue(ticket.id, Some(n))?;
        info!(
            ticket = ticket.id.0,
            issue = n,
            "ticket de rédaction des tests publié"
        );
        return Ok(true);
    };
    let Some(issue) = issues.get(&n) else {
        // Supprimé dans Forgejo : recréé au prochain passage s'il sert encore.
        store.set_test_issue(ticket.id, None)?;
        return Ok(false);
    };
    let mut changed = false;
    if issue.open != open || issue.title != title || issue.body.trim() != body.trim() {
        forge.update_issue(repo, n, &title, &body, open).await?;
        changed = true;
    }
    let current: HashSet<&str> = issue.labels.iter().map(String::as_str).collect();
    let expected: HashSet<&str> = labels
        .iter()
        .filter(|(_, id)| wanted.contains(id))
        .map(|(name, _)| name.as_str())
        .collect();
    if current != expected {
        forge.set_issue_labels(repo, n, &wanted).await?;
        changed = true;
    }
    Ok(changed)
}

/// Crée le ticket d'Orchestratix correspondant à un ticket Forgejo.
fn import(store: &mut Store, repository: &str, issue: &Issue) -> Result<TicketId, StoreError> {
    let anomaly = issue.labels.iter().any(|l| l == ANOMALY_LABEL);
    let task = anomaly || issue.labels.iter().any(|l| l == TASK_LABEL);
    let mut criteria = Vec::new();
    let mut description = Vec::new();
    for line in issue.body.lines() {
        let trimmed = line.trim_start();
        match trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("- [x] "))
        {
            Some(c) if !c.trim().is_empty() => criteria.push(c.trim().to_string()),
            _ => description.push(line),
        }
    }
    let description = description.join("\n").trim().to_string();
    let priority = if issue
        .labels
        .iter()
        .any(|l| l.eq_ignore_ascii_case("urgent"))
    {
        Priority::Urgent
    } else if anomaly {
        Priority::High
    } else {
        Priority::Normal
    };
    let mut ticket = store.create_ticket(NewTicket {
        title: issue.title.trim().to_string(),
        description: if task || !description.is_empty() {
            description
        } else {
            issue.title.trim().to_string()
        },
        acceptance_criteria: criteria,
        priority,
        repository: Some(repository.to_string()),
        parent: None,
        goal: !task,
        anomaly,
    })?;
    ticket.issue = Some(issue.number);
    store.update(&ticket)?;
    if !task {
        // Un objectif écrit dans Forgejo passe aussi par le cadrage.
        store.set_framing(ticket.id, orchestratix_store::Framing::Interview)?;
    }
    let who = if issue.author.is_empty() {
        String::new()
    } else {
        format!(", ouvert par {}", issue.author)
    };
    let what = if anomaly {
        "anomalie"
    } else if task {
        "tâche"
    } else {
        "objectif"
    };
    store.transition(
        &mut ticket,
        TicketStatus::Planned,
        &format!(
            "Importé du ticket Forgejo n° {}{who} ({what})",
            issue.number
        ),
    )?;
    info!(
        ticket = ticket.id.0,
        issue = issue.number,
        "ticket importé de Forgejo"
    );
    Ok(ticket.id)
}

/// Vrai si la PR du ticket a été fusionnée (Forgejo ferme alors le ticket
/// lié : ce n'est pas un abandon).
async fn merged_pull_request(
    forge: &ForgejoClient,
    repo: &RepoRef,
    ticket: &Ticket,
) -> Result<bool, ForgejoError> {
    match ticket.pull_request {
        Some(n) => Ok(forge.pull_request(repo, n).await?.merged),
        None => Ok(false),
    }
}

/// Texte du ticket Forgejo.
fn render(
    store: &Store,
    ticket: &Ticket,
    numbers: &HashMap<TicketId, u64>,
) -> Result<String, StoreError> {
    let mut s = String::new();
    if !ticket.description.trim().is_empty() && ticket.description.trim() != ticket.title.trim() {
        s.push_str(ticket.description.trim());
        s.push_str("\n\n");
    }
    if !ticket.acceptance_criteria.is_empty() {
        s.push_str("**Critères d'acceptation**\n\n");
        // Cochés dès que la CI passe : les tests du testeur les vérifient.
        let done = ticket.status() == TicketStatus::Done || ticket.tested_commit.is_some();
        for c in &ticket.acceptance_criteria {
            s.push_str(&format!("- [{}] {c}\n", if done { "x" } else { " " }));
        }
        s.push('\n');
    }
    let link = |id: TicketId| match numbers.get(&id) {
        Some(n) => format!("#{n}"),
        None => format!("ticket {}", store.reference(id)),
    };
    if let Some(p) = ticket.parent {
        let parent = store.ticket(p)?;
        let what = if parent.goal {
            "Objectif"
        } else {
            "Issu du redécoupage de"
        };
        s.push_str(&format!("**{what}** : {}\n\n", link(p)));
    }
    let children = store.children(ticket.id)?;
    if !children.is_empty() {
        let list: Vec<String> = children.iter().map(|c| link(c.id)).collect();
        s.push_str(&format!("**Tickets** : {}\n\n", list.join(", ")));
    }
    if let Some(pr) = ticket.pull_request {
        s.push_str(&format!("**Pull request** : #{pr}\n\n"));
    }
    s.push_str(&format!(
        "---\nTicket {} d'Orchestratix, priorité {}. Le journal est publié en commentaires. \
Fermez ce ticket pour l'abandonner.\n{MARKER}{} -->",
        ticket.reference(),
        ticket.priority,
        ticket.id.0
    ));
    Ok(s)
}

fn one_line(note: &str) -> String {
    let first = note.lines().next().unwrap_or_default();
    if first.chars().count() > 300 {
        let mut s: String = first.chars().take(299).collect();
        s.push('…');
        s
    } else {
        first.to_string()
    }
}

/// Étiquettes voulues pour un ticket.
fn wanted_labels(ticket: &Ticket, labels: &[(String, u64)]) -> Vec<u64> {
    let status = status_label(ticket.status());
    labels
        .iter()
        .filter(|(name, _)| {
            *name == status
                || (ticket.goal && name == GOAL_LABEL)
                || (ticket.anomaly && name == ANOMALY_LABEL)
        })
        .map(|(_, id)| *id)
        .collect()
}

fn status_label(status: TicketStatus) -> String {
    format!("état/{}", status.label())
}

/// Définition d'un état, en description de son étiquette (200 caractères
/// au plus pour Forgejo).
pub fn status_description(status: TicketStatus) -> &'static str {
    match status {
        TicketStatus::New => {
            "Créé, pas encore prêt : objectif à cadrer ou à découper par le chef de projet"
        }
        TicketStatus::Planned => {
            "Prêt : dans la file de l'équipe, pris par ordre de priorité (anomalies d'abord)"
        }
        TicketStatus::InProgress => {
            "Un agent y travaille : tests écrits par le testeur, puis code par le développeur"
        }
        TicketStatus::Blocked => {
            "Arrêté : échecs répétés, conflit ou décision attendue du chef d'orchestre ; le chef de projet le reprend"
        }
        TicketStatus::InReview => {
            "Pull request ouverte : verdict de la CI, relecture, puis fusion par l'intégrateur"
        }
        TicketStatus::Done => {
            "Fini : pull request fusionnée, ou tous les tickets de l'objectif terminés"
        }
        TicketStatus::Abandoned => {
            "Arrêté pour de bon : fermé à la main, remplacé par un redécoupage ou devenu inutile"
        }
    }
}

/// Publie les questions des agents et lit les réponses du chef d'orchestre.
async fn sync_questions(
    forge: &ForgejoClient,
    store: &mut Store,
    repo: &RepoRef,
    repository: &str,
    issues: &HashMap<u64, Issue>,
    labels: &[(String, u64)],
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let label: Vec<u64> = labels
        .iter()
        .filter(|(name, _)| name == QUESTION_LABEL)
        .map(|(_, id)| *id)
        .collect();
    // Adresse web du dépôt, lue une fois et seulement s'il y a une question à
    // publier : sans elle, les liens restent relatifs au site Forgejo.
    let mut site: Option<(String, String)> = None;
    for q in store.questions(None)? {
        // Question publiée puis tranchée par le chef de projet (roue libre) :
        // son ticket est à fermer.
        let settled = q.answer.is_some();
        if settled
            && !(q.answered_by_manager
                && q.issue.and_then(|n| issues.get(&n)).is_some_and(|i| i.open))
        {
            continue;
        }
        let ticket = store.ticket(q.ticket)?;
        if ticket.repository.as_deref() != Some(repository) {
            continue;
        }
        let Some(number) = q.issue else {
            // Le chef de projet y répond d'abord, et à tout en roue libre.
            if !q.for_conductor || store.free_wheel() {
                continue;
            }
            if site.is_none() {
                site = Some(match forge.repository(repo).await {
                    Ok(info) if !info.html_url.is_empty() => (
                        info.html_url.trim_end_matches('/').to_string(),
                        info.default_branch,
                    ),
                    Ok(info) => (format!("/{}", info.full_name), info.default_branch),
                    Err(e) => {
                        warn!(error = %e, "liens des fichiers de la question impossibles");
                        (format!("/{repository}"), "main".to_string())
                    }
                });
            }
            let (web, branch) = site.as_ref().expect("adresse lue juste avant");
            let links = question_links(store, &ticket, web, branch)?;
            let (title, body) = question_issue(&q, &ticket, &links);
            let n = forge.create_issue(repo, &title, &body, &label).await?;
            // Le chef d'orchestre est le propriétaire du dépôt : la question lui revient.
            if let Err(e) = forge.set_assignees(repo, n, &[repo.owner.as_str()]).await {
                warn!(issue = n, error = %e, "question non assignée au chef d'orchestre");
            }
            store.set_question_issue(q.id, Some(n))?;
            store.add_note(
                ticket.id,
                &format!("Question pour le chef d'orchestre publiée dans Forgejo : #{n}"),
            )?;
            info!(
                ticket = ticket.id.0,
                issue = n,
                "question publiée dans Forgejo"
            );
            report.questions.push((q.id, n));
            continue;
        };
        let Some(issue) = issues.get(&number) else {
            // Supprimée dans Forgejo : republiée au prochain passage.
            store.set_question_issue(q.id, None)?;
            continue;
        };
        let answer = forge
            .comments(repo, number)
            .await?
            .into_iter()
            .filter(|c| !crate::framing::signed_by_an_agent(c))
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !answer.is_empty() {
            crate::questions::answer(store, q.id, &answer)?;
            forge
                .comment(
                    repo,
                    number,
                    &format!(
                        "Réponse transmise à l'agent {}, merci.\n\n---\n{}",
                        q.asked_by.title().to_lowercase(),
                        crate::framing::signature(orchestratix_core::Role::ProjectManager)
                    ),
                )
                .await?;
            if issue.open {
                forge
                    .update_issue(repo, number, &issue.title, &issue.body, false)
                    .await?;
            }
            report.answers.push(q.id);
        } else if settled {
            forge
                .comment(
                    repo,
                    number,
                    &format!(
                        "Le chef de projet a répondu, en mode roue libre : {}\n\nVous n'avez rien \
à faire.\n\n---\n{}",
                        q.answer.as_deref().unwrap_or_default(),
                        crate::framing::signature(orchestratix_core::Role::ProjectManager)
                    ),
                )
                .await?;
            forge
                .update_issue(repo, number, &issue.title, &issue.body, false)
                .await?;
        } else if !issue.open {
            crate::questions::answer(store, q.id, NO_ANSWER)?;
            report.answers.push(q.id);
        }
    }
    Ok(())
}

/// Liens Markdown vers les fichiers concernés par une question : les
/// modifications de la PR du ticket (ou sa branche de travail), les dossiers
/// de game design et d'architecture de son objectif, et les exigences.
/// `web` est l'adresse web du dépôt, `default_branch` sa branche principale.
fn question_links(
    store: &Store,
    ticket: &Ticket,
    web: &str,
    default_branch: &str,
) -> Result<String, StoreError> {
    let mut out = String::new();
    match (ticket.pull_request, ticket.branch.as_deref()) {
        (Some(n), _) => out.push_str(&format!(
            "- [Modifications de la PR #{n}]({web}/pulls/{n}/files)\n"
        )),
        (None, Some(b)) => out.push_str(&format!(
            "- [Branche de travail `{b}`]({web}/src/branch/{b})\n"
        )),
        (None, None) => {}
    }
    let objective = crate::dossier::objective_of(store, ticket.id)?;
    for kind in orchestratix_store::DossierKind::ALL {
        let Some(d) = store.dossier(kind, objective.id)? else {
            continue;
        };
        let spec = crate::dossier::spec(kind);
        let branch = match d.pull_request {
            Some(_) => crate::dossier::branch_of(spec, objective.id),
            None => default_branch.to_string(),
        };
        out.push_str(&format!(
            "- [{} (`{}`)]({web}/src/branch/{branch}/{})\n",
            crate::dossier::capitalize(spec.document),
            spec.path,
            spec.path
        ));
    }
    out.push_str(&format!(
        "- [Exigences (`{root}/`)]({web}/src/branch/{default_branch}/{root})\n",
        root = orchestratix_core::openspec::ROOT
    ));
    Ok(format!("**Fichiers concernés**\n\n{out}\n"))
}

/// Titre et texte du ticket Forgejo d'une question. Le titre commence par le
/// poste de l'agent, pour voir qui demande dès la liste des tickets ;
/// `links` ([`question_links`]) mène aux fichiers concernés.
fn question_issue(
    q: &orchestratix_store::Question,
    ticket: &Ticket,
    links: &str,
) -> (String, String) {
    const MAX: usize = 120;
    let text = format!("[{}] {}", q.asked_by.title(), one_line(&q.text));
    let title = if text.chars().count() <= MAX {
        text.clone()
    } else {
        format!(
            "{}…",
            text.chars().take(MAX - 1).collect::<String>().trim_end()
        )
    };
    let about = match ticket.issue {
        Some(n) => format!("#{n} « {} »", ticket.title),
        None => format!("le ticket {} « {} »", ticket.reference(), ticket.title),
    };
    let role = q.asked_by.title().to_lowercase();
    let body = format!(
        "{}\n\nQuestion de l'agent {role} sur {about}.\n\n{links}\
Répondez en commentaire : la réponse est transmise à l'agent, puis ce ticket est fermé. \
L'équipe continue le reste en attendant. Fermer le ticket sans répondre laisse l'agent faire \
au mieux.\n\n---\n{}\n{QUESTION_MARKER}{} -->",
        q.text.trim(),
        crate::framing::signature(q.asked_by),
        q.id.0
    );
    (title, body)
}

/// Crée les étiquettes d'Orchestratix qui manquent dans le dépôt (aussi à
/// la création d'un projet).
pub async fn ensure_labels(
    forge: &ForgejoClient,
    repo: &RepoRef,
) -> Result<Vec<(String, u64)>, ForgejoError> {
    let existing = forge.labels(repo).await?;
    let mut wanted: Vec<(String, &str, &str, bool)> = TicketStatus::ALL
        .iter()
        .map(|s| {
            let color = match s {
                TicketStatus::New => "#c2e0c6",
                TicketStatus::Planned => "#bfd4f2",
                TicketStatus::InProgress => "#fbca04",
                TicketStatus::Blocked => "#d93f0b",
                TicketStatus::InReview => "#5319e7",
                TicketStatus::Done => "#0e8a16",
                TicketStatus::Abandoned => "#cccccc",
            };
            (status_label(*s), color, status_description(*s), true)
        })
        .collect();
    wanted.push((
        ANOMALY_LABEL.into(),
        "#b60205",
        "Anomalie remontée par les tests, traitée en priorité par le responsable dev",
        false,
    ));
    wanted.push((
        GOAL_LABEL.into(),
        "#1d76db",
        "Objectif découpé en tickets par le chef de projet",
        false,
    ));
    wanted.push((
        TESTS_LABEL.into(),
        "#e99695",
        "Rédaction des tests par le testeur avant le code (TDD) : bloque la tâche jusqu'à ce que les tests soient écrits",
        false,
    ));
    wanted.push((
        TASK_LABEL.into(),
        "#006b75",
        "À importer comme tâche directe, sans découpage",
        false,
    ));
    wanted.push((
        QUESTION_LABEL.into(),
        "#d876e3",
        "Question d'un agent au chef d'orchestre : répondre en commentaire, la réponse est transmise à l'agent",
        false,
    ));
    wanted.push((
        crate::validation::VALIDATION_LABEL.into(),
        "#0052cc",
        "Décision du chef d'orchestre (dossier, cahier des charges, recette) : « OK » en commentaire pour valider, sinon vos remarques",
        false,
    ));
    let mut out = Vec::new();
    for (name, color, description, exclusive) in wanted {
        let id = match existing.iter().find(|l| l.name == name) {
            Some(l) => {
                if l.description != description {
                    forge
                        .update_label_description(repo, l.id, description)
                        .await?;
                }
                l.id
            }
            None => {
                forge
                    .create_label(repo, &name, color, description, exclusive)
                    .await?
                    .id
            }
        };
        out.push((name, id));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_label_has_a_short_definition() {
        for s in TicketStatus::ALL {
            let d = status_description(s);
            assert!(!d.is_empty() && d.chars().count() <= 200, "{s:?}");
        }
    }

    #[test]
    fn imported_issue_keeps_checklist_as_criteria() {
        let mut store = Store::open_in_memory().unwrap();
        let issue = Issue {
            number: 12,
            title: "Ajouter un menu".into(),
            body: "Un menu au lancement.\n\n- [ ] Un bouton Jouer\n- [x] Un bouton Quitter\n"
                .into(),
            open: true,
            labels: vec![TASK_LABEL.into()],
            author: "hugo".into(),
        };
        let id = import(&mut store, "hugo/jeu", &issue).unwrap();
        let t = store.ticket(id).unwrap();
        assert!(!t.goal);
        assert_eq!(t.issue, Some(12));
        assert_eq!(t.status(), TicketStatus::Planned);
        assert_eq!(t.description, "Un menu au lancement.");
        assert_eq!(
            t.acceptance_criteria,
            ["Un bouton Jouer", "Un bouton Quitter"]
        );

        let goal = Issue {
            number: 13,
            labels: vec![],
            body: String::new(),
            title: "Un pong".into(),
            ..issue
        };
        let id = import(&mut store, "hugo/jeu", &goal).unwrap();
        let g = store.ticket(id).unwrap();
        assert!(g.goal);
        assert_eq!(g.description, "Un pong");

        let numbers = HashMap::from([(g.id, 13)]);
        let body = render(&store, &g, &numbers).unwrap();
        assert!(body.contains(MARKER));
    }

    #[tokio::test]
    async fn questions_become_forgejo_tickets_assigned_to_conductor() {
        use orchestratix_core::Role;
        use serde_json::json;
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues"))
            .and(body_partial_json(json!({"labels": [42]})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 9})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/repos/hugo/cb/issues/9"))
            .and(body_partial_json(json!({"assignees": ["hugo"]})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let forge = ForgejoClient::new(&server.uri(), "t");
        let repo = RepoRef::parse("hugo/cb").unwrap();
        let labels = vec![(QUESTION_LABEL.to_string(), 42)];
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                description: "La balle rebondit.".into(),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        let q = crate::questions::record(
            &mut store,
            Role::Developer,
            t.id,
            &["Quelle vitesse ?".into()],
        )
        .unwrap();
        let mut report = SyncReport::default();
        let none = HashMap::new();
        // Pas encore transmise par le chef de projet : rien n'est publié.
        sync_questions(
            &forge,
            &mut store,
            &repo,
            "hugo/cb",
            &none,
            &labels,
            &mut report,
        )
        .await
        .unwrap();
        assert!(report.questions.is_empty());
        store.escalate_question(q[0].id).unwrap();
        sync_questions(
            &forge,
            &mut store,
            &repo,
            "hugo/cb",
            &none,
            &labels,
            &mut report,
        )
        .await
        .unwrap();
        assert_eq!(report.questions, [(q[0].id, 9)]);
        assert_eq!(store.question(q[0].id).unwrap().reference(), "#9");
        // Pas encore de réponse : le ticket attend, l'équipe continue.
        assert!(crate::questions::waiting(&store, t.id).unwrap());

        // Le chef d'orchestre répond en commentaire : la réponse passe à l'agent, le
        // ticket Forgejo est fermé.
        let (title, body) = question_issue(&store.question(q[0].id).unwrap(), &t, "");
        assert!(body.contains(QUESTION_MARKER));
        assert_eq!(title, "[Développeur] Quelle vitesse ?");
        let issue = Issue {
            number: 9,
            title,
            body,
            open: true,
            labels: vec![QUESTION_LABEL.into()],
            author: "chef-de-projet".into(),
        };
        let issues = HashMap::from([(9, issue.clone())]);
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/issues/9/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"body": "300 pixels par seconde"}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues/9/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/repos/hugo/cb/issues/9"))
            .and(body_partial_json(json!({"state": "closed"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let mut report = SyncReport::default();
        sync_questions(
            &forge,
            &mut store,
            &repo,
            "hugo/cb",
            &issues,
            &labels,
            &mut report,
        )
        .await
        .unwrap();
        assert_eq!(report.answers, [q[0].id]);
        assert!(!crate::questions::waiting(&store, t.id).unwrap());
        assert!(
            store
                .ticket(t.id)
                .unwrap()
                .description
                .contains("300 pixels par seconde")
        );
        // Les métriques gardent la question de dev (spécification à revoir).
        assert_eq!(crate::questions::work_questions(&store).unwrap(), 1);
    }

    #[test]
    fn a_question_names_its_agent_and_links_the_files_concerned() {
        use orchestratix_core::Role;
        use orchestratix_store::DossierKind;
        let mut store = Store::open_in_memory().unwrap();
        let goal = store
            .create_ticket(NewTicket {
                title: "Casse-briques".into(),
                goal: true,
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        store
            .propose_dossier(
                DossierKind::Architecture,
                goal.id,
                "hugo/cb",
                "# Archi",
                Some(4),
            )
            .unwrap();
        let mut t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                parent: Some(goal.id),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        t.branch = Some("dev-balle".into());
        t.pull_request = Some(12);
        store.update(&t).unwrap();
        let q = crate::questions::record(
            &mut store,
            Role::Developer,
            t.id,
            &["Quelle vitesse ?".into()],
        )
        .unwrap();
        let web = "http://f/hugo/cb";
        let links = question_links(&store, &t, web, "main").unwrap();
        let (title, body) = question_issue(&q[0], &t, &links);
        // Le poste de l'agent se voit dès la liste des tickets Forgejo.
        assert_eq!(title, "[Développeur] Quelle vitesse ?");
        // Liens directs : modifications de la PR, dossier d'architecture de
        // l'objectif (encore dans sa PR), exigences.
        assert!(body.contains("**Fichiers concernés**"));
        assert!(body.contains(&format!("{web}/pulls/12/files")));
        let archi = crate::dossier::spec(DossierKind::Architecture);
        assert!(body.contains(&format!(
            "{web}/src/branch/{}/{}",
            crate::dossier::branch_of(archi, goal.id),
            archi.path
        )));
        assert!(body.contains(&format!(
            "{web}/src/branch/main/{}",
            orchestratix_core::openspec::ROOT
        )));

        // Sans PR, la branche de travail ; sans dossier, pas de lien vers lui.
        t.pull_request = None;
        t.parent = None;
        store.update(&t).unwrap();
        let links = question_links(&store, &t, web, "main").unwrap();
        assert!(links.contains(&format!("{web}/src/branch/dev-balle")));
        assert!(!links.contains("/pulls/"));
        assert!(!links.contains(archi.path));
    }

    #[tokio::test]
    async fn a_published_question_settled_by_the_manager_is_closed() {
        use orchestratix_core::Role;
        use serde_json::json;
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let comments = "/api/v1/repos/hugo/cb/issues/5/comments";
        Mock::given(method("GET"))
            .and(path(comments))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(comments))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/repos/hugo/cb/issues/5"))
            .and(body_partial_json(json!({"state": "closed"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let forge = ForgejoClient::new(&server.uri(), "t");
        let repo = RepoRef::parse("hugo/cb").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.set_free_wheel(true);
        let t = store
            .create_ticket(NewTicket {
                title: "Score".into(),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        let texts = ["Police ?".to_string(), "Couleur ?".to_string()];
        let q = crate::questions::record(&mut store, Role::Tester, t.id, &texts).unwrap();
        store.set_question_issue(q[0].id, Some(5)).unwrap();
        crate::questions::answer_as_manager(&mut store, q[0].id, "Celle de Godot").unwrap();
        // L'autre, même transmise, n'est pas publiée en roue libre.
        store.escalate_question(q[1].id).unwrap();
        let issue = |open| {
            HashMap::from([(
                5,
                Issue {
                    number: 5,
                    title: "Police ?".into(),
                    body: String::new(),
                    open,
                    labels: vec![QUESTION_LABEL.into()],
                    author: "chef-de-projet".into(),
                },
            )])
        };
        // Fermée au premier passage, plus touchée ensuite.
        for open in [true, false] {
            let mut report = SyncReport::default();
            sync_questions(
                &forge,
                &mut store,
                &repo,
                "hugo/cb",
                &issue(open),
                &[],
                &mut report,
            )
            .await
            .unwrap();
            assert!(report.questions.is_empty());
        }
    }

    #[tokio::test]
    async fn a_question_closed_without_answer_does_not_block() {
        use orchestratix_core::Role;
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/issues/5/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"body": "Réponse transmise à l'agent testeur, merci.\n\n---\nAgent chef de projet d'Orchestratix."}
            ])))
            .mount(&server)
            .await;
        let forge = ForgejoClient::new(&server.uri(), "t");
        let repo = RepoRef::parse("hugo/cb").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Score".into(),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        let q =
            crate::questions::record(&mut store, Role::Tester, t.id, &["Police ?".into()]).unwrap();
        store.set_question_issue(q[0].id, Some(5)).unwrap();
        let issue = Issue {
            number: 5,
            title: "Police ?".into(),
            body: String::new(),
            open: false,
            labels: vec![QUESTION_LABEL.into()],
            author: "chef-de-projet".into(),
        };
        let issues = HashMap::from([(5, issue)]);
        let mut report = SyncReport::default();
        sync_questions(
            &forge,
            &mut store,
            &repo,
            "hugo/cb",
            &issues,
            &[],
            &mut report,
        )
        .await
        .unwrap();
        assert_eq!(report.answers, [q[0].id]);
        assert_eq!(
            store.question(q[0].id).unwrap().answer.as_deref(),
            Some(NO_ANSWER)
        );
    }
}
