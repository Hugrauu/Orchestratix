//! Questions des agents pendant le travail.
//!
//! Le chef de projet y répond lui-même quand il le peut, et ne transmet au
//! chef d'orchestre que les vrais choix de produit (voir
//! [`crate::arbitration`]). Un poste a droit à [`MAX_ROUNDS`] tours de
//! questions par ticket, puis il fait au mieux.
//!
//! Chaque appel au modèle d'un agent ([`crate::llm::Ask::role`]) lui permet,
//! s'il lui manque une information indispensable, de poser une question au
//! lieu de répondre : une ligne `QUESTION POUR LE CHEF D'ORCHESTRE : …` en texte libre, ou
//! le champ `question_pour_le_chef_d_orchestre` en JSON. La question est rangée sur le
//! ticket, qui attend la réponse pendant que l'équipe continue le reste ;
//! si le chef de projet la transmet, la synchronisation la publie comme ticket
//! Forgejo assigné au chef d'orchestre (étiquette `question`, voir
//! [`crate::sync`]), où il répond en commentaire.
//!
//! En développement et en test, une question signale une spécification à
//! améliorer : la réponse est ajoutée à la description du ticket et le
//! chef de projet le note.

use orchestratix_core::{Role, TicketId};
use orchestratix_store::{Question, QuestionId, Store, StoreError};

/// Début de ligne d'une question en texte libre.
pub(crate) const TEXT_MARKER: &str = "QUESTION POUR LE CHEF D'ORCHESTRE :";
/// Champ JSON d'une question.
pub(crate) const JSON_FIELD: &str = "question_pour_le_chef_d_orchestre";

/// Tours de questions au plus d'un poste sur un même ticket.
pub(crate) const MAX_ROUNDS: usize = 2;

/// Vrai si ce poste peut encore poser une question sur ce ticket. En roue
/// libre, le chef de projet décide au lieu de demander.
pub(crate) fn may_ask(store: &Store, role: Role, ticket: TicketId) -> Result<bool, StoreError> {
    if role == Role::ProjectManager && store.free_wheel() {
        return Ok(false);
    }
    Ok(rounds(store, role, ticket)? < MAX_ROUNDS)
}

/// Tours de questions déjà faits par un poste sur un ticket.
pub(crate) fn rounds(store: &Store, role: Role, ticket: TicketId) -> Result<usize, StoreError> {
    Ok(store
        .questions(Some(ticket))?
        .iter()
        .filter(|q| q.asked_by == role)
        .map(|q| q.round)
        .collect::<std::collections::BTreeSet<_>>()
        .len())
}

/// Consigne ajoutée au prompt système d'un agent.
pub(crate) fn instruction(json: bool) -> String {
    let how = if json {
        format!(
            "ajoute à ton objet JSON le champ \"{JSON_FIELD}\" avec tes questions (une par ligne) ; \
le reste de la réponse est alors ignoré"
        )
    } else {
        format!(
            "réponds seulement par une ou plusieurs lignes « {TEXT_MARKER} ta question ? », sans \
rien d'autre"
        )
    };
    format!(
        "\n\nQuestions : ton travail est d'avancer seul. Pour un détail qui manque, choisis la \
solution la plus simple et signale ton choix dans ta réponse. Seulement si une information \
indispensable manque, que ni la demande, ni les exigences, ni l'architecture ne la donnent et \
qu'aucun choix raisonnable n'est possible, {how}. Ne demande jamais un fichier, du code source ou \
le contenu du dépôt : ce qui existe t'est montré ou nommé, et ce qui n'y est pas n'existe pas \
encore."
    )
}

/// Ajoute le champ des questions au schéma JSON imposé (objet de premier
/// niveau). Un schéma illisible est rendu tel quel.
pub(crate) fn extend_schema(schema: &str) -> String {
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(schema) else {
        return schema.to_string();
    };
    if let Some(props) = v.get_mut("properties").and_then(|p| p.as_object_mut()) {
        props.insert(JSON_FIELD.into(), serde_json::json!({"type": "string"}));
    }
    v.to_string()
}

/// Questions trouvées dans une réponse du modèle.
pub(crate) fn find(raw: &str, json: bool) -> Vec<String> {
    let texts: Vec<String> = if json {
        serde_json::from_str::<serde_json::Value>(raw.trim())
            .ok()
            .and_then(|v| v.get(JSON_FIELD)?.as_str().map(str::to_owned))
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    } else {
        raw.lines()
            .filter_map(|l| {
                let l = l.trim().trim_start_matches(['-', '*', ' ']);
                let upper = l.to_uppercase();
                upper
                    .starts_with(TEXT_MARKER)
                    .then(|| l[TEXT_MARKER.len()..].to_string())
            })
            .collect()
    };
    texts
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Range les questions d'un agent sur un ticket.
pub(crate) fn record(
    store: &mut Store,
    role: Role,
    ticket: TicketId,
    texts: &[String],
) -> Result<Vec<Question>, StoreError> {
    let round = store
        .questions(Some(ticket))?
        .iter()
        .map(|q| q.round)
        .max()
        .unwrap_or(0)
        + 1;
    let asked = store.ask_questions_as(role, ticket, round, texts)?;
    let mut note = format!(
        "Question(s) {}, le ticket attend la réponse :",
        role.title()
    );
    for q in &asked {
        note.push_str(&format!("\n- {}", q.text));
    }
    if role == Role::ProjectManager {
        note.push_str("\nChaque question devient un ticket Forgejo assigné au chef d'orchestre (étiquette question) : il y répond en commentaire.");
    } else {
        note.push_str("\nLe chef de projet y répond, ou la transmet au chef d'orchestre si le choix lui revient.");
    }
    store.add_note(ticket, &note)?;
    if is_work_role(role) {
        store.add_note(
            ticket,
            &format!(
                "Chef de projet : question {} en cours de réalisation, la spécification du ticket est à améliorer",
                role.title().to_lowercase()
            ),
        )?;
    }
    Ok(asked)
}

/// Postes de réalisation (dev et test) : avec de bonnes spécifications, ils
/// n'ont pas de questions.
pub fn is_work_role(role: Role) -> bool {
    !matches!(
        role,
        Role::ProjectManager | Role::Architect | Role::GameDesigner
    )
}

/// Vrai si le ticket attend des réponses à ses questions.
pub fn waiting(store: &Store, ticket: TicketId) -> Result<bool, StoreError> {
    Ok(store
        .questions(Some(ticket))?
        .iter()
        .any(|q| q.answer.is_none()))
}

/// Enregistre la réponse du chef d'orchestre. Pour une question de dev ou de test, la
/// précision est ajoutée à la description du ticket : la spécification est
/// corrigée pour la suite.
pub fn answer(store: &mut Store, id: QuestionId, text: &str) -> Result<Question, StoreError> {
    let q = store.answer_question(id, text)?;
    apply_answer(store, q)
}

/// Enregistre la réponse du chef de projet, avec les mêmes effets.
pub fn answer_as_manager(
    store: &mut Store,
    id: QuestionId,
    text: &str,
) -> Result<Question, StoreError> {
    let q = store.answer_question_as_manager(id, text)?;
    apply_answer(store, q)
}

fn apply_answer(store: &mut Store, q: Question) -> Result<Question, StoreError> {
    let text = q.answer.clone().unwrap_or_default();
    store.add_note(
        q.ticket,
        &format!("Le {} a répondu à {} : {}", q.answered_by(), q.id, text),
    )?;
    let mut ticket = store.ticket(q.ticket)?;
    if is_work_role(q.asked_by) && !ticket.goal {
        ticket.description = format!(
            "{}\n\nPrécision du {} ({}, question {}) : {}\n→ {}",
            ticket.description.trim_end(),
            q.answered_by(),
            q.id,
            q.asked_by.title().to_lowercase(),
            q.text,
            text.trim()
        );
        store.update(&ticket)?;
    }
    Ok(q)
}

/// Réponses déjà données sur un ticket et absentes des messages : celles d'un
/// objectif ou d'un ticket global ne sont pas dans sa description, l'agent
/// les redemanderait.
pub(crate) fn missing_answers(
    store: &Store,
    ticket: TicketId,
    messages: &[orchestratix_core::ChatMessage],
) -> Result<Option<String>, StoreError> {
    let questions: Vec<Question> = store
        .questions(Some(ticket))?
        .into_iter()
        .filter(|q| q.answer.is_some())
        .filter(|q| !messages.iter().any(|m| m.content.contains(&q.text)))
        .collect();
    Ok((!questions.is_empty()).then(|| {
        format!(
            "\n\n# Questions déjà posées et réponses reçues\n\n{}",
            crate::framing::transcript(&questions)
        )
    }))
}

/// Questions posées en cours de réalisation (dev et test), signe de
/// spécifications à améliorer.
pub fn work_questions(store: &Store) -> Result<usize, StoreError> {
    Ok(store
        .questions(None)?
        .iter()
        .filter(|q| is_work_role(q.asked_by))
        .count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_store::NewTicket;

    #[test]
    fn questions_are_found_in_text_and_json() {
        assert_eq!(
            find(
                "RÉSUMÉ : x\nQUESTION POUR LE CHEF D'ORCHESTRE : Quelle vitesse ?\n- question pour le chef d'orchestre : Et la taille ?",
                false
            ),
            ["Quelle vitesse ?", "Et la taille ?"]
        );
        assert!(find("FICHIER : a.gd", false).is_empty());
        assert_eq!(
            find(
                r#"{"verdict": "ok", "question_pour_le_chef_d_orchestre": "A ?\nB ?"}"#,
                true
            ),
            ["A ?", "B ?"]
        );
        assert!(
            find(
                r#"{"verdict": "ok", "question_pour_le_chef_d_orchestre": " "}"#,
                true
            )
            .is_empty()
        );
        assert!(find(r#"{"verdict": "ok"}"#, true).is_empty());
        let s = extend_schema(r#"{"type": "object", "properties": {"a": {"type": "string"}}}"#);
        assert!(s.contains(JSON_FIELD));
    }

    #[tokio::test]
    async fn an_agent_can_ask_instead_of_answering() {
        use crate::testing::with_queue;
        use orchestratix_core::{ChatMessage, Priority};
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Relire la balle".into(),
                ..Default::default()
            })
            .unwrap();
        let schema = r#"{"type": "object", "properties": {"verdict": {"type": "string"}}}"#;
        let raw = r#"{"verdict": "", "question_pour_le_chef_d_orchestre": "La balle peut-elle traverser les briques ?"}"#;
        let r = with_queue(&[raw], async |q| {
            crate::llm::ask(
                q,
                &mut store,
                crate::llm::Ask {
                    model: "test",
                    temperature: 0.0,
                    context_tokens: 1024,
                    max_tokens: 256,
                    schema: Some(schema),
                    attempts: 1,
                    priority: Priority::Normal,
                    ticket: t.id,
                    role: Some(Role::Reviewer),
                    web: None,
                },
                vec![ChatMessage::system("Tu relis."), ChatMessage::user("PR")],
                |_| Ok::<(), String>(()),
            )
            .await
        })
        .await;
        let Err(crate::llm::AskError::Question(ids)) = r else {
            panic!("une question était attendue")
        };
        assert_eq!(ids.len(), 1);
        let q = store.question(ids[0]).unwrap();
        assert_eq!(q.asked_by, Role::Reviewer);
        assert!(waiting(&store, t.id).unwrap());
        // Le ticket attend une réponse : le chef de projet s'en occupe
        // d'abord, et ne le donne à personne.
        let mut planned = store.ticket(t.id).unwrap();
        store
            .transition(&mut planned, orchestratix_core::TicketStatus::Planned, "")
            .unwrap();
        let none = Default::default();
        assert_eq!(
            crate::manager::next_step(&store, &none, &Default::default()).unwrap(),
            Some(crate::manager::Step::Answer(t.id))
        );
        // Transmise au chef d'orchestre : l'équipe n'a plus rien à y faire.
        store.escalate_question(ids[0]).unwrap();
        assert_eq!(
            crate::manager::next_step(&store, &none, &Default::default()).unwrap(),
            None
        );
        answer(&mut store, ids[0], "Non").unwrap();
        assert!(
            crate::manager::next_step(&store, &none, &Default::default())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_role_stops_asking_after_a_few_rounds() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        for text in ["Vitesse ?", "Taille ?"] {
            assert!(may_ask(&store, Role::DevLead, t.id).unwrap());
            let q = record(&mut store, Role::DevLead, t.id, &[text.into()]).unwrap();
            answer_as_manager(&mut store, q[0].id, "300").unwrap();
        }
        assert!(!may_ask(&store, Role::DevLead, t.id).unwrap());
        assert!(may_ask(&store, Role::TestLead, t.id).unwrap());
        // Sur un ticket global, les réponses sont rappelées à l'agent : elles
        // ne sont pas dans la description.
        let messages = [orchestratix_core::ChatMessage::user("Vitesse ? déjà citée")];
        let known = missing_answers(&store, t.id, &messages).unwrap().unwrap();
        assert!(known.contains("Taille ?") && known.contains("Réponse du chef de projet : 300"));
        assert!(!known.contains("Vitesse ?"));
        // En roue libre, le chef de projet décide au lieu de demander.
        assert!(may_ask(&store, Role::ProjectManager, t.id).unwrap());
        store.set_free_wheel(true);
        assert!(!may_ask(&store, Role::ProjectManager, t.id).unwrap());
    }

    #[test]
    fn the_answer_improves_the_ticket() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                description: "La balle rebondit.".into(),
                ..Default::default()
            })
            .unwrap();
        let asked = record(
            &mut store,
            Role::Developer,
            t.id,
            &["Quelle vitesse ?".into()],
        )
        .unwrap();
        assert!(waiting(&store, t.id).unwrap());
        assert_eq!(work_questions(&store).unwrap(), 1);
        answer(&mut store, asked[0].id, "300 pixels par seconde").unwrap();
        assert!(!waiting(&store, t.id).unwrap());
        let t = store.ticket(t.id).unwrap();
        assert!(t.description.contains("Quelle vitesse ?"));
        assert!(t.description.contains("300 pixels par seconde"));
    }
}
