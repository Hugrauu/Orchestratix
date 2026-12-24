//! Équipe de test : vérifie que le logiciel respecte les exigences, en
//! dehors du flux de développement.
//!
//! - **Chef testeur** : dès que des exigences sont validées par le chef d'orchestre, il écrit
//!   le plan de vérification : pour chaque exigence, au moins une
//!   vérification avec sa méthode (I inspection, A analyse, D démonstration,
//!   T test), une procédure et un critère de réussite. Une vérification peut
//!   couvrir plusieurs exigences.
//! - **Testeur** : quand un ticket global est terminé, il lance la campagne
//!   de vérification de ses exigences sur la branche principale :
//!   - T, sans modèle : la CI de la branche principale est verte et chaque
//!     exigence est citée (`# EXG-…`) dans un test de `test/` (le testeur dev
//!     place ces commentaires) ;
//!   - I et A : le modèle lit le code et rend un verdict argumenté ;
//!   - D : jouée par le chef d'orchestre à la recette, jamais par un agent.
//!
//!   Chaque échec ouvre une anomalie (ticket prioritaire relié aux exigences)
//!   pour le responsable dev ; après trois anomalies sur la même
//!   vérification, la décision revient au chef d'orchestre. Les résultats alimentent la
//!   matrice de conformité.

use std::collections::BTreeSet;

use orchestratix_core::documents::requirement_refs;
use orchestratix_core::{
    ChatMessage, Engine, Moscow, Priority, Requirement, RequirementId, RequirementStatus, Role,
    Ticket, TicketId, TicketStatus, Verification, VerificationId, VerificationMethod,
    project_kinds,
};
use orchestratix_forgejo::{CiState, ForgejoClient};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Framing, NewTicket, NewVerification, Store, StoreError};
use serde::Deserialize;
use tracing::info;

use crate::developer::repository_context;
use crate::manager::{ManagerConfig, ManagerError, repo_of};
use crate::{llm, skills};

/// Préfixe du titre d'une anomalie ouverte par le testeur.
fn anomaly_prefix(v: VerificationId) -> String {
    format!("[{v}]")
}

/// Exigences validées d'un objectif cadré.
fn baselined(store: &Store, objective: TicketId) -> Result<Vec<Requirement>, StoreError> {
    Ok(store
        .ticket_requirements(objective)?
        .into_iter()
        .map(|r| store.requirement(r))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|r| r.status == RequirementStatus::Baselined && r.priority != Moscow::Wont)
        .collect())
}

/// Exigences validées d'un objectif qu'aucune vérification ne couvre encore.
pub fn uncovered(store: &Store, objective: TicketId) -> Result<Vec<Requirement>, StoreError> {
    let t = store.ticket(objective)?;
    let repo = t.repository.clone().unwrap_or_default();
    let verifs = store.verifications(Some(&repo))?;
    Ok(baselined(store, objective)?
        .into_iter()
        .filter(|r| {
            !verifs
                .iter()
                .any(|v| v.is_active() && v.requirements.contains(&r.id))
        })
        .collect())
}

/// Vérifications écartées par la qualité pour une même exigence au-delà
/// desquelles la suivante est acceptée sans relecture, pour ne jamais
/// rester sans plan de vérification.
pub const MAX_REJECTIONS: usize = 2;

/// Vérifications écartées par la qualité pour ces exigences, avec la raison.
fn rejected_for(
    store: &Store,
    repo: &str,
    reqs: &[Requirement],
) -> Result<Vec<Verification>, StoreError> {
    Ok(store
        .verifications(Some(repo))?
        .into_iter()
        .filter(|v| !v.is_active() && reqs.iter().any(|r| v.requirements.contains(&r.id)))
        .collect())
}

/// Objectifs dont le plan de vérification est à écrire ou à compléter.
pub fn objectives_to_verify(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if t.goal
            && t.parent.is_none()
            && !matches!(t.status(), TicketStatus::Abandoned)
            && store.framing(t.id)? == Framing::Written
            && crate::architect::cleared(store, t.id)?
            && !uncovered(store, t.id)?.is_empty()
        {
            out.push(t.id);
        }
    }
    Ok(out)
}

/// Vérifications (hors démonstrations) des exigences d'un ticket.
fn verifications_of(store: &Store, ticket: &Ticket) -> Result<Vec<Verification>, StoreError> {
    let reqs = store.ticket_requirements(ticket.id)?;
    let repo = ticket.repository.clone().unwrap_or_default();
    Ok(store
        .verifications(Some(&repo))?
        .into_iter()
        .filter(|v| v.is_active() && v.requirements.iter().any(|r| reqs.contains(r)))
        .collect())
}

fn anomalies_for(store: &Store, v: VerificationId) -> Result<Vec<Ticket>, StoreError> {
    let prefix = anomaly_prefix(v);
    Ok(store
        .tickets()?
        .into_iter()
        .filter(|t| t.anomaly && t.title.starts_with(&prefix))
        .collect())
}

/// Vérifications d'un ticket global à (re)passer : jamais exécutées, ou en
/// échec alors que l'anomalie ouverte est close.
fn to_run(store: &Store, global: &Ticket) -> Result<Vec<Verification>, StoreError> {
    let latest = store.latest_results(global.repository.as_deref())?;
    let mut out = Vec::new();
    for v in verifications_of(store, global)? {
        if v.method == VerificationMethod::Demonstration {
            continue;
        }
        let run = match latest.get(&v.id) {
            None => true,
            Some(r) if r.passed => false,
            Some(_) => {
                // Une anomalie à la fois ; une nouvelle après chaque échec,
                // sans limite : le travail reprend toujours.
                anomalies_for(store, v.id)?
                    .iter()
                    .all(|a| a.status().is_final())
            }
        };
        if run {
            out.push(v);
        }
    }
    Ok(out)
}

/// Tickets globaux terminés dont la campagne de vérification est à lancer.
pub fn globals_to_check(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if t.goal
            && t.parent.is_some()
            && t.status() == TicketStatus::Done
            && !to_run(store, &t)?.is_empty()
        {
            out.push(t.id);
        }
    }
    Ok(out)
}

// --- Chef testeur : plan de vérification --------------------------------

/// Écrit les vérifications des exigences validées non couvertes d'un objectif.
pub async fn plan_verification<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    objective: TicketId,
    config: &ManagerConfig,
) -> Result<Vec<VerificationId>, ManagerError> {
    let goal = store.ticket(objective)?;
    let repo = repo_of(&goal)?.to_string();
    let todo = uncovered(store, objective)?;
    if todo.is_empty() {
        return Ok(Vec::new());
    }
    let mut prompt = format!(
        "# Objectif {}\n\n{}\n\n# Exigences à couvrir\n\n",
        goal.reference(),
        goal.description
    );
    for r in &todo {
        prompt.push_str(&format!(
            "- {} [{}] {} (scénarios : {})\n",
            r.id,
            r.version.as_deref().unwrap_or("?"),
            r.statement,
            r.scenarios_text()
        ));
    }
    if let Some(architecture) = crate::architect::approved_text(store, objective)? {
        prompt.push_str(&format!(
            "\n# Architecture validée (composants, séquences, états, prévision de déploiement)\n\n{}\n",
            crate::manager::cut(&architecture, 12_000)
        ));
    }
    let rejected = rejected_for(store, &repo, &todo)?;
    if !rejected.is_empty() {
        prompt.push_str(
            "\n# Vérifications écartées par le responsable qualité (à ne pas refaire)\n\n",
        );
        for v in &rejected {
            prompt.push_str(&format!(
                "- {} ({}) {} : {}\n",
                v.id,
                v.method.letter(),
                v.title,
                v.review_note.as_deref().unwrap_or("sans raison")
            ));
        }
    }
    let max = config.max_requirements;
    let system = skills::system_with_skills(
        store,
        goal.id,
        &config.skills,
        skills::Usage {
            role: Role::TestLead,
            step: "plan-verification",
            kinds: &[],
            text: &skills::ticket_text(&goal),
        },
        {
            let mut system = plan_system_prompt(max);
            if store.free_wheel() {
                system.push_str(
                    "\n- Personne ne jouera de démonstration : n'utilise D que si ni T, ni A, ni I \
ne peuvent convenir.",
                );
            }
            system
        },
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: Some(PLAN_SCHEMA),
            attempts: config.attempts,
            priority: goal.priority,
            ticket: goal.id,
            role: Some(Role::TestLead),
            web: config.web.for_role(Role::TestLead),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| parse_plan(raw, max, &todo),
    )
    .await;
    let planned = match answer {
        Ok(a) => a.value,
        Err(e) => {
            let e = ManagerError::from(e);
            store.add_note(
                objective,
                &format!("Chef testeur : plan de vérification impossible ({e})"),
            )?;
            return Err(e);
        }
    };
    let mut ids = Vec::new();
    for p in planned {
        let v = store.create_verification(NewVerification {
            repository: repo.clone(),
            title: p.title,
            method: p.method,
            procedure: p.procedure,
            success_criterion: p.success_criterion,
            requirements: p.requirements,
        })?;
        ids.push(v.id);
    }
    store.add_note(
        objective,
        &format!(
            "Chef testeur ({}) : plan de vérification, {} vérification(s) : {}",
            config.model,
            ids.len(),
            ids.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )?;
    info!(
        objective = objective.0,
        verifications = ids.len(),
        "plan de vérification"
    );
    Ok(ids)
}

const PLAN_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "verifications": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "title": {"type": "string"},
          "method": {"type": "string", "enum": ["I", "A", "D", "T"]},
          "requirements": {"type": "array", "items": {"type": "string"}},
          "procedure": {"type": "string"},
          "success_criterion": {"type": "string"}
        },
        "required": ["title", "method", "requirements", "procedure", "success_criterion"]
      }
    }
  },
  "required": ["verifications"]
}"#;

fn plan_system_prompt(max: usize) -> String {
    format!(
        "Tu es chef testeur dans une équipe logicielle. Tu écris le plan de vérification : pour \
chaque exigence, comment prouver qu'elle est respectée.

Réponds uniquement avec un objet JSON de la forme \
{{\"verifications\": [{{\"title\": \"…\", \"method\": \"T\", \"requirements\": [\"EXG-001\"], \
\"procedure\": \"…\", \"success_criterion\": \"…\"}}]}}.

- method : T (test automatique GUT, pour toute logique vérifiable par du code : valeurs, règles, \
calculs), A (analyse du code ou d'une mesure : taille, nombre, structure), I (inspection d'un \
fichier selon une liste de points : présence, nommage, configuration), D (démonstration jouée par \
Le chef d'orchestre, seulement pour ce qu'il faut voir ou ressentir à l'écran). Préfère T dès que c'est possible.
- requirements : les exigences couvertes ; une vérification peut en couvrir plusieurs, et chaque \
exigence est couverte au moins une fois.
- procedure : pour T, le fichier de test (test/test_….gd) et ce qu'il vérifie ; pour A et I, \
les fichiers à lire et les points à contrôler ; pour D, les étapes que le chef d'orchestre suit.
- success_criterion : le résultat attendu, précis et mesurable.
- Appuie-toi sur l'architecture validée quand elle est donnée : composants et fichiers à tester, \
scénarios des diagrammes de séquence, transitions des diagrammes d'état, seuils de la prévision \
de déploiement (mémoire, CPU, disque) à mesurer par analyse.
- 1 à {max} vérifications. Tout est écrit en français."
    )
}

/// Vérification proposée par le modèle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Planned {
    title: String,
    method: VerificationMethod,
    procedure: String,
    success_criterion: String,
    requirements: Vec<RequirementId>,
}

fn parse_plan(raw: &str, max: usize, todo: &[Requirement]) -> Result<Vec<Planned>, String> {
    #[derive(Deserialize)]
    struct Raw {
        verifications: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        title: String,
        method: String,
        requirements: Vec<String>,
        #[serde(default)]
        procedure: String,
        #[serde(default)]
        success_criterion: String,
    }
    let r: Raw = serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
    if r.verifications.is_empty() || r.verifications.len() > max {
        return Err(format!(
            "{} vérification(s), il en faut entre 1 et {max}",
            r.verifications.len()
        ));
    }
    let mut covered = BTreeSet::new();
    let mut out = Vec::new();
    for item in r.verifications {
        let title = item.title.trim().to_string();
        if title.is_empty() {
            return Err("une vérification n'a pas de titre".into());
        }
        let method: VerificationMethod = item.method.parse()?;
        let success_criterion = item.success_criterion.trim().to_string();
        if success_criterion.is_empty() {
            return Err(format!("« {title} » n'a pas de critère de réussite"));
        }
        let procedure = item.procedure.trim().to_string();
        if method == VerificationMethod::Test && !procedure.contains("test/") {
            return Err(format!(
                "« {title} » est un test : la procédure doit nommer son fichier test/test_….gd"
            ));
        }
        let mut ids = Vec::new();
        for s in &item.requirements {
            let id: RequirementId = s.parse()?;
            if !todo.iter().any(|r| r.id == id) {
                return Err(format!("{id} n'est pas une exigence à couvrir"));
            }
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err(format!("« {title} » ne couvre aucune exigence"));
        }
        covered.extend(ids.iter().copied());
        out.push(Planned {
            title,
            method,
            procedure,
            success_criterion,
            requirements: ids,
        });
    }
    let missing: Vec<String> = todo
        .iter()
        .filter(|r| !covered.contains(&r.id))
        .map(|r| r.id.to_string())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "exigences couvertes par aucune vérification : {}",
            missing.join(", ")
        ));
    }
    Ok(out)
}

// --- Testeur : campagne de vérification ----------------------------------

/// Bilan d'une campagne.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Campaign {
    /// Commit vérifié (tête de la branche principale).
    pub commit: String,
    /// Vérifications réussies.
    pub passed: Vec<VerificationId>,
    /// Vérifications en échec, avec la raison.
    pub failed: Vec<(VerificationId, String)>,
    /// Anomalies ouvertes.
    pub anomalies: Vec<TicketId>,
    /// Démonstrations à jouer par le chef d'orchestre à la recette.
    pub demonstrations: Vec<VerificationId>,
    /// Vrai si la CI de la branche principale n'a pas encore de verdict :
    /// les tests (T) seront vérifiés plus tard.
    pub waiting_ci: bool,
}

/// Lance la campagne de vérification d'un ticket global terminé.
pub async fn run_campaign<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    global_id: TicketId,
    config: &ManagerConfig,
) -> Result<Campaign, ManagerError> {
    let global = store.ticket(global_id)?;
    let repo = repo_of(&global)?;
    let info = forge.repository(&repo).await?;
    let branch = info.default_branch.clone();
    let commit = forge
        .branch_head(&repo, &branch)
        .await?
        .ok_or_else(|| ManagerError::NotReady(format!("pas de branche {branch}")))?;
    let tree = forge.tree(&repo, &commit).await?;
    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    let mut report = Campaign {
        commit: commit.clone(),
        ..Default::default()
    };
    report.demonstrations = verifications_of(store, &global)?
        .into_iter()
        .filter(|v| v.method == VerificationMethod::Demonstration)
        .map(|v| v.id)
        .collect();

    let todo = to_run(store, &global)?;
    let ci = if todo.iter().any(|v| v.method == VerificationMethod::Test) {
        Some(forge.ci_status(&repo, &commit).await?.state)
    } else {
        None
    };
    // Exigences citées dans les tests (`# EXG-…`), pour les vérifications T.
    let mut traced = BTreeSet::new();
    if ci.is_some() {
        for f in tree
            .iter()
            .filter(|f| f.path.starts_with("test/") && f.path.ends_with(".gd"))
        {
            let text = forge.read_file(&repo, &f.path, &commit).await?;
            traced.extend(requirement_refs(&text));
        }
    }
    let mut context = None;
    // Les fichiers à lire sont nommés dans les procédures.
    let mut focus = skills::ticket_text(&global);
    for v in &todo {
        focus.push('\n');
        focus.push_str(&v.procedure);
    }

    for v in todo {
        let verdict: Result<String, String> = match v.method {
            VerificationMethod::Test => match ci {
                Some(CiState::Success) => {
                    let missing: Vec<String> = v
                        .requirements
                        .iter()
                        .filter(|r| !traced.contains(r))
                        .map(ToString::to_string)
                        .collect();
                    if missing.is_empty() {
                        Ok(format!("CI verte sur {}, tests tracés", short(&commit)))
                    } else {
                        Err(format!(
                            "aucun test de test/ ne cite {} (commentaire « # EXG-… »)",
                            missing.join(", ")
                        ))
                    }
                }
                Some(CiState::Failure) => Err(format!(
                    "la CI de {branch} est rouge sur {}",
                    short(&commit)
                )),
                _ => {
                    report.waiting_ci = true;
                    continue;
                }
            },
            VerificationMethod::Inspection | VerificationMethod::Analysis => {
                if context.is_none() {
                    context = Some(
                        repository_context(
                            forge,
                            &repo,
                            &commit,
                            &tree,
                            config.max_context_chars,
                            &focus,
                        )
                        .await?,
                    );
                }
                let ctx = context.as_deref().unwrap_or_default();
                judge(queue, store, &global, &v, (ctx, &kinds), config).await?
            }
            VerificationMethod::Demonstration => continue,
        };
        match verdict {
            Ok(note) => {
                store.record_result(v.id, true, Some(&commit), &note)?;
                report.passed.push(v.id);
            }
            Err(reason) => {
                store.record_result(v.id, false, Some(&commit), &reason)?;
                report
                    .anomalies
                    .push(open_anomaly(store, &global, &v, &reason, &commit)?);
                // Échecs répétés : l'architecture est peut-être en cause.
                let failures = anomalies_for(store, v.id)?.len();
                if failures.is_multiple_of(crate::architect::REVISION_AFTER_FAILURES) {
                    crate::architect::request_revision(
                        store,
                        global.id,
                        &format!(
                            "vérification {} « {} » en échec {failures} fois : {}",
                            v.id,
                            v.title,
                            crate::manager::cut(&reason, 300)
                        ),
                    )?;
                }
                report.failed.push((v.id, reason));
            }
        }
    }

    let mut note = format!(
        "Testeur : campagne sur {} : {} réussie(s), {} en échec",
        short(&commit),
        report.passed.len(),
        report.failed.len()
    );
    if !report.anomalies.is_empty() {
        note.push_str(&format!(
            ", anomalie(s) ouverte(s) : {}",
            store.references(&report.anomalies)
        ));
    }
    if report.waiting_ci {
        note.push_str(", tests en attente de la CI");
    }
    store.add_note(global_id, &note)?;
    Ok(report)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn open_anomaly(
    store: &mut Store,
    global: &Ticket,
    v: &Verification,
    reason: &str,
    commit: &str,
) -> Result<TicketId, StoreError> {
    let mut t = store.create_ticket(NewTicket {
        title: format!("{} {} : non conforme", anomaly_prefix(v.id), v.title),
        description: format!(
            "Vérification {} ({}) en échec sur le commit {}.\n\nConstat du testeur : {reason}\n\n\
Procédure : {}\nCritère de réussite : {}",
            v.id,
            v.method,
            short(commit),
            v.procedure,
            v.success_criterion
        ),
        acceptance_criteria: vec![v.success_criterion.clone()],
        priority: Priority::High.max(global.priority),
        repository: global.repository.clone(),
        parent: None,
        goal: false,
        anomaly: true,
    })?;
    store.link_ticket_requirements(t.id, &v.requirements)?;
    store.transition(
        &mut t,
        TicketStatus::Planned,
        &format!(
            "Anomalie ouverte par le testeur ({}, ticket global {})",
            v.id,
            global.reference()
        ),
    )?;
    Ok(t.id)
}

const VERDICT_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "verdict": {"type": "string", "enum": ["ok", "ko"]},
    "reason": {"type": "string"}
  },
  "required": ["verdict", "reason"]
}"#;

const JUDGE_PROMPT: &str =
    "Tu es testeur dans une équipe logicielle. Tu exécutes une vérification par \
inspection ou analyse : tu lis le code du dépôt et tu dis si le critère de réussite est atteint.

Réponds uniquement avec un objet JSON de la forme {\"verdict\": \"ok\", \"reason\": \"…\"}.
- verdict \"ok\" seulement si le code montre clairement que le critère est atteint ; \"ko\" sinon.
- reason : en une à trois phrases, ce que tu as constaté, avec les fichiers et les valeurs. \
Si ko, ce qu'il faut corriger.
- Tout est écrit en français.";

/// Inspection ou analyse par le modèle. `Ok(note)` si la vérification
/// réussit, `Err(raison)` sinon.
async fn judge<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    global: &Ticket,
    v: &Verification,
    (context, kinds): (&str, &[&str]),
    config: &ManagerConfig,
) -> Result<Result<String, String>, ManagerError> {
    let mut prompt = format!(
        "# Vérification {} ({})\n\n{}\n\nProcédure : {}\nCritère de réussite : {}\n\n# Exigences\n\n",
        v.id, v.method, v.title, v.procedure, v.success_criterion
    );
    for r in &v.requirements {
        let r = store.requirement(*r)?;
        prompt.push_str(&format!(
            "- {} {} (scénarios : {})\n",
            r.id,
            r.statement,
            r.scenarios_text()
        ));
    }
    prompt.push_str(&format!("\n# Dépôt (branche principale)\n\n{context}"));
    let text = format!("{}\n{}\n{}", v.title, v.procedure, v.success_criterion);
    let system = skills::system_with_skills(
        store,
        global.id,
        &config.skills,
        skills::Usage {
            role: Role::Tester,
            step: "campagne",
            kinds,
            text: &text,
        },
        JUDGE_PROMPT.to_owned(),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: 0.0,
            context_tokens: config.context_tokens,
            max_tokens: 1_024,
            schema: Some(VERDICT_SCHEMA),
            attempts: config.attempts,
            priority: global.priority,
            ticket: global.id,
            role: Some(Role::Tester),
            web: config.web.for_role(Role::Tester),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| {
            #[derive(Deserialize)]
            struct Raw {
                verdict: String,
                reason: String,
            }
            let r: Raw =
                serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
            let reason = r.reason.trim().to_string();
            if reason.is_empty() {
                return Err("reason est vide".into());
            }
            match r.verdict.as_str() {
                "ok" => Ok(Ok(reason)),
                "ko" => Ok(Err(reason)),
                other => Err(format!("verdict « {other} » inconnu : ok ou ko")),
            }
        },
    )
    .await?;
    Ok(answer.value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use orchestratix_store::NewRequirement;
    use serde_json::json;
    use std::collections::HashSet;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use base64::Engine as _;

    fn cfg() -> ManagerConfig {
        ManagerConfig {
            model: "test".into(),
            ..Default::default()
        }
    }

    /// Objectif cadré, deux exigences validées, un ticket global terminé.
    fn setup(store: &mut Store) -> (TicketId, TicketId, Vec<RequirementId>) {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_framing(goal, Framing::Written).unwrap();
        let mut reqs = Vec::new();
        for (s, c) in [
            ("Le jeu doit donner 3 vies", "3 vies au départ"),
            (
                "Le code doit rester simple",
                "aucun script de plus de 200 lignes",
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
        store.link_ticket_requirements(goal, &reqs).unwrap();
        let mut g = store
            .create_ticket(NewTicket {
                title: "[v0.1] Règles".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(goal),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        store.link_ticket_requirements(g.id, &reqs).unwrap();
        for s in [
            TicketStatus::Planned,
            TicketStatus::InProgress,
            TicketStatus::InReview,
            TicketStatus::Done,
        ] {
            store.transition(&mut g, s, "").unwrap();
        }
        // Architecture validée par le chef de projet et le chef d'orchestre.
        store
            .propose_dossier(
                orchestratix_store::DossierKind::Architecture,
                goal,
                "hugo/cb",
                "# Architecture",
                None,
            )
            .unwrap();
        store
            .set_dossier_status(
                orchestratix_store::DossierKind::Architecture,
                goal,
                orchestratix_store::DossierStatus::Approved,
                None,
            )
            .unwrap();
        (goal, g.id, reqs)
    }

    fn verif(title: &str, method: &str, reqs: &[&str], procedure: &str) -> serde_json::Value {
        json!({"title": title, "method": method, "requirements": reqs,
               "procedure": procedure, "success_criterion": "ok"})
    }

    #[tokio::test]
    async fn test_lead_covers_every_requirement() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _, reqs) = setup(&mut store);
        assert_eq!(objectives_to_verify(&store).unwrap(), [goal]);
        let missing =
            json!({"verifications": [verif("Vies", "T", &["EXG-001"], "test/test_vies.gd")]})
                .to_string();
        let no_file = json!({"verifications": [
            verif("Vies", "T", &["EXG-001"], "lancer le jeu"),
            verif("Taille", "A", &["EXG-002"], "compter les lignes")
        ]})
        .to_string();
        let good = json!({"verifications": [
            verif("Vies", "T", &["EXG-001"], "test/test_vies.gd"),
            verif("Taille", "A", &["EXG-002"], "compter les lignes des scripts")
        ]})
        .to_string();
        let ids = with_queue(&[&missing, &no_file, &good], async |q| {
            plan_verification(q, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(store.verification(ids[0]).unwrap().requirements, [reqs[0]]);
        assert!(objectives_to_verify(&store).unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejected_verifications_are_replanned_then_accepted() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _, reqs) = setup(&mut store);
        let good = json!({"verifications": [
            verif("Vies", "D", &["EXG-001"], "jouer une partie"),
            verif("Taille", "A", &["EXG-002"], "compter les lignes des scripts")
        ]})
        .to_string();
        let ids = with_queue(&[&good], async |q| {
            plan_verification(q, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert!(objectives_to_verify(&store).unwrap().is_empty());
        // La qualité écarte la démonstration : l'exigence est à recouvrir.
        store
            .review_verification(ids[0], false, "un test suffit")
            .unwrap();
        store.review_verification(ids[1], true, "ok").unwrap();
        assert_eq!(uncovered(&store, goal).unwrap()[0].id, reqs[0]);
        assert_eq!(
            crate::manager::next_step(&store, &HashSet::new(), &BTreeSet::new()).unwrap(),
            Some(crate::manager::Step::PlanVerification(goal))
        );
        let again = json!({"verifications": [verif("Vies", "D", &["EXG-001"], "jouer encore")]})
            .to_string();
        let ids = with_queue(&[&again], async |q| {
            plan_verification(q, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        // Nouvelle vérification à relire avant toute campagne.
        assert_eq!(
            crate::manager::next_step(&store, &HashSet::new(), &BTreeSet::new()).unwrap(),
            Some(crate::manager::Step::ReviewVerifications(goal))
        );
        store
            .review_verification(ids[0], false, "toujours pas")
            .unwrap();
        // Deux refus : le chef testeur réessaie, et la qualité accepte
        // la vérification suivante sans relecture.
        assert_eq!(objectives_to_verify(&store).unwrap(), [goal]);
        let third =
            json!({"verifications": [verif("Vies", "T", &["EXG-001"], "test/test_vies.gd")]})
                .to_string();
        let ids = with_queue(&[&third], async |q| {
            plan_verification(q, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        let (accepted, _) = with_queue(&[], async |q| {
            crate::quality::review_verifications(q, &mut store, goal, &cfg()).await
        })
        .await
        .unwrap();
        assert_eq!(accepted, ids);
        let a = crate::quality::audit(&store, "hugo/cb", None).unwrap();
        assert!(a.not_covered.is_empty(), "{a:?}");
    }

    async fn forge(ci: &str, test_file: &str) -> MockServer {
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
        get("/branches/main", json!({"commit": {"id": "c0ffee11"}}))
            .mount(&server)
            .await;
        get(
            "/git/trees/c0ffee11",
            json!({"tree": [{"path": "test/test_vies.gd", "type": "blob", "size": 40, "sha": "s1"}]}),
        )
        .mount(&server)
        .await;
        let b64 = base64::engine::general_purpose::STANDARD.encode(test_file);
        get("/contents/test/test_vies.gd", json!({"content": b64}))
            .mount(&server)
            .await;
        get(
            "/commits/c0ffee11/status",
            json!({"state": ci, "statuses": [{"context": "tests", "status": ci, "description": ""}]}),
        )
        .mount(&server)
        .await;
        server
    }

    fn plan(
        store: &mut Store,
        reqs: &[RequirementId],
    ) -> (VerificationId, VerificationId, VerificationId) {
        let mk = |store: &mut Store, method, r: RequirementId| {
            store
                .create_verification(NewVerification {
                    repository: "hugo/cb".into(),
                    title: format!("{method:?}"),
                    method,
                    procedure: "test/test_vies.gd".into(),
                    success_criterion: "ok".into(),
                    requirements: vec![r],
                })
                .unwrap()
                .id
        };
        (
            mk(store, VerificationMethod::Test, reqs[0]),
            mk(store, VerificationMethod::Analysis, reqs[1]),
            mk(store, VerificationMethod::Demonstration, reqs[0]),
        )
    }

    #[tokio::test]
    async fn campaign_records_results_and_opens_anomalies() {
        let server = forge(
            "success",
            "extends GutTest\n# EXG-001\nfunc test_vies():\n\tpass\n",
        )
        .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (_, global, reqs) = setup(&mut store);
        let (t, a, d) = plan(&mut store, &reqs);
        assert_eq!(globals_to_check(&store).unwrap(), [global]);

        let ko = json!({"verdict": "ko", "reason": "player.gd fait 340 lignes"}).to_string();
        let report = with_queue(&[&ko], async |q| {
            run_campaign(q, &client, &mut store, global, &cfg()).await
        })
        .await
        .unwrap();
        assert_eq!(report.commit, "c0ffee11");
        assert_eq!(report.passed, [t]);
        assert_eq!(report.failed[0].0, a);
        assert_eq!(report.demonstrations, [d]);
        assert_eq!(report.anomalies.len(), 1);
        let anomaly = store.ticket(report.anomalies[0]).unwrap();
        assert!(anomaly.anomaly);
        assert_eq!(anomaly.priority, Priority::High);
        assert!(anomaly.title.starts_with("[TST-002]"));
        assert!(anomaly.description.contains("340 lignes"));
        assert_eq!(store.ticket_requirements(anomaly.id).unwrap(), [reqs[1]]);
        assert_eq!(anomaly.status(), TicketStatus::Planned);
        // Tant que l'anomalie est ouverte, pas de nouvelle campagne.
        assert!(globals_to_check(&store).unwrap().is_empty());

        // Anomalie corrigée : la vérification repasse.
        let mut anomaly = anomaly;
        for s in [
            TicketStatus::InProgress,
            TicketStatus::InReview,
            TicketStatus::Done,
        ] {
            store.transition(&mut anomaly, s, "").unwrap();
        }
        assert_eq!(globals_to_check(&store).unwrap(), [global]);
        let ok = json!({"verdict": "ok", "reason": "tous les scripts font moins de 200 lignes"})
            .to_string();
        let report = with_queue(&[&ok], async |q| {
            run_campaign(q, &client, &mut store, global, &cfg()).await
        })
        .await
        .unwrap();
        assert_eq!(report.passed, [a]);
        assert!(globals_to_check(&store).unwrap().is_empty());
        let rows = store.conformity("hugo/cb").unwrap();
        // EXG-001 attend encore la démonstration du chef d'orchestre.
        assert_eq!(
            rows[0].conformity,
            orchestratix_core::Conformity::NotVerified
        );
        assert_eq!(rows[1].conformity, orchestratix_core::Conformity::Compliant);
    }

    #[tokio::test]
    async fn untraced_test_or_red_ci_fail_and_pending_ci_waits() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, global, reqs) = setup(&mut store);
        store
            .create_verification(NewVerification {
                repository: "hugo/cb".into(),
                title: "Vies".into(),
                method: VerificationMethod::Test,
                procedure: "test/test_vies.gd".into(),
                success_criterion: "ok".into(),
                requirements: vec![reqs[0]],
            })
            .unwrap();

        let server = forge("pending", "extends GutTest\n").await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let report = with_queue(&[], async |q| {
            run_campaign(q, &client, &mut store, global, &cfg()).await
        })
        .await
        .unwrap();
        assert!(report.waiting_ci);
        assert!(report.failed.is_empty());

        let server = forge("success", "extends GutTest\n").await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let report = with_queue(&[], async |q| {
            run_campaign(q, &client, &mut store, global, &cfg()).await
        })
        .await
        .unwrap();
        assert!(report.failed[0].1.contains("ne cite EXG-001"));
        assert_eq!(report.anomalies.len(), 1);
    }
}
