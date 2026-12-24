//! Agent développeur : prend un ticket, écrit le code, ouvre une pull request.
//!
//! Déroulé :
//!
//! 1. le ticket passe « En cours » ;
//! 2. l'agent lit l'arborescence de la branche principale et le contenu des
//!    fichiers texte, dans la limite d'un budget de caractères ;
//! 3. il demande au modèle, via la file d'attente GPU, une réponse JSON
//!    contrainte par un schéma : un résumé et la liste des fichiers à écrire
//!    ou supprimer ;
//! 4. la réponse est vérifiée (format, chemins, taille) ; si elle est
//!    invalide, le modèle reçoit l'erreur et réessaie ;
//! 5. les fichiers sont écrits en un commit sur une nouvelle branche, puis
//!    une pull request est ouverte et le ticket passe « En revue ».
//!
//! Si le relecteur a demandé des changements, l'agent repart de la branche de
//! la pull request avec les remarques du relecteur, pousse un nouveau commit
//! sur cette même branche et repasse le ticket « En revue ».
//!
//! En cas d'échec, le ticket passe « Bloqué » avec la raison dans son journal.

use orchestratix_core::{
    ChatMessage, Engine, Role, SkillSet, Ticket, TicketId, TicketStatus, project_kinds,
};
use orchestratix_forgejo::{
    Commit, FileChange, ForgejoClient, ForgejoError, PullRequest, RepoRef, TreeFile,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Store, StoreError};
use serde::Deserialize;
use tracing::{info, warn};

use crate::godot_ci::{EXAMPLE_TEST_PATH, TEST_DIR};
use crate::guard::{check_path, is_probably_text};
use crate::{llm, skills};

/// Réglages de l'agent développeur.
#[derive(Debug, Clone)]
pub struct DeveloperConfig {
    /// Modèle utilisé.
    pub model: String,
    /// Fenêtre de contexte demandée au moteur, en tokens.
    pub context_tokens: u32,
    /// Longueur maximale d'une réponse du modèle, en tokens.
    pub max_answer_tokens: u32,
    /// Température (basse pour du code).
    pub temperature: f32,
    /// Budget de caractères pour le contenu du dépôt montré au modèle.
    pub max_context_chars: usize,
    /// Nombre maximal de fichiers modifiés par ticket.
    pub max_files: usize,
    /// Taille maximale d'un fichier écrit, en caractères.
    pub max_file_chars: usize,
    /// Nombre d'essais si la réponse du modèle est invalide.
    pub attempts: u32,
    /// Compétences de l'équipe (celles du développeur sont ajoutées au prompt).
    pub skills: SkillSet,
    /// Recherche web en lecture seule (coupée si SearXNG n'est pas
    /// configuré, ou par poste).
    pub web: crate::web::WebAccess,
}

impl Default for DeveloperConfig {
    fn default() -> Self {
        Self {
            // Choisi par la ligne de commande (config.toml).
            model: String::new(),
            context_tokens: 16_384,
            max_answer_tokens: 8_192,
            temperature: 0.2,
            max_context_chars: 32_000,
            max_files: 12,
            max_file_chars: 60_000,
            attempts: 2,
            skills: SkillSet::default(),
            web: crate::web::WebAccess::default(),
        }
    }
}

/// Résultat d'un travail réussi.
#[derive(Debug, Clone)]
pub struct DeveloperOutcome {
    /// Pull request ouverte.
    pub pull_request: PullRequest,
    /// Branche de la pull request.
    pub branch: String,
    /// Vrai si une pull request existante a été corrigée (plutôt qu'ouverte).
    pub revised: bool,
    /// Fichiers modifiés.
    pub changed_files: Vec<String>,
    /// Résumé écrit par le modèle.
    pub summary: String,
    /// Tokens lus, tous essais compris.
    pub prompt_tokens: u32,
    /// Tokens générés, tous essais compris.
    pub completion_tokens: u32,
}

/// Échec du travail sur un ticket.
#[derive(Debug, thiserror::Error)]
pub enum DeveloperError {
    /// Le ticket ne peut pas être pris maintenant.
    #[error("ticket non prêt : {0}")]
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

/// Fait travailler l'agent développeur sur un ticket, jusqu'à la pull request.
pub async fn work_on_ticket<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &DeveloperConfig,
) -> Result<DeveloperOutcome, DeveloperError> {
    let mut ticket = store.ticket(id)?;
    if ticket.goal {
        return Err(DeveloperError::NotReady(
            "c'est un objectif : le chef de projet le découpe en tickets".into(),
        ));
    }
    let repo = ticket
        .repository
        .as_deref()
        .and_then(RepoRef::parse)
        .ok_or_else(|| {
            DeveloperError::NotReady("aucun dépôt « proprietaire/nom » associé".into())
        })?;
    match ticket.status() {
        TicketStatus::New => {
            store.transition(
                &mut ticket,
                TicketStatus::Planned,
                "Pris en charge par le développeur",
            )?;
        }
        TicketStatus::Planned | TicketStatus::Blocked | TicketStatus::InProgress => {}
        TicketStatus::InReview => {
            return Err(DeveloperError::NotReady(
                "la pull request attend sa relecture".into(),
            ));
        }
        other => {
            return Err(DeveloperError::NotReady(format!("état « {other} »")));
        }
    }
    let what = if ticket.review_feedback.is_some() {
        "corrige sa pull request après relecture"
    } else {
        "début du travail"
    };
    if ticket.status() != TicketStatus::InProgress {
        store.transition(
            &mut ticket,
            TicketStatus::InProgress,
            &format!("Développeur ({}) : {what}", config.model),
        )?;
    } else {
        store.add_note(id, &format!("Développeur ({}) : {what}", config.model))?;
    }
    info!(ticket = id.0, repo = %repo, "développeur au travail");

    match develop(queue, forge, store, &ticket, &repo, config).await {
        Ok(outcome) => {
            ticket.branch = Some(outcome.branch.clone());
            ticket.pull_request = Some(outcome.pull_request.number);
            ticket.review_feedback = None;
            // Le code a changé : relecture et tests sont à refaire.
            ticket.approved_commit = None;
            ticket.tested_commit = None;
            store.update(&ticket)?;
            store.transition(
                &mut ticket,
                TicketStatus::InReview,
                &format!(
                    "Pull request n° {} {} : {} ({} fichier(s), {} tokens lus, {} générés)",
                    outcome.pull_request.number,
                    if outcome.revised {
                        "corrigée"
                    } else {
                        "ouverte"
                    },
                    outcome.pull_request.html_url,
                    outcome.changed_files.len(),
                    outcome.prompt_tokens,
                    outcome.completion_tokens
                ),
            )?;
            Ok(outcome)
        }
        // Question posée au chef d'orchestre : le ticket attend sa réponse, sans blocage.
        Err(e @ DeveloperError::Question(_)) => Err(e),
        Err(e) => {
            warn!(ticket = id.0, error = %e, "ticket bloqué");
            if let Err(e2) =
                store.transition(&mut ticket, TicketStatus::Blocked, &format!("Bloqué : {e}"))
            {
                warn!(ticket = id.0, error = %e2, "impossible de noter le blocage");
            }
            Err(e)
        }
    }
}

async fn develop<E: Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    ticket: &Ticket,
    repo: &RepoRef,
    config: &DeveloperConfig,
) -> Result<DeveloperOutcome, DeveloperError> {
    // Branche lue et écrite : celle de la PR existante pour une correction,
    // sinon la branche principale, d'où partira une nouvelle branche.
    let existing_pr = match ticket.pull_request {
        Some(n) => {
            let pr = forge.pull_request(repo, n).await?;
            if pr.merged {
                return Err(DeveloperError::NotReady(format!(
                    "la pull request n° {n} est déjà fusionnée"
                )));
            }
            // PR fermée sans fusion (à la main ou par le ménage) : on repart
            // de la branche principale avec une nouvelle PR.
            pr.open.then_some(pr)
        }
        None => None,
    };
    // En TDD, le testeur a déjà poussé les tests sur la branche du ticket :
    // le développeur y ajoute le code et ouvre la PR.
    let tests_branch = match (&existing_pr, &ticket.branch) {
        (None, Some(b)) => forge
            .branch_head(repo, b)
            .await?
            .map(|sha| (b.clone(), sha)),
        _ => None,
    };
    let info = forge.repository(repo).await?;
    if info.empty {
        return Err(DeveloperError::NotReady(
            "le dépôt est vide : il faut au moins un premier commit".into(),
        ));
    }
    let base = match (&existing_pr, &tests_branch) {
        (Some(pr), _) => pr.head_branch.clone(),
        (None, Some((b, _))) => b.clone(),
        (None, None) => info.default_branch.clone(),
    };
    // L'arborescence se lit par empreinte de commit : l'API refuse les noms
    // de branche qui contiennent « / », comme orchestratix/ticket-1-1.
    let tree_ref = match (&existing_pr, &tests_branch) {
        (Some(pr), _) => pr.head_sha.clone(),
        (None, Some((_, sha))) => sha.clone(),
        (None, None) => base.clone(),
    };
    let tree = forge.tree(repo, &tree_ref).await?;
    let tests = tests_to_pass(forge, repo, &tree_ref, &tree, config.max_context_chars / 3).await?;
    let mut context = repository_context(
        forge,
        repo,
        &tree_ref,
        &tree,
        config.max_context_chars.saturating_sub(tests.len()),
        &skills::ticket_text(ticket),
    )
    .await?;
    let protect_tests = !tests.is_empty();
    if protect_tests {
        context = format!(
            "# Tests à faire passer\n\nÉcrits par le testeur avant le code (TDD). Ton code doit les faire passer : \
respecte exactement les chemins de scripts, les noms de classes, de fonctions et de signaux qu'ils utilisent. \
Ne modifie pas les fichiers de test/.\n\n{tests}\n{context}"
        );
    }
    if let Some(feedback) = &ticket.review_feedback {
        context.push_str(&format!(
            "\n# Changements demandés (relecture ou tests)\n\n{feedback}\n\n\
Le contenu ci-dessus est celui de ta pull request actuelle : corrige-la pour répondre à ces demandes.\n"
        ));
    }
    let kinds = project_kinds(tree.iter().map(|f| f.path.as_str()));
    let system = skills::system_with_skills(
        store,
        ticket.id,
        &config.skills,
        skills::Usage {
            role: Role::Developer,
            step: "code",
            kinds: &kinds,
            text: &skills::ticket_text(ticket),
        },
        system_prompt(config.max_files),
    )?;

    let messages = vec![
        ChatMessage::system(system),
        ChatMessage::user(ticket_prompt(ticket, repo, &base, &context)),
    ];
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
            priority: ticket.priority,
            ticket: ticket.id,
            role: Some(Role::Developer),
            web: config.web.for_role(Role::Developer),
        },
        messages,
        |raw| {
            let (summary, changes) = parse_proposal(raw, &tree, config)?;
            if protect_tests
                && let Some(c) = changes.iter().find(|c| c.path().starts_with(TEST_DIR))
            {
                return Err(format!(
                    "{} : ne modifie pas les tests écrits par le testeur, change le code pour qu'ils passent",
                    c.path()
                ));
            }
            Ok((summary, changes))
        },
    )
    .await
    .map_err(|e| match e {
        llm::AskError::Store(e) => DeveloperError::Store(e),
        llm::AskError::Model(e) => DeveloperError::Model(e),
        llm::AskError::Rejected(e) => DeveloperError::Rejected(e),
        llm::AskError::Question(q) => DeveloperError::Question(q),
    })?;
    let (prompt_tokens, completion_tokens) = (answer.prompt_tokens, answer.completion_tokens);
    let (summary, proposed) = answer.value;

    // Un fichier réécrit à l'identique ne change rien : on l'ignore, et si
    // plus rien ne reste, le ticket ne peut pas avancer ainsi.
    let mut changes = Vec::with_capacity(proposed.len());
    for change in proposed {
        if let FileChange::Update { path, content, .. } = &change
            && forge.read_file(repo, path, &tree_ref).await.ok().as_deref() == Some(content)
        {
            continue;
        }
        changes.push(change);
    }
    if changes.is_empty() {
        return Err(DeveloperError::Rejected(
            "les fichiers proposés sont identiques à ceux du dépôt : aucun changement".into(),
        ));
    }

    let changed_files: Vec<String> = changes.iter().map(|c| c.path().to_owned()).collect();
    let message = format!(
        "{} {}\n\n{summary}\n\nAgent : développeur ({})",
        ticket.reference(),
        ticket.title,
        config.model
    );

    if let Some(pr) = existing_pr {
        forge
            .commit(
                repo,
                &Commit {
                    branch: pr.head_branch.clone(),
                    new_branch: None,
                    message,
                    changes,
                },
            )
            .await?;
        return Ok(DeveloperOutcome {
            pull_request: PullRequest {
                number: pr.number,
                html_url: pr.html_url,
            },
            branch: pr.head_branch,
            revised: true,
            changed_files,
            summary,
            prompt_tokens,
            completion_tokens,
        });
    }

    let branch = match tests_branch {
        Some((b, _)) => {
            forge
                .commit(
                    repo,
                    &Commit {
                        branch: b.clone(),
                        new_branch: None,
                        message,
                        changes,
                    },
                )
                .await?;
            b
        }
        None => {
            let branch = free_branch(forge, repo, ticket).await?;
            forge
                .commit(
                    repo,
                    &Commit {
                        branch: base.clone(),
                        new_branch: Some(branch.clone()),
                        message,
                        changes,
                    },
                )
                .await?;
            branch
        }
    };

    let mut body = format!("{summary}\n\n## Ticket {}\n\n", ticket.reference());
    if let Some(issue) = ticket.issue {
        // Mot-clé reconnu par Forgejo : la fusion fermera le ticket miroir.
        body.push_str(&format!("Closes #{issue}\n\n"));
    }
    if !ticket.description.is_empty() {
        body.push_str(&ticket.description);
        body.push_str("\n\n");
    }
    if !ticket.acceptance_criteria.is_empty() {
        body.push_str("Critères d'acceptation :\n");
        for c in &ticket.acceptance_criteria {
            body.push_str(&format!("- [ ] {c}\n"));
        }
        body.push('\n');
    }
    body.push_str(&format!(
        "---\nÉcrit par l'agent développeur d'Orchestratix ({}, {prompt_tokens} tokens lus, {completion_tokens} générés).",
        config.model
    ));
    let pull_request = forge
        .create_pull_request(
            repo,
            &format!("{} {}", ticket.reference(), ticket.title),
            &body,
            &branch,
            &info.default_branch,
        )
        .await?;

    Ok(DeveloperOutcome {
        pull_request,
        branch,
        revised: false,
        changed_files,
        summary,
        prompt_tokens,
        completion_tokens,
    })
}

/// Premier nom de branche libre pour un ticket.
pub(crate) async fn free_branch(
    forge: &ForgejoClient,
    repo: &RepoRef,
    ticket: &Ticket,
) -> Result<String, ForgejoError> {
    let mut n = ticket
        .history()
        .iter()
        .filter(|s| **s == TicketStatus::InProgress)
        .count()
        .max(1);
    // Une branche du même nom peut rester d'une ancienne base de données :
    // on prend le premier numéro libre. Le numéro est celui du ticket dans
    // son projet, comme sur la page web.
    loop {
        let candidate = format!("orchestratix/ticket-{}-{n}", ticket.number);
        if !forge.branch_exists(repo, &candidate).await? {
            return Ok(candidate);
        }
        n += 1;
    }
}

/// Contenu des tests du dépôt (hors test d'exemple), dans la limite du budget.
async fn tests_to_pass(
    forge: &ForgejoClient,
    repo: &RepoRef,
    tree_ref: &str,
    tree: &[TreeFile],
    budget: usize,
) -> Result<String, ForgejoError> {
    let mut out = String::new();
    for f in tree.iter().filter(|f| {
        f.path.starts_with(TEST_DIR) && f.path.ends_with(".gd") && f.path != EXAMPLE_TEST_PATH
    }) {
        if out.len() + f.size as usize > budget {
            break;
        }
        let text = forge.read_file(repo, &f.path, tree_ref).await?;
        out.push_str(&format!("### {}\n```gdscript\n{text}\n```\n", f.path));
    }
    Ok(out)
}

/// Place d'un fichier dans le contexte : les fichiers nommés dans le ticket
/// d'abord, puis le code, les scènes, les tests, et en dernier les documents.
/// Par ordre alphabétique, `docs/` et `openspec/` prenaient toute la place
/// avant `scripts/`, et le développeur ne voyait plus le code.
fn context_rank(path: &str, focus: &str) -> u8 {
    if mentions(focus, path) {
        return 0;
    }
    let in_dir = |dirs: &[&str]| dirs.iter().any(|d| path.starts_with(d));
    let has_ext = |exts: &[&str]| exts.iter().any(|e| path.ends_with(e));
    if in_dir(&["addons/", ".forgejo/", ".github/"]) {
        5
    } else if in_dir(&["docs/", "openspec/"]) || has_ext(&[".md", ".txt"]) {
        4
    } else if in_dir(&[TEST_DIR]) {
        3
    } else if has_ext(&[".tscn", ".tres"]) {
        2
    } else {
        1
    }
}

/// Vrai si le texte nomme ce fichier, par son chemin ou par son nom.
pub(crate) fn mentions(text: &str, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let is_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    text.match_indices(name).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(is_name)
            && !text[at + name.len()..].chars().next().is_some_and(is_name)
    })
}

/// Liste des fichiers puis contenu des fichiers texte, dans la limite du
/// budget et par ordre d'utilité ([`context_rank`]). `focus` est le texte du
/// ticket : un fichier qu'il nomme passe en premier, coupé s'il est trop long.
/// Les fichiers qui ne tiennent pas sont nommés.
pub(crate) async fn repository_context(
    forge: &ForgejoClient,
    repo: &RepoRef,
    branch: &str,
    tree: &[TreeFile],
    budget: usize,
    focus: &str,
) -> Result<String, ForgejoError> {
    const MAX_LISTED: usize = 400;
    const MAX_OMITTED: usize = 40;
    // En dessous, un morceau de fichier n'apprend plus rien.
    const MIN_EXCERPT: usize = 1_000;
    let mut out = String::from("## Fichiers\n");
    for f in tree.iter().take(MAX_LISTED) {
        out.push_str(&format!("- {} ({} octets)\n", f.path, f.size));
    }
    if tree.len() > MAX_LISTED {
        out.push_str(&format!("- … et {} autres\n", tree.len() - MAX_LISTED));
    }
    out.push_str("\n## Contenu des fichiers\n");
    let mut files: Vec<(u8, &TreeFile)> = tree
        .iter()
        .filter(|f| is_probably_text(&f.path))
        .map(|f| (context_rank(&f.path, focus), f))
        .collect();
    files.sort_by_key(|(rank, _)| *rank);
    let mut omitted: Vec<&str> = Vec::new();
    for (rank, f) in files {
        let left = budget.saturating_sub(out.len());
        let fits = (f.size as usize) < left;
        if !fits && (rank > 0 || left < MIN_EXCERPT) {
            omitted.push(&f.path);
            continue;
        }
        match forge.read_file(repo, &f.path, branch).await {
            Ok(text) if fits => {
                out.push_str(&format!("\n### {}\n```\n{text}\n```\n", f.path));
            }
            Ok(text) => out.push_str(&format!(
                "\n### {} (début seulement, le fichier est trop long)\n```\n{}\n```\n",
                f.path,
                crate::manager::cut(&text, left)
            )),
            // Pas du texte, malgré son nom.
            Err(ForgejoError::Decode(_)) => {}
            Err(e) => return Err(e),
        }
    }
    if !omitted.is_empty() {
        out.push_str(&format!(
            "\n{} fichier(s) texte du dépôt non montrés, faute de place : {}{}.\n",
            omitted.len(),
            omitted[..omitted.len().min(MAX_OMITTED)].join(", "),
            if omitted.len() > MAX_OMITTED {
                "…"
            } else {
                ""
            }
        ));
    }
    Ok(out)
}

fn system_prompt(max_files: usize) -> String {
    format!(
        "Tu es développeur dans une équipe logicielle autonome. Tu reçois un ticket et le contenu \
du dépôt. Tu proposes les modifications de fichiers qui réalisent le ticket, et rien d'autre.

Format de ta réponse, en texte simple (pas de JSON) :

RÉSUMÉ : une à trois phrases en français qui expliquent le changement.

FICHIER : chemin/du/fichier.gd
```
contenu COMPLET du fichier
```

Répète le bloc FICHIER pour chaque fichier créé ou remplacé. Pour supprimer un fichier existant, \
écris une ligne « SUPPRIMER : chemin/du/fichier ». N'écris rien d'autre.

Règles :
- Chaque bloc contient le fichier COMPLET, jamais un extrait ni un diff, et se termine par ```.
- Les chemins sont relatifs à la racine du dépôt. Ne touche pas à .git, .forgejo, .github ni aux fichiers .env.
- Modifie le moins de fichiers possible, au plus {max_files}, et garde-les courts.
- N'écris jamais deux fois la même ligne de suite ; arrête-toi dès que le ticket est réalisé.
- Respecte le style et l'organisation du code existant."
    )
}

fn ticket_prompt(ticket: &Ticket, repo: &RepoRef, branch: &str, context: &str) -> String {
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
    s.push_str(&format!("# Dépôt {repo} (branche {branch})\n\n{context}"));
    s
}

struct ProposedFile {
    path: String,
    /// `None` pour une suppression.
    content: Option<String>,
}

/// Réponse JSON de l'ancien format, encore acceptée si le modèle s'y tient.
#[derive(Deserialize)]
struct JsonProposal {
    summary: String,
    files: Vec<JsonFile>,
}

#[derive(Deserialize)]
struct JsonFile {
    path: String,
    action: String,
    #[serde(default)]
    content: Option<String>,
}

fn parse_json(raw: &str) -> Result<(String, Vec<ProposedFile>), String> {
    let p: JsonProposal = serde_json::from_str(raw).map_err(|e| format!("JSON illisible ({e})"))?;
    let files = p
        .files
        .into_iter()
        .map(|f| match f.action.as_str() {
            "write" => Ok(ProposedFile {
                content: Some(
                    f.content
                        .ok_or_else(|| format!("contenu manquant pour {}", f.path))?,
                ),
                path: f.path,
            }),
            "delete" => Ok(ProposedFile {
                path: f.path,
                content: None,
            }),
            other => Err(format!("action inconnue « {other} » pour {}", f.path)),
        })
        .collect::<Result<_, _>>()?;
    Ok((p.summary, files))
}

/// Ligne « MOT : valeur » (casse, accents, titres Markdown et gras tolérés).
fn marker<'a>(line: &'a str, words: &[&str]) -> Option<&'a str> {
    let l = line
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_start_matches("**");
    let (head, rest) = l.split_once(':')?;
    let head = head.trim().trim_end_matches("**").trim().to_lowercase();
    if !words.contains(&head.as_str()) {
        return None;
    }
    Some(rest.trim().trim_start_matches("**").trim())
}

/// Chemin écrit après « FICHIER : », débarrassé des décorations Markdown.
fn clean_path(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c| c == '`' || c == '*' || c == '"' || c == '\'')
        .trim()
        .to_owned()
}

/// Lit le format texte : RÉSUMÉ, blocs FICHIER suivis d'un bloc de code,
/// lignes SUPPRIMER.
fn parse_blocks(raw: &str) -> Result<(String, Vec<ProposedFile>), String> {
    const SUMMARY: &[&str] = &["résumé", "resume", "résume", "summary"];
    const FILE: &[&str] = &["fichier", "file"];
    const DELETE: &[&str] = &["supprimer", "delete"];
    let lines: Vec<&str> = raw.lines().collect();
    let mut summary = String::new();
    let mut files = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(rest) = marker(line, SUMMARY) {
            summary = rest.to_owned();
            // Le résumé peut continuer sur les lignes suivantes.
            while i + 1 < lines.len()
                && !lines[i + 1].trim().is_empty()
                && marker(lines[i + 1], FILE).is_none()
                && marker(lines[i + 1], DELETE).is_none()
                && !lines[i + 1].trim_start().starts_with("```")
            {
                i += 1;
                summary.push(' ');
                summary.push_str(lines[i].trim());
            }
        } else if let Some(rest) = marker(line, DELETE) {
            files.push(ProposedFile {
                path: clean_path(rest),
                content: None,
            });
        } else if let Some(rest) = marker(line, FILE) {
            let path = clean_path(rest);
            // Le bloc de code commence à la prochaine ligne « ``` ».
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j >= lines.len() || !lines[j].trim_start().starts_with("```") {
                return Err(format!(
                    "pas de bloc de code ``` juste après « FICHIER : {path} »"
                ));
            }
            let start = j + 1;
            let end = (start..lines.len())
                .find(|&k| lines[k].trim() == "```")
                .ok_or_else(|| {
                    format!(
                        "le bloc de code de {path} n'est pas fermé par ``` (réponse incomplète)"
                    )
                })?;
            let mut content = lines[start..end].join("\n");
            content.push('\n');
            files.push(ProposedFile {
                path,
                content: Some(content),
            });
            i = end;
        }
        i += 1;
    }
    if files.is_empty() {
        return Err(
            "aucun bloc « FICHIER : chemin » suivi d'un bloc de code ``` n'a été trouvé".into(),
        );
    }
    Ok((summary, files))
}

/// Lit et vérifie la réponse du modèle. Renvoie la raison du refus.
fn parse_proposal(
    raw: &str,
    tree: &[TreeFile],
    config: &DeveloperConfig,
) -> Result<(String, Vec<FileChange>), String> {
    let raw = raw.trim();
    let (summary, files) = if raw.starts_with('{') {
        parse_json(raw)?
    } else {
        parse_blocks(raw)?
    };
    let summary = summary.trim().to_owned();
    if summary.is_empty() {
        return Err("le RÉSUMÉ est vide".into());
    }
    if files.is_empty() {
        return Err("aucun fichier modifié".into());
    }
    if files.len() > config.max_files {
        return Err(format!(
            "{} fichiers modifiés, le maximum est {}",
            files.len(),
            config.max_files
        ));
    }
    let mut changes = Vec::with_capacity(files.len());
    for f in files {
        check_path(&f.path)?;
        if changes.iter().any(|c: &FileChange| c.path() == f.path) {
            return Err(format!("{} apparaît deux fois", f.path));
        }
        let existing = tree.iter().find(|t| t.path == f.path);
        let change = match (f.content, existing) {
            (Some(content), _) => {
                if content.trim().is_empty() {
                    return Err(format!("contenu vide pour {}", f.path));
                }
                if content.chars().count() > config.max_file_chars {
                    return Err(format!(
                        "{} dépasse {} caractères",
                        f.path, config.max_file_chars
                    ));
                }
                match existing {
                    Some(t) => FileChange::Update {
                        path: f.path,
                        content,
                        sha: t.sha.clone(),
                    },
                    None => FileChange::Create {
                        path: f.path,
                        content,
                    },
                }
            }
            (None, Some(t)) => FileChange::Delete {
                path: f.path,
                sha: t.sha.clone(),
            },
            (None, None) => {
                return Err(format!(
                    "{} n'existe pas, impossible de le supprimer",
                    f.path
                ));
            }
        };
        changes.push(change);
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
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn tree() -> Vec<TreeFile> {
        vec![TreeFile {
            path: "main.gd".into(),
            size: 12,
            sha: "sha-main".into(),
        }]
    }

    fn cfg() -> DeveloperConfig {
        DeveloperConfig {
            model: "test".into(),
            ..Default::default()
        }
    }

    #[test]
    fn proposal_maps_to_create_update_delete() {
        let raw = r#"{"summary": "ok", "files": [
            {"path": "main.gd", "action": "write", "content": "extends Node"},
            {"path": "score.gd", "action": "write", "content": "extends Label"}
        ]}"#;
        let (summary, changes) = parse_proposal(raw, &tree(), &cfg()).unwrap();
        assert_eq!(summary, "ok");
        assert!(matches!(&changes[0], FileChange::Update { sha, .. } if sha == "sha-main"));
        assert!(matches!(&changes[1], FileChange::Create { .. }));

        let raw = r#"{"summary": "ménage", "files": [{"path": "main.gd", "action": "delete"}]}"#;
        let (_, changes) = parse_proposal(raw, &tree(), &cfg()).unwrap();
        assert!(matches!(&changes[0], FileChange::Delete { .. }));
    }

    #[test]
    fn text_blocks_are_read_like_json() {
        let raw = "Voici ma proposition.\n\n**RÉSUMÉ :** Ajoute le score\net le met à jour.\n\n\
### FICHIER : `main.gd`\n```gdscript\nextends Node\n\nfunc _ready() -> void:\n\tpass\n```\n\n\
FICHIER: score.gd\n\n```\nextends Label\n```\nSUPPRIMER : old.gd\n";
        let mut tree = tree();
        tree.push(TreeFile {
            path: "old.gd".into(),
            sha: "sha-old".into(),
            size: 1,
        });
        let (summary, changes) = parse_proposal(raw, &tree, &cfg()).unwrap();
        assert_eq!(summary, "Ajoute le score et le met à jour.");
        assert_eq!(changes.len(), 3);
        assert!(
            matches!(&changes[0], FileChange::Update { path, content, .. }
            if path == "main.gd" && content == "extends Node\n\nfunc _ready() -> void:\n\tpass\n")
        );
        assert!(matches!(&changes[1], FileChange::Create { path, content }
            if path == "score.gd" && content == "extends Label\n"));
        assert!(matches!(&changes[2], FileChange::Delete { path, .. } if path == "old.gd"));
    }

    #[test]
    fn incomplete_text_blocks_are_refused() {
        let cut = "RÉSUMÉ : x\nFICHIER : a.gd\n```\nextends Node\nvar a = 1\n";
        let err = parse_proposal(cut, &tree(), &cfg()).unwrap_err();
        assert!(err.contains("pas fermé"), "{err}");
        let err = parse_proposal("RÉSUMÉ : x\nFICHIER : a.gd\nextends Node", &tree(), &cfg())
            .unwrap_err();
        assert!(err.contains("pas de bloc de code"), "{err}");
        let err = parse_proposal("Je ne sais pas.", &tree(), &cfg()).unwrap_err();
        assert!(err.contains("aucun bloc"), "{err}");
        let err = parse_proposal("FICHIER : a.gd\n```\nx\n```", &tree(), &cfg()).unwrap_err();
        assert!(err.contains("RÉSUMÉ"), "{err}");
    }

    #[test]
    fn proposal_guards() {
        let cases = [
            ("{pas du json", "JSON illisible"),
            (r#"{"summary": "", "files": []}"#, "RÉSUMÉ est vide"),
            (r#"{"summary": "x", "files": []}"#, "aucun fichier"),
            (
                r#"{"summary": "x", "files": [{"path": "../x", "action": "write", "content": "a"}]}"#,
                "chemin invalide",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "a.gd", "action": "write"}]}"#,
                "contenu manquant",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "nope.gd", "action": "delete"}]}"#,
                "n'existe pas",
            ),
            (
                r#"{"summary": "x", "files": [{"path": "a", "action": "write", "content": "1"}, {"path": "a", "action": "write", "content": "2"}]}"#,
                "deux fois",
            ),
        ];
        for (raw, expected) in cases {
            let err = parse_proposal(raw, &tree(), &cfg()).unwrap_err();
            assert!(err.contains(expected), "{raw} → {err}");
        }
    }

    /// Moteur factice qui renvoie des réponses préparées, dans l'ordre.
    #[derive(Clone)]
    struct Scripted(Arc<Mutex<VecDeque<String>>>);

    #[derive(Debug, thiserror::Error)]
    #[error("plus de réponse préparée")]
    struct Exhausted;

    impl Engine for Scripted {
        type Error = Exhausted;
        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, Exhausted> {
            assert!(req.json_schema.is_none());
            let content = self.0.lock().unwrap().pop_front().ok_or(Exhausted)?;
            Ok(ChatResponse {
                message: ChatMessage::assistant(content),
                prompt_tokens: 100,
                completion_tokens: 10,
                duration: Duration::ZERO,
                stop: Default::default(),
            })
        }
        async fn unload(&self, _: &str) -> Result<(), Exhausted> {
            Ok(())
        }
    }

    async fn forge_mock() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"full_name": "hugo/jeu", "default_branch": "main", "empty": false}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/git/trees/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tree": [{"path": "main.gd", "type": "blob", "size": 12, "sha": "sha-main"}],
                "truncated": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/hugo/jeu/contents/main.gd"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"content": "ZXh0ZW5kcyBOb2RlCg=="})),
            )
            .mount(&server)
            .await;
        server
    }

    async fn run(
        answers: &[&str],
        forge: &MockServer,
        store: &mut Store,
        id: TicketId,
    ) -> Result<DeveloperOutcome, DeveloperError> {
        let engine = Scripted(Arc::new(Mutex::new(
            answers.iter().map(|s| s.to_string()).collect(),
        )));
        let (queue, worker) = GpuQueue::new(engine, QueueConfig::default());
        let client = ForgejoClient::new(&forge.uri(), "jeton");
        let work = async move {
            let r = work_on_ticket(&queue, &client, store, id, &cfg()).await;
            drop(queue);
            r
        };
        let (result, ()) = tokio::join!(work, worker.run());
        result
    }

    #[test]
    fn code_comes_before_documents_in_the_context() {
        let mut paths = [
            "addons/gut/gut.gd",
            "docs/architecture.md",
            "openspec/specs/balle/spec.md",
            "project.godot",
            "scenes/main.tscn",
            "scripts/ball.gd",
            "scripts/score.gd",
            "test/test_ball.gd",
        ];
        paths.sort_by_key(|p| context_rank(p, "Afficher le score (score.gd)"));
        assert_eq!(
            paths,
            [
                "scripts/score.gd",
                "project.godot",
                "scripts/ball.gd",
                "scenes/main.tscn",
                "test/test_ball.gd",
                "docs/architecture.md",
                "openspec/specs/balle/spec.md",
                "addons/gut/gut.gd",
            ]
        );
        // Un nom contenu dans un autre ne compte pas.
        assert!(!mentions("voir high_score.gd", "scripts/score.gd"));
        assert!(!mentions("voir score.gdshader", "scripts/score.gd"));
        assert!(mentions("Voir `scripts/score.gd`.", "scripts/score.gd"));
    }

    #[tokio::test]
    async fn long_documents_no_longer_hide_the_code() {
        let server = forge_mock().await;
        let file = |path: &str, size| TreeFile {
            path: path.into(),
            size,
            sha: "s".into(),
        };
        let tree = [file("docs/architecture.md", 900), file("main.gd", 12)];
        let client = ForgejoClient::new(&server.uri(), "jeton");
        let repo = RepoRef::parse("hugo/jeu").unwrap();
        let text = repository_context(&client, &repo, "main", &tree, 500, "")
            .await
            .unwrap();
        assert!(text.contains("extends Node"), "{text}");
        // Ce qui ne tient pas est nommé, pour que l'agent sache qu'il existe.
        assert!(
            text.contains("faute de place : docs/architecture.md."),
            "{text}"
        );
    }

    fn new_ticket(store: &mut Store) -> TicketId {
        store
            .create_ticket(NewTicket {
                title: "Afficher le score".into(),
                acceptance_criteria: vec!["Un Label montre le score".into()],
                priority: Priority::Normal,
                repository: Some("hugo/jeu".into()),
                ..Default::default()
            })
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn ticket_goes_to_review_with_a_pull_request_after_one_retry() {
        let forge = forge_mock().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/contents"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "c1"}})),
            )
            .expect(1)
            .mount(&forge)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(
                    json!({"number": 3, "html_url": "http://forge/hugo/jeu/pulls/3"}),
                ),
            )
            .expect(1)
            .mount(&forge)
            .await;

        let mut store = Store::open_in_memory().unwrap();
        let id = new_ticket(&mut store);
        let outcome = run(
            &[
                "je ne sais pas faire du JSON",
                r#"{"summary": "Ajoute un Label de score.", "files": [{"path": "score.gd", "action": "write", "content": "extends Label\n"}]}"#,
            ],
            &forge,
            &mut store,
            id,
        )
        .await
        .unwrap();

        assert_eq!(outcome.pull_request.number, 3);
        assert_eq!(outcome.branch, "orchestratix/ticket-1-1");
        assert_eq!(outcome.changed_files, ["score.gd"]);
        assert_eq!(outcome.prompt_tokens, 200);

        let t = store.ticket(id).unwrap();
        assert_eq!(t.status(), TicketStatus::InReview);
        assert_eq!(t.pull_request, Some(3));
        let notes: Vec<_> = store
            .events(id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("Essai 1 : réponse du modèle refusée"))
        );
        assert!(notes.last().unwrap().contains("Pull request n° 3"));

        // Une deuxième tentative est refusée : la PR existe déjà.
        let again = run(&[], &forge, &mut store, id).await;
        assert!(matches!(again, Err(DeveloperError::NotReady(_))));
    }

    #[tokio::test]
    async fn invalid_answers_block_the_ticket_and_it_can_be_retried() {
        let forge = forge_mock().await;
        let mut store = Store::open_in_memory().unwrap();
        let id = new_ticket(&mut store);
        let bad = r#"{"summary": "x", "files": [{"path": ".git/config", "action": "write", "content": "x"}]}"#;

        let err = run(&[bad, bad], &forge, &mut store, id).await.unwrap_err();
        assert!(matches!(err, DeveloperError::Rejected(ref r) if r.contains("protégé")));
        assert_eq!(store.ticket(id).unwrap().status(), TicketStatus::Blocked);

        // Relancé depuis « Bloqué », le ticket repart « En cours » sur une nouvelle branche.
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/contents"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"commit": {"sha": "c2"}})),
            )
            .mount(&forge)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/hugo/jeu/pulls"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(
                    json!({"number": 4, "html_url": "http://forge/hugo/jeu/pulls/4"}),
                ),
            )
            .mount(&forge)
            .await;
        let good = r#"{"summary": "ok", "files": [{"path": "main.gd", "action": "write", "content": "extends Node2D\n"}]}"#;
        let outcome = run(&[good], &forge, &mut store, id).await.unwrap();
        assert_eq!(outcome.branch, "orchestratix/ticket-1-2");
    }
}
