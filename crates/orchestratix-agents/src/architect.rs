//! Architecte logiciel : propose la solution technique d'un objectif cadré,
//! à partir des exigences et des versions écrites par le chef de projet.
//!
//! Son dossier suit le parcours commun des dossiers à validation (voir
//! [`crate::dossier`]) : questions au chef d'orchestre, proposition en PR, relecture du
//! chef de projet, validation du chef d'orchestre.
//!
//! 1. **Dossier** : quand le chef de projet a rangé les exigences validées en
//!    tickets globaux, l'architecte écrit `docs/architecture.md` : vue
//!    d'ensemble, diagrammes de classes, de séquence et d'état (Mermaid,
//!    affiché par Forgejo), prévision de déploiement (mémoire, CPU, GPU,
//!    disque), décisions et traçabilité exigences → composants.
//! 2. Rien de l'objectif n'est découpé (tâches de dev, plan de vérification)
//!    avant la validation du chef d'orchestre ; le responsable dev et le chef testeur
//!    écrivent ensuite leurs tickets à partir du dossier validé.
//! 3. **Révision** : le dossier évolue avec le projet. Quand un ticket reste
//!    bloqué malgré les relances et redécoupages (remise à plat), ou qu'une
//!    vérification échoue [`REVISION_AFTER_FAILURES`] fois, le chef de projet
//!    demande une révision ([`request_revision`]) : l'architecte reprend son
//!    dossier avec le constat, qui repasse par le chef de projet et le chef d'orchestre. Le
//!    travail déjà découpé continue ; les nouveaux découpages attendent.

use orchestratix_core::{
    ChatMessage, Engine, Requirement, RequirementId, RequirementStatus, Role, Ticket, TicketId,
    project_kinds,
};
use orchestratix_forgejo::ForgejoClient;
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{DossierKind, DossierStatus, Framing, Store, StoreError};
use tracing::info;

use crate::dossier::{self, DesignOutcome, DossierSpec, section};
use crate::manager::{ManagerConfig, ManagerError, repo_of};
use crate::{llm, skills};

/// Chemin du dossier d'architecture dans le dépôt du projet.
pub const ARCHITECTURE_PATH: &str = "docs/architecture.md";

/// Échecs d'une même vérification après lesquels le chef de projet demande
/// une révision de l'architecture.
pub const REVISION_AFTER_FAILURES: usize = 3;

/// Le dossier d'architecture dans le parcours commun des dossiers.
pub static SPEC: DossierSpec = DossierSpec {
    kind: DossierKind::Architecture,
    author: Role::Architect,
    author_label: "Architecte",
    author_name: "l'architecte",
    path: ARCHITECTURE_PATH,
    branch_prefix: "orchestratix-architecture-",
    marker: "<!-- orchestratix-architecture -->",
    document: "dossier d'architecture",
    subject: "l'architecture",
    title: "Architecture",
    command: "architecture",
    next: "le découpage en tâches et le plan de vérification commencent",
    questions_step: "questions-architecture",
    interview_prompt: INTERVIEW_SYSTEM_PROMPT,
    review_step: "revue-architecture",
    review_prompt: REVIEW_SYSTEM_PROMPT,
    context: needs_prompt,
};

/// Sections obligatoires du dossier, dans l'ordre.
const SECTIONS: [&str; 7] = [
    "## Vue d'ensemble",
    "## Composants",
    "## Séquences",
    "## États",
    "## Prévision de déploiement",
    "## Décisions",
    "## Traçabilité",
];

/// Vrai si l'objectif passe par l'architecte : objectif cadré (exigences
/// écrites par le chef de projet). Un objectif lancé `--sans-cadrage` est
/// découpé directement.
fn requires_architecture(store: &Store, objective: &Ticket) -> Result<bool, StoreError> {
    Ok(objective.goal
        && objective.parent.is_none()
        && store.framing(objective.id)? == Framing::Written)
}

/// Objectif dont l'architecture couvre un ticket : son objectif racine s'il
/// passe par l'architecte ; pour une anomalie (sans parent), l'objectif cadré
/// du même dépôt qui porte l'une de ses exigences.
fn covering_objective(store: &Store, id: TicketId) -> Result<Option<Ticket>, StoreError> {
    let root = dossier::objective_of(store, id)?;
    if requires_architecture(store, &root)? {
        return Ok(Some(root));
    }
    let ticket = store.ticket(id)?;
    let reqs = store.ticket_requirements(id)?;
    if reqs.is_empty() {
        return Ok(None);
    }
    for t in store.tickets()? {
        if t.repository == ticket.repository
            && requires_architecture(store, &t)?
            && store
                .ticket_requirements(t.id)?
                .iter()
                .any(|r| reqs.contains(r))
        {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

/// Le chef de projet demande une révision du dossier validé qui couvre un
/// ticket en difficulté. Renvoie l'objectif concerné, ou `None` si aucun
/// dossier validé ne le couvre (pas d'architecture, ou révision déjà en
/// cours).
pub fn request_revision(
    store: &mut Store,
    id: TicketId,
    reason: &str,
) -> Result<Option<TicketId>, StoreError> {
    let Some(objective) = covering_objective(store, id)? else {
        return Ok(None);
    };
    if !dossier::approved(store, DossierKind::Architecture, objective.id)? {
        return Ok(None);
    }
    let reason = reason.trim();
    store.set_dossier_status(
        DossierKind::Architecture,
        objective.id,
        DossierStatus::ToWrite,
        Some(&format!(
            "Révision demandée par le chef de projet après un blocage : {reason}"
        )),
    )?;
    store.add_note(
        objective.id,
        &format!("Chef de projet : révision de l'architecture demandée ({reason})"),
    )?;
    if id != objective.id {
        store.add_note(
            id,
            &format!(
                "Chef de projet : révision de l'architecture de l'objectif {} demandée",
                objective.reference()
            ),
        )?;
    }
    Ok(Some(objective.id))
}

/// Vrai si le découpage d'un ticket (ou de son objectif) peut commencer :
/// l'objectif ne passe pas par l'architecte, ou son dossier est validé.
pub fn cleared(store: &Store, id: TicketId) -> Result<bool, StoreError> {
    let objective = dossier::objective_of(store, id)?;
    if !requires_architecture(store, &objective)? {
        return Ok(true);
    }
    dossier::approved(store, DossierKind::Architecture, objective.id)
}

/// Dossier validé de l'objectif d'un ticket, à donner aux responsables.
pub fn approved_text(store: &Store, id: TicketId) -> Result<Option<String>, StoreError> {
    dossier::approved_text(store, DossierKind::Architecture, id)
}

/// Objectifs dont l'architecte doit écrire (ou réécrire) le dossier : les
/// versions sont planifiées (tickets globaux créés) et le dossier manque ou
/// a été refusé.
pub fn objectives_to_design(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if !requires_architecture(store, &t)?
            || t.status().is_final()
            || store.children(t.id)?.is_empty()
        {
            continue;
        }
        // Questions sans réponse : l'architecte attend le chef d'orchestre.
        if dossier::to_write(store, DossierKind::Architecture, t.id)?
            && !dossier::has_open_questions(store, t.id)?
        {
            out.push(t.id);
        }
    }
    Ok(out)
}

/// Objectifs dont l'architecte attend les réponses du chef d'orchestre à ses questions.
pub fn questions_waiting(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    dossier::questions_waiting(store, Role::Architect)
}

/// Objectifs dont le dossier attend la validation du chef d'orchestre.
pub fn awaiting_conductor(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    dossier::awaiting_conductor(store, DossierKind::Architecture)
}

/// Exigences validées d'un objectif.
fn baselined(store: &Store, objective: TicketId) -> Result<Vec<Requirement>, StoreError> {
    Ok(store
        .ticket_requirements(objective)?
        .into_iter()
        .map(|r| store.requirement(r))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|r| r.status == RequirementStatus::Baselined)
        .collect())
}

/// Exigences et tickets globaux de l'objectif, en Markdown, pour le modèle.
fn needs_prompt(store: &Store, objective: &Ticket) -> Result<String, StoreError> {
    let mut prompt = format!(
        "# Objectif {} : {}\n\n{}\n\n# Exigences validées par le chef d'orchestre\n\n",
        objective.reference(),
        objective.title,
        objective.description
    );
    for r in baselined(store, objective.id)? {
        prompt.push_str(&format!(
            "- {} [{}, {}, {}] {} (scénarios : {})\n",
            r.id,
            r.version.as_deref().unwrap_or("?"),
            r.capability,
            r.priority,
            r.statement,
            r.scenarios_text()
        ));
    }
    prompt.push_str("\n# Versions et tickets globaux du chef de projet\n\n");
    for c in store.children(objective.id)? {
        let reqs: Vec<String> = store
            .ticket_requirements(c.id)?
            .iter()
            .map(ToString::to_string)
            .collect();
        prompt.push_str(&format!(
            "- {} {} ({}) : {}\n",
            c.reference(),
            c.title,
            reqs.join(", "),
            c.description
        ));
    }
    if let Some(design) = crate::game_designer::approved_text(store, objective.id)? {
        prompt.push_str(&format!(
            "\n# Document de game design validé par le chef d'orchestre\n\n{}\n",
            crate::manager::cut(&design, 8_000)
        ));
    }
    Ok(prompt)
}

/// L'architecte pose ses questions au chef d'orchestre s'il en a, sinon écrit (ou
/// réécrit) le dossier d'un objectif et le propose en pull request.
pub async fn design<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<DesignOutcome, ManagerError> {
    if !objectives_to_design(store)?.contains(&id) {
        return Err(ManagerError::NotReady(format!(
            "l'objectif {} n'attend pas de dossier d'architecture",
            store.reference(id)
        )));
    }
    let objective = store.ticket(id)?;
    let repo = repo_of(&objective)?;
    let info = forge.repository(&repo).await?;
    let tree = if info.empty {
        Vec::new()
    } else {
        forge.tree(&repo, &info.default_branch).await?
    };
    let mut prompt = needs_prompt(store, &objective)?;
    prompt.push_str(&dossier::author_context(forge, store, &SPEC, &objective, &info, &tree).await?);

    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    if let Some(asked) =
        dossier::interview(queue, store, &SPEC, &objective, &prompt, &kinds, config).await?
    {
        return Ok(DesignOutcome::Asked(asked));
    }

    let reqs: Vec<RequirementId> = baselined(store, id)?.iter().map(|r| r.id).collect();
    info!(objective = id.0, repo = %repo, "architecte : dossier d'architecture");
    let system = skills::system_with_skills(
        store,
        id,
        &config.skills,
        skills::Usage {
            role: Role::Architect,
            step: "architecture",
            kinds: &kinds,
            text: &skills::ticket_text(&objective),
        },
        design_system_prompt(),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: config.temperature,
            context_tokens: config.context_tokens,
            max_tokens: config.max_answer_tokens,
            schema: None,
            attempts: config.attempts,
            priority: objective.priority,
            ticket: id,
            role: None,
            web: config.web.for_role(Role::Architect),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| parse_architecture(raw, &reqs),
    )
    .await;
    let text = match answer {
        Ok(a) => a.value,
        Err(e) => {
            let e = ManagerError::from(e);
            store.add_note(
                id,
                &format!("Architecte : dossier d'architecture impossible ({e})"),
            )?;
            return Err(e);
        }
    };
    let proposal =
        dossier::propose(forge, store, &SPEC, &objective, &info, &text, &config.model).await?;
    Ok(DesignOutcome::Proposed(proposal))
}

const INTERVIEW_SYSTEM_PROMPT: &str = "Tu es l'architecte logiciel d'une équipe de développement \
autonome. Avant d'écrire le dossier d'architecture, tu peux poser au chef d'orchestre toutes \
les questions dont tu as besoin : contraintes techniques, plateforme et machine visées, \
performances attendues, choix à trancher entre deux solutions. Les exigences et les réponses \
déjà données sont fournies.

Réponds uniquement avec un objet JSON {\"decision\": \"ask\" ou \"ready\", \"reason\": \"…\", \
\"questions\": [\"…\"]}.
- \"ask\" : autant de questions courtes qu'il en faut, une idée par question, chacune terminée \
par « ? », avec la réponse que tu proposes par défaut quand c'est possible.
- \"ready\" avec une liste vide : tu en sais assez pour écrire le dossier. Ne demande pas ce que \
les exigences ou les réponses disent déjà.
- Tout est écrit en français.";

/// Vérifie la forme du dossier, sans modèle.
pub fn parse_architecture(raw: &str, requirements: &[RequirementId]) -> Result<String, String> {
    let text = dossier::strip_fence(raw);
    if !text.starts_with("# Architecture") {
        return Err("le document doit commencer par « # Architecture »".into());
    }
    let lines = text.lines().count();
    if lines > 400 || text.len() > 24_000 {
        return Err(format!(
            "dossier trop long ({lines} lignes) : 300 lignes au plus, reste à l'essentiel"
        ));
    }
    if !text.matches("```").count().is_multiple_of(2) {
        return Err("un bloc de code n'est pas fermé (```)".into());
    }
    let mut missing = Vec::new();
    for s in SECTIONS {
        if section(text, s).is_none() {
            missing.push(s);
        }
    }
    if !missing.is_empty() {
        return Err(format!("sections manquantes : {}", missing.join(", ")));
    }
    for (s, diagram) in [
        ("## Composants", "classDiagram"),
        ("## Séquences", "sequenceDiagram"),
        ("## États", "stateDiagram"),
    ] {
        let body = section(text, s).unwrap_or_default();
        if !body.contains("```mermaid") || !body.contains(diagram) {
            return Err(format!(
                "la section « {s} » doit contenir un bloc ```mermaid avec un {diagram}"
            ));
        }
    }
    let deployment = section(text, "## Prévision de déploiement")
        .unwrap_or_default()
        .to_lowercase();
    for word in ["mémoire", "cpu", "disque"] {
        if !deployment.contains(word) {
            return Err(format!(
                "la prévision de déploiement doit chiffrer : mémoire, CPU, disque (manque « {word} »)"
            ));
        }
    }
    let traced = section(text, "## Traçabilité").unwrap_or_default();
    let untraced: Vec<String> = requirements
        .iter()
        .map(ToString::to_string)
        .filter(|id| !traced.contains(id.as_str()))
        .collect();
    if !untraced.is_empty() {
        return Err(format!(
            "exigences absentes de la traçabilité : {}",
            untraced.join(", ")
        ));
    }
    Ok(format!("{text}\n"))
}

fn design_system_prompt() -> String {
    format!(
        "Tu es l'architecte logiciel d'une équipe de développement autonome. Le chef de projet te \
donne les exigences validées par le chef d'orchestre et les versions prévues. Tu proposes une \
solution simple qui y répond : c'est à partir de ton dossier que le responsable dev écrira les \
tâches des développeurs et que le chef testeur écrira le plan de vérification.

Réponds uniquement avec un document Markdown en français, de 300 lignes au plus, qui commence \
par « # Architecture » et contient ces sections, dans cet ordre :
{}
- Vue d'ensemble : le principe de la solution en quelques phrases.
- Composants : un diagramme de classes UML dans un bloc ```mermaid (classDiagram), puis le rôle \
de chaque composant en une ligne et le fichier où il vit.
- Séquences : au moins un diagramme de séquence ```mermaid (sequenceDiagram) pour le scénario \
principal.
- États : au moins un diagramme d'état ```mermaid (stateDiagram-v2) pour le cycle de vie \
principal.
- Prévision de déploiement : un tableau qui chiffre la consommation prévue en mémoire, CPU, \
GPU et disque (avec l'unité), la cible visée (par exemple les images par seconde), et les \
hypothèses de calcul.
- Décisions : chaque choix technique et sa raison, en une ligne.
- Traçabilité : un tableau exigence → composants, qui cite chaque exigence (EXG-…) donnée.

Reste à ce qu'il faut pour les versions prévues, sans rien inventer au-delà des exigences. \
Syntaxe Mermaid simple et valide (pas de parenthèses ni d'accents dans les identifiants).",
        SECTIONS.join("\n")
    )
}

const REVIEW_SYSTEM_PROMPT: &str = "Tu es chef de projet. L'architecte te propose le dossier \
d'architecture d'un objectif ; tu vérifies qu'il répond aux exigences validées par le chef d'orchestre avant \
que le chef d'orchestre ne le valide à son tour.

Vérifie : chaque exigence est servie par un composant ; la solution est assez simple pour les \
versions prévues ; les diagrammes sont cohérents entre eux ; la prévision de déploiement est \
chiffrée et réaliste.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dossier::{
        ConductorDecision, MAX_REFUSALS, ReviewOutcome, approve, import_decisions, review,
    };
    use crate::testing::with_queue;
    use orchestratix_core::{Priority, TicketStatus};
    use orchestratix_store::{NewRequirement, NewTicket};
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Objectif cadré, deux exigences validées, un ticket global v0.1.
    fn objective(store: &mut Store) -> (TicketId, TicketId) {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_framing(goal, Framing::Written).unwrap();
        let mut reqs = Vec::new();
        for s in ["Le jeu doit donner 3 vies", "La raquette doit bouger"] {
            let r = store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: s.into(),
                    scenarios: vec![orchestratix_core::Scenario {
                        name: "Cas nominal".into(),
                        when: "on joue".into(),
                        then: "mesurable".into(),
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
                description: "Vies et raquette".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(goal),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        store.link_ticket_requirements(g.id, &reqs).unwrap();
        store.transition(&mut g, TicketStatus::Planned, "").unwrap();
        (goal, g.id)
    }

    pub(crate) const DOSSIER: &str = "# Architecture

## Vue d'ensemble
Une scène principale.

## Composants
```mermaid
classDiagram
  class Jeu
  class Raquette
  Jeu --> Raquette
```

## Séquences
```mermaid
sequenceDiagram
  Joueur->>Raquette: fleche
```

## États
```mermaid
stateDiagram-v2
  [*] --> EnJeu
  EnJeu --> Perdu
```

## Prévision de déploiement
| Ressource | Prévision |
|---|---|
| Mémoire | 150 Mo |
| CPU | 5 % d'un cœur |
| GPU | 64 Mo |
| Disque | 40 Mo |

## Décisions
- GDScript seul.

## Traçabilité
| Exigence | Composants |
|---|---|
| EXG-001 | Jeu |
| EXG-002 | Raquette |
";

    const READY: &str = r#"{"decision": "ready", "reason": "ok", "questions": []}"#;

    #[tokio::test]
    async fn architect_asks_conductor_first_and_waits_for_answers() {
        let server = forge().await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        let ask = json!({"decision": "ask", "reason": "plateforme",
            "questions": ["Résolution 1280×720, ça te va ?", "Jouable à la souris ?",
                          "Sauvegarde du score ?", "Linux seulement ?", "60 images/s ?",
                          "Sons ?"]})
        .to_string();
        let out = with_queue(&[&ask], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        // Six questions d'un coup : pas de limite.
        let DesignOutcome::Asked(asked) = out else {
            panic!("{out:?}")
        };
        assert_eq!(asked.len(), 6);
        assert!(asked.iter().all(|q| q.asked_by == Role::Architect));
        // Il attend les réponses du chef d'orchestre.
        assert!(objectives_to_design(&store).unwrap().is_empty());
        assert_eq!(questions_waiting(&store).unwrap(), [goal]);
        for q in &asked {
            store.answer_question(q.id, "oui").unwrap();
        }
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
        assert!(questions_waiting(&store).unwrap().is_empty());
    }

    fn reqs() -> Vec<RequirementId> {
        vec!["EXG-001".parse().unwrap(), "EXG-002".parse().unwrap()]
    }

    #[test]
    fn format_is_checked_without_model() {
        assert!(parse_architecture(DOSSIER, &reqs()).is_ok());
        let fenced = format!("```markdown\n{DOSSIER}\n```");
        assert!(parse_architecture(&fenced, &reqs()).is_ok());
        assert!(parse_architecture("Voici le dossier", &reqs()).is_err());
        let no_states = DOSSIER.replace("stateDiagram-v2", "flowchart");
        assert!(
            parse_architecture(&no_states, &reqs())
                .unwrap_err()
                .contains("stateDiagram")
        );
        let no_cpu = DOSSIER.replace("| CPU |", "| Processeur |");
        assert!(
            parse_architecture(&no_cpu, &reqs())
                .unwrap_err()
                .contains("cpu")
        );
        let untraced = DOSSIER.replace("| EXG-002 | Raquette |", "");
        assert!(
            parse_architecture(&untraced, &reqs())
                .unwrap_err()
                .contains("EXG-002")
        );
        let no_decisions = DOSSIER.replace("## Décisions", "## Divers");
        assert!(
            parse_architecture(&no_decisions, &reqs())
                .unwrap_err()
                .contains("## Décisions")
        );
    }

    #[test]
    fn nothing_is_split_before_conductor_validates() {
        use crate::manager::{Step, next_step};
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        let none = Default::default();
        let next = |s: &Store| next_step(s, &none, &Default::default()).unwrap();
        assert!(!cleared(&store, global).unwrap());
        assert_eq!(
            next(&store),
            Some(Step::Design(DossierKind::Architecture, goal))
        );
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        assert_eq!(
            next(&store),
            Some(Step::ReviewDossier(DossierKind::Architecture, goal))
        );
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::AwaitingConductor,
                None,
            )
            .unwrap();
        // Le chef d'orchestre n'a pas encore décidé : ni découpage, ni plan de vérification.
        assert_eq!(next(&store), None);
        assert_eq!(awaiting_conductor(&store).unwrap(), [goal]);
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::Approved,
                None,
            )
            .unwrap();
        assert!(cleared(&store, global).unwrap());
        assert_eq!(next(&store), Some(Step::PlanVerification(goal)));
        assert_eq!(
            approved_text(&store, global).unwrap().as_deref(),
            Some(DOSSIER)
        );
    }

    #[test]
    fn the_architect_reads_the_validated_game_design() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        let t = store.ticket(goal).unwrap();
        assert!(!needs_prompt(&store, &t).unwrap().contains("game design"));
        store
            .propose_dossier(
                DossierKind::GameDesign,
                goal,
                "hugo/cb",
                "# Game design\nBalle",
                None,
            )
            .unwrap();
        assert!(!needs_prompt(&store, &t).unwrap().contains("Balle"));
        store
            .set_dossier_status(DossierKind::GameDesign, goal, DossierStatus::Approved, None)
            .unwrap();
        assert!(
            needs_prompt(&store, &t)
                .unwrap()
                .contains("# Game design\nBalle")
        );
    }

    #[test]
    fn unframed_goals_skip_the_architect() {
        let mut store = Store::open_in_memory().unwrap();
        let goal =
            crate::manager::create_goal(&mut store, "Vite", "hugo/cb", Priority::Normal).unwrap();
        assert!(cleared(&store, goal).unwrap());
        assert!(objectives_to_design(&store).unwrap().is_empty());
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
        server
    }

    #[tokio::test]
    async fn architect_proposes_in_a_pull_request() {
        let server = forge().await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-architecture-1",
            ))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "absente"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({
                "branch": "main",
                "new_branch": "orchestratix-architecture-1",
                "files": [{"operation": "create", "path": "docs/architecture.md"}]
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "a1"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/pulls"))
            .and(body_partial_json(json!({
                "head": "orchestratix-architecture-1", "base": "main"
            })))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"number": 9, "html_url": "http://f/pr/9"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        // Premier essai sans diagramme d'état, puis le bon dossier.
        let bad = DOSSIER.replace("stateDiagram-v2", "flowchart");
        let out = with_queue(&[READY, &bad, DOSSIER], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        let DesignOutcome::Proposed(a) = out else {
            panic!("{out:?}")
        };
        assert_eq!(a.status, DossierStatus::Proposed);
        assert_eq!(a.pull_request, Some(9));
        assert_eq!(a.content, DOSSIER);
    }

    async fn pr_server(state: &str, merged: bool, comments: serde_json::Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 5, "html_url": "http://f/pr/5", "state": state, "merged": merged,
                "mergeable": true,
                "head": {"ref": "orchestratix-architecture-1", "sha": "h1"},
                "base": {"ref": "main", "sha": "b1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/issues/5/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues/5/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;
        server
    }

    #[test]
    fn a_blocked_ticket_requests_a_revision() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        // Pas encore de dossier validé : rien à réviser.
        assert_eq!(request_revision(&mut store, global, "x").unwrap(), None);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::Approved,
                None,
            )
            .unwrap();
        let task = store
            .create_ticket(NewTicket {
                title: "Raquette".into(),
                repository: Some("hugo/cb".into()),
                parent: Some(global),
                ..Default::default()
            })
            .unwrap()
            .id;
        assert_eq!(
            request_revision(&mut store, task, "la raquette sort de l'écran").unwrap(),
            Some(goal)
        );
        let a = store
            .dossier(DossierKind::Architecture, goal)
            .unwrap()
            .unwrap();
        assert_eq!(a.status, DossierStatus::ToWrite);
        assert!(a.note.contains("la raquette sort de l'écran"));
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
        assert!(!cleared(&store, global).unwrap());
        // Déjà en révision : pas de seconde demande.
        assert_eq!(request_revision(&mut store, task, "y").unwrap(), None);
    }

    #[test]
    fn an_anomaly_finds_its_objective_by_requirement() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, None)
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::Approved,
                None,
            )
            .unwrap();
        let anomaly = store
            .create_ticket(NewTicket {
                title: "[TST-001] Vies : non conforme".into(),
                repository: Some("hugo/cb".into()),
                anomaly: true,
                ..Default::default()
            })
            .unwrap()
            .id;
        store
            .link_ticket_requirements(anomaly, &["EXG-002".parse().unwrap()])
            .unwrap();
        assert_eq!(
            request_revision(&mut store, anomaly, "échec").unwrap(),
            Some(goal)
        );
    }

    #[tokio::test]
    async fn a_revision_starts_a_fresh_branch_and_pull_request() {
        let server = forge().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 5, "html_url": "http://f/pr/5", "state": "closed", "merged": true,
                "mergeable": false,
                "head": {"ref": "orchestratix-architecture-1", "sha": "h1"},
                "base": {"ref": "main", "sha": "b1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-architecture-1",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "orchestratix-architecture-1", "commit": {"id": "h1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-architecture-1",
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({
                "branch": "main", "new_branch": "orchestratix-architecture-1"
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "a2"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/pulls"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"number": 12, "html_url": "http://f/pr/12"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::Approved,
                None,
            )
            .unwrap();
        request_revision(&mut store, global, "blocage").unwrap();
        let out = with_queue(&[READY, DOSSIER], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        let DesignOutcome::Proposed(a) = out else {
            panic!("{out:?}")
        };
        assert_eq!(a.pull_request, Some(12));
        assert_eq!(a.status, DossierStatus::Proposed);
        assert_eq!(a.proposals, 2);
    }

    #[tokio::test]
    async fn project_manager_reviews_then_forwards_to_conductor() {
        let server = pr_server("open", false, json!([])).await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        let changes = json!({"decision": "changes", "reason": "Incomplet",
            "remarks": ["Ajoute la balle"]})
        .to_string();
        let out = with_queue(&[&changes], async |q| {
            review(
                q,
                &client,
                &mut store,
                &SPEC,
                goal,
                &ManagerConfig::default(),
            )
            .await
        })
        .await
        .unwrap();
        assert!(matches!(out, ReviewOutcome::ChangesRequested(_)));
        let a = store
            .dossier(DossierKind::Architecture, goal)
            .unwrap()
            .unwrap();
        assert_eq!(a.status, DossierStatus::ToWrite);
        assert!(a.note.contains("Ajoute la balle"));
        // Deux refus : la proposition suivante passe chez le chef d'orchestre sans modèle.
        for _ in 0..MAX_REFUSALS - 1 {
            store
                .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
                .unwrap();
            store
                .set_dossier_status(
                    DossierKind::Architecture,
                    goal,
                    DossierStatus::ToWrite,
                    Some("non"),
                )
                .unwrap();
        }
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        let out = with_queue(&[], async |q| {
            review(
                q,
                &client,
                &mut store,
                &SPEC,
                goal,
                &ManagerConfig::default(),
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(out, ReviewOutcome::ForwardedToConductor);
        assert_eq!(awaiting_conductor(&store).unwrap(), [goal]);
    }

    #[tokio::test]
    async fn approval_by_the_project_manager_waits_for_conductor() {
        let server = pr_server("open", false, json!([])).await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        let ok = json!({"decision": "approve", "reason": "Complet", "remarks": []}).to_string();
        let out = with_queue(&[&ok], async |q| {
            review(
                q,
                &client,
                &mut store,
                &SPEC,
                goal,
                &ManagerConfig::default(),
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(out, ReviewOutcome::Approved);
        assert!(!cleared(&store, goal).unwrap());
    }

    #[tokio::test]
    async fn conductor_merges_to_validate() {
        let server = pr_server("closed", true, json!([])).await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, global) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::AwaitingConductor,
                None,
            )
            .unwrap();
        let got = import_decisions(&client, &mut store, "hugo/cb")
            .await
            .unwrap();
        assert_eq!(
            got,
            [ConductorDecision::Approved(DossierKind::Architecture, goal)]
        );
        assert!(cleared(&store, global).unwrap());
    }

    #[tokio::test]
    async fn conductor_closes_with_a_comment_to_reject() {
        let server = pr_server(
            "closed",
            false,
            json!([
                {"body": format!("{}\nChef de projet : approuvée", SPEC.marker)},
                {"body": "Trop compliqué, une seule scène suffit"}
            ]),
        )
        .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::AwaitingConductor,
                None,
            )
            .unwrap();
        let got = import_decisions(&client, &mut store, "hugo/cb")
            .await
            .unwrap();
        assert!(
            matches!(&got[..], [ConductorDecision::Rejected(_, g, r)] if *g == goal && r.contains("une seule scène"))
        );
        let a = store
            .dossier(DossierKind::Architecture, goal)
            .unwrap()
            .unwrap();
        assert_eq!(a.status, DossierStatus::ToWrite);
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
    }

    #[tokio::test]
    async fn conductor_validates_from_the_command_line() {
        let server = pr_server("open", false, json!([])).await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5/merge"))
            .and(body_partial_json(
                json!({"Do": "squash", "head_commit_id": "h1"}),
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let (goal, _) = objective(&mut store);
        store
            .propose_dossier(DossierKind::Architecture, goal, "hugo/cb", DOSSIER, Some(5))
            .unwrap();
        store
            .set_dossier_status(
                DossierKind::Architecture,
                goal,
                DossierStatus::AwaitingConductor,
                None,
            )
            .unwrap();
        approve(&client, &mut store, &SPEC, goal).await.unwrap();
        assert!(cleared(&store, goal).unwrap());
        assert!(approve(&client, &mut store, &SPEC, goal).await.is_err());
    }
}
