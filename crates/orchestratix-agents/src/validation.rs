//! Validations du chef d'orchestre en tickets Forgejo.
//!
//! Tout ce que le chef d'orchestre doit décider devient un ticket Forgejo à
//! l'étiquette `validation`, qui lui est assigné (il est le propriétaire du
//! dépôt) et qui garde la trace de sa décision :
//!
//! - un **dossier** (game design, architecture) approuvé par le chef de
//!   projet : le ticket renvoie à sa PR ;
//! - le **cahier des charges** d'un objectif (exigences relues) ;
//! - la **recette** d'une version prête : les démonstrations à jouer, puis la
//!   livraison.
//!
//! Le chef d'orchestre répond en commentaire :
//!
//! - un commentaire qui commence par « OK » ou « Validé » valide (fermer le
//!   ticket sans commentaire aussi) : Orchestratix fusionne la PR du
//!   dossier, valide les exigences ou livre la version ;
//! - tout autre commentaire est un refus, avec ses remarques : l'agent
//!   concerné reprend son travail, et un nouveau ticket arrive quand c'est
//!   de nouveau prêt. Les exigences citées (`EXG-3`) sont les seules à
//!   reprendre ; pour la recette, une ligne `TST-4 KO : …` par démonstration
//!   ratée ouvre une anomalie (`TST-4 OK` note une démonstration réussie).
//!
//! Chaque ticket donne les liens des fichiers à relire. Orchestratix répond
//! dans le ticket (commentaire signé par un agent), puis le ferme : toute
//! nouvelle demande part dans un nouveau ticket, qui renvoie au précédent. Rien d'autre ne bloque l'équipe pendant l'attente : seule la
//! suite de l'objectif concerné attend.

//!
//! En roue libre ([`Store::free_wheel`]), le chef de projet valide lui-même.
//! Chaque décision laisse un ticket déjà fermé, sans personne d'assigné, pour
//! en garder la trace.

use std::collections::HashMap;

use orchestratix_core::{
    Priority, RequirementId, RequirementStatus, Role, TicketId, TicketStatus, VerificationId,
};
use orchestratix_forgejo::{ForgejoClient, Issue, RepoRef};
use orchestratix_store::{DossierKind, NewTicket, Store, Validation, ValidationKind};
use tracing::{info, warn};

use crate::framing::{signature, signed_by_an_agent};
use crate::sync::SyncError;

/// Étiquette des tickets de validation du chef d'orchestre.
pub const VALIDATION_LABEL: &str = "validation";
/// Marqueur caché des tickets de validation.
pub(crate) const VALIDATION_MARKER: &str = "<!-- orchestratix validation=";

/// Décision du chef d'orchestre lue dans un commentaire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Validé.
    Approve,
    /// Refusé, avec les remarques.
    Refuse(String),
}

/// Qui a pris une décision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decider {
    /// Le chef d'orchestre, dans son ticket.
    Conductor,
    /// Le chef de projet, en roue libre.
    Manager,
}

impl Decider {
    /// Nom, à l'intérieur d'une phrase.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Decider::Conductor => "le chef d'orchestre",
            Decider::Manager => "le chef de projet (roue libre)",
        }
    }
}

/// Mots qui valident quand le commentaire commence par eux.
const APPROVALS: [&str; 10] = [
    "ok",
    "okay",
    "valide",
    "validé",
    "validée",
    "je valide",
    "approuvé",
    "approuve",
    "oui",
    "👍",
];

/// Lit la décision d'un commentaire du chef d'orchestre.
pub fn parse_decision(text: &str) -> Decision {
    let lower = text.trim().to_lowercase();
    let approved = APPROVALS.iter().any(|w| {
        lower
            .strip_prefix(w)
            .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric()))
    });
    if approved {
        Decision::Approve
    } else {
        Decision::Refuse(text.trim().to_string())
    }
}

/// Résultats de démonstration notés dans un commentaire de recette : lignes
/// `TST-4 OK` ou `TST-4 KO : ce qui ne va pas`.
pub fn parse_results(text: &str) -> Vec<(VerificationId, bool, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let upper = line.to_uppercase();
        let Some(at) = upper.find("TST-") else {
            continue;
        };
        let digits: String = upper[at + 4..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let Ok(n) = digits.parse::<u64>() else {
            continue;
        };
        let rest = &line[at + 4 + digits.len()..];
        let words: Vec<String> = rest
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let passed = match words.first().map(String::as_str) {
            Some("ok" | "réussie" | "réussi" | "oui") => true,
            Some("ko" | "échec" | "raté" | "ratée" | "non") => false,
            _ => continue,
        };
        let reason = rest
            .split_once(':')
            .map(|(_, r)| r.trim().to_string())
            .unwrap_or_default();
        out.push((VerificationId(n), passed, reason));
    }
    out
}

/// Ce qui attend la décision du chef d'orchestre dans un dépôt.
#[derive(Debug, Clone)]
struct Pending {
    kind: ValidationKind,
    /// Numéro interne de l'objectif, ou version.
    subject: String,
    /// Objectif concerné (son journal reçoit les notes).
    objective: Option<TicketId>,
    title: String,
    /// Texte du ticket ; [`FILES_SLOT`] y marque la place des liens vers
    /// les fichiers à relire.
    body: String,
    /// Fichiers à relire.
    files: Files,
}

/// Fichiers à relire d'une validation.
#[derive(Debug, Clone)]
enum Files {
    /// Document d'un dossier : sur la branche de sa PR (ou la branche
    /// principale sans PR).
    Dossier {
        branch: Option<String>,
        path: String,
        pull_request: Option<u64>,
    },
    /// Documents du projet publiés sur la branche principale : chemins
    /// exacts, ou dossiers (terminés par « / »).
    Published(Vec<String>),
}

/// Place des liens vers les fichiers à relire dans le texte d'un ticket.
const FILES_SLOT: &str = "@FICHIERS_A_RELIRE@";

fn dossier_kind(kind: ValidationKind) -> Option<DossierKind> {
    match kind {
        ValidationKind::Architecture => Some(DossierKind::Architecture),
        ValidationKind::GameDesign => Some(DossierKind::GameDesign),
        _ => None,
    }
}

fn objective_of(subject: &str) -> Option<TicketId> {
    subject.parse().ok().map(TicketId)
}

const HOW_TO: &str = "**Votre décision**, en commentaire :\n\
- « OK » ou « Validé » pour valider (fermer ce ticket sans commentaire valide aussi) ;\n\
- sinon, écrivez ce qui ne va pas : ce commentaire part à l'agent concerné, qui reprend son \
travail, et un nouveau ticket de validation arrivera quand ce sera prêt.";

/// Rappel en fin de chaque ticket de validation (demande du chef d'orchestre).
pub(crate) const REMINDER: &str = "> **Pour valider : écrivez « OK » en commentaire.** Tout autre commentaire est un refus avec vos remarques.";

/// Tout ce qui attend le chef d'orchestre dans un dépôt, d'après la base.
fn pending(store: &Store, repository: &str) -> Result<Vec<Pending>, SyncError> {
    let mut out = Vec::new();
    for kind in [ValidationKind::GameDesign, ValidationKind::Architecture] {
        let dk = dossier_kind(kind).expect("sorte de dossier");
        let spec = crate::dossier::spec(dk);
        for id in crate::dossier::awaiting_conductor(store, dk)? {
            let Some(d) = store.dossier(dk, id)? else {
                continue;
            };
            if d.repository != repository {
                continue;
            }
            let goal = store.ticket(id)?;
            let place = match d.pull_request {
                Some(n) => format!(
                    "Le document est dans la PR #{n} : Orchestratix la fusionne si vous validez."
                ),
                None => "Le document est déjà sur la branche principale.".to_string(),
            };
            out.push(Pending {
                kind,
                subject: id.0.to_string(),
                objective: Some(id),
                title: format!("Valider {} : {}", spec.subject, goal.title),
                body: format!(
                    "{} de l'objectif {} « {} », écrit par {} et approuvé par le chef de \
projet. Si vous validez, {}.\n\n{place}\n\n{FILES_SLOT}<details><summary>Lire le document</summary>\n\n{}\n\n\
</details>\n\n{HOW_TO}",
                    crate::dossier::capitalize(spec.document),
                    goal.reference(),
                    goal.title,
                    spec.author_name,
                    spec.next,
                    d.content.trim()
                ),
                files: Files::Dossier {
                    branch: d
                        .pull_request
                        .map(|_| crate::dossier::branch_of(spec, id)),
                    path: spec.path.to_string(),
                    pull_request: d.pull_request,
                },
            });
        }
    }
    for (id, phase) in crate::framing::framed_goals(store)? {
        if !matches!(phase, crate::framing::Phase::AwaitingBaseline(_)) {
            continue;
        }
        let goal = store.ticket(id)?;
        if goal.repository.as_deref() != Some(repository) {
            continue;
        }
        out.push(Pending {
            kind: ValidationKind::Requirements,
            subject: id.0.to_string(),
            objective: Some(id),
            title: format!("Valider le cahier des charges : {}", goal.title),
            body: format!(
                "Exigences de l'objectif {} « {} », écrites par le chef de projet et relues \
par le responsable qualité. Si vous validez, elles deviennent la référence : l'architecte, \
les responsables dev et test partent d'elles.\n\n{FILES_SLOT}{}\n{HOW_TO}\n\nPour ne faire reprendre que \
certaines exigences, citez-les (par exemple « EXG-003 : trop vague, donner la vitesse »).",
                goal.reference(),
                goal.title,
                crate::framing::reviewed_list(store, id)?
            ),
            files: Files::Published(requirement_files(store, id)?),
        });
    }
    let versions = crate::release::ready_versions(store, repository).map_err(release_error)?;
    for a in versions {
        let mut demos = String::new();
        for v in a
            .demonstrations
            .iter()
            .filter(|v| a.audit.demonstrations.contains(&v.id))
        {
            demos.push_str(&format!(
                "- **{}** {}\n  - Procédure : {}\n  - Réussie si : {}\n",
                v.id,
                v.title,
                v.procedure.trim(),
                v.success_criterion.trim()
            ));
        }
        if demos.is_empty() {
            demos = "Aucune démonstration à jouer : tout a été vérifié par les tests.\n".into();
        }
        out.push(Pending {
            kind: ValidationKind::Acceptance,
            subject: a.version.clone(),
            objective: None,
            title: format!("Recette de la version {}", a.version),
            body: format!(
                "La version {} est prête : l'audit du responsable qualité ne trouve plus rien \
à redire. Jouez les démonstrations, puis donnez votre décision. Si vous validez, \
Orchestratix livre la version (journal des versions, étiquette git et release).\n\n\
{FILES_SLOT}**Démonstrations à jouer**\n\n{demos}\n{HOW_TO}\n\nPour une démonstration ratée, écrivez une \
ligne « TST-004 KO : ce qui ne va pas » : une anomalie est ouverte pour l'équipe. \
« TST-004 OK » note une démonstration réussie.",
                a.version
            ),
            files: Files::Published(vec![
                format!("{}/{}/", orchestratix_core::openspec::CHANGES_DIR, a.version),
                orchestratix_core::documents::VERIFICATION_PLAN_PATH.to_string(),
                orchestratix_core::documents::MATRIX_PATH.to_string(),
            ]),
        });
    }
    Ok(out)
}

/// Dossiers OpenSpec où sont publiées les exigences relues d'un objectif :
/// celui de chaque version, et celui des exigences pas encore rangées.
fn requirement_files(store: &Store, goal: TicketId) -> Result<Vec<String>, SyncError> {
    use orchestratix_core::openspec::{CHANGES_DIR, UNPLANNED};
    let mut out = vec![format!("{CHANGES_DIR}/{UNPLANNED}/")];
    for r in crate::framing::requirements_of(store, goal)? {
        if r.status != RequirementStatus::Reviewed {
            continue;
        }
        if let Some(v) = r.version {
            let dir = format!("{CHANGES_DIR}/{v}/");
            if !out.contains(&dir) {
                out.push(dir);
            }
        }
    }
    Ok(out)
}

/// Liens Markdown vers les fichiers à relire, au mieux : sans Forgejo
/// joignable, le ticket part sans eux plutôt que d'attendre. Les documents
/// du projet sont d'abord publiés, pour que les liens montrent l'état à
/// valider.
async fn file_links(
    forge: &ForgejoClient,
    store: &Store,
    repo: &RepoRef,
    repository: &str,
    files: &Files,
) -> String {
    let info = match forge.repository(repo).await {
        Ok(i) => i,
        Err(e) => {
            warn!(error = %e, "liens des fichiers à relire impossibles");
            return String::new();
        }
    };
    let web = if info.html_url.is_empty() {
        format!("/{}", info.full_name)
    } else {
        info.html_url.trim_end_matches('/').to_string()
    };
    let link =
        |branch: &str, path: &str| format!("- [`{path}`]({web}/src/branch/{branch}/{path})\n");
    let mut out = String::new();
    match files {
        Files::Dossier {
            branch,
            path,
            pull_request,
        } => {
            out.push_str(&link(
                branch.as_deref().unwrap_or(&info.default_branch),
                path,
            ));
            if let Some(n) = pull_request {
                out.push_str(&format!(
                    "- [Modifications de la PR #{n}]({web}/pulls/{n}/files)\n"
                ));
            }
        }
        Files::Published(wanted) => {
            if let Err(e) = crate::documents::publish(forge, store, repository).await {
                warn!(error = %e, "documents du projet pas publiés avant la validation");
            }
            let tree = match forge.tree(repo, &info.default_branch).await {
                Ok(t) => t,
                Err(e) => {
                    warn!(error = %e, "liens des fichiers à relire impossibles");
                    return String::new();
                }
            };
            let mut paths: Vec<&str> = tree
                .iter()
                .map(|f| f.path.as_str())
                .filter(|p| {
                    wanted.iter().any(|w| {
                        if w.ends_with('/') {
                            p.starts_with(w.as_str())
                        } else {
                            p == w
                        }
                    })
                })
                .collect();
            paths.sort_unstable();
            for p in paths {
                out.push_str(&link(&info.default_branch, p));
            }
        }
    }
    if out.is_empty() {
        out
    } else {
        format!("**Fichiers à relire**\n\n{out}\n")
    }
}

/// Rappel du ticket précédent sur le même sujet, quand celui-ci le
/// remplace après un refus.
fn follow_up(
    store: &Store,
    repository: &str,
    kind: ValidationKind,
    subject: &str,
) -> Result<String, SyncError> {
    let previous = store
        .validations(Some(repository), false)?
        .into_iter()
        .rev()
        .find(|v| !v.open && v.kind == kind && v.subject == subject && v.decision != "sans objet");
    Ok(match previous {
        Some(v) if v.decision != "validé" => {
            let said: String = v.decision.chars().take(300).collect();
            format!(
                "Fait suite au ticket #{}, où vous aviez écrit : « {} ». Votre remarque a été prise en compte.\n\n",
                v.issue,
                said.trim()
            )
        }
        _ => String::new(),
    })
}

fn release_error(e: crate::release::ReleaseError) -> SyncError {
    match e {
        crate::release::ReleaseError::Store(e) => SyncError::Store(e),
        crate::release::ReleaseError::Forge(e) => SyncError::Forge(e),
        other => SyncError::Repository(other.to_string()),
    }
}

/// Suite d'une décision : le ticket est fermé avec ce message. Une nouvelle
/// demande au chef d'orchestre part toujours dans un nouveau ticket (plus
/// facile à suivre qu'une longue suite de commentaires).
enum Applied {
    Closed(String),
}

/// Publie les tickets de validation d'un dépôt et applique les décisions du
/// chef d'orchestre. Renvoie ce qui s'est passé, phrase par phrase.
pub(crate) async fn sync_validations(
    forge: &ForgejoClient,
    store: &mut Store,
    repo: &RepoRef,
    repository: &str,
    issues: &HashMap<u64, Issue>,
    labels: &[(String, u64)],
) -> Result<Vec<String>, SyncError> {
    let label: Vec<u64> = labels
        .iter()
        .filter(|(name, _)| name == VALIDATION_LABEL)
        .map(|(_, id)| *id)
        .collect();
    let pending = pending(store, repository)?;
    let mut events = Vec::new();

    // Tickets devenus sans objet (objectif abandonné, état changé à la main…).
    for v in store.validations(Some(repository), true)? {
        if pending
            .iter()
            .any(|p| p.kind == v.kind && p.subject == v.subject)
        {
            continue;
        }
        if issues.get(&v.issue).is_some_and(|i| i.open) {
            let issue = &issues[&v.issue];
            forge
                .comment(
                    repo,
                    v.issue,
                    &signed("Plus rien à décider ici : la situation a changé entre-temps."),
                )
                .await?;
            forge
                .update_issue(repo, v.issue, &issue.title, &issue.body, false)
                .await?;
        }
        store.close_validation(v.id, "sans objet")?;
    }

    for p in pending {
        let open = store.open_validation(repository, p.kind, &p.subject)?;
        if store.free_wheel() && !answered(forge, repo, issues, open.as_ref()).await? {
            events.push(
                decide_alone(forge, store, (repo, repository), p, open, issues, &label).await?,
            );
            continue;
        }
        let Some(v) = open else {
            let links = file_links(forge, store, repo, repository, &p.files).await;
            let body = format!(
                "{}{}\n\n{REMINDER}\n\n---\n{}\n{VALIDATION_MARKER}{} -->",
                follow_up(store, repository, p.kind, &p.subject)?,
                p.body.replace(FILES_SLOT, &links),
                signature(Role::ProjectManager),
                p.subject
            );
            let n = forge.create_issue(repo, &p.title, &body, &label).await?;
            if let Err(e) = forge.set_assignees(repo, n, &[repo.owner.as_str()]).await {
                warn!(issue = n, error = %e, "validation non assignée au chef d'orchestre");
            }
            store.record_validation(repository, p.kind, &p.subject, n)?;
            if let Some(id) = p.objective {
                store.add_note(
                    id,
                    &format!(
                        "Ticket de validation pour le chef d'orchestre publié dans Forgejo : #{n}"
                    ),
                )?;
            }
            info!(issue = n, subject = %p.subject, "validation publiée dans Forgejo");
            events.push(format!("{} : ticket de validation #{n} publié", p.title));
            continue;
        };
        let Some(issue) = issues.get(&v.issue) else {
            // Supprimé dans Forgejo : republié au prochain passage.
            store.close_validation(v.id, "ticket supprimé dans Forgejo")?;
            continue;
        };
        let comments = forge.comments(repo, v.issue).await?;
        let text = latest_human_comments(&comments);
        let decision = if !text.is_empty() {
            parse_decision(&text)
        } else if !issue.open {
            Decision::Approve
        } else {
            continue;
        };
        match apply(
            forge,
            store,
            repository,
            &p,
            (Decider::Conductor, &decision),
            &text,
        )
        .await
        {
            Ok(Applied::Closed(message)) => {
                forge.comment(repo, v.issue, &signed(&message)).await?;
                if issue.open {
                    forge
                        .update_issue(repo, v.issue, &issue.title, &issue.body, false)
                        .await?;
                }
                let kept = match &decision {
                    Decision::Approve => "validé".to_string(),
                    Decision::Refuse(r) => r.clone(),
                };
                store.close_validation(v.id, &kept)?;
                events.push(format!("{} (#{}) : {message}", p.title, v.issue));
            }
            Err(e) => {
                // La décision reste dans le ticket : nouvel essai au prochain passage.
                warn!(issue = v.issue, error = %e, "décision du chef d'orchestre pas encore appliquée");
                events.push(format!(
                    "{} (#{}) : décision pas encore appliquée ({e}), nouvel essai au prochain passage",
                    p.title, v.issue
                ));
            }
        }
    }
    Ok(events)
}

/// Vrai si le chef d'orchestre a déjà décidé dans le ticket de validation :
/// sa décision passe avant celle du chef de projet.
async fn answered(
    forge: &ForgejoClient,
    repo: &RepoRef,
    issues: &HashMap<u64, Issue>,
    open: Option<&Validation>,
) -> Result<bool, SyncError> {
    let Some(issue) = open.and_then(|v| issues.get(&v.issue)) else {
        return Ok(false);
    };
    Ok(
        !issue.open
            || !latest_human_comments(&forge.comments(repo, issue.number).await?).is_empty(),
    )
}

/// Roue libre : le chef de projet valide sans attendre. La trace est un
/// ticket fermé : celui qui attendait déjà, sinon un nouveau. Renvoie ce qui
/// s'est passé.
async fn decide_alone(
    forge: &ForgejoClient,
    store: &mut Store,
    (repo, repository): (&RepoRef, &str),
    mut p: Pending,
    open: Option<Validation>,
    issues: &HashMap<u64, Issue>,
    label: &[u64],
) -> Result<String, SyncError> {
    let decided = (Decider::Manager, &Decision::Approve);
    let message = match apply(forge, store, repository, &p, decided, "").await {
        Ok(Applied::Closed(m)) => m,
        Err(e) => {
            warn!(subject = %p.subject, error = %e, "décision en roue libre pas encore appliquée");
            return Ok(format!(
                "{} : décision du chef de projet pas encore appliquée ({e}), nouvel essai au \
prochain passage",
                p.title
            ));
        }
    };
    let notice = format!(
        "**Validé par le chef de projet, en mode roue libre.** {message}\n\nVous n'avez rien à \
faire. Si ce choix ne vous convient pas, ouvrez un ticket qui dit quoi changer."
    );
    // La décision est prise : une trace impossible à écrire ne l'annule pas.
    let traced: Result<u64, SyncError> = async {
        if let Some(v) = &open {
            store.close_validation(v.id, "validé")?;
            if let Some(issue) = issues.get(&v.issue) {
                forge.comment(repo, v.issue, &signed(&notice)).await?;
                forge
                    .update_issue(repo, v.issue, &issue.title, &issue.body, false)
                    .await?;
            }
            return Ok(v.issue);
        }
        if let Files::Dossier { branch, .. } = &mut p.files {
            // La PR vient d'être fusionnée, sa branche n'existe plus.
            *branch = None;
        }
        let links = file_links(forge, store, repo, repository, &p.files).await;
        let request = p.body.split(HOW_TO).next().unwrap_or_default();
        let body = format!(
            "{notice}\n\n## La demande, telle qu'elle vous aurait été présentée\n\n{}\n\n---\n{}\n{VALIDATION_MARKER}{} -->",
            request.replace(FILES_SLOT, &links).trim_end(),
            signature(Role::ProjectManager),
            p.subject
        );
        let n = forge.create_issue(repo, &p.title, &body, label).await?;
        let v = store.record_validation(repository, p.kind, &p.subject, n)?;
        store.close_validation(v.id, "validé")?;
        forge.update_issue(repo, n, &p.title, &body, false).await?;
        Ok(n)
    }
    .await;
    Ok(match traced {
        Ok(n) => format!("{} (#{n}) : validé en roue libre. {message}", p.title),
        Err(e) => {
            warn!(subject = %p.subject, error = %e, "trace de la décision impossible");
            format!("{} : validé en roue libre. {message}", p.title)
        }
    })
}

/// Commentaires du chef d'orchestre écrits depuis la dernière réponse d'un
/// agent.
fn latest_human_comments(comments: &[String]) -> String {
    let start = comments
        .iter()
        .rposition(|c| signed_by_an_agent(c))
        .map_or(0, |i| i + 1);
    comments[start..]
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn signed(text: &str) -> String {
    format!("{text}\n\n---\n{}", signature(Role::ProjectManager))
}

async fn apply(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
    p: &Pending,
    (by, decision): (Decider, &Decision),
    text: &str,
) -> Result<Applied, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(dk) = dossier_kind(p.kind) {
        let id = objective_of(&p.subject).ok_or("objectif inconnu")?;
        let spec = crate::dossier::spec(dk);
        let message = match decision {
            Decision::Approve => {
                let done = crate::dossier::approve(forge, store, spec, id, by).await?;
                if !text.is_empty() {
                    store.add_note(id, &format!("Remarque du chef d'orchestre : {text}"))?;
                }
                done
            }
            Decision::Refuse(reason) => crate::dossier::reject(store, spec, id, reason)?,
        };
        return Ok(Applied::Closed(message));
    }
    match p.kind {
        ValidationKind::Requirements => {
            let id = objective_of(&p.subject).ok_or("objectif inconnu")?;
            Ok(Applied::Closed(decide_requirements(
                store, id, by, decision,
            )?))
        }
        ValidationKind::Acceptance => {
            decide_acceptance(forge, store, repository, &p.subject, (by, decision), text).await
        }
        _ => unreachable!("dossiers traités plus haut"),
    }
}

fn decide_requirements(
    store: &mut Store,
    goal: TicketId,
    by: Decider,
    decision: &Decision,
) -> Result<String, orchestratix_store::StoreError> {
    let reviewed: Vec<RequirementId> = crate::framing::requirements_of(store, goal)?
        .into_iter()
        .filter(|r| r.status == RequirementStatus::Reviewed)
        .map(|r| r.id)
        .collect();
    match decision {
        Decision::Approve => {
            for id in &reviewed {
                store.set_requirement_status(*id, RequirementStatus::Baselined, None)?;
            }
            store.add_note(
                goal,
                &format!(
                    "{} a validé le cahier des charges ({} exigence(s))",
                    crate::dossier::capitalize(by.name()),
                    reviewed.len()
                ),
            )?;
            Ok(format!(
                "Cahier des charges validé ({} exigence(s)) : il devient la référence, le chef \
de projet range les exigences en versions.",
                reviewed.len()
            ))
        }
        Decision::Refuse(reason) => {
            let cited: Vec<RequirementId> = reason
                .split(|c: char| !(c.is_alphanumeric() || c == '-'))
                .filter(|w| w.to_uppercase().starts_with("EXG-"))
                .filter_map(|w| w.parse().ok())
                .filter(|id| reviewed.contains(id))
                .collect();
            let targets = if cited.is_empty() { reviewed } else { cited };
            let note = format!("Le chef d'orchestre : {reason}");
            for id in &targets {
                store.set_requirement_status(*id, RequirementStatus::Rejected, Some(&note))?;
            }
            let list = targets
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            store.add_note(
                goal,
                &format!("Le chef d'orchestre demande de reprendre {list} : {reason}"),
            )?;
            Ok(format!(
                "Remarques transmises au chef de projet, qui reprend {list}. Un nouveau ticket \
de validation arrivera ensuite."
            ))
        }
    }
}

async fn decide_acceptance(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
    version: &str,
    (by, decision): (Decider, &Decision),
    text: &str,
) -> Result<Applied, Box<dyn std::error::Error + Send + Sync>> {
    let state = crate::release::acceptance(store, repository, version)?;
    let remaining = state.audit.demonstrations.clone();
    let results = parse_results(text);
    let mut noted = Vec::new();
    let mut anomalies = Vec::new();
    for (id, passed, reason) in &results {
        let Some(v) = state.demonstrations.iter().find(|v| v.id == *id) else {
            continue;
        };
        let note = if reason.is_empty() {
            "Démonstration jouée par le chef d'orchestre".to_string()
        } else {
            format!("Chef d'orchestre : {reason}")
        };
        store.record_result(v.id, *passed, None, &note)?;
        noted.push(v.id);
        if !passed {
            let found = if reason.is_empty() {
                "démonstration ratée".to_string()
            } else {
                reason.clone()
            };
            anomalies.push(open_anomaly(
                store,
                repository,
                &format!("{} {} : non conforme", anomaly_prefix(v.id), v.title),
                &format!(
                    "Démonstration {} ratée à la recette de la version {version}.\n\n\
Constat du chef d'orchestre : {found}\n\nProcédure : {}\nRéussie si : {}",
                    v.id, v.procedure, v.success_criterion
                ),
                v.success_criterion.clone(),
                &v.requirements,
            )?);
        }
    }
    let failed = results
        .iter()
        .any(|(id, passed, _)| !passed && noted.contains(id));
    let approve = !failed
        && (matches!(decision, Decision::Approve)
            || remaining.iter().all(|id| noted.contains(id)) && !noted.is_empty());
    if approve {
        let note = match by {
            Decider::Conductor => "Démonstration validée par le chef d'orchestre".to_string(),
            Decider::Manager => format!(
                "{} : acceptée par le chef de projet en roue libre",
                crate::release::UNPLAYED
            ),
        };
        let mut unplayed = Vec::new();
        for id in remaining.iter().filter(|id| !noted.contains(id)) {
            store.record_result(*id, true, None, &note)?;
            unplayed.push(id.to_string());
        }
        let r = crate::release::release(forge, store, repository, version).await?;
        let mut message = format!(
            "Recette validée : version {version} livrée ({}). Journal des versions : {}.",
            r.url,
            crate::release::CHANGELOG_PATH
        );
        if by == Decider::Manager && !unplayed.is_empty() {
            message.push_str(&format!(
                " Démonstrations que personne n'a jouées : {}.",
                unplayed.join(", ")
            ));
        }
        return Ok(Applied::Closed(message));
    }
    if !anomalies.is_empty() {
        return Ok(Applied::Closed(format!(
            "Anomalie(s) ouverte(s) pour l'équipe : {}. Un nouveau ticket de recette arrivera \
quand la version sera de nouveau prête.",
            store.references(&anomalies)
        )));
    }
    if !noted.is_empty() {
        let left: Vec<String> = remaining
            .iter()
            .filter(|id| !noted.contains(id))
            .map(ToString::to_string)
            .collect();
        return Ok(Applied::Closed(format!(
            "Résultats notés. Un nouveau ticket de recette vous attend pour ce qui reste à \
jouer : {}.",
            left.join(", ")
        )));
    }
    // Remarque libre : une anomalie générale pour l'équipe.
    let Decision::Refuse(reason) = decision else {
        unreachable!("validation traitée plus haut")
    };
    let requirements: Vec<RequirementId> = store
        .requirements(Some(repository))?
        .into_iter()
        .filter(|r| r.version.as_deref() == Some(version))
        .map(|r| r.id)
        .collect();
    let id = open_anomaly(
        store,
        repository,
        &format!("[Recette {version}] Remarques du chef d'orchestre"),
        &format!(
            "Remarques du chef d'orchestre à la recette de la version {version} :\n\n{reason}"
        ),
        "Les remarques du chef d'orchestre sont prises en compte".into(),
        &requirements,
    )?;
    Ok(Applied::Closed(format!(
        "Anomalie {} ouverte pour l'équipe avec vos remarques. Un nouveau ticket de recette \
arrivera quand la version sera de nouveau prête.",
        store.reference(id)
    )))
}

fn anomaly_prefix(id: VerificationId) -> String {
    format!("[{id}]")
}

fn open_anomaly(
    store: &mut Store,
    repository: &str,
    title: &str,
    description: &str,
    criterion: String,
    requirements: &[RequirementId],
) -> Result<TicketId, orchestratix_store::StoreError> {
    let mut t = store.create_ticket(NewTicket {
        title: title.into(),
        description: description.into(),
        acceptance_criteria: vec![criterion],
        priority: Priority::High,
        repository: Some(repository.into()),
        parent: None,
        goal: false,
        anomaly: true,
    })?;
    store.link_ticket_requirements(t.id, requirements)?;
    store.transition(
        &mut t,
        TicketStatus::Planned,
        "Anomalie ouverte à la recette par le chef d'orchestre",
    )?;
    Ok(t.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_are_read_from_the_comment() {
        for ok in ["OK", "ok !", "Validé, merci", "je valide", "👍", "Oui."] {
            assert_eq!(parse_decision(ok), Decision::Approve, "{ok}");
        }
        assert_eq!(
            parse_decision(" La balle est trop lente "),
            Decision::Refuse("La balle est trop lente".into())
        );
        // « okapi » n'est pas « ok ».
        assert!(matches!(parse_decision("okapi"), Decision::Refuse(_)));
        assert!(matches!(
            parse_decision("Non, trop lent"),
            Decision::Refuse(_)
        ));
    }

    #[test]
    fn demonstration_results_are_read_line_by_line() {
        let r = parse_results("TST-004 OK\n- tst-5 KO : la balle traverse\nTST-6 à revoir\nrien");
        assert_eq!(
            r,
            [
                (VerificationId(4), true, String::new()),
                (VerificationId(5), false, "la balle traverse".into()),
            ]
        );
    }

    #[test]
    fn only_comments_after_the_last_agent_answer_count() {
        let agent = signed("Remarques transmises");
        let comments = vec!["Trop lent".to_string(), agent, "OK".to_string()];
        assert_eq!(latest_human_comments(&comments), "OK");
        assert_eq!(latest_human_comments(&comments[..2]), "");
        assert_eq!(latest_human_comments(&comments[..1]), "Trop lent");
    }

    use orchestratix_core::{Moscow, Scenario};
    use orchestratix_store::{Framing, NewRequirement};
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Objectif dont les deux exigences relues attendent le chef d'orchestre.
    fn awaiting_baseline(store: &mut Store) -> (TicketId, Vec<RequirementId>) {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_framing(goal, Framing::Written).unwrap();
        let mut ids = Vec::new();
        for statement in ["Le jeu doit avoir 3 vies", "Le jeu doit afficher le score"] {
            let r = store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: statement.into(),
                    capability: "jeu".into(),
                    scenarios: vec![Scenario {
                        name: "Cas nominal".into(),
                        when: "on lance le jeu".into(),
                        then: "c'est visible".into(),
                    }],
                    priority: Moscow::Must,
                    version: Some("v0.1".into()),
                    origin: String::new(),
                })
                .unwrap();
            store.link_ticket_requirements(goal, &[r.id]).unwrap();
            store
                .set_requirement_status(r.id, RequirementStatus::Reviewed, None)
                .unwrap();
            ids.push(r.id);
        }
        (goal, ids)
    }

    fn issue(number: u64, open: bool) -> HashMap<u64, Issue> {
        HashMap::from([(
            number,
            Issue {
                number,
                title: "Valider le cahier des charges : Un casse-briques".into(),
                body: String::new(),
                open,
                labels: vec![VALIDATION_LABEL.into()],
                author: "chef-de-projet".into(),
            },
        )])
    }

    async fn forge(comments: serde_json::Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues"))
            .and(body_partial_json(json!({"labels": [3]})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 12})))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/repos/hugo/cb/issues/12"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 12})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/issues/12/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues/12/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;
        server
    }

    /// Corps JSON des requêtes reçues par la forge, pour une méthode et un chemin.
    async fn sent(server: &MockServer, verb: &str, url: &str) -> Vec<serde_json::Value> {
        server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == verb && r.url.path() == url)
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    async fn run(
        server: &MockServer,
        store: &mut Store,
        issues: &HashMap<u64, Issue>,
    ) -> Vec<String> {
        let client = ForgejoClient::new(&server.uri(), "t");
        let repo = RepoRef::parse("hugo/cb").unwrap();
        let labels = vec![(VALIDATION_LABEL.to_string(), 3)];
        sync_validations(&client, store, &repo, "hugo/cb", issues, &labels)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_requirements_are_validated_with_ok_in_their_ticket() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, ids) = awaiting_baseline(&mut store);

        // 1. Le ticket de validation est publié et assigné au chef d'orchestre.
        let server = forge(json!([])).await;
        let events = run(&server, &mut store, &HashMap::new()).await;
        assert!(events[0].contains("#12 publié"), "{events:?}");
        let body = &sent(&server, "POST", "/api/v1/repos/hugo/cb/issues").await[0];
        let text = body["body"].as_str().unwrap();
        assert!(text.contains("EXG-001"));
        // Le rappel du « OK » est à la fin, juste avant la signature.
        assert!(text.contains(REMINDER));
        assert!(text.find(REMINDER).unwrap() > text.find("EXG-002").unwrap());
        let assigned = &sent(&server, "PATCH", "/api/v1/repos/hugo/cb/issues/12").await[0];
        assert_eq!(*assigned, json!({"assignees": ["hugo"]}));
        let v = store
            .open_validation("hugo/cb", ValidationKind::Requirements, &goal.0.to_string())
            .unwrap()
            .unwrap();
        assert_eq!(v.issue, 12);

        // 2. Sans réponse, rien ne change.
        let server = forge(json!([])).await;
        assert!(run(&server, &mut store, &issue(12, true)).await.is_empty());

        // 3. « OK » : les exigences deviennent la référence, le ticket est fermé.
        let server = forge(json!([{"body": "OK, parfait"}])).await;
        let events = run(&server, &mut store, &issue(12, true)).await;
        assert!(
            events[0].contains("Cahier des charges validé"),
            "{events:?}"
        );
        for id in &ids {
            assert_eq!(
                store.requirement(*id).unwrap().status,
                RequirementStatus::Baselined
            );
        }
        assert!(store.validations(None, true).unwrap().is_empty());
        let sent = server.received_requests().await.unwrap();
        assert!(sent.iter().any(|r| r.method.as_str() == "PATCH"
            && String::from_utf8_lossy(&r.body).contains("\"closed\"")));
    }

    #[tokio::test]
    async fn in_free_wheel_the_manager_validates_and_leaves_a_closed_ticket() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, ids) = awaiting_baseline(&mut store);
        store.set_free_wheel(true);
        let server = forge(json!([])).await;
        let events = run(&server, &mut store, &HashMap::new()).await;
        assert!(events[0].contains("validé en roue libre"), "{events:?}");
        assert_eq!(
            store.requirement(ids[0]).unwrap().status,
            RequirementStatus::Baselined
        );
        // Une trace, fermée et assignée à personne.
        let body = &sent(&server, "POST", "/api/v1/repos/hugo/cb/issues").await[0];
        let text = body["body"].as_str().unwrap();
        assert!(text.contains("mode roue libre"), "{text}");
        assert!(text.contains("EXG-001"));
        assert!(!text.contains(REMINDER) && !text.contains(HOW_TO));
        let patches = sent(&server, "PATCH", "/api/v1/repos/hugo/cb/issues/12").await;
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0]["state"], "closed");
        assert!(store.validations(None, true).unwrap().is_empty());
        let notes: Vec<String> = store
            .events(goal)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("Le chef de projet (roue libre) a validé")),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn in_free_wheel_a_remark_already_written_still_counts() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, ids) = awaiting_baseline(&mut store);
        store
            .record_validation(
                "hugo/cb",
                ValidationKind::Requirements,
                &goal.0.to_string(),
                12,
            )
            .unwrap();
        store.set_free_wheel(true);
        let server = forge(json!([{"body": "EXG-002 : dire où s'affiche le score"}])).await;
        run(&server, &mut store, &issue(12, true)).await;
        assert_eq!(
            store.requirement(ids[1]).unwrap().status,
            RequirementStatus::Rejected
        );
        // Sans remarque, le ticket qui attendait est validé et fermé.
        for status in [RequirementStatus::Draft, RequirementStatus::Reviewed] {
            store.set_requirement_status(ids[1], status, None).unwrap();
        }
        store
            .record_validation(
                "hugo/cb",
                ValidationKind::Requirements,
                &goal.0.to_string(),
                12,
            )
            .unwrap();
        let server = forge(json!([])).await;
        run(&server, &mut store, &issue(12, true)).await;
        assert_eq!(
            store.requirement(ids[1]).unwrap().status,
            RequirementStatus::Baselined
        );
        assert!(
            sent(&server, "POST", "/api/v1/repos/hugo/cb/issues")
                .await
                .is_empty()
        );
        assert!(store.validations(None, true).unwrap().is_empty());
    }

    #[tokio::test]
    async fn remarks_send_only_the_cited_requirements_back() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, ids) = awaiting_baseline(&mut store);
        store
            .record_validation(
                "hugo/cb",
                ValidationKind::Requirements,
                &goal.0.to_string(),
                12,
            )
            .unwrap();
        let server = forge(json!([
            {"body": "Une vieille remarque"},
            {"body": signed("Remarques transmises")},
            {"body": "EXG-002 : dire où s'affiche le score"}
        ]))
        .await;
        let events = run(&server, &mut store, &issue(12, true)).await;
        assert!(events[0].contains("EXG-002"), "{events:?}");
        assert_eq!(
            store.requirement(ids[0]).unwrap().status,
            RequirementStatus::Reviewed
        );
        let r = store.requirement(ids[1]).unwrap();
        assert_eq!(r.status, RequirementStatus::Rejected);
        assert!(r.review_note.unwrap().contains("où s'affiche le score"));
        assert!(store.validations(None, true).unwrap().is_empty());
    }

    #[tokio::test]
    async fn closing_without_comment_validates_and_stale_tickets_are_closed() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, ids) = awaiting_baseline(&mut store);
        store
            .record_validation(
                "hugo/cb",
                ValidationKind::Requirements,
                &goal.0.to_string(),
                12,
            )
            .unwrap();
        let server = forge(json!([])).await;
        run(&server, &mut store, &issue(12, false)).await;
        assert_eq!(
            store.requirement(ids[0]).unwrap().status,
            RequirementStatus::Baselined
        );

        // Un ticket ouvert dont l'objet a disparu est fermé.
        store
            .record_validation(
                "hugo/cb",
                ValidationKind::Requirements,
                &goal.0.to_string(),
                12,
            )
            .unwrap();
        let server = forge(json!([])).await;
        run(&server, &mut store, &issue(12, true)).await;
        let v = store.validations(None, false).unwrap();
        assert_eq!(v.last().unwrap().decision, "sans objet");
    }

    #[tokio::test]
    async fn a_failed_demonstration_opens_an_anomaly() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, d) = crate::release::tests::setup(&mut store);
        let server = forge(json!([])).await;
        let events = run(&server, &mut store, &HashMap::new()).await;
        assert!(
            events
                .iter()
                .any(|e| e.contains("Recette de la version v0.1")),
            "{events:?}"
        );
        let body = &sent(&server, "POST", "/api/v1/repos/hugo/cb/issues").await[0];
        assert!(body["body"].as_str().unwrap().contains(&d.to_string()));

        let server =
            forge(json!([{"body": format!("{d} KO : on ne peut pas perdre de vie")}])).await;
        let events = run(&server, &mut store, &issue(12, true)).await;
        assert!(events.iter().any(|e| e.contains("Anomalie")), "{events:?}");
        let anomaly = store
            .tickets()
            .unwrap()
            .into_iter()
            .find(|t| t.anomaly)
            .unwrap();
        assert!(anomaly.description.contains("perdre de vie"));
        assert!(!store.latest_results(Some("hugo/cb")).unwrap()[&d].passed);
        // La version n'est plus prête : plus de ticket de recette ouvert.
        assert!(store.validations(None, true).unwrap().is_empty());
        assert!(
            crate::release::ready_versions(&store, "hugo/cb")
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_new_ticket_links_the_files_and_its_previous_ticket() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = awaiting_baseline(&mut store);
        // Un premier ticket refusé : le nouveau y renvoie.
        let old = store
            .record_validation(
                "hugo/cb",
                ValidationKind::Requirements,
                &goal.0.to_string(),
                8,
            )
            .unwrap();
        store
            .close_validation(old.id, "EXG-001 : préciser le nombre de vies")
            .unwrap();
        let server = forge(json!([])).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "full_name": "hugo/cb", "default_branch": "main", "empty": false,
                "html_url": "http://forge.local/hugo/cb"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/git/trees/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"tree": [
                {"path": "openspec/changes/v0.1/proposal.md", "type": "blob", "size": 3, "sha": "a"},
                {"path": "openspec/changes/v0.2/proposal.md", "type": "blob", "size": 3, "sha": "b"},
                {"path": "src/main.gd", "type": "blob", "size": 3, "sha": "c"}
            ]})))
            .mount(&server)
            .await;
        run(&server, &mut store, &HashMap::new()).await;
        let body = &sent(&server, "POST", "/api/v1/repos/hugo/cb/issues").await[0];
        let text = body["body"].as_str().unwrap();
        assert!(text.starts_with("Fait suite au ticket #8"), "{text}");
        assert!(text.contains("préciser le nombre de vies"));
        assert!(text.contains("**Fichiers à relire**"));
        assert!(text.contains(
            "[`openspec/changes/v0.1/proposal.md`](http://forge.local/hugo/cb/src/branch/main/openspec/changes/v0.1/proposal.md)"
        ));
        assert!(!text.contains("v0.2/proposal.md"));
        assert!(!text.contains("src/main.gd"));
        assert!(!text.contains(FILES_SLOT));
    }

    #[test]
    fn a_dossier_links_its_document_on_the_pr_branch() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = crate::manager::create_goal(
            &mut store,
            "Un casse-briques",
            "hugo/cb",
            Priority::Normal,
        )
        .unwrap();
        store
            .propose_dossier(
                DossierKind::Architecture,
                goal,
                "hugo/cb",
                "# Archi",
                Some(5),
            )
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                orchestratix_store::DossierStatus::AwaitingConductor,
                None,
            )
            .unwrap();
        let p = pending(&store, "hugo/cb").unwrap();
        let Files::Dossier {
            branch,
            path,
            pull_request,
        } = &p[0].files
        else {
            panic!("dossier attendu")
        };
        assert_eq!(
            branch.as_deref(),
            Some(format!("orchestratix-architecture-{}", goal.0).as_str())
        );
        assert_eq!(path, crate::architect::ARCHITECTURE_PATH);
        assert_eq!(*pull_request, Some(5));
        assert!(p[0].body.contains(FILES_SLOT));
    }
}
