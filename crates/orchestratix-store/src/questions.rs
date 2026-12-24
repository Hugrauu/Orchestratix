//! Questions des agents au chef d'orchestre (le chef d'orchestre) et leurs réponses.
//!
//! Chaque question est publiée comme ticket Forgejo (étiquette `question`,
//! assigné au chef d'orchestre) : le chef d'orchestre y répond en commentaire, ce qui garde une trace.
//! La base garde la question et sa réponse pour les agents.

use std::fmt;

use orchestratix_core::{Role, TicketId};
use rusqlite::{OptionalExtension, params};

use crate::activity::{parse_role, role_code};
use crate::{NOW, Result, Store, StoreError};

/// Identifiant interne d'une question. Pour le chef d'orchestre, une question se désigne
/// par le numéro de son ticket Forgejo ([`Question::issue`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QuestionId(pub u64);

impl fmt::Display for QuestionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Q-{}", self.0)
    }
}

/// Une question posée au chef d'orchestre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// Identifiant.
    pub id: QuestionId,
    /// Objectif concerné.
    pub ticket: TicketId,
    /// Poste de l'agent qui pose la question.
    pub asked_by: Role,
    /// Tour de questions (1, 2…).
    pub round: u32,
    /// La question.
    pub text: String,
    /// La réponse du chef d'orchestre, une fois donnée.
    pub answer: Option<String>,
    /// Numéro du ticket Forgejo de la question, une fois publiée.
    pub issue: Option<u64>,
    /// Vrai si la question revient au chef d'orchestre. Celle d'un agent
    /// passe d'abord par le chef de projet, qui y répond ou la transmet
    /// ([`Store::escalate_question`]).
    pub for_conductor: bool,
    /// Vrai si c'est le chef de projet qui a répondu.
    pub answered_by_manager: bool,
}

impl Question {
    /// Vrai si la question attend la réponse du chef d'orchestre.
    pub fn waits_for_conductor(&self) -> bool {
        self.answer.is_none() && self.for_conductor
    }

    /// Qui a répondu, en début de phrase.
    pub fn answered_by(&self) -> &'static str {
        if self.answered_by_manager {
            "chef de projet"
        } else {
            "chef d'orchestre"
        }
    }

    /// Comment le chef d'orchestre désigne la question : le numéro Forgejo (`#12`), ou
    /// « question à publier » avant la synchronisation.
    pub fn reference(&self) -> String {
        match self.issue {
            Some(n) => format!("#{n}"),
            None => "question à publier".into(),
        }
    }
}

/// Étape du cadrage d'un objectif.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Framing {
    /// Pas de cadrage : l'objectif est découpé directement en tâches.
    #[default]
    Off,
    /// Le chef de projet interroge le chef d'orchestre.
    Interview,
    /// Pour un jeu : les questions sont finies, le chef de projet attend le
    /// document de game design validé pour écrire les exigences.
    GameDesign,
    /// Les exigences sont écrites ; la suite dépend de leur état.
    Written,
}

impl Framing {
    fn code(self) -> &'static str {
        match self {
            Framing::Off => "off",
            Framing::Interview => "interview",
            Framing::GameDesign => "game_design",
            Framing::Written => "written",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        [
            Framing::Off,
            Framing::Interview,
            Framing::GameDesign,
            Framing::Written,
        ]
        .into_iter()
        .find(|f| f.code() == code)
    }
}

impl Store {
    /// Étape du cadrage d'un objectif.
    pub fn framing(&self, ticket: TicketId) -> Result<Framing> {
        let code: String = self
            .conn
            .query_row(
                "SELECT framing FROM tickets WHERE id = ?1",
                [ticket.0 as i64],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound(ticket))?;
        Framing::from_code(&code).ok_or_else(|| StoreError::Corrupt(format!("cadrage « {code} »")))
    }

    /// Change l'étape du cadrage d'un objectif.
    pub fn set_framing(&mut self, ticket: TicketId, framing: Framing) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE tickets SET framing = ?2 WHERE id = ?1",
            params![ticket.0 as i64, framing.code()],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(ticket));
        }
        Ok(())
    }

    /// Vrai si l'objectif est un jeu : il passe par le game designer.
    pub fn is_game(&self, ticket: TicketId) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT game FROM tickets WHERE id = ?1",
                [ticket.0 as i64],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound(ticket))
    }

    /// Marque un objectif comme jeu (ou non).
    pub fn set_game(&mut self, ticket: TicketId, game: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE tickets SET game = ?2 WHERE id = ?1",
            params![ticket.0 as i64, game],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(ticket));
        }
        Ok(())
    }

    /// Enregistre un tour de questions sur un objectif.
    pub fn ask_questions(
        &mut self,
        ticket: TicketId,
        round: u32,
        texts: &[String],
    ) -> Result<Vec<Question>> {
        self.ask_questions_as(Role::ProjectManager, ticket, round, texts)
    }

    /// Enregistre des questions posées par un agent d'un poste donné. Celles
    /// du chef de projet vont droit au chef d'orchestre, les autres passent
    /// d'abord par le chef de projet.
    pub fn ask_questions_as(
        &mut self,
        asked_by: Role,
        ticket: TicketId,
        round: u32,
        texts: &[String],
    ) -> Result<Vec<Question>> {
        self.ticket(ticket)?;
        let tx = self.conn.transaction()?;
        let mut ids = Vec::new();
        for text in texts {
            tx.execute(
                "INSERT INTO questions (ticket_id, round, text, asked_by, for_conductor)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    ticket.0 as i64,
                    round,
                    text.trim(),
                    role_code(asked_by),
                    asked_by == Role::ProjectManager
                ],
            )?;
            ids.push(QuestionId(tx.last_insert_rowid() as u64));
        }
        tx.commit()?;
        ids.into_iter().map(|id| self.question(id)).collect()
    }

    /// Lit une question.
    pub fn question(&self, id: QuestionId) -> Result<Question> {
        self.conn
            .query_row(
                "SELECT id, ticket_id, round, text, answer, asked_by, issue, for_conductor, answered_by_manager FROM questions WHERE id = ?1",
                [id.0 as i64],
                read,
            )
            .optional()?
            .ok_or(StoreError::QuestionNotFound(id))
    }

    /// Questions posées sur un objectif (ou sur tous), dans l'ordre.
    pub fn questions(&self, ticket: Option<TicketId>) -> Result<Vec<Question>> {
        Ok(self
            .conn
            .prepare(
                "SELECT id, ticket_id, round, text, answer, asked_by, issue, for_conductor, answered_by_manager FROM questions
                 WHERE ?1 IS NULL OR ticket_id = ?1 ORDER BY id",
            )?
            .query_map([ticket.map(|t| t.0 as i64)], read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Le chef de projet transmet une question au chef d'orchestre.
    pub fn escalate_question(&mut self, id: QuestionId) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE questions SET for_conductor = 1 WHERE id = ?1",
            [id.0 as i64],
        )?;
        if changed == 0 {
            return Err(StoreError::QuestionNotFound(id));
        }
        Ok(())
    }

    /// Enregistre (ou remplace) la réponse du chef d'orchestre.
    pub fn answer_question(&mut self, id: QuestionId, answer: &str) -> Result<Question> {
        self.save_answer(id, answer, false)
    }

    /// Enregistre (ou remplace) la réponse du chef de projet.
    pub fn answer_question_as_manager(&mut self, id: QuestionId, answer: &str) -> Result<Question> {
        self.save_answer(id, answer, true)
    }

    fn save_answer(&mut self, id: QuestionId, answer: &str, by_manager: bool) -> Result<Question> {
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(StoreError::Invalid("la réponse est vide".into()));
        }
        let changed = self.conn.execute(
            &format!(
                "UPDATE questions SET answer = ?2, answered_by_manager = ?3, answered_at = {NOW}
                 WHERE id = ?1"
            ),
            params![id.0 as i64, answer, by_manager],
        )?;
        if changed == 0 {
            return Err(StoreError::QuestionNotFound(id));
        }
        self.question(id)
    }

    /// Retient (ou oublie) le numéro du ticket Forgejo d'une question.
    pub fn set_question_issue(&mut self, id: QuestionId, issue: Option<u64>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE questions SET issue = ?2 WHERE id = ?1",
            params![id.0 as i64, issue.map(|n| n as i64)],
        )?;
        if changed == 0 {
            return Err(StoreError::QuestionNotFound(id));
        }
        Ok(())
    }
}

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Question> {
    let code: String = r.get(5)?;
    Ok(Question {
        id: QuestionId(r.get::<_, i64>(0)? as u64),
        ticket: TicketId(r.get::<_, i64>(1)? as u64),
        // Un code inconnu (base plus récente) : la question reste lisible.
        asked_by: parse_role(&code).unwrap_or(Role::ProjectManager),
        round: r.get(2)?,
        text: r.get(3)?,
        answer: r.get(4)?,
        issue: r.get::<_, Option<i64>>(6)?.map(|n| n as u64),
        for_conductor: r.get(7)?,
        answered_by_manager: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_and_their_framing_step() {
        let mut store = Store::open_in_memory().unwrap();
        let id = store
            .create_ticket(crate::NewTicket {
                title: "Un casse-briques".into(),
                goal: true,
                ..Default::default()
            })
            .unwrap()
            .id;
        assert!(!store.is_game(id).unwrap());
        store.set_game(id, true).unwrap();
        assert!(store.is_game(id).unwrap());
        store.set_framing(id, Framing::GameDesign).unwrap();
        assert_eq!(store.framing(id).unwrap(), Framing::GameDesign);
        assert!(store.is_game(TicketId(99)).is_err());
    }
    use crate::NewTicket;

    #[test]
    fn questions_and_framing() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = store
            .create_ticket(NewTicket {
                title: "Casse-briques".into(),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(store.framing(goal.id).unwrap(), Framing::Off);
        store.set_framing(goal.id, Framing::Interview).unwrap();
        assert_eq!(store.framing(goal.id).unwrap(), Framing::Interview);

        let qs = store
            .ask_questions(
                goal.id,
                1,
                &["Combien de vies ?".into(), " Clavier ? ".into()],
            )
            .unwrap();
        assert_eq!(qs[0].id.to_string(), "Q-1");
        assert_eq!(qs[1].text, "Clavier ?");
        assert!(store.answer_question(qs[0].id, "  ").is_err());
        let a = store.answer_question(qs[0].id, "3 vies").unwrap();
        assert_eq!(a.answer.as_deref(), Some("3 vies"));
        let all = store.questions(Some(goal.id)).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].asked_by, Role::ProjectManager);
        let q = store
            .ask_questions_as(Role::Architect, goal.id, 1, &["Résolution ?".into()])
            .unwrap();
        assert_eq!(store.question(q[0].id).unwrap().asked_by, Role::Architect);
        assert_eq!(all[1].answer, None);
        assert!(store.questions(Some(TicketId(9))).unwrap().is_empty());
        assert!(matches!(
            store.answer_question(QuestionId(9), "x"),
            Err(StoreError::QuestionNotFound(_))
        ));
        assert_eq!(
            store.question(qs[0].id).unwrap().reference(),
            "question à publier"
        );
        store.set_question_issue(qs[0].id, Some(12)).unwrap();
        assert_eq!(store.question(qs[0].id).unwrap().issue, Some(12));
        assert_eq!(store.question(qs[0].id).unwrap().reference(), "#12");
        assert!(store.set_question_issue(QuestionId(99), None).is_err());
    }
}
