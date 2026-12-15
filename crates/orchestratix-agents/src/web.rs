//! Recherche web en lecture seule, ouverte à tous les postes pour qu'ils se
//! documentent. Le chef d'orchestre peut couper un outil pour un poste (ou pour tous) dans
//! ~/.config/orchestratix/outils-desactives.txt, relu à chaque appel :
//! l'équipe lancée suit les changements.

use std::path::PathBuf;
use std::sync::Arc;

use orchestratix_core::{Role, ToolSpec, edit_disabled, parse_disabled};
use orchestratix_web::Tool;

pub use orchestratix_web::{DEFAULT_SEARXNG_URL, Outcome, Tool as WebTool, WebClient};

/// Fichier du dossier de réglages qui coupe des outils : une ligne
/// « poste outil » (« tous outil » pour tous les postes).
pub const TOOLS_DISABLED_FILE: &str = "outils-desactives.txt";

/// En-tête du fichier des outils coupés.
const HEADER: &str = "# Outils web coupés, un par ligne : « poste outil » (« tous outil » pour tous les postes). Outils : recherche_web, lire_page.";

/// Accès des agents au web : absent tant que SearXNG n'est pas configuré.
#[derive(Debug, Clone, Default)]
pub struct WebAccess {
    client: Option<Arc<WebClient>>,
    disabled_file: Option<PathBuf>,
}

/// Outils web d'un poste pour un appel au modèle.
#[derive(Clone, Copy)]
pub struct WebUse<'a> {
    pub(crate) client: &'a WebClient,
    pub(crate) role: Role,
    tools: [bool; 2],
}

impl WebUse<'_> {
    /// Outils proposés au modèle.
    pub(crate) fn specs(&self) -> Vec<ToolSpec> {
        Tool::ALL
            .into_iter()
            .zip(self.tools)
            .filter(|(_, on)| *on)
            .map(|(t, _)| t.spec())
            .collect()
    }

    /// Vrai si `name` est un outil proposé.
    pub(crate) fn offers(&self, name: &str) -> bool {
        Tool::ALL
            .into_iter()
            .zip(self.tools)
            .any(|(t, on)| on && t.name() == name)
    }
}

impl WebAccess {
    /// Web ouvert avec `client` ; `disabled_file` coupe des outils par poste.
    pub fn new(client: WebClient, disabled_file: Option<PathBuf>) -> Self {
        Self {
            client: Some(Arc::new(client)),
            disabled_file,
        }
    }

    /// Vrai si la recherche web est configurée.
    pub fn is_configured(&self) -> bool {
        self.client.is_some()
    }

    /// Outils web ouverts au poste `role`.
    pub fn tools_for(&self, role: Role) -> Vec<Tool> {
        if self.client.is_none() {
            return Vec::new();
        }
        let text = self
            .disabled_file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .unwrap_or_default();
        let (off, _) = parse_disabled(&text);
        Tool::ALL
            .into_iter()
            .filter(|t| {
                let name = t.name().to_owned();
                !off.contains(&(None, name.clone())) && !off.contains(&(Some(role), name))
            })
            .collect()
    }

    /// Outils web du poste `role` pour un appel au modèle ; `None` si le
    /// web n'est pas configuré ou entièrement coupé pour ce poste.
    pub fn for_role(&self, role: Role) -> Option<WebUse<'_>> {
        let client = self.client.as_deref()?;
        let open = self.tools_for(role);
        if open.is_empty() {
            return None;
        }
        Some(WebUse {
            client,
            role,
            tools: Tool::ALL.map(|t| open.contains(&t)),
        })
    }
}

/// Contenu du fichier des outils coupés après avoir coupé ou rouvert
/// `tool` pour `role` (`None` : tous les postes).
pub fn edit_tools_file(text: &str, role: Option<Role>, tool: Tool, disabled: bool) -> String {
    let text = if text.trim().is_empty() {
        format!("{HEADER}\n")
    } else {
        text.to_owned()
    };
    edit_disabled(&text, role, tool.name(), disabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_is_off_until_configured() {
        let web = WebAccess::default();
        assert!(web.for_role(Role::Developer).is_none());
        assert!(web.tools_for(Role::Developer).is_empty());
    }

    #[test]
    fn all_roles_get_both_tools_unless_cut() {
        let dir = std::env::temp_dir().join(format!("orchestratix-web-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(TOOLS_DISABLED_FILE);
        let _ = std::fs::remove_file(&file);
        let web = WebAccess::new(WebClient::new("http://127.0.0.1:1"), Some(file.clone()));
        for role in Role::ALL {
            assert_eq!(web.tools_for(role), Tool::ALL.to_vec(), "{role:?}");
        }

        let text = edit_tools_file("", Some(Role::Developer), Tool::ReadPage, true);
        let text = edit_tools_file(&text, None, Tool::Search, true);
        assert!(text.starts_with("# Outils web coupés"), "{text}");
        std::fs::write(&file, &text).unwrap();
        assert!(web.for_role(Role::Developer).is_none());
        assert_eq!(web.tools_for(Role::Tester), vec![Tool::ReadPage]);
        let tester = web.for_role(Role::Tester).unwrap();
        assert!(tester.offers("lire_page") && !tester.offers("recherche_web"));
        assert_eq!(tester.specs().len(), 1);

        let text = edit_tools_file(&text, None, Tool::Search, false);
        std::fs::write(&file, &text).unwrap();
        assert_eq!(web.tools_for(Role::Developer), vec![Tool::Search]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
