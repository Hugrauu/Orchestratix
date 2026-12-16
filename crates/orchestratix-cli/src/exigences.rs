//! Commandes du cahier des charges, du plan de vérification, de la matrice
//! de conformité et des documents du projet.

use clap::{Subcommand, ValueEnum};
use orchestratix_core::{
    Conformity, Moscow, Requirement, RequirementId, RequirementStatus, Scenario, VerificationId,
    VerificationMethod,
};
use orchestratix_forgejo::RepoRef;
use orchestratix_store::{NewRequirement, NewVerification, Store};

use crate::Result;

#[derive(Debug, Subcommand)]
pub enum RequirementCommand {
    /// Ajoute une exigence au cahier des charges (à l'état brouillon).
    Ajouter {
        /// Énoncé, de la forme « Le jeu doit… ».
        enonce: String,
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        /// Capacité (partie du logiciel : balle, score, menu…) qui range
        /// l'exigence dans openspec/specs/.
        #[arg(long, default_value = "")]
        capacite: String,
        /// Scénario « nom : QUAND … ALORS … » qui dit comment vérifier
        /// l'exigence (option à répéter pour plusieurs scénarios).
        #[arg(short, long = "scenario")]
        scenarios: Vec<Scenario>,
        /// Priorité MoSCoW.
        #[arg(short, long, value_enum, default_value_t = Importance::Indispensable)]
        priorite: Importance,
        /// Version du logiciel qui doit la satisfaire (par exemple v0.1).
        #[arg(short, long)]
        version: Option<String>,
        /// Origine (réponse du chef d'orchestre, objectif…).
        #[arg(short, long, default_value = "")]
        origine: String,
    },
    /// Liste les exigences.
    Liste {
        /// Dépôt du projet (tous par défaut).
        #[arg(long)]
        depot: Option<String>,
    },
    /// Affiche une exigence, ses vérifications et les tickets qui la servent.
    Voir {
        /// Exigence (EXG-3 ou 3).
        exigence: RequirementId,
    },
    /// Réécrit une exigence : elle repasse en brouillon, à relire et valider.
    Modifier {
        /// Exigence (EXG-3 ou 3).
        exigence: RequirementId,
        /// Nouvel énoncé.
        #[arg(short, long)]
        enonce: Option<String>,
        /// Nouvelle capacité.
        #[arg(long)]
        capacite: Option<String>,
        /// Nouveaux scénarios « nom : QUAND … ALORS … » : ils remplacent tous
        /// les anciens (option à répéter).
        #[arg(short, long = "scenario")]
        scenarios: Vec<Scenario>,
        /// Nouvelle priorité.
        #[arg(short, long, value_enum)]
        priorite: Option<Importance>,
        /// Nouvelle version cible.
        #[arg(short, long)]
        version: Option<String>,
    },
    /// Change l'état d'une exigence (relue, à reprendre, validée, retirée…).
    Etat {
        /// Exigence (EXG-3 ou 3).
        exigence: RequirementId,
        /// Nouvel état.
        #[arg(value_enum)]
        etat: Etat,
        /// Motif ou remarque.
        #[arg(short, long)]
        note: Option<String>,
    },
    /// Le chef d'orchestre valide la référence du cahier des charges : toutes les exigences
    /// relues du dépôt passent à « validée par le chef d'orchestre ».
    Valider {
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum VerificationCommand {
    /// Ajoute une vérification au plan de vérification.
    Ajouter {
        /// Titre court.
        titre: String,
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        /// Méthode : I (inspection), A (analyse), D (démonstration), T (test).
        #[arg(short, long)]
        methode: VerificationMethod,
        /// Exigences couvertes, séparées par des virgules (EXG-1,EXG-4).
        #[arg(short, long, value_delimiter = ',', required = true)]
        exigences: Vec<RequirementId>,
        /// Procédure : étapes à suivre ou fichier de test.
        #[arg(short, long, default_value = "")]
        procedure: String,
        /// Critère de réussite.
        #[arg(short, long, default_value = "")]
        critere: String,
    },
    /// Liste les vérifications et leur dernier résultat.
    Liste {
        /// Dépôt du projet (tous par défaut).
        #[arg(long)]
        depot: Option<String>,
    },
    /// Enregistre le résultat d'une vérification (par exemple une
    /// démonstration jouée par le chef d'orchestre).
    Resultat {
        /// Vérification (TST-2 ou 2).
        verification: VerificationId,
        /// Résultat.
        #[arg(value_enum)]
        resultat: Issue,
        /// Commit vérifié.
        #[arg(long)]
        commit: Option<String>,
        /// Remarque.
        #[arg(short, long, default_value = "")]
        note: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Importance {
    Indispensable,
    Importante,
    Souhaitable,
    Exclue,
}

impl From<Importance> for Moscow {
    fn from(i: Importance) -> Self {
        match i {
            Importance::Indispensable => Moscow::Must,
            Importance::Importante => Moscow::Should,
            Importance::Souhaitable => Moscow::Could,
            Importance::Exclue => Moscow::Wont,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Etat {
    Brouillon,
    Relue,
    AReprendre,
    Validee,
    Retiree,
}

impl From<Etat> for RequirementStatus {
    fn from(e: Etat) -> Self {
        match e {
            Etat::Brouillon => RequirementStatus::Draft,
            Etat::Relue => RequirementStatus::Reviewed,
            Etat::AReprendre => RequirementStatus::Rejected,
            Etat::Validee => RequirementStatus::Baselined,
            Etat::Retiree => RequirementStatus::Withdrawn,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Issue {
    Ok,
    Ko,
}

fn check_repo(depot: &str) -> Result {
    if RepoRef::parse(depot).is_none() {
        return Err(format!("dépôt « {depot} » invalide : attendu proprietaire/nom").into());
    }
    Ok(())
}

fn print_requirement_line(r: &Requirement) {
    println!(
        "{}  {:<17} {:<13} {:<6} {}",
        r.id,
        r.status.label(),
        r.priority.label(),
        r.version.as_deref().unwrap_or("—"),
        r.statement
    );
}

pub fn requirement(store: &mut Store, cmd: RequirementCommand) -> Result {
    match cmd {
        RequirementCommand::Ajouter {
            enonce,
            depot,
            capacite,
            scenarios,
            priorite,
            version,
            origine,
        } => {
            check_repo(&depot)?;
            let r = store.create_requirement(NewRequirement {
                repository: depot,
                statement: enonce,
                capability: capacite,
                scenarios,
                priority: priorite.into(),
                version,
                origin: origine,
            })?;
            println!(
                "Exigence {} ajoutée (brouillon, capacité {}) : {}",
                r.id, r.capability, r.statement
            );
            if r.scenarios.is_empty() {
                println!(
                    "Attention : sans scénario QUAND/ALORS, elle ne sera pas jugée SMART \
(--scenario \"nom : QUAND … ALORS …\")."
                );
            }
        }
        RequirementCommand::Liste { depot } => {
            let reqs = store.requirements(depot.as_deref())?;
            if reqs.is_empty() {
                println!(
                    "Aucune exigence. Exemple : orchestratix exigence ajouter \"Le jeu doit afficher le score\" --capacite score --scenario \"Score visible : QUAND une brique est cassée ALORS le score augmente de 10 en haut de l'écran\" --depot hugo/casse-briques"
                );
            }
            for r in &reqs {
                print_requirement_line(r);
            }
        }
        RequirementCommand::Voir { exigence } => {
            let r = store.requirement(exigence)?;
            println!("{} : {}", r.id, r.statement);
            println!("Capacité : {}", r.capability);
            if r.scenarios.is_empty() {
                println!("Scénarios : —");
            } else {
                println!("Scénarios :");
                for sc in &r.scenarios {
                    println!("  {sc}");
                }
            }
            println!(
                "Priorité : {}   Version : {}   État : {}",
                r.priority,
                r.version.as_deref().unwrap_or("à définir"),
                r.status
            );
            println!("Dépôt : {}", r.repository);
            if !r.origin.is_empty() {
                println!("Origine : {}", r.origin);
            }
            if let Some(n) = &r.review_note {
                println!("Remarque qualité : {n}");
            }
            let latest = store.latest_results(Some(&r.repository))?;
            let verifs: Vec<_> = store
                .verifications(Some(&r.repository))?
                .into_iter()
                .filter(|v| v.requirements.contains(&r.id))
                .collect();
            if verifs.is_empty() {
                println!("\nAucune vérification ne la couvre encore.");
            } else {
                println!("\nVérifications :");
                for v in verifs {
                    let res = match latest.get(&v.id) {
                        Some(x) if x.passed => "OK",
                        Some(_) => "KO",
                        None => "à faire",
                    };
                    println!("  {} ({}) {} : {res}", v.id, v.method.letter(), v.title);
                }
            }
            let tickets: Vec<_> = store
                .tickets()?
                .into_iter()
                .filter(|t| {
                    store
                        .ticket_requirements(t.id)
                        .is_ok_and(|reqs| reqs.contains(&r.id))
                })
                .map(|t| t.reference())
                .collect();
            if !tickets.is_empty() {
                println!("\nTickets : {}", tickets.join(", "));
            }
        }
        RequirementCommand::Modifier {
            exigence,
            enonce,
            capacite,
            scenarios,
            priorite,
            version,
        } => {
            let mut r = store.requirement(exigence)?;
            if let Some(e) = enonce {
                r.statement = e;
            }
            if let Some(c) = capacite {
                r.capability = c;
            }
            if !scenarios.is_empty() {
                r.scenarios = scenarios;
            }
            if let Some(p) = priorite {
                r.priority = p.into();
            }
            if let Some(v) = version {
                r.version = Some(v);
            }
            store.rewrite_requirement(&mut r)?;
            println!("Exigence {} réécrite : à relire puis valider.", r.id);
        }
        RequirementCommand::Etat {
            exigence,
            etat,
            note,
        } => {
            let r = store.set_requirement_status(exigence, etat.into(), note.as_deref())?;
            println!("Exigence {} : {}", r.id, r.status);
        }
        RequirementCommand::Valider { depot } => {
            check_repo(&depot)?;
            let reqs = store.requirements(Some(&depot))?;
            let mut validated = 0;
            for r in reqs
                .iter()
                .filter(|r| r.status == RequirementStatus::Reviewed)
            {
                store.set_requirement_status(r.id, RequirementStatus::Baselined, None)?;
                validated += 1;
            }
            let waiting: Vec<_> = reqs
                .iter()
                .filter(|r| {
                    matches!(
                        r.status,
                        RequirementStatus::Draft | RequirementStatus::Rejected
                    )
                })
                .map(|r| r.id.to_string())
                .collect();
            println!("{validated} exigence(s) validée(s) dans la référence de {depot}.");
            if !waiting.is_empty() {
                println!(
                    "Pas encore relues par la qualité, donc non validées : {}",
                    waiting.join(", ")
                );
            }
        }
    }
    Ok(())
}

pub fn verification(store: &mut Store, cmd: VerificationCommand) -> Result {
    match cmd {
        VerificationCommand::Ajouter {
            titre,
            depot,
            methode,
            exigences,
            procedure,
            critere,
        } => {
            check_repo(&depot)?;
            let v = store.create_verification(NewVerification {
                repository: depot,
                title: titre,
                method: methode,
                procedure,
                success_criterion: critere,
                requirements: exigences,
            })?;
            println!(
                "Vérification {} ({}) ajoutée, couvre {}",
                v.id,
                v.method,
                v.requirements
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        VerificationCommand::Liste { depot } => {
            let verifs = store.verifications(depot.as_deref())?;
            let latest = store.latest_results(depot.as_deref())?;
            if verifs.is_empty() {
                println!("Aucune vérification.");
            }
            for v in verifs {
                let res = match latest.get(&v.id) {
                    Some(x) if x.passed => "OK",
                    Some(_) => "KO",
                    None => "à faire",
                };
                println!(
                    "{}  {}  {:<8} {:<40} {}",
                    v.id,
                    v.method.letter(),
                    res,
                    v.title,
                    v.requirements
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        VerificationCommand::Resultat {
            verification,
            resultat,
            commit,
            note,
        } => {
            let passed = matches!(resultat, Issue::Ok);
            store.record_result(verification, passed, commit.as_deref(), &note)?;
            println!(
                "Résultat de {verification} enregistré : {}",
                if passed { "OK" } else { "KO" }
            );
        }
    }
    Ok(())
}

pub fn matrix(store: &Store, depot: &str) -> Result {
    check_repo(depot)?;
    let rows = store.conformity(depot)?;
    if rows.is_empty() {
        println!("Aucune exigence pour {depot}.");
        return Ok(());
    }
    for row in &rows {
        let verifs = row
            .verifications
            .iter()
            .map(|(id, m, passed)| {
                let res = match passed {
                    Some(true) => "OK",
                    Some(false) => "KO",
                    None => "?",
                };
                format!("{id}({}):{res}", m.letter())
            })
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "{}  {:<13} {}",
            row.requirement,
            row.conformity.label(),
            if verifs.is_empty() { "—" } else { &verifs }
        );
    }
    let ok = rows
        .iter()
        .filter(|r| r.conformity == Conformity::Compliant)
        .count();
    println!("\n{ok}/{} exigence(s) conforme(s).", rows.len());
    Ok(())
}

/// Audit du responsable qualité : ce qui empêche encore la recette.
pub fn audit(store: &Store, depot: &str, version: Option<&str>) -> Result {
    check_repo(depot)?;
    let a = orchestratix_agents::quality::audit(store, depot, version)?;
    let scope = version.map_or_else(|| depot.to_string(), |v| format!("{depot} {v}"));
    let list = |ids: Vec<String>| ids.join(", ");
    let lines: [(&str, Vec<String>); 8] = [
        (
            "Exigences pas encore validées par le chef d'orchestre",
            a.not_baselined.iter().map(ToString::to_string).collect(),
        ),
        (
            "Exigences sans vérification",
            a.not_covered.iter().map(ToString::to_string).collect(),
        ),
        (
            "Vérifications pas encore relues par la qualité",
            a.unreviewed.iter().map(ToString::to_string).collect(),
        ),
        (
            "Exigences non conformes",
            a.non_compliant.iter().map(ToString::to_string).collect(),
        ),
        (
            "Exigences pas encore vérifiées",
            a.not_verified.iter().map(ToString::to_string).collect(),
        ),
        (
            "Anomalies ouvertes",
            a.open_anomalies.iter().map(ToString::to_string).collect(),
        ),
        (
            "Tâches pas terminées",
            a.open_tasks.iter().map(ToString::to_string).collect(),
        ),
        (
            "Démonstrations à jouer à la recette",
            a.demonstrations.iter().map(ToString::to_string).collect(),
        ),
    ];
    println!("Audit qualité de {scope}");
    for (label, ids) in lines {
        if !ids.is_empty() {
            println!("  {label} : {}", list(ids));
        }
    }
    if a.ready_for_acceptance() {
        println!("Prêt pour la recette.");
    } else {
        println!("Pas encore prêt pour la recette.");
    }
    Ok(())
}

/// Recette d'une version : points bloquants et démonstrations à jouer.
pub fn acceptance(store: &Store, depot: &str, version: &str) -> Result {
    use orchestratix_agents::release;
    check_repo(depot)?;
    let a = release::acceptance(store, depot, version)?;
    if let Some(r) = &a.release {
        println!(
            "Version {version} déjà livrée le {} : {}",
            r.released_at, r.url
        );
        return Ok(());
    }
    if !a.audit.ready_for_acceptance() {
        println!(
            "Version {version} pas encore prête : {}.",
            release::blockers(&a.audit)
        );
        println!("L'équipe continue (orchestratix equipe) ; détail avec orchestratix audit.");
        return Ok(());
    }
    let latest = store.latest_results(Some(depot))?;
    if a.demonstrations.is_empty() {
        println!("Version {version} prête : aucune démonstration à jouer.");
    } else {
        println!("Recette de {version} : démonstrations à jouer vous-même.");
        for v in &a.demonstrations {
            let state = match latest.get(&v.id).map(|r| r.passed) {
                Some(true) => "réussie",
                Some(false) => "échouée",
                None => "à jouer",
            };
            println!(
                "\n  {} {} [{state}]\n    Procédure : {}\n    Réussite si : {}",
                v.id, v.title, v.procedure, v.success_criterion
            );
        }
        println!(
            "\nNotez chaque résultat : orchestratix verification resultat TST-… ok (ou ko --note \"ce qui ne va pas\")."
        );
        println!(
            "Un échec : ouvrez une anomalie (orchestratix ticket creer --anomalie --exigences EXG-…) pour l'équipe."
        );
    }
    if a.audit.demonstrations.is_empty() {
        println!("Pour livrer : orchestratix livrer --depot {depot} --version {version}");
    }
    Ok(())
}
