//! `orchestratix` : la ligne de commande d'Orchestratix.
//!
//! Elle parlera au service de fond par son API locale. En attendant, les
//! commandes qui touchent aux modèles parlent directement à Ollama, en passant
//! par la même file d'attente GPU que le service.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use orchestratix_agents::{DeveloperConfig, ReviewerConfig, TestVerdict, TesterConfig, Verdict};
use orchestratix_core::{ChatMessage, ChatRequest, Priority, Role, Ticket, TicketId, TicketStatus};
use orchestratix_forgejo::{ForgejoClient, RepoRef, ReviewPosted};
use orchestratix_ollama::OllamaClient;
use orchestratix_scheduler::{GpuQueue, QueueConfig};
use orchestratix_store::{NewTicket, Store};

/// Pilote l'entreprise d'agents locaux Orchestratix.
#[derive(Debug, Parser)]
#[command(name = "orchestratix", version, about)]
struct Cli {
    /// Adresse du serveur Ollama.
    #[arg(
        long,
        global = true,
        env = "ORCHESTRATIX_OLLAMA_URL",
        default_value = orchestratix_ollama::DEFAULT_URL
    )]
    ollama: String,

    /// Fichier de la base de données
    /// (par défaut ~/.local/share/orchestratix/orchestratix.db).
    #[arg(long, global = true, env = "ORCHESTRATIX_DB")]
    base: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Liste les postes disponibles dans l'entreprise.
    Postes {
        /// N'affiche que l'équipe minimale (chef de projet, développeur, relecteur, testeur).
        #[arg(long)]
        minimal: bool,
    },
    /// Liste les modèles installés dans Ollama et ceux chargés en mémoire.
    Modeles,
    /// Pose une question à un modèle, en passant par la file d'attente GPU.
    Demander {
        /// Modèle à utiliser (par exemple qwen2.5-coder:7b).
        #[arg(short, long)]
        modele: String,
        /// Consignes données au modèle (prompt de rôle).
        #[arg(short, long)]
        systeme: Option<String>,
        /// Température (0 = déterministe).
        #[arg(short, long)]
        temperature: Option<f32>,
        /// Texte de la question.
        question: String,
    },
    /// Gère les tickets.
    #[command(subcommand)]
    Ticket(TicketCommand),
    /// Prépare les dépôts de la forge.
    #[command(subcommand)]
    Depot(DepotCommand),
    /// Fait travailler l'agent développeur sur un ticket, jusqu'à la pull request
    /// (ou corrige la PR si le relecteur a demandé des changements).
    Travailler {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Fait relire la pull request d'un ticket par l'agent relecteur.
    Relire {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Fait écrire des tests GUT par l'agent testeur sur une PR approuvée, puis
    /// attend le verdict de la CI.
    Tester {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Fusionne la PR d'un ticket approuvé et testé, et clôt le ticket.
    Integrer {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Enchaîne développeur, relecteur, testeur et intégrateur jusqu'au ticket
    /// terminé, au blocage ou à l'escalade au chef de projet.
    Cycle {
        /// Numéro du ticket.
        ticket: u64,
        /// S'arrête à la PR prête, sans la fusionner.
        #[arg(long)]
        sans_fusion: bool,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
}

#[derive(Debug, Subcommand)]
enum DepotCommand {
    /// Propose (par une PR) le workflow de tests Godot/GUT dont le testeur a besoin.
    Preparer {
        /// Dépôt Forgejo (proprietaire/nom).
        depot: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
}

#[derive(Debug, Subcommand)]
enum TicketCommand {
    /// Crée un ticket.
    Creer {
        /// Titre du ticket.
        titre: String,
        /// Dépôt Forgejo où faire le travail (proprietaire/nom).
        #[arg(long)]
        depot: String,
        /// Description.
        #[arg(short, long, default_value = "")]
        description: String,
        /// Critère d'acceptation (répétable).
        #[arg(short, long = "critere")]
        criteres: Vec<String>,
        /// Priorité.
        #[arg(short, long, value_enum, default_value_t = Priorite::Normale)]
        priorite: Priorite,
    },
    /// Liste les tickets.
    Liste,
    /// Affiche un ticket et son journal.
    Voir {
        /// Numéro du ticket.
        ticket: u64,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Priorite {
    Basse,
    Normale,
    Haute,
    Urgente,
}

impl From<Priorite> for Priority {
    fn from(p: Priorite) -> Self {
        match p {
            Priorite::Basse => Priority::Low,
            Priorite::Normale => Priority::Normal,
            Priorite::Haute => Priority::High,
            Priorite::Urgente => Priority::Urgent,
        }
    }
}

#[derive(Debug, clap::Args)]
struct TeamArgs {
    /// Modèle du développeur.
    #[arg(
        short,
        long,
        env = "ORCHESTRATIX_MODELE",
        default_value = "qwen2.5-coder:7b"
    )]
    modele: String,
    /// Modèle du relecteur (par défaut celui du développeur).
    #[arg(long, env = "ORCHESTRATIX_MODELE_RELECTEUR")]
    modele_relecteur: Option<String>,
    /// Modèle du testeur (par défaut celui du développeur).
    #[arg(long, env = "ORCHESTRATIX_MODELE_TESTEUR")]
    modele_testeur: Option<String>,
    /// Fenêtre de contexte, en tokens.
    #[arg(long, default_value_t = 16_384)]
    contexte: u32,
}

impl TeamArgs {
    fn developer(&self) -> DeveloperConfig {
        DeveloperConfig {
            model: self.modele.clone(),
            context_tokens: self.contexte,
            ..Default::default()
        }
    }

    fn tester(&self) -> TesterConfig {
        TesterConfig {
            model: self
                .modele_testeur
                .clone()
                .unwrap_or_else(|| self.modele.clone()),
            context_tokens: self.contexte,
            ..Default::default()
        }
    }

    fn reviewer(&self) -> ReviewerConfig {
        ReviewerConfig {
            model: self
                .modele_relecteur
                .clone()
                .unwrap_or_else(|| self.modele.clone()),
            context_tokens: self.contexte,
            ..Default::default()
        }
    }
}

#[derive(Debug, clap::Args)]
struct ForgeArgs {
    /// Adresse de Forgejo.
    #[arg(long, env = "ORCHESTRATIX_FORGEJO_URL", default_value = orchestratix_forgejo::DEFAULT_URL)]
    forgejo: String,
    /// Jeton d'accès Forgejo (Paramètres › Applications).
    #[arg(long, env = "ORCHESTRATIX_FORGEJO_TOKEN", hide_env_values = true)]
    jeton: String,
    /// Jeton du compte Forgejo du relecteur (par défaut le même). Avec un
    /// compte à part, le relecteur peut vraiment approuver ou refuser la PR.
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_RELECTEUR",
        hide_env_values = true
    )]
    jeton_relecteur: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Postes { minimal } => {
            postes(minimal);
            Ok(())
        }
        Command::Modeles => runtime().block_on(modeles(&cli.ollama)),
        Command::Demander {
            modele,
            systeme,
            temperature,
            question,
        } => {
            let mut messages = Vec::new();
            if let Some(s) = systeme {
                messages.push(ChatMessage::system(s));
            }
            messages.push(ChatMessage::user(question));
            let mut request = ChatRequest::new(modele, messages);
            request.temperature = temperature;
            runtime().block_on(demander(&cli.ollama, request))
        }
        Command::Ticket(cmd) => open_store(cli.base).and_then(|mut store| ticket(&mut store, cmd)),
        Command::Travailler {
            ticket,
            equipe,
            forge,
        } => agents(
            cli.base,
            &cli.ollama,
            &forge,
            &equipe,
            ticket,
            Mode::Develop,
        ),
        Command::Relire {
            ticket,
            equipe,
            forge,
        } => agents(cli.base, &cli.ollama, &forge, &equipe, ticket, Mode::Review),
        Command::Tester {
            ticket,
            equipe,
            forge,
        } => agents(cli.base, &cli.ollama, &forge, &equipe, ticket, Mode::Test),
        Command::Cycle {
            ticket,
            sans_fusion,
            equipe,
            forge,
        } => agents(
            cli.base,
            &cli.ollama,
            &forge,
            &equipe,
            ticket,
            Mode::Cycle {
                merge: !sans_fusion,
            },
        ),
        Command::Integrer { ticket, forge } => open_store(cli.base).and_then(|mut store| {
            let client = ForgejoClient::new(&forge.forgejo, forge.jeton.clone());
            runtime()
                .block_on(integrate(&client, &mut store, TicketId(ticket)))
                .map(|_| ())
        }),
        Command::Depot(DepotCommand::Preparer { depot, forge }) => {
            runtime().block_on(preparer(&depot, &forge))
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erreur : {e}");
            ExitCode::FAILURE
        }
    }
}

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("création du runtime tokio")
}

fn postes(minimal: bool) {
    let roles: &[Role] = if minimal {
        &Role::MINIMAL_TEAM
    } else {
        &Role::ALL
    };
    for role in roles {
        let veto = if role.can_reject_deliverable() {
            "peut refuser un livrable"
        } else {
            "ne refuse pas de livrable"
        };
        println!("{:<15} {} ({veto})", role.title(), role.summary());
    }
}

async fn modeles(url: &str) -> Result {
    let client = OllamaClient::new(url);
    let (installed, loaded) = tokio::try_join!(client.installed_models(), client.loaded_models())?;
    if installed.is_empty() {
        println!("Aucun modèle installé. Exemple : ollama pull qwen2.5-coder:7b");
    }
    for m in &installed {
        let state = match loaded.iter().find(|l| l.name == m.name) {
            Some(l) => format!("chargé, {} en VRAM", gib(l.size_vram)),
            None => String::new(),
        };
        println!(
            "{:<32} {:>8} {:>6} {:<8} {state}",
            m.name,
            gib(m.size),
            m.parameter_size,
            m.quantization
        );
    }
    Ok(())
}

async fn demander(url: &str, request: ChatRequest) -> Result {
    let (queue, worker) = GpuQueue::new(OllamaClient::new(url), QueueConfig::default());
    let answer = queue.submit(request, Priority::Normal);
    drop(queue);
    let (answer, ()) = tokio::join!(answer, worker.run());
    let answer = answer?;
    println!("{}", answer.message.content);
    let secs = answer.duration.as_secs_f64();
    let speed = if secs > 0.0 {
        f64::from(answer.completion_tokens) / secs
    } else {
        0.0
    };
    eprintln!(
        "\n[{} tokens lus, {} générés, {secs:.1} s, {speed:.1} tokens/s chargement compris]",
        answer.prompt_tokens, answer.completion_tokens
    );
    Ok(())
}

fn open_store(path: Option<PathBuf>) -> Result<Store> {
    let path = match path {
        Some(p) => p,
        None => {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
                .ok_or("impossible de trouver le dossier personnel : utilisez --base")?;
            data.join("orchestratix").join("orchestratix.db")
        }
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(Store::open(&path)?)
}

fn ticket(store: &mut Store, cmd: TicketCommand) -> Result {
    match cmd {
        TicketCommand::Creer {
            titre,
            depot,
            description,
            criteres,
            priorite,
        } => {
            if RepoRef::parse(&depot).is_none() {
                return Err(
                    format!("dépôt « {depot} » invalide : attendu proprietaire/nom").into(),
                );
            }
            let t = store.create_ticket(NewTicket {
                title: titre,
                description,
                acceptance_criteria: criteres,
                priority: priorite.into(),
                repository: Some(depot),
            })?;
            println!("Ticket {} créé : {}", t.id, t.title);
        }
        TicketCommand::Liste => {
            let tickets = store.tickets()?;
            if tickets.is_empty() {
                println!(
                    "Aucun ticket. Exemple : orchestratix ticket creer \"Afficher le score\" --depot hugo/jeu"
                );
            }
            for t in tickets {
                let pr = t
                    .pull_request
                    .map(|n| format!("PR {n}"))
                    .unwrap_or_default();
                println!(
                    "{:>5}  {:<10} {:<8} {:<40} {pr}",
                    t.id.to_string(),
                    t.status().label(),
                    t.priority.label(),
                    t.title
                );
            }
        }
        TicketCommand::Voir { ticket } => {
            let t = store.ticket(TicketId(ticket))?;
            println!("Ticket {} : {}", t.id, t.title);
            println!("État : {}   Priorité : {}", t.status(), t.priority);
            if let Some(r) = &t.repository {
                println!("Dépôt : {r}");
            }
            if let Some(b) = &t.branch {
                println!("Branche : {b}");
            }
            if let Some(n) = t.pull_request {
                println!("Pull request : n° {n}");
            }
            if !t.description.is_empty() {
                println!("\n{}", t.description);
            }
            if !t.acceptance_criteria.is_empty() {
                println!("\nCritères d'acceptation :");
                for c in &t.acceptance_criteria {
                    println!("  - {c}");
                }
            }
            println!("\nJournal :");
            for e in store.events(t.id)? {
                let status = e.status.map(|s| format!("[{s}] ")).unwrap_or_default();
                println!("  {}  {status}{}", e.at, e.note);
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    Develop,
    Review,
    Test,
    Cycle { merge: bool },
}

fn agents(
    base: Option<PathBuf>,
    ollama: &str,
    forge: &ForgeArgs,
    team: &TeamArgs,
    ticket: u64,
    mode: Mode,
) -> Result {
    let mut store = open_store(base)?;
    runtime().block_on(run_agents(
        ollama,
        forge,
        team,
        &mut store,
        TicketId(ticket),
        mode,
    ))
}

async fn run_agents(
    ollama: &str,
    forge: &ForgeArgs,
    team: &TeamArgs,
    store: &mut Store,
    id: TicketId,
    mode: Mode,
) -> Result {
    let dev_forge = ForgejoClient::new(&forge.forgejo, forge.jeton.clone());
    let review_forge = ForgejoClient::new(
        &forge.forgejo,
        forge
            .jeton_relecteur
            .clone()
            .unwrap_or_else(|| forge.jeton.clone()),
    );
    let (dev, reviewer, tester) = (team.developer(), team.reviewer(), team.tester());
    // Une seule file pour les deux agents : un seul modèle chargé à la fois.
    let (queue, worker) = GpuQueue::new(OllamaClient::new(ollama), QueueConfig::default());
    let work = async move {
        let result = async {
            match mode {
                Mode::Develop => develop(&queue, &dev_forge, store, id, &dev).await,
                Mode::Review => review(&queue, &review_forge, store, id, &reviewer)
                    .await
                    .map(|_| ()),
                Mode::Test => test(&queue, &dev_forge, store, id, &tester)
                    .await
                    .map(|_| ()),
                Mode::Cycle { merge } => {
                    // Chaque renvoi (relecture ou tests) compte : au-delà du
                    // maximum, le ticket est déjà escaladé au chef de projet.
                    for _ in 0..=Ticket::MAX_REVIEW_REJECTIONS {
                        if store.ticket(id)?.status() != TicketStatus::InReview {
                            develop(&queue, &dev_forge, store, id, &dev).await?;
                        }
                        let t = store.ticket(id)?;
                        if t.status() == TicketStatus::Done {
                            println!("Ticket {id} terminé.");
                            break;
                        }
                        if t.tested_commit.is_some() && t.tested_commit == t.approved_commit {
                            if !merge {
                                println!("Ticket {id} : pull request approuvée et testée, prête à être fusionnée.");
                                break;
                            }
                            if integrate(&dev_forge, store, id).await? {
                                break;
                            }
                            // La CI a échoué après mise à jour : nouveau tour.
                            continue;
                        }
                        if t.approved_commit.is_none() {
                            let r = review(&queue, &review_forge, store, id, &reviewer).await?;
                            if r.escalated {
                                break;
                            }
                            if r.verdict != Verdict::Approved {
                                continue;
                            }
                        }
                        let o = test(&queue, &dev_forge, store, id, &tester).await?;
                        if o.escalated {
                            break;
                        }
                        if o.verdict == TestVerdict::Passed {
                            if !merge {
                                break;
                            }
                            if integrate(&dev_forge, store, id).await? {
                                break;
                            }
                        }
                    }
                    Ok(())
                }
            }
        }
        .await;
        drop(queue);
        result
    };
    let (result, ()) = tokio::join!(work, worker.run());
    result
}

async fn develop<E: orchestratix_core::Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &DeveloperConfig,
) -> Result {
    eprintln!(
        "Le développeur ({}) travaille sur le ticket {id}…",
        config.model
    );
    let outcome = orchestratix_agents::work_on_ticket(queue, forge, store, id, config).await?;
    println!("Développeur : {}", outcome.summary);
    println!(
        "  Pull request n° {} {} : {}",
        outcome.pull_request.number,
        if outcome.revised {
            "corrigée"
        } else {
            "ouverte"
        },
        outcome.pull_request.html_url
    );
    println!("  Fichiers : {}", outcome.changed_files.join(", "));
    eprintln!(
        "  [{} tokens lus, {} générés]",
        outcome.prompt_tokens, outcome.completion_tokens
    );
    Ok(())
}

async fn review<E: orchestratix_core::Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &ReviewerConfig,
) -> Result<orchestratix_agents::ReviewOutcome> {
    eprintln!("Le relecteur ({}) relit le ticket {id}…", config.model);
    let outcome = orchestratix_agents::review_ticket(queue, forge, store, id, config).await?;
    let verdict = match outcome.verdict {
        Verdict::Approved => "approuvée",
        Verdict::ChangesRequested => "changements demandés",
    };
    println!("Relecteur : {verdict}. {}", outcome.summary);
    for p in &outcome.problems {
        println!("  - {p}");
    }
    if outcome.posted == ReviewPosted::AsCommentOnOwnPull {
        eprintln!(
            "  (avis publié en commentaire : Forgejo interdit de relire sa propre PR ; \
donnez au relecteur son propre compte avec ORCHESTRATIX_FORGEJO_TOKEN_RELECTEUR)"
        );
    }
    if outcome.escalated {
        println!("  Ticket bloqué après trop de renvois : à reprendre par le chef de projet.");
    }
    eprintln!(
        "  [{} tokens lus, {} générés]",
        outcome.prompt_tokens, outcome.completion_tokens
    );
    Ok(outcome)
}

async fn test<E: orchestratix_core::Engine>(
    queue: &GpuQueue<E>,
    forge: &ForgejoClient,
    store: &mut Store,
    id: TicketId,
    config: &TesterConfig,
) -> Result<orchestratix_agents::TestOutcome> {
    eprintln!(
        "Le testeur ({}) écrit des tests pour le ticket {id}…",
        config.model
    );
    let outcome = orchestratix_agents::test_ticket(queue, forge, store, id, config).await?;
    println!("Testeur : {}", outcome.summary);
    println!("  Fichiers : {}", outcome.test_files.join(", "));
    match outcome.verdict {
        TestVerdict::Passed => {
            println!("  CI au vert : la pull request est prête à être fusionnée.")
        }
        TestVerdict::Failed => {
            println!("  CI en échec : retour au développeur.");
            for c in outcome.checks.iter().filter(|c| c.status != "success") {
                println!("  - {} : {} {}", c.context, c.description, c.target_url);
            }
        }
    }
    if outcome.escalated {
        println!("  Ticket bloqué après trop de renvois : à reprendre par le chef de projet.");
    }
    eprintln!(
        "  [{} tokens lus, {} générés]",
        outcome.prompt_tokens, outcome.completion_tokens
    );
    Ok(outcome)
}

/// Lance l'intégrateur. Renvoie vrai si le cycle est fini (fusion, conflit
/// ou escalade), faux si le ticket repart chez le développeur.
async fn integrate(forge: &ForgejoClient, store: &mut Store, id: TicketId) -> Result<bool> {
    eprintln!("L'intégrateur vérifie le ticket {id}…");
    let outcome = orchestratix_agents::integrate_ticket(
        forge,
        store,
        id,
        &orchestratix_agents::IntegratorConfig::default(),
    )
    .await?;
    use orchestratix_agents::IntegrationOutcome::*;
    Ok(match outcome {
        Merged {
            pull_request,
            updated_first,
        } => {
            if updated_first {
                println!(
                    "Intégrateur : PR n° {pull_request} mise à jour avec la branche principale, CI au vert."
                );
            }
            println!("Intégrateur : PR n° {pull_request} fusionnée. Ticket {id} terminé.");
            true
        }
        AlreadyMerged { pull_request } => {
            println!("Intégrateur : PR n° {pull_request} déjà fusionnée. Ticket {id} terminé.");
            true
        }
        Conflict { pull_request } => {
            println!(
                "Intégrateur : PR n° {pull_request} en conflit avec la branche principale. Ticket {id} bloqué pour le chef de projet."
            );
            true
        }
        CiFailedAfterUpdate {
            pull_request,
            escalated,
        } => {
            println!(
                "Intégrateur : après mise à jour, la CI échoue sur la PR n° {pull_request} : retour au développeur."
            );
            escalated
        }
    })
}

async fn preparer(depot: &str, forge: &ForgeArgs) -> Result {
    let repo = RepoRef::parse(depot)
        .ok_or_else(|| format!("dépôt « {depot} » invalide : attendu proprietaire/nom"))?;
    let client = ForgejoClient::new(&forge.forgejo, forge.jeton.clone());
    use orchestratix_agents::godot_ci::{Prepared, prepare_repository};
    match prepare_repository(&client, &repo).await? {
        Prepared::Opened(pr) => println!(
            "Pull request n° {} ouverte : {}\nFusionnez-la pour que le testeur puisse s'appuyer sur la CI.",
            pr.number, pr.html_url
        ),
        Prepared::AlreadyPresent => println!("Le dépôt {repo} a déjà le workflow de tests."),
        Prepared::Pending(branch) => println!(
            "Une mise en place attend déjà d'être fusionnée (branche {branch}) : fusionnez sa pull request."
        ),
    }
    Ok(())
}

fn gib(bytes: u64) -> String {
    format!("{:.1} Go", bytes as f64 / 1_073_741_824.0)
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
