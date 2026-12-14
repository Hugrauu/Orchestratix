//! Compétences ajoutées au prompt système d'un agent, et notées dans le
//! journal du ticket pour savoir lesquelles ont servi.

use orchestratix_core::{Role, SkillContext, SkillSet, Ticket, TicketId};
use orchestratix_store::{Store, StoreError};
use tracing::warn;

/// Texte d'un ticket qui sert à choisir les compétences (mots-clés).
pub(crate) fn ticket_text(ticket: &Ticket) -> String {
    let mut text = format!("{}\n{}", ticket.title, ticket.description);
    for c in &ticket.acceptance_criteria {
        text.push('\n');
        text.push_str(c);
    }
    text
}

/// Ajoute au prompt système les compétences du poste qui servent pour
/// cette tâche, et note leurs noms dans le journal du ticket.
pub(crate) fn system_with_skills(
    store: &mut Store,
    ticket: TicketId,
    skills: &SkillSet,
    role: Role,
    project_kinds: &[&str],
    text: &str,
    system: String,
) -> Result<String, StoreError> {
    let selection = skills.select(
        role,
        &SkillContext {
            project_kinds,
            text,
        },
    );
    if !selection.used.is_empty() {
        store.add_note(
            ticket,
            &format!(
                "Compétences ({}) : {}",
                role.title(),
                selection.used.join(", ")
            ),
        )?;
    }
    if !selection.skipped.is_empty() {
        warn!(
            %ticket,
            role = role.title(),
            skipped = selection.skipped.join(", "),
            "compétences écartées : budget dépassé"
        );
    }
    Ok(selection.apply(system))
}
