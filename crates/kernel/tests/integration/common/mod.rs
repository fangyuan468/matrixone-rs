pub mod physical;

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
    pub fn new() -> Self {
        Self::new_with_isolation(TransactionIsolation::Snapshot)
    }
    pub fn new_with_isolation(isolation: TransactionIsolation) -> Self {
        Self::open(|path| Engine::open_with_isolation(path, isolation).unwrap())
    }
    pub fn new_column_service(isolation: TransactionIsolation) -> Self {
        Self::open(|path| Engine::open_service(path, isolation, false).unwrap())
    }
    pub fn new_column_candidate() -> Self {
        Self::open(|path| Engine::open_column_candidate(path).unwrap())
    }
    fn open(open: impl FnOnce(&std::path::Path) -> Arc<Engine>) -> Self {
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
            engine: Some(open(&path)),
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

/// libtest names omit the integration-crate root that `module_path!()` includes.
/// Pass `concat!(module_path!(), "::", test_fn)`.
pub const fn spawned_test_name(module_and_test: &str) -> &str {
    let bytes = module_and_test.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b':' && bytes[i + 1] == b':' {
            return module_and_test.split_at(i + 2).1;
        }
        i += 1;
    }
    module_and_test
}
