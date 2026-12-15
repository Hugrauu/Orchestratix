//! Agent relecteur : relit la pull request d'un ticket, approuve ou demande
//! des changements.
//!
//! Déroulé :
//!
//! 1. le ticket doit être « En revue » avec une pull request ouverte ;
//! 2. l'agent lit le diff de la PR (dans la limite d'un budget) et les
//!    critères d'acceptation du ticket ;
//! 3. le modèle rend un verdict JSON contraint par un schéma : approuver, ou
//!    demander des changements avec la liste des problèmes à corriger ;
//! 4. l'avis est publié sur la PR dans Forgejo ;
//! 5. s'il y a des changements à faire, les remarques sont enregistrées pour
//!    le développeur et le ticket repasse « En cours ». Au troisième renvoi,
//!    le ticket passe « Bloqué » pour que le chef de projet le redécoupe ou
//!    le réattribue.
//!
//! Pour garder un regard indépendant, le relecteur travaille à température
//! nulle et peut utiliser un autre modèle que le développeur.

use orchestratix_core::{
    ChatMessage, Engine, Role, SkillSet, Ticket, TicketId, TicketStatus, project_kinds,
};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, RepoRef, ReviewEvent, ReviewPosted};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Store, StoreError};
use serde::Deserialize;
use tracing::{info, warn};

use crate::{llm, skills};

/// Réglages de l'agent relecteur.
#[derive(Debug, Clone)]
pub struct ReviewerConfig {
    /// Modèle utilisé.
    pub model: String,
    /// Fenêtre de contexte demandée au moteur, en tokens.
    pub context_tokens: u32,
    /// Longueur maximale d'une réponse du modèle, en tokens.
    pub max_answer_tokens: u32,
    /// Température (nulle par défaut, pour un avis stable).
    pub temperature: f32,
    /// Budget de caractères pour le diff montré au modèle.
    pub max_diff_chars: usize,
    /// Nombre d'essais si la réponse du modèle est invalide.
    pub attempts: u32,
    /// Compétences de l'équipe (celles du relecteur sont ajoutées au prompt).
    pub skills: SkillSet,
    /// Recherche web en lecture seule (coupée si SearXNG n'est pas
    /// configuré, ou par poste).
    pub web: crate::web::WebAccess,
}

impl Default for ReviewerConfig {
    fn default() -> Self {
        Self {
            // Choisi par la ligne de commande (config.toml).
            model: String::new(),
            context_tokens: 16_384,
            max_answer_tokens: 2_048,
            temperature: 0.0,
            max_diff_chars: 40_000,
            attempts: 2,
            skills: SkillSet::default(),
            web: crate::web::WebAccess::default(),
        }
    }
}

/// Verdict du relecteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// La PR répond au ticket.
    Approved,
    /// La PR doit être corrigée.
    ChangesRequested,
}

/// Résultat d'une relecture.
#[derive(Debug, Clone)]
pub struct ReviewOutcome {
    /// Verdict.
    pub verdict: Verdict,
    /// Résumé de l'avis.
    pub summary: String,
    /// Problèmes à corriger (ou remarques non bloquantes si approuvée).
    pub problems: Vec<String>,
    /// Façon dont l'avis a été publié dans Forgejo.
    pub posted: ReviewPosted,
    /// Vrai si le ticket a été renvoyé trop de fois et passe au chef de projet.
    pub escalated: bool,
    /// Commit relu.
    pub reviewed_commit: String,
    /// Tokens lus, tous essais compris.
    pub prompt_tokens: u32,
    /// Tokens générés, tous essais compris.
    pub completion_tokens: u32,
}

/// Échec d'une relecture. Le ticket reste « En revue ».
#[derive(Debug, thiserror::Error)]
pub enum ReviewerError {
    /// Le ticket ne peut pas être relu maintenant.
    #[error("ticket non prêt pour la relecture : {0}")]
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
}

/// Fait relire la pull request d'un ticket.
pub async fn review_ticket<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ReviewerConfig,
) -> Result<ReviewOutcome, ReviewerError> {
    let mut ticket = store.ticket(id)?;
    if ticket.status() != TicketStatus::InReview {
        return Err(ReviewerError::NotReady(format!(
            "état « {} »",
            ticket.status()
        )));
    }
    let number = ticket
        .pull_request
        .ok_or_else(|| ReviewerError::NotReady("aucune pull request".into()))?;
    let repo = ticket
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| ReviewerError::NotReady("aucun dépôt associé".into()))?;
    info!(ticket = id.0, pr = number, "relecteur au travail");

    // PR vide, ou fermée sans fusion : rien à relire, le ticket repart chez
    // le développeur au lieu de rester coincé « En revue ».
    let pr = forge.pull_request(&repo, number).await?;
    let problem = if !pr.open && !pr.merged {
        Some(format!(
            "La pull request n° {number} a été fermée sans être fusionnée : repars de la branche principale avec une nouvelle pull request."
        ))
    } else if pr.open
        && forge
            .pull_request_diff(&repo, number)
            .await?
            .trim()
            .is_empty()
    {
        Some(format!(
            "La pull request n° {number} ne contient aucun changement par rapport à la branche principale : écris réellement le code demandé par le ticket."
        ))
    } else {
        None
    };
    if let Some(problem) = problem {
        warn!(ticket = id.0, pr = number, "{problem}");
        if !pr.open {
            ticket.pull_request = None;
            ticket.branch = None;
        }
        ticket.review_feedback = Some(format!("- {problem}"));
        ticket.approved_commit = None;
        ticket.tested_commit = None;
        store.update(&ticket)?;
        let escalated = llm::send_back(store, &mut ticket, &format!("Relecteur : {problem}"))?;
        return Ok(ReviewOutcome {
            verdict: Verdict::ChangesRequested,
            summary: problem.clone(),
            problems: vec![problem],
            posted: ReviewPosted::AsRequested,
            escalated,
            reviewed_commit: pr.head_sha,
            prompt_tokens: 0,
            completion_tokens: 0,
        });
    }

    let result = review(queue, forge, store, &ticket, &repo, number, config).await;
    let mut outcome = match result {
        Ok(o) => o,
        Err(e) => {
            warn!(ticket = id.0, error = %e, "relecture impossible");
            store.add_note(id, &format!("Relecture impossible : {e}"))?;
            return Err(e);
        }
    };

    match outcome.verdict {
        Verdict::Approved => {
            ticket.approved_commit = Some(outcome.reviewed_commit.clone());
            store.update(&ticket)?;
            store.add_note(
                id,
                &format!(
                    "Relecteur ({}) : pull request n° {number} approuvée. {}",
                    config.model, outcome.summary
                ),
            )?;
        }
        Verdict::ChangesRequested => {
            ticket.review_feedback = Some(format_problems(&outcome.problems));
            store.update(&ticket)?;
            let note = format!(
                "Relecteur ({}) : changements demandés sur la pull request n° {number} ({} problème(s)). {}",
                config.model,
                outcome.problems.len(),
                outcome.summary
            );
            outcome.escalated = llm::send_back(store, &mut ticket, &note)?;
        }
    }
    Ok(outcome)
}

async fn review<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    ticket: &Ticket,
    repo: &RepoRef,
    number: u64,
    config: &ReviewerConfig,
) -> Result<ReviewOutcome, ReviewerError> {
    let pr = forge.pull_request(repo, number).await?;
    if !pr.open {
        return Err(ReviewerError::NotReady(format!(
            "la pull request n° {number} est fermée ou fusionnée"
        )));
    }
    let mut diff = forge.pull_request_diff(repo, number).await?;
    if diff.trim().is_empty() {
        return Err(ReviewerError::NotReady(format!(
            "la pull request n° {number} ne contient aucun changement"
        )));
    }
    if diff.len() > config.max_diff_chars {
        let mut cut = config.max_diff_chars;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        diff.truncate(cut);
        diff.push_str("\n[… diff tronqué : trop long pour être relu en entier]\n");
    }
    let tree = forge.tree(repo, &pr.head_sha).await?;
    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    let system = skills::system_with_skills(
        store,
        ticket.id,
        &config.skills,
        skills::Usage {
            role: Role::Reviewer,
            step: "relecture",
            kinds: &kinds,
            text: &skills::ticket_text(ticket),
        },
        system_prompt(),
    )?;

    let messages = vec![
        ChatMessage::system(system),
        ChatMessage::user(review_prompt(
            ticket,
            number,
            &diff,
            ticket.tested_commit.as_deref() == Some(pr.head_sha.as_str()),
        )),
    ];
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: Some(VERDICT_SCHEMA),
            attempts: config.attempts,
            priority: ticket.priority,
            ticket: ticket.id,
            role: Some(Role::Reviewer),
            web: config.web.for_role(Role::Reviewer),
        },
        messages,
        parse_verdict,
    )
    .await
    .map_err(|e| match e {
        llm::AskError::Store(e) => ReviewerError::Store(e),
        llm::AskError::Model(e) => ReviewerError::Model(e),
        llm::AskError::Rejected(e) => ReviewerError::Rejected(e),
        llm::AskError::Question(q) => ReviewerError::Question(q),
    })?;
    let (verdict, summary, problems) = answer.value;

    let mut body = format!("{summary}\n");
    if !problems.is_empty() {
        body.push_str(match verdict {
            Verdict::Approved => "\nRemarques non bloquantes :\n",
            Verdict::ChangesRequested => "\nÀ corriger :\n",
        });
        body.push_str(&format_problems(&problems));
        body.push('\n');
    }
    body.push_str(&format!(
        "\n---\nRelu par l'agent relecteur d'Orchestratix ({}).",
        config.model
    ));
    let event = match verdict {
        Verdict::Approved => ReviewEvent::Approve,
        Verdict::ChangesRequested => ReviewEvent::RequestChanges,
    };
    let posted = forge.review(repo, number, event, &body).await?;

    Ok(ReviewOutcome {
        verdict,
        summary,
        problems,
        posted,
        escalated: false,
        reviewed_commit: pr.head_sha,
        prompt_tokens: answer.prompt_tokens,
        completion_tokens: answer.completion_tokens,
    })
}

fn format_problems(problems: &[String]) -> String {
    problems
        .iter()
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn system_prompt() -> String {
    String::from(
        "Tu es relecteur de code dans une équipe logicielle autonome. Tu relis une pull request \
écrite par un collègue développeur et tu décides si elle peut avancer vers les tests.

Règles :
- Réponds uniquement avec un objet JSON de la forme \
{\"verdict\": \"approve\", \"summary\": \"…\", \"problems\": [\"…\"]}.
- verdict vaut \"approve\" si la PR réalise le ticket et ne contient pas d'erreur bloquante, \
sinon \"request_changes\".
- Demande des changements uniquement pour : un critère d'acceptation non rempli, un bug, une erreur \
de syntaxe, du code qui ne peut pas fonctionner, ou un fichier modifié sans rapport avec le ticket.
- Ne bloque pas pour une question de goût ou de style.
- Avec \"request_changes\", problems liste chaque problème en une phrase concrète qui dit quoi \
corriger et dans quel fichier. Avec \"approve\", problems peut contenir des remarques non bloquantes.
- summary : une à deux phrases en français.",
    )
}

fn review_prompt(ticket: &Ticket, number: u64, diff: &str, ci_green: bool) -> String {
    let mut s = format!("# Ticket {} : {}\n\n", ticket.reference(), ticket.title);
    if !ticket.description.is_empty() {
        s.push_str(&ticket.description);
        s.push_str("\n\n");
    }
    if !ticket.acceptance_criteria.is_empty() {
        s.push_str("Critères d'acceptation :\n");
        for c in &ticket.acceptance_criteria {
            s.push_str(&format!("- {c}\n"));
        }
        s.push('\n');
    }
    if ci_green {
        s.push_str(
            "La CI est au vert : les tests écrits par le testeur avant le code, qui vérifient les \
critères d'acceptation, passent. Ne demande des changements que pour un vrai bug ou du code sans \
rapport avec le ticket.\n\n",
        );
    }
    s.push_str(&format!(
        "# Pull request n° {number} (diff)\n\n```diff\n{diff}\n```\n"
    ));
    s
}

/// Schéma JSON imposé au verdict.
const VERDICT_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "verdict": {"type": "string", "enum": ["approve", "request_changes"]},
    "summary": {"type": "string"},
    "problems": {"type": "array", "items": {"type": "string"}}
  },
  "required": ["verdict", "summary", "problems"]
}"#;

/// Lit et vérifie le verdict du modèle. Renvoie la raison du refus.
fn parse_verdict(raw: &str) -> Result<(Verdict, String, Vec<String>), String> {
    #[derive(Deserialize)]
    struct Raw {
        verdict: String,
        summary: String,
        #[serde(default)]
        problems: Vec<String>,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    let summary = r.summary.trim().to_owned();
    if summary.is_empty() {
        return Err("summary est vide".into());
    }
    let problems: Vec<String> = r
        .problems
        .into_iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    let verdict = match r.verdict.as_str() {
        "approve" => Verdict::Approved,
        "request_changes" if problems.is_empty() => {
            return Err(
                "request_changes sans aucun problème listé : dis précisément quoi corriger".into(),
            );
        }
        "request_changes" => Verdict::ChangesRequested,
        other => return Err(format!("verdict inconnu « {other} »")),
    };
    Ok((verdict, summary, problems))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::developer::{DeveloperConfig, work_on_ticket};
    use orchestratix_core::{ChatRequest, ChatResponse, Priority};
    use orchestratix_scheduler::QueueConfig;
    use orchestratix_store::NewTicket;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn verdict_parsing() {
        let (v, s, p) =
            parse_verdict(r#"{"verdict": "approve", "summary": "Bien.", "problems": []}"#).unwrap();
        assert_eq!((v, s.as_str(), p.len()), (Verdict::Approved, "Bien.", 0));

        let (v, _, p) = parse_verdict(
            r#"{"verdict": "request_changes", "summary": "Non.", "problems": ["main.gd : yield est du Godot 3", " "]}"#,
        )
        .unwrap();
        assert_eq!(v, Verdict::ChangesRequested);
        assert_eq!(p, ["main.gd : yield est du Godot 3"]);

        for (raw, expected) in [
            ("oui", "JSON illisible"),
            (
                r#"{"verdict": "request_changes", "summary": "Non.", "problems": []}"#,
                "sans aucun problème",
            ),
            (
                r#"{"verdict": "peut-être", "summary": "?", "problems": []}"#,
                "verdict inconnu",
            ),
            (
                r#"{"verdict": "approve", "summary": " ", "problems": []}"#,
                "summary est vide",
            ),
        ] {
            assert!(parse_verdict(raw).unwrap_err().contains(expected), "{raw}");
        }
    }

    /// Moteur factice qui renvoie des réponses préparées, dans l'ordre, et
    /// garde les demandes reçues.
    #[derive(Clone, Default)]
    struct Scripted {
        answers: Arc<Mutex<VecDeque<String>>>,
        seen: Arc<Mutex<Vec<ChatRequest>>>,
    }

    #[derive(Debug, thiserror::Error)]
    #[error("plus de réponse préparée")]
    struct Exhausted;

    impl Engine for Scripted {
        type Error = Exhausted;
        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, Exhausted> {
            self.seen.lock().unwrap().push(req.clone());
            let content = self.answers.lock().unwrap().pop_front().ok_or(Exhausted)?;
            Ok(ChatResponse {
                message: ChatMessage::assistant(content),
                prompt_tokens: 50,
                completion_tokens: 5,
                duration: Duration::ZERO,
                stop: Default::default(),
            })
        }
        async fn unload(&self, _: &str) -> Result<(), Exhausted> {
            Ok(())
        }
    }

    /// Faux Forgejo avec un dépôt Godot et une PR n° 5 ouverte.
    async fn forge() -> MockServer {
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
        for branch in ["main", "h"] {
            get(
                &format!("/git/trees/{branch}"),
                json!({"tree": [{"path": "project.godot", "type": "blob", "size": 3, "sha": "p"},
                                {"path": "main.gd", "type": "blob", "size": 3, "sha": "m"}],
                       "truncated": false}),
            )
            .mount(&server)
            .await;
        }
        get("/contents/project.godot", json!({"content": "eA=="}))
            .mount(&server)
            .await;
        get("/contents/main.gd", json!({"content": "eA=="}))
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
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5.diff"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "diff --git a/main.gd b/main.gd\n+yield(get_tree(), \"idle_frame\")\n",
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/contents"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "c"}})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"number": 5, "html_url": "http://f/5"})),
            )
            .mount(&server)
            .await;
        server
    }

    const WRITE: &str = r#"{"summary": "Code.", "files": [{"path": "main.gd", "action": "write", "content": "extends Node\n"}]}"#;
    const REJECT: &str = r#"{"verdict": "request_changes", "summary": "Syntaxe Godot 3.", "problems": ["main.gd : remplacer yield par await"]}"#;
    const APPROVE: &str =
        r#"{"verdict": "approve", "summary": "Conforme au ticket.", "problems": []}"#;

    enum Step {
        Develop,
        Review,
    }

    /// Joue une suite d'étapes avec un même moteur factice.
    async fn play(
        steps: &[Step],
        answers: &[&str],
        forge: &MockServer,
        store: &mut Store,
        id: TicketId,
    ) -> (Vec<String>, Scripted) {
        let engine = Scripted::default();
        engine
            .answers
            .lock()
            .unwrap()
            .extend(answers.iter().map(|s| s.to_string()));
        let (queue, worker) = GpuQueue::new(engine.clone(), QueueConfig::default());
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let work = async move {
            let mut log = Vec::new();
            for step in steps {
                let line = match step {
                    Step::Develop => {
                        match work_on_ticket(
                            &queue,
                            &client,
                            store,
                            id,
                            &DeveloperConfig::default(),
                        )
                        .await
                        {
                            Ok(o) => format!("dev ok revised={}", o.revised),
                            Err(e) => format!("dev erreur {e}"),
                        }
                    }
                    Step::Review => {
                        match review_ticket(&queue, &client, store, id, &ReviewerConfig::default())
                            .await
                        {
                            Ok(o) => format!("relecture {:?} escalade={}", o.verdict, o.escalated),
                            Err(e) => format!("relecture erreur {e}"),
                        }
                    }
                };
                log.push(line);
            }
            drop(queue);
            log
        };
        let (log, ()) = tokio::join!(work, worker.run());
        (log, engine)
    }

    fn ticket(store: &mut Store) -> TicketId {
        store
            .create_ticket(NewTicket {
                title: "Attendre une image".into(),
                acceptance_criteria: vec!["Le code est en Godot 4".into()],
                priority: Priority::Normal,
                repository: Some("hugo/jeu".into()),
                ..Default::default()
            })
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn empty_pull_request_goes_back_to_the_developer() {
        let forge = forge().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5.diff"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .with_priority(1)
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket(&mut store);
        let (log, engine) = play(
            &[Step::Develop, Step::Review],
            &[WRITE],
            &forge,
            &mut store,
            id,
        )
        .await;
        assert_eq!(log[1], "relecture ChangesRequested escalade=false");
        // Aucun appel au modèle pour relire une PR vide.
        assert_eq!(engine.answers.lock().unwrap().len(), 0);
        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InProgress);
        assert!(t.review_feedback.unwrap().contains("aucun changement"));
    }

    #[tokio::test]
    async fn identical_files_are_not_a_change() {
        let forge = forge().await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket(&mut store);
        let same = r#"{"summary": "Rien.", "files": [{"path": "main.gd", "action": "write", "content": "x"}]}"#;
        let (log, _) = play(&[Step::Develop], &[same, same], &forge, &mut store, id).await;
        assert!(log[0].contains("identiques"), "{}", log[0]);
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Blocked);
    }

    #[tokio::test]
    async fn changes_requested_then_fixed_then_approved() {
        let forge = forge().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/reviews"))
            .and(body_partial_json(json!({"event": "REQUEST_CHANGES"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 1})))
            .expect(1)
            .mount(&forge)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/reviews"))
            .and(body_partial_json(json!({"event": "APPROVED"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 2})))
            .expect(1)
            .mount(&forge)
            .await;

        let mut store = Store::open_in_memory().unwrap();
        let id = ticket(&mut store);
        let (log, engine) = play(
            &[Step::Develop, Step::Review, Step::Develop, Step::Review],
            &[WRITE, REJECT, WRITE, APPROVE],
            &forge,
            &mut store,
            id,
        )
        .await;
        assert_eq!(
            log,
            [
                "dev ok revised=false",
                "relecture ChangesRequested escalade=false",
                "dev ok revised=true",
                "relecture Approved escalade=false",
            ]
        );

        // Le développeur a bien reçu les remarques du relecteur.
        let seen = engine.seen.lock().unwrap();
        assert!(
            seen[2].messages[1]
                .content
                .contains("remplacer yield par await")
        );
        // Le relecteur relit à température nulle.
        assert_eq!(seen[1].temperature, Some(0.0));
        // Projet Godot : le développeur et le relecteur reçoivent la
        // compétence Godot 4, notée dans le journal.
        for i in [0, 1] {
            let system = &seen[i].messages[0].content;
            assert!(system.contains("## godot4-gdscript"), "{system}");
            assert!(system.contains("KinematicBody2D"), "{system}");
        }
        let notes: Vec<_> = store
            .events(id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        for note in [
            "Compétences (Développeur) : developpement-tdd, godot4-gdscript",
            "Compétences (Relecteur) : godot4-gdscript, grille-de-relecture, securite-gdscript",
        ] {
            assert!(notes.iter().any(|n| n == note), "{notes:?}");
        }

        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InReview);
        assert_eq!(t.review_rejections, 1);
        assert_eq!(t.review_feedback, None);
        assert_eq!(t.pull_request, Some(5));
        assert_eq!(t.approved_commit.as_deref(), Some("h"));
    }

    #[tokio::test]
    async fn third_rejection_escalates_to_project_manager() {
        let forge = forge().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls/5/reviews"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 1})))
            .mount(&forge)
            .await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket(&mut store);
        use Step::*;
        let (log, _) = play(
            &[Develop, Review, Develop, Review, Develop, Review, Develop],
            &[WRITE, REJECT, WRITE, REJECT, WRITE, REJECT, WRITE],
            &forge,
            &mut store,
            id,
        )
        .await;
        assert_eq!(log[5], "relecture ChangesRequested escalade=true");
        assert!(log[6].starts_with("dev ok"), "{}", log[6]); // relançable depuis « Bloqué »
        let t = store.ticket(id).unwrap();
        assert_eq!(t.review_rejections, 3);
        let notes: Vec<_> = store
            .events(id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(notes.iter().any(|n| n.contains("chef de projet")));
    }

    #[tokio::test]
    async fn review_requires_a_pull_request_in_review() {
        let forge = forge().await;
        let mut store = Store::open_in_memory().unwrap();
        let id = ticket(&mut store);
        let (log, _) = play(&[Step::Review], &[], &forge, &mut store, id).await;
        assert!(log[0].contains("non prêt"), "{}", log[0]);
    }
}
