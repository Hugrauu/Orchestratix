//! Attente et lecture des résultats de la CI de Forgejo.

use std::time::{Duration, Instant};

use orchestratix_forgejo::{CiCheck, CiState, ForgejoClient, ForgejoError, RepoRef};

use crate::godot_ci::CI_COMMENT_MARKER;
use crate::tester::short;

/// Délais d'attente de la CI.
#[derive(Debug, Clone)]
pub struct CiWait {
    /// Délai pour qu'une CI démarre sur le commit.
    pub start_timeout: Duration,
    /// Durée maximale d'attente du résultat.
    pub timeout: Duration,
    /// Intervalle entre deux lectures.
    pub poll_interval: Duration,
}

pub enum WaitError {
    Forge(ForgejoError),
    Timeout(String),
}

/// Attend le verdict de la CI sur un commit. Renvoie vrai si elle réussit.
pub async fn wait(
    forge: &ForgejoClient,
    repo: &RepoRef,
    sha: &str,
    config: &CiWait,
) -> Result<(bool, Vec<CiCheck>), WaitError> {
    let start = Instant::now();
    loop {
        let status = forge.ci_status(repo, sha).await.map_err(WaitError::Forge)?;
        let waited = start.elapsed();
        match status.state {
            CiState::Success => return Ok((true, status.checks)),
            CiState::Failure => return Ok((false, status.checks)),
            CiState::None if waited > config.start_timeout => {
                return Err(WaitError::Timeout(format!(
                    "aucune CI n'a démarré sur le commit {} après {} s : l'exécuteur Forgejo Actions tourne-t-il ?",
                    short(sha),
                    waited.as_secs()
                )));
            }
            _ if waited > config.timeout => {
                return Err(WaitError::Timeout(format!(
                    "la CI n'a pas fini en {} min sur le commit {}",
                    waited.as_secs() / 60,
                    short(sha)
                )));
            }
            _ => tokio::time::sleep(config.poll_interval).await,
        }
    }
}

/// Journal d'échec : commentaire publié par le workflow pour ce commit s'il
/// existe, sinon la liste des vérifications en échec.
pub async fn failure_report(
    forge: &ForgejoClient,
    repo: &RepoRef,
    number: u64,
    sha: &str,
    checks: &[CiCheck],
) -> Result<String, ForgejoError> {
    let marker = format!("{CI_COMMENT_MARKER}{sha}");
    let comments = forge.comments(repo, number).await?;
    if let Some(c) = comments.iter().rev().find(|c| c.starts_with(&marker)) {
        return Ok(c
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned());
    }
    let mut report = String::from("Vérifications en échec :\n");
    for c in checks
        .iter()
        .filter(|c| matches!(c.status.as_str(), "failure" | "error"))
    {
        report.push_str(&format!(
            "- {} : {} {}\n",
            c.context, c.description, c.target_url
        ));
    }
    Ok(report)
}
