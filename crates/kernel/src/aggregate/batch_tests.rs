use super::*;

#[test]
fn sql_batch_groups_nullable_composite_keys_and_distinct() {
    let path = std::env::temp_dir().join(format!(
        "mors-batch-group-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run =
        |session: &mut crate::engine::Session, sql: &str| session.execute(sql, &[], false).unwrap();
    run(&mut session, "CREATE TABLE bg(k INT, s TEXT, v INT)");
    run(
        &mut session,
        "INSERT INTO bg VALUES (1,'a',1),(1,'a',1),(1,'a',NULL),(NULL,'x',2),(NULL,'x',3),(2,NULL,4)",
    );
    GROUP_BATCH_TRACE.with(|trace| trace.set((0, 0)));
    let result = run(
        &mut session,
        "SELECT k,s,COUNT(*),COUNT(DISTINCT v),MIN(v),MAX(v),SUM(v) FROM bg GROUP BY k,s ORDER BY k,s",
    );
    assert_eq!(
        result.rows,
        vec![
            vec![
                Cell::Null,
                Cell::Text("x".into()),
                Cell::Int(2),
                Cell::Int(2),
                Cell::Int(2),
                Cell::Int(3),
                Cell::Int(5)
            ],
            vec![
                Cell::Int(1),
                Cell::Text("a".into()),
                Cell::Int(3),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(2)
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(4),
                Cell::Int(4),
                Cell::Int(4)
            ],
        ]
    );
    assert_eq!(GROUP_BATCH_TRACE.with(|trace| trace.get()), (1, 6));
    GROUP_BATCH_TRACE.with(|trace| trace.set((0, 0)));
    let selected = run(
        &mut session,
        "SELECT k,s,COUNT(DISTINCT v) FROM bg WHERE k=1 OR s='x' OR v=999 GROUP BY k,s ORDER BY k,s",
    );
    assert_eq!(selected.rows.len(), 2);
    assert_eq!(GROUP_BATCH_TRACE.with(|trace| trace.get()), (1, 5));
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO bg VALUES (1,'a',5)");
    GROUP_BATCH_TRACE.with(|trace| trace.set((0, 0)));
    let result = run(
        &mut session,
        "SELECT k,s,COUNT(DISTINCT v) FROM bg GROUP BY k,s ORDER BY k,s",
    );
    assert_eq!(
        result.rows[1],
        vec![Cell::Int(1), Cell::Text("a".into()), Cell::Int(2)]
    );
    assert_eq!(GROUP_BATCH_TRACE.with(|trace| trace.get()), (1, 7));
    run(&mut session, "ROLLBACK");
    let result = run(
        &mut session,
        "SELECT k,s,COUNT(DISTINCT v) FROM bg GROUP BY k,s ORDER BY k,s",
    );
    assert_eq!(
        result.rows[1],
        vec![Cell::Int(1), Cell::Text("a".into()), Cell::Int(1)]
    );
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    let error = session
        .execute("SELECT k,COUNT(DISTINCT v) FROM bg GROUP BY k", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_batch_groups_retry_external_on_state_budget() {
    let path = std::env::temp_dir().join(format!(
        "mors-batch-group-budget-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run =
        |session: &mut crate::engine::Session, sql: &str| session.execute(sql, &[], false).unwrap();
    run(&mut session, "CREATE TABLE bg_budget(k INT, v INT)");
    run(
        &mut session,
        "INSERT INTO bg_budget SELECT result,result FROM generate_series(1,10000,1) g",
    );
    GROUP_BATCH_FALLBACK_TRACE.with(|trace| trace.set(0));
    let result = run(
        &mut session,
        "SELECT k,COUNT(DISTINCT v) FROM bg_budget GROUP BY k",
    );
    assert_eq!(result.rows.len(), 10000);
    assert!(result.rows.iter().all(|row| row[1] == Cell::Int(1)));
    assert_eq!(GROUP_BATCH_FALLBACK_TRACE.with(|trace| trace.get()), 1);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
