//! Réglages d'Orchestratix : le fichier `config.toml`.
//!
//! Tout ce qui peut changer d'une machine à l'autre (modèles, adresses,
//! versions de Godot et de GUT, attentes de la CI, limites de l'équipe) est
//! lu ici plutôt qu'écrit en dur. Le fichier vit dans
//! `~/.config/orchestratix/config.toml` (ou là où pointe
//! `ORCHESTRATIX_CONFIG`) ; une clé absente prend la valeur du fichier par
//! défaut, [`DEFAULTS`], qui est aussi celui que copie `installer.sh`.
//!
//! Les secrets (jetons) n'y sont pas : ils restent dans
//! `~/.config/orchestratix/env`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use toml_edit::{DocumentMut, Item, Table, Value};

/// Le fichier par défaut, commenté : valeurs et explication de chaque clé.
pub const DEFAULTS: &str = include_str!("../config.toml");

/// Variable d'environnement qui désigne un autre fichier de réglages.
pub const PATH_VARIABLE: &str = "ORCHESTRATIX_CONFIG";

/// Nom du fichier dans le dossier de configuration.
pub const FILE_NAME: &str = "config.toml";

/// Erreur de lecture ou d'écriture des réglages.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// Fichier illisible ou impossible à écrire.
    #[error("{path} : {source}")]
    Io {
        /// Le fichier.
        path: PathBuf,
        /// La cause.
        source: std::io::Error,
    },
    /// Fichier qui n'est pas du TOML valide.
    #[error("{path} n'est pas un fichier TOML valide : {message}")]
    Syntax {
        /// Le fichier.
        path: String,
        /// Ce qu'en dit l'analyseur.
        message: String,
    },
    /// Clé qui n'existe pas.
    #[error("réglage « {0} » inconnu (orchestratix config pour la liste)")]
    UnknownKey(String),
    /// Valeur du mauvais type.
    #[error("{key} : {expected} attendu, pas « {value} »")]
    BadValue {
        /// La clé.
        key: String,
        /// Le type attendu.
        expected: &'static str,
        /// La valeur refusée.
        value: String,
    },
    /// Aucun dossier de configuration (ni HOME ni XDG_CONFIG_HOME).
    #[error("dossier de configuration introuvable (HOME non défini)")]
    NoPath,
}

/// Résultat des opérations sur les réglages.
pub type Result<T> = std::result::Result<T, ConfigError>;

/// Dossier des réglages d'Orchestratix (`~/.config/orchestratix`).
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("orchestratix"))
}

/// Fichier des réglages : `ORCHESTRATIX_CONFIG`, sinon
/// `~/.config/orchestratix/config.toml`.
pub fn default_path() -> Option<PathBuf> {
    std::env::var_os(PATH_VARIABLE)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| config_dir().map(|d| d.join(FILE_NAME)))
}

/// Un rôle dont le modèle peut être choisi à part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelRole {
    /// Nom donné à `modele choisir --role` (et clé dans `[modeles]`).
    pub name: &'static str,
    /// Libellé affiché.
    pub label: &'static str,
    /// Rôle dont il prend le modèle quand il n'en a pas à lui.
    pub parent: Option<&'static str>,
}

/// Rôles et héritage des modèles. Le développeur est la racine : son
/// modèle est `modeles.defaut`.
pub const MODEL_ROLES: [ModelRole; 8] = [
    ModelRole {
        name: "developpeur",
        label: "Développeur",
        parent: None,
    },
    ModelRole {
        name: "relecteur",
        label: "Relecteur",
        parent: Some("developpeur"),
    },
    ModelRole {
        name: "testeur",
        label: "Testeur (et équipe test)",
        parent: Some("developpeur"),
    },
    ModelRole {
        name: "chef",
        label: "Chef de projet",
        parent: Some("developpeur"),
    },
    ModelRole {
        name: "architecte",
        label: "Architecte logiciel",
        parent: Some("chef"),
    },
    ModelRole {
        name: "game-designer",
        label: "Game designer",
        parent: Some("chef"),
    },
    ModelRole {
        name: "responsable-dev",
        label: "Responsable dev",
        parent: Some("chef"),
    },
    ModelRole {
        name: "qualite",
        label: "Responsable qualité",
        parent: Some("relecteur"),
    },
];

/// Clé du modèle d'un rôle.
fn role_key(name: &str) -> String {
    if name == "developpeur" {
        "modeles.defaut".into()
    } else {
        format!("modeles.{name}")
    }
}

fn find_role(name: &str) -> Result<&'static ModelRole> {
    MODEL_ROLES.iter().find(|r| r.name == name).ok_or_else(|| {
        let names: Vec<&str> = MODEL_ROLES.iter().map(|r| r.name).collect();
        ConfigError::BadValue {
            key: "rôle".into(),
            expected: "un rôle connu",
            value: format!("{name} (rôles : {})", names.join(", ")),
        }
    })
}

/// Modèle d'un rôle, tel que l'équipe le prendra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleModel {
    /// Le rôle.
    pub role: ModelRole,
    /// Le modèle, hérité ou non.
    pub model: String,
    /// Vrai si ce rôle a son propre modèle (hors développeur).
    pub own: bool,
}

/// Une ligne des réglages, pour l'affichage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Clé complète (`section.cle`).
    pub key: String,
    /// Valeur en vigueur.
    pub value: String,
    /// Valeur par défaut.
    pub default: String,
    /// Explication tirée des commentaires du fichier par défaut.
    pub help: String,
}

impl Entry {
    /// Vrai si la valeur diffère de celle par défaut.
    pub fn changed(&self) -> bool {
        self.value != self.default
    }
}

/// Les réglages lus.
#[derive(Debug, Clone)]
pub struct Config {
    path: Option<PathBuf>,
    /// Le fichier tel qu'écrit (commentaires compris).
    user: DocumentMut,
    defaults: DocumentMut,
}

fn defaults_document() -> DocumentMut {
    DEFAULTS
        .parse()
        .expect("le fichier config.toml par défaut est du TOML valide")
}

/// Sépare `section.cle`.
fn split(key: &str) -> Option<(&str, &str)> {
    key.split_once('.')
}

fn lookup<'d>(doc: &'d DocumentMut, key: &str) -> Option<&'d Value> {
    let (section, name) = split(key)?;
    doc.get(section)?.as_table()?.get(name)?.as_value()
}

/// Type d'une valeur, pour les messages.
fn kind(value: &Value) -> &'static str {
    match value {
        Value::Integer(_) => "un nombre entier positif",
        Value::Boolean(_) => "oui ou non",
        _ => "du texte",
    }
}

fn same_kind(a: &Value, b: &Value) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
        && !matches!(a, Value::Integer(i) if *i.value() < 0)
}

/// Valeur lisible (texte sans guillemets).
fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.value().clone(),
        Value::Integer(i) => i.value().to_string(),
        Value::Boolean(b) => if *b.value() { "oui" } else { "non" }.into(),
        other => other.to_string().trim().to_string(),
    }
}

/// Commentaire placé juste au-dessus d'une clé du fichier par défaut.
fn comment(table: &Table, name: &str) -> String {
    let Some(prefix) = table
        .key(name)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|p| p.as_str())
    else {
        return String::new();
    };
    // Seul le dernier bloc de commentaires compte (pas l'en-tête du fichier).
    let block = prefix.rsplit("\n\n").next().unwrap_or(prefix);
    block
        .lines()
        .filter_map(|l| l.trim().strip_prefix('#'))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Default for Config {
    fn default() -> Self {
        Self {
            path: None,
            user: defaults_document(),
            defaults: defaults_document(),
        }
    }
}

impl Config {
    /// Lit le fichier de [`default_path`] ; absent, les valeurs par défaut.
    pub fn load() -> Result<Self> {
        Self::load_from(&default_path().ok_or(ConfigError::NoPath)?)
    }

    /// Comme [`Config::load`], mais crée d'abord le fichier s'il manque,
    /// en reprenant les réglages de l'ancien fichier d'environnement : une
    /// installation mise à jour garde ainsi ses modèles. Si le fichier ne
    /// peut pas être écrit, les réglages sont lus quand même.
    pub fn load_or_create(legacy: &[(String, String)]) -> Result<Self> {
        let path = default_path().ok_or(ConfigError::NoPath)?;
        if !path.exists() {
            let _ = Self::create(&path, legacy);
        }
        Self::load_from(&path)
    }

    /// Lit un fichier de réglages ; absent, les valeurs par défaut.
    pub fn load_from(path: &Path) -> Result<Self> {
        let mut config = match std::fs::read_to_string(path) {
            Ok(text) => Self::parse_named(&text, &path.display().to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.into(),
                    source,
                });
            }
        };
        config.path = Some(path.into());
        Ok(config)
    }

    /// Lit des réglages écrits en TOML.
    pub fn parse(text: &str) -> Result<Self> {
        Self::parse_named(text, "config.toml")
    }

    fn parse_named(text: &str, name: &str) -> Result<Self> {
        let user: DocumentMut =
            text.parse()
                .map_err(|e: toml_edit::TomlError| ConfigError::Syntax {
                    path: name.into(),
                    message: e.message().to_string(),
                })?;
        let config = Self {
            path: None,
            user,
            defaults: defaults_document(),
        };
        // Une valeur du mauvais type est signalée tout de suite, plutôt que
        // remplacée en silence par la valeur par défaut.
        for entry in config.keys() {
            if let (Some(mine), Some(default)) = (
                lookup(&config.user, &entry),
                lookup(&config.defaults, &entry),
            ) && !same_kind(mine, default)
            {
                return Err(ConfigError::BadValue {
                    expected: kind(default),
                    value: display(mine),
                    key: entry,
                });
            }
        }
        Ok(config)
    }

    /// Le fichier lu (ou à écrire).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Toutes les clés connues, dans l'ordre du fichier par défaut.
    pub fn keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (section, item) in self.defaults.iter() {
            if let Some(table) = item.as_table() {
                for (name, _) in table.iter() {
                    keys.push(format!("{section}.{name}"));
                }
            }
        }
        keys
    }

    /// Clés du fichier qu'Orchestratix ne connaît pas (faute de frappe,
    /// réglage retiré).
    pub fn unknown_keys(&self) -> Vec<String> {
        let known = self.keys();
        let mut unknown = Vec::new();
        for (section, item) in self.user.iter() {
            match item.as_table() {
                Some(table) => {
                    for (name, _) in table.iter() {
                        let key = format!("{section}.{name}");
                        if !known.contains(&key) {
                            unknown.push(key);
                        }
                    }
                }
                None => unknown.push(section.to_string()),
            }
        }
        unknown
    }

    /// Les réglages, avec leur valeur par défaut et leur explication.
    pub fn entries(&self) -> Vec<Entry> {
        self.keys()
            .into_iter()
            .map(|key| {
                let (section, name) = split(&key).unwrap_or_default();
                let help = self
                    .defaults
                    .get(section)
                    .and_then(Item::as_table)
                    .map(|t| comment(t, name))
                    .unwrap_or_default();
                Entry {
                    value: self.value(&key).map(display).unwrap_or_default(),
                    default: lookup(&self.defaults, &key)
                        .map(display)
                        .unwrap_or_default(),
                    help,
                    key,
                }
            })
            .collect()
    }

    fn value(&self, key: &str) -> Option<&Value> {
        lookup(&self.user, key).or_else(|| lookup(&self.defaults, key))
    }

    /// Valeur texte d'une clé (vide si elle n'existe pas).
    pub fn text(&self, key: &str) -> String {
        match self.value(key) {
            Some(Value::String(s)) => s.value().trim().to_string(),
            _ => String::new(),
        }
    }

    /// Valeur entière d'une clé (0 si elle n'existe pas).
    pub fn number(&self, key: &str) -> u64 {
        match self.value(key) {
            Some(Value::Integer(i)) => u64::try_from(*i.value()).unwrap_or(0),
            _ => 0,
        }
    }

    /// Valeur oui/non d'une clé (non si elle n'existe pas).
    pub fn flag(&self, key: &str) -> bool {
        matches!(self.value(key), Some(Value::Boolean(b)) if *b.value())
    }

    /// Change une valeur (en mémoire ; [`Config::save`] l'écrit). La
    /// valeur est lue selon le type de la clé : nombre, oui/non ou texte.
    pub fn set(&mut self, key: &str, raw: &str) -> Result<()> {
        let default = lookup(&self.defaults, key)
            .ok_or_else(|| ConfigError::UnknownKey(key.into()))?
            .clone();
        let raw = raw.trim();
        let bad = || ConfigError::BadValue {
            key: key.into(),
            expected: kind(&default),
            value: raw.into(),
        };
        let value: Value = match default {
            Value::Integer(_) => raw
                .replace(['_', ' '], "")
                .parse::<u32>()
                .map(i64::from)
                .map_err(|_| bad())?
                .into(),
            Value::Boolean(_) => match raw.to_lowercase().as_str() {
                "oui" | "true" | "1" | "vrai" => true.into(),
                "non" | "false" | "0" | "faux" => false.into(),
                _ => return Err(bad()),
            },
            _ => raw.into(),
        };
        let (section, name) = split(key).ok_or_else(|| ConfigError::UnknownKey(key.into()))?;
        let table = self
            .user
            .entry(section)
            .or_insert_with(toml_edit::table)
            .as_table_mut()
            .ok_or_else(|| ConfigError::UnknownKey(key.into()))?;
        match table.get_mut(name).and_then(Item::as_value_mut) {
            // Garde la mise en forme (et le commentaire en fin de ligne).
            Some(old) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            None => {
                table.insert(name, Item::Value(value));
            }
        }
        Ok(())
    }

    /// Remet la valeur par défaut d'une clé.
    pub fn reset(&mut self, key: &str) -> Result<()> {
        let default = lookup(&self.defaults, key)
            .map(display)
            .ok_or_else(|| ConfigError::UnknownKey(key.into()))?;
        let raw = match lookup(&self.defaults, key) {
            Some(Value::Boolean(b)) => b.value().to_string(),
            _ => default,
        };
        self.set(key, &raw)
    }

    /// Le fichier tel qu'il sera écrit.
    pub fn to_text(&self) -> String {
        self.user.to_string()
    }

    /// Écrit le fichier (en entier, d'un coup : jamais à moitié écrit).
    pub fn save(&self) -> Result<()> {
        let path = self.path.as_deref().ok_or(ConfigError::NoPath)?;
        let io = |source| ConfigError::Io {
            path: path.into(),
            source,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_text()).map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)
    }

    /// Crée le fichier s'il n'existe pas encore, en reprenant les réglages
    /// de l'ancien fichier d'environnement (`ORCHESTRATIX_MODELE`…).
    /// Renvoie les clés reprises, ou `None` si le fichier existait déjà.
    pub fn create(path: &Path, legacy: &[(String, String)]) -> Result<Option<Vec<String>>> {
        if path.exists() {
            return Ok(None);
        }
        let mut config = Self {
            path: Some(path.into()),
            ..Self::default()
        };
        let imported = config.import_legacy(legacy);
        config.save()?;
        Ok(Some(imported))
    }

    /// Reprend les réglages des anciennes variables d'environnement.
    fn import_legacy(&mut self, legacy: &[(String, String)]) -> Vec<String> {
        let mut imported = Vec::new();
        for (variable, value) in legacy {
            let value = value.trim();
            let key = match variable.as_str() {
                "ORCHESTRATIX_MODELE" => "modeles.defaut".to_string(),
                "ORCHESTRATIX_REFLEXION" => "modeles.reflexion".into(),
                "ORCHESTRATIX_OLLAMA_URL" => "ollama.url".into(),
                "ORCHESTRATIX_FORGEJO_URL" => "forgejo.url".into(),
                "ORCHESTRATIX_WEB_ADRESSE" => "page_web.adresse".into(),
                "ORCHESTRATIX_RECHERCHE_WEB" => {
                    let on = !value.is_empty() && !value.eq_ignore_ascii_case("non");
                    if on && self.set("recherche_web.url", value).is_ok() {
                        imported.push("recherche_web.url".into());
                    }
                    if self.set("recherche_web.active", &on.to_string()).is_ok() {
                        imported.push("recherche_web.active".into());
                    }
                    continue;
                }
                other => match other.strip_prefix("ORCHESTRATIX_MODELE_") {
                    Some(role) => format!("modeles.{}", role.to_lowercase().replace('_', "-")),
                    None => continue,
                },
            };
            if !value.is_empty() && self.set(&key, value).is_ok() && !imported.contains(&key) {
                imported.push(key);
            }
        }
        imported
    }

    // ------------------------------------------------------------ Modèles

    /// Modèle d'un rôle (`developpeur`, `relecteur`…), hérité au besoin.
    /// Rôle inconnu : le modèle par défaut.
    pub fn model(&self, role: &str) -> String {
        let mut name = role;
        loop {
            let own = self.text(&role_key(name));
            if !own.is_empty() {
                return own;
            }
            match MODEL_ROLES
                .iter()
                .find(|r| r.name == name)
                .and_then(|r| r.parent)
            {
                Some(parent) => name = parent,
                None if name != "developpeur" => name = "developpeur",
                None => return own,
            }
        }
    }

    /// Modèle de chaque rôle au prochain lancement de l'équipe.
    pub fn role_models(&self) -> Vec<RoleModel> {
        MODEL_ROLES
            .iter()
            .map(|role| RoleModel {
                role: *role,
                model: self.model(role.name),
                own: role.parent.is_some() && !self.text(&role_key(role.name)).is_empty(),
            })
            .collect()
    }

    /// Choix d'un modèle : pour tous les rôles (`role` absent : les choix
    /// par rôle sont effacés), pour un rôle, ou retour d'un rôle au modèle
    /// dont il hérite (`model` absent).
    pub fn choose_model(&mut self, model: Option<&str>, role: Option<&str>) -> Result<()> {
        match role {
            None => {
                let model = model.ok_or(ConfigError::BadValue {
                    key: "modeles.defaut".into(),
                    expected: "un modèle",
                    value: String::new(),
                })?;
                self.set("modeles.defaut", model)?;
                for r in MODEL_ROLES.iter().filter(|r| r.parent.is_some()) {
                    self.set(&role_key(r.name), "")?;
                }
                Ok(())
            }
            Some(role) => {
                let role = find_role(role)?;
                match (model, role.parent) {
                    (Some(m), _) => self.set(&role_key(role.name), m),
                    (None, None) => Err(ConfigError::BadValue {
                        key: "modeles.defaut".into(),
                        expected: "un modèle (le développeur n'hérite d'aucun rôle)",
                        value: String::new(),
                    }),
                    (None, Some(_)) => self.set(&role_key(role.name), ""),
                }
            }
        }
    }

    /// Remplace le modèle par défaut pour cette exécution seulement
    /// (`--modele`), sans toucher aux modèles choisis par rôle.
    pub fn override_main_model(&mut self, model: &str) {
        let _ = self.set("modeles.defaut", model);
    }

    /// Tokens de réflexion avant chaque réponse.
    pub fn thinking(&self) -> u32 {
        u32::try_from(self.number("modeles.reflexion")).unwrap_or(u32::MAX)
    }

    /// Fenêtre de contexte, en tokens.
    pub fn context_tokens(&self) -> u32 {
        u32::try_from(self.number("modeles.contexte")).unwrap_or(u32::MAX)
    }

    // ------------------------------------------------------------ Services

    /// Adresse d'Ollama.
    pub fn ollama_url(&self) -> String {
        self.text("ollama.url")
    }

    /// Adresse de Forgejo.
    pub fn forgejo_url(&self) -> String {
        self.text("forgejo.url")
    }

    /// Adresse du SearXNG des agents, si la recherche web est active.
    pub fn web_search_url(&self) -> Option<String> {
        let url = self.text("recherche_web.url");
        (self.flag("recherche_web.active") && !url.is_empty()).then_some(url)
    }

    /// Adresse d'écoute de la page web, si elle est servie.
    pub fn web_address(&self) -> Option<String> {
        let address = self.text("page_web.adresse");
        (!address.is_empty() && !address.eq_ignore_ascii_case("non")).then_some(address)
    }

    // ------------------------------------------------------------ Godot et CI

    /// Version de Godot (CI des projets, installation).
    pub fn godot_version(&self) -> String {
        self.text("godot.version")
    }

    /// Version de GUT, sans le « v » du tag.
    pub fn gut_version(&self) -> String {
        self.text("godot.gut").trim_start_matches('v').to_string()
    }

    /// Délai laissé à la CI pour démarrer.
    pub fn ci_start_timeout(&self) -> Duration {
        minutes(self.number("ci.demarrage_minutes"))
    }

    /// Attente maximale du résultat de la CI.
    pub fn ci_timeout(&self) -> Duration {
        minutes(self.number("ci.attente_minutes"))
    }

    /// Durée maximale d'une exécution des tests, en minutes.
    pub fn ci_run_minutes(&self) -> u64 {
        self.number("ci.duree_max_minutes").max(1)
    }

    // ------------------------------------------------------------ Équipe

    /// Roue libre : le chef de projet prend toutes les décisions.
    pub fn free_wheel(&self) -> bool {
        self.flag("equipe.roue_libre")
    }

    /// Actions au plus sur un ticket pendant une séance.
    pub fn actions_per_ticket(&self) -> usize {
        usize::try_from(self.number("equipe.actions_par_ticket"))
            .unwrap_or(usize::MAX)
            .max(1)
    }

    /// Questions de cadrage au plus pour un objectif ; `None` : sans limite.
    pub fn framing_questions(&self) -> Option<usize> {
        match self.number("equipe.questions_cadrage") {
            0 => None,
            n => Some(usize::try_from(n).unwrap_or(usize::MAX)),
        }
    }

    /// Échecs de suite avant d'arrêter l'équipe.
    pub fn failures_in_a_row(&self) -> usize {
        usize::try_from(self.number("equipe.echecs_de_suite"))
            .unwrap_or(usize::MAX)
            .max(1)
    }

    /// Les réglages en texte, pour `orchestratix config`.
    pub fn report(&self) -> String {
        let mut out = String::new();
        match self.path() {
            Some(p) if p.exists() => {
                let _ = writeln!(out, "Fichier : {}", p.display());
            }
            Some(p) => {
                let _ = writeln!(
                    out,
                    "Fichier : {} (absent : valeurs par défaut ; orchestratix config creer)",
                    p.display()
                );
            }
            None => {}
        }
        let mut section = String::new();
        for e in self.entries() {
            let (s, _) = split(&e.key).unwrap_or_default();
            if s != section {
                let _ = writeln!(out, "\n[{s}]");
                section = s.to_string();
            }
            let value = if e.value.is_empty() {
                "(vide)".to_string()
            } else {
                e.value.clone()
            };
            let mark = if e.changed() {
                format!(
                    "   (défaut : {})",
                    if e.default.is_empty() {
                        "vide"
                    } else {
                        &e.default
                    }
                )
            } else {
                String::new()
            };
            let _ = writeln!(out, "  {:<28} {value}{mark}", e.key);
        }
        let unknown = self.unknown_keys();
        if !unknown.is_empty() {
            let _ = writeln!(out, "\nClés inconnues, ignorées : {}", unknown.join(", "));
        }
        out
    }
}

fn minutes(n: u64) -> Duration {
    Duration::from_secs(n.saturating_mul(60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_come_from_the_shipped_file() {
        let c = Config::default();
        assert_eq!(c.ollama_url(), "http://127.0.0.1:11434");
        assert_eq!(c.forgejo_url(), "http://127.0.0.1:3000");
        assert_eq!(c.web_search_url(), None);
        assert_eq!(c.web_address().as_deref(), Some("127.0.0.1:7878"));
        assert_eq!(c.thinking(), 4096);
        assert_eq!(c.context_tokens(), 16_384);
        assert_eq!(c.godot_version(), "4.7.2");
        assert_eq!(c.gut_version(), "9.7.1");
        assert_eq!(c.ci_timeout(), Duration::from_secs(30 * 60));
        assert_eq!(c.actions_per_ticket(), 16);
        assert!(!c.free_wheel());
        assert_eq!(c.framing_questions(), Some(20));
        assert!(!c.model("developpeur").is_empty());
        // Chaque clé a son explication.
        for e in c.entries() {
            assert!(!e.help.is_empty(), "{} sans commentaire", e.key);
            assert!(!e.changed());
        }
    }

    #[test]
    fn missing_keys_take_the_default_and_wrong_types_are_refused() {
        let c = Config::parse("[modeles]\ndefaut = \"gemma4:26b\"\n").unwrap();
        assert_eq!(c.model("qualite"), "gemma4:26b");
        assert_eq!(c.thinking(), 4096);
        let err = Config::parse("[modeles]\nreflexion = \"beaucoup\"\n").unwrap_err();
        assert!(err.to_string().contains("modeles.reflexion"), "{err}");
        assert!(Config::parse("[modeles\n").is_err());
        let c = Config::parse("[modeles]\ndefaut = \"x\"\nstagiaire = \"y\"\n").unwrap();
        assert_eq!(c.unknown_keys(), ["modeles.stagiaire"]);
    }

    #[test]
    fn roles_inherit_their_model() {
        let mut c = Config::default();
        c.choose_model(Some("gpt-oss:20b"), None).unwrap();
        c.choose_model(Some("gemma4:26b"), Some("chef")).unwrap();
        c.choose_model(Some("qwen3-coder:30b"), Some("relecteur"))
            .unwrap();
        assert_eq!(c.model("developpeur"), "gpt-oss:20b");
        assert_eq!(c.model("architecte"), "gemma4:26b");
        assert_eq!(c.model("qualite"), "qwen3-coder:30b");
        assert_eq!(c.model("testeur"), "gpt-oss:20b");
        let roles = c.role_models();
        assert!(roles.iter().any(|r| r.role.name == "chef" && r.own));
        assert!(!roles[0].own);
        // Retour au modèle hérité, puis choix pour tous : les rôles sont effacés.
        c.choose_model(None, Some("chef")).unwrap();
        assert_eq!(c.model("architecte"), "gpt-oss:20b");
        c.choose_model(Some("gemma4:26b"), None).unwrap();
        assert_eq!(c.model("qualite"), "gemma4:26b");
        assert!(c.choose_model(None, Some("developpeur")).is_err());
        assert!(c.choose_model(Some("x"), Some("stagiaire")).is_err());
        // --modele : le modèle par défaut change, pas ceux choisis par rôle.
        c.choose_model(Some("gpt-oss:20b"), Some("relecteur"))
            .unwrap();
        c.override_main_model("autre:1b");
        assert_eq!(c.model("chef"), "autre:1b");
        assert_eq!(c.model("relecteur"), "gpt-oss:20b");
    }

    #[test]
    fn values_are_typed_and_comments_kept() {
        let mut c = Config::default();
        c.set("modeles.reflexion", "8 192").unwrap();
        c.set("recherche_web.active", "oui").unwrap();
        c.set("page_web.adresse", "10.66.0.1:7878").unwrap();
        assert_eq!(c.thinking(), 8192);
        assert_eq!(c.web_search_url().as_deref(), Some("http://127.0.0.1:8888"));
        assert!(c.set("modeles.reflexion", "-1").is_err());
        assert!(c.set("recherche_web.active", "peut-être").is_err());
        assert!(matches!(
            c.set("modeles.inconnu", "x"),
            Err(ConfigError::UnknownKey(_))
        ));
        let text = c.to_text();
        assert!(text.contains("reflexion = 8192"), "{text}");
        assert!(text.contains("# Tokens de réflexion avant chaque réponse"));
        assert!(text.contains("adresse = \"10.66.0.1:7878\""));
        let again = Config::parse(&text).unwrap();
        assert_eq!(again.thinking(), 8192);
        let changed: Vec<String> = again
            .entries()
            .into_iter()
            .filter(Entry::changed)
            .map(|e| e.key)
            .collect();
        assert_eq!(
            changed,
            [
                "modeles.reflexion",
                "recherche_web.active",
                "page_web.adresse"
            ]
        );
        c.reset("modeles.reflexion").unwrap();
        c.reset("recherche_web.active").unwrap();
        assert_eq!(c.thinking(), 4096);
        assert_eq!(c.web_search_url(), None);
        c.set("page_web.adresse", "non").unwrap();
        assert_eq!(c.web_address(), None);
    }

    #[test]
    fn creation_imports_the_old_environment_variables() {
        let dir = std::env::temp_dir().join(format!("orchestratix-config-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);
        let legacy: Vec<(String, String)> = [
            ("ORCHESTRATIX_MODELE", "gemma4:26b"),
            ("ORCHESTRATIX_MODELE_RELECTEUR", "gpt-oss:20b"),
            ("ORCHESTRATIX_MODELE_GAME_DESIGNER", "qwen3-coder:30b"),
            ("ORCHESTRATIX_REFLEXION", "0"),
            ("ORCHESTRATIX_RECHERCHE_WEB", "http://127.0.0.1:8888"),
            ("ORCHESTRATIX_WEB_ADRESSE", "10.66.0.1:7878"),
            ("ORCHESTRATIX_FORGEJO_TOKEN", "jeton-prive-42"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let imported = Config::create(&path, &legacy).unwrap().unwrap();
        assert_eq!(imported.len(), 7, "{imported:?}");
        let c = Config::load_from(&path).unwrap();
        assert_eq!(c.model("developpeur"), "gemma4:26b");
        assert_eq!(c.model("qualite"), "gpt-oss:20b");
        assert_eq!(c.model("game-designer"), "qwen3-coder:30b");
        assert_eq!(c.thinking(), 0);
        assert!(c.web_search_url().is_some());
        assert!(!c.to_text().contains("jeton-prive-42"));
        // Déjà là : rien n'est écrasé.
        assert!(Config::create(&path, &[]).unwrap().is_none());
        assert_eq!(Config::load_from(&path).unwrap().thinking(), 0);
        // Désactivée dans l'ancien fichier : reste coupée.
        let _ = std::fs::remove_file(&path);
        let off = vec![("ORCHESTRATIX_RECHERCHE_WEB".to_string(), "non".to_string())];
        Config::create(&path, &off).unwrap();
        assert_eq!(Config::load_from(&path).unwrap().web_search_url(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_shows_changed_values() {
        let mut c = Config::default();
        c.set("modeles.relecteur", "gpt-oss:20b").unwrap();
        let report = c.report();
        assert!(report.contains("[modeles]"));
        assert!(report.contains("modeles.relecteur"));
        assert!(report.contains("gpt-oss:20b   (défaut : vide)"), "{report}");
    }
}
