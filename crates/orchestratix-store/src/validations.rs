//! Validations demandées au chef d'orchestre : chacune est un ticket Forgejo
//! (étiquette `validation`) qui lui est assigné, où il donne sa décision.

use rusqlite::{OptionalExtension, params};

use crate::{NOW, Result, Store, StoreError};

/// Ce que le chef d'orchestre valide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValidationKind {
    /// Dossier d'architecture d'un objectif.
    Architecture,
    /// Document de game design d'un objectif.
    GameDesign,
    /// Cahier des charges (exigences relues) d'un objectif.
    Requirements,
    /// Recette d'une version (démonstrations, puis livraison).
    Acceptance,
}

impl ValidationKind {
    /// Toutes les sortes de validations.
    pub const ALL: [ValidationKind; 4] = [
        ValidationKind::GameDesign,
        ValidationKind::Requirements,
        ValidationKind::Architecture,
        ValidationKind::Acceptance,
    ];

    fn code(self) -> &'static str {
        match self {
            ValidationKind::Architecture => "architecture",
            ValidationKind::GameDesign => "game_design",
            ValidationKind::Requirements => "requirements",
            ValidationKind::Acceptance => "acceptance",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }
}

/// Ticket de validation publié dans Forgejo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validation {
    /// Identifiant interne.
    pub id: i64,
    /// Dépôt (proprietaire/nom).
    pub repository: String,
    /// Sorte de validation.
    pub kind: ValidationKind,
    /// Ce qui est validé : numéro interne de l'objectif, ou version (`v0.1`).
    pub subject: String,
    /// Numéro du ticket Forgejo.
    pub issue: u64,
    /// Vrai tant que la décision n'est pas prise.
    pub open: bool,
    /// Décision retenue (« validé », ou les remarques du refus).
    pub decision: String,
}

const COLUMNS: &str = "id, repository, kind, subject, issue, open, decision";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Validation, String)> {
    let issue: i64 = r.get(4)?;
    Ok((
        Validation {
            id: r.get(0)?,
            repository: r.get(1)?,
            kind: ValidationKind::Architecture,
            subject: r.get(3)?,
            issue: issue as u64,
            open: r.get(5)?,
            decision: r.get(6)?,
        },
        r.get(2)?,
    ))
}

fn finish((mut v, kind): (Validation, String)) -> Result<Validation> {
    v.kind = ValidationKind::from_code(&kind)
        .ok_or_else(|| StoreError::Corrupt(format!("sorte de validation {kind}")))?;
    Ok(v)
}

impl Store {
    /// Enregistre le ticket Forgejo d'une validation, ouvert.
    pub fn record_validation(
        &mut self,
        repository: &str,
        kind: ValidationKind,
        subject: &str,
        issue: u64,
    ) -> Result<Validation> {
        self.conn.execute(
            "INSERT INTO validations (repository, kind, subject, issue) VALUES (?1, ?2, ?3, ?4)",
            params![repository, kind.code(), subject, issue as i64],
        )?;
        let id = self.conn.last_insert_rowid();
        self.validation(id)
    }

    /// Lit une validation.
    pub fn validation(&self, id: i64) -> Result<Validation> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM validations WHERE id = ?1"),
                [id],
                row,
            )
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("validation {id} inconnue")))
            .and_then(finish)
    }

    /// Validation encore ouverte pour ce sujet, s'il y en a une.
    pub fn open_validation(
        &self,
        repository: &str,
        kind: ValidationKind,
        subject: &str,
    ) -> Result<Option<Validation>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM validations
                     WHERE repository = ?1 AND kind = ?2 AND subject = ?3 AND open = 1
                     ORDER BY id DESC LIMIT 1"
                ),
                params![repository, kind.code(), subject],
                row,
            )
            .optional()?
            .map(finish)
            .transpose()
    }

    /// Validations d'un dépôt (de tous par défaut), les ouvertes seulement si
    /// demandé, de la plus ancienne à la plus récente.
    pub fn validations(
        &self,
        repository: Option<&str>,
        open_only: bool,
    ) -> Result<Vec<Validation>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM validations
             WHERE (?1 IS NULL OR repository = ?1) AND (?2 = 0 OR open = 1)
             ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![repository, open_only], row)?;
        rows.map(|r| finish(r?)).collect()
    }

    /// Ferme une validation avec la décision retenue.
    pub fn close_validation(&mut self, id: i64, decision: &str) -> Result<Validation> {
        self.conn.execute(
            &format!(
                "UPDATE validations SET open = 0, decision = ?2, closed_at = ({NOW}) WHERE id = ?1"
            ),
            params![id, decision],
        )?;
        self.validation(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_validation_is_opened_then_closed() {
        let mut store = Store::open_in_memory().unwrap();
        let v = store
            .record_validation("hugo/cb", ValidationKind::Acceptance, "v0.1", 7)
            .unwrap();
        assert!(v.open);
        assert_eq!(
            store
                .open_validation("hugo/cb", ValidationKind::Acceptance, "v0.1")
                .unwrap(),
            Some(v.clone())
        );
        assert!(
            store
                .open_validation("hugo/cb", ValidationKind::Acceptance, "v0.2")
                .unwrap()
                .is_none()
        );
        assert_eq!(store.validations(Some("hugo/cb"), true).unwrap().len(), 1);
        let closed = store.close_validation(v.id, "validé").unwrap();
        assert!(!closed.open);
        assert_eq!(closed.decision, "validé");
        assert!(store.validations(None, true).unwrap().is_empty());
        assert_eq!(store.validations(None, false).unwrap(), [closed]);
    }
}
