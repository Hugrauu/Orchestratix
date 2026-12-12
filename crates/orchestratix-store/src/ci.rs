//! Dernier état connu de la CI : un relevé par PR ouverte et un pour la
//! branche principale de chaque dépôt, écrit par `orchestratix equipe` et lu
//! par l'interface et `etat`.

use orchestratix_core::TicketId;
use rusqlite::params;

use crate::{Result, Store};

/// Numéro de PR réservé à la branche principale.
pub const MAIN_BRANCH: u64 = 0;

/// Verdict de la CI sur un commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiVerdict {
    /// Aucune CI n'a démarré.
    None,
    /// En cours.
    Pending,
    /// Réussie.
    Success,
    /// En échec.
    Failure,
}

impl CiVerdict {
    fn code(self) -> &'static str {
        match self {
            CiVerdict::None => "none",
            CiVerdict::Pending => "pending",
            CiVerdict::Success => "success",
            CiVerdict::Failure => "failure",
        }
    }

    fn from_code(code: &str) -> Self {
        match code {
            "pending" => CiVerdict::Pending,
            "success" => CiVerdict::Success,
            "failure" => CiVerdict::Failure,
            _ => CiVerdict::None,
        }
    }

    /// Libellé court en français.
    pub fn label(self) -> &'static str {
        match self {
            CiVerdict::None => "pas de CI",
            CiVerdict::Pending => "en cours",
            CiVerdict::Success => "verte",
            CiVerdict::Failure => "rouge",
        }
    }
}

/// Relevé de la CI pour une PR ou pour la branche principale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRecord {
    /// Dépôt (`proprietaire/nom`).
    pub repository: String,
    /// Numéro de la PR, ou [`MAIN_BRANCH`].
    pub pull_request: u64,
    /// Ticket de la PR.
    pub ticket: Option<TicketId>,
    /// Titre affiché (titre du ticket, ou nom de la branche).
    pub title: String,
    /// Commit vérifié.
    pub sha: String,
    /// Verdict.
    pub state: CiVerdict,
    /// Vérifications en échec ou en cours, séparées par des virgules.
    pub detail: String,
    /// Lien vers le journal de la vérification la plus utile.
    pub url: String,
    /// Heure locale du relevé (HH:MM), remplie à la lecture.
    pub time: String,
}

impl CiRecord {
    /// Vrai pour la branche principale.
    pub fn is_main(&self) -> bool {
        self.pull_request == MAIN_BRANCH
    }
}

impl Store {
    /// Enregistre le dernier état de la CI d'une PR ou de la branche
    /// principale.
    pub fn record_ci(&mut self, r: &CiRecord) -> Result<()> {
        self.conn.execute(
            &format!(
                "INSERT INTO ci_status
                    (repository, pull_request, ticket_id, title, sha, state, detail, url, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, {})
                 ON CONFLICT (repository, pull_request) DO UPDATE SET
                    ticket_id = ?3, title = ?4, sha = ?5, state = ?6, detail = ?7, url = ?8,
                    updated_at = excluded.updated_at",
                crate::NOW
            ),
            params![
                r.repository,
                r.pull_request as i64,
                r.ticket.map(|t| t.0 as i64),
                r.title,
                r.sha,
                r.state.code(),
                r.detail,
                r.url,
            ],
        )?;
        Ok(())
    }

    /// Oublie les PR d'un dépôt qui ne sont plus ouvertes.
    pub fn forget_ci(&mut self, repository: &str, open: &[u64]) -> Result<()> {
        let rows: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT pull_request FROM ci_status WHERE repository = ?1 AND pull_request <> 0",
            )?;
            stmt.query_map([repository], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for n in rows {
            if !open.contains(&(n as u64)) {
                self.conn.execute(
                    "DELETE FROM ci_status WHERE repository = ?1 AND pull_request = ?2",
                    params![repository, n],
                )?;
            }
        }
        Ok(())
    }

    /// Relevés de la CI : branches principales d'abord, puis les PR.
    pub fn ci_records(&self) -> Result<Vec<CiRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT repository, pull_request, ticket_id, title, sha, state, detail, url,
                    strftime('%H:%M', updated_at, 'localtime')
             FROM ci_status ORDER BY pull_request <> 0, repository, pull_request DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CiRecord {
                repository: r.get(0)?,
                pull_request: r.get::<_, i64>(1)? as u64,
                ticket: r.get::<_, Option<i64>>(2)?.map(|t| TicketId(t as u64)),
                title: r.get(3)?,
                sha: r.get(4)?,
                state: CiVerdict::from_code(&r.get::<_, String>(5)?),
                detail: r.get(6)?,
                url: r.get(7)?,
                time: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(pr: u64, state: CiVerdict) -> CiRecord {
        CiRecord {
            repository: "hugo/casse-briques".into(),
            pull_request: pr,
            ticket: (pr != MAIN_BRANCH).then_some(TicketId(pr + 10)),
            title: format!("PR {pr}"),
            sha: "abc".into(),
            state,
            detail: String::new(),
            url: String::new(),
            time: String::new(),
        }
    }

    #[test]
    fn records_are_updated_and_closed_prs_forgotten() {
        let mut s = Store::open_in_memory().unwrap();
        s.record_ci(&record(3, CiVerdict::Pending)).unwrap();
        s.record_ci(&record(MAIN_BRANCH, CiVerdict::Success))
            .unwrap();
        s.record_ci(&record(4, CiVerdict::Failure)).unwrap();
        s.record_ci(&record(3, CiVerdict::Success)).unwrap();
        let all = s.ci_records().unwrap();
        assert_eq!(all.len(), 3);
        assert!(all[0].is_main());
        assert_eq!(all[1].pull_request, 4);
        assert_eq!(all[2].state, CiVerdict::Success);
        assert_eq!(all[2].ticket, Some(TicketId(13)));
        assert_eq!(all[0].time.len(), 5);

        s.forget_ci("hugo/casse-briques", &[4]).unwrap();
        let left: Vec<u64> = s
            .ci_records()
            .unwrap()
            .iter()
            .map(|r| r.pull_request)
            .collect();
        assert_eq!(left, vec![MAIN_BRANCH, 4]);
    }
}
