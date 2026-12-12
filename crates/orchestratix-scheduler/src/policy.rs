//! Choix du prochain appel à exécuter (logique pure, sans asynchrone).

use orchestratix_core::Priority;

/// Ce que la politique doit savoir d'un appel en attente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting<'a> {
    /// Numéro d'arrivée dans la file (plus petit = plus ancien).
    pub seq: u64,
    /// Priorité du ticket.
    pub priority: Priority,
    /// Modèle demandé.
    pub model: &'a str,
}

/// Indique l'appel à exécuter parmi `waiting`, ou `None` si la file est vide.
///
/// `loaded` est le modèle actuellement chargé et `streak` le nombre d'appels
/// exécutés d'affilée avec lui.
pub fn pick_next(
    waiting: &[Waiting<'_>],
    loaded: Option<&str>,
    streak: u32,
    max_streak: u32,
) -> Option<usize> {
    let top = waiting.iter().map(|w| w.priority).max()?;
    let oldest = |same_model: bool| {
        waiting
            .iter()
            .enumerate()
            .filter(|(_, w)| w.priority == top)
            .filter(|(_, w)| !same_model || Some(w.model) == loaded)
            .min_by_key(|(_, w)| w.seq)
            .map(|(i, _)| i)
    };
    let oldest_any = oldest(false);
    if streak < max_streak
        && let Some(i) = oldest(true)
    {
        return Some(i);
    }
    oldest_any
}

#[cfg(test)]
mod tests {
    use super::*;
    use Priority::*;

    fn w(seq: u64, priority: Priority, model: &str) -> Waiting<'_> {
        Waiting {
            seq,
            priority,
            model,
        }
    }

    #[test]
    fn empty_queue() {
        assert_eq!(pick_next(&[], None, 0, 4), None);
    }

    #[test]
    fn oldest_first_when_nothing_loaded() {
        let q = [w(2, Normal, "a"), w(1, Normal, "b"), w(3, Normal, "a")];
        assert_eq!(pick_next(&q, None, 0, 4), Some(1));
    }

    #[test]
    fn priority_beats_everything() {
        let q = [w(1, Normal, "a"), w(2, Urgent, "b")];
        assert_eq!(pick_next(&q, Some("a"), 0, 4), Some(1));
    }

    #[test]
    fn loaded_model_jumps_ahead_at_same_priority() {
        let q = [w(1, Normal, "b"), w(2, Normal, "a")];
        assert_eq!(pick_next(&q, Some("a"), 0, 4), Some(1));
    }

    #[test]
    fn streak_limit_lets_others_through() {
        let q = [w(1, Normal, "b"), w(2, Normal, "a")];
        assert_eq!(pick_next(&q, Some("a"), 4, 4), Some(0));
    }

    #[test]
    fn grouping_does_not_cross_priorities() {
        let q = [w(1, High, "b"), w(2, Normal, "a")];
        assert_eq!(pick_next(&q, Some("a"), 0, 4), Some(0));
    }
}
