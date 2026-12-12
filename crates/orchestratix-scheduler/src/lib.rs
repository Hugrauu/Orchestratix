//! Planificateur GPU d'Orchestratix.
//!
//! Avec 8 Go de VRAM, un seul modèle tient en mémoire : tous les appels de
//! modèles passent donc par une file unique et s'exécutent l'un après l'autre.
//! L'ordre est choisi par [`policy::pick_next`] :
//!
//! 1. la priorité du ticket ;
//! 2. à priorité égale, un appel qui utilise le modèle déjà chargé passe
//!    devant, pour éviter un rechargement coûteux ;
//! 3. puis l'ancienneté.
//!
//! Pour qu'un modèle déjà chargé ne monopolise pas la carte, ce regroupement
//! s'arrête après [`QueueConfig::max_streak`] appels d'affilée si un autre
//! appel de même priorité attend. Avant de changer de modèle, la file décharge
//! explicitement le précédent.

pub mod policy;
mod queue;

pub use queue::{GpuQueue, QueueConfig, QueueError, QueueEvent, Worker};
