//! Publication des documents du projet (cahier des charges, plan de
//! vérification, matrice de conformité) dans `docs/` du dépôt.
//!
//! Sans modèle : les documents sont régénérés depuis la base et écrits en un
//! seul commit sur la branche principale, seulement s'ils ont changé.
//! L'historique git du dépôt garde ainsi chaque état du cahier des charges.

use orchestratix_core::documents::{
    MATRIX_PATH, REQUIREMENTS_PATH, VERIFICATION_PLAN_PATH, matrix_document, requirements_document,
    verification_plan_document,
};
use orchestratix_forgejo::{Commit, FileChange, ForgejoClient, ForgejoError, RepoRef};
use orchestratix_store::{Store, StoreError};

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
        /// Fichiers créés ou modifiés.
        paths: Vec<String>,
        /// Commit créé.
        sha: String,
    },
    /// Les documents du dépôt étaient déjà à jour.
    UpToDate,
}

/// Contenu des trois documents d'un dépôt, tirés de la base.
pub fn render(store: &Store, repository: &str) -> Result<Vec<(&'static str, String)>, StoreError> {
    let requirements = store.requirements(Some(repository))?;
    let verifications = store.verifications(Some(repository))?;
    let latest = store.latest_results(Some(repository))?;
    let rows = orchestratix_core::conformity_matrix(&requirements, &verifications, &latest);
    Ok(vec![
        (
            REQUIREMENTS_PATH,
            requirements_document(repository, &requirements),
        ),
        (
            VERIFICATION_PLAN_PATH,
            verification_plan_document(repository, &verifications),
        ),
        (MATRIX_PATH, matrix_document(repository, &rows, &latest)),
    ])
}

/// Écrit les documents qui ont changé sur la branche principale du dépôt.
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
    let mut changes = Vec::new();
    for (path, content) in render(store, repository)? {
        match tree.iter().find(|f| f.path == path) {
            None => changes.push(FileChange::Create {
                path: path.into(),
                content,
            }),
            Some(file) => {
                if forge.read_file(&repo, path, &branch).await? != content {
                    changes.push(FileChange::Update {
                        path: path.into(),
                        content,
                        sha: file.sha.clone(),
                    });
                }
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_store::NewRequirement;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use base64::Engine as _;

    #[tokio::test]
    async fn only_changed_documents_are_committed() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .create_requirement(NewRequirement {
                repository: "hugo/cb".into(),
                statement: "Le jeu doit démarrer".into(),
                ..Default::default()
            })
            .unwrap();
        let docs = render(&store, "hugo/cb").unwrap();
        // Le plan de vérification publié est déjà à jour, le cahier des
        // charges est ancien, la matrice n'existe pas encore.
        let plan = &docs[1].1;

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
                {"path": "project.godot", "type": "blob", "size": 3, "sha": "s3"}
            ]}),
        )
        .mount(&server)
        .await;
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/contents/docs/cahier-des-charges.md",
            ))
            .and(query_param("ref", "main"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"content": b64("ancien")})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/contents/docs/plan-de-verification.md",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": b64(plan)})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({
                "branch": "main",
                "files": [
                    {"operation": "update", "path": "docs/cahier-des-charges.md", "sha": "s1"},
                    {"operation": "create", "path": "docs/matrice-de-conformite.md"}
                ]
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "c0ffee"}})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let forge = ForgejoClient::new(&server.uri(), "jeton");
        let out = publish(&forge, &store, "hugo/cb").await.unwrap();
        assert_eq!(
            out,
            Published::Committed {
                paths: vec![
                    "docs/cahier-des-charges.md".into(),
                    "docs/matrice-de-conformite.md".into()
                ],
                sha: "c0ffee".into()
            }
        );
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
