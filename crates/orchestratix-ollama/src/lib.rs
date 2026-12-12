//! Adaptateur Ollama.
//!
//! Utilise l'API native d'Ollama (`/api/chat`, `/api/tags`, `/api/ps`) plutôt
//! que son API compatible OpenAI, car elle seule permet de contrôler la durée
//! de maintien en mémoire d'un modèle (`keep_alive`) et de le décharger : le
//! planificateur GPU d'Orchestratix garde ainsi la main sur la VRAM.

use std::time::Duration;

use orchestratix_core::{ChatMessage, ChatRequest, ChatResponse, ChatRole, Engine};
use serde::{Deserialize, Serialize};

/// Adresse par défaut du serveur Ollama.
pub const DEFAULT_URL: &str = "http://127.0.0.1:11434";

/// Erreur renvoyée par l'adaptateur.
#[derive(Debug, thiserror::Error)]
pub enum OllamaError {
    /// Ollama est injoignable ou la réponse est illisible.
    #[error("échec de la requête vers Ollama : {0}")]
    Http(#[from] reqwest::Error),
    /// Ollama a répondu par une erreur (modèle inconnu, mémoire insuffisante…).
    #[error("Ollama a répondu {status} : {message}")]
    Api {
        /// Code HTTP.
        status: u16,
        /// Message d'erreur d'Ollama.
        message: String,
    },
    /// Le schéma JSON demandé n'est pas du JSON valide.
    #[error("schéma JSON invalide : {0}")]
    Schema(serde_json::Error),
}

/// Modèle installé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModel {
    /// Nom complet (`modele:etiquette`).
    pub name: String,
    /// Taille sur disque, en octets.
    pub size: u64,
    /// Nombre de paramètres annoncé (par exemple `7.6B`).
    pub parameter_size: String,
    /// Quantification (par exemple `Q4_K_M`).
    pub quantization: String,
}

/// Modèle chargé en mémoire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModel {
    /// Nom complet.
    pub name: String,
    /// Mémoire totale occupée, en octets.
    pub size: u64,
    /// Part de cette mémoire en VRAM, en octets.
    pub size_vram: u64,
}

/// Client d'un serveur Ollama.
#[derive(Debug, Clone)]
pub struct OllamaClient {
    http: reqwest::Client,
    base_url: String,
    keep_alive: String,
}

impl OllamaClient {
    /// Client vers `base_url` (par exemple [`DEFAULT_URL`]).
    ///
    /// Un modèle reste chargé 10 minutes après son dernier appel, sauf si le
    /// planificateur le décharge avant.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            keep_alive: "10m".to_owned(),
        }
    }

    /// Change la durée de maintien en mémoire après un appel (format Ollama : `30s`, `10m`, `1h`).
    pub fn with_keep_alive(mut self, keep_alive: impl Into<String>) -> Self {
        self.keep_alive = keep_alive.into();
        self
    }

    /// Modèles installés.
    pub async fn installed_models(&self) -> Result<Vec<InstalledModel>, OllamaError> {
        let list: wire::TagsResponse = self.get("/api/tags").await?;
        Ok(list
            .models
            .into_iter()
            .map(|m| InstalledModel {
                name: m.name,
                size: m.size,
                parameter_size: m.details.parameter_size,
                quantization: m.details.quantization_level,
            })
            .collect())
    }

    /// Modèles actuellement chargés en mémoire.
    pub async fn loaded_models(&self) -> Result<Vec<LoadedModel>, OllamaError> {
        let list: wire::PsResponse = self.get("/api/ps").await?;
        Ok(list
            .models
            .into_iter()
            .map(|m| LoadedModel {
                name: m.name,
                size: m.size,
                size_vram: m.size_vram,
            })
            .collect())
    }

    async fn get<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, OllamaError> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base_url))
            .send()
            .await?;
        Self::decode(resp).await
    }

    async fn post_chat(&self, body: &wire::ChatBody<'_>) -> Result<wire::ChatReply, OllamaError> {
        let resp = self
            .http
            .post(format!("{}/api/chat", self.base_url))
            .json(body)
            .send()
            .await?;
        Self::decode(resp).await
    }

    async fn decode<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, OllamaError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp.json().await?);
        }
        let text = resp.text().await.unwrap_or_default();
        let message = serde_json::from_str::<wire::ErrorBody>(&text)
            .map(|e| e.error)
            .unwrap_or(text);
        Err(OllamaError::Api {
            status: status.as_u16(),
            message,
        })
    }
}

impl Engine for OllamaClient {
    type Error = OllamaError;

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, OllamaError> {
        let body = wire::ChatBody {
            model: &request.model,
            messages: request.messages.iter().map(wire::Message::from).collect(),
            stream: false,
            keep_alive: wire::KeepAlive::Text(&self.keep_alive),
            options: (request.temperature.is_some() || request.context_tokens.is_some()).then_some(
                wire::Options {
                    temperature: request.temperature,
                    num_ctx: request.context_tokens,
                },
            ),
            format: request
                .json_schema
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(OllamaError::Schema)?,
        };
        let reply = self.post_chat(&body).await?;
        Ok(ChatResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                content: reply.message.content,
            },
            prompt_tokens: reply.prompt_eval_count,
            completion_tokens: reply.eval_count,
            duration: Duration::from_nanos(reply.total_duration),
        })
    }

    async fn unload(&self, model: &str) -> Result<(), OllamaError> {
        // Selon la doc d'Ollama : une conversation vide avec keep_alive à 0
        // décharge le modèle.
        let body = wire::ChatBody {
            model,
            messages: Vec::new(),
            stream: false,
            keep_alive: wire::KeepAlive::Seconds(0),
            options: None,
            format: None,
        };
        self.post_chat(&body).await.map(|_| ())
    }
}

/// Formats JSON échangés avec Ollama.
mod wire {
    use super::*;

    #[derive(Serialize)]
    pub struct ChatBody<'a> {
        pub model: &'a str,
        pub messages: Vec<Message<'a>>,
        pub stream: bool,
        pub keep_alive: KeepAlive<'a>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub options: Option<Options>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub format: Option<serde_json::Value>,
    }

    #[derive(Serialize)]
    #[serde(untagged)]
    pub enum KeepAlive<'a> {
        Text(&'a str),
        Seconds(u32),
    }

    #[derive(Serialize)]
    pub struct Options {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub temperature: Option<f32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub num_ctx: Option<u32>,
    }

    #[derive(Serialize)]
    pub struct Message<'a> {
        pub role: &'static str,
        pub content: &'a str,
    }

    impl<'a> From<&'a ChatMessage> for Message<'a> {
        fn from(m: &'a ChatMessage) -> Self {
            let role = match m.role {
                ChatRole::System => "system",
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
            };
            Self {
                role,
                content: &m.content,
            }
        }
    }

    #[derive(Deserialize)]
    pub struct ChatReply {
        pub message: ReplyMessage,
        #[serde(default)]
        pub prompt_eval_count: u32,
        #[serde(default)]
        pub eval_count: u32,
        #[serde(default)]
        pub total_duration: u64,
    }

    #[derive(Deserialize)]
    pub struct ReplyMessage {
        #[serde(default)]
        pub content: String,
    }

    #[derive(Deserialize)]
    pub struct ErrorBody {
        pub error: String,
    }

    #[derive(Deserialize)]
    pub struct TagsResponse {
        #[serde(default)]
        pub models: Vec<Tag>,
    }

    #[derive(Deserialize)]
    pub struct Tag {
        pub name: String,
        #[serde(default)]
        pub size: u64,
        #[serde(default)]
        pub details: Details,
    }

    #[derive(Deserialize, Default)]
    pub struct Details {
        #[serde(default)]
        pub parameter_size: String,
        #[serde(default)]
        pub quantization_level: String,
    }

    #[derive(Deserialize)]
    pub struct PsResponse {
        #[serde(default)]
        pub models: Vec<Running>,
    }

    #[derive(Deserialize)]
    pub struct Running {
        pub name: String,
        #[serde(default)]
        pub size: u64,
        #[serde(default)]
        pub size_vram: u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn chat_sends_native_request_and_reads_usage() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_json(json!({
                "model": "qwen2.5-coder:7b",
                "messages": [
                    {"role": "system", "content": "Tu es développeur."},
                    {"role": "user", "content": "Bonjour"}
                ],
                "stream": false,
                "keep_alive": "10m",
                "options": {"temperature": 0.5, "num_ctx": 8192},
                "format": {"type": "object"}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "model": "qwen2.5-coder:7b",
                "message": {"role": "assistant", "content": "Salut !"},
                "done": true,
                "total_duration": 1_500_000_000u64,
                "prompt_eval_count": 12,
                "eval_count": 3
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = OllamaClient::new(server.uri());
        let mut req = ChatRequest::new(
            "qwen2.5-coder:7b",
            vec![
                ChatMessage::system("Tu es développeur."),
                ChatMessage::user("Bonjour"),
            ],
        );
        req.temperature = Some(0.5);
        req.context_tokens = Some(8192);
        req.json_schema = Some(r#"{"type": "object"}"#.into());
        let resp = client.chat(&req).await.unwrap();

        assert_eq!(resp.message, ChatMessage::assistant("Salut !"));
        assert_eq!(resp.prompt_tokens, 12);
        assert_eq!(resp.completion_tokens, 3);
        assert_eq!(resp.duration, Duration::from_millis(1500));
    }

    #[tokio::test]
    async fn unload_sends_empty_chat_with_zero_keep_alive() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_json(json!({
                "model": "llama3.2",
                "messages": [],
                "stream": false,
                "keep_alive": 0
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "model": "llama3.2",
                "message": {"role": "assistant", "content": ""},
                "done_reason": "unload",
                "done": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        OllamaClient::new(server.uri())
            .unload("llama3.2")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn api_error_message_is_surfaced() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_json(json!({"error": "model \"inconnu\" not found"})),
            )
            .mount(&server)
            .await;

        let err = OllamaClient::new(server.uri())
            .chat(&ChatRequest::new("inconnu", vec![ChatMessage::user("?")]))
            .await
            .unwrap_err();
        match err {
            OllamaError::Api { status, message } => {
                assert_eq!(status, 404);
                assert_eq!(message, "model \"inconnu\" not found");
            }
            other => panic!("erreur inattendue : {other}"),
        }
    }

    #[tokio::test]
    async fn lists_installed_and_loaded_models() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{
                    "name": "qwen2.5-coder:7b",
                    "size": 4683075271u64,
                    "details": {"parameter_size": "7.6B", "quantization_level": "Q4_K_M"}
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/ps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{"name": "qwen2.5-coder:7b", "size": 5137025024u64, "size_vram": 5137025024u64}]
            })))
            .mount(&server)
            .await;

        let client = OllamaClient::new(format!("{}/", server.uri()));
        let installed = client.installed_models().await.unwrap();
        assert_eq!(
            installed,
            vec![InstalledModel {
                name: "qwen2.5-coder:7b".into(),
                size: 4_683_075_271,
                parameter_size: "7.6B".into(),
                quantization: "Q4_K_M".into(),
            }]
        );
        let loaded = client.loaded_models().await.unwrap();
        assert_eq!(loaded[0].size_vram, 5_137_025_024);
    }
}
