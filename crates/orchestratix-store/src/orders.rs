//! Ordres du chef d'orchestre : une commande qui fait travailler un agent, donnée
//! pendant qu'`orchestratix equipe` tourne, passe juste après l'étape en
//! cours, avant ce que le chef de projet avait prévu.

use orchestratix_core::TicketId;
use rusqlite::{OptionalExtension, params};

use crate::{Result, Store, StoreError};

/// Ce que demande l'ordre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKind {
    /// Développeur sur le ticket (`travailler`).
    Develop,
    /// Relecteur sur la PR du ticket (`relire`).
    Review,
    /// Testeur dev : tests d'abord, ou verdict de la CI (`tester`).
    Test,
    /// Fusion de la PR (`integrer`).
    Integrate,
    /// Reprise d'un ticket bloqué par le chef de projet (`debloquer`).
    Unblock,
    /// Ménage et recherche de failles sur un dépôt (`menage`).
    Tidy,
    /// Étape suivante du ticket, quelle qu'elle soit (`cycle`, `objectif`).
    Advance,
}

impl OrderKind {
    const ALL: [OrderKind; 7] = [
        OrderKind::Develop,
        OrderKind::Review,
        OrderKind::Test,
        OrderKind::Integrate,
        OrderKind::Unblock,
        OrderKind::Tidy,
        OrderKind::Advance,
    ];

    fn code(self) -> &'static str {
        match self {
            OrderKind::Develop => "develop",
            OrderKind::Review => "review",
            OrderKind::Test => "test",
            OrderKind::Integrate => "integrate",
            OrderKind::Unblock => "unblock",
            OrderKind::Tidy => "tidy",
            OrderKind::Advance => "advance",
        }
    }
}

/// Où en est un ordre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderStatus {
    /// Attend la fin de l'étape en cours.
    Pending,
    /// En cours.
    Running,
    /// Fait.
    Done,
    /// Échoué (voir la note).
    Failed,
    /// Annulé par le chef d'orchestre.
    Cancelled,
}

impl OrderStatus {
    const ALL: [OrderStatus; 5] = [
        OrderStatus::Pending,
        OrderStatus::Running,
        OrderStatus::Done,
        OrderStatus::Failed,
        OrderStatus::Cancelled,
    ];

    fn code(self) -> &'static str {
        match self {
            OrderStatus::Pending => "pending",
            OrderStatus::Running => "running",
            OrderStatus::Done => "done",
            OrderStatus::Failed => "failed",
            OrderStatus::Cancelled => "cancelled",
        }
    }

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            OrderStatus::Pending => "en attente",
            OrderStatus::Running => "en cours",
            OrderStatus::Done => "fait",
            OrderStatus::Failed => "échoué",
            OrderStatus::Cancelled => "annulé",
        }
    }
}

/// Ordre du chef d'orchestre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// Numéro, croissant dans le temps.
    pub id: u64,
    /// Ce qui est demandé.
    pub kind: OrderKind,
    /// Ticket concerné.
    pub ticket: Option<TicketId>,
    /// Dépôt concerné (ménage).
    pub repository: Option<String>,
    /// La commande telle que donnée.
    pub label: String,
    /// Où il en est.
    pub status: OrderStatus,
    /// Résultat ou erreur.
    pub note: String,
}

const COLUMNS: &str = "id, kind, ticket_id, repository, label, status, note";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Order>> {
    let kind: String = r.get(1)?;
    let status: String = r.get(5)?;
    let mut order = Order {
        id: r.get::<_, i64>(0)? as u64,
        kind: OrderKind::Develop,
        ticket: r.get::<_, Option<i64>>(2)?.map(|t| TicketId(t as u64)),
        repository: r.get(3)?,
        label: r.get(4)?,
        status: OrderStatus::Pending,
        note: r.get(6)?,
    };
    Ok((|| {
        order.kind = OrderKind::ALL
            .into_iter()
            .find(|k| k.code() == kind)
            .ok_or_else(|| StoreError::Corrupt(format!("ordre {kind}")))?;
        order.status = OrderStatus::ALL
            .into_iter()
            .find(|s| s.code() == status)
            .ok_or_else(|| StoreError::Corrupt(format!("état d'ordre {status}")))?;
        Ok(order)
    })())
}

impl Store {
    /// Enregistre un ordre, en attente.
    pub fn create_order(
        &mut self,
        kind: OrderKind,
        ticket: Option<TicketId>,
        repository: Option<&str>,
        label: &str,
    ) -> Result<Order> {
        self.conn.execute(
            "INSERT INTO orders (kind, ticket_id, repository, label, status)
             VALUES (?1, ?2, ?3, ?4, 'pending')",
            params![kind.code(), ticket.map(|t| t.0 as i64), repository, label],
        )?;
        self.order(self.conn.last_insert_rowid() as u64)
    }

    /// Lit un ordre.
    pub fn order(&self, id: u64) -> Result<Order> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM orders WHERE id = ?1"),
                [id as i64],
                row,
            )
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("l'ordre {id} n'existe pas")))?
    }

    /// Ordres en attente ou en cours, du plus ancien au plus récent ; avec
    /// `all`, aussi les 50 derniers terminés.
    pub fn orders(&self, all: bool) -> Result<Vec<Order>> {
        let sql = if all {
            format!(
                "SELECT {COLUMNS} FROM (SELECT * FROM orders ORDER BY id DESC LIMIT 50) ORDER BY id"
            )
        } else {
            format!(
                "SELECT {COLUMNS} FROM orders WHERE status IN ('pending', 'running') ORDER BY id"
            )
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Prend le plus ancien ordre en attente et le passe « en cours ».
    pub fn take_order(&mut self) -> Result<Option<Order>> {
        let next = self
            .conn
            .query_row(
                "SELECT id FROM orders WHERE status = 'pending' ORDER BY id LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        let Some(id) = next else {
            return Ok(None);
        };
        self.conn
            .execute("UPDATE orders SET status = 'running' WHERE id = ?1", [id])?;
        self.order(id as u64).map(Some)
    }

    /// Termine un ordre en cours.
    pub fn finish_order(&mut self, id: u64, ok: bool, note: &str) -> Result<()> {
        let status = if ok {
            OrderStatus::Done
        } else {
            OrderStatus::Failed
        };
        self.conn.execute(
            "UPDATE orders SET status = ?2, note = ?3 WHERE id = ?1",
            params![id as i64, status.code(), note],
        )?;
        Ok(())
    }

    /// Annule un ordre qui n'a pas encore commencé.
    pub fn cancel_order(&mut self, id: u64) -> Result<Order> {
        let order = self.order(id)?;
        if order.status != OrderStatus::Pending {
            return Err(StoreError::Invalid(format!(
                "l'ordre {id} est {} : seul un ordre en attente s'annule",
                order.status.label()
            )));
        }
        self.conn.execute(
            "UPDATE orders SET status = 'cancelled' WHERE id = ?1",
            [id as i64],
        )?;
        self.order(id)
    }

    /// Une séance interrompue laisse des ordres « en cours » : ils repassent
    /// en attente.
    pub fn requeue_running_orders(&mut self) -> Result<()> {
        self.conn.execute(
            "UPDATE orders SET status = 'pending' WHERE status = 'running'",
            [],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_go_first_in_first_out_and_only_pending_ones_cancel() {
        let mut s = Store::open_in_memory().unwrap();
        let a = s
            .create_order(OrderKind::Develop, Some(TicketId(3)), None, "travailler 3")
            .unwrap();
        let b = s
            .create_order(OrderKind::Tidy, None, Some("hugo/cb"), "menage")
            .unwrap();
        let c = s
            .create_order(OrderKind::Review, Some(TicketId(4)), None, "relire 4")
            .unwrap();
        assert_eq!(s.orders(false).unwrap().len(), 3);
        s.cancel_order(c.id).unwrap();

        let first = s.take_order().unwrap().unwrap();
        assert_eq!((first.id, first.status), (a.id, OrderStatus::Running));
        assert!(s.cancel_order(a.id).is_err());
        s.finish_order(a.id, true, "").unwrap();

        // Séance coupée pendant l'ordre b : il repasse en attente.
        let second = s.take_order().unwrap().unwrap();
        assert_eq!(second.repository.as_deref(), Some("hugo/cb"));
        s.requeue_running_orders().unwrap();
        assert_eq!(s.order(b.id).unwrap().status, OrderStatus::Pending);
        s.take_order().unwrap();
        s.finish_order(b.id, false, "Forgejo injoignable").unwrap();

        assert!(s.take_order().unwrap().is_none());
        assert!(s.orders(false).unwrap().is_empty());
        let all = s.orders(true).unwrap();
        assert_eq!(
            all.iter().map(|o| o.status).collect::<Vec<_>>(),
            [
                OrderStatus::Done,
                OrderStatus::Failed,
                OrderStatus::Cancelled
            ]
        );
        assert_eq!(all[1].note, "Forgejo injoignable");
    }
}
