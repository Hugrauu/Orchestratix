//! `orchestratix` : la ligne de commande d'Orchestratix.
//!
//! Elle parlera au service de fond par son API locale. En attendant, les
//! commandes qui touchent aux modèles parlent directement à Ollama, en passant
//! par la même file d'attente GPU que le service.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use orchestratix_core::{ChatMessage, ChatRequest, Priority, Role};
use orchestratix_ollama::OllamaClient;
use orchestratix_scheduler::{GpuQueue, QueueConfig};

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
