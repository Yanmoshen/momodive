//! The engine on a thread of its own. Windows binds capture, accessibility
//! and input to the thread that made them, so every front end sends its work
//! there and waits for the answer.

use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::engine::Engine;

/// Without work for this long, the engine stops watching and capturing (and
/// Windows takes its capture border away).
pub const IDLE: Duration = Duration::from_secs(20);

type Job = Box<dyn FnOnce(&mut Engine) + Send>;

#[derive(Clone)]
pub struct Worker {
    jobs: Sender<Job>,
    thread: Arc<JoinHandle<()>>,
}

impl Worker {
    /// Start the thread. `build` runs on it; its error comes back here.
    pub fn start(build: impl FnOnce() -> Result<Engine, String> + Send + 'static) -> Result<Worker, String> {
        let (jobs, work) = channel::<Job>();
        let (ready, built) = channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("momodive-engine".into())
            .spawn(move || {
                let mut engine = match build() {
                    Ok(e) => e,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                let mut idle = true;
                loop {
                    let job = if idle {
                        work.recv().map_err(|_| RecvTimeoutError::Disconnected)
                    } else {
                        work.recv_timeout(IDLE)
                    };
                    match job {
                        Ok(job) => {
                            job(&mut engine);
                            idle = false;
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            engine.idle();
                            idle = true;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|e| format!("engine thread: {e}"))?;
        built.recv().map_err(|_| "the engine stopped while starting")??;
        Ok(Worker {
            jobs,
            thread: Arc::new(thread),
        })
    }

    /// False once the engine has stopped, by a panic.
    pub fn alive(&self) -> bool {
        !self.thread.is_finished()
    }

    /// Queue work for the engine. `done` gets the result on the engine's
    /// thread; it is dropped without a call when the engine is gone.
    pub fn call<R: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Engine) -> R + Send + 'static,
        done: impl FnOnce(R) + Send + 'static,
    ) -> Result<(), String> {
        self.jobs
            .send(Box::new(move |engine| done(work(engine))))
            .map_err(|_| "the engine has stopped; try again".into())
    }
}
