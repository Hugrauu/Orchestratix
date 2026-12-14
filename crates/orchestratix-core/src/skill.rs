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

use std::fmt;
use std::path::Path;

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
        "questions-au-directeur.md",
        include_str!("../../../skills/questions-au-directeur.md"),
    ),
    (
        "relecture-architecture.md",
        include_str!("../../../skills/relecture-architecture.md"),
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
    ("questions", "chef de projet : questions au directeur"),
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
        "architecture",
        "architecte : dossier d'architecture et prévision de déploiement",
    ),
    (
        "revue-architecture",
        "chef de projet : relecture du dossier d'architecture",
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

/// Budget par défaut des compétences ajoutées à un prompt, en caractères
/// (environ 1 500 tokens).
pub const DEFAULT_SKILL_BUDGET: usize = 6_000;

/// Provenance d'une compétence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillOrigin {
    /// Fournie avec Orchestratix.
    BuiltIn,
    /// Écrite par Hugo dans `~/.config/orchestratix/skills/`.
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

    /// Choisit les compétences d'un poste pour une tâche, dans la limite du
    /// budget, et prépare la section du prompt système.
    pub fn select(&self, role: Role, context: &SkillContext<'_>) -> SkillSelection {
        let mut selection = SkillSelection::default();
        let mut sections = Vec::new();
        let mut size = 0;
        for skill in self.skills.iter().filter(|s| s.applies(role, context)) {
            let section = format!("## {}\n\n{}\n", skill.name, skill.body);
            if size + section.len() > self.budget {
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
    fn loads_user_directory() {
        let dir = std::env::temp_dir().join(format!("orchestratix-skills-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bon.md"), "---\nroles: testeur\n---\nTeste bien").unwrap();
        std::fs::write(dir.join("faux.md"), "rien").unwrap();
        std::fs::write(dir.join("note.txt"), "ignoré").unwrap();
        let mut set = SkillSet::empty();
        let problems = set.load_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(set.all().len(), 1);
        assert_eq!(set.all()[0].name, "bon");
        assert_eq!(set.all()[0].origin, SkillOrigin::User);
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
