//! Exigences du projet au format OpenSpec, dans `openspec/` du dépôt.
//!
//! Le format suit celui d'OpenSpec (Fission AI) pour qu'on puisse relire un
//! projet avec ses outils, sans en dépendre :
//!
//! - `openspec/specs/<capacité>/spec.md` : les exigences **livrées**, source
//!   de vérité du comportement du logiciel. Elles ne changent qu'à la
//!   livraison d'une version (archivage).
//! - `openspec/changes/<version>/` : le changement en cours pour une version
//!   pas encore livrée : `proposal.md` (intention et périmètre, tirés des
//!   tickets globaux), `tasks.md` (découpage du responsable dev) et
//!   `specs/<capacité>/spec.md`, les deltas (`ADDED`, `MODIFIED`,
//!   `REMOVED`) par rapport aux exigences livrées.
//! - `openspec/changes/a-planifier/` : exigences pas encore rangées dans une
//!   version (pendant le cadrage) ou modifiées après leur livraison.
//! - `openspec/changes/archive/<date>-<version>/` : changements livrés.
//!
//! Tout est calculé sans modèle depuis la base ; les deltas comparent la base
//! aux specs livrées lues dans le dépôt. Les mots-clés de structure restent en
//! anglais (`### Requirement:`, `#### Scenario:`, `WHEN`, `THEN`) comme dans
//! OpenSpec, le contenu est en français.

use std::collections::BTreeMap;

use crate::requirement::{Moscow, Requirement, RequirementStatus};
use crate::ticket::{Ticket, TicketStatus};

/// Dossier racine.
pub const ROOT: &str = "openspec";
/// Dossier des specs livrées.
pub const SPECS_DIR: &str = "openspec/specs";
/// Dossier des changements.
pub const CHANGES_DIR: &str = "openspec/changes";
/// Dossier des changements livrés.
pub const ARCHIVE_DIR: &str = "openspec/changes/archive";
/// Configuration lue par la CLI OpenSpec.
pub const CONFIG_PATH: &str = "openspec/config.yaml";
/// Changement des exigences sans version à venir.
pub const UNPLANNED: &str = "a-planifier";

const GENERATED: &str =
    "_Document tenu par Orchestratix : ne pas le modifier à la main, il serait écrasé._";

/// Chemin de la spec livrée d'une capacité.
pub fn spec_path(capability: &str) -> String {
    format!("{SPECS_DIR}/{capability}/spec.md")
}

/// Dossier d'un changement en cours.
pub fn change_dir(change: &str) -> String {
    format!("{CHANGES_DIR}/{change}")
}

/// Capacité d'un chemin de spec livrée (`openspec/specs/balle/spec.md` →
/// `balle`).
pub fn spec_capability(path: &str) -> Option<&str> {
    let cap = path
        .strip_prefix(SPECS_DIR)?
        .strip_prefix('/')?
        .strip_suffix("/spec.md")?;
    (!cap.is_empty() && !cap.contains('/')).then_some(cap)
}

/// Clé de tri d'une version (`v0.10` après `v0.9`).
pub fn version_key(version: &str) -> Vec<u64> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|n| n.parse().unwrap_or(0))
        .collect()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Corps d'une exigence dans une spec, sous son titre
/// `### Requirement: EXG-001` : énoncé, priorité et scénarios.
///
/// La version et l'état n'y figurent pas : ils changent sans changer le
/// comportement attendu.
pub fn requirement_block(r: &Requirement) -> String {
    let mut out = format!(
        "{}\n\nPriorité : {}.",
        one_line(&r.statement),
        r.priority.label()
    );
    for s in &r.scenarios {
        out.push_str(&format!(
            "\n\n#### Scenario: {}\n- **WHEN** {}\n- **THEN** {}",
            one_line(&s.name),
            one_line(&s.when),
            one_line(&s.then)
        ));
    }
    out
}

/// Exigences d'une spec : nom (`EXG-001`) → corps.
pub type SpecRequirements = BTreeMap<String, String>;

/// Specs livrées : capacité → exigences.
pub type Specs = BTreeMap<String, SpecRequirements>;

/// Relit les exigences d'une spec écrite par [`render_spec`] (ou à la main,
/// dans le même format).
pub fn parse_spec(text: &str) -> SpecRequirements {
    let mut out = SpecRequirements::new();
    let mut current: Option<(String, Vec<&str>)> = None;
    let mut flush = |current: &mut Option<(String, Vec<&str>)>| {
        if let Some((name, lines)) = current.take() {
            out.insert(name, lines.join("\n").trim().to_string());
        }
    };
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("### Requirement:") {
            flush(&mut current);
            current = Some((name.trim().to_string(), Vec::new()));
        } else if line.starts_with("## ") || line.starts_with("### ") || line.starts_with("# ") {
            flush(&mut current);
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    flush(&mut current);
    out
}

fn requirement_section(name: &str, block: &str) -> String {
    format!("### Requirement: {name}\n{block}\n\n")
}

/// Spec livrée d'une capacité.
pub fn render_spec(repository: &str, capability: &str, requirements: &SpecRequirements) -> String {
    let mut out = format!(
        "# Spécification : {capability}\n\n{GENERATED}\n\n## Purpose\n\n\
Comportement livré de la capacité « {capability} » du projet {repository}.\n\n## Requirements\n\n"
    );
    for (name, block) in requirements {
        out.push_str(&requirement_section(name, block));
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

/// Retrait d'une exigence livrée, avec son motif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// Nom de l'exigence (`EXG-002`).
    pub name: String,
    /// Motif du retrait.
    pub reason: String,
}

/// Delta d'une capacité dans un changement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delta {
    /// Exigences ajoutées : nom → corps.
    pub added: SpecRequirements,
    /// Exigences modifiées : nom → nouveau corps.
    pub modified: SpecRequirements,
    /// Exigences retirées.
    pub removed: Vec<Removal>,
}

impl Delta {
    /// Vrai si le delta ne change rien.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.removed.is_empty()
    }
}

/// Deltas d'un changement : capacité → delta.
pub type ChangeDeltas = BTreeMap<String, Delta>;

/// Nom du changement d'une exigence : sa version si elle n'est pas encore
/// livrée, sinon [`UNPLANNED`].
pub fn change_of(r: &Requirement, released: &[String]) -> String {
    match &r.version {
        Some(v) if !released.contains(v) => v.clone(),
        _ => UNPLANNED.into(),
    }
}

/// Vrai si l'exigence fait partie du besoin à livrer (ni retirée, ni « won't »).
pub fn is_in_scope(r: &Requirement) -> bool {
    r.status != RequirementStatus::Withdrawn && r.priority != Moscow::Wont
}

/// Deltas de chaque changement en cours : nom du changement → capacité →
/// delta, en comparant la base aux specs livrées.
///
/// Une exigence retirée (ou passée en « won't ») qui était livrée est
/// retirée par la prochaine version à livrer.
pub fn deltas(
    requirements: &[Requirement],
    specs: &Specs,
    released: &[String],
) -> BTreeMap<String, ChangeDeltas> {
    let delivered: BTreeMap<&str, (&str, &str)> = specs
        .iter()
        .flat_map(|(cap, reqs)| {
            reqs.iter()
                .map(move |(name, block)| (name.as_str(), (cap.as_str(), block.as_str())))
        })
        .collect();
    let next = requirements
        .iter()
        .filter(|r| is_in_scope(r))
        .filter_map(|r| r.version.as_deref())
        .filter(|v| !released.iter().any(|r| r == v))
        .min_by_key(|v| version_key(v))
        .unwrap_or(UNPLANNED)
        .to_string();

    let mut out: BTreeMap<String, ChangeDeltas> = BTreeMap::new();
    fn slot<'a>(
        out: &'a mut BTreeMap<String, ChangeDeltas>,
        change: &str,
        cap: &str,
    ) -> &'a mut Delta {
        out.entry(change.to_string())
            .or_default()
            .entry(cap.to_string())
            .or_default()
    }
    for r in requirements {
        let name = r.id.to_string();
        let old = delivered.get(name.as_str());
        if !is_in_scope(r) {
            if let Some((cap, _)) = old {
                let reason = if r.status == RequirementStatus::Withdrawn {
                    match &r.review_note {
                        Some(note) => format!("retirée du besoin ({})", one_line(note)),
                        None => "retirée du besoin".into(),
                    }
                } else {
                    "reportée : pas dans cette version".into()
                };
                slot(&mut out, &next, cap)
                    .removed
                    .push(Removal { name, reason });
            }
            continue;
        }
        let change = change_of(r, released);
        let block = requirement_block(r);
        match old {
            None => {
                slot(&mut out, &change, &r.capability)
                    .added
                    .insert(name, block);
            }
            Some((cap, old)) if *cap == r.capability => {
                if old.trim() != block {
                    slot(&mut out, &change, cap).modified.insert(name, block);
                }
            }
            Some((cap, _)) => {
                slot(&mut out, &change, cap).removed.push(Removal {
                    name: name.clone(),
                    reason: format!("déplacée vers la capacité « {} »", r.capability),
                });
                slot(&mut out, &change, &r.capability)
                    .added
                    .insert(name, block);
            }
        }
    }
    out
}

/// Applique les deltas d'un changement aux specs livrées (archivage). Une
/// capacité qui n'a plus d'exigence disparaît.
pub fn apply(specs: &mut Specs, change: &ChangeDeltas) {
    for (cap, delta) in change {
        for removal in &delta.removed {
            if let Some(reqs) = specs.get_mut(cap) {
                reqs.remove(&removal.name);
            }
        }
    }
    for (cap, delta) in change {
        let reqs = specs.entry(cap.clone()).or_default();
        for (name, block) in delta.added.iter().chain(&delta.modified) {
            reqs.insert(name.clone(), block.clone());
        }
    }
    specs.retain(|_, reqs| !reqs.is_empty());
}

/// Delta d'une capacité, dans `changes/<changement>/specs/<capacité>/spec.md`.
pub fn render_delta(change: &str, capability: &str, delta: &Delta) -> String {
    let mut out = format!("# Delta pour {capability} ({change})\n\n{GENERATED}\n\n");
    if !delta.added.is_empty() {
        out.push_str("## ADDED Requirements\n\n");
        for (name, block) in &delta.added {
            out.push_str(&requirement_section(name, block));
        }
    }
    if !delta.modified.is_empty() {
        out.push_str("## MODIFIED Requirements\n\n");
        for (name, block) in &delta.modified {
            out.push_str(&requirement_section(name, block));
        }
    }
    if !delta.removed.is_empty() {
        out.push_str("## REMOVED Requirements\n\n");
        for r in &delta.removed {
            out.push_str(&format!(
                "### Requirement: {}\n**Reason**: {}\n\n",
                r.name, r.reason
            ));
        }
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

fn cell(text: &str) -> String {
    let line = one_line(text);
    if line.is_empty() {
        "—".into()
    } else {
        line.replace('|', "\\|")
    }
}

/// Proposition d'un changement : intention (tickets globaux de la version),
/// périmètre (exigences et leur état) et approche.
pub fn render_proposal(
    repository: &str,
    change: &str,
    globals: &[Ticket],
    requirements: &[&Requirement],
    architecture: &str,
) -> String {
    let mut out = format!("# Proposition : {change}\n\n{GENERATED}\n\n## Intention\n\n");
    if change == UNPLANNED {
        out.push_str(&format!(
            "Exigences du projet {repository} pas encore rangées dans une version à livrer : \
cahier des charges en cours de cadrage, ou exigences modifiées après leur livraison.\n"
        ));
    } else if globals.is_empty() {
        out.push_str(&format!(
            "Version {change} du projet {repository}. Le chef de projet n'a pas encore écrit \
ses tickets globaux.\n"
        ));
    } else {
        for g in globals {
            out.push_str(&format!("### {} {}\n\n", g.reference(), g.title));
            if !g.description.trim().is_empty() {
                out.push_str(&format!("{}\n\n", g.description.trim()));
            }
        }
        out.truncate(out.trim_end().len());
        out.push('\n');
    }

    let (scope, out_of_scope): (Vec<&Requirement>, Vec<&Requirement>) =
        requirements.iter().partition(|r| is_in_scope(r));
    out.push_str("\n## Périmètre\n\n");
    if scope.is_empty() {
        out.push_str("Aucune exigence.\n");
    } else {
        let baselined = scope
            .iter()
            .filter(|r| r.status == RequirementStatus::Baselined)
            .count();
        out.push_str(&format!(
            "{} exigence(s), dont {baselined} validée(s) par le chef d'orchestre. Les deltas \
sont dans `specs/`.\n\n| Exigence | Capacité | Énoncé | Priorité | État |\n|---|---|---|---|---|\n",
            scope.len()
        ));
        for r in &scope {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                r.id,
                r.capability,
                cell(&r.statement),
                r.priority,
                r.status
            ));
        }
    }
    let wont: Vec<_> = out_of_scope
        .iter()
        .filter(|r| r.status != RequirementStatus::Withdrawn)
        .collect();
    if !wont.is_empty() {
        out.push_str("\nHors périmètre (pas dans cette version) :\n\n");
        for r in wont {
            out.push_str(&format!("- {} {}\n", r.id, one_line(&r.statement)));
        }
    }
    let notes: Vec<_> = requirements
        .iter()
        .filter(|r| !r.origin.trim().is_empty() || r.review_note.is_some())
        .collect();
    if !notes.is_empty() {
        out.push_str("\n### Origine et remarques\n\n");
        for r in notes {
            out.push_str(&format!("- **{}**", r.id));
            if !r.origin.trim().is_empty() {
                out.push_str(&format!(" — origine : {}", one_line(&r.origin)));
            }
            if let Some(note) = &r.review_note {
                out.push_str(&format!(" — remarque : {}", one_line(note)));
            }
            out.push('\n');
        }
    }
    out.push_str(&format!(
        "\n## Approche\n\nConception dans le dossier d'architecture `{architecture}`, validé par \
le chef d'orchestre avant le découpage. Chaque scénario devient un test écrit avant le code \
(TDD) ; le plan de vérification et la matrice de conformité sont dans `docs/`.\n"
    ));
    out
}

/// Tâches d'une version : une section par ticket global, une case par tâche
/// (cochée quand elle est fusionnée).
pub fn render_tasks(change: &str, globals: &[(Ticket, Vec<Ticket>)]) -> String {
    let mut out = format!("# Tâches : {change}\n\n{GENERATED}\n");
    if globals.iter().all(|(_, tasks)| tasks.is_empty()) {
        out.push_str("\nLe responsable dev n'a pas encore découpé cette version.\n");
        return out;
    }
    for (i, (global, tasks)) in globals.iter().enumerate() {
        out.push_str(&format!(
            "\n## {}. {} ({})\n\n",
            i + 1,
            global.title,
            global.reference()
        ));
        if tasks.is_empty() {
            out.push_str("Pas encore découpé.\n");
        }
        for (j, t) in tasks.iter().enumerate() {
            let done = if t.status() == TicketStatus::Done {
                'x'
            } else {
                ' '
            };
            out.push_str(&format!(
                "- [{done}] {}.{} {} ({})\n",
                i + 1,
                j + 1,
                t.title,
                t.reference()
            ));
        }
    }
    out
}

/// Configuration lue par la CLI OpenSpec, si quelqu'un l'utilise sur le
/// dépôt.
pub fn render_config(repository: &str, architecture: &str) -> String {
    format!(
        "# Tenu par Orchestratix : ne pas modifier à la main, il serait écrasé.\n\
schema: spec-driven\n\
context: |\n  \
Projet {repository}, mené par l'équipe d'agents locaux d'Orchestratix.\n  \
Exigences EXG-… en français, chacune avec des scénarios WHEN/THEN (QUAND/ALORS).\n  \
Les versions (v0.1, v0.2…) sont les changements ; elles sont archivées à la livraison.\n  \
Architecture : {architecture}. Vérification : docs/plan-de-verification.md.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requirement::{RequirementId, Scenario};
    use crate::ticket::TicketId;

    fn req(id: u64, cap: &str, version: Option<&str>, then: &str) -> Requirement {
        Requirement {
            id: RequirementId(id),
            repository: "hugo/cb".into(),
            statement: format!("Le jeu doit faire\nla chose {id}"),
            capability: cap.into(),
            scenarios: vec![Scenario {
                name: "Cas nominal".into(),
                when: "on joue".into(),
                then: then.into(),
            }],
            priority: Moscow::Must,
            version: version.map(Into::into),
            origin: String::new(),
            status: RequirementStatus::Baselined,
            review_note: None,
        }
    }

    fn released() -> Vec<String> {
        vec!["v0.1".into()]
    }

    #[test]
    fn spec_round_trip() {
        let r = req(1, "balle", Some("v0.1"), "la balle | rebondit");
        let mut reqs = SpecRequirements::new();
        reqs.insert(r.id.to_string(), requirement_block(&r));
        let text = render_spec("hugo/cb", "balle", &reqs);
        assert!(text.starts_with("# Spécification : balle\n"));
        assert!(text.contains(
            "### Requirement: EXG-001\nLe jeu doit faire la chose 1\n\nPriorité : indispensable.\n\n\
#### Scenario: Cas nominal\n- **WHEN** on joue\n- **THEN** la balle | rebondit\n"
        ));
        assert_eq!(parse_spec(&text), reqs);
        assert_eq!(spec_capability(&spec_path("balle")), Some("balle"));
        assert_eq!(spec_capability("openspec/specs/a/b/spec.md"), None);
    }

    #[test]
    fn deltas_compare_with_delivered_specs() {
        let delivered = [
            req(1, "balle", Some("v0.1"), "rebond"),
            req(2, "balle", Some("v0.1"), "vitesse"),
            req(3, "score", Some("v0.1"), "affiché"),
            req(4, "score", Some("v0.1"), "sauvé"),
        ];
        let mut specs = Specs::new();
        for r in &delivered {
            specs
                .entry(r.capability.clone())
                .or_default()
                .insert(r.id.to_string(), requirement_block(r));
        }
        let mut now = vec![
            // Inchangée.
            delivered[0].clone(),
            // Modifiée pour la v0.2.
            req(2, "balle", Some("v0.2"), "vitesse doublée"),
            // Déplacée de capacité.
            req(3, "interface", Some("v0.2"), "affiché"),
            // Retirée.
            Requirement {
                status: RequirementStatus::Withdrawn,
                ..delivered[3].clone()
            },
            // Nouvelles.
            req(5, "vies", Some("v0.3"), "3 vies"),
            req(6, "vies", None, "à ranger"),
        ];
        now.push(Requirement {
            priority: Moscow::Wont,
            ..req(7, "vies", Some("v0.2"), "jamais")
        });
        let all = deltas(&now, &specs, &released());
        assert_eq!(
            all.keys().collect::<Vec<_>>(),
            ["a-planifier", "v0.2", "v0.3"]
        );
        let v02 = &all["v0.2"];
        assert!(v02["balle"].modified.contains_key("EXG-002"));
        assert!(!v02["balle"].modified.contains_key("EXG-001"));
        assert_eq!(v02["score"].removed.len(), 2);
        assert!(
            v02["score"]
                .removed
                .iter()
                .any(|r| r.name == "EXG-004" && r.reason == "retirée du besoin")
        );
        assert!(v02["interface"].added.contains_key("EXG-003"));
        assert!(!v02.contains_key("vies"), "une exigence won't n'entre pas");
        assert!(all["v0.3"]["vies"].added.contains_key("EXG-005"));
        assert!(all["a-planifier"]["vies"].added.contains_key("EXG-006"));

        // Archivage de la v0.2.
        apply(&mut specs, v02);
        assert_eq!(
            specs.keys().collect::<Vec<_>>(),
            ["balle", "interface"],
            "la capacité score n'a plus d'exigence"
        );
        assert_eq!(specs["balle"]["EXG-002"], requirement_block(&now[1]));
        let rest = deltas(&now, &specs, &["v0.1".into(), "v0.2".into()]);
        assert!(!rest.contains_key("v0.2"));
    }

    #[test]
    fn delta_and_proposal_documents() {
        let mut d = Delta::default();
        let r = req(5, "vies", Some("v0.2"), "3 vies");
        d.added.insert("EXG-005".into(), requirement_block(&r));
        d.removed.push(Removal {
            name: "EXG-004".into(),
            reason: "retirée du besoin".into(),
        });
        let text = render_delta("v0.2", "vies", &d);
        let added = text.find("## ADDED Requirements").unwrap();
        let removed = text.find("## REMOVED Requirements").unwrap();
        assert!(added < removed && !text.contains("MODIFIED"));
        assert!(text.contains("### Requirement: EXG-004\n**Reason**: retirée du besoin\n"));

        let mut global = Ticket::new(TicketId(3), "[v0.2] Les vies");
        global.description = "Ajouter des vies.".into();
        let wont = Requirement {
            priority: Moscow::Wont,
            origin: "objectif #1".into(),
            ..req(7, "vies", Some("v0.2"), "x")
        };
        let p = render_proposal(
            "hugo/cb",
            "v0.2",
            std::slice::from_ref(&global),
            &[&r, &wont],
            "docs/architecture.md",
        );
        assert!(p.contains(&format!(
            "### {} [v0.2] Les vies\n\nAjouter des vies.",
            global.reference()
        )));
        assert!(p.contains("| EXG-005 | vies | Le jeu doit faire la chose 5 | indispensable |"));
        assert!(p.contains("Hors périmètre (pas dans cette version) :\n\n- EXG-007"));
        assert!(p.contains("**EXG-007** — origine : objectif #1"));
        assert!(p.contains("`docs/architecture.md`"));
    }

    #[test]
    fn tasks_document() {
        let global = Ticket::new(TicketId(3), "[v0.2] Les vies");
        assert!(render_tasks("v0.2", &[(global.clone(), vec![])]).contains("pas encore découpé"));
        let done = Ticket::new(TicketId(4), "Compteur de vies").restore(TicketStatus::Done, vec![]);
        let todo = Ticket::new(TicketId(5), "Écran de fin");
        let text = render_tasks("v0.2", &[(global, vec![done, todo])]);
        assert!(text.contains("## 1. [v0.2] Les vies"));
        assert!(text.contains("- [x] 1.1 Compteur de vies"));
        assert!(text.contains("- [ ] 1.2 Écran de fin"));
    }
}
