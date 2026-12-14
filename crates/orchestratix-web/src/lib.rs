//! Recherche web en lecture seule pour les agents.
//!
//! Deux outils que les modèles peuvent appeler pour se documenter :
//! - `recherche_web` interroge le SearXNG installé sur la machine
//!   (deploy/searxng), qui relaie la requête aux moteurs publics ;
//! - `lire_page` lit le texte d'une page web publique.
//!
//! Rien n'est jamais publié : seules des requêtes GET partent, et seule la
//! requête de recherche (ou l'adresse lue) sort de la machine. Les adresses
//! locales et privées (Forgejo, Ollama, la box…) sont refusées à la lecture,
//! pour qu'un agent ne puisse pas s'en servir pour fouiller le réseau.

mod text;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use orchestratix_core::{ToolCall, ToolSpec};
use serde::Deserialize;

pub use text::html_to_text;

/// Adresse par défaut du SearXNG local (deploy/searxng/compose.yml).
pub const DEFAULT_SEARXNG_URL: &str = "http://127.0.0.1:8888";

/// Erreur d'un outil web, rendue au modèle sous forme de texte.
#[derive(Debug, thiserror::Error)]
pub enum WebError {
    /// Réseau injoignable, délai dépassé…
    #[error("échec de la requête : {0}")]
    Http(#[from] reqwest::Error),
    /// Le serveur a répondu par une erreur.
    #[error("le serveur a répondu {0}")]
    Status(u16),
    /// Adresse refusée (locale, privée, autre protocole que HTTP(S)…).
    #[error("adresse refusée : {0}")]
    Refused(String),
    /// Contenu qui n'est pas du texte (PDF, image…).
    #[error("contenu non lisible : {0}")]
    NotText(String),
    /// Réponse de SearXNG illisible.
    #[error("réponse de SearXNG illisible : {0}")]
    Searx(String),
}

/// Outils web proposés aux modèles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    /// Recherche sur le web par SearXNG.
    Search,
    /// Lecture du texte d'une page.
    ReadPage,
}

impl Tool {
    /// Tous les outils web.
    pub const ALL: [Tool; 2] = [Tool::Search, Tool::ReadPage];

    /// Nom de l'outil pour le modèle, et dans les réglages.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Search => "recherche_web",
            Tool::ReadPage => "lire_page",
        }
    }

    /// Outil nommé `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }

    /// Description donnée au modèle.
    pub fn spec(self) -> ToolSpec {
        let (description, parameters) = match self {
            Tool::Search => (
                "Cherche sur le web pour te documenter (lecture seule) : renvoie des titres, adresses et extraits. Une requête courte et précise, en français ou en anglais.",
                r#"{"type":"object","properties":{"requete":{"type":"string","description":"Mots à chercher"}},"required":["requete"]}"#,
            ),
            Tool::ReadPage => (
                "Lit le texte d'une page web publique (lecture seule), par exemple un résultat de recherche_web.",
                r#"{"type":"object","properties":{"adresse":{"type":"string","description":"Adresse complète de la page (https://…)"}},"required":["adresse"]}"#,
            ),
        };
        ToolSpec {
            name: self.name().into(),
            description: description.into(),
            parameters: parameters.into(),
        }
    }
}

/// Un résultat de recherche.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SearchResult {
    /// Titre de la page.
    #[serde(default)]
    pub title: String,
    /// Adresse.
    pub url: String,
    /// Extrait.
    #[serde(default, rename = "content")]
    pub snippet: String,
}

/// Page lue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Adresse finale, redirections suivies.
    pub url: String,
    /// Titre de la page.
    pub title: Option<String>,
    /// Texte, coupé à la longueur demandée.
    pub text: String,
    /// Vrai si le texte a été coupé.
    pub truncated: bool,
}

/// Résultat d'un appel d'outil : ce que lit le modèle, et la note du
/// journal du ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Réponse rendue au modèle.
    pub for_model: String,
    /// Note pour le journal (une ligne).
    pub note: String,
}

/// Limites des outils.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Nombre maximal de résultats de recherche montrés au modèle.
    pub max_results: usize,
    /// Nombre maximal de caractères de page montrés au modèle.
    pub max_page_chars: usize,
    /// Taille maximale téléchargée, en octets.
    pub max_download: usize,
    /// Délai maximal d'une requête.
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_results: 8,
            max_page_chars: 8_000,
            max_download: 2 * 1024 * 1024,
            timeout: Duration::from_secs(20),
        }
    }
}

/// Nombre maximal de redirections suivies.
const MAX_REDIRECTS: usize = 5;

/// Client des outils web.
#[derive(Debug, Clone)]
pub struct WebClient {
    http: reqwest::Client,
    searx: String,
    limits: Limits,
    allow_private: bool,
}

impl WebClient {
    /// Client qui cherche avec le SearXNG de `searx_url`.
    pub fn new(searx_url: impl Into<String>) -> Self {
        Self::with_limits(searx_url, Limits::default())
    }

    /// Client avec d'autres limites.
    pub fn with_limits(searx_url: impl Into<String>, limits: Limits) -> Self {
        let http = reqwest::Client::builder()
            .timeout(limits.timeout)
            // Chaque redirection est vérifiée comme l'adresse de départ.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Mozilla/5.0 (compatible; Orchestratix; lecture seule)")
            .build()
            .unwrap_or_default();
        Self {
            http,
            searx: searx_url.into().trim_end_matches('/').to_owned(),
            limits,
            allow_private: false,
        }
    }

    /// Autorise la lecture d'adresses locales : pour les tests seulement.
    pub fn allowing_private_addresses(mut self) -> Self {
        self.allow_private = true;
        self
    }

    /// Cherche `query` sur le web.
    pub async fn search(&self, query: &str) -> Result<Vec<SearchResult>, WebError> {
        #[derive(Deserialize)]
        struct Response {
            #[serde(default)]
            results: Vec<SearchResult>,
        }
        let resp = self
            .http
            .get(format!("{}/search", self.searx))
            .query(&[("q", query), ("format", "json")])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(WebError::Status(resp.status().as_u16()));
        }
        let body: Response = serde_json::from_slice(&resp.bytes().await?)
            .map_err(|e| WebError::Searx(e.to_string()))?;
        let mut results: Vec<SearchResult> = Vec::new();
        for r in body.results {
            if !results.iter().any(|k| k.url == r.url) {
                results.push(r);
            }
        }
        results.truncate(self.limits.max_results);
        Ok(results)
    }

    /// Lit le texte de la page `url`.
    pub async fn read_page(&self, url: &str) -> Result<Page, WebError> {
        let mut url =
            reqwest::Url::parse(url.trim()).map_err(|e| WebError::Refused(e.to_string()))?;
        let mut redirects = 0;
        let mut resp = loop {
            self.check(&url).await?;
            let resp = self.http.get(url.clone()).send().await?;
            if resp.status().is_redirection() {
                redirects += 1;
                let next = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|l| l.to_str().ok())
                    .and_then(|l| url.join(l).ok());
                match next {
                    Some(next) if redirects <= MAX_REDIRECTS => {
                        url = next;
                        continue;
                    }
                    _ => return Err(WebError::Refused("trop de redirections".into())),
                }
            }
            break resp;
        };
        if !resp.status().is_success() {
            return Err(WebError::Status(resp.status().as_u16()));
        }
        let kind = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|c| c.to_str().ok())
            .unwrap_or("text/html")
            .to_ascii_lowercase();
        let html = kind.contains("html");
        if !html && !kind.starts_with("text/") {
            return Err(WebError::NotText(kind));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() >= self.limits.max_download {
                body.truncate(self.limits.max_download);
                break;
            }
        }
        let raw = String::from_utf8_lossy(&body);
        let (title, text) = if html {
            html_to_text(&raw)
        } else {
            (None, raw.into_owned())
        };
        let (text, truncated) = cut(&text, self.limits.max_page_chars);
        Ok(Page {
            url: url.to_string(),
            title,
            text,
            truncated,
        })
    }

    /// Refuse les protocoles autres que HTTP(S) et les adresses locales
    /// ou privées.
    async fn check(&self, url: &reqwest::Url) -> Result<(), WebError> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(WebError::Refused(format!(
                "protocole {} non autorisé",
                url.scheme()
            )));
        }
        let host = url
            .host_str()
            .ok_or_else(|| WebError::Refused("adresse sans hôte".into()))?;
        if self.allow_private {
            return Ok(());
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let addrs: Vec<IpAddr> = match host.parse::<IpAddr>() {
            Ok(ip) => vec![ip],
            Err(_) => tokio::net::lookup_host((host, port))
                .await
                .map_err(|e| WebError::Refused(format!("{host} introuvable ({e})")))?
                .map(|a| a.ip())
                .collect(),
        };
        if addrs.is_empty() || addrs.iter().any(|ip| !is_public(*ip)) {
            return Err(WebError::Refused(format!(
                "{host} est une adresse locale ou privée"
            )));
        }
        Ok(())
    }

    /// Exécute un appel d'outil du modèle. Ne renvoie jamais d'erreur :
    /// un échec est expliqué au modèle, qui peut essayer autrement.
    pub async fn run(&self, call: &ToolCall) -> Outcome {
        let args: serde_json::Value =
            serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);
        let arg = |key: &str| {
            args.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        match Tool::from_name(&call.name) {
            None => Outcome {
                for_model: format!(
                    "Outil inconnu : {}. Outils disponibles : recherche_web, lire_page.",
                    call.name
                ),
                note: format!("Outil inconnu demandé : {}", call.name),
            },
            Some(Tool::Search) => {
                let Some(query) = arg("requete") else {
                    return missing("recherche_web", "requete");
                };
                match self.search(&query).await {
                    Ok(results) => Outcome {
                        note: format!(
                            "Recherche web : « {query} » ({} résultat(s))",
                            results.len()
                        ),
                        for_model: format_results(&results),
                    },
                    Err(e) => failed(&format!("Recherche web « {query} »"), &e),
                }
            }
            Some(Tool::ReadPage) => {
                let Some(url) = arg("adresse") else {
                    return missing("lire_page", "adresse");
                };
                match self.read_page(&url).await {
                    Ok(page) => Outcome {
                        note: format!(
                            "Page lue : {} ({} caractères)",
                            page.url,
                            page.text.chars().count()
                        ),
                        for_model: format_page(&page),
                    },
                    Err(e) => failed(&format!("Lecture de {url}"), &e),
                }
            }
        }
    }
}

fn missing(tool: &str, arg: &str) -> Outcome {
    Outcome {
        for_model: format!("Argument « {arg} » manquant pour {tool}."),
        note: format!("Appel de {tool} sans « {arg} »"),
    }
}

fn failed(what: &str, e: &WebError) -> Outcome {
    tracing::info!("{what} : {e}");
    Outcome {
        for_model: format!("Échec : {e}. Essaie une autre requête ou une autre page."),
        note: format!("{what} : échec ({e})"),
    }
}

fn format_results(results: &[SearchResult]) -> String {
    if results.is_empty() {
        return "Aucun résultat. Essaie d'autres mots.".into();
    }
    let mut out = String::new();
    for (i, r) in results.iter().enumerate() {
        out.push_str(&format!(
            "{}. {}\n   {}\n   {}\n",
            i + 1,
            r.title.trim(),
            r.url,
            cut(r.snippet.trim(), 300).0
        ));
    }
    out
}

fn format_page(page: &Page) -> String {
    let mut out = format!("Page : {}\n", page.url);
    if let Some(t) = &page.title {
        out.push_str(&format!("Titre : {t}\n"));
    }
    out.push('\n');
    out.push_str(&page.text);
    if page.truncated {
        out.push_str("\n[… page coupée]");
    }
    out
}

/// Les `max` premiers caractères de `text`, et vrai s'il a été coupé.
fn cut(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((i, _)) => (text[..i].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// Vrai pour une adresse joignable sur Internet (ni locale, ni privée).
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(v6),
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        // Partage d'adresses des opérateurs (100.64.0.0/10), souvent un VPN.
        || (a == 100 && (64..128).contains(&b))
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Adresses uniques locales (fc00::/7) et de lien (fe80::/10).
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            name: name.into(),
            arguments: args.to_string(),
        }
    }

    #[tokio::test]
    async fn search_asks_searxng_in_json_and_formats_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "casse-briques bonus"))
            .and(query_param("format", "json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [
                    {"title": "Arkanoid", "url": "https://a.org/arkanoid", "content": "Bonus : capsules."},
                    {"title": "Doublon", "url": "https://a.org/arkanoid", "content": ""},
                    {"title": "Breakout", "url": "https://b.org", "content": "Atari, 1976."}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let web = WebClient::new(server.uri());
        let out = web
            .run(&call(
                "recherche_web",
                json!({"requete": "casse-briques bonus"}),
            ))
            .await;
        assert_eq!(
            out.for_model,
            "1. Arkanoid\n   https://a.org/arkanoid\n   Bonus : capsules.\n2. Breakout\n   https://b.org\n   Atari, 1976.\n"
        );
        assert_eq!(
            out.note,
            "Recherche web : « casse-briques bonus » (2 résultat(s))"
        );
    }

    #[tokio::test]
    async fn page_is_read_as_text_and_cut() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ancienne"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", "/article"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/article"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "<html><title>Game feel</title><p>Le rebond doit être nerveux et précis.</p></html>",
                "text/html; charset=utf-8",
            ))
            .mount(&server)
            .await;
        let limits = Limits {
            max_page_chars: 19,
            ..Limits::default()
        };
        let web = WebClient::with_limits("http://127.0.0.1:1", limits).allowing_private_addresses();
        let out = web
            .run(&call(
                "lire_page",
                json!({"adresse": format!("{}/ancienne", server.uri())}),
            ))
            .await;
        assert_eq!(
            out.for_model,
            format!(
                "Page : {}/article\nTitre : Game feel\n\nLe rebond doit être\n[… page coupée]",
                server.uri()
            )
        );
        assert_eq!(
            out.note,
            format!("Page lue : {}/article (19 caractères)", server.uri())
        );
    }

    #[tokio::test]
    async fn local_and_private_addresses_are_refused() {
        let web = WebClient::new("http://127.0.0.1:1");
        for url in [
            "http://127.0.0.1:3000/api/v1/repos",
            "http://localhost:11434/api/tags",
            "http://192.168.1.1/",
            "http://10.8.0.1/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://100.64.0.1/",
            "file:///etc/passwd",
            "ftp://exemple.org/",
        ] {
            let err = web.read_page(url).await.unwrap_err();
            assert!(matches!(err, WebError::Refused(_)), "{url} : {err}");
        }
    }

    #[tokio::test]
    async fn binary_pages_and_bad_calls_are_explained_to_the_model() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("%PDF", "application/pdf"))
            .mount(&server)
            .await;
        let web = WebClient::new(server.uri()).allowing_private_addresses();
        let out = web
            .run(&call(
                "lire_page",
                json!({"adresse": format!("{}/doc.pdf", server.uri())}),
            ))
            .await;
        assert!(
            out.for_model.starts_with("Échec : contenu non lisible"),
            "{}",
            out.for_model
        );
        let out = web.run(&call("recherche_web", json!({}))).await;
        assert_eq!(
            out.for_model,
            "Argument « requete » manquant pour recherche_web."
        );
        let out = web.run(&call("effacer_disque", json!({}))).await;
        assert!(out.for_model.starts_with("Outil inconnu"));
    }

    #[test]
    fn public_addresses_are_allowed() {
        assert!(is_public("93.184.215.14".parse().unwrap()));
        assert!(is_public("2606:4700::1111".parse().unwrap()));
        assert!(!is_public("::ffff:192.168.0.2".parse().unwrap()));
    }

    #[test]
    fn tool_specs_have_valid_json_schemas() {
        for tool in Tool::ALL {
            let spec = tool.spec();
            let schema: serde_json::Value = serde_json::from_str(&spec.parameters).unwrap();
            assert_eq!(schema["type"], "object");
            assert_eq!(Tool::from_name(&spec.name), Some(tool));
        }
    }
}
