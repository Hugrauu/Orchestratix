//! Stockage SQLite d'Orchestratix.
//!
//! Un seul fichier contient l'état de l'entreprise : les tickets et le journal
//! de tout ce qui leur arrive. Chaque changement d'état est écrit dans une
//! transaction avec son entrée de journal, pour qu'un redémarrage reprenne
//! exactement là où le travail s'était arrêté.

use std::path::Path;

use orchestratix_core::{
    Priority, RequirementId, Ticket, TicketId, TicketStatus, TransitionError, VerificationId,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

/// Erreur de stockage.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Erreur SQLite.
    #[error("base de données : {0}")]
    Sql(#[from] rusqlite::Error),
    /// Le ticket demandé n'existe pas.
    #[error("le ticket d'identifiant interne {} n'existe pas", .0.0)]
    NotFound(TicketId),
    /// Aucun ticket ne porte ce numéro dans ce projet.
    #[error("le projet {repository} n'a pas de ticket n° {number}")]
    NumberNotFound {
        /// Projet (`proprietaire/nom`).
        repository: String,
        /// Numéro cherché.
        number: u64,
    },
    /// Changement d'état refusé.
    #[error(transparent)]
    Transition(#[from] TransitionError),
    /// L'exigence demandée n'existe pas.
    #[error("l'exigence {0} n'existe pas")]
    RequirementNotFound(RequirementId),
    /// La question demandée n'existe pas.
    #[error("la question {0} n'existe pas")]
    QuestionNotFound(QuestionId),
    /// La vérification demandée n'existe pas.
    #[error("la vérification {0} n'existe pas")]
    VerificationNotFound(VerificationId),
    /// Changement d'état d'exigence refusé, ou donnée refusée.
    #[error("{0}")]
    Invalid(String),
    /// Donnée enregistrée illisible (base modifiée à la main ?).
    #[error("donnée invalide en base : {0}")]
    Corrupt(String),
}

mod activity;
mod ci;
mod dossiers;
mod links;
mod orders;
mod questions;
mod releases;
mod requirements;
mod validations;
pub use activity::{Activity, Busy, FeedItem, TeamStatus};
pub use ci::{CiRecord, CiVerdict, MAIN_BRANCH};
pub use dossiers::{Dossier, DossierKind, DossierStatus};
pub use orders::{Order, OrderKind, OrderStatus};
pub use questions::{Framing, Question, QuestionId};
pub use releases::Release;
pub use requirements::{NewRequirement, NewVerification};
pub use validations::{Validation, ValidationKind};

/// Raccourci pour les résultats du stockage.
pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Données d'un nouveau ticket.
#[derive(Debug, Clone, Default)]
pub struct NewTicket {
    /// Titre court.
    pub title: String,
    /// Description libre.
    pub description: String,
    /// Critères d'acceptation.
    pub acceptance_criteria: Vec<String>,
    /// Priorité.
    pub priority: Priority,
    /// Dépôt de la forge (`proprietaire/nom`).
    pub repository: Option<String>,
    /// Ticket parent (l'objectif découpé, ou le ticket redécoupé).
    pub parent: Option<TicketId>,
    /// Objectif à découper par le chef de projet plutôt que tâche.
    pub goal: bool,
    /// Anomalie remontée par les tests.
    pub anomaly: bool,
}

/// Entrée du journal d'un ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketEvent {
    /// Identifiant, croissant dans le temps.
    pub id: i64,
    /// Date (UTC, ISO 8601).
    pub at: String,
    /// Nouvel état, si l'entrée est un changement d'état.
    pub status: Option<TicketStatus>,
    /// Explication libre.
    pub note: String,
}

/// Version du schéma écrite dans `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 24;

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";

/// Emplacement par défaut de la base :
/// `$XDG_DATA_HOME/orchestratix/orchestratix.db`, sinon
/// `~/.local/share/orchestratix/orchestratix.db`.
pub fn default_path() -> Option<std::path::PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })?;
    Some(data.join("orchestratix").join("orchestratix.db"))
}

/// Accès à la base.
pub struct Store {
    conn: Connection,
    free_wheel: bool,
}

impl Store {
    /// Ouvre (ou crée) la base à cet emplacement.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    /// Base en mémoire, pour les tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // L'équipe, sa file GPU et l'interface ouvrent chacune la base : on
        // attend un peu plutôt que d'échouer quand une autre écrit.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "schéma {version} plus récent que ce programme ({SCHEMA_VERSION})"
            )));
        }
        if version < 1 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE tickets (
                    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
                    title               TEXT NOT NULL,
                    description         TEXT NOT NULL DEFAULT '',
                    acceptance_criteria TEXT NOT NULL DEFAULT '[]',
                    priority            INTEGER NOT NULL,
                    status              TEXT NOT NULL,
                    assignee            INTEGER,
                    parent              INTEGER REFERENCES tickets(id),
                    repository          TEXT,
                    branch              TEXT,
                    pull_request        INTEGER,
                    review_rejections   INTEGER NOT NULL DEFAULT 0,
                    created_at          TEXT NOT NULL DEFAULT ({NOW}),
                    updated_at          TEXT NOT NULL DEFAULT ({NOW})
                );
                CREATE TABLE ticket_events (
                    id        INTEGER PRIMARY KEY AUTOINCREMENT,
                    ticket_id INTEGER NOT NULL REFERENCES tickets(id),
                    at        TEXT NOT NULL DEFAULT ({NOW}),
                    status    TEXT,
                    note      TEXT NOT NULL DEFAULT ''
                );
                CREATE INDEX ticket_events_ticket ON ticket_events(ticket_id);
                PRAGMA user_version = 1;
                COMMIT;"
            ))?;
        }
        if version < 2 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN review_feedback TEXT;
                PRAGMA user_version = 2;
                COMMIT;",
            )?;
        }
        if version < 3 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN approved_commit TEXT;
                ALTER TABLE tickets ADD COLUMN tested_commit TEXT;
                PRAGMA user_version = 3;
                COMMIT;",
            )?;
        }
        if version < 4 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN goal INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 4;
                COMMIT;",
            )?;
        }
        if version < 5 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN issue INTEGER;
                ALTER TABLE tickets ADD COLUMN synced_event INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 5;
                COMMIT;",
            )?;
        }
        if version < 6 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE requirements (
                    id          INTEGER PRIMARY KEY AUTOINCREMENT,
                    repository  TEXT NOT NULL,
                    statement   TEXT NOT NULL,
                    criterion   TEXT NOT NULL DEFAULT '',
                    priority    TEXT NOT NULL,
                    version     TEXT,
                    origin      TEXT NOT NULL DEFAULT '',
                    status      TEXT NOT NULL,
                    review_note TEXT,
                    created_at  TEXT NOT NULL DEFAULT ({NOW}),
                    updated_at  TEXT NOT NULL DEFAULT ({NOW})
                );
                CREATE TABLE verifications (
                    id                INTEGER PRIMARY KEY AUTOINCREMENT,
                    repository        TEXT NOT NULL,
                    title             TEXT NOT NULL,
                    method            TEXT NOT NULL,
                    procedure         TEXT NOT NULL DEFAULT '',
                    success_criterion TEXT NOT NULL DEFAULT '',
                    created_at        TEXT NOT NULL DEFAULT ({NOW})
                );
                CREATE TABLE verification_requirements (
                    verification_id INTEGER NOT NULL REFERENCES verifications(id),
                    requirement_id  INTEGER NOT NULL REFERENCES requirements(id),
                    PRIMARY KEY (verification_id, requirement_id)
                );
                CREATE TABLE verification_results (
                    id              INTEGER PRIMARY KEY AUTOINCREMENT,
                    verification_id INTEGER NOT NULL REFERENCES verifications(id),
                    passed          INTEGER NOT NULL,
                    commit_sha      TEXT,
                    note            TEXT NOT NULL DEFAULT '',
                    at              TEXT NOT NULL DEFAULT ({NOW})
                );
                CREATE INDEX verification_results_verification
                    ON verification_results(verification_id);
                CREATE TABLE ticket_requirements (
                    ticket_id      INTEGER NOT NULL REFERENCES tickets(id),
                    requirement_id INTEGER NOT NULL REFERENCES requirements(id),
                    PRIMARY KEY (ticket_id, requirement_id)
                );
                PRAGMA user_version = 6;
                COMMIT;"
            ))?;
        }
        if version < 7 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE questions (
                    id          INTEGER PRIMARY KEY AUTOINCREMENT,
                    ticket_id   INTEGER NOT NULL REFERENCES tickets(id),
                    round       INTEGER NOT NULL,
                    text        TEXT NOT NULL,
                    answer      TEXT,
                    asked_at    TEXT NOT NULL DEFAULT ({NOW}),
                    answered_at TEXT
                );
                CREATE INDEX questions_ticket ON questions(ticket_id);
                ALTER TABLE tickets ADD COLUMN framing TEXT NOT NULL DEFAULT 'off';
                PRAGMA user_version = 7;
                COMMIT;"
            ))?;
        }
        if version < 8 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN anomaly INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 8;
                COMMIT;",
            )?;
        }
        if version < 9 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE verifications ADD COLUMN approved INTEGER;
                ALTER TABLE verifications ADD COLUMN review_note TEXT;
                PRAGMA user_version = 9;
                COMMIT;",
            )?;
        }
        if version < 10 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE releases (
                    repository  TEXT NOT NULL,
                    version     TEXT NOT NULL,
                    commit_sha  TEXT NOT NULL,
                    url         TEXT NOT NULL,
                    released_at TEXT NOT NULL DEFAULT ({NOW}),
                    PRIMARY KEY (repository, version)
                );
                PRAGMA user_version = 10;
                COMMIT;"
            ))?;
        }
        if version < 11 {
            conn.execute_batch(
                "BEGIN;
                CREATE TABLE test_issues (
                    ticket_id INTEGER PRIMARY KEY REFERENCES tickets(id),
                    number    INTEGER NOT NULL
                );
                CREATE TABLE issue_dependencies (
                    repository TEXT NOT NULL,
                    blocked    INTEGER NOT NULL,
                    blocker    INTEGER NOT NULL,
                    PRIMARY KEY (repository, blocked, blocker)
                );
                PRAGMA user_version = 11;
                COMMIT;",
            )?;
        }
        if version < 12 {
            // Activité en direct, lue par l'interface (aucune décision n'en
            // dépend).
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE activity (
                    role      TEXT PRIMARY KEY,
                    busy      TEXT NOT NULL,
                    ticket_id INTEGER,
                    step      TEXT NOT NULL DEFAULT '',
                    since     TEXT NOT NULL DEFAULT ({NOW}),
                    tokens    INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE team_status (
                    id                INTEGER PRIMARY KEY CHECK (id = 1),
                    pid               INTEGER,
                    started_at        TEXT,
                    model             TEXT,
                    gpu_busy          INTEGER NOT NULL DEFAULT 0,
                    gpu_waiting       INTEGER NOT NULL DEFAULT 0,
                    tokens_per_second REAL
                );
                PRAGMA user_version = 12;
                COMMIT;"
            ))?;
        }
        if version < 13 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE orders (
                    id         INTEGER PRIMARY KEY AUTOINCREMENT,
                    kind       TEXT NOT NULL,
                    ticket_id  INTEGER,
                    repository TEXT,
                    label      TEXT NOT NULL,
                    status     TEXT NOT NULL,
                    note       TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL DEFAULT ({NOW})
                );
                ALTER TABLE team_status ADD COLUMN energy_wh REAL;
                ALTER TABLE team_status ADD COLUMN total_energy_wh REAL;
                PRAGMA user_version = 13;
                COMMIT;"
            ))?;
        }
        if version < 14 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE ci_status (
                    repository   TEXT NOT NULL,
                    pull_request INTEGER NOT NULL,
                    ticket_id    INTEGER,
                    title        TEXT NOT NULL,
                    sha          TEXT NOT NULL,
                    state        TEXT NOT NULL,
                    detail       TEXT NOT NULL DEFAULT '',
                    url          TEXT NOT NULL DEFAULT '',
                    updated_at   TEXT NOT NULL DEFAULT ({NOW}),
                    PRIMARY KEY (repository, pull_request)
                );
                PRAGMA user_version = 14;
                COMMIT;"
            ))?;
        }
        if version < 15 {
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE architectures (
                    objective_id INTEGER PRIMARY KEY REFERENCES tickets(id),
                    repository   TEXT NOT NULL,
                    status       TEXT NOT NULL,
                    content      TEXT NOT NULL DEFAULT '',
                    pull_request INTEGER,
                    refusals     INTEGER NOT NULL DEFAULT 0,
                    proposals    INTEGER NOT NULL DEFAULT 0,
                    note         TEXT NOT NULL DEFAULT '',
                    updated_at   TEXT NOT NULL DEFAULT ({NOW})
                );
                PRAGMA user_version = 15;
                COMMIT;"
            ))?;
        }
        if version < 16 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE questions ADD COLUMN asked_by TEXT NOT NULL DEFAULT 'project_manager';
                PRAGMA user_version = 16;
                COMMIT;",
            )?;
        }
        if version < 17 {
            // Les dossiers à validation (architecture, …) partagent une table.
            conn.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE dossiers (
                    kind         TEXT NOT NULL,
                    objective_id INTEGER NOT NULL REFERENCES tickets(id),
                    repository   TEXT NOT NULL,
                    status       TEXT NOT NULL,
                    content      TEXT NOT NULL DEFAULT '',
                    pull_request INTEGER,
                    refusals     INTEGER NOT NULL DEFAULT 0,
                    proposals    INTEGER NOT NULL DEFAULT 0,
                    note         TEXT NOT NULL DEFAULT '',
                    updated_at   TEXT NOT NULL DEFAULT ({NOW}),
                    PRIMARY KEY (kind, objective_id)
                );
                INSERT INTO dossiers (kind, objective_id, repository, status, content,
                                      pull_request, refusals, proposals, note, updated_at)
                    SELECT 'architecture', objective_id, repository, status, content,
                           pull_request, refusals, proposals, note, updated_at
                    FROM architectures;
                DROP TABLE architectures;
                PRAGMA user_version = 17;
                COMMIT;"
            ))?;
        }
        if version < 18 {
            // Objectif de jeu : il passe par le game designer.
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN game INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 18;
                COMMIT;",
            )?;
        }
        if version < 19 {
            // Chaque question devient un ticket Forgejo (étiquette question,
            // assigné au chef d'orchestre) : son numéro est celui de Forgejo.
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE questions ADD COLUMN issue INTEGER;
                PRAGMA user_version = 19;
                COMMIT;",
            )?;
        }
        if version < 20 {
            // Chaque projet numérote ses tickets à partir de 1 ; l'identifiant
            // global reste interne.
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tickets ADD COLUMN number INTEGER NOT NULL DEFAULT 0;
                UPDATE tickets SET number = (
                    SELECT COUNT(*) FROM tickets AS earlier
                    WHERE earlier.repository IS tickets.repository AND earlier.id <= tickets.id
                );
                CREATE UNIQUE INDEX tickets_number ON tickets(repository, number);
                PRAGMA user_version = 20;
                COMMIT;",
            )?;
        }
        if version < 21 {
            // Le directeur s'appelle désormais « le chef d'orchestre » : on
            // renomme l'état des dossiers et les notes que le chef de projet
            // relit pour compter les relances.
            conn.execute_batch(
                "BEGIN;
                UPDATE dossiers SET status = 'awaiting_conductor' WHERE status = 'awaiting_hugo';
                UPDATE ticket_events
                    SET note = 'Le chef d''orchestre relance le ticket' || substr(note, 23)
                    WHERE note LIKE 'Hugo relance le ticket%';
                UPDATE ticket_events
                    SET note = 'Chef de projet : à arbitrer par le chef d''orchestre' || substr(note, 37)
                    WHERE note LIKE 'Chef de projet : à arbitrer par Hugo%';
                PRAGMA user_version = 21;
                COMMIT;",
            )?;
        }
        if version < 22 {
            // Exigences au format OpenSpec : une capacité et des scénarios
            // QUAND/ALORS remplacent le critère mesurable, qui devient le
            // premier scénario.
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE requirements ADD COLUMN capability TEXT NOT NULL DEFAULT 'general';
                ALTER TABLE requirements ADD COLUMN scenarios TEXT NOT NULL DEFAULT '[]';
                UPDATE requirements SET scenarios = json_array(json_object(
                    'name', 'Critère', 'when', 'on vérifie l''exigence', 'then', criterion))
                    WHERE trim(criterion) <> '';
                ALTER TABLE requirements DROP COLUMN criterion;
                PRAGMA user_version = 22;
                COMMIT;",
            )?;
        }
        if version < 23 {
            // Toute décision du chef d'orchestre (dossiers, cahier des
            // charges, recette) se prend dans un ticket Forgejo.
            conn.execute_batch(
                "BEGIN;
                CREATE TABLE IF NOT EXISTS validations (
                    id INTEGER PRIMARY KEY,
                    repository TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    subject TEXT NOT NULL,
                    issue INTEGER NOT NULL,
                    open INTEGER NOT NULL DEFAULT 1,
                    decision TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                    closed_at TEXT
                );
                CREATE INDEX IF NOT EXISTS validations_open ON validations(repository, kind, subject, open);
                PRAGMA user_version = 23;
                COMMIT;",
            )?;
        }
        if version < 24 {
            // Les questions des agents passent d'abord par le chef de projet ;
            // celles d'avant étaient toutes pour le chef d'orchestre.
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE questions ADD COLUMN for_conductor INTEGER NOT NULL DEFAULT 1;
                ALTER TABLE questions ADD COLUMN answered_by_manager INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 24;
                COMMIT;",
            )?;
        }
        Ok(Self {
            conn,
            free_wheel: false,
        })
    }

    /// Vrai en mode « roue libre » : le chef de projet prend toutes les
    /// décisions à la place du chef d'orchestre.
    pub fn free_wheel(&self) -> bool {
        self.free_wheel
    }

    /// Passe en mode « roue libre », ou en sort. Rien n'est écrit en base :
    /// le réglage est dans `config.toml` (`equipe.roue_libre`), relu par la
    /// séance d'équipe avant chaque action.
    pub fn set_free_wheel(&mut self, on: bool) {
        self.free_wheel = on;
    }

    /// Crée un ticket à l'état « Nouveau ».
    pub fn create_ticket(&mut self, new: NewTicket) -> Result<Ticket> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO tickets (title, description, acceptance_criteria, priority, status, repository, parent, goal, anomaly, number)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                     (SELECT COALESCE(MAX(number), 0) + 1 FROM tickets WHERE repository IS ?6))",
            params![
                new.title,
                new.description,
                criteria_to_json(&new.acceptance_criteria),
                priority_code(new.priority),
                status_code(TicketStatus::New),
                new.repository,
                new.parent.map(|p| p.0 as i64),
                new.goal,
                new.anomaly,
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO ticket_events (ticket_id, status, note) VALUES (?1, ?2, 'Ticket créé')",
            params![id, status_code(TicketStatus::New)],
        )?;
        tx.commit()?;
        self.ticket(TicketId(id as u64))
    }

    /// Lit un ticket.
    pub fn ticket(&self, id: TicketId) -> Result<Ticket> {
        let ticket = self
            .conn
            .query_row(
                "SELECT * FROM tickets WHERE id = ?1",
                [id.0 as i64],
                read_ticket,
            )
            .optional()?
            .ok_or(StoreError::NotFound(id))??;
        let history = self.history(id)?;
        let status = ticket.status();
        Ok(ticket.restore(status, history))
    }

    /// Le ticket qui porte ce numéro dans ce projet.
    pub fn ticket_by_number(&self, repository: &str, number: u64) -> Result<TicketId> {
        self.conn
            .query_row(
                "SELECT id FROM tickets WHERE repository = ?1 AND number = ?2",
                params![repository, number as i64],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|id| TicketId(id as u64))
            .ok_or_else(|| StoreError::NumberNotFound {
                repository: repository.to_string(),
                number,
            })
    }

    /// Référence d'un ticket montrée au chef d'orchestre (`n° 3`, son numéro dans le
    /// projet), pour les messages qui n'ont que son identifiant.
    pub fn reference(&self, id: TicketId) -> String {
        self.conn
            .query_row(
                "SELECT number FROM tickets WHERE id = ?1",
                [id.0 as i64],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| format!("n° {n}"))
            .unwrap_or_else(|_| format!("d'identifiant interne {}", id.0))
    }

    /// Références de plusieurs tickets, séparées par des virgules.
    pub fn references(&self, ids: &[TicketId]) -> String {
        ids.iter()
            .map(|&id| self.reference(id))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Tous les tickets, du plus prioritaire au moins prioritaire, puis du plus ancien au plus récent.
    pub fn tickets(&self) -> Result<Vec<Ticket>> {
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM tickets ORDER BY priority DESC, id")?;
        let rows = stmt.query_map([], read_ticket)?;
        let mut out = Vec::new();
        for row in rows {
            let t = row??;
            let history = self.history(t.id)?;
            let status = t.status();
            out.push(t.restore(status, history));
        }
        Ok(out)
    }

    /// Dernière entrée du journal déjà publiée dans Forgejo (0 si aucune).
    pub fn synced_event(&self, id: TicketId) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT synced_event FROM tickets WHERE id = ?1",
                [id.0 as i64],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound(id))
    }

    /// Retient la dernière entrée du journal publiée dans Forgejo.
    pub fn set_synced_event(&mut self, id: TicketId, event: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE tickets SET synced_event = ?2 WHERE id = ?1",
            params![id.0 as i64, event],
        )?;
        Ok(())
    }

    /// Sous-tickets directs d'un ticket, dans l'ordre de création.
    pub fn children(&self, id: TicketId) -> Result<Vec<Ticket>> {
        let ids: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM tickets WHERE parent = ?1 ORDER BY id")?
            .query_map([id.0 as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        ids.into_iter()
            .map(|i| self.ticket(TicketId(i as u64)))
            .collect()
    }

    /// Enregistre les champs modifiables d'un ticket (pas son état : voir
    /// [`Store::transition`]).
    pub fn update(&mut self, ticket: &Ticket) -> Result<()> {
        let changed = self.conn.execute(
            &format!(
                "UPDATE tickets SET title = ?2, description = ?3, acceptance_criteria = ?4,
                    priority = ?5, assignee = ?6, parent = ?7, repository = ?8, branch = ?9,
                    pull_request = ?10, review_feedback = ?11, approved_commit = ?12, tested_commit = ?13,
                    issue = ?14, updated_at = {NOW},
                    number = CASE WHEN repository IS ?8 THEN number ELSE
                        (SELECT COALESCE(MAX(number), 0) + 1 FROM tickets WHERE repository IS ?8) END
                 WHERE id = ?1"
            ),
            params![
                ticket.id.0 as i64,
                ticket.title,
                ticket.description,
                criteria_to_json(&ticket.acceptance_criteria),
                priority_code(ticket.priority),
                ticket.assignee.map(|a| a.0 as i64),
                ticket.parent.map(|p| p.0 as i64),
                ticket.repository,
                ticket.branch,
                ticket.pull_request.map(|n| n as i64),
                ticket.review_feedback,
                ticket.approved_commit,
                ticket.tested_commit,
                ticket.issue.map(|n| n as i64),
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(ticket.id));
        }
        Ok(())
    }

    /// Change l'état d'un ticket si la règle le permet, et le note au journal.
    pub fn transition(
        &mut self,
        ticket: &mut Ticket,
        next: TicketStatus,
        note: &str,
    ) -> Result<()> {
        let mut updated = ticket.clone();
        updated.transition(next)?;
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            &format!(
                "UPDATE tickets SET status = ?2, review_rejections = ?3, updated_at = {NOW}
                 WHERE id = ?1 AND status = ?4"
            ),
            params![
                ticket.id.0 as i64,
                status_code(next),
                updated.review_rejections,
                status_code(ticket.status()),
            ],
        )?;
        if changed == 0 {
            // Ticket absent, ou modifié entre-temps par quelqu'un d'autre.
            return Err(StoreError::Corrupt(format!(
                "le ticket {} n'est plus à l'état « {} » en base",
                ticket.reference(),
                ticket.status()
            )));
        }
        tx.execute(
            "INSERT INTO ticket_events (ticket_id, status, note) VALUES (?1, ?2, ?3)",
            params![ticket.id.0 as i64, status_code(next), note],
        )?;
        tx.commit()?;
        *ticket = updated;
        Ok(())
    }

    /// Ajoute une note au journal d'un ticket, sans changer son état.
    pub fn add_note(&mut self, id: TicketId, note: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ticket_events (ticket_id, note) VALUES (?1, ?2)",
            params![id.0 as i64, note],
        )?;
        Ok(())
    }

    /// Journal d'un ticket, du plus ancien au plus récent.
    pub fn events(&self, id: TicketId) -> Result<Vec<TicketEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT at, status, note, id FROM ticket_events WHERE ticket_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([id.0 as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (at, status, note, id) = row?;
            out.push(TicketEvent {
                id,
                at,
                status: status.as_deref().map(parse_status).transpose()?,
                note,
            });
        }
        Ok(out)
    }

    fn history(&self, id: TicketId) -> Result<Vec<TicketStatus>> {
        Ok(self
            .events(id)?
            .into_iter()
            .filter_map(|e| e.status)
            .collect())
    }
}

/// Lit une ligne de `tickets`. L'erreur intérieure signale une donnée invalide.
fn read_ticket(r: &Row<'_>) -> rusqlite::Result<Result<Ticket>> {
    let id: i64 = r.get("id")?;
    let status: String = r.get("status")?;
    let priority: i64 = r.get("priority")?;
    let criteria: String = r.get("acceptance_criteria")?;
    let mut t = Ticket::new(TicketId(id as u64), r.get::<_, String>("title")?);
    t.number = r.get::<_, i64>("number")? as u64;
    t.description = r.get("description")?;
    t.assignee = r
        .get::<_, Option<i64>>("assignee")?
        .map(|a| orchestratix_core::AgentId(a as u64));
    t.parent = r
        .get::<_, Option<i64>>("parent")?
        .map(|p| TicketId(p as u64));
    t.repository = r.get("repository")?;
    t.branch = r.get("branch")?;
    t.pull_request = r.get::<_, Option<i64>>("pull_request")?.map(|n| n as u64);
    t.review_rejections = r.get("review_rejections")?;
    t.review_feedback = r.get("review_feedback")?;
    t.approved_commit = r.get("approved_commit")?;
    t.tested_commit = r.get("tested_commit")?;
    t.goal = r.get("goal")?;
    t.anomaly = r.get("anomaly")?;
    t.issue = r.get::<_, Option<i64>>("issue")?.map(|n| n as u64);
    Ok((|| {
        t.acceptance_criteria = serde_json::from_str(&criteria)
            .map_err(|e| StoreError::Corrupt(format!("critères du ticket {id} : {e}")))?;
        t.priority = parse_priority(priority)?;
        let status = parse_status(&status)?;
        Ok(t.restore(status, Vec::new()))
    })())
}

fn criteria_to_json(c: &[String]) -> String {
    serde_json::to_string(c).expect("une liste de textes se sérialise toujours")
}

fn priority_code(p: Priority) -> i64 {
    match p {
        Priority::Low => 0,
        Priority::Normal => 1,
        Priority::High => 2,
        Priority::Urgent => 3,
    }
}

fn parse_priority(code: i64) -> Result<Priority> {
    Priority::ALL
        .into_iter()
        .find(|p| priority_code(*p) == code)
        .ok_or_else(|| StoreError::Corrupt(format!("priorité {code}")))
}

fn status_code(s: TicketStatus) -> &'static str {
    match s {
        TicketStatus::New => "new",
        TicketStatus::Planned => "planned",
        TicketStatus::InProgress => "in_progress",
        TicketStatus::Blocked => "blocked",
        TicketStatus::InReview => "in_review",
        TicketStatus::Done => "done",
        TicketStatus::Abandoned => "abandoned",
    }
}

fn parse_status(code: &str) -> Result<TicketStatus> {
    TicketStatus::ALL
        .into_iter()
        .find(|s| status_code(*s) == code)
        .ok_or_else(|| StoreError::Corrupt(format!("état « {code} »")))
}

#[cfg(test)]
/// Remet la table des exigences comme avant le schéma 22 (critère
/// mesurable au lieu des scénarios), pour tester les montées de schéma.
pub(crate) fn requirements_before_openspec(conn: &Connection) {
    conn.execute_batch(
        "ALTER TABLE questions DROP COLUMN for_conductor;
         ALTER TABLE questions DROP COLUMN answered_by_manager;
         DROP TABLE requirements;
         CREATE TABLE requirements (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            repository  TEXT NOT NULL,
            statement   TEXT NOT NULL,
            criterion   TEXT NOT NULL DEFAULT '',
            priority    TEXT NOT NULL,
            version     TEXT,
            origin      TEXT NOT NULL DEFAULT '',
            status      TEXT NOT NULL,
            review_note TEXT,
            created_at  TEXT NOT NULL DEFAULT '',
            updated_at  TEXT NOT NULL DEFAULT ''
         );",
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use TicketStatus::*;

    fn sample() -> NewTicket {
        NewTicket {
            title: "Afficher le score".into(),
            description: "En haut à gauche".into(),
            acceptance_criteria: vec!["Le score s'affiche".into(), "Il augmente".into()],
            priority: Priority::High,
            repository: Some("hugo/jeu".into()),
            ..Default::default()
        }
    }

    #[test]
    fn create_and_read_back() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store.create_ticket(sample()).unwrap();
        assert_eq!(t.id, TicketId(1));
        assert_eq!(t.status(), New);
        assert_eq!(t.history(), &[New]);
        assert_eq!(t.acceptance_criteria.len(), 2);
        assert_eq!(t.priority, Priority::High);
        assert_eq!(t.repository.as_deref(), Some("hugo/jeu"));
    }

    #[test]
    fn transitions_are_persisted_with_journal() {
        let mut store = Store::open_in_memory().unwrap();
        let mut t = store.create_ticket(sample()).unwrap();
        store.transition(&mut t, Planned, "planifié").unwrap();
        store.transition(&mut t, InProgress, "au travail").unwrap();
        store.add_note(t.id, "une remarque").unwrap();

        let back = store.ticket(t.id).unwrap();
        assert_eq!(back.status(), InProgress);
        assert_eq!(back.history(), &[New, Planned, InProgress]);
        let notes: Vec<_> = store
            .events(t.id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .collect();
        assert_eq!(
            notes,
            ["Ticket créé", "planifié", "au travail", "une remarque"]
        );
    }

    #[test]
    fn forbidden_transition_changes_nothing() {
        let mut store = Store::open_in_memory().unwrap();
        let mut t = store.create_ticket(sample()).unwrap();
        assert!(matches!(
            store.transition(&mut t, Done, "trop tôt"),
            Err(StoreError::Transition(_))
        ));
        assert_eq!(t.status(), New);
        assert_eq!(store.ticket(t.id).unwrap().status(), New);
    }

    #[test]
    fn stale_ticket_is_rejected() {
        let mut store = Store::open_in_memory().unwrap();
        let mut a = store.create_ticket(sample()).unwrap();
        let mut b = a.clone();
        store.transition(&mut a, Planned, "").unwrap();
        // `b` croit encore le ticket à l'état « Nouveau ».
        assert!(matches!(
            store.transition(&mut b, Abandoned, ""),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(store.ticket(a.id).unwrap().status(), Planned);
    }

    #[test]
    fn update_and_list() {
        let mut store = Store::open_in_memory().unwrap();
        let mut low = store
            .create_ticket(NewTicket {
                title: "Petit".into(),
                priority: Priority::Low,
                ..Default::default()
            })
            .unwrap();
        store.create_ticket(sample()).unwrap();
        low.branch = Some("orchestratix/ticket-1-1".into());
        low.pull_request = Some(7);
        low.review_feedback = Some("Nommer les variables en français".into());
        low.approved_commit = Some("abc".into());
        low.tested_commit = Some("def".into());
        store.update(&low).unwrap();

        let all = store.tickets().unwrap();
        assert_eq!(all[0].title, "Afficher le score"); // haute priorité d'abord
        assert_eq!(all[1].pull_request, Some(7));
        assert_eq!(all[1].branch.as_deref(), Some("orchestratix/ticket-1-1"));
        assert_eq!(
            all[1].review_feedback.as_deref(),
            Some("Nommer les variables en français")
        );
        assert_eq!(all[1].approved_commit.as_deref(), Some("abc"));
        assert_eq!(all[1].tested_commit.as_deref(), Some("def"));
    }

    #[test]
    fn upgrades_a_version_1_database() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tickets (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '', acceptance_criteria TEXT NOT NULL DEFAULT '[]',
                priority INTEGER NOT NULL, status TEXT NOT NULL, assignee INTEGER,
                parent INTEGER, repository TEXT, branch TEXT, pull_request INTEGER,
                review_rejections INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT '');
             CREATE TABLE ticket_events (id INTEGER PRIMARY KEY AUTOINCREMENT,
                ticket_id INTEGER NOT NULL, at TEXT NOT NULL DEFAULT '', status TEXT,
                note TEXT NOT NULL DEFAULT '');
             INSERT INTO tickets (title, priority, status) VALUES ('Ancien', 1, 'new');
             PRAGMA user_version = 1;",
        )
        .unwrap();
        let store = Store::init(conn).unwrap();
        let t = store.ticket(TicketId(1)).unwrap();
        assert_eq!(t.title, "Ancien");
        assert_eq!(t.review_feedback, None);
        assert!(!t.goal);
    }

    #[test]
    fn goals_and_children() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = store
            .create_ticket(NewTicket {
                title: "Faire un jeu de pong".into(),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        assert!(goal.goal);
        for title in ["Raquettes", "Balle"] {
            store
                .create_ticket(NewTicket {
                    title: title.into(),
                    parent: Some(goal.id),
                    ..sample()
                })
                .unwrap();
        }
        let children = store.children(goal.id).unwrap();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].title, "Raquettes");
        assert_eq!(children[1].parent, Some(goal.id));
        assert!(!children[1].goal);
        assert!(store.children(children[0].id).unwrap().is_empty());
    }

    #[test]
    fn missing_ticket() {
        let store = Store::open_in_memory().unwrap();
        assert!(matches!(
            store.ticket(TicketId(42)),
            Err(StoreError::NotFound(TicketId(42)))
        ));
    }

    #[test]
    fn each_project_numbers_its_tickets_from_one() {
        let mut store = Store::open_in_memory().unwrap();
        let in_repo = |repo: &str, title: &str| NewTicket {
            title: title.into(),
            repository: Some(repo.into()),
            ..Default::default()
        };
        let a1 = store.create_ticket(in_repo("hugo/jeu", "a")).unwrap();
        let a2 = store.create_ticket(in_repo("hugo/jeu", "b")).unwrap();
        let b1 = store.create_ticket(in_repo("hugo/cb", "c")).unwrap();
        let a3 = store.create_ticket(in_repo("hugo/jeu", "d")).unwrap();
        assert_eq!([a1.number, a2.number, b1.number, a3.number], [1, 2, 1, 3]);
        // Le numéro est relu tel quel.
        assert_eq!(store.ticket(b1.id).unwrap().number, 1);
        assert_eq!(
            store.tickets().unwrap().iter().map(|t| t.number).max(),
            Some(3)
        );
    }

    #[test]
    fn a_ticket_moved_to_another_project_takes_its_next_number() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_ticket(sample()).unwrap();
        let mut loose = store
            .create_ticket(NewTicket {
                title: "sans projet".into(),
                ..Default::default()
            })
            .unwrap();
        loose.repository = Some("hugo/jeu".into());
        store.update(&loose).unwrap();
        assert_eq!(store.ticket(loose.id).unwrap().number, 2);
        // Un autre changement ne touche pas au numéro.
        loose.title = "renommé".into();
        store.update(&loose).unwrap();
        assert_eq!(store.ticket(loose.id).unwrap().number, 2);
    }

    #[test]
    fn a_ticket_is_found_by_its_number_in_a_project() {
        let mut store = Store::open_in_memory().unwrap();
        for repo in ["hugo/jeu", "hugo/jeu", "hugo/cb"] {
            store
                .create_ticket(NewTicket {
                    title: repo.into(),
                    repository: Some(repo.into()),
                    ..Default::default()
                })
                .unwrap();
        }
        assert_eq!(store.ticket_by_number("hugo/cb", 1).unwrap(), TicketId(3));
        assert_eq!(store.ticket_by_number("hugo/jeu", 2).unwrap(), TicketId(2));
        assert!(matches!(
            store.ticket_by_number("hugo/cb", 2),
            Err(StoreError::NumberNotFound { number: 2, .. })
        ));
    }

    #[test]
    fn upgrading_turns_criteria_into_scenarios() {
        let store = Store::open_in_memory().unwrap();
        crate::requirements_before_openspec(&store.conn);
        store
            .conn
            .execute_batch(
                "INSERT INTO requirements (repository, statement, criterion, priority, status)
                    VALUES ('moi/jeu', 'Le jeu doit donner 3 vies', '3 vies au départ', 'must', 'draft'),
                           ('moi/jeu', 'Le jeu doit avoir un titre', '', 'must', 'draft');
                 PRAGMA user_version = 21;",
            )
            .unwrap();
        let store = Store::init(store.conn).unwrap();
        let reqs = store.requirements(Some("moi/jeu")).unwrap();
        assert_eq!(reqs[0].capability, "general");
        assert_eq!(reqs[0].scenarios.len(), 1);
        assert_eq!(reqs[0].scenarios[0].then, "3 vies au départ");
        assert_eq!(reqs[0].scenarios[0].when, "on vérifie l'exigence");
        assert!(reqs[1].scenarios.is_empty());
    }

    #[test]
    fn questions_asked_before_the_upgrade_still_wait_for_the_conductor() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store.create_ticket(NewTicket::default()).unwrap();
        store
            .conn
            .execute_batch(&format!(
                "ALTER TABLE questions DROP COLUMN for_conductor;
                 ALTER TABLE questions DROP COLUMN answered_by_manager;
                 INSERT INTO questions (ticket_id, round, text, asked_by)
                    VALUES ({}, 1, 'Vitesse ?', 'developer');
                 PRAGMA user_version = 23;",
                t.id.0
            ))
            .unwrap();
        let store = Store::init(store.conn).unwrap();
        let q = &store.questions(None).unwrap()[0];
        assert!(q.waits_for_conductor() && !q.answered_by_manager);
    }

    #[test]
    fn upgrading_renames_the_director_to_the_conductor() {
        let mut store = Store::open_in_memory().unwrap();
        let goal = store
            .create_ticket(NewTicket {
                title: "objectif".into(),
                repository: Some("moi/jeu".into()),
                ..Default::default()
            })
            .unwrap();
        store
            .conn
            .execute_batch(&format!(
                "INSERT INTO dossiers (kind, objective_id, repository, status)
                    VALUES ('architecture', {id}, 'moi/jeu', 'awaiting_hugo');
                 INSERT INTO ticket_events (ticket_id, note) VALUES
                    ({id}, 'Hugo relance le ticket'),
                    ({id}, 'Chef de projet : à arbitrer par Hugo (ancienne version)');
                 PRAGMA user_version = 20;",
                id = goal.id.0
            ))
            .unwrap();
        crate::requirements_before_openspec(&store.conn);
        let store = Store::init(store.conn).unwrap();
        let status: String = store
            .conn
            .query_row("SELECT status FROM dossiers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(status, "awaiting_conductor");
        let notes: Vec<String> = store
            .events(goal.id)
            .unwrap()
            .into_iter()
            .map(|e| e.note)
            .filter(|n| n.contains("orchestre"))
            .collect();
        assert_eq!(
            notes,
            [
                "Le chef d'orchestre relance le ticket",
                "Chef de projet : à arbitrer par le chef d'orchestre (ancienne version)"
            ]
        );
    }

    #[test]
    fn upgrading_numbers_existing_tickets_per_project() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tickets (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '', acceptance_criteria TEXT NOT NULL DEFAULT '[]',
                priority INTEGER NOT NULL, status TEXT NOT NULL, assignee INTEGER,
                parent INTEGER, repository TEXT, branch TEXT, pull_request INTEGER,
                review_rejections INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT '');
             CREATE TABLE ticket_events (id INTEGER PRIMARY KEY AUTOINCREMENT,
                ticket_id INTEGER NOT NULL, at TEXT NOT NULL DEFAULT '', status TEXT,
                note TEXT NOT NULL DEFAULT '');
             INSERT INTO tickets (title, priority, status, repository) VALUES
                ('a', 1, 'new', 'hugo/jeu'), ('b', 1, 'new', 'hugo/cb'),
                ('c', 1, 'new', 'hugo/jeu'), ('d', 1, 'new', NULL);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        let mut store = Store::init(conn).unwrap();
        let numbers: Vec<_> = store.tickets().unwrap().iter().map(|t| t.number).collect();
        assert_eq!(numbers, [1, 1, 2, 1]);
        let next = store
            .create_ticket(NewTicket {
                title: "e".into(),
                repository: Some("hugo/cb".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(next.number, 2);
    }

    #[test]
    fn reopening_a_file_keeps_data() {
        let dir = std::env::temp_dir().join(format!("orchestratix-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("base.db");
        {
            let mut store = Store::open(&path).unwrap();
            store.create_ticket(sample()).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.tickets().unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
