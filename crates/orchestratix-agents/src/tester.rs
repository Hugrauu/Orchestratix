//! Agent testeur, en TDD : il écrit les tests d'un ticket avant le code,
//! puis juge la pull request sur le résultat de la CI.
//!
//! Déroulé :
//!
//! 1. ticket sans branche ni PR : le modèle écrit des tests GUT qui vérifient
//!    les critères d'acceptation, uniquement dans `test/`, sur une nouvelle
//!    branche partie de la branche principale (qui doit avoir le workflow de
//!    tests, `orchestratix depot preparer`) ;
//! 2. le développeur ajoute le code sur cette branche et ouvre la PR ;
//! 3. le testeur attend le résultat de la CI dans Forgejo, sans modèle. Le
//!    code n'est jamais exécuté par Orchestratix lui-même, seulement dans les
//!    conteneurs de la CI ;
//! 4. CI verte : le commit est marqué testé (critères vérifiés) ; rouge : le
//!    journal des tests est transmis au développeur et le ticket repasse
//!    « En cours » (au troisième renvoi, il est escaladé au chef de projet).

use std::time::Duration;

use orchestratix_core::{
    ChatMessage, Engine, Role, SkillSet, Ticket, TicketId, TicketStatus, project_kinds,
};
use orchestratix_forgejo::{
    CiCheck, Commit, FileChange, ForgejoClient, ForgejoError, RepoRef, TreeFile,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Store, StoreError};
use serde::Deserialize;
use tracing::{info, warn};

use crate::ci;
use crate::developer::{free_branch, repository_context};
use crate::godot_ci::{TEST_DIR, WORKFLOW_PATH};
use crate::guard::check_path;
use crate::{llm, skills};

/// Réglages de l'agent testeur.
#[derive(Debug, Clone)]
pub struct TesterConfig {
    /// Modèle utilisé.
    pub model: String,
    /// Fenêtre de contexte demandée au moteur, en tokens.
    pub context_tokens: u32,
    /// Longueur maximale d'une réponse du modèle, en tokens.
    pub max_answer_tokens: u32,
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
    /// Compétences de l'équipe (celles du testeur dev sont ajoutées au prompt).
    pub skills: SkillSet,
    /// Recherche web en lecture seule (coupée si SearXNG n'est pas
    /// configuré, ou par poste).
    pub web: crate::web::WebAccess,
}

impl Default for TesterConfig {
    fn default() -> Self {
        Self {
            // Choisi par la ligne de commande (config.toml).
            model: String::new(),
            context_tokens: 16_384,
            max_answer_tokens: 6_144,
            temperature: 0.1,
            max_context_chars: 32_000,
            max_test_files: 4,
            attempts: 2,
            ci_start_timeout: Duration::from_secs(5 * 60),
            ci_timeout: Duration::from_secs(30 * 60),
            poll_interval: Duration::from_secs(10),
            skills: SkillSet::default(),
            web: crate::web::WebAccess::default(),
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

/// Tests écrits avant le code.
#[derive(Debug, Clone)]
pub struct TestsWritten {
    /// Résumé des tests.
    pub summary: String,
    /// Fichiers de test écrits.
    pub test_files: Vec<String>,
    /// Branche du ticket, où le développeur ajoutera le code.
    pub branch: String,
    /// Tokens lus, tous essais compris.
    pub prompt_tokens: u32,
    /// Tokens générés, tous essais compris.
    pub completion_tokens: u32,
}

/// Verdict de la CI sur la pull request d'un ticket.
#[derive(Debug, Clone)]
pub struct TestOutcome {
    /// Verdict.
    pub verdict: TestVerdict,
    /// Commit testé.
    pub commit: String,
    /// Détail des vérifications de la CI.
    pub checks: Vec<CiCheck>,
    /// Rapport d'échec transmis au développeur.
    pub failure_report: Option<String>,
    /// Vrai si le ticket a été renvoyé trop de fois et passe au chef de projet.
    pub escalated: bool,
}

/// Échec du testeur. Le ticket ne change pas d'état.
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
    /// L'agent a posé des questions au chef d'orchestre : le ticket attend ses réponses.
    #[error("{}", crate::llm::question_message(.0))]
    Question(Vec<orchestratix_store::QuestionId>),
    /// La CI ne s'est pas lancée ou n'a pas fini à temps.
    #[error("CI : {0}")]
    Ci(String),
}

/// Vrai si le testeur doit écrire les tests du ticket avant le code : pas
/// encore de branche ni de pull request.
pub fn needs_tests_first(ticket: &Ticket) -> bool {
    !ticket.goal
        && ticket.branch.is_none()
        && ticket.pull_request.is_none()
        && matches!(
            ticket.status(),
            TicketStatus::New | TicketStatus::Planned | TicketStatus::InProgress
        )
}

/// TDD, première étape : le testeur écrit les tests GUT du ticket, avant le
/// code, sur une nouvelle branche partie de la branche principale.
pub async fn write_tests<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &TesterConfig,
) -> Result<TestsWritten, TesterError> {
    let mut ticket = store.ticket(id)?;
    if !needs_tests_first(&ticket) {
        return Err(TesterError::NotReady(
            "les tests sont déjà écrits ou le ticket n'est pas à faire".into(),
        ));
    }
    let repo = ticket
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| TesterError::NotReady("aucun dépôt associé".into()))?;
    info!(ticket = id.0, "testeur : tests d'abord");
    let result = write(queue, forge, store, &ticket, &repo, config).await;
    match result {
        Ok(written) => {
            ticket.branch = Some(written.branch.clone());
            store.update(&ticket)?;
            let note = format!(
                "Testeur ({}) : tests écrits avant le code sur {} ({})",
                config.model,
                written.branch,
                written.test_files.join(", ")
            );
            if ticket.status() == TicketStatus::InProgress {
                store.add_note(id, &note)?;
            } else {
                if ticket.status() == TicketStatus::New {
                    store.transition(&mut ticket, TicketStatus::Planned, "Pris en charge")?;
                }
                store.transition(&mut ticket, TicketStatus::InProgress, &note)?;
            }
            Ok(written)
        }
        Err(e) => {
            warn!(ticket = id.0, error = %e, "tests impossibles");
            store.add_note(id, &format!("Testeur : tests impossibles ({e})"))?;
            if matches!(e, TesterError::Rejected(_)) && ticket.status() != TicketStatus::New {
                if ticket.status() == TicketStatus::Planned {
                    store.transition(
                        &mut ticket,
                        TicketStatus::InProgress,
                        "Testeur au travail",
                    )?;
                }
                store.transition(
                    &mut ticket,
                    TicketStatus::Blocked,
                    &format!("Bloqué : le testeur n'arrive pas à écrire les tests ({e})"),
                )?;
            }
            Err(e)
        }
    }
}

async fn write<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    ticket: &Ticket,
    repo: &RepoRef,
    config: &TesterConfig,
) -> Result<TestsWritten, TesterError> {
    let info = forge.repository(repo).await?;
    let tree = forge.tree(repo, &info.default_branch).await?;
    if !tree.iter().any(|f| f.path == WORKFLOW_PATH) {
        return Err(TesterError::NotReady(format!(
            "le dépôt n'a pas de CI de tests ({WORKFLOW_PATH}) : lancez « orchestratix depot preparer {repo} »"
        )));
    }
    let context = repository_context(
        forge,
        repo,
        &info.default_branch,
        &tree,
        config.max_context_chars,
        &skills::ticket_text(ticket),
    )
    .await?;
    let requirements: Vec<orchestratix_core::Requirement> = store
        .ticket_requirements(ticket.id)?
        .into_iter()
        .map(|r| store.requirement(r))
        .collect::<Result<_, _>>()?;
    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    let system = skills::system_with_skills(
        store,
        ticket.id,
        &config.skills,
        skills::Usage {
            role: Role::DevTester,
            step: "tests",
            kinds: &kinds,
            text: &skills::ticket_text(ticket),
        },
        system_prompt(config.max_test_files),
    )?;
    let messages = vec![
        ChatMessage::system(system),
        ChatMessage::user(tester_prompt(ticket, &requirements, &context)),
    ];
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: Some(TESTS_SCHEMA),
            attempts: config.attempts,
            priority: ticket.priority,
            ticket: ticket.id,
            role: Some(Role::DevTester),
            web: config.web.for_role(Role::DevTester),
        },
        messages,
        |raw| parse_tests(raw, &tree, config.max_test_files),
    )
    .await
    .map_err(|e| match e {
        llm::AskError::Store(e) => TesterError::Store(e),
        llm::AskError::Model(e) => TesterError::Model(e),
        llm::AskError::Rejected(e) => TesterError::Rejected(e),
        llm::AskError::Question(q) => TesterError::Question(q),
    })?;
    let (summary, changes) = answer.value;
    let test_files: Vec<String> = changes.iter().map(|c| c.path().to_owned()).collect();
    let branch = free_branch(forge, repo, ticket).await?;
    forge
        .commit(
            repo,
            &Commit {
                branch: info.default_branch,
                new_branch: Some(branch.clone()),
                message: format!(
                    "{} Tests : {}\n\n{summary}\n\nAgent : testeur ({})",
                    ticket.reference(),
                    ticket.title,
                    config.model
                ),
                changes,
            },
        )
        .await?;
    Ok(TestsWritten {
        summary,
        test_files,
        branch,
        prompt_tokens: answer.prompt_tokens,
        completion_tokens: answer.completion_tokens,
    })
}

/// Attend le verdict de la CI sur la pull request d'un ticket « En revue ».
/// Verte : le commit est marqué testé. Rouge : le journal des tests part
/// chez le développeur et le ticket repasse « En cours ».
pub async fn check_ci(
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
    let pr = forge.pull_request(&repo, number).await?;
    if !pr.open {
        return Err(TesterError::NotReady(format!(
            "la pull request n° {number} est fermée ou fusionnée"
        )));
    }
    let commit = pr.head_sha;
    info!(
        ticket = id.0,
        pr = number,
        commit = short(&commit),
        "testeur : attente de la CI"
    );
    let wait = ci::CiWait {
        start_timeout: config.ci_start_timeout,
        timeout: config.ci_timeout,
        poll_interval: config.poll_interval,
    };
    let (passed, checks) = match ci::wait(forge, &repo, &commit, &wait).await {
        Ok(r) => r,
        Err(e) => {
            let e = match e {
                ci::WaitError::Forge(e) => TesterError::Forge(e),
                ci::WaitError::Timeout(m) => TesterError::Ci(m),
            };
            warn!(ticket = id.0, error = %e, "CI sans verdict");
            store.add_note(id, &format!("Tests impossibles : {e}"))?;
            return Err(e);
        }
    };
    if passed {
        ticket.tested_commit = Some(commit.clone());
        store.update(&ticket)?;
        store.add_note(
            id,
            &format!(
                "Testeur : la CI réussit sur la pull request n° {number} (commit {}), les critères sont vérifiés",
                short(&commit)
            ),
        )?;
        return Ok(TestOutcome {
            verdict: TestVerdict::Passed,
            commit,
            checks,
            failure_report: None,
            escalated: false,
        });
    }
    let report = ci::failure_report(forge, &repo, number, &commit, &checks).await?;
    ticket.review_feedback = Some(format!(
        "Les tests de la CI échouent sur la pull request (commit {}). \
Corrige le code pour que les tests passent, sans modifier les tests.\n\n{report}",
        short(&commit)
    ));
    ticket.approved_commit = None;
    ticket.tested_commit = None;
    store.update(&ticket)?;
    let note = format!(
        "Testeur : la CI échoue sur la pull request n° {number} (commit {})",
        short(&commit)
    );
    let escalated = llm::send_back(store, &mut ticket, &note)?;
    Ok(TestOutcome {
        verdict: TestVerdict::Failed,
        commit,
        checks,
        failure_report: Some(report),
        escalated,
    })
}

pub(crate) fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn system_prompt(max_files: usize) -> String {
    format!(
        "Tu es testeur dans une équipe qui développe un jeu avec Godot 4 en TDD : tu écris les tests \
automatiques GUT d'un ticket AVANT que le code existe. Le développeur écrira ensuite le code pour \
les faire passer.

Règles :
- Réponds uniquement avec un objet JSON de la forme \
{{\"summary\": \"…\", \"files\": [{{\"path\": \"test/test_….gd\", \"content\": \"…\"}}]}}.
- Écris uniquement dans le dossier test/, dans des fichiers nommés test_*.gd, au plus {max_files}. \
Tu ne modifies jamais le code du jeu.
- Les tests utilisent GUT (voir tes compétences) et tournent sans écran.
- Le code du ticket n'existe pas encore : choisis toi-même des chemins de scripts (res://…), des \
noms de fonctions et de signaux simples et évidents ; le développeur s'y conformera. Réutilise ce \
qui existe déjà dans le dépôt. Garde peu de tests, courts et indépendants.
- summary : une à deux phrases en français sur ce que vérifient les tests."
    )
}

fn tester_prompt(
    ticket: &Ticket,
    requirements: &[orchestratix_core::Requirement],
    context: &str,
) -> String {
    let mut s = format!("# Ticket {} : {}\n\n", ticket.reference(), ticket.title);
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
    if !requirements.is_empty() {
        // Traçabilité : l'équipe de test retrouve les tests de chaque
        // exigence par ce commentaire.
        s.push_str(
            "Exigences servies : écris au moins un test par scénario QUAND/ALORS (la situation \
QUAND, puis la vérification du résultat ALORS). Au-dessus de chaque fonction de test, mets un \
commentaire qui cite l'exigence vérifiée et le scénario, par exemple « # EXG-001 : Rebond ».\n",
        );
        for r in requirements {
            s.push_str(&format!("- {} {}\n", r.id, r.statement));
            for sc in &r.scenarios {
                s.push_str(&format!("  - {sc}\n"));
            }
        }
        s.push('\n');
    }
    s.push_str(&format!("# Dépôt actuel (branche principale)\n\n{context}"));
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
                stop: Default::default(),
            })
        }
        async fn unload(&self, _: &str) -> Result<(), Never> {
            Ok(())
        }
    }

    /// Faux Forgejo : branche principale avec (ou sans) le workflow, PR n° 5
    /// dont le commit de tête est « h ».
    async fn forge(with_workflow: bool) -> MockServer {
        let server = MockServer::start().await;
        let get = |p: &str, body: serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/repos/hugo/jeu{p}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
        };
        get(
            "",
            json!({"full_name": "hugo/jeu", "default_branch": "main", "empty": false}),
        )
        .mount(&server)
        .await;
        get(
            "/pulls/5",
            json!({"number": 5, "html_url": "http://f/5", "state": "open", "merged": false,
                   "head": {"ref": "orchestratix/ticket-1-1", "sha": "h"},
                   "base": {"ref": "main", "sha": "b"}}),
        )
        .mount(&server)
        .await;
        let mut tree = vec![
            json!({"path": "project.godot", "type": "blob", "size": 99999999, "sha": "p"}),
            json!({"path": "score.gd", "type": "blob", "size": 3, "sha": "s"}),
        ];
        if with_workflow {
            tree.push(json!({"path": WORKFLOW_PATH, "type": "blob", "size": 99999999, "sha": "w"}));
        }
        get("/git/trees/main", json!({"tree": tree, "truncated": false}))
            .mount(&server)
            .await;
        get("/contents/score.gd", json!({"content": "eA=="}))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/jeu/branches/orchestratix/ticket-1-1",
            ))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "absente"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/contents"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "t"}})))
            .mount(&server)
            .await;
        // La CI est d'abord en cours, puis rend son verdict.
        get(
            "/commits/h/status",
            json!({"state": "pending", "statuses": [{"status": "pending", "context": "tests"}]}),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
        server
    }

    fn config() -> TesterConfig {
        TesterConfig {
            poll_interval: Duration::from_millis(5),
            ..Default::default()
        }
    }

    async fn write(
        forge: &MockServer,
        store: &mut Store,
        id: TicketId,
    ) -> Result<TestsWritten, TesterError> {
        let (queue, worker) = GpuQueue::new(Fixed, QueueConfig::default());
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let work = async move {
            let r = write_tests(&queue, &client, store, id, &config()).await;
            drop(queue);
            r
        };
        let (r, ()) = tokio::join!(work, worker.run());
        r
    }

    fn new_ticket(store: &mut Store) -> TicketId {
        let mut t = store
            .create_ticket(NewTicket {
                title: "Score".into(),
                acceptance_criteria: vec!["Le score commence à 0".into()],
                priority: Priority::Normal,
                repository: Some("hugo/jeu".into()),
                ..Default::default()
            })
            .unwrap();
        store.transition(&mut t, TicketStatus::Planned, "").unwrap();
        t.id
    }

    fn ticket_in_review(store: &mut Store) -> TicketId {
        let id = new_ticket(store);
        let mut t = store.ticket(id).unwrap();
        for s in [TicketStatus::InProgress, TicketStatus::InReview] {
            store.transition(&mut t, s, "").unwrap();
        }
        t.pull_request = Some(5);
        t.branch = Some("orchestratix/ticket-1-1".into());
        store.update(&t).unwrap();
        t.id
    }

    #[tokio::test]
    async fn tests_come_first_on_a_new_branch() {
        let forge = forge(true).await;
        let mut store = Store::open_in_memory().unwrap();
        let id = new_ticket(&mut store);
        assert!(needs_tests_first(&store.ticket(id).unwrap()));
        let w = write(&forge, &mut store, id).await.unwrap();
        assert_eq!(w.test_files, ["test/test_score.gd"]);
        assert_eq!(w.branch, "orchestratix/ticket-1-1");
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InProgress);
        assert_eq!(t.branch.as_deref(), Some("orchestratix/ticket-1-1"));
        assert!(!needs_tests_first(&t));
        // Projet Godot : le testeur dev reçoit ses compétences, dont GUT.
        let notes: Vec<_> = store
            .events(id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(
            notes.iter().any(|n| n
                == "Compétences (Testeur dev) : godot4-gdscript, tests-avant-le-code, tests-gut"),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn no_tests_without_ci_workflow() {
        let forge = forge(false).await;
        let mut store = Store::open_in_memory().unwrap();
        let id = new_ticket(&mut store);
        let err = write(&forge, &mut store, id).await.unwrap_err();
        assert!(err.to_string().contains("depot preparer"), "{err}");
        assert_eq!(store.ticket(id).unwrap().branch, None);
    }

    #[tokio::test]
    async fn green_ci_marks_the_commit_tested() {
        let forge = forge(true).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/h/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"state": "success", "statuses": [{"status": "success", "context": "tests"}]}),
            ))
            .with_priority(2)
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket_in_review(&mut store);
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let o = check_ci(&client, &mut store, id, &config()).await.unwrap();
        assert_eq!(o.verdict, TestVerdict::Passed);
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InReview);
        assert_eq!(t.tested_commit.as_deref(), Some("h"));
    }

    #[tokio::test]
    async fn red_ci_sends_the_log_back_to_the_developer() {
        let forge = forge(true).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/h/status"))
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
                {"body": "<!-- orchestratix-ci sha=h -->\nLes tests Godot échouent.\n```\ntest_a: expected 1 got 2\n```"}
            ])))
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket_in_review(&mut store);
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let o = check_ci(&client, &mut store, id, &config()).await.unwrap();
        assert_eq!(o.verdict, TestVerdict::Failed);
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InProgress);
        assert_eq!(t.review_rejections, 1);
        assert!(t.review_feedback.unwrap().contains("expected 1 got 2"));
        assert_eq!(t.tested_commit, None);
    }

    #[tokio::test]
    async fn no_ci_at_all_times_out() {
        let forge = forge(true).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/commits/h/status"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"state": "pending", "statuses": null})),
            )
            .with_priority(1)
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket_in_review(&mut store);
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let config = TesterConfig {
            poll_interval: Duration::from_millis(5),
            ci_start_timeout: Duration::from_millis(30),
            ..Default::default()
        };
        let r = check_ci(&client, &mut store, id, &config).await;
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
