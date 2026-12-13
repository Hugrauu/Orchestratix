//! Mise à jour à distance : le bouton « Mettre à jour » de la page web lance
//! `deploy/acces-distant/mettre-a-jour.sh` (git pull, compilation,
//! redémarrage du service), sans sudo.
//!
//! Le script redémarre `orchestratixd` : il est donc lancé hors du service,
//! par `systemd-run --user`, et sa sortie va dans un fichier que la page
//! relit après le redémarrage.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Script de mise à jour, relatif au dossier des sources.
pub const SCRIPT: &str = "deploy/acces-distant/mettre-a-jour.sh";

/// Dernière ligne écrite par le script quand tout s'est bien passé.
const DONE: &str = "Mise à jour terminée";
/// Début de ligne écrit par le script en cas d'échec.
const FAILED: &str = "Erreur";

/// Où en est la dernière mise à jour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Aucune lancée depuis l'installation.
    Never,
    /// En cours (ou interrompue sans message final).
    Running,
    /// Terminée.
    Done,
    /// Échouée.
    Failed,
}

/// Mise à jour : où sont les sources et où écrire le journal.
#[derive(Debug, Clone)]
pub struct Updater {
    /// Dossier des sources d'Orchestratix (`ORCHESTRATIX_SOURCES`).
    pub sources: PathBuf,
    /// Journal de la dernière mise à jour.
    pub log: PathBuf,
}

impl Updater {
    /// Lance la mise à jour, détachée du service.
    pub fn start(&self) -> Result<(), String> {
        let script = self.sources.join(SCRIPT);
        if !script.is_file() {
            return Err(format!(
                "{} introuvable : relancez ./installer.sh sur le PC",
                script.display()
            ));
        }
        if self.progress() == Progress::Running {
            return Err("une mise à jour est déjà en cours.".into());
        }
        if let Some(dir) = self.log.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&self.log, "Mise à jour lancée depuis la page web.\n")
            .map_err(|e| format!("{} : {e}", self.log.display()))?;

        let log = self.log.display().to_string();
        let detached = Command::new("systemd-run")
            .args(["--user", "--collect", "--quiet"])
            .arg(format!("--property=StandardOutput=append:{log}"))
            .arg(format!("--property=StandardError=append:{log}"))
            .arg("--")
            .arg("bash")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match detached {
            Ok(s) if s.success() => Ok(()),
            // Pas de systemd utilisateur : lancé directement ; le service
            // a `KillMode=process`, le script survit à son redémarrage.
            _ => self.spawn_directly(&script),
        }
    }

    fn spawn_directly(&self, script: &Path) -> Result<(), String> {
        let open = || {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&self.log)
                .map_err(|e| e.to_string())
        };
        let mut child = Command::new("bash")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(open()?)
            .stderr(open()?)
            .spawn()
            .map_err(|e| format!("bash introuvable : {e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// Journal de la dernière mise à jour (vide si aucune).
    pub fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Où en est la dernière mise à jour, d'après son journal.
    pub fn progress(&self) -> Progress {
        progress_of(&self.log_text())
    }
}

fn progress_of(log: &str) -> Progress {
    if log.is_empty() {
        Progress::Never
    } else if log.lines().any(|l| l.starts_with(DONE)) {
        Progress::Done
    } else if log.lines().any(|l| l.starts_with(FAILED)) {
        Progress::Failed
    } else {
        Progress::Running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_read_from_the_log() {
        assert_eq!(progress_of(""), Progress::Never);
        assert_eq!(progress_of("lancée\n==> Compilation\n"), Progress::Running);
        assert_eq!(
            progress_of("==> Redémarrage\nMise à jour terminée (abc1234).\n"),
            Progress::Done
        );
        assert_eq!(
            progress_of("Erreur : le dépôt est sur la branche « x »\n"),
            Progress::Failed
        );
    }

    #[test]
    fn the_script_exists_where_the_daemon_looks_for_it() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let script = std::fs::read_to_string(root.join(SCRIPT)).unwrap();
        assert!(script.contains(DONE) && script.contains(&format!("{FAILED} : ")));
    }
}
