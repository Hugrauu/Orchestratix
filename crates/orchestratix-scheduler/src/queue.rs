//! File d'attente asynchrone : un [`Worker`] unique exécute les appels
//! envoyés par autant de [`GpuQueue`] que nécessaire.

use std::sync::Arc;
use std::time::Duration;

use orchestratix_core::{ChatRequest, ChatResponse, Engine, Priority};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::policy::{Waiting, pick_next};

/// Réglages de la file.
#[derive(Debug, Clone)]
pub struct QueueConfig {
    /// Nombre maximal d'appels d'affilée sur le modèle chargé quand un appel
    /// de même priorité attend un autre modèle.
    pub max_streak: u32,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self { max_streak: 4 }
    }
}

/// Échec d'un appel passé par la file.
#[derive(Debug, thiserror::Error)]
pub enum QueueError<E: std::error::Error + 'static> {
    /// Le moteur a échoué.
    #[error(transparent)]
    Engine(E),
    /// La file est arrêtée.
    #[error("la file d'attente GPU est arrêtée")]
    Stopped,
}

/// Appel tel qu'envoyé par une poignée.
struct Submission<E: Engine> {
    priority: Priority,
    request: ChatRequest,
    reply: oneshot::Sender<Result<ChatResponse, E::Error>>,
}

struct Job<E: Engine> {
    seq: u64,
    priority: Priority,
    request: ChatRequest,
    reply: oneshot::Sender<Result<ChatResponse, E::Error>>,
}

/// Ce qui se passe dans la file, pour qui veut l'afficher (l'interface lit
/// ces événements, recopiés dans la base, sans toucher à l'ordre des appels).
#[derive(Debug, Clone, PartialEq)]
pub enum QueueEvent {
    /// Un appel démarre sur la carte.
    Started {
        /// Modèle utilisé.
        model: String,
        /// Appels encore en attente derrière lui.
        waiting: usize,
    },
    /// L'appel en cours est terminé (réussi ou non).
    Finished {
        /// Modèle utilisé.
        model: String,
        /// Appels encore en attente.
        waiting: usize,
        /// Tokens générés (0 en cas d'échec).
        completion_tokens: u32,
        /// Durée de l'appel, chargement compris.
        duration: Duration,
        /// Faux si le moteur a renvoyé une erreur.
        ok: bool,
    },
}

/// Fonction appelée à chaque [`QueueEvent`].
type Observer = Box<dyn FnMut(&QueueEvent) + Send>;

/// Poignée pour soumettre des appels. Se clone librement.
pub struct GpuQueue<E: Engine> {
    tx: mpsc::UnboundedSender<Submission<E>>,
}

impl<E: Engine> Clone for GpuQueue<E> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
        }
    }
}

impl<E: Engine> GpuQueue<E> {
    /// Crée la file et son exécutant. Lancez [`Worker::run`] dans une tâche ;
    /// il s'arrête quand toutes les poignées ont disparu.
    pub fn new(engine: E, config: QueueConfig) -> (Self, Worker<E>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let worker = Worker {
            engine: Arc::new(engine),
            config,
            rx,
            waiting: Vec::new(),
            next_seq: 0,
            loaded: None,
            streak: 0,
            observer: None,
        };
        (Self { tx }, worker)
    }

    /// Met un appel dans la file et attend sa réponse.
    ///
    /// L'appel est enregistré dès l'appel de cette fonction, avant le premier
    /// `await`. Abandonner le futur avant que l'appel ne démarre le retire de
    /// la file.
    pub fn submit(
        &self,
        request: ChatRequest,
        priority: Priority,
    ) -> impl Future<Output = Result<ChatResponse, QueueError<E::Error>>> + use<E> {
        let (reply, rx) = oneshot::channel();
        let sent = self
            .tx
            .send(Submission {
                priority,
                request,
                reply,
            })
            .is_ok();
        async move {
            if !sent {
                return Err(QueueError::Stopped);
            }
            match rx.await {
                Ok(Ok(resp)) => Ok(resp),
                Ok(Err(e)) => Err(QueueError::Engine(e)),
                Err(_) => Err(QueueError::Stopped),
            }
        }
    }
}

/// Exécutant unique de la file : seul lui parle au moteur.
pub struct Worker<E: Engine> {
    engine: Arc<E>,
    config: QueueConfig,
    rx: mpsc::UnboundedReceiver<Submission<E>>,
    waiting: Vec<Job<E>>,
    next_seq: u64,
    loaded: Option<String>,
    streak: u32,
    observer: Option<Observer>,
}

impl<E: Engine> Worker<E> {
    /// Fait appeler `observer` à chaque début et fin d'appel. L'observateur
    /// doit être rapide : il tourne sur le fil de la file.
    pub fn observe(mut self, observer: impl FnMut(&QueueEvent) + Send + 'static) -> Self {
        self.observer = Some(Box::new(observer));
        self
    }

    fn notify(&mut self, event: QueueEvent) {
        if let Some(observer) = &mut self.observer {
            observer(&event);
        }
    }

    /// Traite les appels jusqu'à ce que toutes les poignées soient fermées
    /// et la file vide.
    pub async fn run(mut self) {
        loop {
            // Récupère tout ce qui est arrivé, sans attendre.
            while let Ok(msg) = self.rx.try_recv() {
                self.enqueue(msg);
            }
            // Retire les appels dont le demandeur n'attend plus la réponse.
            self.waiting.retain(|j| !j.reply.is_closed());

            if self.waiting.is_empty() {
                match self.rx.recv().await {
                    Some(msg) => {
                        self.enqueue(msg);
                        continue;
                    }
                    None => break,
                }
            }

            let job = self.take_next();
            self.run_job(job).await;
        }
        info!("file d'attente GPU arrêtée");
    }

    fn enqueue(
        &mut self,
        Submission {
            priority,
            request,
            reply,
        }: Submission<E>,
    ) {
        let seq = self.next_seq;
        self.next_seq += 1;
        debug!(seq, model = %request.model, ?priority, "appel mis en file");
        self.waiting.push(Job {
            seq,
            priority,
            request,
            reply,
        });
    }

    fn take_next(&mut self) -> Job<E> {
        let view: Vec<Waiting<'_>> = self
            .waiting
            .iter()
            .map(|j| Waiting {
                seq: j.seq,
                priority: j.priority,
                model: &j.request.model,
            })
            .collect();
        let i = pick_next(
            &view,
            self.loaded.as_deref(),
            self.streak,
            self.config.max_streak,
        )
        .expect("file non vide");
        self.waiting.swap_remove(i)
    }

    async fn run_job(&mut self, job: Job<E>) {
        let model = job.request.model.clone();
        if self.loaded.as_deref() != Some(model.as_str()) {
            if let Some(previous) = self.loaded.take() {
                info!(%previous, next = %model, "changement de modèle : déchargement");
                if let Err(e) = self.engine.unload(&previous).await {
                    warn!(%previous, error = %e, "échec du déchargement");
                }
            }
            self.streak = 0;
        }
        debug!(seq = job.seq, %model, waiting = self.waiting.len(), "appel démarré");
        self.notify(QueueEvent::Started {
            model: model.clone(),
            waiting: self.waiting.len(),
        });
        let started = std::time::Instant::now();
        let result = self.engine.chat(&job.request).await;
        let (completion_tokens, ok) = match &result {
            Ok(r) => (r.completion_tokens, true),
            Err(_) => (0, false),
        };
        self.notify(QueueEvent::Finished {
            model: model.clone(),
            waiting: self.waiting.len(),
            completion_tokens,
            duration: started.elapsed(),
            ok,
        });
        // Même en cas d'échec, le modèle a pu être chargé : on le considère
        // comme présent pour le décharger au prochain changement.
        self.loaded = Some(model);
        self.streak += 1;
        let _ = job.reply.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestratix_core::ChatMessage;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Debug, thiserror::Error)]
    #[error("échec simulé")]
    struct Fake;

    /// Moteur factice qui note les opérations dans l'ordre.
    #[derive(Default, Clone)]
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl Engine for Recorder {
        type Error = Fake;

        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, Fake> {
            let text = &req.messages[0].content;
            self.0
                .lock()
                .unwrap()
                .push(format!("chat {} {text}", req.model));
            if text == "échec" {
                return Err(Fake);
            }
            Ok(ChatResponse {
                message: ChatMessage::assistant(format!("réponse à {text}")),
                prompt_tokens: 1,
                completion_tokens: 1,
                duration: Duration::ZERO,
                stop: Default::default(),
            })
        }

        async fn unload(&self, model: &str) -> Result<(), Fake> {
            self.0.lock().unwrap().push(format!("unload {model}"));
            Ok(())
        }
    }

    fn req(model: &str, text: &str) -> ChatRequest {
        ChatRequest::new(model, vec![ChatMessage::user(text)])
    }

    #[tokio::test]
    async fn orders_by_priority_groups_models_and_unloads_on_switch() {
        let engine = Recorder::default();
        let (queue, worker) = GpuQueue::new(engine.clone(), QueueConfig::default());

        // Tout est soumis avant que l'exécutant ne démarre.
        let a1 = queue.submit(req("a", "1"), Priority::Normal);
        let b2 = queue.submit(req("b", "2"), Priority::Normal);
        let a3 = queue.submit(req("a", "3"), Priority::Normal);
        let b4 = queue.submit(req("b", "4"), Priority::Urgent);
        drop(queue);

        let (r1, r2, r3, r4, ()) = tokio::join!(a1, b2, a3, b4, worker.run());
        assert_eq!(r1.unwrap().message.content, "réponse à 1");
        for r in [r2, r3, r4] {
            assert!(r.is_ok());
        }

        assert_eq!(
            *engine.0.lock().unwrap(),
            [
                "chat b 4", // urgent d'abord
                "chat b 2", // même priorité : b est déjà chargé
                "unload b", "chat a 1", "chat a 3",
            ]
        );
    }

    #[tokio::test]
    async fn engine_error_is_returned_and_queue_keeps_going() {
        let engine = Recorder::default();
        let (queue, worker) = GpuQueue::new(engine.clone(), QueueConfig::default());
        let bad = queue.submit(req("a", "échec"), Priority::Normal);
        let good = queue.submit(req("a", "ok"), Priority::Normal);
        drop(queue);

        let (bad, good, ()) = tokio::join!(bad, good, worker.run());
        assert!(matches!(bad, Err(QueueError::Engine(Fake))));
        assert!(good.is_ok());
    }

    #[tokio::test]
    async fn abandoned_call_is_skipped() {
        let engine = Recorder::default();
        let (queue, worker) = GpuQueue::new(engine.clone(), QueueConfig::default());
        drop(queue.submit(req("a", "abandonné"), Priority::Normal));
        let kept = queue.submit(req("a", "gardé"), Priority::Normal);
        drop(queue);

        let (kept, ()) = tokio::join!(kept, worker.run());
        assert!(kept.is_ok());
        assert_eq!(*engine.0.lock().unwrap(), ["chat a gardé"]);
    }

    #[tokio::test]
    async fn observer_sees_each_call_start_and_end() {
        let engine = Recorder::default();
        let (queue, worker) = GpuQueue::new(engine, QueueConfig::default());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let worker = worker.observe(move |e| {
            log.lock().unwrap().push(match e {
                QueueEvent::Started { model, waiting } => format!("début {model} {waiting}"),
                QueueEvent::Finished {
                    model,
                    waiting,
                    completion_tokens,
                    ok,
                    ..
                } => format!("fin {model} {waiting} {completion_tokens} {ok}"),
            });
        });
        let a = queue.submit(req("a", "1"), Priority::Normal);
        let b = queue.submit(req("a", "échec"), Priority::Normal);
        drop(queue);
        let (_, _, ()) = tokio::join!(a, b, worker.run());
        assert_eq!(
            *seen.lock().unwrap(),
            [
                "début a 1",
                "fin a 1 1 true",
                "début a 0",
                "fin a 0 0 false"
            ]
        );
    }

    #[tokio::test]
    async fn submit_after_stop_fails() {
        let (queue, worker) = GpuQueue::new(Recorder::default(), QueueConfig::default());
        drop(worker);
        let err = queue.submit(req("a", "x"), Priority::Normal).await;
        assert!(matches!(err, Err(QueueError::Stopped)));
    }
}
