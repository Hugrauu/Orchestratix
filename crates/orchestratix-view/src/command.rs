//! Les commandes lancées depuis les interfaces (la fenêtre et la page web du
//! démon) passent par le programme `orchestratix` lui-même : mêmes options,
//! mêmes règles (une commande d'agent devient un ordre si l'équipe
//! travaille), aucune logique recopiée.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// Commandes proposées à côté du champ, avec ce qu'elles font.
pub const COMMANDS: [(&str, &str); 21] = [
    ("travailler ", "Développeur sur un ticket"),
    ("relire ", "Relecteur sur la PR d'un ticket"),
    ("tester ", "Testeur dev : tests d'abord ou verdict de la CI"),
    ("integrer ", "Fusion d'une PR approuvée et testée"),
    ("cycle ", "Fait avancer un ticket d'une étape"),
    ("debloquer ", "Chef de projet : reprend un ticket bloqué"),
    ("menage", "Responsable qualité : ménage et failles"),
    ("objectif \"\"", "Nouvel objectif à cadrer (dépôt courant)"),
    ("ticket liste", "Liste des tickets"),
    ("ticket voir ", "Un ticket et son journal"),
    ("ticket abandonner ", "Abandonne un ticket"),
    ("ordre liste", "Ordres en attente"),
    ("synchroniser", "Tickets ↔ Forgejo"),
    ("matrice", "Matrice de conformité du dépôt courant"),
    ("metriques", "Métriques du projet"),
    ("audit", "Audit qualité du dépôt courant"),
    (
        "depot liste --tous",
        "Projets (dépôts Forgejo), en cours et archivés",
    ),
    ("depot choisir ", "Change de projet en cours"),
    ("modeles", "Modèles installés et modèle de chaque rôle"),
    ("competences", "Compétences de chaque poste (--voir NOM)"),
    (
        "modele choisir ",
        "Modèle des agents (--role pour un seul rôle)",
    ),
];

/// Découpe une ligne de commande en mots, comme un terminal : les
/// guillemets (" ou ') regroupent, l'antislash protège le caractère suivant.
pub fn split_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                in_word = true;
            }
            (_, '\\') => {
                if let Some(n) = chars.next() {
                    word.push(n);
                    in_word = true;
                }
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (_, c) => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("guillemet non refermé".into());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// Commande(s) lancée(s), dont on suit la sortie.
pub struct Run {
    /// Ce qui a été lancé, pour l'affichage.
    pub line: String,
    /// Sortie et erreurs, ligne à ligne, au fil de l'eau.
    pub output: Arc<Mutex<Vec<String>>>,
    finished: Arc<Mutex<Option<bool>>>,
}

impl Run {
    /// `None` tant que ça tourne, puis vrai si tout a réussi.
    pub fn outcome(&self) -> Option<bool> {
        *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Lance `orchestratix` et ses arguments.
#[derive(Clone)]
pub struct Launcher {
    program: PathBuf,
    base: Option<PathBuf>,
    /// Réglages lus dans le fichier d'environnement d'Orchestratix.
    settings: Vec<(String, String)>,
}

impl Launcher {
    /// `program` : le programme `orchestratix` ; `base` : la base à passer
    /// avec `--base`, si l'interface en a reçu une.
    pub fn new(program: PathBuf, base: Option<PathBuf>) -> Self {
        Self {
            program,
            base,
            settings: Vec::new(),
        }
    }

    /// Réglages à passer aux commandes lancées (jetons Forgejo, adresse
    /// d'Ollama…). Une variable déjà définie dans l'environnement de la
    /// fenêtre l'emporte.
    pub fn with_settings(mut self, settings: Vec<(String, String)>) -> Self {
        self.settings = settings;
        self
    }

    fn command(&self, words: &[String]) -> Command {
        let mut cmd = Command::new(&self.program);
        if let Some(base) = &self.base {
            cmd.arg("--base").arg(base);
        }
        cmd.args(words);
        for (key, value) in &self.settings {
            // Le dépôt et les modèles sont ceux du fichier : `depot choisir`
            // et `modele choisir` les y écrivent. Une valeur vide efface
            // celle de l'environnement (modèle d'un rôle remis par défaut).
            if file_wins(key) {
                if value.is_empty() {
                    cmd.env_remove(key);
                } else {
                    cmd.env(key, value);
                }
            } else if std::env::var_os(key).is_none() {
                cmd.env(key, value);
            }
        }
        // Pas de couleurs dans la sortie affichée par l'interface.
        cmd.env("NO_COLOR", "1");
        cmd
    }

    /// Relit le fichier des réglages (après `depot choisir` ou `creer`).
    pub fn reload_settings(&mut self) {
        self.settings = load_settings();
    }

    /// Dépôt courant : celui du fichier des réglages, sinon celui de
    /// l'environnement.
    pub fn current_repository(&self) -> Option<String> {
        self.setting(REPOSITORY_KEY)
    }

    /// Modèle principal choisi (celui du développeur et, sauf réglage
    /// propre, des autres rôles).
    pub fn current_model(&self) -> Option<String> {
        self.setting(MODEL_KEY)
    }

    /// Valeur d'un réglage telle que la verront les commandes lancées :
    /// celle du fichier pour le dépôt et les modèles, sinon celle de
    /// l'environnement d'abord. Vide = absente.
    pub fn setting(&self, key: &str) -> Option<String> {
        let file = || {
            self.settings
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let env = || std::env::var(key).ok();
        let value = if file_wins(key) {
            file().or_else(env)
        } else {
            env().or_else(file)
        };
        value.filter(|v| !v.trim().is_empty())
    }

    /// Lance une commande tapée par le chef d'orchestre.
    pub fn run(&self, line: &str, wake: impl Fn() + Send + Clone + 'static) -> Result<Run, String> {
        self.run_all(line, &[line.to_string()], wake)
    }

    /// Lance des commandes l'une après l'autre, dans un fil à part ; `wake`
    /// est appelé à chaque nouvelle ligne (pour redessiner la fenêtre).
    pub fn run_all(
        &self,
        label: &str,
        lines: &[String],
        wake: impl Fn() + Send + Clone + 'static,
    ) -> Result<Run, String> {
        let mut all = Vec::new();
        for line in lines {
            let words = split_words(line)?;
            if words.is_empty() {
                return Err("commande vide".into());
            }
            if words[0] == "equipe" {
                return Err("pour lancer l'équipe, utilisez le bouton « Lancer l'équipe »".into());
            }
            all.push(words);
        }
        let output = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(Mutex::new(None));
        let run = Run {
            line: label.to_string(),
            output: output.clone(),
            finished: finished.clone(),
        };
        let launcher = self.clone();
        std::thread::spawn(move || {
            let mut ok = true;
            for words in all {
                ok &= launcher.run_one(&words, &output, &wake);
            }
            *finished
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ok);
            wake();
        });
        Ok(run)
    }

    fn run_one(
        &self,
        words: &[String],
        output: &Arc<Mutex<Vec<String>>>,
        wake: &(impl Fn() + Send + Clone + 'static),
    ) -> bool {
        let push = |line: String| {
            output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line);
        };
        let mut child = match self
            .command(words)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                push(format!("{} introuvable : {e}", self.program.display()));
                return false;
            }
        };
        let err = child
            .stderr
            .take()
            .map(|e| follow(e, output.clone(), wake.clone()));
        if let Some(out) = child.stdout.take() {
            let _ = follow(out, output.clone(), wake.clone()).join();
        }
        if let Some(err) = err {
            let _ = err.join();
        }
        child.wait().is_ok_and(|s| s.success())
    }

    /// Lance `orchestratix equipe` en tâche de fond ; sa sortie va dans
    /// `log`. L'équipe continue si la fenêtre est fermée.
    pub fn start_team(&self, log: &Path) -> Result<Child, String> {
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let file = std::fs::File::create(log).map_err(|e| e.to_string())?;
        let err = file.try_clone().map_err(|e| e.to_string())?;
        self.command(&["equipe".to_string()])
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("{} introuvable : {e}", self.program.display()))
    }
}

fn follow(
    stream: impl Read + Send + 'static,
    output: Arc<Mutex<Vec<String>>>,
    wake: impl Fn() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(strip_ansi(&line));
            wake();
        }
    })
}

/// Retire les codes de couleur du terminal.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Arrête l'équipe comme un Ctrl+C dans son terminal.
pub fn interrupt(pid: u32) -> Result<(), String> {
    let pid = rustix::process::Pid::from_raw(pid as i32).ok_or("numéro de processus invalide")?;
    rustix::process::kill_process(pid, rustix::process::Signal::INT).map_err(|e| e.to_string())
}

/// Variable du dépôt courant.
pub const REPOSITORY_KEY: &str = "ORCHESTRATIX_DEPOT";

/// Variable du modèle principal.
pub const MODEL_KEY: &str = "ORCHESTRATIX_MODELE";

/// Rôles dont le modèle peut être choisi à part : (nom donné à
/// `modele choisir --role`, libellé, variable, rôle dont il hérite sinon).
pub const ROLE_MODELS: [(&str, &str, &str, &str); 8] = [
    ("developpeur", "Développeur", MODEL_KEY, ""),
    (
        "relecteur",
        "Relecteur",
        "ORCHESTRATIX_MODELE_RELECTEUR",
        "developpeur",
    ),
    (
        "testeur",
        "Testeur (et équipe test)",
        "ORCHESTRATIX_MODELE_TESTEUR",
        "developpeur",
    ),
    (
        "chef",
        "Chef de projet",
        "ORCHESTRATIX_MODELE_CHEF",
        "developpeur",
    ),
    (
        "architecte",
        "Architecte logiciel",
        "ORCHESTRATIX_MODELE_ARCHITECTE",
        "chef",
    ),
    (
        "game-designer",
        "Game designer",
        "ORCHESTRATIX_MODELE_GAME_DESIGNER",
        "chef",
    ),
    (
        "responsable-dev",
        "Responsable dev",
        "ORCHESTRATIX_MODELE_RESPONSABLE_DEV",
        "chef",
    ),
    (
        "qualite",
        "Responsable qualité",
        "ORCHESTRATIX_MODELE_QUALITE",
        "relecteur",
    ),
];

/// Réglages dont la valeur du fichier l'emporte sur l'environnement.
fn file_wins(key: &str) -> bool {
    key == REPOSITORY_KEY || ROLE_MODELS.iter().any(|(_, _, k, _)| *k == key)
}

impl Launcher {
    /// Modèle de chaque rôle tel que l'équipe le prendra à son prochain
    /// lancement : (libellé, modèle, réglé exprès pour ce rôle).
    pub fn role_models(&self) -> Vec<(&'static str, String, bool)> {
        let mut resolved: Vec<(&str, String)> = Vec::new();
        let mut out = Vec::new();
        for (name, label, key, parent) in ROLE_MODELS {
            let own = self.setting(key);
            let model = own.clone().unwrap_or_else(|| {
                resolved
                    .iter()
                    .find(|(n, _)| *n == parent)
                    .map(|(_, m)| m.clone())
                    .unwrap_or_else(|| orchestratix_core::DEFAULT_MODEL.to_string())
            });
            resolved.push((name, model.clone()));
            out.push((label, model, own.is_some() && key != MODEL_KEY));
        }
        out
    }
}

/// Réglages du fichier d'environnement, s'il existe.
pub fn load_settings() -> Vec<(String, String)> {
    settings_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|text| read_settings(&text))
        .unwrap_or_default()
}

/// Fichier d'environnement écrit par `installer.sh`
/// (`~/.config/orchestratix/env`). Lancée depuis le menu d'Ubuntu, la
/// fenêtre ne passe pas par `~/.bashrc` : elle le lit elle-même.
pub fn settings_file() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("orchestratix").join("env"))
}

/// Dossier des compétences personnelles (`~/.config/orchestratix/skills`).
pub fn skills_dir() -> Option<PathBuf> {
    settings_file().map(|f| f.with_file_name("skills"))
}

/// Lit les lignes `export NOM=valeur` (ou `NOM=valeur`) d'un fichier
/// d'environnement ; le reste est ignoré. Rien n'est interprété : ni
/// variable, ni commande.
pub fn read_settings(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
            let (key, value) = line.split_once('=')?;
            let valid = !key.is_empty()
                && !key.starts_with(|c: char| c.is_ascii_digit())
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return None;
            }
            let value = value.trim();
            let value = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
                .unwrap_or(value);
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_a_shell() {
        assert_eq!(
            split_words(r#"objectif "Un casse-briques" --depot hugo/cb"#).unwrap(),
            ["objectif", "Un casse-briques", "--depot", "hugo/cb"]
        );
        assert_eq!(
            split_words("repondre Q-3 'l\\'écran ' \"\"").unwrap(),
            ["repondre", "Q-3", "l'écran ", ""]
        );
        assert_eq!(
            split_words("  menage   --essai ").unwrap(),
            ["menage", "--essai"]
        );
        assert!(split_words("objectif \"oups").is_err());
    }

    #[test]
    fn removes_terminal_colours() {
        assert_eq!(strip_ansi("\u{1b}[32m INFO\u{1b}[0m prêt"), " INFO prêt");
    }

    #[test]
    fn runs_a_program_and_reads_its_output() {
        // `echo` joue le rôle d'orchestratix.
        let launcher = Launcher::new("echo".into(), Some("/tmp/x.db".into()));
        let run = launcher
            .run_all("deux", &["ticket liste".into(), "metriques".into()], || {})
            .unwrap();
        while run.outcome().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(run.outcome(), Some(true));
        assert_eq!(
            *run.output.lock().unwrap(),
            [
                "--base /tmp/x.db ticket liste",
                "--base /tmp/x.db metriques"
            ]
        );
        let missing = Launcher::new("/nulle/part".into(), None)
            .run("metriques", || {})
            .unwrap();
        while missing.outcome().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(missing.outcome(), Some(false));
        assert!(launcher.run("equipe", || {}).is_err());
    }

    #[test]
    fn settings_file_lines_are_read_without_interpretation() {
        let text = "# Réglages\nexport ORCHESTRATIX_FORGEJO_TOKEN=abc\n\
                    ORCHESTRATIX_MODELE=\"qwen2.5-coder:7b\"\n\
                    export A_B='x y'\n[ -f x ] && . x\n1X=2\nexport =3\n";
        assert_eq!(
            read_settings(text),
            vec![
                ("ORCHESTRATIX_FORGEJO_TOKEN".into(), "abc".into()),
                ("ORCHESTRATIX_MODELE".into(), "qwen2.5-coder:7b".into()),
                ("A_B".into(), "x y".into()),
            ]
        );
    }
}
