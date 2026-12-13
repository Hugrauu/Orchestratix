//! `orchestratixd` : le service de fond d'Orchestratix.
//!
//! Il tourne en service systemd, même sans session ouverte, et sert la page
//! web qui permet de piloter Orchestratix depuis le téléphone, à travers le
//! VPN WireGuard (voir [`web`]). Il s'arrête proprement sur Ctrl+C ou
//! SIGTERM (comportement attendu par systemd).
//!
//! Réglages (environnement, sinon `~/.config/orchestratix/env`) :
//! - `ORCHESTRATIX_WEB_ADRESSE` : adresse d'écoute de la page
//!   (défaut `127.0.0.1:7878`, `non` pour ne pas la servir) ;
//! - `ORCHESTRATIX_WEB_JETON` : jeton d'entrée (sans jeton, pas de page) ;
//! - `ORCHESTRATIX_DB` : base d'Orchestratix ;
//! - `ORCHESTRATIX_SOURCES` : dossier des sources, pour le bouton « Mettre à
//!   jour » (écrit par `installer.sh`).

mod update;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;

use orchestratix_view::command::{Launcher, load_settings};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

/// Adresse par défaut : la machine seule.
const DEFAULT_ADDRESS: &str = "127.0.0.1:7878";

/// Le programme `orchestratix` installé à côté de celui-ci, sinon celui du
/// PATH.
fn default_program() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("orchestratix")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "orchestratix".into())
}

/// Réglages de la page web, ou la raison pour laquelle elle n'est pas servie.
fn web_config(settings: &[(String, String)]) -> Result<web::Config, String> {
    let get = |key: &str| {
        std::env::var(key)
            .ok()
            .or_else(|| {
                settings
                    .iter()
                    .rev()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.clone())
            })
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let address = get("ORCHESTRATIX_WEB_ADRESSE").unwrap_or_else(|| DEFAULT_ADDRESS.into());
    if address == "non" {
        return Err("désactivée (ORCHESTRATIX_WEB_ADRESSE=non)".into());
    }
    let address: SocketAddr = address
        .parse()
        .map_err(|_| format!("adresse invalide : {address} (exemple : 10.66.0.1:7878)"))?;
    let token = get("ORCHESTRATIX_WEB_JETON")
        .ok_or("pas de jeton : relancez installer.sh ou définissez ORCHESTRATIX_WEB_JETON")?;
    if token.len() < 16 {
        return Err("jeton trop court (16 caractères au moins)".into());
    }
    let base = get("ORCHESTRATIX_DB")
        .map(PathBuf::from)
        .or_else(orchestratix_store::default_path)
        .ok_or("impossible de trouver la base : définissez ORCHESTRATIX_DB")?;
    let updater = get("ORCHESTRATIX_SOURCES").map(|sources| update::Updater {
        sources: sources.into(),
        log: base.with_file_name("mise-a-jour.log"),
    });
    let launcher =
        Launcher::new(default_program(), Some(base.clone())).with_settings(settings.to_vec());
    Ok(web::Config {
        address,
        token,
        base,
        launcher,
        updater,
    })
}

// Un seul fil d'exécution : le service doit rester sous 1 % de CPU au repos.
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("ORCHESTRATIX_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    info!(version = env!("CARGO_PKG_VERSION"), "orchestratixd démarré");

    match web_config(&load_settings()) {
        Ok(config) => {
            tokio::spawn(web::serve(config));
        }
        Err(e) => warn!("page web non servie : {e}"),
    }

    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("Ctrl+C reçu"),
        _ = sigterm.recv() => info!("SIGTERM reçu"),
    }

    info!("orchestratixd arrêté");
    Ok(())
}
