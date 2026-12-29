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
    pub fn open(open: impl FnOnce(&std::path::Path) -> Arc<Engine>) -> Self {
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

/// Create a single SELECT view, check its prepared shape and compare the
/// actual read with the original expression on the same data.
pub fn check_view(s: &mut Session, ddl: &str) {
    check_view_result(s, ddl, None);
}

/// A bad value in a stored row must fail during evaluation, not binding.
pub fn check_view_row_error(s: &mut Session, ddl: &str, code: u16, state: &str, message: &str) {
    check_view_result(s, ddl, Some((code, state, message)));
}

fn check_view_result(s: &mut Session, ddl: &str, expected_error: Option<(u16, &str, &str)>) {
    let (name, select) = ddl
        .strip_prefix("CREATE VIEW ")
        .unwrap()
        .split_once(" AS ")
        .unwrap();
    let read = format!("SELECT * FROM {name}");
    s.execute(ddl, &[], true)
        .unwrap_or_else(|error| panic!("prepare {ddl}: {error:?}"));
    sql(s, ddl);
    let prepared = s
        .execute(&read, &[], true)
        .unwrap_or_else(|error| panic!("prepare read of {ddl}: {error:?}"));
    assert!(prepared.rows.is_empty(), "{ddl}");
    if let Some(expected) = expected_error {
        for query in [select, read.as_str()] {
            let error = s.execute(query, &[], false).unwrap_err();
            assert_eq!(
                (error.code, error.state, error.message.as_str()),
                expected,
                "{ddl}"
            );
        }
    } else {
        let direct = s
            .execute(select, &[], false)
            .unwrap_or_else(|error| panic!("direct query of {ddl}: {error:?}"));
        let view = s
            .execute(&read, &[], false)
            .unwrap_or_else(|error| panic!("read of {ddl}: {error:?}"));
        assert_eq!(view.rows, direct.rows, "{ddl}");
        assert_eq!(view.columns.len(), direct.columns.len(), "{ddl}");
        assert_eq!(prepared.columns.len(), view.columns.len(), "{ddl}");
        for ((predicted, stored), original) in prepared
            .columns
            .iter()
            .zip(&view.columns)
            .zip(&direct.columns)
        {
            assert_eq!(predicted.name, stored.name, "{ddl}");
            assert_eq!(
                (&predicted.kind, predicted.scale),
                (&stored.kind, stored.scale),
                "{ddl}"
            );
            assert_eq!(
                (&stored.kind, stored.scale),
                (&original.kind, original.scale),
                "{ddl}"
            );
        }
    }
    sql(s, &format!("DROP VIEW {name}"));
    assert!(s.execute(&read, &[], false).is_err(), "{ddl}");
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
