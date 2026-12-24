//! Dialogue structuré avec un modèle : réponse JSON imposée par un schéma,
//! vérifiée, et nouvel essai avec l'erreur si elle est refusée.

use orchestratix_core::{
    ChatMessage, ChatRequest, Engine, Priority, Role, StopReason, Ticket, TicketId, TicketStatus,
};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{QuestionId, Store, StoreError};
use tracing::warn;

use crate::web::WebUse;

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
    /// Poste de l'agent : il peut alors poser une question au lieu de
    /// répondre (voir [`crate::questions`]). `None` pour les appels qui
    /// sont déjà des tours de questions.
    pub role: Option<Role>,
    /// Outils web du poste (recherche, lecture de page) ; `None` : aucun.
    pub web: Option<WebUse<'a>>,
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
    /// L'agent a posé des questions : le ticket attend les réponses.
    Question(Vec<QuestionId>),
}

/// Texte d'erreur commun quand un agent attend une réponse.
pub fn question_message(ids: &[QuestionId]) -> String {
    format!(
        "{} question(s) posée(s), le ticket attend la réponse du chef de projet (ou la vôtre s'il vous la transmet)",
        ids.len()
    )
}

/// Début de la raison d'un refus pour réponse coupée (trop longue ou en
/// boucle), repéré dans le journal par le chef de projet.
pub const CUT_ANSWER: &str = "réponse coupée";

/// Taille maximale d'une réponse refusée renvoyée au modèle pour qu'il la
/// corrige ; au-delà, seule l'explication du refus lui est donnée.
const MAX_ECHOED_ANSWER: usize = 4000;

/// Place maximale laissée au modèle après des réponses coupées, en
/// multiple de la place normale (réponse et réflexion).
pub const MAX_ROOM: u32 = 4;

/// Nombre maximal de tours d'outils (recherches, lectures) par demande.
const MAX_TOOL_ROUNDS: u32 = 6;

/// Nombre maximal d'appels d'outils exécutés dans un même tour.
const MAX_CALLS_PER_ROUND: usize = 3;

/// Taille maximale cumulée des résultats d'outils, en caractères : au-delà,
/// les outils ne sont plus proposés pour garder de la place à la réponse.
const MAX_TOOL_CHARS: usize = 24_000;

/// Consigne ajoutée au prompt système quand le web est ouvert.
const WEB_INSTRUCTION: &str = "\n\nTu peux te documenter sur le web avec les outils recherche_web et lire_page (lecture seule : rien n'est publié). Ne t'en sers que si cela améliore vraiment ton travail, avec des requêtes courtes, puis donne ta réponse au format demandé.";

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
    // Réponses déjà reçues, puis droit de poser d'autres questions.
    let role = match ask.role {
        Some(role) => {
            if let Some(known) = crate::questions::missing_answers(store, ask.ticket, &messages)
                .map_err(AskError::Store)?
                && let Some(last) = messages.last_mut()
            {
                last.content.push_str(&known);
            }
            crate::questions::may_ask(store, role, ask.ticket)
                .map_err(AskError::Store)?
                .then_some(role)
        }
        None => None,
    };
    let schema = match (role, ask.schema) {
        (Some(_), Some(s)) => Some(crate::questions::extend_schema(s)),
        (_, s) => s.map(str::to_owned),
    };
    if role.is_some()
        && let Some(first) = messages.first_mut()
        && first.role == orchestratix_core::ChatRole::System
    {
        first.content.push_str(&crate::questions::instruction(json));
    }
    if ask.web.is_some()
        && let Some(first) = messages.first_mut()
        && first.role == orchestratix_core::ChatRole::System
    {
        first.content.push_str(WEB_INSTRUCTION);
    }
    let (mut tool_rounds, mut tool_chars) = (0, 0);
    // Une réponse coupée (trop longue, ou réflexion qui déborde) a droit à
    // deux fois plus de place à l'essai suivant : la qualité passe avant la
    // vitesse.
    let mut room = 1;
    for attempt in 1..=ask.attempts.max(1) {
        // Le modèle peut d'abord se documenter : chaque appel d'outil est
        // exécuté et son résultat lui est rendu, jusqu'à sa vraie réponse.
        let response = loop {
            let mut request = ChatRequest::new(ask.model, messages.clone());
            request.temperature = Some(retry_temperature(ask.temperature, attempt));
            request.context_tokens = Some(ask.context_tokens);
            request.max_tokens = Some(ask.max_tokens);
            request.room = room;
            request.json_schema = schema.clone();
            let web = ask
                .web
                .filter(|_| tool_rounds < MAX_TOOL_ROUNDS && tool_chars < MAX_TOOL_CHARS);
            if let Some(w) = web {
                request.tools = w.specs();
            }
            let response = queue
                .submit(request, ask.priority)
                .await
                .map_err(|e| AskError::Model(e.to_string()))?;
            prompt_tokens += response.prompt_tokens;
            completion_tokens += response.completion_tokens;
            let Some(w) = web.filter(|_| !response.message.tool_calls.is_empty()) else {
                break response;
            };
            tool_rounds += 1;
            let calls = response.message.tool_calls.clone();
            messages.push(response.message);
            for (i, call) in calls.iter().enumerate() {
                let outcome = if i >= MAX_CALLS_PER_ROUND {
                    crate::web::Outcome {
                        for_model: format!(
                            "Pas exécuté : {MAX_CALLS_PER_ROUND} appels d'outils au plus à la fois."
                        ),
                        note: String::new(),
                    }
                } else if !w.offers(&call.name) {
                    crate::web::Outcome {
                        for_model: format!("Outil {} non disponible pour ton poste.", call.name),
                        note: format!("Outil {} refusé (coupé pour ce poste)", call.name),
                    }
                } else {
                    w.client.run(call).await
                };
                if !outcome.note.is_empty() {
                    store
                        .add_note(
                            ask.ticket,
                            &format!("Web ({}) : {}", w.role.title(), outcome.note),
                        )
                        .map_err(AskError::Store)?;
                }
                tool_chars += outcome.for_model.len();
                messages.push(ChatMessage::tool(&call.name, outcome.for_model));
            }
        };

        if let Some(role) = role {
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
            StopReason::Thinking => Err(format!(
                "{CUT_ANSWER} pendant la réflexion après {} tokens : la réflexion a pris toute \
la place, aucune réponse écrite",
                response.completion_tokens
            )),
            _ => parse(&response.message.content).map_err(|reason| {
                if response.stop == StopReason::Length {
                    format!(
                        "{CUT_ANSWER} à la longueur maximale ({} tokens) : {reason}",
                        ask.max_tokens * room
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
                warn!(ticket = ask.ticket.0, attempt, %reason, "réponse refusée");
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
                    StopReason::Thinking => {
                        "Ta réflexion a été si longue que tu n'as pas commencé ta réponse. Réfléchis à l'essentiel, puis écris ta réponse au format demandé."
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
                if matches!(response.stop, StopReason::Length | StopReason::Thinking) {
                    room = (room * 2).min(MAX_ROOM);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use crate::web::WebAccess;
    use orchestratix_store::NewTicket;
    use orchestratix_web::WebClient;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ask_with<'a>(ticket: TicketId, web: Option<WebUse<'a>>) -> Ask<'a> {
        Ask {
            model: "test",
            temperature: 0.0,
            context_tokens: 1024,
            max_tokens: 256,
            schema: None,
            attempts: 1,
            priority: Priority::Normal,
            ticket,
            role: None,
            web,
        }
    }

    #[tokio::test]
    async fn model_searches_the_web_then_answers_and_journal_keeps_track() {
        let searx = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{"title": "Arkanoid", "url": "https://a.org", "content": "Capsules bonus."}]
            })))
            .expect(1)
            .mount(&searx)
            .await;
        let web = WebAccess::new(WebClient::new(searx.uri()), None);
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Bonus du casse-briques".into(),
                ..Default::default()
            })
            .unwrap();
        let answers = [
            r#"OUTIL recherche_web {"requete":"bonus arkanoid"}"#,
            "Trois bonus : allonger, ralentir, multiballe.",
        ];
        let answer = with_queue(&answers, async |q| {
            ask(
                q,
                &mut store,
                ask_with(t.id, web.for_role(Role::Developer)),
                vec![
                    ChatMessage::system("Tu conçois."),
                    ChatMessage::user("Bonus ?"),
                ],
                |raw| Ok::<_, String>(raw.to_owned()),
            )
            .await
        })
        .await;
        let Ok(answer) = answer else {
            panic!("réponse attendue")
        };
        assert_eq!(
            answer.value,
            "Trois bonus : allonger, ralentir, multiballe."
        );
        assert_eq!(answer.prompt_tokens, 200, "deux appels au modèle");
        let notes: Vec<String> = store
            .events(t.id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(
            notes.contains(
                &"Web (Développeur) : Recherche web : « bonus arkanoid » (1 résultat(s))"
                    .to_owned()
            ),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn without_web_no_tool_is_offered() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store.create_ticket(NewTicket::default()).unwrap();
        let answer = with_queue(&[r#"OUTIL recherche_web {"requete":"x"}"#], async |q| {
            ask(
                q,
                &mut store,
                ask_with(t.id, None),
                vec![ChatMessage::user("?")],
                |raw| Ok::<_, String>(raw.to_owned()),
            )
            .await
        })
        .await;
        let Ok(answer) = answer else {
            panic!("réponse attendue")
        };
        assert_eq!(answer.value, "outil recherche_web non proposé");
    }

    #[tokio::test]
    async fn endless_searching_stops_offering_tools() {
        let searx = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"results": []})),
            )
            .expect(u64::from(MAX_TOOL_ROUNDS))
            .mount(&searx)
            .await;
        let web = WebAccess::new(WebClient::new(searx.uri()), None);
        let mut store = Store::open_in_memory().unwrap();
        let t = store.create_ticket(NewTicket::default()).unwrap();
        let call = r#"OUTIL recherche_web {"requete":"encore"}"#;
        let answers = vec![call; MAX_TOOL_ROUNDS as usize + 1];
        let answer = with_queue(&answers, async |q| {
            ask(
                q,
                &mut store,
                ask_with(t.id, web.for_role(Role::Tester)),
                vec![ChatMessage::user("?")],
                |raw| Ok::<_, String>(raw.to_owned()),
            )
            .await
        })
        .await;
        let Ok(answer) = answer else {
            panic!("réponse attendue")
        };
        assert_eq!(answer.value, "outil recherche_web non proposé");
    }

    #[tokio::test]
    async fn thinking_overflow_gets_more_room_on_the_next_attempt() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Cahier des charges".into(),
                ..Default::default()
            })
            .unwrap();
        let answers = ["REFLEXION", "REFLEXION", "REFLEXION", "place {place}"];
        let answer = with_queue(&answers, async |q| {
            ask(
                q,
                &mut store,
                Ask {
                    attempts: 4,
                    ..ask_with(t.id, None)
                },
                vec![ChatMessage::user("Exigences ?")],
                |raw| Ok::<_, String>(raw.to_owned()),
            )
            .await
        })
        .await;
        let Ok(answer) = answer else {
            panic!("réponse attendue")
        };
        assert_eq!(answer.value, format!("place {MAX_ROOM}"));
        let notes: Vec<String> = store
            .events(t.id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert!(
            notes
                .iter()
                .any(|n| n.contains("pendant la réflexion") && n.starts_with("Essai 1")),
            "{notes:?}"
        );
    }
}
