use super::*;
use crate::sort::{TEST_SORT_MEMORY, TEST_SORT_SPILLED};

struct Force;

impl Force {
    fn new(memory: usize) -> Self {
        TEST_SORT_MEMORY.with(|cell| cell.set(memory));
        TEST_SORT_SPILLED.with(|cell| cell.set(false));
        Self
    }
}

impl Drop for Force {
    fn drop(&mut self) {
        TEST_SORT_MEMORY.with(|cell| cell.set(0));
        TEST_SORT_SPILLED.with(|cell| cell.set(false));
    }
}

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

#[test]
fn order_by_spills_on_the_statement_budget_and_keeps_sequence() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let _force = Force::new(1);
    let path = std::env::temp_dir().join(format!(
        "mors-sort-sql-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT, k INT)");
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,2),(2,1),(3,2),(4,1),(5,NULL),(0,1)",
    );
    let by_key = sql(&mut session, "SELECT id FROM t ORDER BY k");
    assert!(TEST_SORT_SPILLED.with(std::cell::Cell::get));
    assert_eq!(
        by_key.rows,
        vec![
            vec![Cell::Int(5)],
            vec![Cell::Int(2)],
            vec![Cell::Int(4)],
            vec![Cell::Int(0)],
            vec![Cell::Int(1)],
            vec![Cell::Int(3)],
        ]
    );
    let by_key_then_id = sql(&mut session, "SELECT id FROM t ORDER BY k, id");
    assert_eq!(
        by_key_then_id.rows,
        vec![
            vec![Cell::Int(5)],
            vec![Cell::Int(0)],
            vec![Cell::Int(2)],
            vec![Cell::Int(4)],
            vec![Cell::Int(1)],
            vec![Cell::Int(3)],
        ]
    );
    let paged = sql(
        &mut session,
        "SELECT id FROM t ORDER BY k DESC, id LIMIT 1 OFFSET 1",
    );
    assert_eq!(paged.rows, vec![vec![Cell::Int(3)]]);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(path);
}
