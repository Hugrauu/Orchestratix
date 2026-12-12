//! Liens entre tickets dans Forgejo : ticket « rédaction des tests » d'une
//! tâche, et dépendances natives déjà posées.

use orchestratix_core::TicketId;
use rusqlite::{OptionalExtension, params};

use crate::{Result, Store};

impl Store {
    /// Numéro du ticket Forgejo « rédaction des tests » d'une tâche.
    pub fn test_issue(&self, ticket: TicketId) -> Result<Option<u64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT number FROM test_issues WHERE ticket_id = ?1",
                params![ticket.0 as i64],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|n| n as u64))
    }

    /// Enregistre (ou oublie, avec `None`) le ticket Forgejo « rédaction des
    /// tests » d'une tâche.
    pub fn set_test_issue(&mut self, ticket: TicketId, number: Option<u64>) -> Result<()> {
        match number {
            Some(n) => self.conn.execute(
                "INSERT OR REPLACE INTO test_issues (ticket_id, number) VALUES (?1, ?2)",
                params![ticket.0 as i64, n as i64],
            )?,
            None => self.conn.execute(
                "DELETE FROM test_issues WHERE ticket_id = ?1",
                params![ticket.0 as i64],
            )?,
        };
        Ok(())
    }

    /// Vrai si la dépendance `blocked` ← `blocker` a déjà été posée.
    pub fn has_issue_dependency(
        &self,
        repository: &str,
        blocked: u64,
        blocker: u64,
    ) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM issue_dependencies
                 WHERE repository = ?1 AND blocked = ?2 AND blocker = ?3",
                params![repository, blocked as i64, blocker as i64],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Retient qu'une dépendance a été posée (`true`) ou retirée (`false`).
    pub fn set_issue_dependency(
        &mut self,
        repository: &str,
        blocked: u64,
        blocker: u64,
        present: bool,
    ) -> Result<()> {
        let sql = if present {
            "INSERT OR IGNORE INTO issue_dependencies (repository, blocked, blocker)
             VALUES (?1, ?2, ?3)"
        } else {
            "DELETE FROM issue_dependencies
             WHERE repository = ?1 AND blocked = ?2 AND blocker = ?3"
        };
        self.conn
            .execute(sql, params![repository, blocked as i64, blocker as i64])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NewTicket;

    #[test]
    fn links_are_remembered() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(NewTicket {
                title: "Tâche".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(store.test_issue(t.id).unwrap(), None);
        store.set_test_issue(t.id, Some(7)).unwrap();
        assert_eq!(store.test_issue(t.id).unwrap(), Some(7));
        store.set_test_issue(t.id, None).unwrap();
        assert_eq!(store.test_issue(t.id).unwrap(), None);

        assert!(!store.has_issue_dependency("hugo/cb", 3, 7).unwrap());
        store.set_issue_dependency("hugo/cb", 3, 7, true).unwrap();
        store.set_issue_dependency("hugo/cb", 3, 7, true).unwrap();
        assert!(store.has_issue_dependency("hugo/cb", 3, 7).unwrap());
        assert!(!store.has_issue_dependency("hugo/autre", 3, 7).unwrap());
        store.set_issue_dependency("hugo/cb", 3, 7, false).unwrap();
        assert!(!store.has_issue_dependency("hugo/cb", 3, 7).unwrap());
    }
}
