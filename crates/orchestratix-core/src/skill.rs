//! Compétences (« skills ») des agents : consignes spécialisées, propres à
//! un ou plusieurs postes, ajoutées au prompt système quand elles servent.
//!
//! Une compétence est un fichier Markdown précédé d'un court en-tête :
//!
//! ```text
//! ---
//! nom: godot4-gdscript
//! description: Écrire du GDScript pour Godot 4
//! roles: developpeur, relecteur
//! projet: godot
//! mots: collision, physique
//! ---
//! Consignes en Markdown…
//! ```
//!
//! - `roles` : identifiants des postes (voir [`Role::key`]) ou `tous`.
//! - `projet` (facultatif) : type de projet exigé (`godot`).
//! - `mots` (facultatif) : la compétence ne sert que si le ticket contient
//!   l'un de ces mots.
//! - `etapes` (facultatif) : la compétence ne sert qu'à ces étapes du travail
//!   du poste (voir [`STEPS`]), par exemple `exigences` pour le chef de projet.
//! - `actif: non` désactive une compétence du même nom (utile pour couper
//!   une compétence de base depuis `~/.config/orchestratix/skills/`).
//!
//! Le choix des compétences ne fait appel à aucun modèle : il est
//! déterministe, et borné par un budget de caractères pour ne pas manger la
//! fenêtre de contexte des modèles locaux.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::Role;

/// Compétences fournies avec Orchestratix (dossier `skills/` du dépôt).
const BUILTIN: &[(&str, &str)] = &[
    (
        "choisir-i-a-d-t.md",
        include_str!("../../../skills/choisir-i-a-d-t.md"),
    ),
    (
        "decoupage-en-taches.md",
        include_str!("../../../skills/decoupage-en-taches.md"),
    ),
    (
        "decoupage-en-versions.md",
        include_str!("../../../skills/decoupage-en-versions.md"),
    ),
    (
        "developpement-tdd.md",
        include_str!("../../../skills/developpement-tdd.md"),
    ),
    (
        "diagrammes-mermaid.md",
        include_str!("../../../skills/diagrammes-mermaid.md"),
    ),
    (
        "document-game-design.md",
        include_str!("../../../skills/document-game-design.md"),
    ),
    (
        "dossier-architecture.md",
        include_str!("../../../skills/dossier-architecture.md"),
    ),
    (
        "exigences-smart.md",
        include_str!("../../../skills/exigences-smart.md"),
    ),
    (
        "godot4-gdscript.md",
        include_str!("../../../skills/godot4-gdscript.md"),
    ),
    (
        "grille-de-relecture.md",
        include_str!("../../../skills/grille-de-relecture.md"),
    ),
    (
        "inspection-analyse.md",
        include_str!("../../../skills/inspection-analyse.md"),
    ),
    (
        "prevision-deploiement.md",
        include_str!("../../../skills/prevision-deploiement.md"),
    ),
    (
        "questions-architecture.md",
        include_str!("../../../skills/questions-architecture.md"),
    ),
    (
        "questions-au-chef-d-orchestre.md",
        include_str!("../../../skills/questions-au-chef-d-orchestre.md"),
    ),
    (
        "questions-game-design.md",
        include_str!("../../../skills/questions-game-design.md"),
    ),
    (
        "relecture-architecture.md",
        include_str!("../../../skills/relecture-architecture.md"),
    ),
    (
        "relecture-game-design.md",
        include_str!("../../../skills/relecture-game-design.md"),
    ),
    (
        "reponses-aux-agents.md",
        include_str!("../../../skills/reponses-aux-agents.md"),
    ),
    (
        "reprise-ticket-bloque.md",
        include_str!("../../../skills/reprise-ticket-bloque.md"),
    ),
    (
        "securite-gdscript.md",
        include_str!("../../../skills/securite-gdscript.md"),
    ),
    (
        "tests-avant-le-code.md",
        include_str!("../../../skills/tests-avant-le-code.md"),
    ),
    ("tests-gut.md", include_str!("../../../skills/tests-gut.md")),
];

/// Étapes de travail des postes, telles que les nomme l'en-tête `etapes`.
pub const STEPS: &[(&str, &str)] = &[
    (
        "questions",
        "chef de projet : questions au chef d'orchestre",
    ),
    ("exigences", "chef de projet : écriture des exigences"),
    (
        "reecriture",
        "chef de projet : réécriture d'une exigence refusée",
    ),
    ("versions", "chef de projet : découpage en versions"),
    (
        "plan",
        "chef de projet : découpage d'un objectif sans cadrage",
    ),
    ("deblocage", "chef de projet : reprise d'un ticket bloqué"),
    (
        "reponses",
        "chef de projet : réponses aux questions des agents",
    ),
    (
        "architecture",
        "architecte : dossier d'architecture et prévision de déploiement",
    ),
    (
        "questions-architecture",
        "architecte : questions au chef d'orchestre avant le dossier",
    ),
    (
        "revue-architecture",
        "chef de projet : relecture du dossier d'architecture",
    ),
    (
        "game-design",
        "game designer : document de game design (jeu, équilibrage, ressenti)",
    ),
    (
        "questions-game-design",
        "game designer : questions au chef d'orchestre avant le document",
    ),
    (
        "revue-game-design",
        "chef de projet : relecture du document de game design",
    ),
    ("decoupage", "responsable dev : découpage en tâches"),
    ("code", "développeur"),
    ("relecture", "relecteur"),
    ("tests", "testeur dev : tests écrits avant le code"),
    ("plan-verification", "chef testeur : plan de vérification"),
    ("campagne", "testeur : inspection ou analyse"),
    ("smart", "responsable qualité : exigence SMART"),
    (
        "verifications",
        "responsable qualité : relecture des vérifications",
    ),
];

/// Fichier du dossier personnel qui coupe des compétences pour un poste :
/// une ligne « poste nom » par compétence coupée (« tous nom » pour tous les
/// postes).
pub const DISABLED_FILE: &str = "desactivees.txt";

/// Budget par défaut des compétences ajoutées à un prompt, en caractères
/// (environ 1 500 tokens).
pub const DEFAULT_SKILL_BUDGET: usize = 6_000;

/// Provenance d'une compétence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillOrigin {
    /// Fournie avec Orchestratix.
    BuiltIn,
    /// Écrite par le chef d'orchestre dans `~/.config/orchestratix/skills/`.
    User,
}

impl fmt::Display for SkillOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SkillOrigin::BuiltIn => "de base",
            SkillOrigin::User => "personnelle",
        })
    }
}

/// Une compétence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// Nom unique ; une compétence personnelle remplace celle de base du
    /// même nom.
    pub name: String,
    /// Résumé en une ligne.
    pub description: String,
    /// Postes concernés ; vide = tous les postes.
    pub roles: Vec<Role>,
    /// Type de projet exigé (`godot`), s'il y en a un.
    pub project: Option<String>,
    /// Mots dont l'un doit figurer dans le ticket ; vide = toujours.
    pub keywords: Vec<String>,
    /// Étapes où la compétence sert (voir [`STEPS`]) ; vide = toutes.
    pub steps: Vec<String>,
    /// `false` pour désactiver la compétence.
    pub enabled: bool,
    /// Consignes données au modèle.
    pub body: String,
    /// Provenance.
    pub origin: SkillOrigin,
}

/// Ce qui permet de choisir les compétences d'un appel au modèle.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillContext<'a> {
    /// Types du projet (voir [`project_kinds`]).
    pub project_kinds: &'a [&'a str],
    /// Texte de la tâche (titre, description, critères), pour les `mots`.
    pub text: &'a str,
    /// Étape de travail en cours (voir [`STEPS`]).
    pub step: &'a str,
}

/// Types d'un projet, d'après les chemins de ses fichiers.
pub fn project_kinds<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    if paths.into_iter().any(|p| p.ends_with("project.godot")) {
        kinds.push("godot");
    }
    kinds
}

impl Role {
    /// Identifiant du poste dans les fichiers de compétences.
    pub fn key(self) -> &'static str {
        match self {
            Role::ProjectManager => "chef-de-projet",
            Role::Architect => "architecte",
            Role::GameDesigner => "game-designer",
            Role::DevLead => "responsable-dev",
            Role::Developer => "developpeur",
            Role::Reviewer => "relecteur",
            Role::DevTester => "testeur-dev",
            Role::TestLead => "chef-testeur",
            Role::Tester => "testeur",
            Role::QualityManager => "responsable-qualite",
            Role::ReleaseManager => "responsable-release",
        }
    }

    /// Poste d'après son identifiant.
    pub fn from_key(key: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.key() == key)
    }
}

impl Skill {
    /// Lit une compétence ; `file_name` sert de nom par défaut.
    pub fn parse(file_name: &str, text: &str, origin: SkillOrigin) -> Result<Skill, String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let rest = text
            .strip_prefix("---")
            .ok_or("l'en-tête doit commencer par une ligne « --- »")?;
        let end = rest
            .find("\n---")
            .ok_or("l'en-tête doit se terminer par une ligne « --- »")?;
        let (header, body) = (&rest[..end], &rest[end + 4..]);
        let body = body.split_once('\n').map_or("", |(_, b)| b).trim();

        let mut skill = Skill {
            name: file_name.trim_end_matches(".md").to_owned(),
            description: String::new(),
            roles: Vec::new(),
            project: None,
            keywords: Vec::new(),
            steps: Vec::new(),
            enabled: true,
            body: body.to_owned(),
            origin,
        };
        for line in header.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| format!("ligne d'en-tête sans « : » : {line}"))?;
            let value = value.trim();
            let list = || {
                value
                    .split(',')
                    .map(|v| v.trim().to_lowercase())
                    .filter(|v| !v.is_empty())
            };
            match key.trim() {
                "nom" => skill.name = value.to_owned(),
                "description" => skill.description = value.to_owned(),
                "roles" => {
                    let mut roles = Vec::new();
                    for key in list() {
                        if key == "tous" {
                            roles.clear();
                            break;
                        }
                        roles.push(Role::from_key(&key).ok_or_else(|| {
                            let known: Vec<&str> = Role::ALL.iter().map(|r| r.key()).collect();
                            format!(
                                "poste inconnu « {key} » (postes : tous, {})",
                                known.join(", ")
                            )
                        })?);
                    }
                    skill.roles = roles;
                }
                "projet" => skill.project = Some(value.to_lowercase()).filter(|p| !p.is_empty()),
                "mots" => skill.keywords = list().collect(),
                "etapes" => {
                    skill.steps = list().collect();
                    if let Some(bad) = skill
                        .steps
                        .iter()
                        .find(|s| !STEPS.iter().any(|(k, _)| k == s))
                    {
                        let known: Vec<&str> = STEPS.iter().map(|(k, _)| *k).collect();
                        return Err(format!(
                            "étape inconnue « {bad} » (étapes : {})",
                            known.join(", ")
                        ));
                    }
                }
                "actif" => {
                    skill.enabled = match value.to_lowercase().as_str() {
                        "oui" | "true" => true,
                        "non" | "false" => false,
                        other => {
                            return Err(format!("actif vaut « oui » ou « non », pas « {other} »"));
                        }
                    }
                }
                other => return Err(format!("clé d'en-tête inconnue « {other} »")),
            }
        }
        if skill.name.is_empty() {
            return Err("nom vide".into());
        }
        if skill.enabled && skill.body.is_empty() {
            return Err("aucune consigne après l'en-tête".into());
        }
        Ok(skill)
    }

    /// Indique si la compétence sert à ce poste, dans ce contexte.
    pub fn applies(&self, role: Role, context: &SkillContext<'_>) -> bool {
        if !self.enabled || !(self.roles.is_empty() || self.roles.contains(&role)) {
            return false;
        }
        if let Some(p) = &self.project
            && !context.project_kinds.contains(&p.as_str())
        {
            return false;
        }
        if !self.steps.is_empty() && !self.steps.iter().any(|s| s == context.step) {
            return false;
        }
        if self.keywords.is_empty() {
            return true;
        }
        let text = context.text.to_lowercase();
        self.keywords.iter().any(|k| text.contains(k.as_str()))
    }
}

/// Compétences choisies pour un appel au modèle.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SkillSelection {
    /// Section à ajouter au prompt système (vide si aucune compétence).
    pub prompt: String,
    /// Noms des compétences retenues.
    pub used: Vec<String>,
    /// Noms des compétences écartées faute de budget.
    pub skipped: Vec<String>,
}

impl SkillSelection {
    /// Ajoute la section des compétences à un prompt système.
    pub fn apply(&self, system: String) -> String {
        if self.prompt.is_empty() {
            system
        } else {
            format!("{system}\n\n{}", self.prompt)
        }
    }
}

/// Ensemble des compétences connues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSet {
    skills: Vec<Skill>,
    /// Budget des compétences ajoutées à un prompt, en caractères.
    pub budget: usize,
    /// Compétences coupées : (poste, ou `None` pour tous, nom).
    disabled: HashSet<(Option<Role>, String)>,
    /// Dossier personnel relu avant chaque choix, pour qu'une équipe déjà
    /// lancée suive les changements faits depuis la fenêtre ou la CLI.
    user_dir: Option<PathBuf>,
}

impl Default for SkillSet {
    fn default() -> Self {
        Self::builtin()
    }
}

impl SkillSet {
    /// Ensemble vide.
    pub fn empty() -> Self {
        SkillSet {
            skills: Vec::new(),
            budget: DEFAULT_SKILL_BUDGET,
            disabled: HashSet::new(),
            user_dir: None,
        }
    }

    /// Compétences fournies avec Orchestratix.
    pub fn builtin() -> Self {
        let mut set = Self::empty();
        for (file, text) in BUILTIN {
            match Skill::parse(file, text, SkillOrigin::BuiltIn) {
                Ok(skill) => set.insert(skill),
                // Vérifié par les tests : ne peut arriver qu'en développement.
                Err(e) => debug_assert!(false, "compétence de base {file} invalide : {e}"),
            }
        }
        set
    }

    /// Ajoute une compétence ; elle remplace celle du même nom.
    pub fn insert(&mut self, skill: Skill) {
        self.skills.retain(|s| s.name != skill.name);
        self.skills.push(skill);
        self.skills.sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Toutes les compétences, désactivées comprises, par ordre de nom.
    pub fn all(&self) -> &[Skill] {
        &self.skills
    }

    /// Ajoute les compétences personnelles d'un dossier (`*.md`). Un dossier
    /// absent n'est pas une erreur ; un fichier invalide est ignoré et
    /// signalé dans la liste renvoyée.
    pub fn load_dir(&mut self, dir: &Path) -> Vec<String> {
        let mut problems = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return problems,
            Err(e) => {
                problems.push(format!("{} : {e}", dir.display()));
                return problems;
            }
        };
        let mut paths: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "md"))
            .collect();
        paths.sort();
        let disabled = dir.join(DISABLED_FILE);
        match std::fs::read_to_string(&disabled) {
            Ok(text) => {
                let (set, bad) = parse_disabled(&text);
                self.disabled = set;
                problems.extend(
                    bad.into_iter()
                        .map(|b| format!("{} : {b}", disabled.display())),
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => problems.push(format!("{} : {e}", disabled.display())),
        }
        for path in paths {
            let file = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|t| Skill::parse(&file, &t, SkillOrigin::User))
            {
                Ok(skill) => self.insert(skill),
                Err(e) => problems.push(format!("{} : {e}", path.display())),
            }
        }
        problems
    }

    /// Compétences prévues pour un poste, coupées comprises.
    pub fn for_role(&self, role: Role) -> impl Iterator<Item = &Skill> {
        self.skills
            .iter()
            .filter(move |s| s.roles.is_empty() || s.roles.contains(&role))
    }

    /// Indique si une compétence est active pour un poste (ni coupée dans
    /// son fichier, ni dans [`DISABLED_FILE`]).
    pub fn is_active(&self, role: Role, skill: &Skill) -> bool {
        skill.enabled
            && !self.disabled.contains(&(None, skill.name.clone()))
            && !self.disabled.contains(&(Some(role), skill.name.clone()))
    }

    /// Coupe ou rallume une compétence pour un poste (`None` : tous).
    pub fn set_disabled(&mut self, role: Option<Role>, name: &str, disabled: bool) {
        let key = (role, name.to_owned());
        if disabled {
            self.disabled.insert(key);
        } else {
            self.disabled.remove(&key);
        }
    }

    /// Compétences de base et celles du dossier personnel, relu à chaque
    /// choix (voir [`SkillSet::select`]). Renvoie aussi les fichiers ignorés.
    pub fn with_user_dir(dir: &Path) -> (SkillSet, Vec<String>) {
        let mut set = SkillSet::builtin();
        let problems = set.load_dir(dir);
        set.user_dir = Some(dir.to_path_buf());
        (set, problems)
    }

    /// L'ensemble à jour du dossier personnel, s'il y en a un.
    fn current(&self) -> Cow<'_, SkillSet> {
        match &self.user_dir {
            Some(dir) => {
                let mut fresh = SkillSet::builtin();
                fresh.budget = self.budget;
                // Les fichiers invalides ont été signalés au lancement.
                let _ = fresh.load_dir(dir);
                Cow::Owned(fresh)
            }
            None => Cow::Borrowed(self),
        }
    }

    /// Choisit les compétences d'un poste pour une tâche, dans la limite du
    /// budget, et prépare la section du prompt système.
    pub fn select(&self, role: Role, context: &SkillContext<'_>) -> SkillSelection {
        let current = self.current();
        let this = current.as_ref();
        let mut selection = SkillSelection::default();
        let mut sections = Vec::new();
        let mut size = 0;
        for skill in this
            .skills
            .iter()
            .filter(|s| s.applies(role, context) && this.is_active(role, s))
        {
            let section = format!("## {}\n\n{}\n", skill.name, skill.body);
            if size + section.len() > this.budget {
                selection.skipped.push(skill.name.clone());
                continue;
            }
            size += section.len();
            sections.push(section);
            selection.used.push(skill.name.clone());
        }
        if !sections.is_empty() {
            selection.prompt = format!(
                "# Compétences\n\nApplique ces consignes de ton métier.\n\n{}",
                sections.join("\n")
            );
        }
        selection
    }
}

/// Lit le fichier des compétences coupées. Renvoie les coupures et les
/// lignes invalides.
pub fn parse_disabled(text: &str) -> (HashSet<(Option<Role>, String)>, Vec<String>) {
    let (mut set, mut problems) = (HashSet::new(), Vec::new());
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (Some("tous"), Some(name), None) => {
                set.insert((None, name.to_owned()));
            }
            (Some(key), Some(name), None) => match Role::from_key(key) {
                Some(role) => {
                    set.insert((Some(role), name.to_owned()));
                }
                None => problems.push(format!("poste inconnu « {key} »")),
            },
            _ => problems.push(format!(
                "ligne invalide « {line} » (attendu : « poste nom »)"
            )),
        }
    }
    (set, problems)
}

/// Contenu du fichier des compétences coupées après avoir coupé ou rallumé
/// une compétence ; les commentaires et les autres lignes sont gardés.
pub fn edit_disabled(text: &str, role: Option<Role>, name: &str, disabled: bool) -> String {
    let key = role.map_or("tous", Role::key);
    let wanted = format!("{key} {name}");
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| l.split_whitespace().collect::<Vec<_>>().join(" ") != wanted)
        .map(str::to_owned)
        .collect();
    if lines.is_empty() {
        lines.push(
            "# Compétences coupées, une par ligne : « poste nom » (« tous nom » pour tous les postes)."
                .into(),
        );
    }
    if disabled {
        lines.push(wanted);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(text: &str) -> Skill {
        Skill::parse("essai.md", text, SkillOrigin::User).unwrap()
    }

    const GODOT: SkillContext<'static> = SkillContext {
        project_kinds: &["godot"],
        text: "Ajouter la raquette",
        step: "code",
    };

    #[test]
    fn parses_header_and_body() {
        let s = skill(
            "---\nnom: gd\ndescription: GDScript\nroles: developpeur, Relecteur\nprojet: Godot\nmots: Collision, rebond\n---\n\nUtilise @export.\n",
        );
        assert_eq!(s.name, "gd");
        assert_eq!(s.description, "GDScript");
        assert_eq!(s.roles, vec![Role::Developer, Role::Reviewer]);
        assert_eq!(s.project.as_deref(), Some("godot"));
        assert_eq!(s.keywords, vec!["collision", "rebond"]);
        assert!(s.enabled);
        assert_eq!(s.body, "Utilise @export.");
    }

    #[test]
    fn name_defaults_to_file_and_roles_to_all() {
        let s = skill("---\nroles: tous\n---\nConsigne");
        assert_eq!(s.name, "essai");
        assert!(s.roles.is_empty());
        assert!(s.applies(Role::ReleaseManager, &SkillContext::default()));
    }

    #[test]
    fn rejects_bad_files() {
        for (text, why) in [
            ("Pas d'en-tête", "commencer"),
            ("---\nnom: a\nConsigne", "terminer"),
            ("---\nroles: stagiaire\n---\nx", "stagiaire"),
            ("---\ncouleur: bleu\n---\nx", "couleur"),
            ("---\nnom: a\n---\n", "consigne"),
            ("---\nactif: peut-être\n---\nx", "actif"),
            ("---\netapes: sieste\n---\nx", "sieste"),
        ] {
            let err = Skill::parse("a.md", text, SkillOrigin::User).unwrap_err();
            assert!(err.contains(why), "{text:?} → {err}");
        }
        // Une compétence désactivée n'a pas besoin de consignes.
        assert!(!skill("---\nnom: a\nactif: non\n---\n").enabled);
    }

    #[test]
    fn applies_by_role_project_and_keywords() {
        let s = skill("---\nroles: developpeur\nprojet: godot\nmots: collision\n---\nx");
        let text = SkillContext {
            text: "Gérer la COLLISION avec la balle",
            ..GODOT
        };
        assert!(s.applies(Role::Developer, &text));
        assert!(!s.applies(Role::Reviewer, &text));
        assert!(!s.applies(Role::Developer, &GODOT), "mot absent");
        let other = SkillContext {
            project_kinds: &[],
            ..text
        };
        assert!(!s.applies(Role::Developer, &other), "pas un projet Godot");
    }

    #[test]
    fn applies_only_at_listed_steps() {
        let s = skill("---\nroles: chef-de-projet\netapes: exigences, reecriture\n---\nSMART");
        assert_eq!(s.steps, vec!["exigences", "reecriture"]);
        let at = |step| SkillContext {
            step,
            ..SkillContext::default()
        };
        assert!(s.applies(Role::ProjectManager, &at("exigences")));
        assert!(s.applies(Role::ProjectManager, &at("reecriture")));
        assert!(!s.applies(Role::ProjectManager, &at("questions")));
    }

    #[test]
    fn user_skill_replaces_or_disables_builtin() {
        let mut set = SkillSet::builtin();
        let count = set.all().len();
        let used = |set: &SkillSet| set.select(Role::Developer, &GODOT).used;
        assert_eq!(used(&set), vec!["developpement-tdd", "godot4-gdscript"]);
        set.insert(skill("---\nnom: godot4-gdscript\nactif: non\n---\n"));
        assert_eq!(used(&set), vec!["developpement-tdd"]);
        set.insert(skill(
            "---\nnom: godot4-gdscript\nroles: developpeur\n---\nMa version",
        ));
        assert_eq!(used(&set), vec!["developpement-tdd", "godot4-gdscript"]);
        assert!(
            set.select(Role::Developer, &GODOT)
                .prompt
                .contains("Ma version")
        );
        assert_eq!(set.all().len(), count);
    }

    #[test]
    fn every_role_with_a_model_has_builtin_skills() {
        let set = SkillSet::builtin();
        // Le responsable release ne fait appel à aucun modèle.
        for role in Role::ALL.into_iter().filter(|r| *r != Role::ReleaseManager) {
            assert!(
                set.all().iter().any(|s| s.roles.contains(&role)),
                "{role} sans compétence"
            );
        }
        // Chaque étape a au moins une compétence de base.
        for (step, _) in STEPS {
            assert!(
                set.all().iter().any(|s| s.steps.iter().any(|x| x == step)),
                "étape {step} sans compétence"
            );
        }
        // Le jeu de base tient dans le budget pour chaque poste et étape.
        for role in Role::ALL {
            for (step, _) in STEPS {
                let context = SkillContext { step, ..GODOT };
                assert!(
                    set.select(role, &context).skipped.is_empty(),
                    "{role} {step}"
                );
            }
        }
    }

    #[test]
    fn selection_respects_budget_and_builds_prompt() {
        let mut set = SkillSet::empty();
        set.insert(skill(&format!("---\nnom: a\n---\n{}", "a".repeat(50))));
        set.insert(skill(&format!("---\nnom: b\n---\n{}", "b".repeat(500))));
        set.insert(skill("---\nnom: c\n---\ncourt"));
        set.budget = 200;
        let sel = set.select(Role::Developer, &SkillContext::default());
        assert_eq!(sel.used, vec!["a", "c"]);
        assert_eq!(sel.skipped, vec!["b"]);
        assert!(sel.prompt.starts_with("# Compétences"));
        assert!(sel.prompt.contains("## a\n\naaaa"));
        assert_eq!(
            sel.apply("Tu es dev.".into()),
            format!("Tu es dev.\n\n{}", sel.prompt)
        );
        let none = SkillSet::empty().select(Role::Developer, &SkillContext::default());
        assert_eq!(none.apply("Tu es dev.".into()), "Tu es dev.");
    }

    #[test]
    fn disabled_file_round_trip() {
        let text = edit_disabled("", Some(Role::Reviewer), "grille-de-relecture", true);
        let text = edit_disabled(&text, None, "godot4-gdscript", true);
        assert!(text.starts_with('#'));
        assert!(text.ends_with("relecteur grille-de-relecture\ntous godot4-gdscript\n"));
        let (set, problems) = parse_disabled(&format!("{text}stagiaire x\nune ligne de trop\n"));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(set.contains(&(Some(Role::Reviewer), "grille-de-relecture".into())));
        assert!(set.contains(&(None, "godot4-gdscript".into())));
        // Rallumer enlève la ligne, et elle n'est jamais en double.
        let again = edit_disabled(&text, None, "godot4-gdscript", true);
        assert_eq!(again.matches("tous godot4-gdscript").count(), 1);
        let on = edit_disabled(&text, None, "godot4-gdscript", false);
        assert!(!on.contains("tous godot4"));
        assert!(on.contains("relecteur grille-de-relecture"));
    }

    #[test]
    fn disabled_for_one_role_only() {
        let mut set = SkillSet::builtin();
        let review = SkillContext {
            step: "relecture",
            ..GODOT
        };
        set.set_disabled(Some(Role::Reviewer), "godot4-gdscript", true);
        assert!(
            !set.select(Role::Reviewer, &review)
                .used
                .contains(&"godot4-gdscript".into())
        );
        assert!(
            set.select(Role::Developer, &GODOT)
                .used
                .contains(&"godot4-gdscript".into())
        );
        let godot = set
            .all()
            .iter()
            .find(|s| s.name == "godot4-gdscript")
            .unwrap();
        assert!(!set.is_active(Role::Reviewer, godot));
        assert!(set.is_active(Role::Developer, godot));
        set.set_disabled(None, "godot4-gdscript", true);
        assert!(
            !set.select(Role::Developer, &GODOT)
                .used
                .contains(&"godot4-gdscript".into())
        );
        assert_eq!(
            set.for_role(Role::ReleaseManager).count(),
            0,
            "aucune compétence de base pour le responsable release"
        );
    }

    #[test]
    fn loads_user_directory() {
        let dir = std::env::temp_dir().join(format!("orchestratix-skills-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bon.md"), "---\nroles: testeur\n---\nTeste bien").unwrap();
        std::fs::write(dir.join("faux.md"), "rien").unwrap();
        std::fs::write(dir.join("note.txt"), "ignoré").unwrap();
        std::fs::write(dir.join(DISABLED_FILE), "testeur bon\n").unwrap();
        let mut set = SkillSet::empty();
        let problems = set.load_dir(&dir);
        assert_eq!(set.all().len(), 1);
        assert_eq!(set.all()[0].name, "bon");
        assert_eq!(set.all()[0].origin, SkillOrigin::User);
        assert!(!set.is_active(Role::Tester, &set.all()[0]));
        // Une équipe lancée suit les changements du dossier personnel.
        let (live, _) = SkillSet::with_user_dir(&dir);
        let tester = SkillContext::default();
        assert!(live.select(Role::Tester, &tester).used.is_empty());
        std::fs::write(dir.join(DISABLED_FILE), "").unwrap();
        assert_eq!(live.select(Role::Tester, &tester).used, vec!["bon"]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("faux.md"));
        assert!(
            SkillSet::empty()
                .load_dir(Path::new("/nulle/part"))
                .is_empty()
        );
    }

    #[test]
    fn builtin_skills_are_valid_and_role_keys_round_trip() {
        for (file, text) in BUILTIN {
            Skill::parse(file, text, SkillOrigin::BuiltIn)
                .unwrap_or_else(|e| panic!("{file} : {e}"));
        }
        // Chaque fichier de skills/ est bien embarqué.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        let mut files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        let embedded: Vec<&str> = BUILTIN.iter().map(|(f, _)| *f).collect();
        assert_eq!(files, embedded);
        for role in Role::ALL {
            assert_eq!(Role::from_key(role.key()), Some(role));
        }
        assert_eq!(project_kinds(["src/a.gd", "project.godot"]), vec!["godot"]);
        assert!(project_kinds(["Cargo.toml"]).is_empty());
    }
}
