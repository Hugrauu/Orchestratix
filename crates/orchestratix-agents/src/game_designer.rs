//! Game designer : pour un jeu, écrit le document de game design avant que
//! le chef de projet n'écrive les exigences.
//!
//! 1. Le chef de projet interroge le chef d'orchestre sur l'objectif. Quand ses réponses
//!    suffisent et que l'objectif est un jeu (dépôt Godot, ou objectif
//!    déposé avec `--jeu`), il passe la main au game designer au lieu
//!    d'écrire les exigences (cadrage « game design »).
//! 2. Le game designer peut à son tour poser ses questions au chef d'orchestre, puis
//!    écrit `docs/game-design.md` : concept, boucle de jeu, contrôles,
//!    mécaniques, progression, un tableau d'équilibrage chiffré et le
//!    ressenti à vérifier.
//! 3. Le document suit le parcours commun des dossiers (voir
//!    [`crate::dossier`]) : relecture du chef de projet, puis validation
//!    du chef d'orchestre (fusion de la PR).
//! 4. Une fois le document validé, le chef de projet écrit les exigences à
//!    partir de lui : chaque valeur d'équilibrage devient un critère chiffré,
//!    chaque point de ressenti une exigence que le chef d'orchestre vérifie en jouant
//!    (démonstration à la recette).

use orchestratix_core::{ChatMessage, Engine, Role, Ticket, TicketId, project_kinds};
use orchestratix_forgejo::ForgejoClient;
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{DossierKind, Framing, Store, StoreError};
use tracing::info;

use crate::dossier::{self, DesignOutcome, DossierSpec, section};
use crate::manager::{ManagerConfig, ManagerError, repo_of};
use crate::{llm, skills};

/// Chemin du document de game design dans le dépôt du projet.
pub const GAME_DESIGN_PATH: &str = "docs/game-design.md";

/// Le document de game design dans le parcours commun des dossiers.
pub static SPEC: DossierSpec = DossierSpec {
    kind: DossierKind::GameDesign,
    author: Role::GameDesigner,
    author_label: "Game designer",
    author_name: "le game designer",
    path: GAME_DESIGN_PATH,
    branch_prefix: "orchestratix-game-design-",
    marker: "<!-- orchestratix-game-design -->",
    document: "document de game design",
    subject: "le game design",
    title: "Game design",
    next: "le chef de projet écrit les exigences à partir du document",
    questions_step: "questions-game-design",
    interview_prompt: INTERVIEW_SYSTEM_PROMPT,
    review_step: "revue-game-design",
    review_prompt: REVIEW_SYSTEM_PROMPT,
    context: needs_prompt,
};

/// Sections obligatoires du document, dans l'ordre.
const SECTIONS: [&str; 7] = [
    "## Concept",
    "## Boucle de jeu",
    "## Contrôles",
    "## Mécaniques",
    "## Progression",
    "## Équilibrage",
    "## Ressenti à vérifier",
];

/// Lignes chiffrées attendues au moins dans le tableau d'équilibrage.
const MIN_TUNING_ROWS: usize = 3;

/// Objectifs dont le game designer doit écrire (ou réécrire) le document :
/// le chef de projet a fini ses questions et lui a passé la main.
pub fn objectives_to_design(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if !t.goal
            || t.parent.is_some()
            || t.status().is_final()
            || store.framing(t.id)? != Framing::GameDesign
        {
            continue;
        }
        // Questions sans réponse : le game designer attend le chef d'orchestre.
        if dossier::to_write(store, DossierKind::GameDesign, t.id)?
            && !dossier::has_open_questions(store, t.id)?
        {
            out.push(t.id);
        }
    }
    Ok(out)
}

/// Objectifs dont le document attend la relecture du chef de projet.
pub fn to_review(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    dossier::to_review(store, DossierKind::GameDesign)
}

/// Document validé de l'objectif d'un ticket, s'il y en a un.
pub fn approved_text(store: &Store, id: TicketId) -> Result<Option<String>, StoreError> {
    dossier::approved_text(store, DossierKind::GameDesign, id)
}

/// Besoin de l'objectif, en Markdown : sa description et le dialogue du
/// cadrage avec le chef d'orchestre.
fn needs_prompt(store: &Store, objective: &Ticket) -> Result<String, StoreError> {
    let mut prompt = format!(
        "# Objectif {} : {}\n\n{}\n",
        objective.reference(),
        objective.title,
        objective.description
    );
    let questions = store.questions(Some(objective.id))?;
    if !questions.is_empty() {
        prompt.push_str(&format!(
            "\n# Cadrage : questions et réponses du chef d'orchestre\n\n{}",
            crate::framing::transcript(&questions)
        ));
    }
    Ok(prompt)
}

/// Le game designer pose ses questions au chef d'orchestre s'il en a, sinon écrit (ou
/// réécrit) le document de game design et le propose en pull request.
pub async fn design<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ManagerConfig,
) -> Result<DesignOutcome, ManagerError> {
    if !objectives_to_design(store)?.contains(&id) {
        return Err(ManagerError::NotReady(format!(
            "l'objectif {} n'attend pas de document de game design",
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
    // Le dialogue du cadrage est déjà dans le contexte commun.
    let mut prompt = format!(
        "# Objectif {} : {}\n\n{}\n",
        objective.reference(),
        objective.title,
        objective.description
    );
    prompt.push_str(&dossier::author_context(forge, store, &SPEC, &objective, &info, &tree).await?);

    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    if let Some(asked) =
        dossier::interview(queue, store, &SPEC, &objective, &prompt, &kinds, config).await?
    {
        return Ok(DesignOutcome::Asked(asked));
    }

    info!(objective = id.0, repo = %repo, "game designer : document de game design");
    let system = skills::system_with_skills(
        store,
        id,
        &config.skills,
        skills::Usage {
            role: Role::GameDesigner,
            step: "game-design",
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
            web: config.web.for_role(Role::GameDesigner),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        parse_game_design,
    )
    .await;
    let text = match answer {
        Ok(a) => a.value,
        Err(e) => {
            let e = ManagerError::from(e);
            store.add_note(
                id,
                &format!("Game designer : document de game design impossible ({e})"),
            )?;
            return Err(e);
        }
    };
    let proposal =
        dossier::propose(forge, store, &SPEC, &objective, &info, &text, &config.model).await?;
    Ok(DesignOutcome::Proposed(proposal))
}

/// Vérifie la forme du document, sans modèle.
pub fn parse_game_design(raw: &str) -> Result<String, String> {
    let text = dossier::strip_fence(raw);
    if !text.starts_with("# Game design") {
        return Err("le document doit commencer par « # Game design »".into());
    }
    let lines = text.lines().count();
    if lines > 300 || text.len() > 20_000 {
        return Err(format!(
            "document trop long ({lines} lignes) : 250 lignes au plus, reste à l'essentiel"
        ));
    }
    let missing: Vec<&str> = SECTIONS
        .into_iter()
        .filter(|s| section(text, s).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(format!("sections manquantes : {}", missing.join(", ")));
    }
    // Équilibrage : un tableau dont les lignes portent chacune un chiffre.
    let tuning = section(text, "## Équilibrage").unwrap_or_default();
    let rows = tuning
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('|') && !l.contains("---"))
        .skip(1) // en-tête
        .filter(|l| l.chars().any(|c| c.is_ascii_digit()))
        .count();
    if rows < MIN_TUNING_ROWS {
        return Err(format!(
            "l'équilibrage doit être un tableau | Paramètre | Valeur | Unité | d'au moins \
{MIN_TUNING_ROWS} lignes chiffrées ({rows} trouvée(s))"
        ));
    }
    let feelings = section(text, "## Ressenti à vérifier")
        .unwrap_or_default()
        .lines()
        .filter(|l| l.trim_start().starts_with("- "))
        .count();
    if feelings == 0 {
        return Err(
            "« Ressenti à vérifier » doit lister au moins un point (« - … ») que le chef d'orchestre vérifiera \
en jouant"
                .into(),
        );
    }
    Ok(format!("{text}\n"))
}

fn design_system_prompt() -> String {
    format!(
        "Tu es le game designer d'une équipe de développement de jeux autonome. Le chef de \
projet a interrogé le chef d'orchestre sur le jeu à faire ; tu écris le document de game design. \
Le chef de projet en tirera les exigences du cahier des charges : chaque valeur de ton tableau \
d'équilibrage deviendra un critère chiffré testé automatiquement, et chaque point de ressenti une \
démonstration que le chef d'orchestre jouera à la recette.

Réponds uniquement avec un document Markdown en français, de 250 lignes au plus, qui commence \
par « # Game design » et contient ces sections, dans cet ordre :
{}
- Concept : le jeu en deux ou trois phrases, le joueur visé, ce qui doit être amusant.
- Boucle de jeu : ce que fait le joueur, seconde après seconde puis partie après partie.
- Contrôles : chaque touche ou geste et son effet.
- Mécaniques : chaque règle du jeu, une par ligne, sans ambiguïté.
- Progression : niveaux, difficulté qui monte, condition de victoire et de défaite.
- Équilibrage : un tableau | Paramètre | Valeur | Unité | avec des valeurs chiffrées \
(vitesses, tailles, vies, points, durées), au moins {MIN_TUNING_ROWS} lignes.
- Ressenti à vérifier : une liste « - … » de ce que le chef d'orchestre doit ressentir en jouant (par exemple \
« la balle paraît rapide mais rattrapable »).

Reste à ce que le chef d'orchestre a demandé, sans inventer de fonctionnalité au-delà. Des valeurs réalistes, \
faciles à régler ensuite.",
        SECTIONS.join("\n")
    )
}

const INTERVIEW_SYSTEM_PROMPT: &str = "Tu es le game designer d'une équipe de développement de \
jeux autonome. Avant d'écrire le document de game design, tu peux poser au chef d'orchestre \
les questions indispensables : genre et inspiration, joueur visé, contrôles, durée \
d'une partie, difficulté, ambiance. Le dialogue du cadrage avec le chef de projet est fourni.

Réponds uniquement avec un objet JSON {\"decision\": \"ask\" ou \"ready\", \"reason\": \"…\", \
\"questions\": [\"…\"]}.
- \"ask\" : cinq questions courtes au plus, seulement celles qui changent vraiment ton document (décide toi-même du reste), une idée par question, chacune terminée \
par « ? », avec la réponse que tu proposes par défaut quand c'est possible.
- \"ready\" avec une liste vide : tu en sais assez pour écrire le document. Ne demande pas ce que \
le cadrage dit déjà.
- Tout est écrit en français.";

const REVIEW_SYSTEM_PROMPT: &str = "Tu es chef de projet. Le game designer te propose le \
document de game design d'un jeu ; tu vérifies qu'il répond à ce que le chef d'orchestre a demandé pendant le \
cadrage, avant que le chef d'orchestre ne le valide à son tour. Tu écriras ensuite les exigences à partir de \
ce document.

Vérifie : les mécaniques et les contrôles sont sans ambiguïté ; chaque valeur d'équilibrage est \
chiffrée avec son unité et assez précise pour en faire un critère testable ; le ressenti décrit \
ce que le chef d'orchestre pourra juger en jouant ; rien n'est ajouté au-delà de la demande.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dossier::{ReviewOutcome, review};
    use crate::testing::with_queue;
    use orchestratix_core::Priority;
    use orchestratix_store::DossierStatus;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(crate) const DOCUMENT: &str = "# Game design

## Concept
Un casse-briques court pour une pause café.

## Boucle de jeu
Renvoyer la balle, casser les briques, passer au niveau suivant.

## Contrôles
- Flèches gauche et droite : la raquette bouge.

## Mécaniques
- La balle rebondit sur les murs, la raquette et les briques.

## Progression
Trois niveaux, la balle accélère à chaque niveau.

## Équilibrage
| Paramètre | Valeur | Unité |
|---|---|---|
| Vitesse de la balle | 300 | px/s |
| Vies | 3 | vies |
| Points par brique | 10 | points |

## Ressenti à vérifier
- La balle paraît rapide mais rattrapable.
";

    /// Objectif de jeu dont le chef de projet a fini les questions.
    fn game(store: &mut Store) -> TicketId {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_game(goal, true).unwrap();
        store.set_framing(goal, Framing::GameDesign).unwrap();
        goal
    }

    #[test]
    fn format_is_checked_without_model() {
        assert!(parse_game_design(DOCUMENT).is_ok());
        let fenced = format!("```markdown\n{DOCUMENT}\n```");
        assert!(parse_game_design(&fenced).is_ok());
        assert!(parse_game_design("Voici le document").is_err());
        let few = DOCUMENT.replace("| Vies | 3 | vies |\n", "");
        assert!(parse_game_design(&few).unwrap_err().contains("équilibrage"));
        let vague = DOCUMENT.replace("| 300 |", "| rapide |");
        assert!(parse_game_design(&vague).is_err());
        let no_feeling = DOCUMENT.replace("- La balle paraît", "La balle paraît");
        assert!(
            parse_game_design(&no_feeling)
                .unwrap_err()
                .contains("Ressenti")
        );
        let no_controls = DOCUMENT.replace("## Contrôles", "## Touches");
        assert!(
            parse_game_design(&no_controls)
                .unwrap_err()
                .contains("## Contrôles")
        );
    }

    #[test]
    fn only_games_handed_over_by_the_project_manager_are_designed() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = game(&mut store);
        let other =
            crate::manager::create_goal(&mut store, "Un outil", "hugo/outil", Priority::Normal)
                .unwrap();
        store.set_framing(other, Framing::Interview).unwrap();
        assert_eq!(objectives_to_design(&store).unwrap(), [goal]);
        store
            .ask_questions_as(
                Role::GameDesigner,
                goal,
                1,
                &["Combien de niveaux ?".into()],
            )
            .unwrap();
        assert!(objectives_to_design(&store).unwrap().is_empty());
        assert_eq!(
            dossier::questions_waiting(&store, Role::GameDesigner).unwrap(),
            [goal]
        );
    }

    async fn forge() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "full_name": "hugo/cb", "default_branch": "main", "empty": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/git/trees/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [{"path": "project.godot", "type": "blob", "size": 12, "sha": "p1"}],
                "truncated": false
            })))
            .mount(&server)
            .await;
        server
    }

    const READY: &str = r#"{"decision": "ready", "reason": "ok", "questions": []}"#;

    #[tokio::test]
    async fn game_designer_proposes_in_a_pull_request() {
        let server = forge().await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/hugo/cb/branches/orchestratix-game-design-1",
            ))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "absente"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/contents"))
            .and(body_partial_json(json!({
                "branch": "main",
                "new_branch": "orchestratix-game-design-1",
                "files": [{"operation": "create", "path": "docs/game-design.md"}]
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
                "title": "Game design : Un casse-briques",
                "head": "orchestratix-game-design-1", "base": "main"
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
        let goal = game(&mut store);
        // Premier essai sans tableau chiffré, puis le bon document.
        let bad = DOCUMENT.replace("| 300 |", "| vite |");
        let out = with_queue(&[READY, &bad, DOCUMENT], async |q| {
            design(q, &client, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        let DesignOutcome::Proposed(d) = out else {
            panic!("{out:?}")
        };
        assert_eq!(d.kind, DossierKind::GameDesign);
        assert_eq!(d.status, DossierStatus::Proposed);
        assert_eq!(d.pull_request, Some(9));
        assert_eq!(to_review(&store).unwrap(), [goal]);
    }

    #[tokio::test]
    async fn project_manager_reviews_then_conductor_merges() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/cb/issues/5/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/cb/pulls/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 5, "html_url": "http://f/pr/5", "state": "closed", "merged": true,
                "mergeable": true,
                "head": {"ref": "orchestratix-game-design-1", "sha": "h1"},
                "base": {"ref": "main", "sha": "b1"}
            })))
            .mount(&server)
            .await;
        let client = ForgejoClient::new(&server.uri(), "t");
        let mut store = Store::open_in_memory().unwrap();
        let goal = game(&mut store);
        store
            .propose_dossier(DossierKind::GameDesign, goal, "hugo/cb", DOCUMENT, Some(5))
            .unwrap();
        let approve = r#"{"decision": "approve", "reason": "clair", "remarks": []}"#;
        let out = with_queue(&[approve], async |q| {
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
        assert_eq!(
            dossier::awaiting_conductor(&store, DossierKind::GameDesign).unwrap(),
            [goal]
        );
        // Validé dans son ticket : la PR déjà fusionnée suffit.
        crate::dossier::approve(
            &client,
            &mut store,
            &SPEC,
            goal,
            crate::validation::Decider::Conductor,
        )
        .await
        .unwrap();
        assert_eq!(
            approved_text(&store, goal).unwrap().as_deref(),
            Some(DOCUMENT)
        );
    }
}
