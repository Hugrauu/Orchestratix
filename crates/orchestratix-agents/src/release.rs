//! Responsable release : recette et livraison d'une version.
//!
//! Sans modèle. Une version (`v0.1`) est prête pour la recette quand l'audit
//! du responsable qualité ne trouve plus rien à redire. Le chef d'orchestre y joue les
//! démonstrations, puis valide la recette dans son ticket Forgejo de
//! validation (voir [`crate::validation`]), ce qui demande la livraison : le journal des versions est mis à jour dans
//! `docs/`, le changement OpenSpec de la version est archivé (ses deltas
//! rejoignent `openspec/specs/`), et la forge reçoit l'étiquette git et la
//! release.

use std::collections::BTreeSet;

use orchestratix_core::{
    Moscow, Requirement, RequirementId, RequirementStatus, TicketStatus, Verification,
    VerificationId, VerificationMethod,
};
use orchestratix_forgejo::{Commit, FileChange, ForgejoClient, ForgejoError, RepoRef};
use orchestratix_store::{Release, Store, StoreError};

use crate::documents::{PublishError, archive, globals_of, publish};
use crate::quality::{Audit, audit};

/// Journal des versions, sur la branche principale.
pub const CHANGELOG_PATH: &str = "docs/journal-des-versions.md";

/// Début du résultat d'une démonstration que personne n'a jouée, acceptée par
/// le chef de projet en roue libre.
pub(crate) const UNPLAYED: &str = "Démonstration non jouée";

/// Échec de la livraison.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    /// Nom de dépôt invalide.
    #[error("dépôt « {0} » invalide : attendu proprietaire/nom")]
    Repository(String),
    /// Aucune exigence n'est rangée dans cette version.
    #[error("aucune exigence pour la version {0}")]
    UnknownVersion(String),
    /// L'audit trouve encore des points bloquants.
    #[error("la version n'est pas prête pour la recette : {}", blockers(.0))]
    NotReady(Box<Audit>),
    /// Des démonstrations restent à jouer par le chef d'orchestre.
    #[error(
        "démonstration(s) à jouer d'abord : {} (ticket de recette dans Forgejo)",
        list(.0)
    )]
    Demonstrations(Vec<VerificationId>),
    /// La version a déjà été livrée.
    #[error("version déjà livrée : {}", .0.url)]
    AlreadyReleased(Box<Release>),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
    /// Publication des documents impossible.
    #[error(transparent)]
    Publish(#[from] PublishError),
}

fn list<T: ToString>(ids: &[T]) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Résumé d'un audit en une ligne : ce qui bloque la recette.
pub fn blockers(a: &Audit) -> String {
    let mut out = Vec::new();
    let mut push = |label: &str, ids: String| {
        if !ids.is_empty() {
            out.push(format!("{label} {ids}"));
        }
    };
    push("exigences non validées", list(&a.not_baselined));
    push("exigences sans vérification", list(&a.not_covered));
    push("vérifications non relues", list(&a.unreviewed));
    push("exigences non conformes", list(&a.non_compliant));
    push("exigences pas encore vérifiées", list(&a.not_verified));
    push("anomalies ouvertes", list(&a.open_anomalies));
    push("tâches en cours", list(&a.open_tasks));
    if out.is_empty() {
        "rien".into()
    } else {
        out.join(" ; ")
    }
}

/// Exigences d'une version (hors retirées et « won't »).
fn requirements_of(
    store: &Store,
    repository: &str,
    version: &str,
) -> Result<Vec<Requirement>, StoreError> {
    Ok(store
        .requirements(Some(repository))?
        .into_iter()
        .filter(|r| {
            r.version.as_deref() == Some(version)
                && r.status != RequirementStatus::Withdrawn
                && r.priority != Moscow::Wont
        })
        .collect())
}

/// Versions d'un dépôt dans l'ordre (v0.1, v0.2, v1.0…).
pub fn versions(store: &Store, repository: &str) -> Result<Vec<String>, StoreError> {
    let set: BTreeSet<(Vec<u64>, String)> = store
        .requirements(Some(repository))?
        .into_iter()
        .filter(|r| r.status != RequirementStatus::Withdrawn)
        .filter_map(|r| r.version)
        .map(|v| {
            let key = v
                .trim_start_matches('v')
                .split('.')
                .map(|n| n.parse().unwrap_or(0))
                .collect();
            (key, v)
        })
        .collect();
    Ok(set.into_iter().map(|(_, v)| v).collect())
}

/// État de recette d'une version.
#[derive(Debug, Clone)]
pub struct Acceptance {
    /// Version.
    pub version: String,
    /// Audit du responsable qualité limité à cette version.
    pub audit: Audit,
    /// Démonstrations de la version, à jouer par le chef d'orchestre.
    pub demonstrations: Vec<Verification>,
    /// Livraison, si elle a eu lieu.
    pub release: Option<Release>,
}

impl Acceptance {
    /// Vrai si le chef d'orchestre peut faire la recette (jouer les démonstrations puis
    /// livrer).
    pub fn ready(&self) -> bool {
        self.release.is_none() && self.audit.ready_for_acceptance()
    }
}

/// État de recette d'une version.
pub fn acceptance(
    store: &Store,
    repository: &str,
    version: &str,
) -> Result<Acceptance, ReleaseError> {
    let reqs = requirements_of(store, repository, version)?;
    if reqs.is_empty() {
        return Err(ReleaseError::UnknownVersion(version.into()));
    }
    let a = audit(store, repository, Some(version))?;
    let demonstrations = store
        .verifications(Some(repository))?
        .into_iter()
        .filter(|v| {
            v.is_active()
                && v.method == VerificationMethod::Demonstration
                && v.requirements
                    .iter()
                    .any(|r| reqs.iter().any(|q| q.id == *r))
        })
        .collect();
    Ok(Acceptance {
        version: version.into(),
        audit: a,
        demonstrations,
        release: store.release(repository, version)?,
    })
}

/// Versions prêtes pour la recette et pas encore livrées.
pub fn ready_versions(store: &Store, repository: &str) -> Result<Vec<Acceptance>, ReleaseError> {
    let mut out = Vec::new();
    for v in versions(store, repository)? {
        match acceptance(store, repository, &v) {
            Ok(a) if a.ready() => out.push(a),
            // Version qui ne garde que des exigences « won't ».
            Ok(_) | Err(ReleaseError::UnknownVersion(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// Notes de version (section du journal et texte de la release).
pub fn notes(
    store: &Store,
    repository: &str,
    version: &str,
    date: &str,
) -> Result<String, StoreError> {
    let reqs = requirements_of(store, repository, version)?;
    let ids: Vec<RequirementId> = reqs.iter().map(|r| r.id).collect();
    let mut out = format!("## {version} – {date}\n\n### Exigences livrées\n\n");
    for r in &reqs {
        out.push_str(&format!("- {} {}\n", r.id, r.statement));
    }
    let tickets = store.tickets()?;
    let globals = globals_of(store, repository, version)?;
    if !globals.is_empty() {
        out.push_str("\n### Travail réalisé\n\n");
        for g in &globals {
            out.push_str(&format!("- {} {}\n", g.reference(), g.title));
            for t in tickets
                .iter()
                .filter(|t| t.parent == Some(g.id) && t.status() == TicketStatus::Done)
            {
                out.push_str(&format!("  - {} {}\n", t.reference(), t.title));
            }
        }
    }
    let mut fixed = Vec::new();
    for t in tickets
        .iter()
        .filter(|t| t.anomaly && t.repository.as_deref() == Some(repository))
        .filter(|t| t.status() == TicketStatus::Done)
    {
        if store
            .ticket_requirements(t.id)?
            .iter()
            .any(|r| ids.contains(r))
        {
            fixed.push(t);
        }
    }
    if !fixed.is_empty() {
        out.push_str("\n### Anomalies corrigées\n\n");
        for t in fixed {
            out.push_str(&format!("- {} {}\n", t.reference(), t.title));
        }
    }
    let demos: Vec<Verification> = store
        .verifications(Some(repository))?
        .into_iter()
        .filter(|v| {
            v.is_active()
                && v.method == VerificationMethod::Demonstration
                && v.requirements.iter().any(|r| ids.contains(r))
        })
        .collect();
    if !demos.is_empty() {
        let results = store.latest_results(Some(repository))?;
        out.push_str("\n### Recette (démonstrations)\n\n");
        for v in demos {
            let how = match results.get(&v.id) {
                Some(r) if r.note.starts_with(UNPLAYED) => {
                    "non jouée, acceptée par le chef de projet en roue libre"
                }
                _ => "jouée par le chef d'orchestre",
            };
            out.push_str(&format!("- {} {} ({how})\n", v.id, v.title));
        }
    }
    Ok(out)
}

/// Journal des versions complet : versions livrées et, en tête, la version
/// `upcoming` si elle est donnée (avec sa date).
pub fn changelog(
    store: &Store,
    repository: &str,
    upcoming: Option<(&str, &str)>,
) -> Result<String, StoreError> {
    let mut out = format!(
        "# Journal des versions – {repository}\n\n_Document tenu par Orchestratix : ne pas le \
modifier à la main, il serait écrasé._\n"
    );
    let mut sections = Vec::new();
    for r in store.releases(repository)? {
        if upcoming.is_some_and(|(v, _)| v == r.version) {
            continue;
        }
        let date = r
            .released_at
            .get(..10)
            .unwrap_or(&r.released_at)
            .to_string();
        sections.push(notes(store, repository, &r.version, &date)?);
    }
    if let Some((v, date)) = upcoming {
        sections.push(notes(store, repository, v, date)?);
    }
    for s in sections.iter().rev() {
        out.push('\n');
        out.push_str(s);
    }
    Ok(out)
}

/// Livre une version validée par le chef d'orchestre : documents et journal à jour sur la
/// branche principale, étiquette git et release dans la forge.
pub async fn release(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
    version: &str,
) -> Result<Release, ReleaseError> {
    let repo =
        RepoRef::parse(repository).ok_or_else(|| ReleaseError::Repository(repository.into()))?;
    let state = acceptance(store, repository, version)?;
    if let Some(r) = state.release {
        return Err(ReleaseError::AlreadyReleased(Box::new(r)));
    }
    if !state.audit.ready_for_acceptance() {
        return Err(ReleaseError::NotReady(Box::new(state.audit)));
    }
    if !state.audit.demonstrations.is_empty() {
        return Err(ReleaseError::Demonstrations(state.audit.demonstrations));
    }
    // Étiquette déjà posée dans la forge (base perdue, livraison
    // interrompue) : on l'enregistre sans rien refaire.
    if let Some(url) = forge.release(&repo, version).await? {
        let commit = forge
            .branch_head(&repo, &forge.repository(&repo).await?.default_branch)
            .await?
            .unwrap_or_default();
        return Ok(store.record_release(repository, version, &commit, &url)?);
    }
    publish(forge, store, repository).await?;
    let date = store.today()?;
    let journal = changelog(store, repository, Some((version, &date)))?;
    let info = forge.repository(&repo).await?;
    let branch = info.default_branch;
    let existing = forge
        .tree(&repo, &branch)
        .await?
        .into_iter()
        .find(|f| f.path == CHANGELOG_PATH);
    let mut changes = archive(forge, store, &repo, &branch, version, &date).await?;
    match existing {
        None => changes.push(FileChange::Create {
            path: CHANGELOG_PATH.into(),
            content: journal,
        }),
        Some(f) => {
            if forge.read_file(&repo, CHANGELOG_PATH, &branch).await? != journal {
                changes.push(FileChange::Update {
                    path: CHANGELOG_PATH.into(),
                    content: journal,
                    sha: f.sha,
                });
            }
        }
    }
    let commit = if changes.is_empty() {
        forge
            .branch_head(&repo, &branch)
            .await?
            .unwrap_or_else(|| branch.clone())
    } else {
        forge
            .commit(
                &repo,
                &Commit {
                    branch: branch.clone(),
                    new_branch: None,
                    message: format!(
                        "Version {version} : journal des versions et archivage OpenSpec"
                    ),
                    changes,
                },
            )
            .await?
    };
    let body = notes(store, repository, version, &date)?;
    let url = forge
        .create_release(&repo, version, &commit, version, &body)
        .await?;
    let r = store.record_release(repository, version, &commit, &url)?;
    for g in globals_of(store, repository, version)? {
        store.add_note(
            g.id,
            &format!("Responsable release : version {version} livrée ({url})"),
        )?;
    }
    Ok(r)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use orchestratix_core::Priority;
    use orchestratix_store::{NewRequirement, NewTicket, NewVerification};
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn notes_say_when_a_demonstration_was_not_played() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, d) = setup(&mut store);
        store.record_result(d, true, None, "Vue").unwrap();
        let played = notes(&store, "hugo/cb", "v0.1", "2026-12-24").unwrap();
        assert!(played.contains("jouée par le chef d'orchestre"));
        store
            .record_result(d, true, None, &format!("{UNPLAYED} : acceptée"))
            .unwrap();
        let unplayed = notes(&store, "hugo/cb", "v0.1", "2026-12-24").unwrap();
        assert!(unplayed.contains("non jouée"), "{unplayed}");
        assert!(!unplayed.contains("(jouée"), "{unplayed}");
    }

    /// v0.1 : une exigence testée (T) et une démonstration ; v0.2 : une
    /// exigence pas encore vérifiée.
    pub(crate) fn setup(store: &mut Store) -> (VerificationId, VerificationId) {
        let mut ids = Vec::new();
        for (s, v) in [
            ("Le jeu doit donner 3 vies", "v0.1"),
            ("Le jeu doit afficher le score", "v0.2"),
        ] {
            let r = store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: s.into(),
                    scenarios: vec![orchestratix_core::Scenario {
                        name: "Visible".into(),
                        when: "on lance le jeu".into(),
                        then: "visible".into(),
                    }],
                    version: Some(v.into()),
                    ..Default::default()
                })
                .unwrap();
            for st in [RequirementStatus::Reviewed, RequirementStatus::Baselined] {
                store.set_requirement_status(r.id, st, None).unwrap();
            }
            ids.push(r.id);
        }
        let mut g = store
            .create_ticket(NewTicket {
                title: "[v0.1] Règles".into(),
                repository: Some("hugo/cb".into()),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        let mut t = store
            .create_ticket(NewTicket {
                title: "Compter les vies".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(g.id),
                priority: Priority::Normal,
                ..Default::default()
            })
            .unwrap();
        store.link_ticket_requirements(t.id, &ids[..1]).unwrap();
        for s in [
            TicketStatus::Planned,
            TicketStatus::InProgress,
            TicketStatus::InReview,
            TicketStatus::Done,
        ] {
            store.transition(&mut t, s, "").unwrap();
            store.transition(&mut g, s, "").unwrap();
        }
        let mk = |store: &mut Store, method, title: &str| {
            let v = store
                .create_verification(NewVerification {
                    repository: "hugo/cb".into(),
                    title: title.into(),
                    method,
                    procedure: "test/test_vies.gd".into(),
                    success_criterion: "3 vies".into(),
                    requirements: vec![ids[0]],
                })
                .unwrap()
                .id;
            store.review_verification(v, true, "ok").unwrap();
            v
        };
        let t = mk(store, VerificationMethod::Test, "Vies");
        let d = mk(store, VerificationMethod::Demonstration, "Partie complète");
        store.record_result(t, true, Some("abc"), "").unwrap();
        (t, d)
    }

    #[test]
    fn versions_are_sorted_and_acceptance_waits_for_demonstrations() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, d) = setup(&mut store);
        for v in ["v0.10", "v1.0"] {
            store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: "Le jeu doit plus tard".into(),
                    version: Some(v.into()),
                    ..Default::default()
                })
                .unwrap();
        }
        assert_eq!(
            versions(&store, "hugo/cb").unwrap(),
            ["v0.1", "v0.2", "v0.10", "v1.0"]
        );
        let ready = ready_versions(&store, "hugo/cb").unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].version, "v0.1");
        assert_eq!(ready[0].audit.demonstrations, [d]);
        assert!(matches!(
            acceptance(&store, "hugo/cb", "v9.9"),
            Err(ReleaseError::UnknownVersion(_))
        ));
    }

    #[test]
    fn notes_list_requirements_work_and_acceptance() {
        let mut store = Store::open_in_memory().unwrap();
        setup(&mut store);
        let n = notes(&store, "hugo/cb", "v0.1", "2026-12-12").unwrap();
        assert!(n.starts_with("## v0.1 – 2026-12-12"));
        assert!(n.contains("EXG-001 Le jeu doit donner 3 vies"));
        assert!(!n.contains("EXG-002"));
        assert!(n.contains("  - n° 2 Compter les vies"), "{n}");
        assert!(n.contains("Partie complète"));
    }

    #[tokio::test]
    async fn release_needs_demonstrations_then_tags_once() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, d) = setup(&mut store);
        let server = MockServer::start().await;
        let forge = ForgejoClient::new(&server.uri(), "jeton");
        let err = release(&forge, &mut store, "hugo/cb", "v0.1")
            .await
            .unwrap_err();
        assert!(matches!(err, ReleaseError::Demonstrations(ref v) if *v == [d]));
        let err = release(&forge, &mut store, "hugo/cb", "v0.2")
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("sans vérification EXG-002"),
            "{err}"
        );

        store.record_result(d, true, None, "vu").unwrap();
        let get = |p: &str, status: u16, body: serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/repos/hugo/cb{p}")))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
        };
        get("/releases/tags/v0.1", 404, json!({"message": "absente"}))
            .mount(&server)
            .await;
        get(
            "",
            200,
            json!({"full_name": "hugo/cb", "default_branch": "main", "empty": false}),
        )
        .mount(&server)
        .await;
        get("/branches/main", 200, json!({"commit": {"id": "c0ffee11"}}))
            .mount(&server)
            .await;
        get("/git/trees/main", 200, json!({"tree": []}))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "beef"}})),
            )
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/releases"))
            .and(body_partial_json(
                json!({"tag_name": "v0.1", "target_commitish": "beef"}),
            ))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"html_url": "http://forge/hugo/cb/releases/v0.1"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let r = release(&forge, &mut store, "hugo/cb", "v0.1")
            .await
            .unwrap();
        assert_eq!(r.commit, "beef");
        assert!(store.release("hugo/cb", "v0.1").unwrap().is_some());
        assert!(ready_versions(&store, "hugo/cb").unwrap().is_empty());
        assert!(matches!(
            release(&forge, &mut store, "hugo/cb", "v0.1").await,
            Err(ReleaseError::AlreadyReleased(_))
        ));
        let journal = changelog(&store, "hugo/cb", None).unwrap();
        assert!(journal.contains("## v0.1 – "));

        // Le commit de livraison archive le changement OpenSpec de la v0.1.
        let posts: Vec<serde_json::Value> = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == "/api/v1/repos/hugo/cb/contents")
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect();
        let paths = |i: usize| -> Vec<String> {
            posts[i]["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["path"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(paths(0).contains(&"openspec/changes/v0.1/proposal.md".to_string()));
        let last = paths(1);
        let date = store.today().unwrap();
        assert!(
            last.contains(&format!("openspec/changes/archive/{date}-v0.1/proposal.md")),
            "{last:?}"
        );
        assert!(last.contains(&format!(
            "openspec/changes/archive/{date}-v0.1/specs/general/spec.md"
        )));
        assert!(last.contains(&"openspec/specs/general/spec.md".to_string()));
        assert!(last.contains(&CHANGELOG_PATH.to_string()));
    }
}
