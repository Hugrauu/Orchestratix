//! Cahier des charges et plan de vérification : exigences, vérifications,
//! résultats et liens avec les tickets.

use std::collections::HashMap;

use orchestratix_core::{
    ConformityRow, Moscow, Requirement, RequirementId, RequirementStatus, Scenario, TicketId,
    Verification, VerificationId, VerificationMethod, VerificationResult, capability_slug,
    conformity_matrix,
};
use rusqlite::{OptionalExtension, Row, params};

use crate::{NOW, Result, Store, StoreError};

/// Données d'une nouvelle exigence (créée à l'état « brouillon »).
#[derive(Debug, Clone, Default)]
pub struct NewRequirement {
    /// Dépôt du projet (`proprietaire/nom`).
    pub repository: String,
    /// Énoncé.
    pub statement: String,
    /// Capacité (rangement dans `openspec/specs/`), normalisée à l'écriture.
    pub capability: String,
    /// Scénarios QUAND/ALORS.
    pub scenarios: Vec<Scenario>,
    /// Priorité MoSCoW.
    pub priority: Moscow,
    /// Version cible.
    pub version: Option<String>,
    /// Origine.
    pub origin: String,
}

/// Données d'une nouvelle vérification.
#[derive(Debug, Clone)]
pub struct NewVerification {
    /// Dépôt du projet.
    pub repository: String,
    /// Titre court.
    pub title: String,
    /// Méthode.
    pub method: VerificationMethod,
    /// Procédure.
    pub procedure: String,
    /// Critère de réussite.
    pub success_criterion: String,
    /// Exigences couvertes (au moins une, du même dépôt).
    pub requirements: Vec<RequirementId>,
}

fn method_code(m: VerificationMethod) -> String {
    m.letter().to_string()
}

fn scenarios_json(scenarios: &[Scenario]) -> String {
    serde_json::Value::Array(
        scenarios
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name.trim(),
                    "when": s.when.trim(),
                    "then": s.then.trim(),
                })
            })
            .collect(),
    )
    .to_string()
}

fn parse_scenarios(text: &str) -> Result<Vec<Scenario>> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| StoreError::Corrupt(format!("scénarios illisibles ({e})")))?;
    let field = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|v| Scenario {
                    name: field(v, "name"),
                    when: field(v, "when"),
                    then: field(v, "then"),
                })
                .collect()
        })
        .unwrap_or_default())
}

fn read_requirement(r: &Row<'_>) -> rusqlite::Result<Result<Requirement>> {
    let id: i64 = r.get("id")?;
    let priority: String = r.get("priority")?;
    let status: String = r.get("status")?;
    let base = (
        r.get::<_, String>("repository")?,
        r.get::<_, String>("statement")?,
        r.get::<_, String>("capability")?,
        r.get::<_, String>("scenarios")?,
        r.get::<_, Option<String>>("version")?,
        r.get::<_, String>("origin")?,
        r.get::<_, Option<String>>("review_note")?,
    );
    Ok((|| {
        let (repository, statement, capability, scenarios, version, origin, review_note) = base;
        Ok(Requirement {
            id: RequirementId(id as u64),
            repository,
            statement,
            capability,
            scenarios: parse_scenarios(&scenarios)?,
            priority: Moscow::from_code(&priority)
                .ok_or_else(|| StoreError::Corrupt(format!("priorité « {priority} »")))?,
            version,
            origin,
            status: RequirementStatus::from_code(&status)
                .ok_or_else(|| StoreError::Corrupt(format!("état d'exigence « {status} »")))?,
            review_note,
        })
    })())
}

impl Store {
    /// Crée une exigence à l'état « brouillon ».
    pub fn create_requirement(&mut self, new: NewRequirement) -> Result<Requirement> {
        if new.statement.trim().is_empty() {
            return Err(StoreError::Invalid(
                "une exigence doit avoir un énoncé".into(),
            ));
        }
        self.conn.execute(
            "INSERT INTO requirements
                (repository, statement, capability, scenarios, priority, version, origin, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                new.repository,
                new.statement.trim(),
                capability_slug(&new.capability),
                scenarios_json(&new.scenarios),
                new.priority.code(),
                new.version,
                new.origin,
                RequirementStatus::Draft.code(),
            ],
        )?;
        self.requirement(RequirementId(self.conn.last_insert_rowid() as u64))
    }

    /// Lit une exigence.
    pub fn requirement(&self, id: RequirementId) -> Result<Requirement> {
        self.conn
            .query_row(
                "SELECT * FROM requirements WHERE id = ?1",
                [id.0 as i64],
                read_requirement,
            )
            .optional()?
            .ok_or(StoreError::RequirementNotFound(id))?
    }

    /// Exigences d'un dépôt (ou de tous), par numéro.
    pub fn requirements(&self, repository: Option<&str>) -> Result<Vec<Requirement>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM requirements WHERE ?1 IS NULL OR repository = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([repository], read_requirement)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Réécrit une exigence (énoncé, capacité, scénarios, priorité, version,
    /// origine).
    ///
    /// Une exigence relue ou validée repasse en « brouillon » : elle devra
    /// être relue et validée de nouveau.
    pub fn rewrite_requirement(&mut self, requirement: &mut Requirement) -> Result<()> {
        let stored = self.requirement(requirement.id)?;
        if stored.status == RequirementStatus::Withdrawn {
            return Err(StoreError::Invalid(format!(
                "l'exigence {} est retirée",
                requirement.id
            )));
        }
        let status = RequirementStatus::Draft;
        self.conn.execute(
            &format!(
                "UPDATE requirements SET statement = ?2, capability = ?3, scenarios = ?4,
                    priority = ?5, version = ?6, origin = ?7, status = ?8, updated_at = {NOW}
                 WHERE id = ?1"
            ),
            params![
                requirement.id.0 as i64,
                requirement.statement.trim(),
                capability_slug(&requirement.capability),
                scenarios_json(&requirement.scenarios),
                requirement.priority.code(),
                requirement.version,
                requirement.origin,
                status.code(),
            ],
        )?;
        *requirement = self.requirement(requirement.id)?;
        Ok(())
    }

    /// Change l'état d'une exigence si la règle le permet, avec une note
    /// (motif de refus, remarque de validation…).
    pub fn set_requirement_status(
        &mut self,
        id: RequirementId,
        next: RequirementStatus,
        note: Option<&str>,
    ) -> Result<Requirement> {
        let current = self.requirement(id)?;
        if !current.status.can_transition_to(next) {
            return Err(StoreError::Invalid(format!(
                "l'exigence {id} ne peut pas passer de « {} » à « {next} »",
                current.status
            )));
        }
        self.conn.execute(
            &format!(
                "UPDATE requirements SET status = ?2, review_note = COALESCE(?3, review_note),
                    updated_at = {NOW}
                 WHERE id = ?1"
            ),
            params![id.0 as i64, next.code(), note],
        )?;
        self.requirement(id)
    }

    /// Crée une vérification et ses liens vers les exigences couvertes.
    pub fn create_verification(&mut self, new: NewVerification) -> Result<Verification> {
        if new.requirements.is_empty() {
            return Err(StoreError::Invalid(
                "une vérification doit couvrir au moins une exigence".into(),
            ));
        }
        for r in &new.requirements {
            let req = self.requirement(*r)?;
            if req.repository != new.repository {
                return Err(StoreError::Invalid(format!(
                    "l'exigence {r} appartient au dépôt {}",
                    req.repository
                )));
            }
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO verifications (repository, title, method, procedure, success_criterion)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                new.repository,
                new.title.trim(),
                method_code(new.method),
                new.procedure.trim(),
                new.success_criterion.trim(),
            ],
        )?;
        let id = tx.last_insert_rowid();
        for r in &new.requirements {
            tx.execute(
                "INSERT OR IGNORE INTO verification_requirements (verification_id, requirement_id)
                 VALUES (?1, ?2)",
                params![id, r.0 as i64],
            )?;
        }
        tx.commit()?;
        self.verification(VerificationId(id as u64))
    }

    /// Lit une vérification.
    pub fn verification(&self, id: VerificationId) -> Result<Verification> {
        self.verifications_where("v.id = ?1", id.0 as i64)?
            .pop()
            .ok_or(StoreError::VerificationNotFound(id))
    }

    /// Vérifications d'un dépôt (ou de tous), par numéro.
    pub fn verifications(&self, repository: Option<&str>) -> Result<Vec<Verification>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM verifications WHERE ?1 IS NULL OR repository = ?1 ORDER BY id",
        )?;
        let ids: Vec<i64> = stmt
            .query_map([repository], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.verifications_where("v.id = ?1", id)?);
        }
        Ok(out)
    }

    fn verifications_where(&self, filter: &str, arg: i64) -> Result<Vec<Verification>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT v.id, v.repository, v.title, v.method, v.procedure, v.success_criterion,
                    v.approved, v.review_note
             FROM verifications v WHERE {filter} ORDER BY v.id"
        ))?;
        struct Raw {
            id: i64,
            repository: String,
            title: String,
            method: String,
            procedure: String,
            success_criterion: String,
            approved: Option<bool>,
            review_note: Option<String>,
        }
        let rows: Vec<Raw> = stmt
            .query_map([arg], |r| {
                Ok(Raw {
                    id: r.get(0)?,
                    repository: r.get(1)?,
                    title: r.get(2)?,
                    method: r.get(3)?,
                    procedure: r.get(4)?,
                    success_criterion: r.get(5)?,
                    approved: r.get(6)?,
                    review_note: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for raw in rows {
            let Raw {
                id,
                repository,
                title,
                method,
                procedure,
                success_criterion,
                approved,
                review_note,
            } = raw;
            let requirements = self
                .conn
                .prepare(
                    "SELECT requirement_id FROM verification_requirements
                     WHERE verification_id = ?1 ORDER BY requirement_id",
                )?
                .query_map([id], |r| r.get::<_, i64>(0))?
                .map(|r| r.map(|n| RequirementId(n as u64)))
                .collect::<rusqlite::Result<_>>()?;
            out.push(Verification {
                id: VerificationId(id as u64),
                repository,
                title,
                method: method
                    .parse()
                    .map_err(|_| StoreError::Corrupt(format!("méthode « {method} »")))?,
                procedure,
                success_criterion,
                requirements,
                approved,
                review_note,
            });
        }
        Ok(out)
    }

    /// Avis du responsable qualité sur une vérification.
    pub fn review_verification(
        &mut self,
        id: VerificationId,
        approved: bool,
        note: &str,
    ) -> Result<Verification> {
        let changed = self.conn.execute(
            "UPDATE verifications SET approved = ?2, review_note = ?3 WHERE id = ?1",
            params![id.0 as i64, approved, note],
        )?;
        if changed == 0 {
            return Err(StoreError::VerificationNotFound(id));
        }
        self.verification(id)
    }

    /// Enregistre le résultat d'une exécution de vérification.
    pub fn record_result(
        &mut self,
        verification: VerificationId,
        passed: bool,
        commit: Option<&str>,
        note: &str,
    ) -> Result<()> {
        self.verification(verification)?;
        self.conn.execute(
            "INSERT INTO verification_results (verification_id, passed, commit_sha, note)
             VALUES (?1, ?2, ?3, ?4)",
            params![verification.0 as i64, passed, commit, note],
        )?;
        Ok(())
    }

    /// Dernier résultat de chaque vérification d'un dépôt (ou de tous).
    pub fn latest_results(
        &self,
        repository: Option<&str>,
    ) -> Result<HashMap<VerificationId, VerificationResult>> {
        let mut stmt = self.conn.prepare(
            "SELECT r.verification_id, r.passed, r.commit_sha, r.note, r.at
             FROM verification_results r JOIN verifications v ON v.id = r.verification_id
             WHERE (?1 IS NULL OR v.repository = ?1)
               AND r.id = (SELECT MAX(id) FROM verification_results
                           WHERE verification_id = r.verification_id)",
        )?;
        let rows = stmt.query_map([repository], |r| {
            Ok(VerificationResult {
                verification: VerificationId(r.get::<_, i64>(0)? as u64),
                passed: r.get(1)?,
                commit: r.get(2)?,
                note: r.get(3)?,
                at: r.get(4)?,
            })
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let res = row?;
            out.insert(res.verification, res);
        }
        Ok(out)
    }

    /// Matrice de conformité d'un dépôt.
    pub fn conformity(&self, repository: &str) -> Result<Vec<ConformityRow>> {
        Ok(conformity_matrix(
            &self.requirements(Some(repository))?,
            &self.verifications(Some(repository))?,
            &self.latest_results(Some(repository))?,
        ))
    }

    /// Relie un ticket aux exigences qu'il sert.
    pub fn link_ticket_requirements(
        &mut self,
        ticket: TicketId,
        requirements: &[RequirementId],
    ) -> Result<()> {
        self.ticket(ticket)?;
        for r in requirements {
            self.requirement(*r)?;
        }
        let tx = self.conn.transaction()?;
        for r in requirements {
            tx.execute(
                "INSERT OR IGNORE INTO ticket_requirements (ticket_id, requirement_id) VALUES (?1, ?2)",
                params![ticket.0 as i64, r.0 as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Exigences servies par un ticket.
    pub fn ticket_requirements(&self, ticket: TicketId) -> Result<Vec<RequirementId>> {
        Ok(self
            .conn
            .prepare(
                "SELECT requirement_id FROM ticket_requirements WHERE ticket_id = ?1
                 ORDER BY requirement_id",
            )?
            .query_map([ticket.0 as i64], |r| r.get::<_, i64>(0))?
            .map(|r| r.map(|n| RequirementId(n as u64)))
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NewTicket;
    use RequirementStatus::*;
    use orchestratix_core::Conformity;

    fn new_req(statement: &str) -> NewRequirement {
        NewRequirement {
            repository: "hugo/cb".into(),
            statement: statement.into(),
            scenarios: vec![Scenario {
                name: "Mesure".into(),
                when: "on lance le jeu".into(),
                then: "c'est mesurable".into(),
            }],
            version: Some("v0.1".into()),
            ..Default::default()
        }
    }

    #[test]
    fn requirement_lifecycle() {
        let mut store = Store::open_in_memory().unwrap();
        let r = store
            .create_requirement(new_req("Le jeu doit démarrer"))
            .unwrap();
        assert_eq!(r.id, RequirementId(1));
        assert_eq!(r.status, Draft);
        assert_eq!(r.priority, Moscow::Must);

        assert!(store.set_requirement_status(r.id, Baselined, None).is_err());
        let r = store
            .set_requirement_status(r.id, Rejected, Some("critère non chiffré"))
            .unwrap();
        assert_eq!(r.review_note.as_deref(), Some("critère non chiffré"));
        store.set_requirement_status(r.id, Draft, None).unwrap();
        store
            .set_requirement_status(r.id, Reviewed, Some("SMART"))
            .unwrap();
        let mut r = store.set_requirement_status(r.id, Baselined, None).unwrap();
        assert_eq!(r.status, Baselined);
        assert_eq!(r.review_note.as_deref(), Some("SMART"));

        // Réécrire une exigence validée la remet en brouillon.
        assert_eq!(r.capability, "general");
        assert_eq!(r.scenarios[0].then, "c'est mesurable");
        r.scenarios[0].then = "en moins de 2 s".into();
        r.capability = "Écran titre".into();
        store.rewrite_requirement(&mut r).unwrap();
        assert_eq!(r.status, Draft);
        assert_eq!(r.scenarios[0].then, "en moins de 2 s");
        assert_eq!(r.capability, "ecran-titre");

        store.set_requirement_status(r.id, Withdrawn, None).unwrap();
        assert!(store.rewrite_requirement(&mut r).is_err());
        assert!(store.set_requirement_status(r.id, Draft, None).is_err());
    }

    #[test]
    fn requirements_by_repository() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_requirement(new_req("A")).unwrap();
        store
            .create_requirement(NewRequirement {
                repository: "autre/depot".into(),
                ..new_req("B")
            })
            .unwrap();
        assert!(store.create_requirement(new_req("  ")).is_err());
        assert_eq!(store.requirements(None).unwrap().len(), 2);
        let mine = store.requirements(Some("hugo/cb")).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].statement, "A");
        assert!(matches!(
            store.requirement(RequirementId(9)),
            Err(StoreError::RequirementNotFound(_))
        ));
    }

    #[test]
    fn verifications_results_and_matrix() {
        let mut store = Store::open_in_memory().unwrap();
        let a = store.create_requirement(new_req("A")).unwrap().id;
        let b = store.create_requirement(new_req("B")).unwrap().id;
        let other = store
            .create_requirement(NewRequirement {
                repository: "autre/depot".into(),
                ..new_req("C")
            })
            .unwrap()
            .id;

        let base = NewVerification {
            repository: "hugo/cb".into(),
            title: "Rebond".into(),
            method: VerificationMethod::Test,
            procedure: "test/test_balle.gd".into(),
            success_criterion: "vert".into(),
            requirements: vec![b, a, a],
        };
        let v = store.create_verification(base.clone()).unwrap();
        assert_eq!(v.id, VerificationId(1));
        assert_eq!(v.requirements, [a, b]);
        assert!(
            store
                .create_verification(NewVerification {
                    requirements: vec![],
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            store
                .create_verification(NewVerification {
                    requirements: vec![other],
                    ..base.clone()
                })
                .is_err()
        );
        let demo = store
            .create_verification(NewVerification {
                method: VerificationMethod::Demonstration,
                requirements: vec![b],
                ..base
            })
            .unwrap();

        let m = store.conformity("hugo/cb").unwrap();
        assert_eq!(m[0].conformity, Conformity::NotVerified);

        store
            .record_result(v.id, false, Some("abc"), "échec")
            .unwrap();
        store.record_result(v.id, true, Some("def"), "").unwrap();
        store
            .record_result(demo.id, true, None, "vu par le chef d'orchestre")
            .unwrap();
        assert!(
            store
                .record_result(VerificationId(42), true, None, "")
                .is_err()
        );

        let latest = store.latest_results(Some("hugo/cb")).unwrap();
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[&v.id].commit.as_deref(), Some("def"));
        let m = store.conformity("hugo/cb").unwrap();
        assert!(m.iter().all(|r| r.conformity == Conformity::Compliant));
        assert_eq!(store.verifications(Some("hugo/cb")).unwrap().len(), 2);
        assert!(store.verifications(Some("autre/depot")).unwrap().is_empty());
    }

    #[test]
    fn tickets_serve_requirements() {
        let mut store = Store::open_in_memory().unwrap();
        let a = store.create_requirement(new_req("A")).unwrap().id;
        let b = store.create_requirement(new_req("B")).unwrap().id;
        let t = store
            .create_ticket(NewTicket {
                title: "Balle".into(),
                ..Default::default()
            })
            .unwrap();
        store.link_ticket_requirements(t.id, &[b, a]).unwrap();
        store.link_ticket_requirements(t.id, &[a]).unwrap();
        assert_eq!(store.ticket_requirements(t.id).unwrap(), [a, b]);
        assert!(
            store
                .link_ticket_requirements(t.id, &[RequirementId(9)])
                .is_err()
        );
    }
}
