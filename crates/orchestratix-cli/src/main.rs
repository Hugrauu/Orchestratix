//! `orchestratix` : la ligne de commande d'Orchestratix.
//!
//! Elle parlera au service de fond par son API locale. Pour l'instant, elle
//! expose les informations du modèle métier qui ne demandent pas le service.

use clap::{Parser, Subcommand};
use orchestratix_core::Role;

/// Pilote l'entreprise d'agents locaux Orchestratix.
#[derive(Debug, Parser)]
#[command(name = "orchestratix", version, about)]
struct Cli {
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
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Command::Postes { minimal } => {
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
    }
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
