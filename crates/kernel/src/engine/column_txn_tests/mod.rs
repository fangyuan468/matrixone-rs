#![cfg(test)]
//! Integration fixtures for the SQL owner's native transaction and column MVCC.
//! These exercise the SQL handoff and the underlying transaction primitives.

use super::*;
use crate::storage::column_mvcc::{CommitOutcome, Publisher, ReadView};

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

fn create_column_test_user(engine: &std::sync::Arc<Engine>) {
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r20_creator",
        "CREATE USER r20_user IDENTIFIED BY 'synthetic' DEFAULT ROLE r20_creator",
        "GRANT CREATE TABLE ON DATABASE * TO r20_creator",
    ] {
        sql(&mut admin, statement);
    }
}

fn column_test_user(engine: &std::sync::Arc<Engine>) -> Session {
    let identity = engine
        .internal_account_user("sys", "r20_user", None)
        .unwrap()
        .unwrap()
        .session;
    engine.session_for_user(identity).unwrap()
}

fn column_test_creator_exists(engine: &Engine, name: &str) -> bool {
    let tx = engine.db.begin_read().unwrap();
    let owners = tx.open_table(crate::ownership::OWNERS).unwrap();
    crate::ownership::creators(&owners, 0, &AtomicBool::new(false))
        .unwrap()
        .contains_key(&(0, format!("default.{name}")))
}

fn private_copy_source(writer: &mut Session) {
    sql(writer, "CREATE TABLE src(a INT PRIMARY KEY, b INT)");
    sql(
        writer,
        "INSERT INTO src SELECT result,7 FROM generate_series(1,8192) g",
    );
    sql(writer, "ALTER TABLE src DROP PRIMARY KEY");
    sql(writer, "INSERT INTO src VALUES(-1,NULL)");
}

const PRIVATE_COLUMN_COPY: &str = "INSERT INTO dst(y,x) SELECT s.* FROM src AS s";
const PRIVATE_COLUMN_COUNT: &str = "SELECT COUNT(*),COUNT(x) FROM dst";

fn private_copy_start(writer: &mut Session) {
    sql(writer, "BEGIN");
    sql(writer, "CREATE TABLE dst(x INT, y INT)");
}

fn assert_private_copy(writer: &Session) {
    assert_eq!(writer.column_copy.borrow().as_ref().unwrap().rows(), 8193);
    let Some(Transaction::Write(tx)) = &writer.transaction else {
        panic!("missing native writer")
    };
    assert!(!tx.has_column_pending());
}

fn round12_seal_int_rows(engine: &Engine, ids: &[i64]) {
    seal_int_rows(engine, "default.t", ids);
}

fn seal_int_rows(engine: &Engine, name: &str, ids: &[i64]) {
    seal_int_rows_with_scope(engine, name, ids, None);
}

fn seal_int_rows_with_scope(engine: &Engine, name: &str, ids: &[i64], scope: Option<u64>) {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(name).unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let versions = ids
        .iter()
        .map(|id| {
            let key =
                column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(*id)).unwrap();
            column_layout::lookup(
                &read,
                0,
                schema.id.unwrap(),
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap()
        })
        .collect::<Vec<_>>();
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        schema.id.unwrap(),
        reserve(ColumnIdKind::Block),
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 100,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    let transaction = reserve(ColumnIdKind::Transaction);
    let generation = scope.unwrap_or_else(|| reserve(ColumnIdKind::Generation));
    assert!(matches!(
        column_layout::publish_seal(
            engine.db.begin_write().unwrap(),
            transaction,
            generation,
            candidate
        ),
        CommitOutcome::Committed(_)
    ));
}

// Seal explicitly selected SQL primary keys so every assertion observes real
// published RocksDB catalog metadata and immutable column objects.
fn round14_seal(engine: &Engine, name: &str, keys: &[Vec<Cell>], generation: u64) -> u64 {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(name).unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let kinds = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect::<Vec<_>>();
    let versions = keys
        .iter()
        .map(|values| {
            let key = column_format::sort_key(&kinds, values).unwrap();
            column_layout::lookup(
                &read,
                0,
                schema.id.unwrap(),
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap()
        })
        .collect::<Vec<_>>();
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        schema.id.unwrap(),
        block,
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 100,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    let transaction = reserve(ColumnIdKind::Transaction);
    assert!(matches!(
        column_layout::publish_seal(
            engine.db.begin_write().unwrap(),
            transaction,
            generation,
            candidate
        ),
        CommitOutcome::Committed(_)
    ));
    block
}

fn round14_trace() -> (Vec<u64>, usize) {
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
        let trace = slot.borrow();
        let trace = trace.as_ref().expect("column scan trace");
        (trace.blocks.clone(), trace.column_bytes)
    })
}

fn r17b_test_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mors-r17b-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn r17b_count_prefix(snapshot: &crate::kv::ReadTransaction, prefix: &[u8]) -> usize {
    let mut start = prefix.to_vec();
    let mut count = 0usize;
    loop {
        let page: Vec<_> = snapshot
            .column_page(prefix, &start, 256)
            .unwrap()
            .collect::<std::io::Result<_>>()
            .unwrap();
        if page.is_empty() {
            break;
        }
        count += page.len();
        start = page.last().unwrap().0.to_vec();
        start.push(0);
    }
    count
}

fn r17b_mobj_files(root: &Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(root) {
        Ok(entries) => {
            let mut out: Vec<_> = entries
                .filter_map(std::result::Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mobj"))
                .collect();
            out.sort();
            out
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => panic!("read_dir failed: {err}"),
    }
}

fn r17b_lineitem_csv(rows: usize) -> String {
    let mut out = String::with_capacity(rows * 128);
    for idx in 0..rows {
        let orderkey = (idx / 5) + 1;
        let linenumber = (idx % 5) + 1;
        let partkey = (idx % 1000) + 1;
        let suppkey = (idx % 100) + 1;
        let qty = ((idx % 50) + 1) as f64;
        let price = qty * 10.25;
        let disc = (idx % 10) as f64 * 0.01;
        let tax = (idx % 8) as f64 * 0.01;
        let rf = if idx % 3 == 0 { "R" } else { "A" };
        let ls = if idx % 2 == 0 { "F" } else { "O" };
        let day = (idx % 28) + 1;
        use std::fmt::Write as _;
        writeln!(
            out,
            "{orderkey}|{partkey}|{suppkey}|{linenumber}|{qty:.2}|{price:.2}|{disc:.2}|{tax:.2}|{rf}|{ls}|1996-03-{day:02}|1996-02-{day:02}|1996-04-{day:02}|DELIVER IN PERSON|TRUCK|row-{orderkey}-{linenumber}"
        )
        .unwrap();
    }
    out
}

fn kill_column_create_at_checkpoint(
    mut command: std::process::Command,
    path: &std::path::Path,
    rows: bool,
    after: bool,
) {
    if !after {
        command.env(
            if rows {
                "MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH"
            } else {
                "MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT"
            },
            path.join("ready"),
        );
    }
    let mut child = command.spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !path.join("ready").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited before checkpoint"
        );
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("child checkpoint timeout");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

mod part1_tests;
mod part2_tests;
mod part3_tests;
mod part4_tests;
mod part5_tests;
mod part6_tests;
