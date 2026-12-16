//! Publication des documents du projet : exigences au format OpenSpec dans
//! `openspec/`, plan de vérification et matrice de conformité dans `docs/`.
//!
//! Sans modèle : les documents sont régénérés depuis la base et écrits en un
//! seul commit sur la branche principale, seulement s'ils ont changé.
//! L'historique git du dépôt garde ainsi chaque état des exigences. Les
//! specs livrées (`openspec/specs/`) ne changent qu'à l'archivage d'une
//! version, au moment de sa livraison ([`archive`]).

use orchestratix_core::documents::{
    LEGACY_REQUIREMENTS_PATH, MATRIX_PATH, VERIFICATION_PLAN_PATH, matrix_document,
    verification_plan_document,
};
use orchestratix_core::openspec::{
    self, ARCHIVE_DIR, CHANGES_DIR, CONFIG_PATH, ChangeDeltas, SPECS_DIR, Specs, UNPLANNED,
};
use orchestratix_core::{Requirement, RequirementStatus, Ticket, TicketStatus};
use orchestratix_forgejo::{Commit, FileChange, ForgejoClient, ForgejoError, RepoRef, TreeFile};
use orchestratix_store::{Store, StoreError};

use crate::architect::ARCHITECTURE_PATH;

/// Échec de la publication.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// Nom de dépôt invalide.
    #[error("dépôt « {0} » invalide : attendu proprietaire/nom")]
    Repository(String),
    /// Le dépôt n'a encore aucun commit.
    #[error("le dépôt {0} est vide : il faut au moins un premier commit")]
    Empty(String),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
}

/// Résultat de la publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Published {
    /// Documents mis à jour : chemins écrits et empreinte du commit.
    Committed {
        /// Fichiers créés, modifiés ou supprimés.
        paths: Vec<String>,
        /// Commit créé.
        sha: String,
    },
    /// Les documents du dépôt étaient déjà à jour.
    UpToDate,
}

/// Tickets globaux d'une version (« [v0.1] … »), hors abandonnés.
pub(crate) fn globals_of(
    store: &Store,
    repository: &str,
    version: &str,
) -> Result<Vec<Ticket>, StoreError> {
    let prefix = format!("[{version}]");
    Ok(store
        .tickets()?
        .into_iter()
        .filter(|t| {
            t.goal
                && t.repository.as_deref() == Some(repository)
                && t.title.starts_with(&prefix)
                && t.status() != TicketStatus::Abandoned
        })
        .collect())
}

fn released(store: &Store, repository: &str) -> Result<Vec<String>, StoreError> {
    Ok(store
        .releases(repository)?
        .into_iter()
        .map(|r| r.version)
        .collect())
}

/// Specs livrées reconstruites depuis la base : exigences des versions déjà
/// livrées. Sert une seule fois, pour un projet livré avant le passage à
/// OpenSpec.
fn specs_from_store(requirements: &[Requirement], released: &[String]) -> Specs {
    let mut specs = Specs::new();
    for r in requirements.iter().filter(|r| {
        openspec::is_in_scope(r) && r.version.as_ref().is_some_and(|v| released.contains(v))
    }) {
        specs
            .entry(r.capability.clone())
            .or_default()
            .insert(r.id.to_string(), openspec::requirement_block(r));
    }
    specs
}

/// Fichiers d'un changement : proposition, tâches et deltas, chemins relatifs
/// au dossier du changement.
fn change_files(
    store: &Store,
    repository: &str,
    change: &str,
    deltas: Option<&ChangeDeltas>,
    requirements: &[Requirement],
    released: &[String],
) -> Result<Vec<(String, String)>, StoreError> {
    let in_delta = |r: &Requirement| {
        let name = r.id.to_string();
        deltas.is_some_and(|d| {
            d.values()
                .any(|d| d.added.contains_key(&name) || d.modified.contains_key(&name))
        })
    };
    let members: Vec<&Requirement> = requirements
        .iter()
        .filter(|r| r.status != RequirementStatus::Withdrawn)
        .filter(|r| match r.version.as_deref() {
            _ if change == UNPLANNED => {
                r.version.is_none()
                    || (r.version.as_ref().is_some_and(|v| released.contains(v)) && in_delta(r))
            }
            Some(v) => v == change,
            None => false,
        })
        .collect();
    let mut files = Vec::new();
    let globals = if change == UNPLANNED {
        Vec::new()
    } else {
        globals_of(store, repository, change)?
    };
    files.push((
        "proposal.md".to_string(),
        openspec::render_proposal(repository, change, &globals, &members, ARCHITECTURE_PATH),
    ));
    if change != UNPLANNED {
        let mut with_tasks = Vec::new();
        for g in globals {
            let tasks: Vec<Ticket> = store
                .children(g.id)?
                .into_iter()
                .filter(|t| t.status() != TicketStatus::Abandoned)
                .collect();
            with_tasks.push((g, tasks));
        }
        files.push((
            "tasks.md".to_string(),
            openspec::render_tasks(change, &with_tasks),
        ));
    }
    for (cap, delta) in deltas.into_iter().flatten() {
        if !delta.is_empty() {
            files.push((
                format!("specs/{cap}/spec.md"),
                openspec::render_delta(change, cap, delta),
            ));
        }
    }
    Ok(files)
}

/// Contenu des documents d'un dépôt, tirés de la base : plan de
/// vérification, matrice de conformité, configuration OpenSpec et
/// changements en cours. `specs` est l'état livré lu dans le dépôt ; s'il est
/// vide alors que des versions sont livrées, les specs livrées sont aussi
/// produites (premier passage à OpenSpec).
pub fn render(
    store: &Store,
    repository: &str,
    specs: &Specs,
) -> Result<Vec<(String, String)>, StoreError> {
    let requirements = store.requirements(Some(repository))?;
    let verifications = store.verifications(Some(repository))?;
    let latest = store.latest_results(Some(repository))?;
    let rows = orchestratix_core::conformity_matrix(&requirements, &verifications, &latest);
    let released = released(store, repository)?;
    let mut out = vec![
        (
            VERIFICATION_PLAN_PATH.to_string(),
            verification_plan_document(repository, &verifications),
        ),
        (
            MATRIX_PATH.to_string(),
            matrix_document(repository, &rows, &latest),
        ),
        (
            CONFIG_PATH.to_string(),
            openspec::render_config(repository, ARCHITECTURE_PATH),
        ),
    ];
    let bootstrap = specs
        .is_empty()
        .then(|| specs_from_store(&requirements, &released));
    let specs = bootstrap.as_ref().unwrap_or(specs);
    for (cap, reqs) in bootstrap.iter().flatten() {
        out.push((
            openspec::spec_path(cap),
            openspec::render_spec(repository, cap, reqs),
        ));
    }
    let deltas = openspec::deltas(&requirements, specs, &released);
    // Une version à venir a son dossier même sans delta (tâches à suivre).
    let mut changes: Vec<String> = requirements
        .iter()
        .filter(|r| openspec::is_in_scope(r))
        .filter_map(|r| r.version.clone())
        .filter(|v| !released.contains(v))
        .chain(deltas.keys().cloned())
        .collect();
    changes.sort_by_key(|c| openspec::version_key(c));
    changes.dedup();
    for change in changes {
        for (path, content) in change_files(
            store,
            repository,
            &change,
            deltas.get(&change),
            &requirements,
            &released,
        )? {
            out.push((format!("{}/{path}", openspec::change_dir(&change)), content));
        }
    }
    Ok(out)
}

/// Specs livrées lues dans le dépôt.
async fn read_specs(
    forge: &ForgejoClient,
    repo: &RepoRef,
    branch: &str,
    tree: &[TreeFile],
) -> Result<Specs, ForgejoError> {
    let mut specs = Specs::new();
    for f in tree {
        if let Some(cap) = openspec::spec_capability(&f.path) {
            let text = forge.read_file(repo, &f.path, branch).await?;
            specs.insert(cap.to_string(), openspec::parse_spec(&text));
        }
    }
    Ok(specs)
}

/// Modifications qui amènent le dépôt aux fichiers voulus. Les fichiers de
/// `stale` présents dans le dépôt et absents des fichiers voulus sont
/// supprimés.
async fn changes_to(
    forge: &ForgejoClient,
    repo: &RepoRef,
    branch: &str,
    tree: &[TreeFile],
    wanted: Vec<(String, String)>,
    stale: impl Fn(&str) -> bool,
) -> Result<Vec<FileChange>, ForgejoError> {
    let mut changes = Vec::new();
    for f in tree {
        if stale(&f.path) && !wanted.iter().any(|(p, _)| *p == f.path) {
            changes.push(FileChange::Delete {
                path: f.path.clone(),
                sha: f.sha.clone(),
            });
        }
    }
    for (path, content) in wanted {
        match tree.iter().find(|f| f.path == path) {
            None => changes.push(FileChange::Create { path, content }),
            Some(file) => {
                if forge.read_file(repo, &path, branch).await? != content {
                    changes.push(FileChange::Update {
                        path,
                        content,
                        sha: file.sha.clone(),
                    });
                }
            }
        }
    }
    Ok(changes)
}

/// Fichier de changement en cours (hors archive), régénéré à chaque
/// publication.
fn is_live_change(path: &str) -> bool {
    path.starts_with(&format!("{CHANGES_DIR}/")) && !path.starts_with(&format!("{ARCHIVE_DIR}/"))
}

/// Écrit les documents qui ont changé sur la branche principale du dépôt,
/// et retire ce qui n'a plus lieu d'être (ancien cahier des charges,
/// changement disparu).
pub async fn publish(
    forge: &ForgejoClient,
    store: &Store,
    repository: &str,
) -> Result<Published, PublishError> {
    let repo =
        RepoRef::parse(repository).ok_or_else(|| PublishError::Repository(repository.into()))?;
    let info = forge.repository(&repo).await?;
    if info.empty {
        return Err(PublishError::Empty(repository.into()));
    }
    let branch = info.default_branch;
    let tree = forge.tree(&repo, &branch).await?;
    let specs = read_specs(forge, &repo, &branch, &tree).await?;
    let wanted = render(store, repository, &specs)?;
    let changes = changes_to(forge, &repo, &branch, &tree, wanted, |p| {
        p == LEGACY_REQUIREMENTS_PATH || is_live_change(p)
    })
    .await?;
    if changes.is_empty() {
        return Ok(Published::UpToDate);
    }
    let paths: Vec<String> = changes.iter().map(|c| c.path().to_string()).collect();
    let sha = forge
        .commit(
            &repo,
            &Commit {
                branch,
                new_branch: None,
                message: format!("Documents du projet mis à jour ({})", paths.join(", ")),
                changes,
            },
        )
        .await?;
    Ok(Published::Committed { paths, sha })
}

/// Archivage OpenSpec d'une version livrée : ses deltas sont appliqués aux
/// specs livrées, et son dossier passe dans
/// `openspec/changes/archive/<date>-<version>/`. Renvoie les modifications à
/// mettre dans le commit de livraison.
pub async fn archive(
    forge: &ForgejoClient,
    store: &Store,
    repo: &RepoRef,
    branch: &str,
    version: &str,
    date: &str,
) -> Result<Vec<FileChange>, PublishError> {
    let repository = repo.to_string();
    let tree = forge.tree(repo, branch).await?;
    let mut specs = read_specs(forge, repo, branch, &tree).await?;
    let requirements = store.requirements(Some(&repository))?;
    let released = released(store, &repository)?;
    if specs.is_empty() {
        specs = specs_from_store(&requirements, &released);
    }
    let deltas = openspec::deltas(&requirements, &specs, &released);
    let delta = deltas.get(version);
    let mut wanted: Vec<(String, String)> =
        change_files(store, &repository, version, delta, &requirements, &released)?
            .into_iter()
            .map(|(path, content)| (format!("{ARCHIVE_DIR}/{date}-{version}/{path}"), content))
            .collect();
    if let Some(delta) = delta {
        openspec::apply(&mut specs, delta);
    }
    wanted.extend(specs.iter().map(|(cap, reqs)| {
        (
            openspec::spec_path(cap),
            openspec::render_spec(&repository, cap, reqs),
        )
    }));
    let folder = format!("{}/", openspec::change_dir(version));
    Ok(changes_to(forge, repo, branch, &tree, wanted, |p| {
        p.starts_with(&folder) || p.starts_with(&format!("{SPECS_DIR}/"))
    })
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::{Scenario, TicketStatus};
    use orchestratix_store::{NewRequirement, NewTicket};
    use serde_json::json;
    use std::collections::BTreeMap;
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use base64::Engine as _;

    fn requirement(store: &mut Store, statement: &str, version: Option<&str>) -> Requirement {
        store
            .create_requirement(NewRequirement {
                repository: "hugo/cb".into(),
                statement: statement.into(),
                capability: "vies".into(),
                scenarios: vec![Scenario {
                    name: "Départ".into(),
                    when: "la partie commence".into(),
                    then: "3 vies".into(),
                }],
                version: version.map(Into::into),
                ..Default::default()
            })
            .unwrap()
    }

    fn files(store: &Store, specs: &Specs) -> BTreeMap<String, String> {
        render(store, "hugo/cb", specs)
            .unwrap()
            .into_iter()
            .collect()
    }

    #[test]
    fn changes_follow_versions_and_delivered_specs() {
        let mut store = Store::open_in_memory().unwrap();
        // Cadrage : pas encore de version.
        let r = requirement(&mut store, "Le jeu doit donner 3 vies", None);
        let docs = files(&store, &Specs::new());
        assert!(docs.contains_key(CONFIG_PATH));
        assert!(docs.contains_key(VERIFICATION_PLAN_PATH));
        let delta = &docs["openspec/changes/a-planifier/specs/vies/spec.md"];
        assert!(delta.contains("## ADDED Requirements\n\n### Requirement: EXG-001\n"));
        assert!(docs["openspec/changes/a-planifier/proposal.md"].contains("| EXG-001 | vies |"));
        assert!(!docs.keys().any(|p| p.starts_with("openspec/specs/")));

        // Versions planifiées, ticket global découpé.
        let mut r = r;
        r.version = Some("v0.1".into());
        store.rewrite_requirement(&mut r).unwrap();
        let global = store
            .create_ticket(NewTicket {
                title: "[v0.1] Les vies".into(),
                repository: Some("hugo/cb".into()),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        let mut task = store
            .create_ticket(NewTicket {
                title: "Compteur de vies".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(global.id),
                ..Default::default()
            })
            .unwrap();
        for st in [
            TicketStatus::Planned,
            TicketStatus::InProgress,
            TicketStatus::InReview,
            TicketStatus::Done,
        ] {
            store.transition(&mut task, st, "").unwrap();
        }
        let docs = files(&store, &Specs::new());
        assert!(!docs.keys().any(|p| p.contains("a-planifier")));
        assert!(docs["openspec/changes/v0.1/proposal.md"].contains("[v0.1] Les vies"));
        assert!(docs["openspec/changes/v0.1/tasks.md"].contains("- [x] 1.1 Compteur de vies"));
        assert!(docs.contains_key("openspec/changes/v0.1/specs/vies/spec.md"));

        // v0.1 livrée et archivée : plus de changement, sauf une
        // modification après livraison.
        store
            .record_release("hugo/cb", "v0.1", "c0ffee", "http://forge/v0.1")
            .unwrap();
        let mut specs = Specs::new();
        specs.entry("vies".into()).or_default().insert(
            r.id.to_string(),
            openspec::requirement_block(&store.requirement(r.id).unwrap()),
        );
        let docs = files(&store, &specs);
        assert!(!docs.keys().any(|p| p.starts_with("openspec/changes/")));
        r.scenarios[0].then = "5 vies".into();
        store.rewrite_requirement(&mut r).unwrap();
        let docs = files(&store, &specs);
        assert!(
            docs["openspec/changes/a-planifier/specs/vies/spec.md"]
                .contains("## MODIFIED Requirements")
        );
    }

    #[test]
    fn delivered_projects_get_their_specs_once() {
        let mut store = Store::open_in_memory().unwrap();
        requirement(&mut store, "Le jeu doit donner 3 vies", Some("v0.1"));
        requirement(&mut store, "Le jeu doit afficher le score", Some("v0.2"));
        store
            .record_release("hugo/cb", "v0.1", "c0ffee", "http://forge/v0.1")
            .unwrap();
        let docs = files(&store, &Specs::new());
        let spec = &docs["openspec/specs/vies/spec.md"];
        assert!(spec.contains("### Requirement: EXG-001"));
        assert!(!spec.contains("EXG-002"));
        assert!(!docs.keys().any(|p| p.starts_with("openspec/changes/v0.1")));
        assert!(
            docs["openspec/changes/v0.2/specs/vies/spec.md"].contains("### Requirement: EXG-002")
        );
    }

    #[tokio::test]
    async fn only_changed_documents_are_committed() {
        let mut store = Store::open_in_memory().unwrap();
        requirement(&mut store, "Le jeu doit démarrer", Some("v0.1"));
        let docs = render(&store, "hugo/cb", &Specs::new()).unwrap();
        // Le plan de vérification publié est déjà à jour, l'ancien cahier
        // des charges et un changement disparu sont supprimés, l'archive est
        // gardée, la matrice n'existe pas encore.
        let plan = docs
            .iter()
            .find(|(p, _)| p == VERIFICATION_PLAN_PATH)
            .unwrap()
            .1
            .clone();

        let server = MockServer::start().await;
        let get = |p: &str, body: serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/repos/hugo/cb{p}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
        };
        get(
            "",
            json!({"full_name": "hugo/cb", "default_branch": "main", "empty": false}),
        )
        .mount(&server)
        .await;
        get(
            "/git/trees/main",
            json!({"tree": [
                {"path": "docs/cahier-des-charges.md", "type": "blob", "size": 3, "sha": "s1"},
                {"path": "docs/plan-de-verification.md", "type": "blob", "size": 3, "sha": "s2"},
                {"path": "openspec/changes/v0.9/proposal.md", "type": "blob", "size": 3, "sha": "s4"},
                {"path": "openspec/changes/archive/2026-12-01-v0.0/proposal.md", "type": "blob", "size": 3, "sha": "s5"},
                {"path": "project.godot", "type": "blob", "size": 3, "sha": "s3"}
            ]}),
        )
        .mount(&server)
        .await;
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/contents/docs/plan-de-verification.md",
            ))
            .and(query_param("ref", "main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": b64(&plan)})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({"branch": "main"})))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "c0ffee"}})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let forge = ForgejoClient::new(&server.uri(), "jeton");
        let out = publish(&forge, &store, "hugo/cb").await.unwrap();
        let Published::Committed { paths, sha } = out else {
            panic!("rien publié");
        };
        assert_eq!(sha, "c0ffee");
        assert_eq!(
            paths,
            [
                "docs/cahier-des-charges.md",
                "openspec/changes/v0.9/proposal.md",
                "docs/matrice-de-conformite.md",
                "openspec/config.yaml",
                "openspec/changes/v0.1/proposal.md",
                "openspec/changes/v0.1/tasks.md",
                "openspec/changes/v0.1/specs/vies/spec.md",
            ]
        );
        let body: serde_json::Value = serde_json::from_slice(
            &server
                .received_requests()
                .await
                .unwrap()
                .last()
                .unwrap()
                .body,
        )
        .unwrap();
        assert_eq!(body["files"][0]["operation"], "delete");
        assert_eq!(body["files"][0]["sha"], "s1");
    }

    #[tokio::test]
    async fn empty_repository_is_refused() {
        let store = Store::open_in_memory().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"full_name": "hugo/cb", "default_branch": "main", "empty": true}),
            ))
            .mount(&server)
            .await;
        let forge = ForgejoClient::new(&server.uri(), "jeton");
        assert!(matches!(
            publish(&forge, &store, "hugo/cb").await,
            Err(PublishError::Empty(_))
        ));
    }
}
