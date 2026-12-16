//! Adaptateur Ollama.
//!
//! Utilise l'API native d'Ollama (`/api/chat`, `/api/tags`, `/api/ps`) plutôt
//! que son API compatible OpenAI, car elle seule permet de contrôler la durée
//! de maintien en mémoire d'un modèle (`keep_alive`) et de le décharger : le
//! planificateur GPU d'Orchestratix garde ainsi la main sur la VRAM.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orchestratix_core::{
    ChatMessage, ChatRequest, ChatResponse, ChatRole, Engine, StopReason, ToolCall, ToolSpec,
};
use serde::{Deserialize, Serialize};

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
    /// Le modèle n'a plus rien envoyé pendant trop longtemps.
    #[error("le modèle {model} ne répond plus : {what}")]
    Timeout {
        /// Modèle appelé.
        model: String,
        /// Ce qui a dépassé le délai.
        what: String,
    },
    /// Flux de réponse illisible ou interrompu.
    #[error("réponse d'Ollama illisible : {0}")]
    Stream(String),
}

/// Délais d'un appel au modèle. Les réponses arrivent en flux : tant que le
/// modèle écrit, l'appel continue ; s'il se tait trop longtemps, il échoue au
/// lieu de bloquer l'équipe en silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Attente maximale du premier token (chargement du modèle et lecture du
    /// prompt compris, qui peuvent être longs sur processeur).
    pub first_token: Duration,
    /// Silence maximal entre deux morceaux de réponse.
    pub between_tokens: Duration,
    /// Intervalle entre deux messages de progression dans le journal.
    pub progress_every: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            first_token: Duration::from_secs(15 * 60),
            between_tokens: Duration::from_secs(2 * 60),
            progress_every: Duration::from_secs(20),
        }
    }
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
    /// Fenêtre de contexte du chargement, en tokens (0 si Ollama ne la
    /// donne pas).
    pub context_length: u64,
}

/// Client d'un serveur Ollama.
#[derive(Debug, Clone)]
pub struct OllamaClient {
    http: reqwest::Client,
    base_url: String,
    keep_alive: String,
    timeouts: Timeouts,
    thinking_budget: u32,
    /// Modèles qui ont refusé de réfléchir : on ne le leur redemande plus.
    no_thinking: Arc<Mutex<HashSet<String>>>,
}

impl OllamaClient {
    /// Client vers `base_url`.
    ///
    /// Un modèle reste chargé 10 minutes après son dernier appel, sauf si le
    /// planificateur le décharge avant.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            keep_alive: "10m".to_owned(),
            timeouts: Timeouts::default(),
            thinking_budget: 0,
            no_thinking: Arc::default(),
        }
    }

    /// Laisse les modèles qui savent le faire réfléchir avant de répondre,
    /// avec `budget` tokens de réflexion en plus de la réponse (0 : pas de
    /// réflexion). La réflexion rend les réponses plus sûres mais plus
    /// lentes ; un modèle qui ne réfléchit pas répond simplement sans.
    pub fn with_thinking(mut self, budget: u32) -> Self {
        self.thinking_budget = budget;
        self
    }

    /// Change les délais des appels au modèle.
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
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
                context_length: m.context_length,
            })
            .collect())
    }

    /// Version du serveur Ollama.
    pub async fn version(&self) -> Result<String, OllamaError> {
        let v: wire::VersionResponse = self.get("/api/version").await?;
        Ok(v.version)
    }

    async fn get<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, OllamaError> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base_url))
            .send()
            .await?;
        Self::decode(resp).await
    }

    async fn post_chat(
        &self,
        body: &wire::ChatBody<'_>,
    ) -> Result<serde::de::IgnoredAny, OllamaError> {
        let resp = self
            .http
            .post(format!("{}/api/chat", self.base_url))
            .json(body)
            .send()
            .await?;
        Self::decode(resp).await
    }

    /// Envoie une conversation en mode flux et assemble la réponse, en
    /// surveillant les délais et en notant la progression dans le journal.
    async fn stream_chat(
        &self,
        model: &str,
        body: &wire::ChatBody<'_>,
    ) -> Result<ChatResponse, OllamaError> {
        let t = self.timeouts;
        let started = Instant::now();
        let timeout = |what: String| OllamaError::Timeout {
            model: model.to_owned(),
            what,
        };
        let send = self
            .http
            .post(format!("{}/api/chat", self.base_url))
            .json(body)
            .send();
        let mut resp = tokio::time::timeout(t.first_token, send)
            .await
            .map_err(|_| timeout(format!("aucune réponse en {}", human(t.first_token))))??;
        if !resp.status().is_success() {
            return Self::decode::<wire::StreamPart>(resp)
                .await
                .and(Err(OllamaError::Stream("réponse vide".into())));
        }

        let mut buffer = Vec::new();
        let mut content = String::new();
        let mut tool_calls = Vec::new();
        let mut parts = 0u32;
        let mut thinking_parts = 0u32;
        let mut last_data = Instant::now();
        let mut last_progress = Instant::now();
        let mut checked_at = 0u32;
        let done = loop {
            let limit = if parts == 0 {
                t.first_token
            } else {
                t.between_tokens
            };
            let silent = last_data.elapsed();
            if silent >= limit {
                return Err(timeout(if parts == 0 {
                    format!("pas un mot en {}", human(limit))
                } else {
                    format!("silence de plus de {} après {parts} tokens", human(limit))
                }));
            }
            let wait = (limit - silent).min(t.progress_every);
            // Délai écoulé sans données : on boucle pour noter la progression.
            let mut ended = false;
            if let Ok(chunk) = tokio::time::timeout(wait, resp.chunk()).await {
                match chunk? {
                    Some(bytes) => buffer.extend_from_slice(&bytes),
                    // Fin du flux : la dernière ligne peut manquer de « \n ».
                    None => {
                        buffer.push(b'\n');
                        ended = true;
                    }
                }
                last_data = Instant::now();
            }
            let mut finished = None;
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let part: wire::StreamPart = serde_json::from_slice(&line)
                    .map_err(|e| OllamaError::Stream(e.to_string()))?;
                if let Some(error) = part.error {
                    return Err(OllamaError::Api {
                        status: 200,
                        message: error,
                    });
                }
                if let Some(m) = &part.message {
                    content.push_str(&m.content);
                    tool_calls.extend(m.tool_calls.iter().map(|c| ToolCall {
                        name: c.function.name.clone(),
                        arguments: c.function.arguments.to_string(),
                    }));
                    if !m.thinking.is_empty() {
                        thinking_parts += 1;
                    }
                }
                if part.done {
                    finished = Some(part);
                    break;
                }
                parts += 1;
            }
            if let Some(part) = finished {
                break part;
            }
            if parts >= checked_at + LOOP_CHECK_EVERY {
                checked_at = parts;
                if is_looping(&content) {
                    // Couper la connexion arrête la génération chez Ollama.
                    drop(resp);
                    tracing::warn!(
                        "{model} : la réponse tourne en boucle après {parts} tokens, coupée"
                    );
                    return Ok(ChatResponse {
                        message: ChatMessage {
                            role: ChatRole::Assistant,
                            content,
                            tool_calls,
                            tool_name: None,
                        },
                        prompt_tokens: 0,
                        completion_tokens: parts,
                        duration: started.elapsed(),
                        stop: StopReason::Repetition,
                    });
                }
            }
            if ended {
                return Err(OllamaError::Stream(format!(
                    "flux interrompu après {parts} tokens"
                )));
            }
            if last_progress.elapsed() >= t.progress_every {
                last_progress = Instant::now();
                let elapsed = started.elapsed();
                if parts == 0 {
                    tracing::info!(
                        "{model} : en attente du premier mot depuis {} (chargement du modèle et lecture du prompt)",
                        human(elapsed)
                    );
                } else {
                    tracing::info!(
                        "{model} : {parts} tokens écrits en {} ({:.1} tokens/s){}",
                        human(elapsed),
                        f64::from(parts) / elapsed.as_secs_f64().max(0.001),
                        if thinking_parts > 0 {
                            format!(", dont {thinking_parts} de réflexion")
                        } else {
                            String::new()
                        }
                    );
                }
            }
        };
        let stop = if done.done_reason.as_deref() == Some("length") {
            if content.trim().is_empty() && tool_calls.is_empty() && thinking_parts > 0 {
                tracing::warn!(
                    "{model} : coupé à la longueur maximale pendant la réflexion ({parts} tokens), aucune réponse écrite"
                );
                StopReason::Thinking
            } else {
                tracing::warn!("{model} : réponse coupée à la longueur maximale ({parts} tokens)");
                StopReason::Length
            }
        } else {
            StopReason::Done
        };
        Ok(ChatResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                content,
                tool_calls,
                tool_name: None,
            },
            prompt_tokens: done.prompt_eval_count,
            completion_tokens: done.eval_count,
            duration: Duration::from_nanos(done.total_duration),
            stop,
        })
    }

    /// Un appel à `/api/chat`, avec ou sans réflexion.
    async fn chat_with(
        &self,
        request: &ChatRequest,
        think: bool,
    ) -> Result<ChatResponse, OllamaError> {
        // La réflexion compte dans num_predict et occupe le contexte : on
        // lui ajoute son budget pour garder intact celui de la réponse. Un
        // nouvel essai après une réponse coupée multiplie les deux (`room`),
        // et la fenêtre de contexte grandit d'autant.
        let room = request.room.max(1);
        let thinking = if think {
            self.thinking_budget.saturating_mul(room)
        } else {
            0
        };
        let answer = request.max_tokens.map(|n| n.saturating_mul(room));
        let extra =
            thinking.saturating_add(answer.zip(request.max_tokens).map_or(0, |(a, n)| a - n));
        let has_options = request.temperature.is_some()
            || request.context_tokens.is_some()
            || request.max_tokens.is_some();
        let body = wire::ChatBody {
            model: &request.model,
            messages: request.messages.iter().map(wire::Message::from).collect(),
            stream: true,
            // Toujours explicite : un modèle qui réfléchit par défaut
            // (Qwen3.6…) dépenserait sinon en réflexion le budget de la
            // réponse. Ollama ignore `false` pour les autres modèles.
            think: Some(think),
            keep_alive: wire::KeepAlive::Text(&self.keep_alive),
            options: has_options.then_some(wire::Options {
                temperature: request.temperature,
                num_ctx: request.context_tokens.map(|n| n + extra),
                num_predict: answer.map(|n| n.saturating_add(thinking)),
            }),
            format: request
                .json_schema
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(OllamaError::Schema)?,
            tools: request
                .tools
                .iter()
                .map(wire::Tool::try_from)
                .collect::<Result<_, _>>()
                .map_err(OllamaError::Schema)?,
        };
        self.stream_chat(&request.model, &body).await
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

/// Nombre de tokens entre deux recherches de boucle dans la réponse.
const LOOP_CHECK_EVERY: u32 = 64;

/// Vrai si la fin du texte montre un modèle qui répète la même chose :
/// les 120 derniers octets reviennent au moins 6 fois dans les 4 000
/// derniers, ou les 400 derniers ne sont que des blancs.
fn is_looping(text: &str) -> bool {
    const TAIL: usize = 120;
    const WINDOW: usize = 4000;
    const BLANKS: usize = 400;
    let bytes = text.as_bytes();
    if bytes.len() >= BLANKS
        && bytes[bytes.len() - BLANKS..]
            .iter()
            .all(u8::is_ascii_whitespace)
    {
        return true;
    }
    if bytes.len() < TAIL * 6 {
        return false;
    }
    let window = &bytes[bytes.len().saturating_sub(WINDOW)..];
    let tail = &bytes[bytes.len() - TAIL..];
    let mut count = 0;
    let mut i = 0;
    while i + TAIL <= window.len() {
        if &window[i..i + TAIL] == tail {
            count += 1;
            if count >= 6 {
                return true;
            }
            i += TAIL;
        } else {
            i += 1;
        }
    }
    false
}

impl Engine for OllamaClient {
    type Error = OllamaError;

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, OllamaError> {
        let think = self.thinking_budget > 0
            && !self
                .no_thinking
                .lock()
                .is_ok_and(|m| m.contains(&request.model));
        match self.chat_with(request, think).await {
            Err(OllamaError::Api {
                status: 400,
                message,
            }) if think && message.contains("does not support thinking") => {
                tracing::info!("{} ne sait pas réfléchir : réponse directe", request.model);
                if let Ok(mut m) = self.no_thinking.lock() {
                    m.insert(request.model.clone());
                }
                self.chat_with(request, false).await
            }
            other => other,
        }
    }

    async fn unload(&self, model: &str) -> Result<(), OllamaError> {
        // Selon la doc d'Ollama : une conversation vide avec keep_alive à 0
        // décharge le modèle.
        let body = wire::ChatBody {
            model,
            messages: Vec::new(),
            stream: false,
            think: None,
            keep_alive: wire::KeepAlive::Seconds(0),
            options: None,
            format: None,
            tools: Vec::new(),
        };
        self.post_chat(&body).await.map(|_| ())
    }
}

/// Durée lisible : « 45 s », « 3 min 05 ».
fn human(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min {:02}", s / 60, s % 60)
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
        #[serde(skip_serializing_if = "Option::is_none")]
        pub think: Option<bool>,
        pub keep_alive: KeepAlive<'a>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub options: Option<Options>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub format: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub tools: Vec<Tool>,
    }

    /// Outil proposé au modèle.
    #[derive(Serialize)]
    pub struct Tool {
        #[serde(rename = "type")]
        pub kind: &'static str,
        pub function: Function,
    }

    #[derive(Serialize)]
    pub struct Function {
        pub name: String,
        pub description: String,
        pub parameters: serde_json::Value,
    }

    impl TryFrom<&ToolSpec> for Tool {
        type Error = serde_json::Error;
        fn try_from(t: &ToolSpec) -> Result<Self, Self::Error> {
            Ok(Self {
                kind: "function",
                function: Function {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    parameters: serde_json::from_str(&t.parameters)?,
                },
            })
        }
    }

    /// Appel d'outil, dans un sens ou dans l'autre.
    #[derive(Serialize, Deserialize)]
    pub struct Call {
        pub function: CallFunction,
    }

    #[derive(Serialize, Deserialize)]
    pub struct CallFunction {
        pub name: String,
        #[serde(default)]
        pub arguments: serde_json::Value,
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
        #[serde(skip_serializing_if = "Option::is_none")]
        pub num_predict: Option<u32>,
    }

    #[derive(Serialize)]
    pub struct Message<'a> {
        pub role: &'static str,
        pub content: &'a str,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub tool_calls: Vec<Call>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub tool_name: Option<&'a str>,
    }

    impl<'a> From<&'a ChatMessage> for Message<'a> {
        fn from(m: &'a ChatMessage) -> Self {
            let role = match m.role {
                ChatRole::System => "system",
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
                ChatRole::Tool => "tool",
            };
            Self {
                role,
                content: &m.content,
                tool_calls: m
                    .tool_calls
                    .iter()
                    .map(|c| Call {
                        function: CallFunction {
                            name: c.name.clone(),
                            // Les arguments viennent du modèle lui-même : un
                            // texte illisible redevient un objet vide.
                            arguments: serde_json::from_str(&c.arguments)
                                .unwrap_or_else(|_| serde_json::json!({})),
                        },
                    })
                    .collect(),
                tool_name: m.tool_name.as_deref(),
            }
        }
    }

    /// Un morceau de réponse en mode flux (une ligne JSON).
    #[derive(Deserialize)]
    pub struct StreamPart {
        #[serde(default)]
        pub message: Option<ReplyMessage>,
        #[serde(default)]
        pub done: bool,
        #[serde(default)]
        pub done_reason: Option<String>,
        #[serde(default)]
        pub error: Option<String>,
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
        #[serde(default)]
        pub thinking: String,
        #[serde(default)]
        pub tool_calls: Vec<Call>,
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
        #[serde(default)]
        pub context_length: u64,
    }

    #[derive(Deserialize)]
    pub struct VersionResponse {
        #[serde(default)]
        pub version: String,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Réponse en flux, une ligne JSON par morceau, comme Ollama.
    fn ndjson(parts: &[serde_json::Value]) -> String {
        let mut s: String = parts.iter().map(|p| format!("{p}\n")).collect();
        // La dernière ligne peut arriver sans retour à la ligne.
        s.pop();
        s
    }

    #[tokio::test]
    async fn chat_streams_native_request_and_reads_usage() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_json(json!({
                "model": "qwen2.5-coder:7b",
                "messages": [
                    {"role": "system", "content": "Tu es développeur."},
                    {"role": "user", "content": "Bonjour"}
                ],
                "stream": true,
                "think": false,
                "keep_alive": "10m",
                "options": {"temperature": 0.5, "num_ctx": 8192, "num_predict": 100},
                "format": {"type": "object"}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"role": "assistant", "content": "Sal"}, "done": false}),
                json!({"message": {"role": "assistant", "content": "ut !"}, "done": false}),
                json!({
                    "message": {"role": "assistant", "content": ""},
                    "done": true,
                    "done_reason": "stop",
                    "total_duration": 1_500_000_000u64,
                    "prompt_eval_count": 12,
                    "eval_count": 3
                }),
            ])))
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
        req.max_tokens = Some(100);
        req.json_schema = Some(r#"{"type": "object"}"#.into());
        let resp = client.chat(&req).await.unwrap();

        assert_eq!(resp.message, ChatMessage::assistant("Salut !"));
        assert_eq!(resp.prompt_tokens, 12);
        assert_eq!(resp.completion_tokens, 3);
        assert_eq!(resp.duration, Duration::from_millis(1500));
    }

    #[tokio::test]
    async fn tools_are_offered_and_tool_calls_read_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_partial_json(json!({
                "messages": [
                    {"role": "user", "content": "Cherche"},
                    {"role": "assistant", "content": "", "tool_calls": [
                        {"function": {"name": "recherche_web", "arguments": {"requete": "casse-briques"}}}
                    ]},
                    {"role": "tool", "content": "1. Breakout", "tool_name": "recherche_web"}
                ],
                "tools": [{"type": "function", "function": {
                    "name": "lire_page",
                    "description": "Lit une page.",
                    "parameters": {"type": "object"}
                }}]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"role": "assistant", "content": "", "tool_calls": [
                    {"function": {"index": 0, "name": "lire_page", "arguments": {"adresse": "https://a.fr"}}}
                ]}, "done": false}),
                json!({"message": {"role": "assistant", "content": ""}, "done": true, "done_reason": "stop"}),
            ])))
            .expect(1)
            .mount(&server)
            .await;

        let client = OllamaClient::new(server.uri());
        let mut asked = ChatMessage::assistant("");
        asked.tool_calls.push(ToolCall {
            name: "recherche_web".into(),
            arguments: r#"{"requete":"casse-briques"}"#.into(),
        });
        let mut req = ChatRequest::new(
            "gemma4:26b",
            vec![
                ChatMessage::user("Cherche"),
                asked,
                ChatMessage::tool("recherche_web", "1. Breakout"),
            ],
        );
        req.tools.push(ToolSpec {
            name: "lire_page".into(),
            description: "Lit une page.".into(),
            parameters: r#"{"type":"object"}"#.into(),
        });
        let resp = client.chat(&req).await.unwrap();
        assert_eq!(
            resp.message.tool_calls,
            vec![ToolCall {
                name: "lire_page".into(),
                arguments: r#"{"adresse":"https://a.fr"}"#.into(),
            }]
        );
    }

    #[tokio::test]
    async fn thinking_adds_its_budget_and_keeps_only_the_answer() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_json(json!({
                "model": "qwen3.6:35b-a3b",
                "messages": [{"role": "user", "content": "2+2 ?"}],
                "stream": true,
                "think": true,
                "keep_alive": "10m",
                "options": {"num_ctx": 9096, "num_predict": 1100}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"role": "assistant", "content": "", "thinking": "Deux et deux…"}, "done": false}),
                json!({"message": {"role": "assistant", "content": "4"}, "done": false}),
                json!({"message": {"role": "assistant", "content": ""}, "done": true, "done_reason": "stop"}),
            ])))
            .expect(1)
            .mount(&server)
            .await;

        let client = OllamaClient::new(server.uri()).with_thinking(1000);
        let mut req = ChatRequest::new("qwen3.6:35b-a3b", vec![ChatMessage::user("2+2 ?")]);
        req.context_tokens = Some(8096);
        req.max_tokens = Some(100);
        let resp = client.chat(&req).await.unwrap();
        assert_eq!(resp.message, ChatMessage::assistant("4"));
    }

    #[tokio::test]
    async fn more_room_after_a_thinking_overflow() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_partial_json(json!({
                "think": true,
                // Réponse 100 × 2 et réflexion 1000 × 2 ; la fenêtre grandit
                // d'autant.
                "options": {"num_ctx": 10196, "num_predict": 2200}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"role": "assistant", "content": "", "thinking": "Voyons…"}, "done": false}),
                json!({"message": {"role": "assistant", "content": "", "thinking": " encore"}, "done": false}),
                json!({"message": {"role": "assistant", "content": ""}, "done": true, "done_reason": "length"}),
            ])))
            .expect(1)
            .mount(&server)
            .await;

        let client = OllamaClient::new(server.uri()).with_thinking(1000);
        let mut req = ChatRequest::new("qwen3.6:35b-a3b", vec![ChatMessage::user("Exigences ?")]);
        req.context_tokens = Some(8096);
        req.max_tokens = Some(100);
        req.room = 2;
        let resp = client.chat(&req).await.unwrap();
        assert_eq!(resp.stop, StopReason::Thinking);
        assert!(resp.message.content.is_empty());
    }

    #[tokio::test]
    async fn model_without_thinking_is_asked_again_without_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_partial_json(json!({"think": true})))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(
                    json!({"error": "\"qwen2.5-coder:7b\" does not support thinking"}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_partial_json(json!({"think": false})))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"role": "assistant", "content": "ok"}, "done": false}),
                json!({"message": {"role": "assistant", "content": ""}, "done": true}),
            ])))
            .expect(2)
            .mount(&server)
            .await;

        let client = OllamaClient::new(server.uri()).with_thinking(1000);
        let req = ChatRequest::new("qwen2.5-coder:7b", vec![ChatMessage::user("Bonjour")]);
        assert_eq!(client.chat(&req).await.unwrap().message.content, "ok");
        // Le refus est retenu : le deuxième appel ne redemande pas.
        assert_eq!(client.chat(&req).await.unwrap().message.content, "ok");
    }

    #[test]
    fn loops_are_detected_but_not_ordinary_code() {
        let code: String = (0..200)
            .map(|i| format!("func f{i}(x):\n\treturn x * {i}\n"))
            .collect();
        assert!(!is_looping(&code));
        let looping = format!("{code}{}", "var score = 0 # point marqué\n".repeat(40));
        assert!(is_looping(&looping));
        assert!(is_looping(&format!("{code}{}", " ".repeat(500))));
        assert!(!is_looping("court"));
    }

    #[tokio::test]
    async fn looping_answer_is_cut_early() {
        let server = MockServer::start().await;
        let mut parts: Vec<_> = (0..400)
            .map(|_| json!({"message": {"role": "assistant", "content": "encore et encore, "}, "done": false}))
            .collect();
        parts.push(
            json!({"done": true, "eval_count": 401, "prompt_eval_count": 1, "total_duration": 1}),
        );
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&parts)))
            .mount(&server)
            .await;
        let client = OllamaClient::new(server.uri());
        let req = ChatRequest::new("m", vec![ChatMessage::user("?")]);
        let resp = client.chat(&req).await.unwrap();
        assert_eq!(resp.stop, StopReason::Repetition);
        assert!(resp.completion_tokens < 400);
    }

    #[tokio::test]
    async fn silent_model_times_out_instead_of_hanging() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(ndjson(&[json!({"done": true})]))
                    .set_delay(Duration::from_secs(5)),
            )
            .mount(&server)
            .await;
        let client = OllamaClient::new(server.uri()).with_timeouts(Timeouts {
            first_token: Duration::from_millis(300),
            between_tokens: Duration::from_millis(300),
            progress_every: Duration::from_millis(100),
        });
        let started = Instant::now();
        let err = client
            .chat(&ChatRequest::new("lent", vec![ChatMessage::user("?")]))
            .await
            .unwrap_err();
        assert!(matches!(err, OllamaError::Timeout { .. }), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn stream_errors_and_cuts_are_reported() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"content": "début"}, "done": false}),
                json!({"error": "mémoire insuffisante"}),
            ])))
            .mount(&server)
            .await;
        let err = OllamaClient::new(server.uri())
            .chat(&ChatRequest::new("m", vec![ChatMessage::user("?")]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("mémoire insuffisante"), "{err}");

        let cut = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ndjson(&[
                json!({"message": {"content": "début"}, "done": false}),
            ])))
            .mount(&cut)
            .await;
        let err = OllamaClient::new(cut.uri())
            .chat(&ChatRequest::new("m", vec![ChatMessage::user("?")]))
            .await
            .unwrap_err();
        assert!(matches!(err, OllamaError::Stream(_)), "{err}");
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
