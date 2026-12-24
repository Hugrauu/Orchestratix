//! Le chef de projet répond aux questions des agents.
//!
//! Une question d'un agent passe d'abord par lui, avec l'objectif, les
//! exigences, les dossiers et le dépôt sous les yeux :
//!
//! - **d'ordinaire**, il répond à tout ce que ces documents ou le bon sens
//!   permettent de trancher, et ne transmet au chef d'orchestre que les vrais
//!   choix de produit ;
//! - **en roue libre** ([`Store::free_wheel`]), il répond à tout, y compris
//!   aux questions déjà publiées pour le chef d'orchestre et à celles du
//!   cadrage.
//!
//! Une demande de fichier n'est jamais transmise : ce qui est dans le dépôt
//! est montré aux agents, en premier s'il est nommé.

use std::collections::HashSet;

use orchestratix_core::{ChatMessage, Engine, Role, TicketId, project_kinds};
use orchestratix_forgejo::ForgejoClient;
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{DossierKind, Question, QuestionId, Store, StoreError};
use serde::Deserialize;

use crate::developer::{mentions, repository_context};
use crate::manager::{ManagerConfig, ManagerError, cut, repo_of};
use crate::{llm, questions, skills};

/// Réponse quand le chef de projet n'arrive pas à trancher en roue libre :
/// rien ne doit bloquer.
const DO_YOUR_BEST: &str =
    "Pas de précision : choisis la solution la plus simple et signale ton choix.";

/// Ce que le chef de projet a fait des questions d'un ticket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arbitration {
    /// Questions auxquelles il a répondu.
    pub answered: Vec<QuestionId>,
    /// Questions transmises au chef d'orchestre.
    pub escalated: Vec<QuestionId>,
}

/// Questions d'un ticket dont le chef de projet doit s'occuper.
fn open(store: &Store, ticket: Option<TicketId>) -> Result<Vec<Question>, StoreError> {
    let all = store.free_wheel();
    Ok(store
        .questions(ticket)?
        .into_iter()
        .filter(|q| q.answer.is_none() && (all || !q.for_conductor))
        .collect())
}

/// Tickets dont des questions attendent le chef de projet.
pub fn tickets_to_answer(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for q in open(store, None)? {
        if !out.contains(&q.ticket) && !store.ticket(q.ticket)?.status().is_final() {
            out.push(q.ticket);
        }
    }
    Ok(out)
}

/// Le chef de projet répond aux questions d'un ticket, ou les transmet.
pub async fn answer_questions<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<Arbitration, ManagerError> {
    let asked = open(store, Some(id))?;
    if asked.is_empty() {
        return Err(ManagerError::NotReady(format!(
            "aucune question à traiter sur le ticket {}",
            store.reference(id)
        )));
    }
    let free = store.free_wheel();
    let ticket = store.ticket(id)?;
    let repo = repo_of(&ticket)?;
    let info = forge.repository(&repo).await?;
    // Le travail en cours est sur la branche du ticket ; sinon, la branche
    // principale. L'arborescence se lit par empreinte de commit.
    let head = match &ticket.branch {
        Some(b) => forge.branch_head(&repo, b).await?,
        None => None,
    };
    let tree_ref = head.unwrap_or_else(|| info.default_branch.clone());
    let tree = if info.empty {
        Vec::new()
    } else {
        forge.tree(&repo, &tree_ref).await?
    };
    let texts: Vec<&str> = asked.iter().map(|q| q.text.as_str()).collect();
    let focus = format!("{}\n{}", skills::ticket_text(&ticket), texts.join("\n"));
    let files = if tree.is_empty() {
        "(dépôt vide)".to_string()
    } else {
        let budget = config.max_context_chars / 2;
        repository_context(forge, &repo, &tree_ref, &tree, budget, &focus).await?
    };
    let prompt = format!(
        "{}\n# Dépôt {repo}\n\n{files}\n\n# Questions à traiter\n\n{}",
        project_context(store, id)?,
        asked
            .iter()
            .map(|q| format!(
                "- {} ({}) : {}\n",
                q.id,
                q.asked_by.title().to_lowercase(),
                q.text
            ))
            .collect::<String>()
    );
    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    let system = skills::system_with_skills(
        store,
        id,
        &config.skills,
        skills::Usage {
            role: Role::ProjectManager,
            step: "reponses",
            kinds: &kinds,
            text: &focus,
        },
        system_prompt(free),
    )?;
    let ids: Vec<QuestionId> = asked.iter().map(|q| q.id).collect();
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens.min(2_048),
            schema: Some(&schema(free)),
            attempts: config.attempts,
            priority: ticket.priority,
            ticket: id,
            // Il répond : il ne pose pas de question à son tour.
            role: None,
            web: config.web.for_role(Role::ProjectManager),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| parse(raw, &ids, free),
    )
    .await
    .map_err(ManagerError::from);
    let decisions = match answer {
        Ok(a) => a.value,
        // Réponses inexploitables malgré les essais : rien ne bloque pour
        // autant.
        Err(ManagerError::Rejected(_)) => ids
            .iter()
            .map(|_| free.then(|| DO_YOUR_BEST.to_string()))
            .collect(),
        Err(e) => return Err(e),
    };
    let mut out = Arbitration::default();
    for (q, decision) in asked.iter().zip(decisions) {
        let decision = decision.or_else(|| {
            asks_for_files(&q.text, tree.iter().map(|f| f.path.as_str())).then(|| {
                "Les fichiers du dépôt te sont montrés, ceux que tu nommes en premier. Un \
fichier absent de la liste n'existe pas encore : crée-le s'il le faut."
                    .to_string()
            })
        });
        match decision {
            Some(text) => {
                questions::answer_as_manager(store, q.id, &text)?;
                out.answered.push(q.id);
            }
            None => {
                store.escalate_question(q.id)?;
                store.add_note(
                    id,
                    &format!(
                        "Chef de projet : question {} transmise au chef d'orchestre",
                        q.id
                    ),
                )?;
                out.escalated.push(q.id);
            }
        }
    }
    Ok(out)
}

/// Ce que l'équipe sait déjà : ticket, objectif, exigences, dossiers et
/// réponses précédentes.
fn project_context(store: &Store, id: TicketId) -> Result<String, StoreError> {
    let ticket = store.ticket(id)?;
    let objective = crate::dossier::objective_of(store, id)?;
    let mut s = format!(
        "# Objectif : {}\n\n{}\n",
        objective.title,
        cut(&objective.description, 4_000)
    );
    if ticket.id != objective.id {
        s.push_str(&format!(
            "\n# Ticket {} : {}\n\n{}\n",
            ticket.reference(),
            ticket.title,
            cut(&ticket.description, 4_000)
        ));
        for c in &ticket.acceptance_criteria {
            s.push_str(&format!("- {c}\n"));
        }
    }
    let mut seen = HashSet::new();
    let mut requirements = String::new();
    for r in store
        .ticket_requirements(id)?
        .into_iter()
        .chain(store.ticket_requirements(objective.id)?)
    {
        if seen.insert(r) {
            let r = store.requirement(r)?;
            requirements.push_str(&format!(
                "- {} {} (scénarios : {})\n",
                r.id,
                r.statement,
                r.scenarios_text()
            ));
        }
    }
    if !requirements.is_empty() {
        s.push_str(&format!("\n# Exigences\n\n{}\n", cut(&requirements, 6_000)));
    }
    for kind in DossierKind::ALL {
        if let Some(d) = store
            .dossier(kind, objective.id)?
            .filter(|d| !d.content.is_empty())
        {
            s.push_str(&format!(
                "\n# {}\n\n{}\n",
                crate::dossier::capitalize(crate::dossier::spec(kind).document),
                cut(&d.content, 6_000)
            ));
        }
    }
    let mut known: Vec<Question> = store.questions(Some(objective.id))?;
    if ticket.id != objective.id {
        known.extend(store.questions(Some(id))?);
    }
    known.retain(|q| q.answer.is_some());
    if !known.is_empty() {
        s.push_str(&format!(
            "\n# Questions déjà posées et réponses\n\n{}",
            cut(&crate::framing::transcript(&known), 6_000)
        ));
    }
    Ok(s)
}

/// Vrai si la question demande un fichier ou du code plutôt qu'une décision.
fn asks_for_files<'a>(text: &str, paths: impl IntoIterator<Item = &'a str>) -> bool {
    const REQUESTS: [&str; 12] = [
        "fournir",
        "fournis",
        "envoyer",
        "envoie",
        "montrer",
        "montre-moi",
        "partager",
        "transmettre",
        "donner",
        "contenu d",
        "accès au",
        "accéder",
    ];
    let low = text.to_lowercase();
    if ["fichier source", "fichiers source", "code source"]
        .iter()
        .any(|w| low.contains(w))
    {
        return true;
    }
    REQUESTS.iter().any(|w| low.contains(w))
        && (low.contains("fichier") || paths.into_iter().any(|p| mentions(text, p)))
}

fn decisions(free: bool) -> &'static [&'static str] {
    if free {
        &["repondre"]
    } else {
        &["repondre", "transmettre"]
    }
}

fn schema(free: bool) -> String {
    serde_json::json!({
        "type": "object",
        "properties": {
            "answers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": {"type": "string"},
                        "decision": {"type": "string", "enum": decisions(free)},
                        "answer": {"type": "string"}
                    },
                    "required": ["question", "decision", "answer"]
                }
            }
        },
        "required": ["answers"]
    })
    .to_string()
}

fn system_prompt(free: bool) -> String {
    let mut s = String::from(
        "Tu es chef de projet dans une équipe logicielle autonome. Des agents de ton équipe ont \
des questions. Tu leur réponds pour qu'ils avancent tout de suite.

Réponds uniquement avec un objet JSON de la forme \
{\"answers\": [{\"question\": \"Q-3\", \"decision\": \"repondre\", \"answer\": \"…\"}]}, avec une \
entrée par question.

- decision \"repondre\" : answer est une décision nette, en une à trois phrases : une valeur, un \
choix, un fichier, un comportement. Appuie-toi sur l'objectif, les exigences, les dossiers et le \
code ; s'ils ne disent rien, choisis la solution la plus simple qui respecte l'objectif.
- Une question technique, un détail, une valeur à régler ou un fichier du dépôt : tu réponds \
toujours toi-même. Pour un fichier, donne son chemin exact : il sera montré à l'agent.
- Ne contredis ni une exigence, ni une réponse déjà donnée.
",
    );
    s.push_str(if free {
        "- Le chef d'orchestre t'a confié toutes les décisions : tranche chaque question, sans \
rien renvoyer vers lui.\n"
    } else {
        "- decision \"transmettre\" (answer vide) : seulement pour un choix qui change ce que \
l'utilisateur verra du produit, que rien ne permet de déduire, et qui coûterait cher à changer \
plus tard. C'est l'exception : le chef d'orchestre ne veut pas être dérangé pour le reste.\n"
    });
    s.push_str("- Tout est écrit en français.");
    s
}

/// Réponses dans l'ordre des questions ; `None` : à transmettre.
fn parse(raw: &str, ids: &[QuestionId], free: bool) -> Result<Vec<Option<String>>, String> {
    #[derive(Deserialize)]
    struct Raw {
        answers: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        question: String,
        decision: String,
        #[serde(default)]
        answer: String,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    ids.iter()
        .map(|id| {
            let item = r
                .answers
                .iter()
                .find(|a| a.question.trim().eq_ignore_ascii_case(&id.to_string()))
                .ok_or_else(|| format!("il manque la réponse à {id}"))?;
            if !decisions(free).contains(&item.decision.as_str()) {
                return Err(format!(
                    "{id} : decision « {} » refusée : choisis parmi {}",
                    item.decision,
                    decisions(free).join(", ")
                ));
            }
            if item.decision == "transmettre" {
                return Ok(None);
            }
            let text = item.answer.trim();
            if text.is_empty() {
                return Err(format!("{id} : answer est vide"));
            }
            Ok(Some(text.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use orchestratix_store::NewTicket;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn forge() -> MockServer {
        let server = MockServer::start().await;
        for (url, body) in [
            (
                "/api/v1/repos/hugo/cb",
                json!({"full_name": "hugo/cb", "default_branch": "main", "empty": false}),
            ),
            (
                "/api/v1/repos/hugo/cb/git/trees/main",
                json!({"tree": [
                    {"path": "scripts/ball.gd", "type": "blob", "size": 12, "sha": "a"}
                ], "truncated": false}),
            ),
            (
                "/api/v1/repos/hugo/cb/contents/scripts/ball.gd",
                json!({"content": "ZXh0ZW5kcyBOb2RlCg=="}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(url))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        server
    }

    fn ask(store: &mut Store, texts: &[&str]) -> (TicketId, Vec<QuestionId>) {
        let t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        let texts: Vec<String> = texts.iter().map(|s| s.to_string()).collect();
        let q = questions::record(store, Role::Developer, t.id, &texts).unwrap();
        (t.id, q.iter().map(|q| q.id).collect())
    }

    async fn run(store: &mut Store, id: TicketId, answers: &[&str]) -> Arbitration {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        with_queue(answers, async |q| {
            answer_questions(q, &client, store, id, &ManagerConfig::default()).await
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_manager_answers_and_escalates_only_product_choices() {
        let mut store = Store::open_in_memory().unwrap();
        let (id, q) = ask(
            &mut store,
            &[
                "Quelle vitesse ?",
                "Un ou deux joueurs ?",
                "Peux-tu me fournir le fichier scripts/ball.gd ?",
            ],
        );
        assert_eq!(tickets_to_answer(&store).unwrap(), [id]);
        let raw = json!({"answers": [
            {"question": q[0].to_string(), "decision": "repondre", "answer": "300 pixels par seconde"},
            {"question": q[1].to_string(), "decision": "transmettre", "answer": ""},
            {"question": q[2].to_string(), "decision": "transmettre", "answer": ""}
        ]})
        .to_string();
        let out = run(&mut store, id, &[&raw]).await;
        // Une demande de fichier ne va jamais au chef d'orchestre.
        assert_eq!(out.answered, [q[0], q[2]]);
        assert_eq!(out.escalated, [q[1]]);
        assert!(store.question(q[1]).unwrap().waits_for_conductor());
        assert!(tickets_to_answer(&store).unwrap().is_empty());
        let text = store.ticket(id).unwrap().description;
        assert!(text.contains("Précision du chef de projet"), "{text}");
        assert!(text.contains("300 pixels par seconde"));
        assert!(text.contains("scripts/ball.gd"));
    }

    #[tokio::test]
    async fn in_free_wheel_every_question_gets_an_answer() {
        let mut store = Store::open_in_memory().unwrap();
        let (id, q) = ask(&mut store, &["Un ou deux joueurs ?"]);
        // Déjà transmise au chef d'orchestre quand la roue libre est activée.
        store.escalate_question(q[0]).unwrap();
        assert!(tickets_to_answer(&store).unwrap().is_empty());
        store.set_free_wheel(true);
        assert_eq!(tickets_to_answer(&store).unwrap(), [id]);
        // « transmettre » est refusé ; après les essais, rien ne bloque.
        let raw = json!({"answers": [
            {"question": q[0].to_string(), "decision": "transmettre", "answer": ""}
        ]})
        .to_string();
        let out = run(&mut store, id, &[&raw, &raw, &raw]).await;
        assert_eq!(out.answered, [q[0]]);
        assert!(out.escalated.is_empty());
        let q = store.question(q[0]).unwrap();
        assert_eq!(q.answer.as_deref(), Some(DO_YOUR_BEST));
        assert!(q.answered_by_manager);
    }

    #[test]
    fn file_requests_are_recognised() {
        let paths = ["scripts/ball.gd"];
        for yes in [
            "Pouvez-vous fournir les fichiers sources ?",
            "Merci de me donner ball.gd",
            "Quel est le contenu du fichier project.godot ?",
        ] {
            assert!(asks_for_files(yes, paths), "{yes}");
        }
        for no in [
            "Quelle vitesse pour la balle ?",
            "Faut-il donner une vie de plus par niveau ?",
            "ball.gd doit-il gérer le son ?",
        ] {
            assert!(!asks_for_files(no, paths), "{no}");
        }
    }
}
