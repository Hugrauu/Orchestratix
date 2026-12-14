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

/// Dépôt vu comme un projet de l'équipe.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Project {
    /// `proprietaire/nom`.
    pub full_name: String,
    /// Description du dépôt dans Forgejo.
    #[serde(default)]
    pub description: String,
    /// Archivé : en lecture seule, l'équipe n'y travaille plus.
    #[serde(default)]
    pub archived: bool,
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

/// Commit à créer.
#[derive(Debug, Clone)]
pub struct Commit {
    /// Branche sur laquelle écrire, ou branche de départ si `new_branch` est donnée.
    pub branch: String,
    /// Branche à créer à partir de `branch` ; `None` pour écrire sur `branch`.
    pub new_branch: Option<String>,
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

/// État détaillé d'une pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestInfo {
    /// Numéro dans le dépôt.
    pub number: u64,
    /// Adresse web.
    pub html_url: String,
    /// Vrai si la PR est ouverte (ni fermée ni fusionnée).
    pub open: bool,
    /// Branche proposée.
    pub head_branch: String,
    /// Dernier commit de la branche proposée.
    pub head_sha: String,
    /// Branche visée.
    pub base_branch: String,
    /// Vrai si la PR est déjà fusionnée.
    pub merged: bool,
    /// Vrai si Forgejo peut fusionner la PR sans conflit.
    pub mergeable: bool,
}

/// Façon de fusionner une pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStyle {
    /// Un seul commit sur la branche principale (historique lisible).
    Squash,
    /// Commit de fusion qui garde les commits de la PR.
    Merge,
    /// Commits de la PR rejoués sur la branche principale.
    Rebase,
}

impl MergeStyle {
    fn api_name(self) -> &'static str {
        match self {
            MergeStyle::Squash => "squash",
            MergeStyle::Merge => "merge",
            MergeStyle::Rebase => "rebase",
        }
    }
}

/// Demande de fusion.
#[derive(Debug, Clone)]
pub struct MergeRequest<'a> {
    /// Style de fusion.
    pub style: MergeStyle,
    /// Titre du commit de fusion.
    pub title: &'a str,
    /// Message du commit de fusion.
    pub message: &'a str,
    /// Commit attendu en tête de la PR : la fusion est refusée s'il a changé
    /// entre-temps, pour ne jamais fusionner du code non vérifié.
    pub head_sha: &'a str,
    /// Supprime la branche de la PR après la fusion.
    pub delete_branch: bool,
}

/// État global de la CI sur un commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiState {
    /// Aucun résultat publié pour ce commit.
    None,
    /// Au moins une vérification est en cours.
    Pending,
    /// Toutes les vérifications ont réussi.
    Success,
    /// Au moins une vérification a échoué.
    Failure,
}

/// Résultat d'une vérification de CI.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CiCheck {
    /// Nom de la vérification (par exemple « Tests Godot / tests (pull_request) »).
    #[serde(default)]
    pub context: String,
    /// État brut (`pending`, `success`, `failure`, `error`, `warning`).
    #[serde(alias = "state", default)]
    pub status: String,
    /// Description courte.
    #[serde(default)]
    pub description: String,
    /// Lien vers le détail (journal de la tâche).
    #[serde(default)]
    pub target_url: String,
}

/// État de la CI sur un commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiStatus {
    /// État global.
    pub state: CiState,
    /// Détail de chaque vérification.
    pub checks: Vec<CiCheck>,
}

/// Avis d'une relecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewEvent {
    /// Approuve la PR.
    Approve,
    /// Demande des changements.
    RequestChanges,
    /// Simple commentaire, sans avis.
    Comment,
}

impl ReviewEvent {
    fn api_name(self) -> &'static str {
        match self {
            ReviewEvent::Approve => "APPROVED",
            ReviewEvent::RequestChanges => "REQUEST_CHANGES",
            ReviewEvent::Comment => "COMMENT",
        }
    }
}

/// Façon dont la relecture a été publiée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewPosted {
    /// Publiée avec l'avis demandé.
    AsRequested,
    /// Forgejo refuse qu'un compte approuve ou rejette sa propre PR : l'avis
    /// a été publié comme simple commentaire. Donner au relecteur son propre
    /// compte Forgejo évite ce repli.
    AsCommentOnOwnPull,
}

/// Ticket (issue) Forgejo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Numéro dans le dépôt (partagé avec les pull requests).
    pub number: u64,
    /// Titre.
    pub title: String,
    /// Texte.
    pub body: String,
    /// Vrai tant que le ticket est ouvert.
    pub open: bool,
    /// Noms des étiquettes.
    pub labels: Vec<String>,
    /// Compte qui l'a créé.
    pub author: String,
}

/// Étiquette d'un dépôt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Label {
    /// Identifiant.
    pub id: u64,
    /// Nom.
    pub name: String,
    /// Description (affichée dans la liste des étiquettes et en infobulle).
    #[serde(default)]
    pub description: String,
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
            // Forgejo est local : une requête qui traîne au-delà de deux
            // minutes est bloquée, inutile d'attendre davantage.
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .expect("client HTTP"),
            api: format!("{}/api/v1", base_url.trim_end_matches('/')),
            token: token.into(),
        }
    }

    /// Lit les informations d'un dépôt.
    pub async fn repository(&self, repo: &RepoRef) -> Result<Repository> {
        self.send(self.http.get(self.url(repo, ""))).await
    }

    /// Dépôts de travail accessibles au compte du jeton (`proprietaire/nom`),
    /// triés ; les dépôts archivés sont laissés de côté.
    pub async fn user_repositories(&self) -> Result<Vec<String>> {
        Ok(self
            .projects()
            .await?
            .into_iter()
            .filter(|p| !p.archived)
            .map(|p| p.full_name)
            .collect())
    }

    /// Tous les dépôts accessibles au compte du jeton, archivés compris,
    /// triés par nom.
    pub async fn projects(&self) -> Result<Vec<Project>> {
        let mut out: Vec<Project> = Vec::new();
        for page in 1.. {
            let list: Vec<Project> = self
                .send(
                    self.http
                        .get(format!("{}/user/repos", self.api))
                        .query(&[("limit", "50"), ("page", &page.to_string())]),
                )
                .await?;
            let last = list.len() < 50;
            out.extend(list);
            if last || page >= 40 {
                break;
            }
        }
        out.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        out.dedup_by(|a, b| a.full_name == b.full_name);
        Ok(out)
    }

    /// Archive un dépôt (lecture seule, restaurable) ou le restaure.
    pub async fn set_archived(&self, repo: &RepoRef, archived: bool) -> Result<()> {
        let req = self
            .http
            .patch(self.url(repo, ""))
            .json(&serde_json::json!({ "archived": archived }));
        self.send_no_content(req).await
    }

    /// Efface un dépôt pour de bon (code, tickets, PR).
    pub async fn delete_repository(&self, repo: &RepoRef) -> Result<()> {
        self.send_no_content(self.http.delete(self.url(repo, "")))
            .await
    }

    /// Crée un dépôt privé au nom du compte du jeton, avec un premier
    /// commit sur `main`.
    pub async fn create_repository(&self, name: &str, description: &str) -> Result<Repository> {
        let req = self
            .http
            .post(format!("{}/user/repos", self.api))
            .json(&serde_json::json!({
                "name": name,
                "description": description,
                "private": true,
                "auto_init": true,
                "default_branch": "main",
            }));
        self.send(req).await
    }

    /// Active Forgejo Actions (la CI) sur un dépôt.
    pub async fn enable_actions(&self, repo: &RepoRef) -> Result<()> {
        let req = self
            .http
            .patch(self.url(repo, ""))
            .json(&serde_json::json!({ "has_actions": true }));
        self.send_no_content(req).await
    }

    /// Donne à un compte le droit d'écriture sur un dépôt.
    pub async fn add_collaborator(&self, repo: &RepoRef, user: &str) -> Result<()> {
        let req = self
            .http
            .put(self.url(repo, &format!("/collaborators/{user}")))
            .json(&serde_json::json!({ "permission": "write" }));
        self.send_no_content(req).await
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

    /// Écrit toutes les modifications en un seul commit, sur une branche
    /// existante ou sur une nouvelle branche. Renvoie l'empreinte du commit.
    pub async fn commit(&self, repo: &RepoRef, commit: &Commit) -> Result<String> {
        #[derive(Serialize)]
        struct Body<'a> {
            branch: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            new_branch: Option<&'a str>,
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
            branch: &commit.branch,
            new_branch: commit.new_branch.as_deref(),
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

    /// État de la CI sur un commit.
    pub async fn ci_status(&self, repo: &RepoRef, sha: &str) -> Result<CiStatus> {
        #[derive(Deserialize)]
        struct Combined {
            #[serde(default)]
            state: String,
            #[serde(default)]
            statuses: Option<Vec<CiCheck>>,
        }
        let c: Combined = self
            .send(
                self.http
                    .get(self.url(repo, &format!("/commits/{sha}/status"))),
            )
            .await?;
        let checks = c.statuses.unwrap_or_default();
        let state = if checks.is_empty() {
            CiState::None
        } else {
            match c.state.as_str() {
                "success" | "warning" => CiState::Success,
                "failure" | "error" => CiState::Failure,
                _ => CiState::Pending,
            }
        };
        Ok(CiStatus { state, checks })
    }

    /// Commentaires d'une pull request (ou d'un ticket Forgejo), du plus ancien au plus récent.
    pub async fn comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Comment {
            #[serde(default)]
            body: String,
        }
        let list: Vec<Comment> = self
            .send(
                self.http
                    .get(self.url(repo, &format!("/issues/{number}/comments")))
                    .query(&[("limit", "50")]),
            )
            .await?;
        Ok(list.into_iter().map(|c| c.body).collect())
    }

    /// Dernier commit d'une branche, ou `None` si elle n'existe pas.
    pub async fn branch_head(&self, repo: &RepoRef, branch: &str) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Raw {
            commit: Head,
        }
        #[derive(Deserialize)]
        struct Head {
            id: String,
        }
        let r: Result<Raw> = self
            .send(
                self.http
                    .get(self.url(repo, &format!("/branches/{branch}"))),
            )
            .await;
        match r {
            Ok(raw) => Ok(Some(raw.commit.id)),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Indique si une branche existe.
    pub async fn branch_exists(&self, repo: &RepoRef, branch: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Ignored {}
        let r: Result<Ignored> = self
            .send(
                self.http
                    .get(self.url(repo, &format!("/branches/{branch}"))),
            )
            .await;
        match r {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Noms de toutes les branches du dépôt.
    pub async fn branches(&self, repo: &RepoRef) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Raw {
            name: String,
        }
        let mut out = Vec::new();
        for page in 1.. {
            let list: Vec<Raw> = self
                .send(
                    self.http
                        .get(self.url(repo, "/branches"))
                        .query(&[("limit", "50"), ("page", &page.to_string())]),
                )
                .await?;
            let last = list.len() < 50;
            out.extend(list.into_iter().map(|b| b.name));
            if last || page >= 40 {
                break;
            }
        }
        Ok(out)
    }

    /// Supprime une branche.
    pub async fn delete_branch(&self, repo: &RepoRef, branch: &str) -> Result<()> {
        let req = self
            .http
            .delete(self.url(repo, &format!("/branches/{branch}")));
        self.send_no_content(req).await
    }

    /// Pull requests ouvertes : (numéro, branche proposée).
    pub async fn open_pull_requests(&self, repo: &RepoRef) -> Result<Vec<(u64, String)>> {
        #[derive(Deserialize)]
        struct Raw {
            number: u64,
            head: Head,
        }
        #[derive(Deserialize)]
        struct Head {
            #[serde(rename = "ref")]
            name: String,
        }
        let mut out = Vec::new();
        for page in 1.. {
            let list: Vec<Raw> = self
                .send(self.http.get(self.url(repo, "/pulls")).query(&[
                    ("state", "open"),
                    ("limit", "50"),
                    ("page", &page.to_string()),
                ]))
                .await?;
            let last = list.len() < 50;
            out.extend(list.into_iter().map(|p| (p.number, p.head.name)));
            if last || page >= 40 {
                break;
            }
        }
        Ok(out)
    }

    /// Lit l'état d'une pull request.
    pub async fn pull_request(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo> {
        #[derive(Deserialize)]
        struct Pr {
            number: u64,
            html_url: String,
            state: String,
            #[serde(default)]
            merged: bool,
            #[serde(default)]
            mergeable: bool,
            head: Branch,
            base: Branch,
        }
        #[derive(Deserialize)]
        struct Branch {
            #[serde(rename = "ref")]
            name: String,
            #[serde(default)]
            sha: String,
        }
        let pr: Pr = self
            .send(self.http.get(self.url(repo, &format!("/pulls/{number}"))))
            .await?;
        Ok(PullRequestInfo {
            number: pr.number,
            html_url: pr.html_url,
            open: pr.state == "open" && !pr.merged,
            head_branch: pr.head.name,
            head_sha: pr.head.sha,
            base_branch: pr.base.name,
            merged: pr.merged,
            mergeable: pr.mergeable,
        })
    }

    /// Fusionne une pull request.
    pub async fn merge_pull_request(
        &self,
        repo: &RepoRef,
        number: u64,
        merge: &MergeRequest<'_>,
    ) -> Result<()> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(rename = "Do")]
            style: &'static str,
            #[serde(rename = "MergeTitleField")]
            title: &'a str,
            #[serde(rename = "MergeMessageField")]
            message: &'a str,
            head_commit_id: &'a str,
            delete_branch_after_merge: bool,
        }
        let req = self
            .http
            .post(self.url(repo, &format!("/pulls/{number}/merge")))
            .json(&Body {
                style: merge.style.api_name(),
                title: merge.title,
                message: merge.message,
                head_commit_id: merge.head_sha,
                delete_branch_after_merge: merge.delete_branch,
            });
        self.send_no_content(req).await
    }

    /// Fusionne la branche visée dans la branche de la PR, pour la mettre à
    /// jour. Échoue (409) en cas de conflit.
    pub async fn update_pull_request_branch(&self, repo: &RepoRef, number: u64) -> Result<()> {
        let req = self
            .http
            .post(self.url(repo, &format!("/pulls/{number}/update")))
            .query(&[("style", "merge")]);
        self.send_no_content(req).await
    }

    /// Tickets du dépôt (sans les pull requests), ouverts ou tous.
    pub async fn issues(&self, repo: &RepoRef, include_closed: bool) -> Result<Vec<Issue>> {
        #[derive(Deserialize)]
        struct Raw {
            number: u64,
            #[serde(default)]
            title: String,
            #[serde(default)]
            body: String,
            state: String,
            #[serde(default)]
            labels: Vec<Label>,
            #[serde(default)]
            user: Option<User>,
        }
        #[derive(Deserialize)]
        struct User {
            #[serde(default)]
            login: String,
        }
        let state = if include_closed { "all" } else { "open" };
        let mut out = Vec::new();
        for page in 1.. {
            let list: Vec<Raw> = self
                .send(self.http.get(self.url(repo, "/issues")).query(&[
                    ("state", state),
                    ("type", "issues"),
                    ("limit", "50"),
                    ("page", &page.to_string()),
                ]))
                .await?;
            let last = list.len() < 50;
            out.extend(list.into_iter().map(|i| Issue {
                number: i.number,
                title: i.title,
                body: i.body,
                open: i.state == "open",
                labels: i.labels.into_iter().map(|l| l.name).collect(),
                author: i.user.map(|u| u.login).unwrap_or_default(),
            }));
            if last || page >= 40 {
                break;
            }
        }
        Ok(out)
    }

    /// Crée un ticket et renvoie son numéro.
    pub async fn create_issue(
        &self,
        repo: &RepoRef,
        title: &str,
        body: &str,
        labels: &[u64],
    ) -> Result<u64> {
        #[derive(Deserialize)]
        struct Created {
            number: u64,
        }
        let created: Created = self
            .send(
                self.http
                    .post(self.url(repo, "/issues"))
                    .json(&serde_json::json!({
                        "title": title,
                        "body": body,
                        "labels": labels,
                    })),
            )
            .await?;
        Ok(created.number)
    }

    /// Modifie le titre, le texte et l'état (ouvert ou fermé) d'un ticket.
    pub async fn update_issue(
        &self,
        repo: &RepoRef,
        number: u64,
        title: &str,
        body: &str,
        open: bool,
    ) -> Result<()> {
        let req = self
            .http
            .patch(self.url(repo, &format!("/issues/{number}")))
            .json(&serde_json::json!({
                "title": title,
                "body": body,
                "state": if open { "open" } else { "closed" },
            }));
        self.send_no_content(req).await
    }

    /// Assigne un ticket à des comptes (remplace les assignés).
    pub async fn set_assignees(&self, repo: &RepoRef, number: u64, logins: &[&str]) -> Result<()> {
        let req = self
            .http
            .patch(self.url(repo, &format!("/issues/{number}")))
            .json(&serde_json::json!({ "assignees": logins }));
        self.send_no_content(req).await
    }

    /// Remplace les étiquettes d'un ticket.
    pub async fn set_issue_labels(
        &self,
        repo: &RepoRef,
        number: u64,
        labels: &[u64],
    ) -> Result<()> {
        let req = self
            .http
            .put(self.url(repo, &format!("/issues/{number}/labels")))
            .json(&serde_json::json!({ "labels": labels }));
        self.send_no_content(req).await
    }

    /// Étiquettes du dépôt.
    pub async fn labels(&self, repo: &RepoRef) -> Result<Vec<Label>> {
        self.send(
            self.http
                .get(self.url(repo, "/labels"))
                .query(&[("limit", "100")]),
        )
        .await
    }

    /// Crée une étiquette (couleur au format `#rrggbb`).
    pub async fn create_label(
        &self,
        repo: &RepoRef,
        name: &str,
        color: &str,
        description: &str,
        exclusive: bool,
    ) -> Result<Label> {
        self.send(
            self.http
                .post(self.url(repo, "/labels"))
                .json(&serde_json::json!({
                    "name": name,
                    "color": color,
                    "description": description,
                    "exclusive": exclusive,
                })),
        )
        .await
    }

    /// Adresse de la release d'une étiquette git, ou `None` si elle n'existe
    /// pas.
    pub async fn release(&self, repo: &RepoRef, tag: &str) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Raw {
            html_url: String,
        }
        let r: Result<Raw> = self
            .send(
                self.http
                    .get(self.url(repo, &format!("/releases/tags/{tag}"))),
            )
            .await;
        match r {
            Ok(raw) => Ok(Some(raw.html_url)),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Crée une release et son étiquette git sur le commit donné. Renvoie
    /// l'adresse de la release.
    pub async fn create_release(
        &self,
        repo: &RepoRef,
        tag: &str,
        target: &str,
        name: &str,
        body: &str,
    ) -> Result<String> {
        #[derive(Deserialize)]
        struct Raw {
            html_url: String,
        }
        let raw: Raw = self
            .send(
                self.http
                    .post(self.url(repo, "/releases"))
                    .json(&serde_json::json!({
                        "tag_name": tag,
                        "target_commitish": target,
                        "name": name,
                        "body": body,
                        "draft": false,
                        "prerelease": false,
                    })),
            )
            .await?;
        Ok(raw.html_url)
    }

    /// Change la description d'une étiquette.
    pub async fn update_label_description(
        &self,
        repo: &RepoRef,
        id: u64,
        description: &str,
    ) -> Result<()> {
        let req = self
            .http
            .patch(self.url(repo, &format!("/labels/{id}")))
            .json(&serde_json::json!({ "description": description }));
        self.send_no_content(req).await
    }

    /// Tickets qui bloquent un ticket (dépendances natives de Forgejo) :
    /// (numéro, ouvert).
    pub async fn dependencies(&self, repo: &RepoRef, number: u64) -> Result<Vec<(u64, bool)>> {
        #[derive(Deserialize)]
        struct Raw {
            number: u64,
            state: String,
        }
        let list: Vec<Raw> = self
            .send(
                self.http
                    .get(self.url(repo, &format!("/issues/{number}/dependencies")))
                    .query(&[("limit", "50")]),
            )
            .await?;
        Ok(list
            .into_iter()
            .map(|i| (i.number, i.state == "open"))
            .collect())
    }

    /// Le ticket `blocked` dépend de `blocker` : Forgejo l'affiche « bloqué
    /// par » et refuse de le fermer tant que `blocker` est ouvert.
    pub async fn add_dependency(&self, repo: &RepoRef, blocked: u64, blocker: u64) -> Result<()> {
        let req = self
            .http
            .post(self.url(repo, &format!("/issues/{blocked}/dependencies")))
            .json(&serde_json::json!({
                "owner": repo.owner,
                "repo": repo.name,
                "index": blocker,
            }));
        self.send_no_content(req).await
    }

    /// Retire une dépendance posée par [`ForgejoClient::add_dependency`].
    pub async fn remove_dependency(
        &self,
        repo: &RepoRef,
        blocked: u64,
        blocker: u64,
    ) -> Result<()> {
        let req = self
            .http
            .delete(self.url(repo, &format!("/issues/{blocked}/dependencies")))
            .json(&serde_json::json!({
                "owner": repo.owner,
                "repo": repo.name,
                "index": blocker,
            }));
        self.send_no_content(req).await
    }

    /// Publie un commentaire sur un ticket ou une pull request.
    pub async fn comment(&self, repo: &RepoRef, number: u64, body: &str) -> Result<()> {
        let req = self
            .http
            .post(self.url(repo, &format!("/issues/{number}/comments")))
            .json(&serde_json::json!({ "body": body }));
        self.send_no_content(req).await
    }

    /// Ferme une pull request sans la fusionner, avec un commentaire qui
    /// explique pourquoi.
    pub async fn close_pull_request(
        &self,
        repo: &RepoRef,
        number: u64,
        reason: &str,
    ) -> Result<()> {
        self.comment(repo, number, reason).await?;
        let req = self
            .http
            .patch(self.url(repo, &format!("/pulls/{number}")))
            .json(&serde_json::json!({ "state": "closed" }));
        self.send_no_content(req).await
    }

    /// Diff unifié d'une pull request.
    pub async fn pull_request_diff(&self, repo: &RepoRef, number: u64) -> Result<String> {
        let resp = self
            .http
            .get(self.url(repo, &format!("/pulls/{number}.diff")))
            .header("Authorization", format!("token {}", self.token))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.is_success() {
            Ok(text)
        } else {
            Err(api_error(status.as_u16(), text))
        }
    }

    /// Publie une relecture sur une pull request.
    ///
    /// Si Forgejo refuse l'avis parce que le compte relit sa propre PR,
    /// l'avis est republié comme commentaire, précédé du verdict.
    pub async fn review(
        &self,
        repo: &RepoRef,
        number: u64,
        event: ReviewEvent,
        body: &str,
    ) -> Result<ReviewPosted> {
        #[derive(Serialize)]
        struct Body<'a> {
            event: &'static str,
            body: &'a str,
        }
        #[derive(Deserialize)]
        struct Ignored {}
        let url = self.url(repo, &format!("/pulls/{number}/reviews"));
        let first: Result<Ignored> = self
            .send(self.http.post(&url).json(&Body {
                event: event.api_name(),
                body,
            }))
            .await;
        match first {
            Ok(_) => Ok(ReviewPosted::AsRequested),
            Err(ForgejoError::Api { message, .. })
                if event != ReviewEvent::Comment && message.contains("your own pull") =>
            {
                let verdict = match event {
                    ReviewEvent::Approve => "Verdict du relecteur : approuvée",
                    _ => "Verdict du relecteur : changements demandés",
                };
                let body = format!("**{verdict}**\n\n{body}");
                let _: Ignored = self
                    .send(self.http.post(&url).json(&Body {
                        event: ReviewEvent::Comment.api_name(),
                        body: &body,
                    }))
                    .await?;
                Ok(ReviewPosted::AsCommentOnOwnPull)
            }
            Err(e) => Err(e),
        }
    }

    /// Envoie une requête dont la réponse n'a pas de contenu utile.
    async fn send_no_content(&self, req: reqwest::RequestBuilder) -> Result<()> {
        let resp = req
            .header("Authorization", format!("token {}", self.token))
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(api_error(status.as_u16(), text))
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
        let text = resp.text().await.unwrap_or_default();
        Err(api_error(status.as_u16(), text))
    }
}

fn api_error(status: u16, text: String) -> ForgejoError {
    #[derive(Deserialize)]
    struct ErrorBody {
        message: String,
    }
    let message = serde_json::from_str::<ErrorBody>(&text)
        .map(|e| e.message)
        .unwrap_or(text);
    ForgejoError::Api { status, message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, body_partial_json, header, method, path, query_param};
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
    async fn creates_a_private_repository_and_lists_user_repositories() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/user/repos"))
            .and(body_partial_json(json!({
                "name": "briques", "private": true, "auto_init": true, "default_branch": "main"
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "full_name": "hugo/briques", "default_branch": "main", "empty": false
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/user/repos"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"full_name": "hugo/jeu"}, {"full_name": "hugo/briques"}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/repos/hugo/briques/collaborators/testeur"))
            .and(body_json(json!({"permission": "write"})))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let forge = ForgejoClient::new(&server.uri(), "secret");
        let r = forge.create_repository("briques", "Projet").await.unwrap();
        assert_eq!(r.full_name, "hugo/briques");
        assert_eq!(
            forge.user_repositories().await.unwrap(),
            vec!["hugo/briques".to_string(), "hugo/jeu".into()]
        );
        let repo = RepoRef::parse("hugo/briques").unwrap();
        forge.add_collaborator(&repo, "testeur").await.unwrap();
    }

    #[tokio::test]
    async fn lists_projects_and_archives_restores_or_deletes_them() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/user/repos"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"full_name": "hugo/jeu", "description": "Pong", "archived": true},
                {"full_name": "hugo/briques", "description": "", "archived": false}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/repos/hugo/jeu"))
            .and(body_json(json!({"archived": false})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/repos/hugo/jeu"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let forge = ForgejoClient::new(&server.uri(), "secret");
        assert_eq!(
            forge.projects().await.unwrap(),
            vec![
                Project {
                    full_name: "hugo/briques".into(),
                    description: String::new(),
                    archived: false
                },
                Project {
                    full_name: "hugo/jeu".into(),
                    description: "Pong".into(),
                    archived: true
                },
            ]
        );
        // Un dépôt archivé n'est plus proposé comme dépôt de travail.
        assert_eq!(
            forge.user_repositories().await.unwrap(),
            vec!["hugo/briques".to_string()]
        );
        forge.set_archived(&repo(), false).await.unwrap();
        forge.delete_repository(&repo()).await.unwrap();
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
            .commit(
                &repo(),
                &Commit {
                    branch: "main".into(),
                    new_branch: Some("orchestratix/ticket-1-1".into()),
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
    async fn reads_pull_request_and_diff() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 3, "html_url": "http://f/3", "state": "open", "merged": false,
                "head": {"ref": "orchestratix/ticket-1-1", "sha": "h1"},
                "base": {"ref": "main", "sha": "b1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/3.diff"))
            .respond_with(ResponseTemplate::new(200).set_body_string("diff --git a/x b/x\n"))
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let pr = client.pull_request(&repo(), 3).await.unwrap();
        assert!(pr.open);
        assert_eq!(pr.head_branch, "orchestratix/ticket-1-1");
        assert_eq!(pr.base_branch, "main");
        let diff = client.pull_request_diff(&repo(), 3).await.unwrap();
        assert!(diff.starts_with("diff --git"));
    }

    #[tokio::test]
    async fn review_on_own_pull_falls_back_to_comment() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/3/reviews"))
            .and(body_partial_json(json!({"event": "APPROVED"})))
            .respond_with(
                ResponseTemplate::new(422)
                    .set_body_json(json!({"message": "approve your own pull is not allowed"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/3/reviews"))
            .and(body_partial_json(json!({
                "event": "COMMENT",
                "body": "**Verdict du relecteur : approuvée**\n\nBien."
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 1})))
            .expect(1)
            .mount(&server)
            .await;
        let posted = ForgejoClient::new(&server.uri(), "t")
            .review(&repo(), 3, ReviewEvent::Approve, "Bien.")
            .await
            .unwrap();
        assert_eq!(posted, ReviewPosted::AsCommentOnOwnPull);
    }

    #[tokio::test]
    async fn reads_ci_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/aaa/status"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"state": "pending", "total_count": 0, "statuses": null})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/bbb/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "state": "failure",
                "statuses": [
                    {"status": "success", "context": "lint", "description": "", "target_url": ""},
                    {"status": "failure", "context": "tests", "description": "Failing after 12s", "target_url": "http://f/actions/runs/3"}
                ]
            })))
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        assert_eq!(
            client.ci_status(&repo(), "aaa").await.unwrap().state,
            CiState::None
        );
        let failed = client.ci_status(&repo(), "bbb").await.unwrap();
        assert_eq!(failed.state, CiState::Failure);
        assert_eq!(failed.checks[1].status, "failure");
        assert_eq!(failed.checks[1].target_url, "http://f/actions/runs/3");
    }

    #[tokio::test]
    async fn closes_with_a_comment() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/issues/4/comments"))
            .and(body_json(json!({"body": "Relancé"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/4"))
            .and(body_json(json!({"state": "closed"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 4})))
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        client
            .close_pull_request(&repo(), 4, "Relancé")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn merges_with_expected_head() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/3/merge"))
            .and(body_json(json!({
                "Do": "squash",
                "MergeTitleField": "#1 Score",
                "MergeMessageField": "Fusion",
                "head_commit_id": "abc",
                "delete_branch_after_merge": true
            })))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/3/update"))
            .and(query_param("style", "merge"))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({"message": "merge conflict"})),
            )
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        client
            .merge_pull_request(
                &repo(),
                3,
                &MergeRequest {
                    style: MergeStyle::Squash,
                    title: "#1 Score",
                    message: "Fusion",
                    head_sha: "abc",
                    delete_branch: true,
                },
            )
            .await
            .unwrap();
        let err = client
            .update_pull_request_branch(&repo(), 3)
            .await
            .unwrap_err();
        assert!(matches!(err, ForgejoError::Api { status: 409, .. }));
    }

    #[tokio::test]
    async fn checks_branch_existence() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/branches/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "main"})))
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        assert!(client.branch_exists(&repo(), "main").await.unwrap());
        assert!(!client.branch_exists(&repo(), "autre").await.unwrap());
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
