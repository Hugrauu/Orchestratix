//! Responsable qualité : la qualité du projet dans son ensemble.
//!
//! - **Exigences SMART** : après le contrôle de forme (sans modèle), chaque
//!   exigence est jugée par le modèle (spécifique, mesurable, atteignable,
//!   pertinente, datée par sa version). Refusée, elle repart au chef de
//!   projet avec le motif (voir [`crate::framing`]).
//! - **Tests pertinents** : chaque vérification du chef testeur est relue
//!   (« prouve-t-elle vraiment ses exigences ? »). Refusée, elle est écartée
//!   du plan et de la matrice, et le chef testeur en écrit une autre avec le
//!   motif.
//! - **Sécurité**, sans modèle : recherche dans la branche principale des
//!   appels système, accès réseau, accès hors du projet, code dynamique et
//!   secrets écrits en clair. Chaque alerte ouvre une anomalie.
//! - **Gestion de configuration** : le ménage des branches et PR des agents
//!   ([`crate::janitor`]), passé avec la recherche de sécurité.
//! - **Audit** d'un dépôt ou d'une version, sans modèle : exigences non
//!   validées ou non couvertes, vérifications en échec ou à faire,
//!   anomalies ouvertes.

use orchestratix_core::{
    ChatMessage, Conformity, Engine, Priority, Requirement, RequirementId, RequirementStatus, Role,
    Ticket, TicketId, TicketStatus, Verification, VerificationId, VerificationMethod,
};
use orchestratix_forgejo::{ForgejoClient, ForgejoError, RepoRef};
use orchestratix_scheduler::GpuQueue;
use orchestratix_store::{NewTicket, Store, StoreError};
use serde::Deserialize;

use crate::manager::{ManagerConfig, ManagerError};
use crate::{llm, skills};

/// Préfixe du titre des anomalies de sécurité.
pub const SECURITY_PREFIX: &str = "[SÉCU]";

const VERDICT_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "verdict": {"type": "string", "enum": ["ok", "ko"]},
    "reason": {"type": "string"}
  },
  "required": ["verdict", "reason"]
}"#;

/// Demande un verdict ok/ko argumenté. `Ok(raison)` si ok, `Err(raison)`
/// si ko.
async fn verdict<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    ticket: &Ticket,
    (step, system): (&str, &str),
    prompt: String,
    config: &ManagerConfig,
) -> Result<Result<String, String>, ManagerError> {
    let system = skills::system_with_skills(
        store,
        ticket.id,
        &config.skills,
        skills::Usage {
            role: Role::QualityManager,
            step,
            kinds: &[],
            text: &skills::ticket_text(ticket),
        },
        system.to_owned(),
    )?;
    let answer = llm::ask(
        queue,
        store,
        llm::Ask {
            model: &config.model,
            temperature: 0.0,
            context_tokens: config.context_tokens,
            max_tokens: 512,
            schema: Some(VERDICT_SCHEMA),
            attempts: config.attempts,
            priority: ticket.priority,
            ticket: ticket.id,
            role: Some(Role::QualityManager),
            web: config.web.for_role(Role::QualityManager),
        },
        vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        |raw| {
            #[derive(Deserialize)]
            struct Raw {
                verdict: String,
                reason: String,
            }
            let r: Raw =
                serde_json::from_str(raw.trim()).map_err(|e| format!("JSON illisible ({e})"))?;
            let reason = r.reason.trim().to_string();
            if reason.is_empty() {
                return Err("reason est vide".into());
            }
            match r.verdict.as_str() {
                "ok" => Ok(Ok(reason)),
                "ko" => Ok(Err(reason)),
                other => Err(format!("verdict « {other} » inconnu : ok ou ko")),
            }
        },
    )
    .await?;
    Ok(answer.value)
}

const SMART_PROMPT: &str = "Tu es responsable qualité dans une équipe logicielle. Tu relis une \
exigence du cahier des charges et tu dis si elle est SMART :
- Spécifique : un seul comportement, sans ambiguïté ;
- Mesurable : le critère permet de dire oui ou non sans interprétation (valeur, comportement \
observable) ;
- Atteignable : réalisable par une petite équipe dans un petit jeu ;
- Pertinente : sert l'objectif ;
- Temporelle : rattachée à une version.

Réponds uniquement avec un objet JSON de la forme {\"verdict\": \"ok\", \"reason\": \"…\"}.
- verdict \"ko\" seulement pour un vrai défaut ; reason dit alors précisément quoi corriger.
- Tout est écrit en français.";

/// Jugement SMART d'une exigence. `Ok(note)` si elle est acceptée.
pub async fn smart_review<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    objective: &Ticket,
    r: &Requirement,
    config: &ManagerConfig,
) -> Result<Result<String, String>, ManagerError> {
    let prompt = format!(
        "# Objectif\n\n{}\n\n# Exigence {}\n\nÉnoncé : {}\nScénarios : {}\nPriorité : {}\nVersion : {}\n",
        objective.description,
        r.id,
        r.statement,
        r.scenarios_text(),
        r.priority,
        r.version.as_deref().unwrap_or("?")
    );
    verdict(
        queue,
        store,
        objective,
        ("smart", SMART_PROMPT),
        prompt,
        config,
    )
    .await
}

/// Vérifications d'un objectif pas encore relues par la qualité.
fn pending_verifications(
    store: &Store,
    objective: TicketId,
) -> Result<Vec<Verification>, StoreError> {
    let t = store.ticket(objective)?;
    let reqs = store.ticket_requirements(objective)?;
    Ok(store
        .verifications(t.repository.as_deref())?
        .into_iter()
        .filter(|v| v.approved.is_none() && v.requirements.iter().any(|r| reqs.contains(r)))
        .collect())
}

/// Objectifs dont des vérifications attendent la relecture de la qualité.
pub fn verifications_to_review(store: &Store) -> Result<Vec<TicketId>, StoreError> {
    let mut out = Vec::new();
    for t in store.tickets()? {
        if t.goal
            && t.parent.is_none()
            && !t.status().is_final()
            && !pending_verifications(store, t.id)?.is_empty()
        {
            out.push(t.id);
        }
    }
    Ok(out)
}

const TEST_REVIEW_PROMPT: &str = "Tu es responsable qualité dans une équipe logicielle. Tu relis \
une vérification du plan de vérification et tu dis si elle prouve vraiment les exigences qu'elle \
couvre.

Méthodes : T test automatique, A analyse, I inspection, D démonstration jouée par le chef d'orchestre.

Réponds uniquement avec un objet JSON de la forme {\"verdict\": \"ok\", \"reason\": \"…\"}.
- verdict \"ko\" si la procédure ou le critère de réussite ne permettent pas de conclure que \
chaque exigence couverte est respectée, ou si la méthode ne convient pas (par exemple une \
démonstration pour une règle de calcul qu'un test vérifierait) ; reason dit quoi changer.
- Tout est écrit en français.";

/// Relit les vérifications d'un objectif. Renvoie (acceptées, refusées).
pub async fn review_verifications<E: Engine>(
    queue: &GpuQueue<E>,
    store: &mut Store,
    objective: TicketId,
    config: &ManagerConfig,
) -> Result<(Vec<VerificationId>, Vec<(VerificationId, String)>), ManagerError> {
    let goal = store.ticket(objective)?;
    let (mut accepted, mut rejected) = (Vec::new(), Vec::new());
    let repo = goal.repository.clone().unwrap_or_default();
    for v in pending_verifications(store, objective)? {
        // Déjà deux refus pour ces exigences : celle-ci passe, sinon
        // l'exigence resterait sans vérification.
        let refused = store
            .verifications(Some(&repo))?
            .iter()
            .filter(|o| o.approved == Some(false))
            .filter(|o| o.requirements.iter().any(|r| v.requirements.contains(r)))
            .count();
        if refused >= crate::test_team::MAX_REJECTIONS {
            store.review_verification(
                v.id,
                true,
                &format!("acceptée sans relecture après {refused} refus"),
            )?;
            accepted.push(v.id);
            continue;
        }
        let mut prompt = format!(
            "# Vérification {} ({})\n\n{}\n\nProcédure : {}\nCritère de réussite : {}\n\n# Exigences couvertes\n\n",
            v.id, v.method, v.title, v.procedure, v.success_criterion
        );
        for r in &v.requirements {
            let r = store.requirement(*r)?;
            prompt.push_str(&format!(
                "- {} {} (scénarios : {})\n",
                r.id,
                r.statement,
                r.scenarios_text()
            ));
        }
        match verdict(
            queue,
            store,
            &goal,
            ("verifications", TEST_REVIEW_PROMPT),
            prompt,
            config,
        )
        .await?
        {
            Ok(note) => {
                store.review_verification(v.id, true, &note)?;
                accepted.push(v.id);
            }
            Err(reason) => {
                store.review_verification(v.id, false, &reason)?;
                rejected.push((v.id, reason));
            }
        }
    }
    let mut note = format!(
        "Responsable qualité : relecture du plan de vérification, {} acceptée(s)",
        accepted.len()
    );
    for (v, reason) in &rejected {
        note.push_str(&format!(", {v} écartée ({reason})"));
    }
    store.add_note(objective, &note)?;
    Ok((accepted, rejected))
}

// --- Sécurité ------------------------------------------------------------

/// Alerte de sécurité trouvée dans un fichier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Fichier.
    pub path: String,
    /// Ligne (à partir de 1).
    pub line: usize,
    /// Ce qui est reproché.
    pub what: &'static str,
}

/// Motifs interdits dans le code GDScript, avec leur explication.
const CODE_PATTERNS: [(&str, &str); 12] = [
    ("OS.execute(", "exécution d'une commande système"),
    ("OS.execute_with_pipe(", "exécution d'une commande système"),
    ("OS.create_process(", "lancement d'un processus"),
    ("OS.create_instance(", "lancement d'un processus"),
    (
        "OS.shell_open(",
        "ouverture d'un programme ou d'une adresse externe",
    ),
    ("OS.kill(", "arrêt d'un processus"),
    ("HTTPRequest", "accès réseau (le projet doit rester local)"),
    ("HTTPClient", "accès réseau (le projet doit rester local)"),
    (
        "StreamPeerTCP",
        "accès réseau (le projet doit rester local)",
    ),
    (
        "PacketPeerUDP",
        "accès réseau (le projet doit rester local)",
    ),
    (
        "WebSocketPeer",
        "accès réseau (le projet doit rester local)",
    ),
    ("Expression.new(", "évaluation de code dynamique"),
];

/// Mots qui annoncent un secret quand ils reçoivent une valeur en clair.
const SECRET_WORDS: [&str; 7] = [
    "password",
    "passwd",
    "mot_de_passe",
    "api_key",
    "apikey",
    "secret",
    "token",
];

fn is_scanned(path: &str) -> bool {
    !path.starts_with("docs/")
        && !path.starts_with(".forgejo/")
        && [
            ".gd", ".tscn", ".tres", ".cfg", ".json", ".ini", ".env", ".godot", ".txt",
        ]
        .iter()
        .any(|ext| path.ends_with(ext))
}

/// Cherche les alertes de sécurité dans le texte d'un fichier.
pub fn scan_text(path: &str, text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let code = path.ends_with(".gd");
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        let mut found = |what| {
            out.push(Finding {
                path: path.to_string(),
                line: i + 1,
                what,
            })
        };
        if code {
            if let Some((_, what)) = CODE_PATTERNS.iter().find(|(p, _)| line.contains(p)) {
                found(what);
                continue;
            }
            if line.contains("FileAccess.open(\"/") || line.contains("DirAccess.open(\"/") {
                found("accès à un fichier hors du projet (chemin absolu)");
                continue;
            }
        }
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
            found("clé privée écrite en clair");
            continue;
        }
        let low = line.to_lowercase();
        if SECRET_WORDS.iter().any(|w| {
            low.match_indices(w).any(|(at, _)| {
                let rest = low[at + w.len()..].trim_start();
                let rest = rest
                    .strip_prefix(':')
                    .map(|r| {
                        r.trim_start()
                            .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
                    })
                    .unwrap_or(rest)
                    .trim_start();
                rest.strip_prefix('=')
                    .or_else(|| rest.strip_prefix(':'))
                    .map(str::trim_start)
                    .and_then(|v| v.strip_prefix('"'))
                    .is_some_and(|v| v.find('"').is_some_and(|end| end >= 6))
            })
        }) {
            found("secret écrit en clair");
        }
    }
    out
}

/// Recherche de sécurité sur la branche principale d'un dépôt. Chaque
/// alerte sans anomalie ouverte en ouvre une. Renvoie les alertes et les
/// anomalies ouvertes.
pub async fn security_scan(
    forge: &ForgejoClient,
    store: &mut Store,
    repository: &str,
) -> Result<(Vec<Finding>, Vec<TicketId>), SecurityError> {
    let repo = RepoRef::parse(repository)
        .ok_or_else(|| SecurityError::Repository(repository.to_string()))?;
    let info = forge.repository(&repo).await?;
    if info.empty {
        return Ok((Vec::new(), Vec::new()));
    }
    let tree = forge.tree(&repo, &info.default_branch).await?;
    let mut findings = Vec::new();
    for f in tree
        .iter()
        .filter(|f| is_scanned(&f.path) && f.size < 200_000)
    {
        match forge.read_file(&repo, &f.path, &info.default_branch).await {
            Ok(text) => findings.extend(scan_text(&f.path, &text)),
            Err(ForgejoError::Decode(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let existing: Vec<Ticket> = store
        .tickets()?
        .into_iter()
        .filter(|t| t.anomaly && t.repository.as_deref() == Some(repository))
        .collect();
    let mut opened = Vec::new();
    for f in &findings {
        let title = format!("{SECURITY_PREFIX} {} : {}", f.path, f.what);
        let open = existing
            .iter()
            .any(|t| t.title == title && !t.status().is_final());
        if open || opened.iter().any(|(t, _): &(String, TicketId)| *t == title) {
            continue;
        }
        let mut t = store.create_ticket(NewTicket {
            title: title.clone(),
            description: format!(
                "Le responsable qualité a trouvé dans {} (ligne {}) : {}.\n\nCorriger ou retirer ce \
code ; si c'est voulu, le chef d'orchestre peut abandonner cette anomalie.",
                f.path, f.line, f.what
            ),
            acceptance_criteria: vec![format!("{} ne contient plus : {}", f.path, f.what)],
            priority: Priority::High,
            repository: Some(repository.to_string()),
            parent: None,
            goal: false,
            anomaly: true,
        })?;
        store.transition(
            &mut t,
            TicketStatus::Planned,
            "Anomalie de sécurité ouverte par le responsable qualité",
        )?;
        opened.push((title, t.id));
    }
    Ok((findings, opened.into_iter().map(|(_, id)| id).collect()))
}

/// Échec de la recherche de sécurité.
#[derive(Debug, thiserror::Error)]
pub enum SecurityError {
    /// Nom de dépôt invalide.
    #[error("dépôt « {0} » invalide : attendu proprietaire/nom")]
    Repository(String),
    /// Erreur de stockage.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Erreur de la forge.
    #[error(transparent)]
    Forge(#[from] ForgejoError),
}

// --- Audit ----------------------------------------------------------------

/// Bilan d'audit d'un dépôt (ou d'une version).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Audit {
    /// Exigences pas encore validées par le chef d'orchestre.
    pub not_baselined: Vec<RequirementId>,
    /// Exigences validées qu'aucune vérification ne couvre.
    pub not_covered: Vec<RequirementId>,
    /// Exigences non conformes (dernier résultat en échec).
    pub non_compliant: Vec<RequirementId>,
    /// Exigences en attente de vérification, hors démonstrations.
    pub not_verified: Vec<RequirementId>,
    /// Démonstrations à jouer par le chef d'orchestre.
    pub demonstrations: Vec<VerificationId>,
    /// Vérifications pas encore relues par la qualité.
    pub unreviewed: Vec<VerificationId>,
    /// Anomalies ouvertes.
    pub open_anomalies: Vec<String>,
    /// Tâches pas encore terminées.
    pub open_tasks: Vec<String>,
}

impl Audit {
    /// Vrai si plus rien n'empêche la recette, sauf les démonstrations
    /// que le chef d'orchestre y jouera.
    pub fn ready_for_acceptance(&self) -> bool {
        self.not_baselined.is_empty()
            && self.not_covered.is_empty()
            && self.non_compliant.is_empty()
            && self.not_verified.is_empty()
            && self.unreviewed.is_empty()
            && self.open_anomalies.is_empty()
            && self.open_tasks.is_empty()
    }
}

/// Audit sans modèle d'un dépôt, limité à une version si elle est donnée.
pub fn audit(store: &Store, repository: &str, version: Option<&str>) -> Result<Audit, StoreError> {
    let in_scope = |r: &Requirement| {
        r.status != RequirementStatus::Withdrawn
            && r.priority != orchestratix_core::Moscow::Wont
            && version.is_none_or(|v| r.version.as_deref() == Some(v))
    };
    let reqs: Vec<Requirement> = store
        .requirements(Some(repository))?
        .into_iter()
        .filter(in_scope)
        .collect();
    let ids: Vec<RequirementId> = reqs.iter().map(|r| r.id).collect();
    let verifs: Vec<Verification> = store
        .verifications(Some(repository))?
        .into_iter()
        .filter(|v| v.is_active() && v.requirements.iter().any(|r| ids.contains(r)))
        .collect();
    let latest = store.latest_results(Some(repository))?;
    let rows = orchestratix_core::conformity_matrix(&reqs, &verifs, &latest);
    let mut a = Audit {
        not_baselined: reqs
            .iter()
            .filter(|r| r.status != RequirementStatus::Baselined)
            .map(|r| r.id)
            .collect(),
        unreviewed: verifs
            .iter()
            .filter(|v| v.approved.is_none())
            .map(|v| v.id)
            .collect(),
        demonstrations: verifs
            .iter()
            .filter(|v| {
                v.method == VerificationMethod::Demonstration
                    && !latest.get(&v.id).is_some_and(|r| r.passed)
            })
            .map(|v| v.id)
            .collect(),
        ..Default::default()
    };
    for row in &rows {
        match row.conformity {
            Conformity::NotCovered => a.not_covered.push(row.requirement),
            Conformity::NonCompliant => a.non_compliant.push(row.requirement),
            Conformity::NotVerified => {
                // Seules les démonstrations restent à faire : c'est la recette.
                let only_demos = row.verifications.iter().all(|(_, m, passed)| {
                    passed.is_some() || *m == VerificationMethod::Demonstration
                });
                if !only_demos {
                    a.not_verified.push(row.requirement);
                }
            }
            Conformity::Compliant => {}
        }
    }
    for t in store.tickets()? {
        // Un ticket global ouvert est du travail à faire, même pas encore
        // découpé en tâches ; l'objectif, lui, couvre toutes les versions.
        let objective = t.goal && t.parent.is_none();
        if t.repository.as_deref() != Some(repository) || t.status().is_final() || objective {
            continue;
        }
        let serves = store.ticket_requirements(t.id)?;
        let concerned = version.is_none() || serves.iter().any(|r| ids.contains(r));
        if !concerned {
            continue;
        }
        if t.anomaly {
            a.open_anomalies.push(t.reference());
        } else {
            a.open_tasks.push(t.reference());
        }
    }
    // Les anomalies de sécurité ne servent aucune exigence : elles bloquent
    // toutes les versions.
    if version.is_some() {
        for t in store.tickets()? {
            if t.anomaly
                && t.repository.as_deref() == Some(repository)
                && !t.status().is_final()
                && t.title.starts_with(SECURITY_PREFIX)
                && !a.open_anomalies.contains(&t.reference())
            {
                a.open_anomalies.push(t.reference());
            }
        }
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_queue;
    use orchestratix_core::Moscow;
    use orchestratix_store::{Framing, NewRequirement, NewVerification};
    use serde_json::json;

    #[test]
    fn a_version_is_not_ready_before_its_global_ticket_is_done() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, _) = crate::release::tests::setup(&mut store);
        let ready = |s: &Store| audit(s, "hugo/cb", Some("v0.1")).unwrap();
        assert!(ready(&store).ready_for_acceptance());
        let r = store.requirements(Some("hugo/cb")).unwrap()[0].id;
        let mut new = |parent| {
            let t = store
                .create_ticket(orchestratix_store::NewTicket {
                    title: "[v0.1] Balle".into(),
                    repository: Some("hugo/cb".into()),
                    goal: true,
                    parent,
                    ..Default::default()
                })
                .unwrap();
            store.link_ticket_requirements(t.id, &[r]).unwrap();
            t.id
        };
        // L'objectif ne bloque pas la version ; son ticket global, si, même
        // sans aucune tâche encore découpée.
        let objective = new(None);
        let global = new(Some(objective));
        let a = ready(&store);
        assert_eq!(a.open_tasks, [store.reference(global)]);
        assert!(!a.ready_for_acceptance());
    }

    #[test]
    fn security_patterns() {
        let gd = "extends Node\n# OS.execute(\"ls\") en commentaire\nfunc f():\n\tOS.execute(\"rm\", [])\n\
\tvar f = FileAccess.open(\"/etc/passwd\", FileAccess.READ)\n\tvar s = FileAccess.open(\"user://save\", FileAccess.READ)\n\
\tvar http = HTTPRequest.new()\nconst API_KEY = \"abcdef123456\"\nvar token := \"\"\nvar password: String = \"motdepasse\"\n";
        let found: Vec<(usize, &str)> = scan_text("scripts/a.gd", gd)
            .into_iter()
            .map(|f| (f.line, f.what))
            .collect();
        assert_eq!(
            found,
            [
                (4, "exécution d'une commande système"),
                (5, "accès à un fichier hors du projet (chemin absolu)"),
                (7, "accès réseau (le projet doit rester local)"),
                (8, "secret écrit en clair"),
                (10, "secret écrit en clair"),
            ]
        );
        // Hors du code GDScript, seuls les secrets comptent.
        assert!(scan_text("project.godot", "OS.execute(\"x\")").is_empty());
        assert_eq!(scan_text("a.cfg", "token=\"0123456789\"").len(), 1);
        assert!(!is_scanned("docs/cahier-des-charges.md"));
        assert!(is_scanned("scripts/balle.gd"));
    }

    fn setup(store: &mut Store) -> (TicketId, Vec<RequirementId>) {
        let goal =
            crate::manager::create_goal(store, "Un casse-briques", "hugo/cb", Priority::Normal)
                .unwrap();
        store.set_framing(goal, Framing::Written).unwrap();
        let mut ids = Vec::new();
        for (s, v) in [
            ("Le jeu doit donner 3 vies", "v0.1"),
            ("Le jeu doit avoir un menu", "v0.2"),
        ] {
            let r = store
                .create_requirement(NewRequirement {
                    repository: "hugo/cb".into(),
                    statement: s.into(),
                    scenarios: vec![orchestratix_core::Scenario {
                        name: "Cas nominal".into(),
                        when: "on joue".into(),
                        then: "visible".into(),
                    }],
                    priority: Moscow::Must,
                    version: Some(v.into()),
                    ..Default::default()
                })
                .unwrap();
            ids.push(r.id);
        }
        store.link_ticket_requirements(goal, &ids).unwrap();
        (goal, ids)
    }

    #[tokio::test]
    async fn verifications_are_reviewed() {
        let mut store = Store::open_in_memory().unwrap();
        let (goal, ids) = setup(&mut store);
        let mk = |store: &mut Store, method| {
            store
                .create_verification(NewVerification {
                    repository: "hugo/cb".into(),
                    title: "Vies".into(),
                    method,
                    procedure: "test/test_vies.gd".into(),
                    success_criterion: "3 vies".into(),
                    requirements: vec![ids[0]],
                })
                .unwrap()
                .id
        };
        let t = mk(&mut store, VerificationMethod::Test);
        let d = mk(&mut store, VerificationMethod::Demonstration);
        assert_eq!(verifications_to_review(&store).unwrap(), [goal]);
        let ok = json!({"verdict": "ok", "reason": "le test compte les vies"}).to_string();
        let ko = json!({"verdict": "ko", "reason": "un test suffit, pas besoin de démonstration"})
            .to_string();
        let (accepted, rejected) = with_queue(&[&ok, &ko], async |q| {
            review_verifications(q, &mut store, goal, &ManagerConfig::default()).await
        })
        .await
        .unwrap();
        assert_eq!(accepted, [t]);
        assert_eq!(rejected[0].0, d);
        assert_eq!(store.verification(d).unwrap().approved, Some(false));
        assert!(verifications_to_review(&store).unwrap().is_empty());
    }

    #[test]
    fn audit_lists_what_blocks_a_version() {
        let mut store = Store::open_in_memory().unwrap();
        let (_, ids) = setup(&mut store);
        let a = audit(&store, "hugo/cb", Some("v0.1")).unwrap();
        assert_eq!(a.not_baselined, [ids[0]]);
        assert_eq!(a.not_covered, [ids[0]]);
        assert!(!a.ready_for_acceptance());

        for s in [RequirementStatus::Reviewed, RequirementStatus::Baselined] {
            store.set_requirement_status(ids[0], s, None).unwrap();
        }
        let mk = |store: &mut Store, method| {
            let v = store
                .create_verification(NewVerification {
                    repository: "hugo/cb".into(),
                    title: "Vies".into(),
                    method,
                    procedure: "test/test_vies.gd".into(),
                    success_criterion: "3 vies".into(),
                    requirements: vec![ids[0]],
                })
                .unwrap()
                .id;
            store.review_verification(v, true, "ok").unwrap();
            v
        };
        let t = mk(&mut store, VerificationMethod::Test);
        let d = mk(&mut store, VerificationMethod::Demonstration);
        let a = audit(&store, "hugo/cb", Some("v0.1")).unwrap();
        assert_eq!(a.not_verified, [ids[0]]);
        store.record_result(t, true, Some("abc"), "").unwrap();
        let a = audit(&store, "hugo/cb", Some("v0.1")).unwrap();
        assert!(a.ready_for_acceptance(), "{a:?}");
        assert_eq!(a.demonstrations, [d]);

        // Une anomalie de sécurité bloque toutes les versions.
        let mut secu = store
            .create_ticket(NewTicket {
                title: format!("{SECURITY_PREFIX} scripts/a.gd : secret écrit en clair"),
                repository: Some("hugo/cb".into()),
                anomaly: true,
                ..Default::default()
            })
            .unwrap();
        store
            .transition(&mut secu, TicketStatus::Planned, "")
            .unwrap();
        let a = audit(&store, "hugo/cb", Some("v0.1")).unwrap();
        assert_eq!(a.open_anomalies, [secu.reference()]);
        // La v0.2 n'est même pas validée.
        assert_eq!(
            audit(&store, "hugo/cb", Some("v0.2"))
                .unwrap()
                .not_baselined,
            [ids[1]]
        );
    }
}
