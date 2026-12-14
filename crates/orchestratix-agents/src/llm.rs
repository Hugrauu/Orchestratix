//! Dialogue structuré avec un modèle : réponse JSON imposée par un schéma,
//! vérifiée, et nouvel essai avec l'erreur si elle est refusée.

use orchestratix_core::{
    ChatMessage, ChatRequest, Engine, Priority, Role, StopReason, Ticket, TicketId, TicketStatus,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{QuestionId, Store, StoreError};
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
    /// Schéma JSON imposé à la réponse ; `None` pour une réponse en texte
    /// libre (plus facile à tenir pour un petit modèle qui écrit du code).
    pub schema: Option<&'a str>,
    /// Nombre d'essais.
    pub attempts: u32,
    /// Priorité dans la file GPU.
    pub priority: Priority,
    /// Ticket dont le journal reçoit les refus.
    pub ticket: TicketId,
    /// Poste de l'agent : il peut alors poser ses questions à Hugo au lieu
    /// de répondre (voir [`crate::questions`]). `None` pour les appels qui
    /// sont déjà des tours de questions.
    pub role: Option<Role>,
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
    /// L'agent a posé des questions à Hugo : le ticket attend ses réponses.
    Question(Vec<QuestionId>),
}

/// Texte d'erreur commun quand un agent attend Hugo.
pub fn question_message(ids: &[QuestionId]) -> String {
    format!(
        "question(s) posée(s) à Hugo ({}), le ticket attend sa réponse",
        ids.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Début de la raison d'un refus pour réponse coupée (trop longue ou en
/// boucle), repéré dans le journal par le chef de projet.
pub const CUT_ANSWER: &str = "réponse coupée";

/// Taille maximale d'une réponse refusée renvoyée au modèle pour qu'il la
/// corrige ; au-delà, seule l'explication du refus lui est donnée.
const MAX_ECHOED_ANSWER: usize = 4000;

/// Température d'un essai : un peu plus haute à chaque nouvel essai, pour
/// sortir le modèle de la réponse qui vient d'échouer.
fn retry_temperature(base: f32, attempt: u32) -> f32 {
    let bump = 0.15 * attempt.saturating_sub(1) as f32;
    (base + bump).min(1.0)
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
    let json = ask.schema.is_some();
    let schema = match (ask.role, ask.schema) {
        (Some(_), Some(s)) => Some(crate::questions::extend_schema(s)),
        (_, s) => s.map(str::to_owned),
    };
    if ask.role.is_some()
        && let Some(first) = messages.first_mut()
        && first.role == orchestratix_core::ChatRole::System
    {
        first.content.push_str(&crate::questions::instruction(json));
    }
    for attempt in 1..=ask.attempts.max(1) {
        let mut request = ChatRequest::new(ask.model, messages.clone());
        request.temperature = Some(retry_temperature(ask.temperature, attempt));
        request.context_tokens = Some(ask.context_tokens);
        request.max_tokens = Some(ask.max_tokens);
        request.json_schema = schema.clone();
        let response = queue
            .submit(request, ask.priority)
            .await
            .map_err(|e| AskError::Model(e.to_string()))?;
        prompt_tokens += response.prompt_tokens;
        completion_tokens += response.completion_tokens;

        if let Some(role) = ask.role {
            let texts = crate::questions::find(&response.message.content, json);
            if !texts.is_empty() {
                let asked = crate::questions::record(store, role, ask.ticket, &texts)
                    .map_err(AskError::Store)?;
                return Err(AskError::Question(asked.iter().map(|q| q.id).collect()));
            }
        }
        let verdict = match response.stop {
            StopReason::Repetition => Err(format!(
                "{CUT_ANSWER} après {} tokens : le modèle répétait le même texte en boucle",
                response.completion_tokens
            )),
            _ => parse(&response.message.content).map_err(|reason| {
                if response.stop == StopReason::Length {
                    format!(
                        "{CUT_ANSWER} à la longueur maximale ({} tokens) : {reason}",
                        ask.max_tokens
                    )
                } else {
                    reason
                }
            }),
        };
        match verdict {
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
                let advice = match response.stop {
                    StopReason::Repetition => {
                        "Tu t'es mis à répéter le même texte en boucle. Recommence depuis le début, sans jamais recopier deux fois la même ligne, et termine ta réponse dès que le travail est fait."
                    }
                    StopReason::Length => {
                        "Ta réponse était beaucoup trop longue. Recommence avec moins de fichiers, des fichiers plus courts et sans commentaires inutiles, et termine ta réponse."
                    }
                    StopReason::Done => {
                        "Recommence en respectant exactement le format demandé et les règles."
                    }
                };
                // Une réponse cassée et longue remplirait le contexte et
                // inciterait le modèle à la recopier : on ne la renvoie pas.
                let content = &response.message.content;
                if response.stop == StopReason::Done && content.len() <= MAX_ECHOED_ANSWER {
                    messages.push(response.message);
                }
                messages.push(ChatMessage::user(format!(
                    "Ta réponse précédente est refusée : {reason}. {advice}"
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
