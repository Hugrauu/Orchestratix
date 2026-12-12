//! Client de l'API REST de Forgejo (`/api/v1`).
//!
//! Orchestratix s'appuie sur la forge plutôt que de recréer dépôts, branches
//! et pull requests. Les fichiers sont écrits directement par l'API
//! (`POST /repos/{proprietaire}/{depot}/contents`), en un seul commit sur une
//! nouvelle branche : les agents n'ont besoin ni de cloner ni d'accès au
//! disque pour proposer un changement.
//!
//! L'API de Forgejo est celle de Gitea, dont il est issu : ce client
//! fonctionne avec les deux.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};

/// Adresse par défaut d'un Forgejo local.
pub const DEFAULT_URL: &str = "http://127.0.0.1:3000";

/// Erreur renvoyée par le client.
#[derive(Debug, thiserror::Error)]
pub enum ForgejoError {
    /// Forgejo est injoignable ou la réponse est illisible.
    #[error("échec de la requête vers Forgejo : {0}")]
    Http(#[from] reqwest::Error),
    /// Forgejo a répondu par une erreur.
    #[error("Forgejo a répondu {status} : {message}")]
    Api {
        /// Code HTTP.
        status: u16,
        /// Message d'erreur de Forgejo.
        message: String,
    },
    /// Contenu de fichier illisible.
    #[error("contenu de fichier illisible : {0}")]
    Decode(String),
}

impl ForgejoError {
    /// Vrai si la ressource demandée n'existe pas.
    pub fn is_not_found(&self) -> bool {
        matches!(self, ForgejoError::Api { status: 404, .. })
    }
}

/// Raccourci pour les résultats du client.
pub type Result<T, E = ForgejoError> = std::result::Result<T, E>;

/// Identifie un dépôt par `proprietaire/nom`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    /// Utilisateur ou organisation.
    pub owner: String,
    /// Nom du dépôt.
    pub name: String,
}

impl RepoRef {
    /// Lit `proprietaire/nom`.
    pub fn parse(s: &str) -> Option<Self> {
        let (owner, name) = s.split_once('/')?;
        let ok = |p: &str| !p.is_empty() && !p.contains('/') && !p.contains(char::is_whitespace);
        (ok(owner) && ok(name)).then(|| Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

impl std::fmt::Display for RepoRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Informations utiles sur un dépôt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Repository {
    /// `proprietaire/nom`.
    pub full_name: String,
    /// Branche principale.
    pub default_branch: String,
    /// Vrai tant que le dépôt n'a aucun commit.
    #[serde(default)]
    pub empty: bool,
}

/// Fichier présent dans l'arborescence d'une branche.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    /// Chemin depuis la racine du dépôt.
    pub path: String,
    /// Taille en octets.
    pub size: u64,
    /// Empreinte Git du contenu, nécessaire pour modifier ou supprimer le fichier.
    pub sha: String,
}

/// Modification d'un fichier dans un commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// Crée un nouveau fichier.
    Create {
        /// Chemin.
        path: String,
        /// Contenu complet.
        content: String,
    },
    /// Remplace le contenu d'un fichier existant.
    Update {
        /// Chemin.
        path: String,
        /// Contenu complet.
        content: String,
        /// Empreinte actuelle du fichier ([`TreeFile::sha`]).
        sha: String,
    },
    /// Supprime un fichier existant.
    Delete {
        /// Chemin.
        path: String,
        /// Empreinte actuelle du fichier ([`TreeFile::sha`]).
        sha: String,
    },
}

impl FileChange {
    /// Chemin concerné.
    pub fn path(&self) -> &str {
        match self {
            FileChange::Create { path, .. }
            | FileChange::Update { path, .. }
            | FileChange::Delete { path, .. } => path,
        }
    }
}

/// Commit à créer sur une nouvelle branche.
#[derive(Debug, Clone)]
pub struct CommitOnNewBranch {
    /// Branche de départ.
    pub base: String,
    /// Branche à créer.
    pub new_branch: String,
    /// Message du commit.
    pub message: String,
    /// Fichiers modifiés.
    pub changes: Vec<FileChange>,
}

/// Pull request créée.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PullRequest {
    /// Numéro dans le dépôt.
    pub number: u64,
    /// Adresse web.
    pub html_url: String,
}

/// Client d'une instance Forgejo.
#[derive(Debug, Clone)]
pub struct ForgejoClient {
    http: reqwest::Client,
    api: String,
    token: String,
}

impl ForgejoClient {
    /// Client vers `base_url` (par exemple [`DEFAULT_URL`]) avec un jeton
    /// d'accès créé dans Forgejo (Paramètres › Applications).
    pub fn new(base_url: &str, token: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            api: format!("{}/api/v1", base_url.trim_end_matches('/')),
            token: token.into(),
        }
    }

    /// Lit les informations d'un dépôt.
    pub async fn repository(&self, repo: &RepoRef) -> Result<Repository> {
        self.send(self.http.get(self.url(repo, ""))).await
    }

    /// Liste tous les fichiers d'une branche (les dossiers sont omis).
    pub async fn tree(&self, repo: &RepoRef, branch: &str) -> Result<Vec<TreeFile>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            tree: Vec<Entry>,
            #[serde(default)]
            truncated: bool,
        }
        #[derive(Deserialize)]
        struct Entry {
            path: String,
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            size: u64,
            sha: String,
        }

        let mut files = Vec::new();
        for page in 1.. {
            let req = self
                .http
                .get(self.url(repo, &format!("/git/trees/{branch}")))
                .query(&[("recursive", "true"), ("per_page", "1000")])
                .query(&[("page", page)]);
            let p: Page = self.send(req).await?;
            files.extend(
                p.tree
                    .into_iter()
                    .filter(|e| e.kind == "blob")
                    .map(|e| TreeFile {
                        path: e.path,
                        size: e.size,
                        sha: e.sha,
                    }),
            );
            if !p.truncated {
                break;
            }
        }
        Ok(files)
    }

    /// Lit le contenu texte d'un fichier sur une branche.
    pub async fn read_file(&self, repo: &RepoRef, path: &str, branch: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Contents {
            #[serde(default)]
            content: Option<String>,
        }
        let req = self
            .http
            .get(self.url(repo, &format!("/contents/{path}")))
            .query(&[("ref", branch)]);
        let c: Contents = self.send(req).await?;
        let encoded: String = c
            .content
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let bytes = BASE64
            .decode(encoded)
            .map_err(|e| ForgejoError::Decode(format!("{path} : {e}")))?;
        String::from_utf8(bytes)
            .map_err(|_| ForgejoError::Decode(format!("{path} n'est pas du texte")))
    }

    /// Crée une branche à partir de `base` avec un seul commit contenant
    /// toutes les modifications. Renvoie l'empreinte du commit.
    pub async fn commit_on_new_branch(
        &self,
        repo: &RepoRef,
        commit: &CommitOnNewBranch,
    ) -> Result<String> {
        #[derive(Serialize)]
        struct Body<'a> {
            branch: &'a str,
            new_branch: &'a str,
            message: &'a str,
            files: Vec<Op<'a>>,
        }
        #[derive(Serialize)]
        struct Op<'a> {
            operation: &'static str,
            path: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            content: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            sha: Option<&'a str>,
        }
        #[derive(Deserialize)]
        struct Reply {
            commit: Commit,
        }
        #[derive(Deserialize)]
        struct Commit {
            sha: String,
        }

        let files = commit
            .changes
            .iter()
            .map(|c| match c {
                FileChange::Create { path, content } => Op {
                    operation: "create",
                    path,
                    content: Some(BASE64.encode(content)),
                    sha: None,
                },
                FileChange::Update { path, content, sha } => Op {
                    operation: "update",
                    path,
                    content: Some(BASE64.encode(content)),
                    sha: Some(sha),
                },
                FileChange::Delete { path, sha } => Op {
                    operation: "delete",
                    path,
                    content: None,
                    sha: Some(sha),
                },
            })
            .collect();
        let body = Body {
            branch: &commit.base,
            new_branch: &commit.new_branch,
            message: &commit.message,
            files,
        };
        let reply: Reply = self
            .send(self.http.post(self.url(repo, "/contents")).json(&body))
            .await?;
        Ok(reply.commit.sha)
    }

    /// Ouvre une pull request de `head` vers `base`.
    pub async fn create_pull_request(
        &self,
        repo: &RepoRef,
        title: &str,
        body: &str,
        head: &str,
        base: &str,
    ) -> Result<PullRequest> {
        #[derive(Serialize)]
        struct Body<'a> {
            title: &'a str,
            body: &'a str,
            head: &'a str,
            base: &'a str,
        }
        let req = self.http.post(self.url(repo, "/pulls")).json(&Body {
            title,
            body,
            head,
            base,
        });
        self.send(req).await
    }

    fn url(&self, repo: &RepoRef, rest: &str) -> String {
        format!("{}/repos/{}/{}{rest}", self.api, repo.owner, repo.name)
    }

    async fn send<T: for<'de> Deserialize<'de>>(&self, req: reqwest::RequestBuilder) -> Result<T> {
        let resp = req
            .header("Authorization", format!("token {}", self.token))
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp.json().await?);
        }
        #[derive(Deserialize)]
        struct ErrorBody {
            message: String,
        }
        let text = resp.text().await.unwrap_or_default();
        let message = serde_json::from_str::<ErrorBody>(&text)
            .map(|e| e.message)
            .unwrap_or(text);
        Err(ForgejoError::Api {
            status: status.as_u16(),
            message,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn repo() -> RepoRef {
        RepoRef::parse("hugo/jeu").unwrap()
    }

    #[test]
    fn parses_repo_refs() {
        assert_eq!(repo().to_string(), "hugo/jeu");
        for bad in ["", "hugo", "/jeu", "hugo/", "a/b/c", "hu go/jeu"] {
            assert!(RepoRef::parse(bad).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn reads_repository_with_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu"))
            .and(header("Authorization", "token secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "full_name": "hugo/jeu", "default_branch": "main", "empty": false, "id": 1
            })))
            .mount(&server)
            .await;
        let r = ForgejoClient::new(&server.uri(), "secret")
            .repository(&repo())
            .await
            .unwrap();
        assert_eq!(r.default_branch, "main");
    }

    #[tokio::test]
    async fn tree_keeps_only_files_and_follows_pages() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/git/trees/main"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [
                    {"path": "scenes", "type": "tree", "sha": "t1"},
                    {"path": "scenes/main.tscn", "type": "blob", "size": 10, "sha": "b1"}
                ],
                "truncated": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/git/trees/main"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [{"path": "README.md", "type": "blob", "size": 7, "sha": "b2"}],
                "truncated": false
            })))
            .mount(&server)
            .await;
        let files = ForgejoClient::new(&server.uri(), "t")
            .tree(&repo(), "main")
            .await
            .unwrap();
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["scenes/main.tscn", "README.md"]);
    }

    #[tokio::test]
    async fn reads_base64_file() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/contents/README.md"))
            .and(query_param("ref", "main"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"content": "IyBqZXUK\n", "encoding": "base64"})),
            )
            .mount(&server)
            .await;
        let text = ForgejoClient::new(&server.uri(), "t")
            .read_file(&repo(), "README.md", "main")
            .await
            .unwrap();
        assert_eq!(text, "# jeu\n");
    }

    #[tokio::test]
    async fn commits_all_changes_at_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/contents"))
            .and(body_json(json!({
                "branch": "main",
                "new_branch": "orchestratix/ticket-1-1",
                "message": "Ticket #1",
                "files": [
                    {"operation": "create", "path": "a.gd", "content": "ZXh0ZW5kcyBOb2Rl"},
                    {"operation": "update", "path": "b.gd", "content": "cGFzcw==", "sha": "s1"},
                    {"operation": "delete", "path": "c.gd", "sha": "s2"}
                ]
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "abc123"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let sha = ForgejoClient::new(&server.uri(), "t")
            .commit_on_new_branch(
                &repo(),
                &CommitOnNewBranch {
                    base: "main".into(),
                    new_branch: "orchestratix/ticket-1-1".into(),
                    message: "Ticket #1".into(),
                    changes: vec![
                        FileChange::Create {
                            path: "a.gd".into(),
                            content: "extends Node".into(),
                        },
                        FileChange::Update {
                            path: "b.gd".into(),
                            content: "pass".into(),
                            sha: "s1".into(),
                        },
                        FileChange::Delete {
                            path: "c.gd".into(),
                            sha: "s2".into(),
                        },
                    ],
                },
            )
            .await
            .unwrap();
        assert_eq!(sha, "abc123");
    }

    #[tokio::test]
    async fn api_errors_are_readable() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls"))
            .respond_with(
                ResponseTemplate::new(409)
                    .set_body_json(json!({"message": "pull request already exists"})),
            )
            .mount(&server)
            .await;
        let err = ForgejoClient::new(&server.uri(), "t")
            .create_pull_request(&repo(), "t", "b", "x", "main")
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Forgejo a répondu 409 : pull request already exists"
        );
        assert!(!err.is_not_found());
    }
}
