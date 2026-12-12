//! Dialogue structuré avec un modèle : réponse JSON imposée par un schéma,
//! vérifiée, et nouvel essai avec l'erreur si elle est refusée.

use orchestratix_core::{
    ChatMessage, ChatRequest, Engine, Priority, Ticket, TicketId, TicketStatus,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{Store, StoreError};
use tracing::warn;

/// Paramètres d'une demande structurée.
pub struct Ask<'a> {
    /// Modèle.
    pub model: &'a str,
    /// Température.
    pub temperature: f32,
    /// Fenêtre de contexte.
    pub context_tokens: u32,
    /// Longueur maximale de la réponse, en tokens : un petit modèle peut
    /// sinon écrire sans fin (espaces ou répétitions en mode JSON).
    pub max_tokens: u32,
    /// Schéma JSON de la réponse.
    pub schema: &'a str,
    /// Nombre d'essais.
    pub attempts: u32,
    /// Priorité dans la file GPU.
    pub priority: Priority,
    /// Ticket dont le journal reçoit les refus.
    pub ticket: TicketId,
}

/// Réponse acceptée, avec la consommation de tous les essais.
pub struct Answer<T> {
    pub value: T,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
}

pub enum AskError {
    Store(StoreError),
    Model(String),
    Rejected(String),
}

/// Pose la question et renvoie la première réponse que `parse` accepte.
pub async fn ask<E: Engine, T>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    ask: Ask<'_>,
    mut messages: Vec<ChatMessage>,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<Answer<T>, AskError> {
    let (mut prompt_tokens, mut completion_tokens) = (0, 0);
    let mut last_error = String::new();
    for attempt in 1..=ask.attempts.max(1) {
        let mut request = ChatRequest::new(ask.model, messages.clone());
        request.temperature = Some(ask.temperature);
        request.context_tokens = Some(ask.context_tokens);
        request.max_tokens = Some(ask.max_tokens);
        request.json_schema = Some(ask.schema.into());
        let response = queue
            .submit(request, ask.priority)
            .await
            .map_err(|e| AskError::Model(e.to_string()))?;
        prompt_tokens += response.prompt_tokens;
        completion_tokens += response.completion_tokens;

        match parse(&response.message.content) {
            Ok(value) => {
                return Ok(Answer {
                    value,
                    prompt_tokens,
                    completion_tokens,
                });
            }
            Err(reason) => {
                warn!(ticket = %ask.ticket, attempt, %reason, "réponse refusée");
                store
                    .add_note(
                        ask.ticket,
                        &format!("Essai {attempt} : réponse du modèle refusée ({reason})"),
                    )
                    .map_err(AskError::Store)?;
                messages.push(response.message);
                messages.push(ChatMessage::user(format!(
                    "Ta réponse est refusée : {reason}. Recommence en respectant exactement le format JSON demandé et les règles."
                )));
                last_error = reason;
            }
        }
    }
    Err(AskError::Rejected(last_error))
}

/// Renvoie un ticket « En revue » au développeur. Au troisième renvoi, le
/// ticket passe « Bloqué » pour le chef de projet. Renvoie vrai dans ce cas.
pub fn send_back(store: &mut Store, ticket: &mut Ticket, note: &str) -> Result<bool, StoreError> {
    store.transition(ticket, TicketStatus::InProgress, note)?;
    if ticket.needs_escalation() {
        let note = format!(
            "Renvoyé {} fois au développeur : à redécouper ou réattribuer par le chef de projet",
            ticket.review_rejections
        );
        store.transition(ticket, TicketStatus::Blocked, &note)?;
        return Ok(true);
    }
    Ok(false)
}
