//! Exigences, vérifications et matrice de conformité.
//!
//! Le chef de projet tient le cahier des charges (exigences EXG-…), le chef
//! testeur le plan de vérification (vérifications TST-…, chacune avec une
//! méthode I/A/D/T et les exigences qu'elle couvre), et Orchestratix calcule
//! sans modèle la matrice de conformité à partir des derniers résultats.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

/// Identifiant d'une exigence, affiché `EXG-001`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequirementId(pub u64);

impl fmt::Display for RequirementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EXG-{:03}", self.0)
    }
}

impl FromStr for RequirementId {
    type Err = String;

    /// Accepte `EXG-12`, `exg-012` ou `12`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_prefixed(s, "EXG").map(Self)
    }
}

/// Identifiant d'une vérification, affiché `TST-001`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VerificationId(pub u64);

impl fmt::Display for VerificationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TST-{:03}", self.0)
    }
}

impl FromStr for VerificationId {
    type Err = String;

    /// Accepte `TST-4`, `tst-004` ou `4`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_prefixed(s, "TST").map(Self)
    }
}

fn parse_prefixed(s: &str, prefix: &str) -> Result<u64, String> {
    let s = s.trim();
    let digits = match s.get(..prefix.len()) {
        Some(p) if p.eq_ignore_ascii_case(prefix) => s[prefix.len()..].trim_start_matches('-'),
        _ => s,
    };
    match digits.parse::<u64>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("« {s} » n'est pas un identifiant {prefix}-…")),
    }
}

/// Priorité d'une exigence (méthode MoSCoW).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Moscow {
    /// Hors de cette version.
    Wont,
    /// Souhaitable si le temps le permet.
    Could,
    /// Importante mais pas bloquante.
    Should,
    /// Indispensable.
    #[default]
    Must,
}

impl Moscow {
    /// Toutes les priorités, de la plus haute à la plus basse.
    pub const ALL: [Moscow; 4] = [Moscow::Must, Moscow::Should, Moscow::Could, Moscow::Wont];

    /// Code stable (base, documents).
    pub fn code(self) -> &'static str {
        match self {
            Moscow::Must => "must",
            Moscow::Should => "should",
            Moscow::Could => "could",
            Moscow::Wont => "wont",
        }
    }

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            Moscow::Must => "indispensable",
            Moscow::Should => "importante",
            Moscow::Could => "souhaitable",
            Moscow::Wont => "pas dans cette version",
        }
    }

    /// Relit un code écrit par [`Moscow::code`].
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.code() == code)
    }
}

impl fmt::Display for Moscow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// État d'une exigence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RequirementStatus {
    /// Écrite par le chef de projet, pas encore relue.
    #[default]
    Draft,
    /// Jugée SMART par le responsable qualité.
    Reviewed,
    /// Validée par le chef d'orchestre : fait partie de la référence du cahier des charges.
    Baselined,
    /// Refusée par le responsable qualité : à réécrire (voir la note).
    Rejected,
    /// Retirée du besoin.
    Withdrawn,
}

impl RequirementStatus {
    /// Tous les états.
    pub const ALL: [RequirementStatus; 5] = [
        RequirementStatus::Draft,
        RequirementStatus::Reviewed,
        RequirementStatus::Baselined,
        RequirementStatus::Rejected,
        RequirementStatus::Withdrawn,
    ];

    /// Code stable (base).
    pub fn code(self) -> &'static str {
        match self {
            RequirementStatus::Draft => "draft",
            RequirementStatus::Reviewed => "reviewed",
            RequirementStatus::Baselined => "baselined",
            RequirementStatus::Rejected => "rejected",
            RequirementStatus::Withdrawn => "withdrawn",
        }
    }

    /// Relit un code écrit par [`RequirementStatus::code`].
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.code() == code)
    }

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            RequirementStatus::Draft => "brouillon",
            RequirementStatus::Reviewed => "relue (SMART)",
            RequirementStatus::Baselined => "validée par le chef d'orchestre",
            RequirementStatus::Rejected => "à reprendre",
            RequirementStatus::Withdrawn => "retirée",
        }
    }

    /// Indique si le passage de `self` à `next` est autorisé.
    ///
    /// Toute réécriture repasse par « brouillon », pour être relue puis
    /// validée de nouveau ; « retirée » est définitif.
    pub fn can_transition_to(self, next: RequirementStatus) -> bool {
        use RequirementStatus::*;
        match (self, next) {
            (Withdrawn, _) => false,
            (_, Withdrawn) => true,
            (Draft, Reviewed | Rejected) => true,
            (Reviewed, Baselined | Rejected | Draft) => true,
            (Rejected, Draft) => true,
            (Baselined, Draft) => true,
            _ => false,
        }
    }
}

impl fmt::Display for RequirementStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Une exigence du cahier des charges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// Identifiant.
    pub id: RequirementId,
    /// Dépôt du projet concerné (`proprietaire/nom`).
    pub repository: String,
    /// Énoncé, de la forme « Le jeu doit… ».
    pub statement: String,
    /// Critère mesurable qui permet de dire si l'exigence est respectée.
    pub criterion: String,
    /// Priorité MoSCoW.
    pub priority: Moscow,
    /// Version du logiciel qui doit la satisfaire (par exemple `v0.1`).
    pub version: Option<String>,
    /// D'où vient l'exigence (réponse du chef d'orchestre, objectif…).
    pub origin: String,
    /// État.
    pub status: RequirementStatus,
    /// Dernier motif de refus du responsable qualité, ou remarque de validation.
    pub review_note: Option<String>,
}

/// Méthode de vérification d'une exigence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VerificationMethod {
    /// Inspection : lecture du code ou d'un fichier selon une liste de points.
    Inspection,
    /// Analyse : mesure outillée (qualimétrie, complexité, calcul).
    Analysis,
    /// Démonstration : scénario joué par le chef d'orchestre, résultat observé.
    Demonstration,
    /// Test : test automatique (GUT) exécuté par la CI.
    Test,
}

impl VerificationMethod {
    /// Toutes les méthodes, dans l'ordre I, A, D, T.
    pub const ALL: [VerificationMethod; 4] = [
        VerificationMethod::Inspection,
        VerificationMethod::Analysis,
        VerificationMethod::Demonstration,
        VerificationMethod::Test,
    ];

    /// Lettre de la méthode (I, A, D ou T).
    pub fn letter(self) -> char {
        match self {
            VerificationMethod::Inspection => 'I',
            VerificationMethod::Analysis => 'A',
            VerificationMethod::Demonstration => 'D',
            VerificationMethod::Test => 'T',
        }
    }

    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            VerificationMethod::Inspection => "inspection",
            VerificationMethod::Analysis => "analyse",
            VerificationMethod::Demonstration => "démonstration",
            VerificationMethod::Test => "test",
        }
    }
}

impl FromStr for VerificationMethod {
    type Err = String;

    /// Accepte la lettre ou le nom (`T`, `test`, `démonstration`…).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let low = s.trim().to_lowercase();
        Self::ALL
            .into_iter()
            .find(|m| {
                low == m.letter().to_ascii_lowercase().to_string()
                    || low == m.label()
                    || (m == &VerificationMethod::Demonstration && low == "demonstration")
            })
            .ok_or_else(|| format!("méthode « {s} » inconnue : I, A, D ou T"))
    }
}

impl fmt::Display for VerificationMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Une vérification du plan de vérification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// Identifiant.
    pub id: VerificationId,
    /// Dépôt du projet concerné.
    pub repository: String,
    /// Titre court.
    pub title: String,
    /// Méthode.
    pub method: VerificationMethod,
    /// Procédure : étapes à suivre ou test à lancer.
    pub procedure: String,
    /// Critère de réussite.
    pub success_criterion: String,
    /// Exigences couvertes (au moins une).
    pub requirements: Vec<RequirementId>,
    /// Avis du responsable qualité : `None` tant qu'il n'a pas relu,
    /// `Some(false)` si la vérification ne prouve pas ses exigences (elle est
    /// alors écartée du plan et de la matrice).
    pub approved: Option<bool>,
    /// Motif de l'avis du responsable qualité.
    pub review_note: Option<String>,
}

impl Verification {
    /// Vrai si la vérification compte (pas écartée par la qualité).
    pub fn is_active(&self) -> bool {
        self.approved != Some(false)
    }
}

/// Résultat d'une exécution de vérification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationResult {
    /// Vérification exécutée.
    pub verification: VerificationId,
    /// Réussie ou non.
    pub passed: bool,
    /// Commit vérifié, s'il est connu.
    pub commit: Option<String>,
    /// Explication (log résumé, remarque du chef d'orchestre…).
    pub note: String,
    /// Date (UTC, ISO 8601).
    pub at: String,
}

/// Verdict de conformité d'une exigence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Conformity {
    /// Toutes ses vérifications ont réussi à leur dernière exécution.
    Compliant,
    /// Au moins une vérification a échoué à sa dernière exécution.
    NonCompliant,
    /// Couverte, mais au moins une vérification n'a jamais été exécutée.
    NotVerified,
    /// Aucune vérification ne la couvre.
    NotCovered,
}

impl Conformity {
    /// Libellé en français.
    pub fn label(self) -> &'static str {
        match self {
            Conformity::Compliant => "conforme",
            Conformity::NonCompliant => "non conforme",
            Conformity::NotVerified => "non vérifiée",
            Conformity::NotCovered => "non couverte",
        }
    }
}

impl fmt::Display for Conformity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Ligne de la matrice de conformité.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformityRow {
    /// Exigence.
    pub requirement: RequirementId,
    /// Vérifications qui la couvrent, avec leur méthode et leur dernier
    /// résultat (`None` : jamais exécutée).
    pub verifications: Vec<(VerificationId, VerificationMethod, Option<bool>)>,
    /// Verdict.
    pub conformity: Conformity,
}

/// Calcule la matrice de conformité : une ligne par exigence non retirée.
///
/// `latest` donne le dernier résultat connu de chaque vérification.
pub fn conformity_matrix(
    requirements: &[Requirement],
    verifications: &[Verification],
    latest: &HashMap<VerificationId, VerificationResult>,
) -> Vec<ConformityRow> {
    requirements
        .iter()
        .filter(|r| r.status != RequirementStatus::Withdrawn)
        .map(|r| {
            let covering: Vec<_> = verifications
                .iter()
                .filter(|v| v.is_active() && v.requirements.contains(&r.id))
                .map(|v| (v.id, v.method, latest.get(&v.id).map(|res| res.passed)))
                .collect();
            let conformity = if covering.is_empty() {
                Conformity::NotCovered
            } else if covering.iter().any(|(_, _, p)| *p == Some(false)) {
                Conformity::NonCompliant
            } else if covering.iter().any(|(_, _, p)| p.is_none()) {
                Conformity::NotVerified
            } else {
                Conformity::Compliant
            };
            ConformityRow {
                requirement: r.id,
                verifications: covering,
                conformity,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: u64) -> Requirement {
        Requirement {
            id: RequirementId(id),
            repository: "hugo/casse-briques".into(),
            statement: format!("Le jeu doit faire la chose {id}"),
            criterion: "mesurable".into(),
            priority: Moscow::Must,
            version: Some("v0.1".into()),
            origin: String::new(),
            status: RequirementStatus::Baselined,
            review_note: None,
        }
    }

    fn verif(id: u64, method: VerificationMethod, reqs: &[u64]) -> Verification {
        Verification {
            id: VerificationId(id),
            repository: "hugo/casse-briques".into(),
            title: format!("Vérif {id}"),
            method,
            procedure: String::new(),
            success_criterion: String::new(),
            requirements: reqs.iter().map(|&r| RequirementId(r)).collect(),
            approved: None,
            review_note: None,
        }
    }

    fn result(id: u64, passed: bool) -> (VerificationId, VerificationResult) {
        (
            VerificationId(id),
            VerificationResult {
                verification: VerificationId(id),
                passed,
                commit: None,
                note: String::new(),
                at: String::new(),
            },
        )
    }

    #[test]
    fn ids_display_and_parse() {
        assert_eq!(RequirementId(7).to_string(), "EXG-007");
        assert_eq!(VerificationId(1234).to_string(), "TST-1234");
        assert_eq!("EXG-012".parse::<RequirementId>(), Ok(RequirementId(12)));
        assert_eq!("exg12".parse::<RequirementId>(), Ok(RequirementId(12)));
        assert_eq!(" 3 ".parse::<VerificationId>(), Ok(VerificationId(3)));
        assert!("TST-1".parse::<RequirementId>().is_err());
        assert!("EXG-0".parse::<RequirementId>().is_err());
    }

    #[test]
    fn methods_parse() {
        assert_eq!("T".parse(), Ok(VerificationMethod::Test));
        assert_eq!("i".parse(), Ok(VerificationMethod::Inspection));
        assert_eq!("analyse".parse(), Ok(VerificationMethod::Analysis));
        assert_eq!(
            "demonstration".parse(),
            Ok(VerificationMethod::Demonstration)
        );
        assert_eq!(
            "Démonstration".parse(),
            Ok(VerificationMethod::Demonstration)
        );
        assert!("X".parse::<VerificationMethod>().is_err());
    }

    #[test]
    fn rewriting_goes_back_to_draft() {
        use RequirementStatus::*;
        assert!(Draft.can_transition_to(Reviewed));
        assert!(Reviewed.can_transition_to(Baselined));
        assert!(!Draft.can_transition_to(Baselined));
        assert!(!Rejected.can_transition_to(Reviewed));
        assert!(Baselined.can_transition_to(Draft));
        for s in RequirementStatus::ALL {
            assert!(!Withdrawn.can_transition_to(s));
        }
    }

    #[test]
    fn matrix_verdicts() {
        use VerificationMethod::*;
        let mut withdrawn = req(5);
        withdrawn.status = RequirementStatus::Withdrawn;
        let reqs = [req(1), req(2), req(3), req(4), withdrawn];
        let mut rejected = verif(4, Test, &[4]);
        rejected.approved = Some(false);
        // TST-1 couvre EXG-1 et EXG-2 ; TST-2 couvre EXG-2 ; TST-3 couvre EXG-3.
        let verifs = [
            verif(1, Test, &[1, 2]),
            verif(2, Demonstration, &[2]),
            verif(3, Analysis, &[3]),
            rejected,
        ];
        let latest: HashMap<_, _> = [result(1, true), result(3, false)].into_iter().collect();
        let m = conformity_matrix(&reqs, &verifs, &latest);
        let verdicts: Vec<_> = m.iter().map(|r| (r.requirement.0, r.conformity)).collect();
        assert_eq!(
            verdicts,
            [
                (1, Conformity::Compliant),
                (2, Conformity::NotVerified),
                (3, Conformity::NonCompliant),
                (4, Conformity::NotCovered),
            ]
        );
        assert_eq!(
            m[1].verifications,
            [
                (VerificationId(1), Test, Some(true)),
                (VerificationId(2), Demonstration, None)
            ]
        );
    }
}
