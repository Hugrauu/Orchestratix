//! Métriques du projet, calculées par le chef de projet à partir du journal
//! des tickets.
//!
//! Le journal est la seule source : chaque agent y note ce qu'il fait. Les
//! objectifs ne comptent pas comme des tickets de travail ; ils sont comptés
//! à part.

use orchestratix_core::TicketStatus;
use orchestratix_store::{Store, StoreError};

/// Métriques de l'équipe.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metrics {
    /// Nombre de tickets de travail par état (dans l'ordre de [`TicketStatus::ALL`]).
    pub by_status: Vec<(TicketStatus, usize)>,
    /// Objectifs atteints / objectifs déposés.
    pub goals: (usize, usize),
    /// Délai moyen entre la première planification et la fin, en secondes.
    pub average_lead_time_secs: Option<f64>,
    /// Tickets approuvés dès leur première relecture / tickets relus.
    pub first_review_approvals: (usize, usize),
    /// Passages de CI en échec / passages de CI attendus par le testeur ou
    /// l'intégrateur.
    pub ci_failures: (usize, usize),
    /// Tickets passés au moins une fois par « Bloqué ».
    pub blocked_once: usize,
    /// Relances et redécoupages faits par le chef de projet.
    pub restarts: usize,
    /// Redécoupages faits par le chef de projet.
    pub splits: usize,
    /// Questions posées au chef d'orchestre en cours de réalisation (dev et test) :
    /// signe de spécifications à améliorer.
    pub work_questions: usize,
}

impl Metrics {
    /// Tickets de travail terminés.
    pub fn done(&self) -> usize {
        self.count(TicketStatus::Done)
    }

    /// Nombre de tickets de travail dans cet état.
    pub fn count(&self, status: TicketStatus) -> usize {
        self.by_status
            .iter()
            .find(|(s, _)| *s == status)
            .map_or(0, |(_, n)| *n)
    }
}

/// Calcule les métriques sur toute la base.
pub fn compute(store: &Store) -> Result<Metrics, StoreError> {
    let mut m = Metrics {
        by_status: TicketStatus::ALL.iter().map(|s| (*s, 0)).collect(),
        ..Default::default()
    };
    let (mut lead_total, mut lead_count) = (0.0, 0usize);
    for t in store.tickets()? {
        let events = store.events(t.id)?;
        if t.goal {
            m.goals.1 += 1;
            if t.status() == TicketStatus::Done {
                m.goals.0 += 1;
            }
            continue;
        }
        if let Some(entry) = m.by_status.iter_mut().find(|(s, _)| *s == t.status()) {
            entry.1 += 1;
        }
        if t.history().contains(&TicketStatus::Blocked) {
            m.blocked_once += 1;
        }
        let mut first_review = None;
        for e in &events {
            if e.note.starts_with("Relecteur (") {
                if e.note.contains(" approuvée.") {
                    first_review.get_or_insert(true);
                } else if e.note.contains(": changements demandés") {
                    first_review.get_or_insert(false);
                }
            }
            let ci_agent = e.note.starts_with("Testeur (") || e.note.starts_with("Intégrateur");
            if ci_agent && e.note.contains("la CI réussit") {
                m.ci_failures.1 += 1;
            }
            if ci_agent && e.note.contains("la CI échoue") {
                m.ci_failures.0 += 1;
                m.ci_failures.1 += 1;
            }
            if e.note.starts_with("Chef de projet : ticket relancé") {
                m.restarts += 1;
            }
            if e.note.starts_with("Chef de projet (") && e.note.contains("redécoupé en") {
                m.splits += 1;
            }
        }
        if let Some(approved) = first_review {
            m.first_review_approvals.1 += 1;
            if approved {
                m.first_review_approvals.0 += 1;
            }
        }
        if t.status() == TicketStatus::Done {
            let start = events
                .iter()
                .find(|e| e.status == Some(TicketStatus::Planned))
                .and_then(|e| parse_utc(&e.at));
            let end = events
                .iter()
                .rev()
                .find(|e| e.status == Some(TicketStatus::Done))
                .and_then(|e| parse_utc(&e.at));
            if let (Some(s), Some(e)) = (start, end) {
                lead_total += (e - s).max(0.0);
                lead_count += 1;
            }
        }
    }
    if lead_count > 0 {
        m.average_lead_time_secs = Some(lead_total / lead_count as f64);
    }
    m.work_questions = crate::questions::work_questions(store)?;
    Ok(m)
}

/// Lit une date `AAAA-MM-JJTHH:MM:SS(.fff)Z` en secondes depuis 1970.
fn parse_utc(s: &str) -> Option<f64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, mo, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':');
    let h: f64 = t.next()?.parse().ok()?;
    let mi: f64 = t.next()?.parse().ok()?;
    let sec: f64 = t.next()?.parse().ok()?;
    // Jours depuis le 1er janvier 1970 (algorithme de H. Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as f64 * 86_400.0 + h * 3600.0 + mi * 60.0 + sec)
}

/// Durée lisible : « 2 h 05 », « 12 min », « 3 j 4 h ».
pub fn human_duration(secs: f64) -> String {
    let m = (secs / 60.0).round() as u64;
    match m {
        0..60 => format!("{m} min"),
        60..1440 => format!("{} h {:02}", m / 60, m % 60),
        _ => format!("{} j {} h", m / 1440, (m % 1440) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TicketStatus::*;
    use orchestratix_store::NewTicket;

    #[test]
    fn dates() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_utc("2026-12-12T11:22:35.5Z"), Some(1_797_074_555.5));
        assert_eq!(parse_utc("2024-03-01T00:00:00.000Z"), Some(1_709_251_200.0));
        assert_eq!(parse_utc("pas une date"), None);
        assert_eq!(human_duration(30.0 * 60.0), "30 min");
        assert_eq!(human_duration(125.0 * 60.0), "2 h 05");
        assert_eq!(human_duration(28.0 * 3600.0), "1 j 4 h");
    }

    #[test]
    fn counts_from_the_journal() {
        let mut store = Store::open_in_memory().unwrap();
        let mut goal = store
            .create_ticket(NewTicket {
                title: "Objectif".into(),
                goal: true,
                ..Default::default()
            })
            .unwrap();
        store.transition(&mut goal, Planned, "").unwrap();

        // Ticket 2 : refusé une fois, CI rouge puis verte, terminé.
        let mut a = store
            .create_ticket(NewTicket {
                title: "A".into(),
                ..Default::default()
            })
            .unwrap();
        store.transition(&mut a, Planned, "").unwrap();
        store.transition(&mut a, InProgress, "").unwrap();
        store.transition(&mut a, InReview, "PR ouverte").unwrap();
        store
            .add_note(
                a.id,
                "Relecteur (m) : changements demandés sur la pull request n° 1 (1 problème(s)). x",
            )
            .unwrap();
        store.transition(&mut a, InProgress, "renvoi").unwrap();
        store.transition(&mut a, InReview, "PR corrigée").unwrap();
        store
            .add_note(a.id, "Relecteur (m) : pull request n° 1 approuvée. ok")
            .unwrap();
        store
            .add_note(
                a.id,
                "Testeur (m) : la CI échoue sur la pull request n° 1 (commit a)",
            )
            .unwrap();
        store
            .add_note(
                a.id,
                "Testeur (m) : la CI réussit sur la pull request n° 1 (commit b).",
            )
            .unwrap();
        store.transition(&mut a, Done, "fusionnée").unwrap();

        // Ticket 3 : approuvé du premier coup, bloqué puis relancé.
        let mut b = store
            .create_ticket(NewTicket {
                title: "B".into(),
                ..Default::default()
            })
            .unwrap();
        store.transition(&mut b, Planned, "").unwrap();
        store.transition(&mut b, InProgress, "").unwrap();
        store.transition(&mut b, InReview, "").unwrap();
        store
            .add_note(b.id, "Relecteur (m) : pull request n° 2 approuvée. ok")
            .unwrap();
        store.transition(&mut b, Blocked, "conflit").unwrap();
        store
            .transition(&mut b, Planned, "Chef de projet : ticket relancé (conflit)")
            .unwrap();

        let m = compute(&store).unwrap();
        assert_eq!(m.goals, (0, 1));
        assert_eq!(m.done(), 1);
        assert_eq!(m.count(Planned), 1);
        assert_eq!(m.first_review_approvals, (1, 2));
        assert_eq!(m.ci_failures, (1, 2));
        assert_eq!(m.blocked_once, 1);
        assert_eq!(m.restarts, 1);
        assert!(m.average_lead_time_secs.is_some_and(|s| s >= 0.0));
    }
}
