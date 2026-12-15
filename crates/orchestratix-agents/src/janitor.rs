//! Agent de ménage : range la forge derrière l'équipe.
//!
//! Il ne fait appel à aucun modèle et reste prudent : il ne touche qu'à ce
//! qu'Orchestratix a lui-même créé, et seulement quand la base montre que
//! plus aucun ticket en cours n'en a besoin.
//!
//! - pull request ouverte sur une branche `orchestratix/ticket-…` qu'aucun ticket en
//!   cours ne suit (ticket terminé, abandonné, relancé ou inconnu) : fermée
//!   avec un commentaire qui explique pourquoi ;
//! - branche `orchestratix/ticket-…` sans pull request ouverte et qu'aucun ticket en
//!   cours ne suit : supprimée ;
//! - ticket Forgejo publié par Orchestratix (marqueur caché) mais rattaché à
//!   aucun ticket de la base, ou en double : fermé avec un commentaire.
//!
//! La branche principale, les branches créées à la main et les tickets
//! écrits à la main ne sont jamais touchés.

use std::collections::{HashMap, HashSet};

use orchestratix_core::{Ticket, TicketId};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, RepoRef};
use orchestratix_store::{Store, StoreError};
use tracing::info;

use crate::sync::{MARKER, TESTS_MARKER};

/// Préfixe des branches de tickets créées par l'agent développeur. Les
/// autres branches `orchestratix/…` (comme celle qui ajoute le workflow de
/// tests, à fusionner par le chef d'orchestre) ne sont jamais touchées.
pub const BRANCH_PREFIX: &str = "orchestratix/ticket-";

/// Ce que le ménage a fait (ou ferait, en mode essai).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TidyReport {
    /// Pull requests fermées, avec la raison.
    pub closed_pull_requests: Vec<(u64, String)>,
    /// Branches supprimées.
    pub deleted_branches: Vec<String>,
    /// Tickets Forgejo fermés, avec la raison.
    pub closed_issues: Vec<(u64, String)>,
}

impl TidyReport {
    /// Vrai si rien n'était à ranger.
    pub fn is_empty(&self) -> bool {
        self.closed_pull_requests.is_empty()
            && self.deleted_branches.is_empty()
            && self.closed_issues.is_empty()
    }
}

/// Échec du ménage.
#[derive(Debug, thiserror::Error)]
pub enum TidyError {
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

/// Range un dépôt. Avec `dry_run`, ne change rien et dit ce qui serait fait.
pub async fn tidy_repository(
    forge: &ForgejoClient,
    store: &Store,
    repository: &str,
    dry_run: bool,
) -> Result<TidyReport, TidyError> {
    let repo =
        RepoRef::parse(repository).ok_or_else(|| TidyError::Repository(repository.into()))?;
    let tickets: Vec<Ticket> = store
        .tickets()?
        .into_iter()
        .filter(|t| t.repository.as_deref() == Some(repository))
        .collect();
    let all_ids: HashSet<TicketId> = store.tickets()?.iter().map(|t| t.id).collect();
    let mut report = TidyReport::default();

    // Ce que les tickets encore en cours utilisent.
    let live: Vec<&Ticket> = tickets.iter().filter(|t| !t.status().is_final()).collect();
    let live_prs: HashSet<u64> = live.iter().filter_map(|t| t.pull_request).collect();
    let live_branches: HashSet<&str> = live.iter().filter_map(|t| t.branch.as_deref()).collect();

    // 1. Pull requests ouvertes que plus aucun ticket ne suit.
    let mut open_branches = HashSet::new();
    for (number, head) in forge.open_pull_requests(&repo).await? {
        if !head.starts_with(BRANCH_PREFIX) || live_prs.contains(&number) {
            open_branches.insert(head);
            continue;
        }
        let reason = pr_reason(&tickets, number, &head);
        if !dry_run {
            info!(pr = number, %reason, "ménage : pull request fermée");
            forge
                .close_pull_request(
                    &repo,
                    number,
                    &format!(
                        "Fermée par l'agent de ménage d'Orchestratix : {reason}. La branche sera supprimée."
                    ),
                )
                .await?;
        }
        report.closed_pull_requests.push((number, reason));
    }

    // 2. Branches des agents qui ne servent plus.
    for branch in forge.branches(&repo).await? {
        if !branch.starts_with(BRANCH_PREFIX)
            || open_branches.contains(&branch)
            || live_branches.contains(branch.as_str())
        {
            continue;
        }
        if !dry_run {
            info!(%branch, "ménage : branche supprimée");
            forge.delete_branch(&repo, &branch).await?;
        }
        report.deleted_branches.push(branch);
    }

    // 3. Tickets Forgejo publiés par Orchestratix mais orphelins ou en double.
    let linked: HashMap<u64, TicketId> = tickets
        .iter()
        .filter_map(|t| t.issue.map(|n| (n, t.id)))
        .collect();
    for issue in forge.issues(&repo, false).await? {
        // Ticket « [Tests] … » dont la tâche ne le suit plus.
        if let Some(id) = marked(&issue.body, TESTS_MARKER) {
            if store.test_issue(id)? == Some(issue.number) {
                continue;
            }
            let reason = format!(
                "la tâche {} ne suit plus ce ticket de rédaction des tests",
                store.reference(id)
            );
            if !dry_run {
                info!(issue = issue.number, %reason, "ménage : ticket Forgejo fermé");
                forge
                    .comment(
                        &repo,
                        issue.number,
                        &format!("Fermé par l'agent de ménage d'Orchestratix : {reason}."),
                    )
                    .await?;
                forge
                    .update_issue(&repo, issue.number, &issue.title, &issue.body, false)
                    .await?;
            }
            report.closed_issues.push((issue.number, reason));
            continue;
        }
        let Some(id) = marked_ticket(&issue.body) else {
            continue;
        };
        if linked.contains_key(&issue.number) {
            continue;
        }
        let reason = if all_ids.contains(&id) {
            format!(
                "aucun ticket d'Orchestratix ne le suit (doublon ou ancienne base : le ticket {} actuel est suivi ailleurs)",
                store.reference(id)
            )
        } else {
            format!(
                "le ticket {} n'existe plus dans la base d'Orchestratix",
                store.reference(id)
            )
        };
        if !dry_run {
            info!(issue = issue.number, %reason, "ménage : ticket Forgejo fermé");
            forge
                .comment(
                    &repo,
                    issue.number,
                    &format!("Fermé par l'agent de ménage d'Orchestratix : {reason}."),
                )
                .await?;
            // Forgejo refuse de fermer un ticket encore bloqué.
            if let Ok(deps) = forge.dependencies(&repo, issue.number).await {
                for (blocker, open) in deps {
                    if open {
                        let _ = forge.remove_dependency(&repo, issue.number, blocker).await;
                    }
                }
            }
            forge
                .update_issue(&repo, issue.number, &issue.title, &issue.body, false)
                .await?;
        }
        report.closed_issues.push((issue.number, reason));
    }
    Ok(report)
}

/// Pourquoi une pull request n'est plus suivie.
fn pr_reason(tickets: &[Ticket], number: u64, head: &str) -> String {
    let owner = tickets
        .iter()
        .find(|t| t.pull_request == Some(number) || t.branch.as_deref() == Some(head));
    match owner {
        Some(t) if t.status().is_final() => {
            format!(
                "le ticket {} est {}",
                t.reference(),
                t.status().label().to_lowercase()
            )
        }
        Some(t) => format!(
            "le ticket {} est reparti sur une autre pull request",
            t.reference()
        ),
        None => "aucun ticket d'Orchestratix ne la suit".into(),
    }
}

/// Numéro de ticket du marqueur caché, s'il y en a un.
fn marked_ticket(body: &str) -> Option<TicketId> {
    marked(body, MARKER)
}

fn marked(body: &str, marker: &str) -> Option<TicketId> {
    let rest = &body[body.find(marker)? + marker.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().map(TicketId)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::TicketStatus;
    use orchestratix_store::NewTicket;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn only_stale_agent_work_is_tidied() {
        let mut store = Store::open_in_memory().unwrap();
        let new = |title: &str| NewTicket {
            title: title.into(),
            repository: Some("hugo/jeu".into()),
            ..Default::default()
        };
        // Ticket en cours, avec sa PR n° 5 et son ticket Forgejo n° 10.
        let mut live = store.create_ticket(new("En cours")).unwrap();
        live.pull_request = Some(5);
        live.branch = Some("orchestratix/ticket-1-1".into());
        live.issue = Some(10);
        store.update(&live).unwrap();
        // Ticket abandonné dont la PR n° 6 est restée ouverte.
        let mut dead = store.create_ticket(new("Abandonné")).unwrap();
        dead.pull_request = Some(6);
        dead.branch = Some("orchestratix/ticket-2-1".into());
        store.update(&dead).unwrap();
        store
            .transition(&mut dead, TicketStatus::Abandoned, "")
            .unwrap();

        let server = MockServer::start().await;
        let get = |p: &str, body: serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/repos/hugo/jeu/{p}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
        };
        get(
            "pulls",
            json!([
                {"number": 5, "head": {"ref": "orchestratix/ticket-1-1"}},
                {"number": 6, "head": {"ref": "orchestratix/ticket-2-1"}},
                {"number": 7, "head": {"ref": "hugo/essai"}}
            ]),
        )
        .mount(&server)
        .await;
        get(
            "branches",
            json!([
                {"name": "main"}, {"name": "hugo/essai"}, {"name": "orchestratix/preparer-tests"},
                {"name": "orchestratix/ticket-1-1"}, {"name": "orchestratix/ticket-2-1"},
                {"name": "orchestratix/ticket-9-1"}
            ]),
        )
        .mount(&server)
        .await;
        get(
            "issues",
            json!([
                {"number": 10, "state": "open", "body": "<!-- orchestratix ticket=1 -->"},
                {"number": 11, "state": "open", "body": "<!-- orchestratix ticket=9 -->"},
                {"number": 12, "state": "open", "body": "écrit par le chef d'orchestre"}
            ]),
        )
        .mount(&server)
        .await;
        let forge = ForgejoClient::new(&server.uri(), "t");
        let r = tidy_repository(&forge, &store, "hugo/jeu", true)
            .await
            .unwrap();
        assert_eq!(
            r.closed_pull_requests
                .iter()
                .map(|p| p.0)
                .collect::<Vec<_>>(),
            [6]
        );
        assert_eq!(
            r.deleted_branches,
            ["orchestratix/ticket-2-1", "orchestratix/ticket-9-1"]
        );
        assert_eq!(
            r.closed_issues.iter().map(|i| i.0).collect::<Vec<_>>(),
            [11]
        );
        // Mode essai : aucune écriture n'a été envoyée.
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method == wiremock::http::Method::GET)
        );
    }

    #[test]
    fn marker_gives_the_ticket() {
        assert_eq!(
            marked_ticket("texte\n<!-- orchestratix ticket=42 -->"),
            Some(TicketId(42))
        );
        assert_eq!(marked_ticket("écrit à la main"), None);
    }
}
