//! Dossier d'architecture d'un objectif : proposé par l'architecte, relu par
//! le chef de projet, validé par Hugo.

use orchestratix_core::TicketId;
use rusqlite::{OptionalExtension, params};

use crate::{NOW, Result, Store, StoreError};

/// Où en est le dossier d'architecture d'un objectif.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchitectureStatus {
    /// À (ré)écrire par l'architecte, avec les remarques reçues.
    ToWrite,
    /// Proposé : le chef de projet doit le relire.
    Proposed,
    /// Approuvé par le chef de projet : Hugo doit le valider.
    AwaitingHugo,
    /// Validé par Hugo : le découpage peut commencer.
    Approved,
}

impl ArchitectureStatus {
    fn code(self) -> &'static str {
        match self {
            ArchitectureStatus::ToWrite => "to_write",
            ArchitectureStatus::Proposed => "proposed",
            ArchitectureStatus::AwaitingHugo => "awaiting_hugo",
            ArchitectureStatus::Approved => "approved",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        [
            ArchitectureStatus::ToWrite,
            ArchitectureStatus::Proposed,
            ArchitectureStatus::AwaitingHugo,
            ArchitectureStatus::Approved,
        ]
        .into_iter()
        .find(|s| s.code() == code)
    }

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            ArchitectureStatus::ToWrite => "à réécrire",
            ArchitectureStatus::Proposed => "à relire par le chef de projet",
            ArchitectureStatus::AwaitingHugo => "à valider par Hugo",
            ArchitectureStatus::Approved => "validée",
        }
    }
}

/// Dossier d'architecture d'un objectif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Architecture {
    /// Objectif (ticket racine) concerné.
    pub objective: TicketId,
    /// Dépôt (proprietaire/nom).
    pub repository: String,
    /// État.
    pub status: ArchitectureStatus,
    /// Dernière version proposée du document (Markdown).
    pub content: String,
    /// Pull request Forgejo de la proposition, s'il y en a une.
    pub pull_request: Option<u64>,
    /// Refus du chef de projet depuis la dernière décision d'Hugo.
    pub refusals: u32,
    /// Nombre de propositions écrites par l'architecte.
    pub proposals: u32,
    /// Remarques à prendre en compte (chef de projet ou Hugo).
    pub note: String,
}

const COLUMNS: &str =
    "objective_id, repository, status, content, pull_request, refusals, proposals, note";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Architecture, String)> {
    let objective: i64 = r.get(0)?;
    let status: String = r.get(2)?;
    let pr: Option<i64> = r.get(4)?;
    Ok((
        Architecture {
            objective: TicketId(objective as u64),
            repository: r.get(1)?,
            status: ArchitectureStatus::ToWrite,
            content: r.get(3)?,
            pull_request: pr.map(|n| n as u64),
            refusals: r.get(5)?,
            proposals: r.get(6)?,
            note: r.get(7)?,
        },
        status,
    ))
}

fn finish((mut a, status): (Architecture, String)) -> Result<Architecture> {
    a.status = ArchitectureStatus::from_code(&status)
        .ok_or_else(|| StoreError::Corrupt(format!("état d'architecture {status}")))?;
    Ok(a)
}

impl Store {
    /// Dossier d'architecture d'un objectif, s'il existe.
    pub fn architecture(&self, objective: TicketId) -> Result<Option<Architecture>> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM architectures WHERE objective_id = ?1"),
                params![objective.0 as i64],
                row,
            )
            .optional()?
            .map(finish)
            .transpose()
    }

    /// Tous les dossiers d'architecture, par objectif.
    pub fn architectures(&self) -> Result<Vec<Architecture>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM architectures ORDER BY objective_id"
        ))?;
        let rows = stmt.query_map([], row)?;
        rows.map(|r| finish(r?)).collect()
    }

    /// Enregistre une nouvelle proposition de l'architecte : elle part en
    /// relecture chez le chef de projet.
    pub fn propose_architecture(
        &mut self,
        objective: TicketId,
        repository: &str,
        content: &str,
        pull_request: Option<u64>,
    ) -> Result<Architecture> {
        self.conn.execute(
            &format!(
                "INSERT INTO architectures (objective_id, repository, status, content, pull_request, proposals)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1)
                 ON CONFLICT (objective_id) DO UPDATE SET
                     repository = excluded.repository, status = excluded.status,
                     content = excluded.content, pull_request = excluded.pull_request,
                     proposals = proposals + 1, updated_at = ({NOW})"
            ),
            params![
                objective.0 as i64,
                repository,
                ArchitectureStatus::Proposed.code(),
                content,
                pull_request.map(|n| n as i64)
            ],
        )?;
        Ok(self
            .architecture(objective)?
            .expect("architecture enregistrée à l'instant"))
    }

    /// Change l'état d'un dossier. `note` remplace les remarques quand elle
    /// est donnée. Un refus du chef de projet (retour à « à réécrire » depuis
    /// « proposé ») est compté ; une décision d'Hugo remet le compte à zéro.
    pub fn set_architecture_status(
        &mut self,
        objective: TicketId,
        status: ArchitectureStatus,
        note: Option<&str>,
    ) -> Result<Architecture> {
        let current = self
            .architecture(objective)?
            .ok_or_else(|| StoreError::Corrupt(format!("pas d'architecture pour {objective}")))?;
        let refusals = match (current.status, status) {
            (ArchitectureStatus::Proposed, ArchitectureStatus::ToWrite) => current.refusals + 1,
            (ArchitectureStatus::AwaitingHugo, _) | (_, ArchitectureStatus::Approved) => 0,
            _ => current.refusals,
        };
        self.conn.execute(
            &format!(
                "UPDATE architectures SET status = ?2, refusals = ?3,
                     note = COALESCE(?4, note), updated_at = ({NOW})
                 WHERE objective_id = ?1"
            ),
            params![objective.0 as i64, status.code(), refusals, note],
        )?;
        Ok(self
            .architecture(objective)?
            .expect("architecture lue à l'instant"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_review_and_validation() {
        let mut store = Store::open_in_memory().unwrap();
        let id = store
            .create_ticket(crate::NewTicket {
                title: "Objectif".into(),
                goal: true,
                ..Default::default()
            })
            .unwrap()
            .id;
        assert!(store.architecture(id).unwrap().is_none());
        let a = store
            .propose_architecture(id, "hugo/cb", "# Architecture", Some(3))
            .unwrap();
        assert_eq!(a.status, ArchitectureStatus::Proposed);
        assert_eq!((a.proposals, a.refusals), (1, 0));
        let a = store
            .set_architecture_status(id, ArchitectureStatus::ToWrite, Some("Manque les états"))
            .unwrap();
        assert_eq!(a.refusals, 1);
        assert_eq!(a.note, "Manque les états");
        let a = store
            .propose_architecture(id, "hugo/cb", "# Architecture v2", Some(3))
            .unwrap();
        assert_eq!((a.proposals, a.refusals), (2, 1));
        assert_eq!(a.content, "# Architecture v2");
        let a = store
            .set_architecture_status(id, ArchitectureStatus::AwaitingHugo, None)
            .unwrap();
        assert_eq!(a.note, "Manque les états");
        // Hugo refuse : le compte des refus du chef de projet repart de zéro.
        let a = store
            .set_architecture_status(id, ArchitectureStatus::ToWrite, Some("Trop compliqué"))
            .unwrap();
        assert_eq!(a.refusals, 0);
        store
            .propose_architecture(id, "hugo/cb", "# Architecture v3", None)
            .unwrap();
        store
            .set_architecture_status(id, ArchitectureStatus::AwaitingHugo, None)
            .unwrap();
        let a = store
            .set_architecture_status(id, ArchitectureStatus::Approved, None)
            .unwrap();
        assert_eq!(a.status, ArchitectureStatus::Approved);
        assert_eq!(a.pull_request, None);
        assert_eq!(store.architectures().unwrap().len(), 1);
    }
}
