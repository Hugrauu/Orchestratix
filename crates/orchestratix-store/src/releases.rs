//! Versions livrées par le responsable release.

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store};

/// Version livrée d'un dépôt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Dépôt (proprietaire/nom).
    pub repository: String,
    /// Version, par exemple `v0.1` (c'est aussi l'étiquette git).
    pub version: String,
    /// Commit livré.
    pub commit: String,
    /// Adresse de la release dans la forge.
    pub url: String,
    /// Date de livraison (UTC, ISO 8601).
    pub released_at: String,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Release> {
    Ok(Release {
        repository: r.get(0)?,
        version: r.get(1)?,
        commit: r.get(2)?,
        url: r.get(3)?,
        released_at: r.get(4)?,
    })
}

const COLUMNS: &str = "repository, version, commit_sha, url, released_at";

impl Store {
    /// Enregistre une version livrée (remplace un enregistrement précédent).
    pub fn record_release(
        &mut self,
        repository: &str,
        version: &str,
        commit: &str,
        url: &str,
    ) -> Result<Release> {
        self.conn.execute(
            "INSERT OR REPLACE INTO releases (repository, version, commit_sha, url)
             VALUES (?1, ?2, ?3, ?4)",
            params![repository, version, commit, url],
        )?;
        Ok(self
            .release(repository, version)?
            .expect("version enregistrée à l'instant"))
    }

    /// Version livrée, si elle l'a été.
    pub fn release(&self, repository: &str, version: &str) -> Result<Option<Release>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM releases WHERE repository = ?1 AND version = ?2"),
                params![repository, version],
                row,
            )
            .optional()?)
    }

    /// Date du jour (UTC, AAAA-MM-JJ), selon SQLite.
    pub fn today(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT date('now')", [], |r| r.get(0))?)
    }

    /// Versions livrées d'un dépôt, de la plus ancienne à la plus récente.
    pub fn releases(&self, repository: &str) -> Result<Vec<Release>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM releases WHERE repository = ?1 ORDER BY released_at, version"
        ))?;
        let rows = stmt.query_map(params![repository], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_are_recorded_once_per_version() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(store.release("hugo/cb", "v0.1").unwrap().is_none());
        store
            .record_release("hugo/cb", "v0.1", "abc", "http://f/r/1")
            .unwrap();
        store
            .record_release("hugo/cb", "v0.1", "def", "http://f/r/2")
            .unwrap();
        let all = store.releases("hugo/cb").unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].commit, "def");
        assert!(store.releases("hugo/autre").unwrap().is_empty());
    }
}
