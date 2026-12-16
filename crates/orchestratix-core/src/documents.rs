//! Documents de vérification du projet, écrits en Markdown dans `docs/` du
//! dépôt. Les exigences elles-mêmes sont au format OpenSpec
//! ([`crate::openspec`]).
//!
//! Ils sont régénérés depuis la base à chaque publication : l'historique git
//! du dépôt sert de gestion de configuration.

use std::collections::HashMap;

use crate::requirement::{
    Conformity, ConformityRow, RequirementId, Verification, VerificationId, VerificationResult,
};

/// Ancien cahier des charges en tableau, remplacé par `openspec/` : il est
/// supprimé du dépôt à la prochaine publication.
pub const LEGACY_REQUIREMENTS_PATH: &str = "docs/cahier-des-charges.md";
/// Chemin du plan de vérification.
pub const VERIFICATION_PLAN_PATH: &str = "docs/plan-de-verification.md";
/// Chemin de la matrice de conformité.
pub const MATRIX_PATH: &str = "docs/matrice-de-conformite.md";

const GENERATED: &str =
    "_Document tenu par Orchestratix : ne pas le modifier à la main, il serait écrasé._";

/// Texte sur une seule ligne, sans casser un tableau Markdown.
fn cell(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.is_empty() {
        "—".into()
    } else {
        one_line.replace('|', "\\|")
    }
}

fn list<T: std::fmt::Display>(ids: &[T]) -> String {
    if ids.is_empty() {
        return "—".into();
    }
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Plan de vérification : une ligne par vérification.
pub fn verification_plan_document(repository: &str, verifications: &[Verification]) -> String {
    let mut out = format!(
        "# Plan de vérification – {repository}\n\n{GENERATED}\n\n\
Méthodes : **I** inspection, **A** analyse, **D** démonstration (jouée par le chef d'orchestre), **T** test automatique.\n"
    );
    if !verifications.iter().any(Verification::is_active) {
        out.push_str("\nAucune vérification pour l'instant.\n");
        return out;
    }
    out.push_str(
        "\n| Vérification | Méthode | Titre | Exigences couvertes | Procédure | Critère de réussite |\n\
|---|---|---|---|---|---|\n",
    );
    for v in verifications.iter().filter(|v| v.is_active()) {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            v.id,
            v.method.letter(),
            cell(&v.title),
            list(&v.requirements),
            cell(&v.procedure),
            cell(&v.success_criterion)
        ));
    }
    out
}

/// Matrice de conformité : une ligne par exigence, avec son verdict.
pub fn matrix_document(
    repository: &str,
    rows: &[ConformityRow],
    latest: &HashMap<VerificationId, VerificationResult>,
) -> String {
    let mut out = format!("# Matrice de conformité – {repository}\n\n{GENERATED}\n\n");
    let count = |c: Conformity| rows.iter().filter(|r| r.conformity == c).count();
    out.push_str(&format!(
        "{} exigence(s) : {} conforme(s), {} non conforme(s), {} non vérifiée(s), {} non couverte(s).\n",
        rows.len(),
        count(Conformity::Compliant),
        count(Conformity::NonCompliant),
        count(Conformity::NotVerified),
        count(Conformity::NotCovered),
    ));
    if rows.is_empty() {
        return out;
    }
    out.push_str("\n| Exigence | Vérifications (méthode : résultat) | Verdict |\n|---|---|---|\n");
    for row in rows {
        let verifs = if row.verifications.is_empty() {
            "—".to_string()
        } else {
            row.verifications
                .iter()
                .map(|(id, method, passed)| {
                    let res = match passed {
                        Some(true) => "OK",
                        Some(false) => "KO",
                        None => "à faire",
                    };
                    let commit = latest
                        .get(id)
                        .and_then(|r| r.commit.as_deref())
                        .map(|c| format!(" @{}", &c[..c.len().min(8)]))
                        .unwrap_or_default();
                    format!("{id} ({}) : {res}{commit}", method.letter())
                })
                .collect::<Vec<_>>()
                .join("<br>")
        };
        out.push_str(&format!(
            "| {} | {verifs} | {} |\n",
            row.requirement, row.conformity
        ));
    }
    out
}

/// Exigences citées dans un texte (`EXG-12`, `EXG-012`), sans doublon, triées.
pub fn requirement_refs(text: &str) -> Vec<RequirementId> {
    let mut ids: Vec<RequirementId> = text
        .match_indices("EXG-")
        .filter_map(|(i, _)| {
            let digits: String = text[i + 4..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse().ok().filter(|n| *n > 0).map(RequirementId)
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requirement::{
        Moscow, Requirement, RequirementStatus, VerificationMethod, conformity_matrix,
    };

    fn req(id: u64, version: Option<&str>, status: RequirementStatus) -> Requirement {
        Requirement {
            id: RequirementId(id),
            repository: "hugo/cb".into(),
            statement: format!("Le jeu doit | faire\n{id}"),
            capability: "jeu".into(),
            scenarios: Vec::new(),
            priority: Moscow::Must,
            version: version.map(Into::into),
            origin: if id == 1 {
                "Réponse du chef d'orchestre".into()
            } else {
                String::new()
            },
            status,
            review_note: None,
        }
    }

    #[test]
    fn plan_and_matrix() {
        let reqs = [
            req(1, None, RequirementStatus::Baselined),
            req(2, None, RequirementStatus::Baselined),
        ];
        let verifs = [Verification {
            id: VerificationId(1),
            repository: "hugo/cb".into(),
            title: "Rebond".into(),
            method: VerificationMethod::Test,
            procedure: "test/test_balle.gd".into(),
            success_criterion: "vert".into(),
            requirements: vec![RequirementId(1)],
            approved: Some(true),
            review_note: None,
        }];
        let plan = verification_plan_document("hugo/cb", &verifs);
        assert!(plan.contains("| TST-001 | T | Rebond | EXG-001 | test/test_balle.gd | vert |"));

        let latest: HashMap<_, _> = [(
            VerificationId(1),
            VerificationResult {
                verification: VerificationId(1),
                passed: true,
                commit: Some("0123456789abcdef".into()),
                note: String::new(),
                at: String::new(),
            },
        )]
        .into_iter()
        .collect();
        let rows = conformity_matrix(&reqs, &verifs, &latest);
        let doc = matrix_document("hugo/cb", &rows, &latest);
        assert!(doc.contains("2 exigence(s) : 1 conforme(s), 0 non conforme(s), 0 non vérifiée(s), 1 non couverte(s)."));
        assert!(doc.contains("| EXG-001 | TST-001 (T) : OK @01234567 | conforme |"));
        assert!(doc.contains("| EXG-002 | — | non couverte |"));
    }

    #[test]
    fn finds_requirement_references() {
        assert_eq!(
            requirement_refs("Couvre EXG-012 et EXG-3, encore EXG-12. EXG-x EXG-0"),
            [RequirementId(3), RequirementId(12)]
        );
    }
}
