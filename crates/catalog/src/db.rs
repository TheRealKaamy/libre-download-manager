//! The catalog on a thread of its own.
//!
//! SQLite writes wait for an fsync, which can take long on a busy disk. Async
//! code must not wait for that on a runtime thread, so it hands the work to
//! this thread and awaits the answer: `db.call(|c| c.items()).await`. One
//! thread costs no measurable memory, and the connection's lock is never
//! contended while all calls come through here.
//!
//! [`Catalog`] keeps its plain blocking API for tests and simple tools.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, mpsc};

use ldm_core::journal::{Journal, JournalError, JournalRecord};
use tokio::sync::oneshot;

use crate::Catalog;

type Job = Box<dyn FnOnce(&Catalog) + Send>;

/// A handle to the catalog thread. Clones share the thread, which ends when the
/// last handle is dropped.
#[derive(Clone)]
pub struct Db {
    jobs: mpsc::Sender<Job>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Db")
    }
}

fn stopped() -> JournalError {
    JournalError::Storage("the catalog thread has stopped".into())
}

impl Db {
    /// Start the thread that serves `catalog`.
    pub fn start(catalog: Arc<Catalog>) -> std::io::Result<Self> {
        let (jobs, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("ldm-catalog".into())
            .spawn(move || {
                for job in rx {
                    // A job that panics loses its answer (the caller gets an error),
                    // not the thread.
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| job(&catalog)));
                }
            })?;
        Ok(Self { jobs })
    }

    /// Run `f` on the catalog thread and await its result.
    pub async fn call<T, F>(&self, f: F) -> Result<T, JournalError>
    where
        T: Send + 'static,
        F: FnOnce(&Catalog) -> Result<T, JournalError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.jobs
            .send(Box::new(move |c| {
                let _ = tx.send(f(c));
            }))
            .map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?
    }

    /// Run `f` on the catalog thread and wait for it. Only for code that is not
    /// on an async runtime thread (the engine's journal calls, which run in
    /// `spawn_blocking`).
    pub fn call_blocking<T, F>(&self, f: F) -> Result<T, JournalError>
    where
        T: Send + 'static,
        F: FnOnce(&Catalog) -> Result<T, JournalError> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        self.jobs
            .send(Box::new(move |c| {
                let _ = tx.send(f(c));
            }))
            .map_err(|_| stopped())?;
        rx.recv().map_err(|_| stopped())?
    }
}

/// The engine's journal, through the catalog thread. The engine calls it from
/// blocking threads only.
impl Journal for Db {
    fn load(&self, key: &str) -> Result<Option<JournalRecord>, JournalError> {
        let key = key.to_string();
        self.call_blocking(move |c| c.load(&key))
    }

    fn commit(&self, rec: &JournalRecord) -> Result<(), JournalError> {
        let rec = rec.clone();
        self.call_blocking(move |c| c.commit(&rec))
    }

    fn remove(&self, key: &str) -> Result<(), JournalError> {
        let key = key.to_string();
        self.call_blocking(move |c| c.remove(&key))
    }

    fn host_cap(&self, host: &str) -> Result<Option<u32>, JournalError> {
        let host = host.to_string();
        self.call_blocking(move |c| c.host_cap(&host))
    }

    fn set_host_cap(&self, host: &str, cap: Option<u32>) -> Result<(), JournalError> {
        let host = host.to_string();
        self.call_blocking(move |c| c.set_host_cap(&host, cap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn calls_run_on_the_catalog_thread() {
        let db = Db::start(Arc::new(Catalog::open_in_memory().unwrap())).unwrap();
        let name = db
            .call(|_| Ok(std::thread::current().name().map(str::to_string)))
            .await
            .unwrap();
        assert_eq!(name.as_deref(), Some("ldm-catalog"));
        db.call(|c| c.set_setting("k", &7)).await.unwrap();
        let v: Option<u32> = db.call(|c| c.setting("k")).await.unwrap();
        assert_eq!(v, Some(7));
        let blocking = db.clone();
        let v =
            tokio::task::spawn_blocking(move || blocking.call_blocking(|c| c.setting::<u32>("k")))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(v, Some(7));
    }

    #[tokio::test]
    async fn a_panicking_job_does_not_stop_the_thread() {
        let db = Db::start(Arc::new(Catalog::open_in_memory().unwrap())).unwrap();
        let r: Result<(), _> = db.call(|_| panic!("boom")).await;
        assert!(r.is_err());
        db.call(|c| c.set_setting("k", &1)).await.unwrap();
    }
}
