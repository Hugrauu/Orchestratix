//! Agent intégrateur : fusionne les pull requests approuvées et testées, et
//! clôt les tickets.
//!
//! L'intégrateur n'utilise pas de modèle : fusionner dans la branche
//! principale est une décision qui doit rester mécanique et vérifiable.
//!
//! Déroulé :
//!
//! 1. le ticket doit être « En revue », avec une pull request ouverte dont le
//!    commit de tête a été approuvé par le relecteur **et** testé ;
//! 2. la CI doit être au vert sur ce commit ;
//! 3. si la branche principale a avancé et que la PR ne se fusionne plus
//!    proprement, l'intégrateur la met à jour (fusion de la branche principale
//!    dans la PR) et attend une nouvelle CI verte ; en cas de vrai conflit, le
//!    ticket est bloqué pour le chef de projet ;
//! 4. la PR est fusionnée en précisant le commit attendu : Forgejo refuse si
//!    quelqu'un a poussé entre-temps ;
//! 5. le ticket passe « Terminé ».
//!
//! Une PR déjà fusionnée à la main par le chef d'orchestre clôt aussi le ticket.

use std::time::Duration;

use orchestratix_core::{TicketId, TicketStatus};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, MergeRequest, MergeStyle, RepoRef};
use orchestratix_store::{Store, StoreError};
use tracing::info;

use crate::ci::{self, CiWait};
use crate::llm;
use crate::tester::short;

/// Réglages de l'intégrateur.
#[derive(Debug, Clone)]
pub struct IntegratorConfig {
    /// Style de fusion.
    pub style: MergeStyle,
    /// Supprime la branche de la PR après la fusion.
    pub delete_branch: bool,
    /// Attente de la CI après une mise à jour de la branche.
    pub ci: CiWait,
}

impl Default for IntegratorConfig {
    fn default() -> Self {
        Self {
            style: MergeStyle::Squash,
            delete_branch: true,
            ci: CiWait {
                start_timeout: Duration::from_secs(5 * 60),
                timeout: Duration::from_secs(30 * 60),
                poll_interval: Duration::from_secs(10),
            },
        }
    }
}

/// Ce qu'a fait l'intégrateur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegrationOutcome {
    /// PR fusionnée, ticket terminé.
    Merged {
        /// Numéro de la PR.
        pull_request: u64,
        /// Vrai si la branche a d'abord été mise à jour avec la branche principale.
        updated_first: bool,
    },
    /// La PR avait déjà été fusionnée hors d'Orchestratix : ticket terminé.
    AlreadyMerged {
        /// Numéro de la PR.
        pull_request: u64,
    },
    /// Conflit avec la branche principale : ticket bloqué.
    Conflict {
        /// Numéro de la PR.
        pull_request: u64,
    },
    /// Après mise à jour, la CI échoue : ticket renvoyé au développeur.
    CiFailedAfterUpdate {
        /// Numéro de la PR.
        pull_request: u64,
        /// Vrai si le ticket est escaladé au chef de projet.
        escalated: bool,
    },
}

/// Échec de l'intégrateur. Le ticket ne change pas d'état.
#[derive(Debug, thiserror::Error)]
pub enum IntegratorError {
    /// Le ticket ne peut pas être fusionné maintenant.
    #[error("ticket non prêt pour la fusion : {0}")]
    NotReady(String),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
    /// La CI ne s'est pas lancée ou n'a pas fini à temps.
    #[error("CI : {0}")]
    Ci(String),
}

/// Fusionne la pull request d'un ticket prêt et clôt le ticket.
pub async fn integrate_ticket(
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &IntegratorConfig,
) -> Result<IntegrationOutcome, IntegratorError> {
    let mut ticket = store.ticket(id)?;
    if ticket.status() != TicketStatus::InReview {
        return Err(IntegratorError::NotReady(format!(
            "état « {} »",
            ticket.status()
        )));
    }
    let number = ticket
        .pull_request
        .ok_or_else(|| IntegratorError::NotReady("aucune pull request".into()))?;
    let repo = ticket
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| IntegratorError::NotReady("aucun dépôt associé".into()))?;
    info!(ticket = id.0, pr = number, "intégrateur au travail");

    let mut pr = forge.pull_request(&repo, number).await?;
    if pr.merged {
        store.transition(
            &mut ticket,
            TicketStatus::Done,
            &format!(
                "Pull request n° {number} déjà fusionnée hors d'Orchestratix : ticket terminé"
            ),
        )?;
        return Ok(IntegrationOutcome::AlreadyMerged {
            pull_request: number,
        });
    }
    if !pr.open {
        return Err(IntegratorError::NotReady(format!(
            "la pull request n° {number} est fermée sans avoir été fusionnée"
        )));
    }
    let head = pr.head_sha.as_str();
    if ticket.approved_commit.as_deref() != Some(head) {
        return Err(IntegratorError::NotReady(
            "l'état actuel de la pull request n'est pas approuvé par le relecteur".into(),
        ));
    }
    if ticket.tested_commit.as_deref() != Some(head) {
        return Err(IntegratorError::NotReady(
            "l'état actuel de la pull request n'a pas été testé".into(),
        ));
    }
    let (passed, _) = ci::wait(forge, &repo, head, &config.ci)
        .await
        .map_err(ci_error)?;
    if !passed {
        return Err(IntegratorError::NotReady(format!(
            "la CI n'est pas au vert sur le commit {}",
            short(head)
        )));
    }

    let title = format!("{} {}", ticket.reference(), ticket.title);
    let message = format!(
        "Pull request n° {number}, relue et testée par les agents d'Orchestratix.\n\nTicket : {} {}",
        ticket.reference(),
        ticket.title
    );
    // Si la branche principale a avancé (conflit, ou branche protégée qui
    // exige d'être à jour), la PR est d'abord mise à jour puis revérifiée.
    let mut updated_first = false;
    let mut needs_update = !pr.mergeable;
    loop {
        if needs_update {
            if let Some(stop) =
                update_branch(forge, store, &mut ticket, &repo, number, &config.ci).await?
            {
                return Ok(stop);
            }
            updated_first = true;
            pr = forge.pull_request(&repo, number).await?;
        }
        let merged = forge
            .merge_pull_request(
                &repo,
                number,
                &MergeRequest {
                    style: config.style,
                    title: &title,
                    message: &message,
                    head_sha: &pr.head_sha,
                    delete_branch: config.delete_branch,
                },
            )
            .await;
        match merged {
            Ok(()) => break,
            Err(ForgejoError::Api { status: 405, .. }) if !updated_first => needs_update = true,
            Err(e) => return Err(e.into()),
        }
    }
    store.transition(
        &mut ticket,
        TicketStatus::Done,
        &format!(
            "Intégrateur : pull request n° {number} fusionnée dans {} (commit {})",
            pr.base_branch,
            short(&pr.head_sha)
        ),
    )?;
    Ok(IntegrationOutcome::Merged {
        pull_request: number,
        updated_first,
    })
}

/// Met la PR à jour avec la branche principale et attend une CI verte.
/// Renvoie `Some` si le cycle d'intégration s'arrête là (conflit ou CI rouge).
async fn update_branch(
    forge: &ForgejoClient,
    store: &mut Store,
    ticket: &mut orchestratix_core::Ticket,
    repo: &RepoRef,
    number: u64,
    wait: &CiWait,
) -> Result<Option<IntegrationOutcome>, IntegratorError> {
    let base = forge.pull_request(repo, number).await?.base_branch;
    match forge.update_pull_request_branch(repo, number).await {
        Ok(()) => {}
        Err(ForgejoError::Api { status: 409, .. }) => {
            store.transition(
                ticket,
                TicketStatus::Blocked,
                &format!(
                    "Intégrateur : la pull request n° {number} est en conflit avec {base} ; \
à résoudre par le chef de projet"
                ),
            )?;
            return Ok(Some(IntegrationOutcome::Conflict {
                pull_request: number,
            }));
        }
        Err(e) => return Err(e.into()),
    }
    let pr = forge.pull_request(repo, number).await?;
    store.add_note(
        ticket.id,
        &format!(
            "Intégrateur : pull request mise à jour avec {base} (commit {}), attente de la CI",
            short(&pr.head_sha)
        ),
    )?;
    let (passed, checks) = ci::wait(forge, repo, &pr.head_sha, wait)
        .await
        .map_err(ci_error)?;
    if !passed {
        let report = ci::failure_report(forge, repo, number, &pr.head_sha, &checks).await?;
        ticket.review_feedback = Some(format!(
            "Après mise à jour avec {base}, les tests de la CI échouent (commit {}). \
Corrige le code pour que les tests passent.\n\n{report}",
            short(&pr.head_sha)
        ));
        ticket.approved_commit = None;
        ticket.tested_commit = None;
        store.update(ticket)?;
        let escalated = llm::send_back(
            store,
            ticket,
            &format!("Intégrateur : la CI échoue après mise à jour de la pull request n° {number}"),
        )?;
        return Ok(Some(IntegrationOutcome::CiFailedAfterUpdate {
            pull_request: number,
            escalated,
        }));
    }
    // Seule la branche principale a été ajoutée : le travail relu et testé
    // n'a pas changé, et la CI le confirme.
    ticket.approved_commit = Some(pr.head_sha.clone());
    ticket.tested_commit = Some(pr.head_sha);
    store.update(ticket)?;
    Ok(None)
}

fn ci_error(e: ci::WaitError) -> IntegratorError {
    match e {
        ci::WaitError::Forge(e) => IntegratorError::Forge(e),
        ci::WaitError::Timeout(m) => IntegratorError::Ci(m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::Priority;
    use orchestratix_store::NewTicket;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn pr(sha: &str, mergeable: bool, merged: bool) -> serde_json::Value {
        json!({"number": 5, "html_url": "http://f/5", "state": if merged { "closed" } else { "open" },
               "merged": merged, "mergeable": mergeable,
               "head": {"ref": "orchestratix/ticket-1-1", "sha": sha},
               "base": {"ref": "main", "sha": "b"}})
    }

    async fn status(server: &MockServer, sha: &str, state: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/hugo/jeu/commits/{sha}/status")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"state": state, "statuses": [{"status": state, "context": "tests"}]}),
            ))
            .mount(server)
            .await;
    }

    fn ready_ticket(store: &mut Store, sha: &str) -> TicketId {
        let mut t = store
            .create_ticket(NewTicket {
                title: "Score".into(),
                priority: Priority::Normal,
                repository: Some("hugo/jeu".into()),
                ..Default::default()
            })
            .unwrap();
        for s in [
            TicketStatus::Planned,
            TicketStatus::InProgress,
            TicketStatus::InReview,
        ] {
            store.transition(&mut t, s, "").unwrap();
        }
        t.pull_request = Some(5);
        t.approved_commit = Some(sha.into());
        t.tested_commit = Some(sha.into());
        store.update(&t).unwrap();
        t.id
    }

    fn config() -> IntegratorConfig {
        IntegratorConfig {
            ci: CiWait {
                start_timeout: Duration::from_millis(30),
                timeout: Duration::from_millis(200),
                poll_interval: Duration::from_millis(5),
            },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn merges_a_ready_ticket() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr("h", true, false)))
            .mount(&server)
            .await;
        status(&server, "h", "success").await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/merge"))
            .and(body_partial_json(
                json!({"Do": "squash", "head_commit_id": "h"}),
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ready_ticket(&mut store, "h");
        let forge = ForgejoClient::new(&server.uri(), "t");
        let o = integrate_ticket(&forge, &mut store, id, &config())
            .await
            .unwrap();
        assert_eq!(
            o,
            IntegrationOutcome::Merged {
                pull_request: 5,
                updated_first: false
            }
        );
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Done);
    }

    #[tokio::test]
    async fn refuses_untested_or_red_pull_requests() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr("h", true, false)))
            .mount(&server)
            .await;
        status(&server, "h", "failure").await;
        let forge = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();

        let id = ready_ticket(&mut store, "h");
        let err = integrate_ticket(&forge, &mut store, id, &config())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("pas au vert"), "{err}");

        let mut t = store.ticket(id).unwrap();
        t.tested_commit = Some("ancien".into());
        store.update(&t).unwrap();
        let err = integrate_ticket(&forge, &mut store, id, &config())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("pas été testé"), "{err}");
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::InReview);
    }

    #[tokio::test]
    async fn updates_branch_then_merges() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr("h", false, false)))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr("h2", true, false)))
            .with_priority(2)
            .mount(&server)
            .await;
        status(&server, "h", "success").await;
        status(&server, "h2", "success").await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/update"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/merge"))
            .and(body_partial_json(json!({"head_commit_id": "h2"})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ready_ticket(&mut store, "h");
        let forge = ForgejoClient::new(&server.uri(), "t");
        let o = integrate_ticket(&forge, &mut store, id, &config())
            .await
            .unwrap();
        assert_eq!(
            o,
            IntegrationOutcome::Merged {
                pull_request: 5,
                updated_first: true
            }
        );
    }

    #[tokio::test]
    async fn conflict_blocks_the_ticket() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr("h", false, false)))
            .mount(&server)
            .await;
        status(&server, "h", "success").await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/update"))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({"message": "merge conflict"})),
            )
            .mount(&server)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ready_ticket(&mut store, "h");
        let forge = ForgejoClient::new(&server.uri(), "t");
        let o = integrate_ticket(&forge, &mut store, id, &config())
            .await
            .unwrap();
        assert_eq!(o, IntegrationOutcome::Conflict { pull_request: 5 });
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Blocked);
    }

    #[tokio::test]
    async fn manual_merge_closes_the_ticket() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr("h", false, true)))
            .mount(&server)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ready_ticket(&mut store, "autre");
        let forge = ForgejoClient::new(&server.uri(), "t");
        let o = integrate_ticket(&forge, &mut store, id, &config())
            .await
            .unwrap();
        assert_eq!(o, IntegrationOutcome::AlreadyMerged { pull_request: 5 });
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Done);
    }
}
