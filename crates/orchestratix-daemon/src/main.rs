//! `orchestratixd` : le service de fond d'Orchestratix.
//!
//! À terme, il héberge l'orchestrateur des tickets, le planificateur GPU,
//! la messagerie et le journal, et expose une API locale sur un socket Unix.
//! Pour l'instant, c'est un squelette qui démarre, journalise et s'arrête
//! proprement sur Ctrl+C ou SIGTERM (comportement attendu par systemd).

use tokio::signal::unix::{SignalKind, signal};
use tracing::info;
use tracing_subscriber::EnvFilter;

// Un seul fil d'exécution : le service doit rester sous 1 % de CPU au repos.
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("ORCHESTRATIX_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    info!(
        version = env!("CARGO_PKG_VERSION"),
        postes = orchestratix_core::Role::MINIMAL_TEAM.len(),
        "orchestratixd démarré"
    );

    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("Ctrl+C reçu"),
        _ = sigterm.recv() => info!("SIGTERM reçu"),
    }

    info!("orchestratixd arrêté");
    Ok(())
}
