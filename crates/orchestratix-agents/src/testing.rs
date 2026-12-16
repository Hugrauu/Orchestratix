//! Outils communs aux tests des agents : un moteur qui rejoue des réponses
//! préparées, derrière une vraie file d'attente GPU.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orchestratix_core::{ChatMessage, ChatRequest, ChatResponse, Engine, StopReason, ToolCall};
use orchestratix_scheduler::{GpuQueue, QueueConfig};

#[derive(Clone)]
pub struct Scripted(Arc<Mutex<VecDeque<String>>>);

#[derive(Debug, thiserror::Error)]
#[error("plus de réponse préparée")]
pub struct Exhausted;

impl Engine for Scripted {
    type Error = Exhausted;
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Exhausted> {
        let content = self.0.lock().unwrap().pop_front().ok_or(Exhausted)?;
        // « REFLEXION » : la réflexion déborde, aucune réponse. « {place} »
        // est remplacé par la place accordée à la demande.
        if content == "REFLEXION" {
            return Ok(ChatResponse {
                message: ChatMessage::assistant(""),
                prompt_tokens: 100,
                completion_tokens: 10,
                duration: Duration::ZERO,
                stop: StopReason::Thinking,
            });
        }
        let content = content.replace("{place}", &request.room.to_string());
        // « OUTIL nom {arguments} » : le modèle appelle un outil, s'il lui
        // est proposé.
        let message = match content.strip_prefix("OUTIL ") {
            Some(call) => {
                let (name, arguments) = call.split_once(' ').unwrap_or((call, "{}"));
                let mut m = ChatMessage::assistant("");
                if request.tools.iter().any(|t| t.name == name) {
                    m.tool_calls.push(ToolCall {
                        name: name.into(),
                        arguments: arguments.into(),
                    });
                } else {
                    m.content = format!("outil {name} non proposé");
                }
                m
            }
            None => ChatMessage::assistant(content),
        };
        Ok(ChatResponse {
            message,
            prompt_tokens: 100,
            completion_tokens: 10,
            duration: Duration::ZERO,
            stop: Default::default(),
        })
    }
    async fn unload(&self, _: &str) -> Result<(), Exhausted> {
        Ok(())
    }
}

/// Lance `f` avec une file dont le moteur répond, dans l'ordre, `answers`.
pub async fn with_queue<T>(answers: &[&str], f: impl AsyncFnOnce(&GpuQueue<Scripted>) -> T) -> T {
    let engine = Scripted(Arc::new(Mutex::new(
        answers.iter().map(|s| s.to_string()).collect(),
    )));
    let (queue, worker) = GpuQueue::new(engine, QueueConfig::default());
    let work = async move {
        let r = f(&queue).await;
        drop(queue);
        r
    };
    let (r, ()) = tokio::join!(work, worker.run());
    r
}
