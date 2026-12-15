//! Activité de l'équipe en direct : qui travaille, sur quel ticket, et ce
//! que fait la carte graphique.
//!
//! `orchestratix equipe` écrit ces lignes au fil de son travail ; l'interface
//! et `orchestratix etat` les lisent. Ce n'est qu'un reflet : aucune décision
//! n'est prise à partir de ces tables.

use orchestratix_core::{Role, TicketId};
use rusqlite::{OptionalExtension, params};

use crate::{NOW, Result, Store, StoreError};

/// Ce que fait un agent occupé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    /// Il travaille sans le modèle (Forgejo, CI, base) ou prépare sa demande.
    Working,
    /// Le modèle génère sa réponse sur la carte.
    Generating,
}

/// Agent occupé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// Poste de l'agent.
    pub role: Role,
    /// Ce qu'il fait.
    pub busy: Busy,
    /// Ticket concerné.
    pub ticket: Option<TicketId>,
    /// Étape en cours, en clair.
    pub step: String,
    /// Secondes depuis le début de l'étape.
    pub seconds: u64,
    /// Tokens générés pendant l'étape.
    pub tokens: u64,
}

/// État de la séance de travail et de la carte graphique.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TeamStatus {
    /// Processus d'`orchestratix equipe` en cours, s'il y en a un.
    pub pid: Option<u32>,
    /// Début de la séance (heure locale, HH:MM).
    pub started_at: Option<String>,
    /// Dernier modèle utilisé.
    pub model: Option<String>,
    /// Vrai pendant qu'un appel de modèle tourne.
    pub gpu_busy: bool,
    /// Appels en attente dans la file GPU.
    pub gpu_waiting: u32,
    /// Débit du dernier appel (tokens générés par seconde, chargement compris).
    pub tokens_per_second: Option<f64>,
    /// Énergie consommée par la machine depuis le début de la séance (Wh,
    /// estimation).
    pub energy_wh: Option<f64>,
    /// Énergie cumulée sur toutes les séances (Wh, estimation).
    pub total_energy_wh: Option<f64>,
}

/// Entrée récente du journal, tous tickets confondus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedItem {
    /// Ticket concerné.
    pub ticket: TicketId,
    /// Son numéro dans le projet.
    pub number: u64,
    /// Titre du ticket.
    pub title: String,
    /// Heure locale (HH:MM).
    pub time: String,
    /// Texte du journal.
    pub note: String,
}

impl FeedItem {
    /// Référence du ticket montrée au chef d'orchestre (`n° 3`).
    pub fn reference(&self) -> String {
        format!("n° {}", self.number)
    }
}

pub(crate) fn role_code(role: Role) -> &'static str {
    match role {
        Role::ProjectManager => "project_manager",
        Role::Architect => "architect",
        Role::GameDesigner => "game_designer",
        Role::DevLead => "dev_lead",
        Role::Developer => "developer",
        Role::Reviewer => "reviewer",
        Role::DevTester => "dev_tester",
        Role::TestLead => "test_lead",
        Role::Tester => "tester",
        Role::QualityManager => "quality_manager",
        Role::ReleaseManager => "release_manager",
    }
}

pub(crate) fn parse_role(code: &str) -> Result<Role> {
    Role::ALL
        .into_iter()
        .find(|r| role_code(*r) == code)
        .ok_or_else(|| StoreError::Corrupt(format!("poste {code}")))
}

impl Store {
    /// Début d'une séance d'`orchestratix equipe` : efface l'activité laissée
    /// par une séance interrompue.
    pub fn start_team(&mut self, pid: u32) -> Result<()> {
        self.conn.execute_batch(&format!(
            "BEGIN;
             DELETE FROM activity;
             INSERT INTO team_status (id, pid, started_at, gpu_busy, gpu_waiting, energy_wh)
             VALUES (1, {pid}, {NOW}, 0, 0, 0)
             ON CONFLICT (id) DO UPDATE SET pid = {pid}, started_at = {NOW}, gpu_busy = 0,
                 gpu_waiting = 0, energy_wh = 0;
             UPDATE orders SET status = 'pending' WHERE status = 'running';
             COMMIT;"
        ))?;
        Ok(())
    }

    /// Ajoute l'énergie consommée depuis le relevé précédent (Wh) au cumul
    /// de la séance et au cumul total.
    pub fn add_team_energy(&mut self, wh: f64) -> Result<()> {
        self.conn.execute(
            "UPDATE team_status SET energy_wh = coalesce(energy_wh, 0) + ?1,
                 total_energy_wh = coalesce(total_energy_wh, 0) + ?1",
            [wh],
        )?;
        Ok(())
    }

    /// Fin de séance : plus personne ne travaille.
    pub fn stop_team(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "BEGIN;
             DELETE FROM activity;
             UPDATE team_status SET pid = NULL, gpu_busy = 0, gpu_waiting = 0;
             COMMIT;",
        )?;
        Ok(())
    }

    /// Un agent commence une étape (un seul agent travaille à la fois : les
    /// autres sont libérés).
    pub fn begin_step(&mut self, role: Role, ticket: Option<TicketId>, step: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM activity", [])?;
        tx.execute(
            "INSERT INTO activity (role, busy, ticket_id, step) VALUES (?1, 'working', ?2, ?3)",
            params![role_code(role), ticket.map(|t| t.0 as i64), step],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// L'étape en cours est finie.
    pub fn end_step(&mut self) -> Result<()> {
        self.conn.execute("DELETE FROM activity", [])?;
        Ok(())
    }

    /// Un appel de modèle démarre.
    pub fn gpu_started(&mut self, model: &str, waiting: usize) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO team_status (id, model, gpu_busy, gpu_waiting) VALUES (1, ?1, 1, ?2)
             ON CONFLICT (id) DO UPDATE SET model = ?1, gpu_busy = 1, gpu_waiting = ?2",
            params![model, waiting as i64],
        )?;
        tx.execute("UPDATE activity SET busy = 'generating'", [])?;
        tx.commit()?;
        Ok(())
    }

    /// L'appel de modèle en cours est terminé.
    pub fn gpu_finished(
        &mut self,
        model: &str,
        waiting: usize,
        tokens: u32,
        seconds: f64,
    ) -> Result<()> {
        let speed = (tokens > 0 && seconds > 0.0).then(|| f64::from(tokens) / seconds);
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO team_status (id, model, gpu_busy, gpu_waiting, tokens_per_second)
             VALUES (1, ?1, 0, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET model = ?1, gpu_busy = 0, gpu_waiting = ?2,
                 tokens_per_second = coalesce(?3, tokens_per_second)",
            params![model, waiting as i64, speed],
        )?;
        tx.execute(
            "UPDATE activity SET busy = 'working', tokens = tokens + ?1",
            [i64::from(tokens)],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Agents occupés en ce moment.
    pub fn activities(&self) -> Result<Vec<Activity>> {
        let mut stmt = self.conn.prepare(
            "SELECT role, busy, ticket_id, step,
                    CAST(max(0, (julianday('now') - julianday(since)) * 86400) AS INTEGER),
                    tokens
             FROM activity ORDER BY role",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (role, busy, ticket, step, seconds, tokens) = row?;
            out.push(Activity {
                role: parse_role(&role)?,
                busy: match busy.as_str() {
                    "generating" => Busy::Generating,
                    _ => Busy::Working,
                },
                ticket: ticket.map(|t| TicketId(t as u64)),
                step,
                seconds: seconds as u64,
                tokens: tokens as u64,
            });
        }
        Ok(out)
    }

    /// État de la séance et de la carte.
    pub fn team_status(&self) -> Result<TeamStatus> {
        Ok(self
            .conn
            .query_row(
                "SELECT pid, strftime('%H:%M', started_at, 'localtime'), model, gpu_busy,
                        gpu_waiting, tokens_per_second, energy_wh,
                        total_energy_wh
                 FROM team_status WHERE id = 1",
                [],
                |r| {
                    Ok(TeamStatus {
                        pid: r.get::<_, Option<i64>>(0)?.map(|p| p as u32),
                        started_at: r.get(1)?,
                        model: r.get(2)?,
                        gpu_busy: r.get(3)?,
                        gpu_waiting: r.get::<_, i64>(4)? as u32,
                        tokens_per_second: r.get(5)?,
                        energy_wh: r.get(6)?,
                        total_energy_wh: r.get(7)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Heure locale (HH:MM) d'une date du journal (UTC, ISO 8601).
    pub fn local_time(&self, at: &str) -> Result<String> {
        Ok(self.conn.query_row(
            "SELECT coalesce(strftime('%H:%M', ?1, 'localtime'), '')",
            [at],
            |r| r.get(0),
        )?)
    }

    /// Dernières entrées du journal, toutes tickets confondus, de la plus
    /// récente à la plus ancienne.
    pub fn recent_events(&self, limit: usize) -> Result<Vec<FeedItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.ticket_id, t.title, strftime('%H:%M', e.at, 'localtime'), e.note, t.number
             FROM ticket_events e JOIN tickets t ON t.id = e.ticket_id
             ORDER BY e.id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(FeedItem {
                ticket: TicketId(r.get::<_, i64>(0)? as u64),
                title: r.get(1)?,
                time: r.get(2)?,
                note: r.get(3)?,
                number: r.get::<_, i64>(4)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NewTicket;

    #[test]
    fn one_agent_at_a_time_and_gpu_state_follow_the_team() {
        let mut s = Store::open_in_memory().unwrap();
        assert_eq!(s.team_status().unwrap(), TeamStatus::default());
        s.start_team(42).unwrap();
        assert_eq!(s.team_status().unwrap().pid, Some(42));

        s.begin_step(Role::Reviewer, Some(TicketId(3)), "relecture")
            .unwrap();
        s.begin_step(Role::Developer, Some(TicketId(4)), "code")
            .unwrap();
        let a = s.activities().unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].role, Role::Developer);
        assert_eq!(a[0].busy, Busy::Working);

        s.gpu_started("qwen", 2).unwrap();
        assert_eq!(s.activities().unwrap()[0].busy, Busy::Generating);
        let st = s.team_status().unwrap();
        assert!(st.gpu_busy);
        assert_eq!(st.gpu_waiting, 2);

        s.gpu_finished("qwen", 0, 100, 2.0).unwrap();
        let a = s.activities().unwrap();
        assert_eq!((a[0].busy, a[0].tokens), (Busy::Working, 100));
        let st = s.team_status().unwrap();
        assert!(!st.gpu_busy);
        assert_eq!(st.tokens_per_second, Some(50.0));
        assert_eq!(st.model.as_deref(), Some("qwen"));

        // Un échec (0 token) garde le dernier débit connu.
        s.gpu_finished("qwen", 0, 0, 1.0).unwrap();
        assert_eq!(s.team_status().unwrap().tokens_per_second, Some(50.0));

        s.add_team_energy(10.0).unwrap();
        s.add_team_energy(2.5).unwrap();
        assert_eq!(s.team_status().unwrap().energy_wh, Some(12.5));
        // Nouvelle séance : le cumul de séance repart de zéro, pas le total.
        s.start_team(42).unwrap();
        s.add_team_energy(1.0).unwrap();
        let st = s.team_status().unwrap();
        assert_eq!((st.energy_wh, st.total_energy_wh), (Some(1.0), Some(13.5)));
        s.begin_step(Role::Developer, Some(TicketId(4)), "code")
            .unwrap();
        s.end_step().unwrap();
        assert!(s.activities().unwrap().is_empty());
        s.begin_step(Role::Tester, None, "campagne").unwrap();
        s.stop_team().unwrap();
        assert!(s.activities().unwrap().is_empty());
        assert_eq!(s.team_status().unwrap().pid, None);
    }

    #[test]
    fn recent_events_newest_first() {
        let mut s = Store::open_in_memory().unwrap();
        let t = s
            .create_ticket(NewTicket {
                title: "Balle".into(),
                ..Default::default()
            })
            .unwrap();
        s.add_note(t.id, "première").unwrap();
        s.add_note(t.id, "seconde").unwrap();
        let feed = s.recent_events(2).unwrap();
        assert_eq!(feed.len(), 2);
        assert_eq!(feed[0].note, "seconde");
        assert_eq!(feed[0].title, "Balle");
        assert_eq!(feed[0].time.len(), 5);
        let at = s.events(t.id).unwrap()[0].at.clone();
        assert_eq!(s.local_time(&at).unwrap().len(), 5);
        assert_eq!(s.local_time("n'importe quoi").unwrap(), "");
    }
}
