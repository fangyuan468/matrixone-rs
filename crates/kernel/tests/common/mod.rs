use mors_kernel::engine::{Engine, Reply, Session, TransactionIsolation};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT: AtomicU64 = AtomicU64::new(1);
pub struct Fixture {
    pub engine: Option<Arc<Engine>>,
    pub path: PathBuf,
}
impl Fixture {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::new_with_isolation(TransactionIsolation::Snapshot)
    }
    #[allow(dead_code)]
    pub fn new_with_isolation(isolation: TransactionIsolation) -> Self {
        let path = std::env::temp_dir().join(format!(
            "mors-sql-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        Self {
            engine: Some(Engine::open_with_isolation(&path, isolation).unwrap()),
            path,
        }
    }
    pub fn session(&self) -> Session {
        self.engine.as_ref().unwrap().session()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.engine.take();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
pub fn sql(s: &mut Session, text: &str) -> Reply {
    s.execute(text, &[], false)
        .unwrap_or_else(|e| panic!("{text}: {e:?}"))
}
