//! Dossiers à validation d'un objectif (architecture, …) : proposés par un
//! agent, relus par le chef de projet, validés par le chef d'orchestre.

use orchestratix_core::TicketId;
use rusqlite::{OptionalExtension, params};

use crate::{NOW, Result, Store, StoreError};

/// Sorte de dossier : chacune a son auteur et son document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DossierKind {
    /// Dossier d'architecture (architecte).
    Architecture,
    /// Document de game design d'un jeu (game designer).
    GameDesign,
}

impl DossierKind {
    /// Toutes les sortes de dossiers.
    pub const ALL: [DossierKind; 2] = [DossierKind::GameDesign, DossierKind::Architecture];

    fn code(self) -> &'static str {
        match self {
            DossierKind::Architecture => "architecture",
            DossierKind::GameDesign => "game_design",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }
}

/// Où en est un dossier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DossierStatus {
    /// À (ré)écrire par son auteur, avec les remarques reçues.
    ToWrite,
    /// Proposé : le chef de projet doit le relire.
    Proposed,
    /// Approuvé par le chef de projet : le chef d'orchestre doit le valider.
    AwaitingConductor,
    /// Validé par le chef d'orchestre : la suite peut commencer.
    Approved,
}

impl DossierStatus {
    fn code(self) -> &'static str {
        match self {
            DossierStatus::ToWrite => "to_write",
            DossierStatus::Proposed => "proposed",
            DossierStatus::AwaitingConductor => "awaiting_conductor",
            DossierStatus::Approved => "approved",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        [
            DossierStatus::ToWrite,
            DossierStatus::Proposed,
            DossierStatus::AwaitingConductor,
            DossierStatus::Approved,
        ]
        .into_iter()
        .find(|s| s.code() == code)
    }

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            DossierStatus::ToWrite => "à réécrire",
            DossierStatus::Proposed => "à relire par le chef de projet",
            DossierStatus::AwaitingConductor => "à valider par le chef d'orchestre",
            DossierStatus::Approved => "validé",
        }
    }
}

/// Dossier d'un objectif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dossier {
    /// Sorte de dossier.
    pub kind: DossierKind,
    /// Objectif (ticket racine) concerné.
    pub objective: TicketId,
    /// Dépôt (proprietaire/nom).
    pub repository: String,
    /// État.
    pub status: DossierStatus,
    /// Dernière version proposée du document (Markdown).
    pub content: String,
    /// Pull request Forgejo de la proposition, s'il y en a une.
    pub pull_request: Option<u64>,
    /// Refus du chef de projet depuis la dernière décision du chef d'orchestre.
    pub refusals: u32,
    /// Nombre de propositions écrites par l'auteur.
    pub proposals: u32,
    /// Remarques à prendre en compte (chef de projet ou le chef d'orchestre).
    pub note: String,
}

const COLUMNS: &str =
    "kind, objective_id, repository, status, content, pull_request, refusals, proposals, note";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Dossier, String, String)> {
    let objective: i64 = r.get(1)?;
    let pr: Option<i64> = r.get(5)?;
    Ok((
        Dossier {
            kind: DossierKind::Architecture,
            objective: TicketId(objective as u64),
            repository: r.get(2)?,
            status: DossierStatus::ToWrite,
            content: r.get(4)?,
            pull_request: pr.map(|n| n as u64),
            refusals: r.get(6)?,
            proposals: r.get(7)?,
            note: r.get(8)?,
        },
        r.get(0)?,
        r.get(3)?,
    ))
}

fn finish((mut d, kind, status): (Dossier, String, String)) -> Result<Dossier> {
    d.kind = DossierKind::from_code(&kind)
        .ok_or_else(|| StoreError::Corrupt(format!("sorte de dossier {kind}")))?;
    d.status = DossierStatus::from_code(&status)
        .ok_or_else(|| StoreError::Corrupt(format!("état de dossier {status}")))?;
    Ok(d)
}

impl Store {
    /// Dossier d'une sorte pour un objectif, s'il existe.
    pub fn dossier(&self, kind: DossierKind, objective: TicketId) -> Result<Option<Dossier>> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM dossiers WHERE kind = ?1 AND objective_id = ?2"),
                params![kind.code(), objective.0 as i64],
                row,
            )
            .optional()?
            .map(finish)
            .transpose()
    }

    /// Tous les dossiers d'une sorte, par objectif.
    pub fn dossiers(&self, kind: DossierKind) -> Result<Vec<Dossier>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM dossiers WHERE kind = ?1 ORDER BY objective_id"
        ))?;
        let rows = stmt.query_map(params![kind.code()], row)?;
        rows.map(|r| finish(r?)).collect()
    }

    /// Enregistre une nouvelle proposition : elle part en relecture chez le
    /// chef de projet.
    pub fn propose_dossier(
        &mut self,
        kind: DossierKind,
        objective: TicketId,
        repository: &str,
        content: &str,
        pull_request: Option<u64>,
    ) -> Result<Dossier> {
        self.conn.execute(
            &format!(
                "INSERT INTO dossiers (kind, objective_id, repository, status, content, pull_request, proposals)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)
                 ON CONFLICT (kind, objective_id) DO UPDATE SET
                     repository = excluded.repository, status = excluded.status,
                     content = excluded.content, pull_request = excluded.pull_request,
                     proposals = proposals + 1, updated_at = ({NOW})"
            ),
            params![
                kind.code(),
                objective.0 as i64,
                repository,
                DossierStatus::Proposed.code(),
                content,
                pull_request.map(|n| n as i64)
            ],
        )?;
        Ok(self
            .dossier(kind, objective)?
            .expect("dossier enregistré à l'instant"))
    }

    /// Change l'état d'un dossier. `note` remplace les remarques quand elle
    /// est donnée. Un refus du chef de projet (retour à « à réécrire » depuis
    /// « proposé ») est compté ; une décision du chef d'orchestre remet le compte à zéro.
    pub fn set_dossier_status(
        &mut self,
        kind: DossierKind,
        objective: TicketId,
        status: DossierStatus,
        note: Option<&str>,
    ) -> Result<Dossier> {
        let current = self.dossier(kind, objective)?.ok_or_else(|| {
            StoreError::Corrupt(format!(
                "pas de dossier pour l'objectif d'identifiant interne {}",
                objective.0
            ))
        })?;
        let refusals = match (current.status, status) {
            (DossierStatus::Proposed, DossierStatus::ToWrite) => current.refusals + 1,
            (DossierStatus::AwaitingConductor, _) | (_, DossierStatus::Approved) => 0,
            _ => current.refusals,
        };
        self.conn.execute(
            &format!(
                "UPDATE dossiers SET status = ?3, refusals = ?4,
                     note = COALESCE(?5, note), updated_at = ({NOW})
                 WHERE kind = ?1 AND objective_id = ?2"
            ),
            params![
                kind.code(),
                objective.0 as i64,
                status.code(),
                refusals,
                note
            ],
        )?;
        Ok(self
            .dossier(kind, objective)?
            .expect("dossier lu à l'instant"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: DossierKind = DossierKind::Architecture;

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
        assert!(store.dossier(A, id).unwrap().is_none());
        let a = store
            .propose_dossier(A, id, "hugo/cb", "# Architecture", Some(3))
            .unwrap();
        assert_eq!(a.status, DossierStatus::Proposed);
        assert_eq!(a.kind, A);
        assert_eq!((a.proposals, a.refusals), (1, 0));
        let a = store
            .set_dossier_status(A, id, DossierStatus::ToWrite, Some("Manque les états"))
            .unwrap();
        assert_eq!(a.refusals, 1);
        assert_eq!(a.note, "Manque les états");
        let a = store
            .propose_dossier(A, id, "hugo/cb", "# Architecture v2", Some(3))
            .unwrap();
        assert_eq!((a.proposals, a.refusals), (2, 1));
        assert_eq!(a.content, "# Architecture v2");
        let a = store
            .set_dossier_status(A, id, DossierStatus::AwaitingConductor, None)
            .unwrap();
        assert_eq!(a.note, "Manque les états");
        // Le chef d'orchestre refuse : le compte des refus du chef de projet repart de zéro.
        let a = store
            .set_dossier_status(A, id, DossierStatus::ToWrite, Some("Trop compliqué"))
            .unwrap();
        assert_eq!(a.refusals, 0);
        store
            .propose_dossier(A, id, "hugo/cb", "# Architecture v3", None)
            .unwrap();
        store
            .set_dossier_status(A, id, DossierStatus::AwaitingConductor, None)
            .unwrap();
        let a = store
            .set_dossier_status(A, id, DossierStatus::Approved, None)
            .unwrap();
        assert_eq!(a.status, DossierStatus::Approved);
        assert_eq!(a.pull_request, None);
        assert_eq!(store.dossiers(A).unwrap().len(), 1);
        // Une autre sorte de dossier sur le même objectif reste à part.
        let g = DossierKind::GameDesign;
        assert!(store.dossier(g, id).unwrap().is_none());
        store
            .propose_dossier(g, id, "hugo/cb", "# Game design", Some(4))
            .unwrap();
        assert_eq!(store.dossiers(g).unwrap().len(), 1);
        assert_eq!(
            store.dossier(A, id).unwrap().unwrap().status,
            DossierStatus::Approved
        );
    }

    #[test]
    fn architectures_of_schema_16_are_kept() {
        let path = std::env::temp_dir().join(format!("orchestratix-v16-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let goal = {
            let mut store = Store::open(&path).unwrap();
            let goal = store
                .create_ticket(crate::NewTicket {
                    title: "Objectif".into(),
                    goal: true,
                    ..Default::default()
                })
                .unwrap()
                .id;
            // Retour au schéma 16 : la table architectures d'avant.
            store
                .conn
                .execute_batch(&format!(
                    "DROP TABLE dossiers;
                     DROP INDEX tickets_number;
                     ALTER TABLE tickets DROP COLUMN number;
                     ALTER TABLE tickets DROP COLUMN game;
                     ALTER TABLE questions DROP COLUMN issue;
                     CREATE TABLE architectures (
                        objective_id INTEGER PRIMARY KEY REFERENCES tickets(id),
                        repository TEXT NOT NULL, status TEXT NOT NULL,
                        content TEXT NOT NULL DEFAULT '', pull_request INTEGER,
                        refusals INTEGER NOT NULL DEFAULT 0,
                        proposals INTEGER NOT NULL DEFAULT 0,
                        note TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT '');
                     INSERT INTO architectures
                        (objective_id, repository, status, content, pull_request, proposals, note)
                        VALUES ({}, 'hugo/cb', 'approved', '# Architecture', 7, 2, 'ok');
                     PRAGMA user_version = 16;",
                    goal.0
                ))
                .unwrap();
            crate::requirements_before_openspec(&store.conn);
            goal
        };
        let store = Store::open(&path).unwrap();
        let a = store.dossier(A, goal).unwrap().unwrap();
        assert_eq!(a.status, DossierStatus::Approved);
        assert_eq!((a.pull_request, a.proposals), (Some(7), 2));
        assert_eq!(
            (a.content.as_str(), a.note.as_str()),
            ("# Architecture", "ok")
        );
        drop(store);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }
}
