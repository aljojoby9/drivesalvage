//! Background job plumbing: one worker thread, a progress channel, a result channel.
//! The UI thread only ever calls [`Task::poll`], which never blocks.

use salvage_core::{CancelToken, SalvageError};
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(60);

#[derive(Debug)]
pub enum JobError {
    Failed(SalvageError),
    Panicked(String),
}

/// Handed to the worker for reporting progress to the UI.
pub struct Reporter<M> {
    tx: Sender<M>,
    ctx: eframe::egui::Context,
    last_sent: Cell<Option<Instant>>,
}

impl<M> Reporter<M> {
    /// Sends a progress sample, dropping it if the previous one was very recent.
    /// Only the latest sample matters for gauges, so dropping keeps the UI responsive.
    pub fn progress(&self, message: M) {
        let now = Instant::now();
        if self
            .last_sent
            .get()
            .is_some_and(|t| now.duration_since(t) < PROGRESS_INTERVAL)
        {
            return;
        }
        self.last_sent.set(Some(now));
        self.always(message);
    }

    /// Sends a message that must not be dropped (e.g. a log line).
    pub fn always(&self, message: M) {
        // A closed receiver means the UI is gone; there is nobody left to tell.
        if self.tx.send(message).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

pub struct Task<M, T> {
    progress_rx: Receiver<M>,
    done_rx: Receiver<Result<T, JobError>>,
    pub cancel: CancelToken,
    finished: bool,
}

impl<M: Send + 'static, T: Send + 'static> Task<M, T> {
    pub fn spawn<F>(ctx: &eframe::egui::Context, name: &str, work: F) -> Self
    where
        F: FnOnce(&Reporter<M>, &CancelToken) -> Result<T, SalvageError> + Send + 'static,
    {
        let (progress_tx, progress_rx) = channel();
        let (done_tx, done_rx) = channel();
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let repaint = ctx.clone();
        let reporter = Reporter {
            tx: progress_tx,
            ctx: ctx.clone(),
            last_sent: Cell::new(None),
        };
        let name = name.to_owned();

        let spawned = std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                let outcome =
                    match catch_unwind(AssertUnwindSafe(|| work(&reporter, &worker_cancel))) {
                        Ok(Ok(value)) => Ok(value),
                        Ok(Err(e)) => Err(JobError::Failed(e)),
                        Err(payload) => {
                            let text = payload
                                .downcast_ref::<&str>()
                                .map(|s| (*s).to_owned())
                                .or_else(|| payload.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "unknown panic".to_owned());
                            log::error!("worker '{name}' panicked: {text}");
                            Err(JobError::Panicked(text))
                        }
                    };
                let _ = done_tx.send(outcome);
                repaint.request_repaint();
            });

        let mut task = Self {
            progress_rx,
            done_rx,
            cancel,
            finished: false,
        };
        if let Err(e) = spawned {
            // Surface the failure through the normal result path.
            let (tx, rx) = channel();
            let _ = tx.send(Err(JobError::Failed(SalvageError::Io(e))));
            task.done_rx = rx;
        }
        task
    }

    /// Drains pending progress and returns the final result once the worker is done.
    pub fn poll(&mut self, mut on_progress: impl FnMut(M)) -> Option<Result<T, JobError>> {
        if self.finished {
            return None;
        }
        while let Ok(m) = self.progress_rx.try_recv() {
            on_progress(m);
        }
        match self.done_rx.try_recv() {
            Ok(result) => {
                // Progress sent just before completion may still be queued.
                while let Ok(m) = self.progress_rx.try_recv() {
                    on_progress(m);
                }
                self.finished = true;
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                Some(Err(JobError::Panicked(
                    "the worker ended unexpectedly".to_owned(),
                )))
            }
        }
    }
}
