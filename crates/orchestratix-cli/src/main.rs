//! `orchestratix` : la ligne de commande d'Orchestratix.
//!
//! Elle parlera au service de fond par son API locale. En attendant, les
//! commandes qui touchent aux modèles parlent directement à Ollama, en passant
//! par la même file d'attente GPU que le service.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use orchestratix_agents::DeveloperConfig;
use orchestratix_core::{ChatMessage, ChatRequest, Priority, Role, TicketId};
use orchestratix_forgejo::{ForgejoClient, RepoRef};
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
    /// Fait travailler l'agent développeur sur un ticket, jusqu'à la pull request.
    Travailler {
        /// Numéro du ticket.
        ticket: u64,
        /// Modèle du développeur.
        #[arg(
            short,
            long,
            env = "ORCHESTRATIX_MODELE",
            default_value = "qwen2.5-coder:7b"
        )]
        modele: String,
        /// Fenêtre de contexte, en tokens.
        #[arg(long, default_value_t = 16_384)]
        contexte: u32,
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
struct ForgeArgs {
    /// Adresse de Forgejo.
    #[arg(long, env = "ORCHESTRATIX_FORGEJO_URL", default_value = orchestratix_forgejo::DEFAULT_URL)]
    forgejo: String,
    /// Jeton d'accès Forgejo (Paramètres › Applications).
    #[arg(long, env = "ORCHESTRATIX_FORGEJO_TOKEN", hide_env_values = true)]
    jeton: String,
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
            modele,
            contexte,
            forge,
        } => open_store(cli.base).and_then(|mut store| {
            let config = DeveloperConfig {
                model: modele,
                context_tokens: contexte,
                ..Default::default()
            };
            runtime().block_on(travailler(
                &cli.ollama,
                &forge,
                &mut store,
                TicketId(ticket),
                &config,
            ))
        }),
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

async fn travailler(
    ollama: &str,
    forge: &ForgeArgs,
    store: &mut Store,
    id: TicketId,
    config: &DeveloperConfig,
) -> Result {
    let client = ForgejoClient::new(&forge.forgejo, forge.jeton.clone());
    let (queue, worker) = GpuQueue::new(OllamaClient::new(ollama), QueueConfig::default());
    eprintln!(
        "Le développeur ({}) travaille sur le ticket {id}…",
        config.model
    );
    let work = async move {
        let r = orchestratix_agents::work_on_ticket(&queue, &client, store, id, config).await;
        drop(queue);
        r
    };
    let (outcome, ()) = tokio::join!(work, worker.run());
    let outcome = outcome?;
    println!("{}", outcome.summary);
    println!(
        "Pull request n° {} : {}",
        outcome.pull_request.number, outcome.pull_request.html_url
    );
    println!("Fichiers : {}", outcome.changed_files.join(", "));
    eprintln!(
        "[{} tokens lus, {} générés]",
        outcome.prompt_tokens, outcome.completion_tokens
    );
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
