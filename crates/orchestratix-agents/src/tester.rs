//! Agent testeur : écrit des tests GUT pour une pull request approuvée et
//! juge la PR sur le résultat de la CI.
//!
//! Déroulé :
//!
//! 1. le ticket doit être « En revue », avec une pull request ouverte dont
//!    l'état actuel a été approuvé par le relecteur, et un dépôt équipé du
//!    workflow de tests (`orchestratix depot preparer`) ;
//! 2. le modèle écrit des tests GUT qui vérifient les critères d'acceptation,
//!    uniquement dans `test/` (il ne peut pas toucher au code du jeu) ;
//! 3. les tests sont poussés sur la branche de la PR, ce qui lance la CI ;
//! 4. l'agent attend le résultat de la CI dans Forgejo. Le code n'est jamais
//!    exécuté par Orchestratix lui-même, seulement dans les conteneurs de la CI ;
//! 5. si la CI réussit, le ticket est prêt à être fusionné ; sinon, le journal
//!    des tests est transmis au développeur et le ticket repasse « En cours »
//!    (au troisième renvoi, il est escaladé au chef de projet).

use std::time::{Duration, Instant};

use orchestratix_core::{ChatMessage, Engine, Ticket, TicketId, TicketStatus};
use orchestratix_forgejo::{
    CiCheck, CiState, Commit, FileChange, ForgejoClient, ForgejoError, RepoRef, TreeFile,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Store, StoreError};
use serde::Deserialize;
use tracing::{info, warn};

use crate::developer::repository_context;
use crate::godot_ci::{CI_COMMENT_MARKER, TEST_DIR, WORKFLOW_PATH};
use crate::guard::check_path;
use crate::llm;

/// Réglages de l'agent testeur.
#[derive(Debug, Clone)]
pub struct TesterConfig {
    /// Modèle utilisé.
    pub model: String,
    /// Fenêtre de contexte demandée au moteur, en tokens.
    pub context_tokens: u32,
    /// Température.
    pub temperature: f32,
    /// Budget de caractères pour le code montré au modèle.
    pub max_context_chars: usize,
    /// Nombre maximal de fichiers de test écrits.
    pub max_test_files: usize,
    /// Nombre d'essais si la réponse du modèle est invalide.
    pub attempts: u32,
    /// Délai pour qu'une CI démarre sur le commit, avant d'abandonner.
    pub ci_start_timeout: Duration,
    /// Durée maximale d'attente du résultat de la CI.
    pub ci_timeout: Duration,
    /// Intervalle entre deux lectures de l'état de la CI.
    pub poll_interval: Duration,
}

impl Default for TesterConfig {
    fn default() -> Self {
        Self {
            model: "qwen2.5-coder:7b".into(),
            context_tokens: 16_384,
            temperature: 0.1,
            max_context_chars: 32_000,
            max_test_files: 4,
            attempts: 2,
            ci_start_timeout: Duration::from_secs(5 * 60),
            ci_timeout: Duration::from_secs(30 * 60),
            poll_interval: Duration::from_secs(10),
        }
    }
}

/// Verdict des tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestVerdict {
    /// La CI a réussi : la PR est prête à être fusionnée.
    Passed,
    /// La CI a échoué : la PR repart chez le développeur.
    Failed,
}

/// Résultat du travail du testeur.
#[derive(Debug, Clone)]
pub struct TestOutcome {
    /// Verdict.
    pub verdict: TestVerdict,
    /// Résumé des tests écrits.
    pub summary: String,
    /// Fichiers de test écrits.
    pub test_files: Vec<String>,
    /// Commit testé.
    pub commit: String,
    /// Détail des vérifications de la CI.
    pub checks: Vec<CiCheck>,
    /// Rapport d'échec transmis au développeur.
    pub failure_report: Option<String>,
    /// Vrai si le ticket a été renvoyé trop de fois et passe au chef de projet.
    pub escalated: bool,
    /// Tokens lus, tous essais compris.
    pub prompt_tokens: u32,
    /// Tokens générés, tous essais compris.
    pub completion_tokens: u32,
}

/// Échec du testeur. Le ticket reste « En revue ».
#[derive(Debug, thiserror::Error)]
pub enum TesterError {
    /// Le ticket ne peut pas être testé maintenant.
    #[error("ticket non prêt pour les tests : {0}")]
    NotReady(String),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
    /// Le modèle n'a pas pu répondre.
    #[error("modèle : {0}")]
    Model(String),
    /// La réponse du modèle reste invalide après tous les essais.
    #[error("réponse du modèle refusée : {0}")]
    Rejected(String),
    /// La CI ne s'est pas lancée ou n'a pas fini à temps.
    #[error("CI : {0}")]
    Ci(String),
}

/// Fait tester la pull request d'un ticket.
pub async fn test_ticket<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &TesterConfig,
) -> Result<TestOutcome, TesterError> {
    let mut ticket = store.ticket(id)?;
    if ticket.status() != TicketStatus::InReview {
        return Err(TesterError::NotReady(format!(
            "état « {} »",
            ticket.status()
        )));
    }
    let number = ticket
        .pull_request
        .ok_or_else(|| TesterError::NotReady("aucune pull request".into()))?;
    let repo = ticket
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| TesterError::NotReady("aucun dépôt associé".into()))?;
    info!(ticket = %id, pr = number, "testeur au travail");

    let mut outcome = match run(queue, forge, store, &ticket, &repo, number, config).await {
        Ok(o) => o,
        Err(e) => {
            warn!(ticket = %id, error = %e, "tests impossibles");
            store.add_note(id, &format!("Tests impossibles : {e}"))?;
            return Err(e);
        }
    };

    match outcome.verdict {
        TestVerdict::Passed => {
            // Le testeur n'a ajouté que des tests : l'approbation du relecteur tient.
            ticket.approved_commit = Some(outcome.commit.clone());
            ticket.tested_commit = Some(outcome.commit.clone());
            store.update(&ticket)?;
            store.add_note(
                id,
                &format!(
                    "Testeur ({}) : la CI réussit sur la pull request n° {number} (commit {}). Prête à fusionner.",
                    config.model,
                    short(&outcome.commit)
                ),
            )?;
        }
        TestVerdict::Failed => {
            let report = outcome.failure_report.clone().unwrap_or_default();
            ticket.review_feedback = Some(format!(
                "Les tests de la CI échouent sur la pull request (commit {}). \
Corrige le code pour que les tests passent ; si un test est faux par rapport au ticket, corrige le test.\n\n{report}",
                short(&outcome.commit)
            ));
            ticket.approved_commit = None;
            ticket.tested_commit = None;
            store.update(&ticket)?;
            let note = format!(
                "Testeur ({}) : la CI échoue sur la pull request n° {number} (commit {})",
                config.model,
                short(&outcome.commit)
            );
            outcome.escalated = llm::send_back(store, &mut ticket, &note)?;
        }
    }
    Ok(outcome)
}

async fn run<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    ticket: &Ticket,
    repo: &RepoRef,
    number: u64,
    config: &TesterConfig,
) -> Result<TestOutcome, TesterError> {
    let pr = forge.pull_request(repo, number).await?;
    if !pr.open {
        return Err(TesterError::NotReady(format!(
            "la pull request n° {number} est fermée ou fusionnée"
        )));
    }
    if ticket.approved_commit.as_deref() != Some(pr.head_sha.as_str()) {
        return Err(TesterError::NotReady(
            "l'état actuel de la pull request n'est pas approuvé par le relecteur".into(),
        ));
    }
    let tree = forge.tree(repo, &pr.head_sha).await?;
    if !tree.iter().any(|f| f.path == WORKFLOW_PATH) {
        return Err(TesterError::NotReady(format!(
            "le dépôt n'a pas de CI de tests ({WORKFLOW_PATH}) : lancez « orchestratix depot preparer {repo} »"
        )));
    }

    // 1. Écrire les tests.
    let mut diff = forge.pull_request_diff(repo, number).await?;
    truncate(&mut diff, config.max_context_chars / 2);
    let context = repository_context(
        forge,
        repo,
        &pr.head_sha,
        &tree,
        config.max_context_chars / 2,
    )
    .await?;
    let messages = vec![
        ChatMessage::system(system_prompt(config.max_test_files)),
        ChatMessage::user(tester_prompt(ticket, number, &diff, &context)),
    ];
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            schema: TESTS_SCHEMA,
            attempts: config.attempts,
            priority: ticket.priority,
            ticket: ticket.id,
        },
        messages,
        |raw| parse_tests(raw, &tree, config.max_test_files),
    )
    .await
    .map_err(|e| match e {
        llm::AskError::Store(e) => TesterError::Store(e),
        llm::AskError::Model(e) => TesterError::Model(e),
        llm::AskError::Rejected(e) => TesterError::Rejected(e),
    })?;
    let (summary, changes) = answer.value;
    let test_files: Vec<String> = changes.iter().map(|c| c.path().to_owned()).collect();

    // 2. Les pousser sur la PR, ce qui lance la CI.
    let commit = forge
        .commit(
            repo,
            &Commit {
                branch: pr.head_branch.clone(),
                new_branch: None,
                message: format!(
                    "{} Tests : {}\n\n{summary}\n\nAgent : testeur ({})",
                    ticket.id, ticket.title, config.model
                ),
                changes,
            },
        )
        .await?;
    store.add_note(
        ticket.id,
        &format!(
            "Testeur ({}) : tests ajoutés ({}), attente de la CI sur le commit {}",
            config.model,
            test_files.join(", "),
            short(&commit)
        ),
    )?;

    // 3. Attendre le verdict de la CI.
    let (verdict, checks) = wait_for_ci(forge, repo, &commit, config).await?;
    let failure_report = match verdict {
        TestVerdict::Passed => None,
        TestVerdict::Failed => Some(failure_report(forge, repo, number, &commit, &checks).await?),
    };

    Ok(TestOutcome {
        verdict,
        summary,
        test_files,
        commit,
        checks,
        failure_report,
        escalated: false,
        prompt_tokens: answer.prompt_tokens,
        completion_tokens: answer.completion_tokens,
    })
}

async fn wait_for_ci(
    forge: &ForgejoClient,
    repo: &RepoRef,
    sha: &str,
    config: &TesterConfig,
) -> Result<(TestVerdict, Vec<CiCheck>), TesterError> {
    let start = Instant::now();
    loop {
        let status = forge.ci_status(repo, sha).await?;
        let waited = start.elapsed();
        match status.state {
            CiState::Success => return Ok((TestVerdict::Passed, status.checks)),
            CiState::Failure => return Ok((TestVerdict::Failed, status.checks)),
            CiState::None if waited > config.ci_start_timeout => {
                return Err(TesterError::Ci(format!(
                    "aucune CI n'a démarré sur le commit {} après {} s : l'exécuteur Forgejo Actions tourne-t-il ?",
                    short(sha),
                    waited.as_secs()
                )));
            }
            _ if waited > config.ci_timeout => {
                return Err(TesterError::Ci(format!(
                    "la CI n'a pas fini en {} min sur le commit {}",
                    waited.as_secs() / 60,
                    short(sha)
                )));
            }
            _ => tokio::time::sleep(config.poll_interval).await,
        }
    }
}

/// Journal d'échec : commentaire publié par le workflow pour ce commit s'il
/// existe, sinon la liste des vérifications en échec.
async fn failure_report(
    forge: &ForgejoClient,
    repo: &RepoRef,
    number: u64,
    sha: &str,
    checks: &[CiCheck],
) -> Result<String, ForgejoError> {
    let marker = format!("{CI_COMMENT_MARKER}{sha}");
    let comments = forge.comments(repo, number).await?;
    if let Some(c) = comments.iter().rev().find(|c| c.starts_with(&marker)) {
        return Ok(c
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned());
    }
    let mut report = String::from("Vérifications en échec :\n");
    for c in checks
        .iter()
        .filter(|c| matches!(c.status.as_str(), "failure" | "error"))
    {
        report.push_str(&format!(
            "- {} : {} {}\n",
            c.context, c.description, c.target_url
        ));
    }
    Ok(report)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn truncate(text: &mut String, max: usize) {
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n[… tronqué]\n");
    }
}

fn system_prompt(max_files: usize) -> String {
    format!(
        "Tu es testeur dans une équipe qui développe un jeu avec Godot 4. Une pull request a été \
approuvée par le relecteur ; tu écris des tests automatiques GUT qui vérifient les critères \
d'acceptation du ticket.

Règles :
- Réponds uniquement avec un objet JSON de la forme \
{{\"summary\": \"…\", \"files\": [{{\"path\": \"test/test_….gd\", \"content\": \"…\"}}]}}.
- Écris uniquement dans le dossier test/, dans des fichiers nommés test_*.gd, au plus {max_files}. \
Tu ne modifies jamais le code du jeu.
- Chaque fichier commence par « extends GutTest » ; chaque test est une fonction « func test_…() -> void: ».
- GDScript pour Godot 4 uniquement. Charge les scripts du jeu avec preload(\"res://chemin.gd\") \
ou par leur class_name. Pour un nœud, crée-le avec .new() et ajoute-le avec add_child_autofree().
- Utilise les assertions de GUT : assert_eq, assert_ne, assert_true, assert_false, assert_not_null, \
assert_almost_eq.
- Teste la logique (valeurs, signaux, fonctions), pas l'affichage. Les tests tournent sans écran.
- Un test par critère d'acceptation au minimum, avec un message clair.
- summary : une à deux phrases en français sur ce que vérifient les tests."
    )
}

fn tester_prompt(ticket: &Ticket, number: u64, diff: &str, context: &str) -> String {
    let mut s = format!("# Ticket {} : {}\n\n", ticket.id, ticket.title);
    if !ticket.description.is_empty() {
        s.push_str(&ticket.description);
        s.push_str("\n\n");
    }
    if !ticket.acceptance_criteria.is_empty() {
        s.push_str("Critères d'acceptation à tester :\n");
        for c in &ticket.acceptance_criteria {
            s.push_str(&format!("- {c}\n"));
        }
        s.push('\n');
    }
    s.push_str(&format!(
        "# Pull request n° {number} (diff)\n\n```diff\n{diff}\n```\n\n# Code de la pull request\n\n{context}"
    ));
    s
}

const TESTS_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "summary": {"type": "string"},
    "files": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "path": {"type": "string"},
          "content": {"type": "string"}
        },
        "required": ["path", "content"]
      }
    }
  },
  "required": ["summary", "files"]
}"#;

/// Lit et vérifie les tests proposés. Renvoie la raison du refus.
fn parse_tests(
    raw: &str,
    tree: &[TreeFile],
    max_files: usize,
) -> Result<(String, Vec<FileChange>), String> {
    #[derive(Deserialize)]
    struct Raw {
        summary: String,
        files: Vec<RawFile>,
    }
    #[derive(Deserialize)]
    struct RawFile {
        path: String,
        content: String,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    let summary = r.summary.trim().to_owned();
    if summary.is_empty() {
        return Err("summary est vide".into());
    }
    if r.files.is_empty() {
        return Err("aucun fichier de test".into());
    }
    if r.files.len() > max_files {
        return Err(format!(
            "{} fichiers de test, le maximum est {max_files}",
            r.files.len()
        ));
    }
    let mut changes: Vec<FileChange> = Vec::new();
    for f in r.files {
        check_path(&f.path)?;
        let name = f.path.rsplit('/').next().unwrap_or_default();
        if !f.path.starts_with(TEST_DIR) || !name.starts_with("test_") || !name.ends_with(".gd") {
            return Err(format!(
                "{} : les tests vont dans {TEST_DIR} et s'appellent test_*.gd",
                f.path
            ));
        }
        if changes.iter().any(|c| c.path() == f.path) {
            return Err(format!("{} apparaît deux fois", f.path));
        }
        if !f.content.contains("extends GutTest") {
            return Err(format!(
                "{} ne commence pas par « extends GutTest »",
                f.path
            ));
        }
        if !f.content.contains("func test_") {
            return Err(format!("{} ne contient aucune fonction test_…", f.path));
        }
        changes.push(match tree.iter().find(|t| t.path == f.path) {
            Some(t) => FileChange::Update {
                path: f.path,
                content: f.content,
                sha: t.sha.clone(),
            },
            None => FileChange::Create {
                path: f.path,
                content: f.content,
            },
        });
    }
    Ok((summary, changes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::{ChatRequest, ChatResponse, Priority};
    use orchestratix_scheduler::QueueConfig;
    use orchestratix_store::NewTicket;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TESTS: &str = r#"{"summary": "Vérifie le score.", "files": [{"path": "test/test_score.gd", "content": "extends GutTest\nfunc test_a() -> void:\n\tassert_eq(1, 1)\n"}]}"#;

    #[derive(Clone)]
    struct Fixed;

    #[derive(Debug, thiserror::Error)]
    #[error("jamais")]
    struct Never;

    impl Engine for Fixed {
        type Error = Never;
        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, Never> {
            assert!(req.messages[0].content.contains("testeur"));
            Ok(ChatResponse {
                message: ChatMessage::assistant(TESTS),
                prompt_tokens: 10,
                completion_tokens: 2,
                duration: Duration::ZERO,
            })
        }
        async fn unload(&self, _: &str) -> Result<(), Never> {
            Ok(())
        }
    }

    /// Faux Forgejo : PR n° 5 approuvée sur le commit « h », workflow présent,
    /// le commit des tests s'appelle « t ».
    async fn forge(with_workflow: bool) -> MockServer {
        let server = MockServer::start().await;
        let get = |p: &str, body: serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/repos/hugo/jeu{p}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
        };
        get(
            "/pulls/5",
            json!({"number": 5, "html_url": "http://f/5", "state": "open", "merged": false,
                   "head": {"ref": "orchestratix/ticket-1-1", "sha": "h"},
                   "base": {"ref": "main", "sha": "b"}}),
        )
        .mount(&server)
        .await;
        let mut tree = vec![json!({"path": "score.gd", "type": "blob", "size": 3, "sha": "s"})];
        if with_workflow {
            tree.push(json!({"path": WORKFLOW_PATH, "type": "blob", "size": 99999999, "sha": "w"}));
        }
        get("/git/trees/h", json!({"tree": tree, "truncated": false}))
            .mount(&server)
            .await;
        get("/contents/score.gd", json!({"content": "eA=="}))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5.diff"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("diff --git a/score.gd b/score.gd\n"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/contents"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "t"}})))
            .expect(if with_workflow { 1 } else { 0 })
            .mount(&server)
            .await;
        // La CI est d'abord en cours, puis rend son verdict.
        get(
            "/commits/t/status",
            json!({"state": "pending", "statuses": [{"status": "pending", "context": "tests"}]}),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
        server
    }

    async fn run(
        forge: &MockServer,
        store: &mut Store,
        id: TicketId,
    ) -> Result<TestOutcome, TesterError> {
        let (queue, worker) = GpuQueue::new(Fixed, QueueConfig::default());
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let config = TesterConfig {
            poll_interval: Duration::from_millis(5),
            ..Default::default()
        };
        let work = async move {
            let r = test_ticket(&queue, &client, store, id, &config).await;
            drop(queue);
            r
        };
        let (r, ()) = tokio::join!(work, worker.run());
        r
    }

    fn approved_ticket(store: &mut Store) -> TicketId {
        let mut t = store
            .create_ticket(NewTicket {
                title: "Score".into(),
                acceptance_criteria: vec!["Le score commence à 0".into()],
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
        t.approved_commit = Some("h".into());
        store.update(&t).unwrap();
        t.id
    }

    #[tokio::test]
    async fn green_ci_marks_the_ticket_ready() {
        let forge = forge(true).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/t/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"state": "success", "statuses": [{"status": "success", "context": "tests"}]}),
            ))
            .with_priority(2)
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = approved_ticket(&mut store);
        let o = run(&forge, &mut store, id).await.unwrap();
        assert_eq!(o.verdict, TestVerdict::Passed);
        assert_eq!(o.test_files, ["test/test_score.gd"]);
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InReview);
        assert_eq!(t.tested_commit.as_deref(), Some("t"));
        assert_eq!(t.approved_commit.as_deref(), Some("t"));
    }

    #[tokio::test]
    async fn red_ci_sends_the_log_back_to_the_developer() {
        let forge = forge(true).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/t/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "state": "failure",
                "statuses": [{"status": "failure", "context": "tests", "target_url": "http://f/run/1"}]
            })))
            .with_priority(2)
            .mount(&forge)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/issues/5/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"body": "un autre commentaire"},
                {"body": "<!-- orchestratix-ci sha=t -->\nLes tests Godot échouent.\n```\ntest_a: expected 1 got 2\n```"}
            ])))
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = approved_ticket(&mut store);
        let o = run(&forge, &mut store, id).await.unwrap();
        assert_eq!(o.verdict, TestVerdict::Failed);
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InProgress);
        assert_eq!(t.review_rejections, 1);
        assert!(t.review_feedback.unwrap().contains("expected 1 got 2"));
        assert_eq!(t.approved_commit, None);
    }

    #[tokio::test]
    async fn refuses_without_ci_or_approval() {
        let forge = forge(false).await;
        let mut store = Store::open_in_memory().unwrap();
        let id = approved_ticket(&mut store);
        let err = run(&forge, &mut store, id).await.unwrap_err();
        assert!(err.to_string().contains("depot preparer"), "{err}");

        let mut t = store.ticket(id).unwrap();
        t.approved_commit = Some("ancien".into());
        store.update(&t).unwrap();
        let err = run(&forge, &mut store, id).await.unwrap_err();
        assert!(err.to_string().contains("pas approuvé"), "{err}");
    }

    #[tokio::test]
    async fn no_ci_at_all_times_out() {
        let forge = forge(true).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/t/status"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"state": "pending", "statuses": null})),
            )
            .with_priority(1)
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = approved_ticket(&mut store);
        let (queue, worker) = GpuQueue::new(Fixed, QueueConfig::default());
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let config = TesterConfig {
            poll_interval: Duration::from_millis(5),
            ci_start_timeout: Duration::from_millis(30),
            ..Default::default()
        };
        let store_ref = &mut store;
        let work = async move {
            let r = test_ticket(&queue, &client, store_ref, id, &config).await;
            drop(queue);
            r
        };
        let (r, ()) = tokio::join!(work, worker.run());
        assert!(matches!(r, Err(TesterError::Ci(ref m)) if m.contains("aucune CI")));
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::InReview);
    }

    #[test]
    fn tests_must_stay_in_test_dir() {
        let ok = r#"{"summary": "Vérifie le score.", "files": [{"path": "test/test_score.gd", "content": "extends GutTest\nfunc test_a() -> void:\n\tassert_true(true)\n"}]}"#;
        let (_, changes) = parse_tests(ok, &[], 4).unwrap();
        assert!(matches!(&changes[0], FileChange::Create { .. }));

        for (raw, expected) in [
            (
                r#"{"summary": "x", "files": [{"path": "main.gd", "content": "extends GutTest\nfunc test_a():\n\tpass"}]}"#,
                "les tests vont dans",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "test/score.gd", "content": "extends GutTest\nfunc test_a():\n\tpass"}]}"#,
                "test_*.gd",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "test/test_a.gd", "content": "extends Node\nfunc test_a():\n\tpass"}]}"#,
                "extends GutTest",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "test/test_a.gd", "content": "extends GutTest\n"}]}"#,
                "aucune fonction",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "test/../main.gd", "content": "extends GutTest\nfunc test_a():\n\tpass"}]}"#,
                "chemin invalide",
            ),
        ] {
            let err = parse_tests(raw, &[], 4).unwrap_err();
            assert!(err.contains(expected), "{raw} → {err}");
        }
    }
}
