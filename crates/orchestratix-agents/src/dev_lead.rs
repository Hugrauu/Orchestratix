//! Responsable dev : découpe les tickets globaux du chef de projet en tâches
//! de développement, chacune reliée aux exigences qu'elle sert.
//!
//! - **Architecture** : le découpage part du dossier écrit par l'architecte
//!   et validé par le chef de projet et le chef d'orchestre (voir [`crate::architect`]) ;
//!   le développeur le lit ensuite dans `docs/architecture.md` avec le reste
//!   du dépôt.
//! - **Découpage** : chaque tâche cite les exigences (`EXG-…`) du ticket
//!   global qu'elle sert ; toutes les exigences du ticket global doivent être
//!   servies.
//! - **Anomalies** : à priorité égale, elles passent avant les nouvelles
//!   tâches (voir [`crate::manager::next_ticket`]).

use std::collections::BTreeSet;

use orchestratix_core::{
    ChatMessage, Engine, Moscow, Requirement, RequirementId, Role, Ticket, TicketId, TicketStatus,
    project_kinds,
};
use orchestratix_forgejo::{ForgejoClient, RepoRef};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Framing, Store};
use tracing::{info, warn};

use crate::developer::repository_context;
use crate::manager::{
    GoalPlan, ManagerConfig, ManagerError, TASK_RULES, Task, check_tasks, create_tasks, cut,
    parse_decision, repo_of,
};
use crate::{llm, skills};

/// Découpe un ticket global en tâches planifiées.
pub async fn split_global<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<GoalPlan, ManagerError> {
    let mut global = store.ticket(id)?;
    if !global.goal || global.parent.is_none() {
        return Err(ManagerError::NotReady(format!(
            "le ticket {} n'est pas un ticket global",
            global.reference()
        )));
    }
    if !matches!(
        global.status(),
        TicketStatus::Planned | TicketStatus::Blocked
    ) || !store.children(id)?.is_empty()
        || store.framing(id)? != Framing::Off
    {
        return Err(ManagerError::NotReady(format!(
            "le ticket global {} est déjà découpé (état « {} »)",
            global.reference(),
            global.status()
        )));
    }
    let repo = repo_of(&global)?;
    info!(global = id.0, repo = %repo, "responsable dev : découpage");
    match split(queue, forge, store, &global, &repo, config).await {
        Ok((summary, tasks, prompt_tokens, completion_tokens)) => {
            let tickets = create_tasks(
                store,
                &global,
                &tasks,
                &format!(
                    "Planifié par le responsable dev (ticket global {})",
                    global.reference()
                ),
            )?;
            for (ticket, task) in tickets.iter().zip(&tasks) {
                let reqs: Vec<RequirementId> = task
                    .requirements
                    .iter()
                    .filter_map(|r| r.parse().ok())
                    .collect();
                store.link_ticket_requirements(*ticket, &reqs)?;
            }
            store.transition(
                &mut global,
                TicketStatus::InProgress,
                &format!(
                    "Responsable dev ({}) : découpé en {} tâche(s) : {}. {summary}",
                    config.model,
                    tickets.len(),
                    store.references(&tickets)
                ),
            )?;
            // tasks.md de la version suit le découpage ; un échec (branche
            // protégée…) n'arrête pas l'équipe.
            if let Err(e) = crate::documents::publish(forge, store, &repo.to_string()).await {
                warn!(global = id.0, error = %e, "documents non publiés");
            }
            Ok(GoalPlan {
                goal: id,
                summary,
                tickets,
                prompt_tokens,
                completion_tokens,
            })
        }
        // Question posée au chef d'orchestre : le ticket global attend sa réponse.
        Err(e @ ManagerError::Question(_)) => Err(e),
        Err(e) => {
            warn!(global = id.0, error = %e, "découpage impossible");
            let note = format!("Responsable dev : découpage impossible ({e})");
            if global.status() == TicketStatus::Blocked {
                store.add_note(id, &note)?;
            } else {
                store.transition(&mut global, TicketStatus::Blocked, &note)?;
            }
            Err(e)
        }
    }
}

async fn split<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    global: &Ticket,
    repo: &RepoRef,
    config: &ManagerConfig,
) -> Result<(String, Vec<Task>, u32, u32), ManagerError> {
    let reqs: Vec<Requirement> = store
        .ticket_requirements(global.id)?
        .into_iter()
        .map(|r| store.requirement(r))
        .collect::<Result<_, _>>()?;
    let info = forge.repository(repo).await?;
    let architecture = crate::architect::approved_text(store, global.id)?;
    let (context, kinds) = if info.empty {
        ("(dépôt vide)".to_string(), Vec::new())
    } else {
        let tree = forge.tree(repo, &info.default_branch).await?;
        let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
        let context = repository_context(
            forge,
            repo,
            &info.default_branch,
            &tree,
            config.max_context_chars,
            &skills::ticket_text(global),
        )
        .await?;
        (context, kinds)
    };

    let mut prompt = format!(
        "# Ticket global {} : {}\n\n{}\n\n",
        global.reference(),
        global.title,
        global.description
    );
    prompt.push_str("# Exigences à servir\n\n");
    for r in &reqs {
        prompt.push_str(&format!(
            "- {} {} (scénarios : {})\n",
            r.id,
            r.statement,
            r.scenarios_text()
        ));
    }
    if let Some(a) = &architecture {
        prompt.push_str(&format!(
            "\n# Architecture validée par le chef d'orchestre\n\n{}\n",
            cut(a, 12_000)
        ));
    }
    let others: Vec<Ticket> = store
        .tickets()?
        .into_iter()
        .filter(|t| !t.goal && t.repository == global.repository)
        .filter(|t| t.status() != TicketStatus::Abandoned)
        .collect();
    if !others.is_empty() {
        prompt.push_str("\n# Tâches déjà connues (ne les recrée pas)\n\n");
        for t in others.iter().take(40) {
            prompt.push_str(&format!(
                "- {} [{}] {}\n",
                t.reference(),
                t.status(),
                t.title
            ));
        }
    }
    prompt.push_str(&format!("\n# Dépôt {repo}\n\n{context}"));

    let max = config.max_tickets;
    let system = skills::system_with_skills(
        store,
        global.id,
        &config.skills,
        skills::Usage {
            role: Role::DevLead,
            step: "decoupage",
            kinds: &kinds,
            text: &skills::ticket_text(global),
        },
        split_system_prompt(max),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: Some(TASKS_SCHEMA),
            attempts: config.attempts,
            priority: global.priority,
            ticket: global.id,
            role: Some(Role::DevLead),
            web: config.web.for_role(Role::DevLead),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| {
            let (_, reason, tasks) = parse_decision(raw, &["plan"])?;
            check_tasks(&tasks, 1, max)?;
            check_requirements(&tasks, &reqs)?;
            Ok((reason, tasks))
        },
    )
    .await?;
    let (summary, tasks) = answer.value;
    Ok((
        summary,
        tasks,
        answer.prompt_tokens,
        answer.completion_tokens,
    ))
}

/// Chaque tâche sert au moins une exigence du ticket global, et toutes les
/// exigences (sauf « wont ») sont servies.
fn check_requirements(tasks: &[Task], reqs: &[Requirement]) -> Result<(), String> {
    if reqs.is_empty() {
        return Ok(());
    }
    let mut covered = BTreeSet::new();
    for t in tasks {
        if t.requirements.is_empty() {
            return Err(format!(
                "la tâche « {} » ne cite aucune exigence dans requirements",
                t.title
            ));
        }
        for r in &t.requirements {
            let id: RequirementId = r.parse()?;
            if !reqs.iter().any(|x| x.id == id) {
                return Err(format!(
                    "la tâche « {} » cite {id}, qui n'est pas une exigence de ce ticket global",
                    t.title
                ));
            }
            covered.insert(id);
        }
    }
    let missing: Vec<String> = reqs
        .iter()
        .filter(|r| r.priority != Moscow::Wont && !covered.contains(&r.id))
        .map(|r| r.id.to_string())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "exigences servies par aucune tâche : {}",
            missing.join(", ")
        ))
    }
}

const TASKS_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "decision": {"type": "string", "enum": ["plan"]},
    "reason": {"type": "string"},
    "tickets": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "title": {"type": "string"},
          "description": {"type": "string"},
          "acceptance_criteria": {"type": "array", "items": {"type": "string"}},
          "requirements": {"type": "array", "items": {"type": "string"}}
        },
        "required": ["title", "description", "acceptance_criteria", "requirements"]
      }
    }
  },
  "required": ["decision", "reason", "tickets"]
}"#;

fn split_system_prompt(max: usize) -> String {
    format!(
        "Tu es responsable du développement dans une équipe logicielle autonome (un développeur, \
un relecteur, un testeur). Le chef de projet te confie un ticket global et les exigences qu'il \
doit satisfaire ; tu le découpes en tâches de développement.

Règles :
- Réponds uniquement avec un objet JSON de la forme \
{{\"decision\": \"plan\", \"reason\": \"…\", \"tickets\": [{{\"title\": \"…\", \"description\": \"…\", \
\"acceptance_criteria\": [\"…\"], \"requirements\": [\"EXG-001\"]}}]}}.
- reason : le plan en une ou deux phrases.
- requirements : les exigences que la tâche sert, parmi celles du ticket global. Chaque tâche en \
cite au moins une, et chaque exigence est servie par au moins une tâche.
- Les critères d'acceptation reprennent les critères mesurables des exigences servies.
- Suis l'architecture validée quand elle est donnée : composants, fichiers, séquences et états \
qu'elle décrit ; une tâche ne la contredit pas.
- Au plus {max} tâches, dans l'ordre où elles doivent être faites : une tâche ne dépend que des \
précédentes. Commence par le strict minimum qui fonctionne.
{TASK_RULES}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use orchestratix_core::{Priority, RequirementStatus};
    use orchestratix_store::{NewRequirement, NewTicket};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Un objectif cadré avec un ticket global relié à deux exigences.
    fn global(store: &mut Store) -> (TicketId, Vec<RequirementId>) {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        let mut reqs = Vec::new();
        for (s, c) in [
            ("Le jeu doit donner 3 vies", "3 vies au départ"),
            (
                "La raquette doit bouger au clavier",
                "flèches gauche et droite",
            ),
        ] {
            let r = store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: s.into(),
                    scenarios: vec![orchestratix_core::Scenario {
                        name: "Cas nominal".into(),
                        when: "on joue".into(),
                        then: c.into(),
                    }],
                    version: Some("v0.1".into()),
                    ..Default::default()
                })
                .unwrap();
            store
                .set_requirement_status(r.id, RequirementStatus::Reviewed, None)
                .unwrap();
            store
                .set_requirement_status(r.id, RequirementStatus::Baselined, None)
                .unwrap();
            reqs.push(r.id);
        }
        let mut g = store
            .create_ticket(NewTicket {
                title: "[v0.1] Règles".into(),
                description: "Vies et raquette".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(goal),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        store.link_ticket_requirements(g.id, &reqs).unwrap();
        store.transition(&mut g, TicketStatus::Planned, "").unwrap();
        (g.id, reqs)
    }

    async fn forge() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"full_name": "hugo/cb", "default_branch": "main", "empty": false}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/git/trees/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [{"path": "project.godot", "type": "blob", "size": 12, "sha": "s1"}],
                "truncated": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/contents/project.godot"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"content": "W2FwcGxpY2F0aW9uXQo="})),
            )
            .mount(&server)
            .await;
        server
    }

    fn task(title: &str, reqs: &[&str]) -> serde_json::Value {
        json!({"title": title, "description": "Faire ceci", "acceptance_criteria": ["Ça marche"],
               "requirements": reqs})
    }

    #[tokio::test]
    async fn splits_with_requirements() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (id, reqs) = global(&mut store);
        // Une tâche sans exigence, puis une exigence oubliée, puis le bon plan.
        let no_req = json!({"decision": "plan", "reason": "x",
            "tickets": [task("Vies", &[]), task("Raquette", &["EXG-002"])]})
        .to_string();
        let missing = json!({"decision": "plan", "reason": "x",
            "tickets": [task("Raquette", &["EXG-002"])]})
        .to_string();
        let good = json!({"decision": "plan", "reason": "Raquette puis vies",
            "tickets": [task("Raquette", &["EXG-002"]), task("Vies", &["EXG-001", "EXG-002"])]})
        .to_string();
        let plan = with_queue(&[&no_req, &missing, &good], async |q| {
            crate::manager::plan_goal(
                q,
                &client,
                &mut store,
                id,
                &ManagerConfig {
                    model: "test".into(),
                    ..Default::default()
                },
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(plan.tickets.len(), 2);
        assert_eq!(
            store.ticket_requirements(plan.tickets[0]).unwrap(),
            [reqs[1]]
        );
        assert_eq!(store.ticket_requirements(plan.tickets[1]).unwrap(), reqs);
        let g = store.ticket(id).unwrap();
        assert_eq!(g.status(), TicketStatus::InProgress);
        let notes: Vec<_> = store
            .events(id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(
            notes
                .last()
                .unwrap()
                .starts_with("Responsable dev (test) : découpé en 2")
        );
    }

    #[test]
    fn next_step_sends_global_tickets_to_the_dev_lead() {
        use crate::manager::{Step, next_step};
        let mut store = Store::open_in_memory().unwrap();
        let (id, _) = global(&mut store);
        let none = Default::default();
        assert_eq!(
            next_step(&store, &none, &Default::default()).unwrap(),
            Some(Step::Split(id))
        );
    }

    #[test]
    fn anomalies_come_first_at_equal_priority() {
        let mut store = Store::open_in_memory().unwrap();
        let mut ids = Vec::new();
        for anomaly in [false, true] {
            let mut t = store
                .create_ticket(NewTicket {
                    title: "t".into(),
                    anomaly,
                    ..Default::default()
                })
                .unwrap();
            store.transition(&mut t, TicketStatus::Planned, "").unwrap();
            ids.push(t.id);
        }
        assert_eq!(
            crate::manager::next_ticket(&store, &Default::default()).unwrap(),
            Some(ids[1])
        );
    }
}
