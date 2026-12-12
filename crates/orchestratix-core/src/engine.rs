//! Interface commune des moteurs d'inférence (Ollama, plus tard llama.cpp).
//!
//! Seul le planificateur GPU appelle un moteur : les agents n'y ont jamais
//! accès directement, ce qui garantit qu'aucun d'eux ne sature la VRAM.

use std::future::Future;
use std::time::Duration;

/// Auteur d'un message dans une conversation avec un modèle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChatRole {
    /// Consignes données au modèle (prompt de rôle).
    System,
    /// Message adressé au modèle.
    User,
    /// Réponse du modèle.
    Assistant,
}

/// Un message d'une conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    /// Auteur du message.
    pub role: ChatRole,
    /// Contenu textuel.
    pub content: String,
}

impl ChatMessage {
    /// Message de consignes.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    /// Message adressé au modèle.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }

    /// Réponse du modèle.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
}

/// Demande de réponse à un modèle.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    /// Nom du modèle, tel que le connaît le moteur (par exemple `qwen2.5-coder:7b`).
    pub model: String,
    /// Conversation, du plus ancien au plus récent message.
    pub messages: Vec<ChatMessage>,
    /// Température ; `None` laisse la valeur du moteur.
    pub temperature: Option<f32>,
    /// Taille de la fenêtre de contexte, en tokens ; `None` laisse la valeur
    /// du moteur (souvent trop petite pour du code).
    pub context_tokens: Option<u32>,
    /// Schéma JSON que la réponse doit respecter (sorties structurées), sous
    /// forme de texte JSON.
    pub json_schema: Option<String>,
    /// Nombre maximal de tokens générés ; `None` laisse le moteur décider
    /// (sans limite chez Ollama, au risque d'une réponse qui ne finit jamais).
    pub max_tokens: Option<u32>,
}

impl ChatRequest {
    /// Demande sans réglage particulier.
    pub fn new(model: impl Into<String>, messages: Vec<ChatMessage>) -> Self {
        Self {
            model: model.into(),
            messages,
            temperature: None,
            context_tokens: None,
            json_schema: None,
            max_tokens: None,
        }
    }
}

/// Pourquoi le modèle a cessé d'écrire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StopReason {
    /// Réponse terminée normalement.
    #[default]
    Done,
    /// Coupée à la longueur maximale demandée.
    Length,
    /// Coupée parce que le modèle répétait le même texte en boucle.
    Repetition,
}

/// Réponse d'un modèle, avec ce qu'elle a coûté.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatResponse {
    /// Message produit.
    pub message: ChatMessage,
    /// Tokens lus (le prompt).
    pub prompt_tokens: u32,
    /// Tokens générés.
    pub completion_tokens: u32,
    /// Durée totale de l'appel côté moteur, chargement du modèle compris.
    pub duration: Duration,
    /// Pourquoi la réponse s'est arrêtée.
    pub stop: StopReason,
}

/// Un moteur capable de faire répondre des modèles.
///
/// Les implémentations doivent être bon marché à partager entre tâches.
pub trait Engine: Send + Sync + 'static {
    /// Erreur propre au moteur.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Fait répondre un modèle, en le chargeant si besoin.
    fn chat(
        &self,
        request: &ChatRequest,
    ) -> impl Future<Output = Result<ChatResponse, Self::Error>> + Send;

    /// Décharge un modèle de la mémoire (VRAM et RAM).
    fn unload(&self, model: &str) -> impl Future<Output = Result<(), Self::Error>> + Send;
}
