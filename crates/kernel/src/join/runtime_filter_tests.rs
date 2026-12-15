use super::*;
use crate::engine::Engine;

fn text_probe_fixture() -> (std::sync::Arc<Engine>, std::path::PathBuf) {
    use crate::kv::ReadableDatabase;
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use crate::storage::{View, column_catalog, column_mvcc};

    static NEXT_FIXTURE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "mors-text-probe-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT_FIXTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE text_probe(id INT PRIMARY KEY, k INT, payload TEXT)",
        // Seal the updates together with their base rows below. Autocommit
        // series now publishes 8192-row blocks before the payload updates,
        // leaving id=0 in the overlay and changing the first LIMIT pair.
        "BEGIN",
        "INSERT INTO text_probe SELECT result,result%200,'cold payload text' FROM generate_series(0,11999,1) g",
        "UPDATE text_probe SET payload=repeat('e',5000) WHERE id=0",
        "UPDATE text_probe SET payload=repeat('w',4096) WHERE id=1",
        "COMMIT",
        "CREATE TABLE text_small(k INT, flag INT)",
        "INSERT INTO text_small VALUES(1,1),(1,2),(1,200000),(2,1),(NULL,1)",
        "CREATE TABLE text_pass(k INT)",
        "INSERT INTO text_pass SELECT result FROM generate_series(0,10000,1) g",
    ] {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
    drop(session);
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.text_probe").unwrap();
    drop(access);
    drop(snapshot);
    loop {
        match try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1024,
            1024 * 1024,
            SealBudget {
                max_rows: 1024,
                max_bytes: 1024 * 1024,
                max_blocks: 1024,
            },
        )
        .unwrap()
        {
            Some(column_mvcc::CommitOutcome::Committed(_)) => {}
            None => break,
            Some(
                column_mvcc::CommitOutcome::Rejected(error)
                | column_mvcc::CommitOutcome::Unknown(error),
            ) => panic!("seal failed: {error}"),
        }
    }
    let snapshot = db.begin_read().unwrap();
    let catalog = column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
    let mut pages = catalog.block_pages();
    let mut cold_rows = 0;
    loop {
        let page = pages.next_page(16).unwrap();
        if page.is_empty() {
            break;
        }
        cold_rows += page.iter().map(|b| b.rows as usize).sum::<usize>();
    }
    assert!(cold_rows > 8192, "cold rows={cold_rows}");
    drop(catalog);
    drop(snapshot);
    (engine, path)
}

#[test]
fn authoritative_text_probe_over_8192_in_pass_and_no_rf() {
    use crate::exec_guard::{ExecutionKnobs, with_knobs};
    let (engine, path) = text_probe_fixture();
    let mut session = engine.session();
    session
        .execute(
            "INSERT INTO text_probe VALUES(12000,NULL,'hot null'),(12001,1,'hot duplicate')",
            &[],
            false,
        )
        .unwrap();
    for (label, sql, no_rf) in [
        (
            "IN",
            "SELECT p.id,p.payload,b.flag FROM text_probe p JOIN text_small b ON p.k=b.k AND p.id>b.flag",
            false,
        ),
        (
            "PASS",
            "SELECT p.id,p.payload FROM text_probe p JOIN text_pass b ON p.k=b.k",
            false,
        ),
        (
            "no RF",
            "SELECT p.id,p.payload,b.flag FROM text_probe p JOIN text_small b ON p.k=b.k AND p.id>b.flag",
            true,
        ),
        (
            "outer",
            "SELECT p.id,p.payload,b.flag FROM text_probe p LEFT JOIN text_small b ON p.k=b.k AND p.id>b.flag",
            false,
        ),
        (
            "full outer",
            "SELECT p.id,p.payload,b.flag FROM text_probe p FULL JOIN text_small b ON p.k=b.k AND p.id>b.flag",
            false,
        ),
    ] {
        let expected = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_batch_probe: true,
                disable_runtime_filter: no_rf,
                ..Default::default()
            });
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{label} baseline: {e:?}"))
                .rows
        };
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: no_rf,
            ..Default::default()
        });
        crate::execute::route::LAST_ROUTE.set(None);
        crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
        let mut actual = session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{label}: {e:?}"))
            .rows;
        let mut expected_sorted = expected.clone();
        actual.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        expected_sorted.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        assert_eq!(actual, expected_sorted, "{label}");
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector),
            "{label}"
        );
        if label == "full outer" {
            assert!(
                actual
                    .iter()
                    .any(|row| row[0] == Cell::Null && row[2] == Cell::Int(200000))
            );
        }
        if label == "IN" {
            assert!(crate::execute::route::LAST_STATS.get().2 > 0, "{label}");
        }
    }
    // Filter both leaves so the ordinary bounded planner builds the small
    // side; the first probe row has a nonmatching key and an invalid LIKE
    // workload. Its predicate error must precede hash rejection.
    let error_sql = "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.payload LIKE p.payload AND b.flag>0";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            disable_runtime_filter: true,
            ..Default::default()
        });
        session.execute(error_sql, &[], false).unwrap_err()
    };
    TEST_COLUMN_PROBE_SEEN.with(|v| v.set(0));
    let actual = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        session.execute(error_sql, &[], false).unwrap_err()
    };
    assert_eq!(
        (actual.code, &actual.message),
        (expected.code, &expected.message)
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    // Check the actual sealed-block statistics: id=0's block must be
    // excluded by the later range, while another block can still match it.
    {
        use crate::kv::ReadableDatabase;
        use crate::storage::column_engine_read::{PruneOp, PrunePredicate};
        use crate::storage::{View, column_catalog};

        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let (tenant, schema) = view.column_table("default.text_probe").unwrap().unwrap();
        let catalog =
            column_catalog::catalog_snapshot(&snapshot, tenant, schema.id.unwrap()).unwrap();
        let id = catalog
            .schema
            .columns
            .iter()
            .find(|column| column.field.name == "id")
            .unwrap();
        let zero = PrunePredicate {
            column_id: id.id,
            kind: id.field.kind.clone(),
            op: PruneOp::Eq(Cell::Int(0)),
        };
        let range = PrunePredicate {
            column_id: id.id,
            kind: id.field.kind.clone(),
            op: PruneOp::Ge(Cell::Int(1024)),
        };
        let mut pages = catalog.block_pages();
        let mut zero_blocks = 0;
        let mut later_blocks = 0;
        loop {
            let page = pages.next_page(16).unwrap();
            if page.is_empty() {
                break;
            }
            for block in page {
                if zero.may_match_block(&block, &catalog.schema) {
                    zero_blocks += 1;
                    assert!(!range.may_match_block(&block, &catalog.schema));
                }
                if range.may_match_block(&block, &catalog.schema) {
                    later_blocks += 1;
                }
            }
        }
        assert_eq!(zero_blocks, 1);
        assert!(later_blocks > 0);
        println!("prune statistics: zero_blocks={zero_blocks} later_blocks={later_blocks}");
    }
    assert!(
        !session
            .execute("SELECT p.id FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.id=1201 AND b.flag>0", &[], false)
            .unwrap()
            .rows
            .is_empty()
    );
    // A later numeric bound prunes block 0 (containing id=0's LIKE error)
    // and executes cleanly through the vector pipeline.
    let prune_error_sql = "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.payload LIKE p.payload AND p.id>=1024 AND b.flag>0";
    crate::execute::route::LAST_ROUTE.set(None);
    let pruned_rows = session.execute(prune_error_sql, &[], false).unwrap().rows;
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    assert!(pruned_rows.iter().all(|row| matches!(row.first(), Some(Cell::Int(id)) if *id >= 1024)));
    let mut expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(error_sql, &[], false).unwrap().rows
    };
    expected.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    for limit in [usize::MAX, 1024] {
        TEST_COLUMN_PROBE_BYTES.with(|v| v.set(limit));
        crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
        let mut actual = session.execute(error_sql, &[], false).unwrap().rows;
        actual.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        assert_eq!(actual, expected);
        assert!(crate::execute::route::LAST_STATS.get().2 > 0);
    }
    // Primary-key prefix lookup errors on LIKE when runtime filter is disabled
    // and short-circuits cleanly when RF filters out k=0 at early scan.
    let pk_error_sql = "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.id=0 AND p.payload LIKE p.payload AND b.flag>0";
    let pk_expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        session.execute(pk_error_sql, &[], false).unwrap_err()
    };
    assert_eq!(pk_expected.code, 1037);
    assert_eq!(pk_expected.message, "LIKE match exceeds work budget");
    crate::execute::route::LAST_ROUTE.set(None);
    let pk_rf = session.execute(pk_error_sql, &[], false).unwrap().rows;
    assert!(pk_rf.is_empty());
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    TEST_COLUMN_PROBE_BYTES.with(|v| v.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_text_probe_wide_row_is_ordered_and_not_replayed() {
    use crate::exec_guard::{ExecutionKnobs, with_knobs};
    let (engine, path) = text_probe_fixture();
    let mut session = engine.session();
    session
        .execute(
            "INSERT INTO text_probe VALUES(12000,1,repeat('w',4096))",
            &[],
            false,
        )
        .unwrap();
    let sql = "SELECT p.id,p.payload,b.flag FROM text_probe p JOIN text_small b ON p.k=b.k AND p.id>b.flag";
    let mut expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(sql, &[], false).unwrap().rows
    };
    crate::execute::route::LAST_ROUTE.set(None);
    let mut actual = session.execute(sql, &[], false).unwrap().rows;
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    expected.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    actual.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    assert_eq!(actual, expected);
    let grouped = "SELECT p.k,COUNT(p.payload) FROM text_probe p JOIN text_small b ON p.k=b.k GROUP BY p.k ORDER BY p.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(grouped, &[], false).unwrap().rows
    };
    crate::execute::route::LAST_ROUTE.set(None);
    assert_eq!(session.execute(grouped, &[], false).unwrap().rows, expected);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    let derived = "SELECT q.k,COUNT(q.payload) FROM (SELECT p.k,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k) q GROUP BY q.k ORDER BY q.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(derived, &[], false).unwrap().rows
    };
    assert_eq!(session.execute(derived, &[], false).unwrap().rows, expected);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_text_probe_cancel_after_batch_returns_1317() {
    let (engine, path) = text_probe_fixture();
    let mut session = engine.session();
    let cancel_flag = session.cancel.clone();
    crate::execute::route::TEST_READ_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |_| {
            cancel_flag.store(true, std::sync::atomic::Ordering::Release);
        }));
    });
    let err = session
        .execute(
            "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k",
            &[],
            false,
        )
        .unwrap_err();
    crate::execute::route::TEST_READ_HOOK.with(|h| *h.borrow_mut() = None);
    assert_eq!(err.code, 1317);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_single_hot_batch_cancel_and_limit() {
    let path = std::env::temp_dir().join(format!(
        "mors-hot-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE hot_probe(k INT)",
        "INSERT INTO hot_probe SELECT result FROM generate_series(1,100,1) g",
        "CREATE TABLE hot_build(k INT)",
        "INSERT INTO hot_build VALUES(1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let cancel_flag = session.cancel.clone();
    crate::execute::route::TEST_READ_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |_| {
            cancel_flag.store(true, std::sync::atomic::Ordering::Release);
        }));
    });
    let sql = "SELECT p.k FROM hot_probe p JOIN hot_build b ON p.k=b.k";
    let err = session.execute(sql, &[], false).unwrap_err();
    crate::execute::route::TEST_READ_HOOK.with(|h| *h.borrow_mut() = None);
    assert_eq!(err.code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    let rows = session
        .execute(&format!("{sql} LIMIT 1"), &[], false)
        .unwrap()
        .rows;
    assert_eq!(rows, vec![vec![Cell::Int(1)]]);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_hot_limit_precedes_later_read_failure() {
    use crate::exec_guard::{ExecutionKnobs, with_knobs};
    use crate::storage::TEST_HOT_FAIL_AFTER;
    let path = std::env::temp_dir().join(format!(
        "mors-hot-limit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE hot_tail(k INT)",
        "INSERT INTO hot_tail SELECT result FROM generate_series(1,1100,1) g",
        "CREATE TABLE hot_dimension(k INT)",
        "INSERT INTO hot_dimension VALUES(1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let base = "SELECT p.k FROM hot_tail p FULL JOIN hot_dimension b ON p.k=b.k";
    for fail_after in [3, 1024] {
        TEST_HOT_FAIL_AFTER.with(|v| v.set(fail_after));
        let expected = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_batch_probe: true,
                ..Default::default()
            });
            session
                .execute(&format!("{base} LIMIT 1"), &[], false)
                .unwrap()
                .rows
        };
        crate::execute::route::LAST_ROUTE.set(None);
        assert_eq!(
            session
                .execute(&format!("{base} LIMIT 1"), &[], false)
                .unwrap()
                .rows,
            expected
        );
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
    }
    let cancel_flag = session.cancel.clone();
    crate::execute::route::TEST_READ_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |_| {
            cancel_flag.store(true, std::sync::atomic::Ordering::Release);
        }));
    });
    let error = session.execute(base, &[], false).unwrap_err();
    crate::execute::route::TEST_READ_HOOK.with(|h| *h.borrow_mut() = None);
    assert_eq!(error.code, 1317);
    TEST_HOT_FAIL_AFTER.with(|v| v.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_wide_pair_respects_join_workspace() {
    use crate::exec_guard::{ExecutionKnobs, with_knobs};
    let (engine, path) = text_probe_fixture();
    let mut session = engine.session();
    // 1.1 MiB exceeds the production 1 MiB batch threshold so it is delivered
    // via Wide(row); under a 3 MiB total budget its live probe+pair copy
    // (~2.2 MiB) fits once the already-flushed batch buffer is not double-counted.
    let fit_len = 1126 * 1024;
    session
        .execute(
            "INSERT INTO text_probe VALUES(12000,1,?)",
            &[Cell::Text("y".repeat(fit_len))],
            false,
        )
        .unwrap();
    let fit_sql = "SELECT p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.id>=12000 AND b.flag>0 LIMIT 1";
    let fit_expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(fit_sql, &[], false).unwrap().rows
    };
    assert_eq!(fit_expected.len(), 1);
    assert!(matches!(&fit_expected[0][0], Cell::Text(value) if value.len() == fit_len));
    crate::execute::route::LAST_ROUTE.set(None);
    let fit_actual = session.execute(fit_sql, &[], false).unwrap().rows;
    assert_eq!(fit_actual, fit_expected);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    session
        .execute("DELETE FROM text_probe WHERE id=12000", &[], false)
        .unwrap();
    session
        .execute(
            "INSERT INTO text_probe VALUES(12000,1,?)",
            &[Cell::Text("x".repeat(3 * 1024 * 1024))],
            false,
        )
        .unwrap();
    let sql = "SELECT p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.id>=12000 AND b.flag>0 LIMIT 1";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(sql, &[], false).unwrap().rows
    };
    assert_eq!(expected.len(), 1);
    assert!(matches!(&expected[0][0], Cell::Text(value) if value.len() == 3 * 1024 * 1024));
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| {
        *b.borrow_mut() = Some(crate::batch::lease::Budget::new(3 * 1024 * 1024));
    });
    let err = session.execute(sql, &[], false).unwrap_err();
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| *b.borrow_mut() = None);
    assert_eq!(err.code, 1037);

    // Unmatched wide probe row in FULL OUTER JOIN must also respect the
    // probe workspace limit before NULL-padding.
    session
        .execute("DELETE FROM text_probe WHERE id=12000", &[], false)
        .unwrap();
    session
        .execute(
            "INSERT INTO text_probe VALUES(12000,0,?)",
            &[Cell::Text("z".repeat(3 * 1024 * 1024))],
            false,
        )
        .unwrap();
    let full_sql = "SELECT LENGTH(p.payload) FROM text_probe p FULL JOIN text_small b ON p.k=b.k";
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| {
        *b.borrow_mut() = Some(crate::batch::lease::Budget::new(3 * 1024 * 1024));
    });
    let full_err = session.execute(full_sql, &[], false).unwrap_err();
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| *b.borrow_mut() = None);
    assert_eq!(full_err.code, 1037);

    // Wide TEXT join key on unmatched FULL JOIN must check temp key payload
    // before cloning into HashKey.
    session
        .execute(
            "CREATE TABLE text_key_p(id INT PRIMARY KEY, k TEXT)",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE text_key_b(id INT PRIMARY KEY, k TEXT)",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO text_key_p VALUES(1,?)",
            &[Cell::Text("k".repeat(1792 * 1024))],
            false,
        )
        .unwrap();
    session
        .execute("INSERT INTO text_key_b VALUES(1,'short')", &[], false)
        .unwrap();
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| {
        *b.borrow_mut() = Some(crate::batch::lease::Budget::new(1024 * 1024));
    });
    let key_err = session
        .execute(
            "SELECT LENGTH(p.k) FROM text_key_p p FULL JOIN text_key_b b ON p.k=b.k LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| *b.borrow_mut() = None);
    assert_eq!(key_err.code, 1037);

    session
        .execute(
            "CREATE TABLE wide_build_b(id INT PRIMARY KEY, k INT, payload TEXT)",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO wide_build_b VALUES(1,0,?)",
            &[Cell::Text("w".repeat(2304 * 1024))],
            false,
        )
        .unwrap();
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| {
        *b.borrow_mut() = Some(crate::batch::lease::Budget::new(1024 * 1024));
    });
    let batch_pair_err = session
        .execute(
            "SELECT LENGTH(p.payload), LENGTH(b.payload) FROM text_probe p FULL JOIN wide_build_b b ON p.k=b.k LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    crate::execute::route::TEST_PARENT_BUDGET.with(|b| *b.borrow_mut() = None);
    assert_eq!(batch_pair_err.code, 1037);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn external_column_frames_reach_sql_group_and_match_row_spill() {
    let _legacy = crate::execute::route::with_legacy_mode();

    // The cleanup assertion examines spill files in the process temporary
    // directory. Isolate it from other tests creating spill files concurrently.
    if std::env::var_os("MORS_COLUMN_SPILL_TEST_CHILD").is_none() {
        let temp =
            std::env::temp_dir().join(format!("mors-column-spill-isolated-{}", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "join::runtime_filter_tests::external_column_frames_reach_sql_group_and_match_row_spill", "--nocapture"])
            .env("MORS_COLUMN_SPILL_TEST_CHILD", "1")
            .env("TMPDIR", &temp)
            .status()
            .unwrap();
        std::fs::remove_dir_all(temp).unwrap();
        assert!(
            status.success(),
            "isolated column spill test failed: {status}"
        );
        return;
    }
    use crate::exec_guard::{ExecutionKnobs, with_knobs};
    let path = std::env::temp_dir().join(format!(
        "mors-column-spill-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE cs_left(k INT)",
        "CREATE TABLE cs_right(k INT)",
        "INSERT INTO cs_left SELECT result FROM generate_series(1,100) g",
        "INSERT INTO cs_right SELECT result FROM generate_series(1,100) g",
        "INSERT INTO cs_left VALUES(1),(NULL)",
        "INSERT INTO cs_right VALUES(1),(NULL)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let sql =
        "SELECT l.k,COUNT(*) FROM cs_left l JOIN cs_right r ON l.k=r.k GROUP BY l.k ORDER BY l.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(sql, &[], false).unwrap()
    };
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
    crate::execute::route::LAST_ROUTE.set(None);
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    let actual = session.execute(sql, &[], false).unwrap();
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&expected.columns).unwrap()
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    assert!(crate::execute::route::LAST_STATS.get().0 > 0);
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(sql, &[], false).unwrap()
    };
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
    let residual = session.execute("SELECT l.k,COUNT(*) FROM cs_left l JOIN cs_right r ON l.k=r.k AND l.k>0 GROUP BY l.k ORDER BY l.k", &[], false).unwrap();
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(residual.rows, expected.rows);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bounded_statistics_choose_runtime_filter_or_pass() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-rf-cost-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE rf_cost_probe(k INT)",
        "CREATE TABLE rf_cost_build(k INT)",
        "INSERT INTO rf_cost_probe SELECT result FROM generate_series(1,100) g",
        "INSERT INTO rf_cost_build VALUES(7)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT p.k FROM rf_cost_probe p JOIN rf_cost_build b ON p.k=b.k";
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    let text = explain
        .rows
        .iter()
        .filter_map(|row| match &row[0] {
            Cell::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("[runtime-filter]"), "{text}");
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(7)]]);
    assert_eq!(crate::execute::route::LAST_STATS.get().2, 1);
    run(&mut session, "CREATE TABLE rf_low_ndv(k INT)");
    run(
        &mut session,
        "INSERT INTO rf_low_ndv SELECT 7 FROM generate_series(1,100) g",
    );
    let low_ndv = "SELECT p.k FROM rf_low_ndv p JOIN rf_cost_build b ON p.k=b.k";
    assert_eq!(run(&mut session, low_ndv).rows.len(), 100);
    run(&mut session, "CREATE TABLE rf_projected_ndv(v INT,k INT)");
    run(
        &mut session,
        "INSERT INTO rf_projected_ndv SELECT result,7 FROM generate_series(1,99) g",
    );
    run(
        &mut session,
        "INSERT INTO rf_projected_ndv VALUES(100,NULL)",
    );
    let projected = "SELECT p.k FROM rf_projected_ndv p JOIN rf_cost_build b ON p.k=b.k";
    assert_eq!(run(&mut session, projected).rows.len(), 99);
    run(&mut session, "CREATE TABLE rf_incomplete_ndv(k INT)");
    run(
        &mut session,
        "INSERT INTO rf_incomplete_ndv SELECT 7 FROM generate_series(1,1025) g",
    );
    let incomplete = "SELECT p.k FROM rf_incomplete_ndv p JOIN rf_cost_build b ON p.k=b.k";
    assert_eq!(run(&mut session, incomplete).rows.len(), 1025);
    run(
        &mut session,
        "INSERT INTO rf_cost_build SELECT result FROM generate_series(1,20) g",
    );
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    let text = explain
        .rows
        .iter()
        .filter_map(|row| match &row[0] {
            Cell::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("HashJoin"), "{text}");
    assert_eq!(run(&mut session, sql).rows.len(), 21);
    run(&mut session, "CREATE TABLE rf_cost_duplicates(k INT)");
    run(
        &mut session,
        "INSERT INTO rf_cost_duplicates SELECT 7 FROM generate_series(1,21) g",
    );
    run(&mut session, "INSERT INTO rf_cost_duplicates VALUES(NULL)");
    let duplicates = "SELECT p.k FROM rf_cost_probe p JOIN rf_cost_duplicates b ON p.k=b.k";
    let plan = run(&mut session, &format!("EXPLAIN {duplicates}"));
    assert!(!plan.rows.is_empty());
    assert_eq!(
        run(&mut session, duplicates).rows,
        vec![vec![Cell::Int(7)]; 21]
    );
    println!("non-primary integer plan: 1/100 IN; 21/100 PASS; actual rows 1 and 21");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

/// Seal hot rows in 1000-row slices. Maintenance's 4096-row threshold would
/// put the 2020 and 2030 dates in one block, and a mixed zone cannot be
/// rejected. Row ids increase with insert order, so each slice stays inside
/// one date when the caller stopped maintenance before loading.
fn seal_column_table(engine: &Engine, table_name: &str) {
    use crate::kv::ReadableDatabase;
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use crate::storage::{View, column_mvcc};

    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(table_name).unwrap();
    drop(_access);
    drop(snapshot);
    loop {
        match try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1000,
            1024 * 1024,
            SealBudget {
                max_rows: 1000,
                max_bytes: 1024 * 1024,
                max_blocks: 64,
            },
        )
        .unwrap()
        {
            Some(column_mvcc::CommitOutcome::Committed(_)) => {}
            None => break,
            Some(
                column_mvcc::CommitOutcome::Rejected(error)
                | column_mvcc::CommitOutcome::Unknown(error),
            ) => panic!("seal {table_name} failed: {error}"),
        }
    }
}

#[test]
fn date_runtime_filter_prunes_blocks_and_preserves_join_semantics() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-rf-date-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    // Stop before the load. The default sealer would pack the first 4096
    // rows, crossing from 2020 into 2030, into one unprunable block.
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE rf_date_probe(k DATE, v INT)",
        "CREATE TABLE rf_date_build(k DATE, v INT)",
        "CREATE TABLE rf_date_dim(v INT)",
        "INSERT INTO rf_date_probe SELECT CAST('2020-01-01' AS DATE),result FROM generate_series(1,3000) g",
        "INSERT INTO rf_date_probe SELECT CAST('2030-01-01' AS DATE),result FROM generate_series(1,3000) g",
        "INSERT INTO rf_date_probe VALUES(NULL,7)",
        "INSERT INTO rf_date_build VALUES('2030-01-01',2998),('2030-01-01',2999),(NULL,0)",
        "INSERT INTO rf_date_dim VALUES(2998),(2999)",
    ] {
        run(&mut session, sql);
    }
    // Hot rows have no block range. Seal the probe so the DATE runtime
    // filter can skip the 2020 blocks from published column statistics.
    seal_column_table(&engine, "default.rf_date_probe");
    let sql = "SELECT p.v,b.v FROM rf_date_probe p JOIN rf_date_build b ON p.k=b.k AND p.v>b.v JOIN rf_date_dim d ON b.v=d.v";
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    assert!(
        explain
            .rows
            .iter()
            .any(|row| matches!(&row[0], Cell::Text(line) if line.contains("HashJoin")))
    );
    crate::execute::route::LAST_ROUTE.set(None);
    let rows = run(&mut session, sql).rows;
    assert_eq!(rows.len(), 3);
    assert!(rows.contains(&vec![Cell::Int(2999), Cell::Int(2998)]));
    assert!(rows.contains(&vec![Cell::Int(3000), Cell::Int(2998)]));
    assert!(rows.contains(&vec![Cell::Int(3000), Cell::Int(2999)]));
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    crate::exec_guard::reset_stats();
    let outer = run(
        &mut session,
        "SELECT COUNT(*) FROM rf_date_probe p LEFT JOIN rf_date_build b ON p.k=b.k",
    );
    assert_eq!(outer.rows, vec![vec![Cell::Int(9001)]]);
    assert_eq!(crate::exec_guard::snapshot_stats().blocks_pruned, 0);
    run(&mut session, "BEGIN");
    run(
        &mut session,
        "INSERT INTO rf_date_build VALUES('2020-01-01',2999)",
    );
    assert_eq!(run(&mut session, sql).rows.len(), 4);
    run(&mut session, "ROLLBACK");
    assert_eq!(run(&mut session, sql).rows.len(), 3);
    run(&mut session, "BEGIN");
    run(&mut session, "DELETE FROM rf_date_build");
    run(
        &mut session,
        "INSERT INTO rf_date_build VALUES('2019-01-01',1),('2040-01-01',2),(NULL,3)",
    );
    let gap = "SELECT p.v FROM rf_date_probe p JOIN rf_date_build b ON p.k=b.k";
    assert!(run(&mut session, gap).rows.is_empty());
    run(&mut session, "DELETE FROM rf_date_build");
    run(&mut session, "INSERT INTO rf_date_build VALUES(NULL,3)");
    crate::execute::route::LAST_ROUTE.set(None);
    assert!(run(&mut session, gap).rows.is_empty());
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    run(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn derived_group_consumes_join_chain_batches() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-derived-join-group-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for sql in [
        "CREATE TABLE dj_probe(k INT, d DATE, a DECIMAL(12,2))",
        "INSERT INTO dj_probe SELECT result,CAST('1996-02-03' AS DATE),CAST(10 AS DECIMAL(12,2)) FROM generate_series(1,2500,1) g",
        "CREATE TABLE dj_build(k INT, f INT, label TEXT)",
        "INSERT INTO dj_build VALUES(1,1,'x'),(1,1,'x'),(2,1,NULL),(2,1,NULL),(3,2,'x'),(NULL,1,'unused')",
        "CREATE TABLE dj_dim(f INT)",
        "INSERT INTO dj_dim VALUES(1),(2)",
    ] {
        run(&mut session, sql);
    }
    let query = "SELECT q.label,q.yr,COUNT(*),COUNT(DISTINCT q.value),SUM(q.value) FROM (SELECT b.label,EXTRACT(YEAR FROM p.d) AS yr,p.a*2 AS value FROM dj_probe p JOIN dj_build b ON p.k=b.k AND p.k>=b.f JOIN dj_dim d ON b.f=d.f WHERE p.k>=2) q GROUP BY q.label,q.yr ORDER BY q.label LIMIT 2";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, query).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    BATCH_DERIVED_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
    let actual = run(&mut session, query).rows;
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 2);
    assert_eq!(actual[0][0], Cell::Null);
    assert_eq!(actual[0][2], Cell::Int(2));
    let trace = BATCH_DERIVED_TRACE.with(|trace| *trace.borrow());
    assert!(trace.1 > 0 && trace.2 > 0 && trace.3 > 0, "{trace:?}");
    let direct = "SELECT q.label,COUNT(*) FROM (SELECT b.label FROM dj_probe p JOIN dj_build b ON p.k=b.k AND p.d IS NOT NULL JOIN dj_dim d ON b.f=d.f) q GROUP BY q.label ORDER BY q.label";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let direct_expected = run(&mut session, direct).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    BATCH_DIRECT_MATCH_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, direct).rows, direct_expected);
    assert!(BATCH_DIRECT_MATCH_TRACE.with(|trace| trace.get()) > 0);
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO dj_build VALUES(4,1,'x')");
    BATCH_DERIVED_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(run(&mut session, query).rows[1][2], Cell::Int(2));
    assert_eq!(
        BATCH_DERIVED_TRACE.with(|trace| *trace.borrow()),
        (0, 0, 0, 0)
    );
    run(&mut session, "ROLLBACK");
    let unsupported = "SELECT q.label,COUNT(*) FROM (SELECT UPPER(b.label) AS label FROM dj_probe p JOIN dj_build b ON p.k=b.k JOIN dj_dim d ON b.f=d.f WHERE p.k>=2) q GROUP BY q.label ORDER BY q.label";
    BATCH_DERIVED_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
    BATCH_DERIVED_FALLBACK_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, unsupported).rows.len(), 2);
    assert_eq!(BATCH_DERIVED_TRACE.with(|trace| trace.borrow().2), 0);
    assert_eq!(BATCH_DERIVED_FALLBACK_TRACE.with(|trace| trace.get()), 1);
    let overflow = "SELECT q.label,SUM(q.v) FROM (SELECT b.label,p.k+9223372036854775807 AS v FROM dj_probe p JOIN dj_build b ON p.k=b.k JOIN dj_dim d ON b.f=d.f WHERE p.k>=2) q GROUP BY q.label";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected_error = session.execute(overflow, &[], false).unwrap_err();
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    let actual_error = session.execute(overflow, &[], false).unwrap_err();
    assert_eq!(actual_error.code, expected_error.code);
    run(&mut session, "CREATE TABLE dj_budget(k INT,v INT)");
    run(
        &mut session,
        "INSERT INTO dj_budget SELECT 1,result FROM generate_series(1,10000,1) g",
    );
    run(&mut session, "CREATE TABLE dj_one(k INT)");
    run(&mut session, "INSERT INTO dj_one VALUES(1)");
    BATCH_DERIVED_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
    BATCH_DERIVED_FALLBACK_TRACE.with(|trace| trace.set(0));
    let groups = run(&mut session, "SELECT q.v,COUNT(DISTINCT q.v) FROM (SELECT p.v FROM dj_budget p JOIN dj_one b ON p.k=b.k) q GROUP BY q.v").rows;
    assert_eq!(groups.len(), 10000);
    assert!(groups.iter().all(|row| row[1] == Cell::Int(1)));
    assert!(BATCH_DERIVED_TRACE.with(|trace| trace.borrow().2) > 0);
    assert_eq!(BATCH_DERIVED_FALLBACK_TRACE.with(|trace| trace.get()), 1);
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn join_group_pass_reaches_two_parent_batch_probes() {
    let _legacy = crate::execute::route::with_legacy_mode();

    use crate::exec_guard::{ExecutionKnobs, with_knobs};

    let path = std::env::temp_dir().join(format!(
        "mors-join-chain-pass-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE cp_fact(k INT, j INT, v INT)",
        "INSERT INTO cp_fact SELECT result,result,result FROM generate_series(1,2000) g",
        "INSERT INTO cp_fact VALUES (1,1,1),(NULL,1,1),(1,NULL,1),(1,9,1),(1,1,9)",
        "CREATE TABLE cp_a(k INT, j INT)",
        "INSERT INTO cp_a VALUES (1,1),(1,1),(2,2),(NULL,1)",
        "CREATE TABLE cp_b(k INT)",
        "INSERT INTO cp_b VALUES (1),(1),(2),(NULL)",
        "CREATE TABLE cp_c(k INT)",
        "INSERT INTO cp_c VALUES (1),(1),(2),(NULL)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT f.k,COUNT(*),SUM(f.v) FROM cp_fact f JOIN cp_a a ON f.k=a.k AND f.j=a.j AND f.v>=a.k JOIN cp_b b ON f.k=b.k JOIN cp_c c ON f.k=c.k GROUP BY f.k ORDER BY f.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            disable_batch_probe: true,
            ..Default::default()
        });
        run(&mut session, sql)
    };
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    BATCH_DERIVED_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
    DIRECT_BOUNDARY.with(|trace| {
        *trace.borrow_mut() = DirectBoundaryTrace {
            enabled: true,
            ..Default::default()
        };
    });
    let actual = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        run(&mut session, sql)
    };
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&expected.columns).unwrap()
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    DIRECT_BOUNDARY.with(|trace| *trace.borrow_mut() = DirectBoundaryTrace::default());
    let selective = "SELECT f.k,COUNT(*),SUM(f.v) FROM cp_fact f JOIN cp_a a ON f.k=a.k JOIN cp_b b ON f.j=b.k JOIN cp_c c ON f.v=c.k GROUP BY f.k ORDER BY f.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            disable_batch_probe: true,
            ..Default::default()
        });
        run(&mut session, selective)
    };
    let actual = run(&mut session, selective);
    assert_eq!(actual.rows, expected.rows);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn join_group_pass_uses_integer_leaf_batches_without_runtime_filter() {
    use crate::exec_guard::{ExecutionKnobs, with_knobs};

    let path = std::env::temp_dir().join(format!(
        "mors-join-pass-batch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for sql in [
        "CREATE TABLE pb_probe(unused INT, k INT, j BIGINT, v INT)",
        "INSERT INTO pb_probe SELECT 0,result,result,result FROM generate_series(1,2000) g",
        "INSERT INTO pb_probe VALUES(0,NULL,1,1),(0,1,NULL,1),(0,1,1,99)",
        "CREATE TABLE pb_build(k INT, j BIGINT, label TEXT)",
        "INSERT INTO pb_build VALUES(1,1,'a'),(1,1,'a'),(2,2,'b'),(NULL,1,'n')",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT b.label,COUNT(*),SUM(p.v),ANY_VALUE(p.v) FROM pb_probe p JOIN pb_build b ON p.k=b.k AND p.j=b.j AND p.v>=b.k GROUP BY b.label ORDER BY b.label";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            disable_batch_probe: true,
            ..Default::default()
        });
        run(&mut session, sql)
    };
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    RUNTIME_FILTER_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
    let actual = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        run(&mut session, sql)
    };
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&expected.columns).unwrap()
    );
    assert!(RUNTIME_FILTER_TRACE.with(|trace| trace.borrow().2) > 0);
    assert!(BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn join_group_consumes_matched_columns_and_keeps_fallbacks() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-join-group-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for sql in [
        "CREATE TABLE jg_probe(k INT, v INT)",
        "INSERT INTO jg_probe SELECT result,result FROM generate_series(0,2499,1) g",
        "INSERT INTO jg_probe VALUES(NULL,2)",
        "CREATE TABLE jg_build(k INT, flag INT, label TEXT)",
        "INSERT INTO jg_build VALUES(1,1,'x'),(1,1,'x'),(2,1,NULL),(2,1,NULL),(3,2,'x'),(NULL,1,'x')",
        "CREATE TABLE jg_dim(flag INT)",
        "INSERT INTO jg_dim VALUES(1),(2)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT b.label,COUNT(*),COUNT(DISTINCT p.v),SUM(p.v) FROM jg_probe p JOIN jg_build b ON p.k=b.k AND p.v>=b.flag WHERE p.v>b.flag GROUP BY b.label ORDER BY b.label LIMIT 2";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, sql).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, sql).rows, expected);
    assert_eq!(
        expected,
        vec![
            vec![Cell::Null, Cell::Int(2), Cell::Int(1), Cell::Int(4)],
            vec![
                Cell::Text("x".into()),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(3)
            ]
        ]
    );
    let chained = "SELECT b.label,COUNT(*),COUNT(DISTINCT p.v),SUM(p.v) FROM jg_probe p JOIN (jg_build b JOIN jg_dim d ON b.flag=d.flag) ON p.k=b.k AND p.v>=b.flag WHERE p.v>b.flag GROUP BY b.label ORDER BY b.label LIMIT 2";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let chained_expected = run(&mut session, chained).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    assert_eq!(run(&mut session, chained).rows, chained_expected);
    assert_eq!(chained_expected, expected);
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO jg_build VALUES(4,1,'x')");
    assert_eq!(run(&mut session, sql).rows[1][1], Cell::Int(2));
    run(&mut session, "ROLLBACK");
    assert_eq!(run(&mut session, sql).rows, expected);
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn join_group_budget_retries_external_aggregate() {
    let path = std::env::temp_dir().join(format!(
        "mors-join-group-budget-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for sql in [
        "CREATE TABLE jgb_probe(k INT, v INT)",
        "INSERT INTO jgb_probe SELECT 1,result FROM generate_series(1,10000,1) g",
        "CREATE TABLE jgb_build(k INT, flag INT)",
        "INSERT INTO jgb_build VALUES(1,0)",
    ] {
        run(&mut session, sql);
    }
    crate::execute::route::LAST_ROUTE.set(None);
    let rows = run(&mut session, "SELECT p.v,COUNT(DISTINCT p.v) FROM jgb_probe p JOIN jgb_build b ON p.k=b.k WHERE p.v>b.flag GROUP BY p.v").rows;
    assert_eq!(rows.len(), 10000);
    assert!(rows.iter().all(|row| row[1] == Cell::Int(1)));
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    run(&mut session, "CREATE TABLE jgb_semi(k INT, flag INT)");
    run(&mut session, "INSERT INTO jgb_semi VALUES(1,1),(1,2)");
    crate::execute::route::LAST_ROUTE.set(None);
    let rows = run(&mut session, "SELECT p.v,COUNT(DISTINCT p.v) FROM jgb_probe p JOIN jgb_build b ON p.k=b.k WHERE EXISTS(SELECT 1 FROM jgb_semi s WHERE s.k=p.k AND s.flag>b.flag) GROUP BY p.v").rows;
    assert_eq!(rows.len(), 10000);
    assert!(rows.iter().all(|row| row[1] == Cell::Int(1)));
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn external_join_feeds_bounded_mark_group_batches() {
    let path = std::env::temp_dir().join(format!(
        "mors-batch-spill-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for sql in [
        "CREATE TABLE sb_left(k INT)",
        "CREATE TABLE sb_right(k INT)",
        "CREATE TABLE sb_mark(grp INT,k INT)",
        "INSERT INTO sb_left SELECT result FROM generate_series(1,100) g",
        "INSERT INTO sb_right SELECT result FROM generate_series(1,100) g",
        "INSERT INTO sb_mark VALUES(1,1),(1,1),(2,2),(3,NULL)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT l.k,COUNT(*) FROM sb_left l JOIN sb_right r ON l.k=r.k WHERE l.k NOT IN (SELECT m.k FROM sb_mark m WHERE m.grp=r.k) GROUP BY l.k";
    let expected = run(&mut session, sql).rows;
    assert_eq!(expected.len(), 97);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    BATCH_SPILL_TRACE.with(|trace| trace.set(0));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
    let rows = run(&mut session, sql).rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(rows.len(), expected.len());
    for row in &expected {
        assert!(rows.contains(row), "missing {row:?}");
    }
    assert!(BATCH_SPILL_TRACE.with(|trace| trace.get()) > 0);
    assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get()), 0);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    TEST_SPILL_BATCH_LIMIT.with(|limit| limit.set(4096));
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    let multiple = run(&mut session, sql).rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    TEST_SPILL_BATCH_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(multiple.len(), expected.len());
    for row in &expected {
        assert!(multiple.contains(row), "missing {row:?}");
    }
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 1);
    // Force the bounded gather to reject an oversized row. The aggregate has
    // emitted nothing, so it can rerun the existing external row path safely.
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    TEST_SPILL_BATCH_LIMIT.with(|limit| limit.set(1));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
    let fallback = run(&mut session, sql).rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    TEST_SPILL_BATCH_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(fallback.len(), expected.len());
    for row in &expected {
        assert!(fallback.contains(row), "missing {row:?}");
    }
    assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get()), 1);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn signed_batch_probe_materializes_only_hits_and_falls_back() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-batch-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE bp_probe(k INT, payload INT)",
        "INSERT INTO bp_probe SELECT result,result FROM generate_series(0,2499,1) g",
        "INSERT INTO bp_probe VALUES(NULL,9)",
        "CREATE TABLE bp_build(k INT, flag INT)",
        "INSERT INTO bp_build VALUES(1,1),(1,1),(2,1),(NULL,1)",
        "CREATE TABLE bp_text(k INT, payload TEXT)",
        "INSERT INTO bp_text SELECT result,'abc' FROM generate_series(0,2499,1) g",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1 ORDER BY p.k";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let baseline = run(&mut session, sql).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    crate::execute::route::LAST_ROUTE.set(None);
    let actual = run(&mut session, sql).rows;
    assert_eq!(actual, baseline);
    assert_eq!(actual, vec![vec![Cell::Int(2)]]);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    let filtered = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE p.payload>1 AND b.flag=1 ORDER BY p.k";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, filtered).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    crate::execute::route::LAST_ROUTE.set(None);
    assert_eq!(run(&mut session, filtered).rows, expected);
    assert_eq!(expected, vec![vec![Cell::Int(2)]]);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    let duplicates = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE p.payload<2 AND b.flag=1 ORDER BY p.k";
    assert_eq!(
        run(&mut session, duplicates).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );

    // Projection compaction changes the position of k and amount relative to
    // the storage batch; DECIMAL filtering must still use the right column.
    for sql in [
        "CREATE TABLE bp_projected(unused INT, k INT, amount DECIMAL(12,2))",
        "INSERT INTO bp_projected SELECT 42,result,CAST(result AS DECIMAL(12,2)) FROM generate_series(0,2499,1) g",
    ] {
        run(&mut session, sql);
    }
    let decimal = "SELECT p.k FROM bp_projected p JOIN bp_build b ON p.k=b.k WHERE p.amount>1.50 AND b.flag=1 ORDER BY p.k";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, decimal).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    assert_eq!(run(&mut session, decimal).rows, expected);
    assert_eq!(expected, vec![vec![Cell::Int(2)]]);
    let decimal_integer = "SELECT p.k FROM bp_projected p JOIN bp_build b ON p.k=b.k WHERE p.amount>1 AND b.flag=1 ORDER BY p.k";
    assert_eq!(run(&mut session, decimal_integer).rows, expected);

    run(&mut session, "INSERT INTO bp_probe VALUES(2,NULL)");
    let null_filter = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE p.payload IS NULL AND b.flag=1";
    assert_eq!(
        run(&mut session, null_filter).rows,
        vec![vec![Cell::Int(2)]]
    );

    // Composite keys keep NULLs out of the hash table, preserve duplicate
    // build rows, and still evaluate the complete residual predicate.
    for sql in [
        "CREATE TABLE bp_multi(k INT, x DOUBLE, u BIGINT UNSIGNED, d DATE, payload INT)",
        "INSERT INTO bp_multi SELECT result,result,result,date '1994-01-01',result FROM generate_series(0,2499,1) g",
        "INSERT INTO bp_multi VALUES(2,NULL,2,'1994-01-01',2),(NULL,2,2,'1994-01-01',2),(2,2,NULL,'1994-01-01',2),(2,2,2,NULL,2)",
        "CREATE TABLE bp_multi_build(k INT, x DOUBLE, u BIGINT UNSIGNED, d DATE, flag INT)",
        "INSERT INTO bp_multi_build VALUES(1,1,1,'1994-01-01',1),(1,1,1,'1994-01-01',1),(2,2,2,'1994-01-01',1),(2,NULL,2,'1994-01-01',1),(NULL,2,2,'1994-01-01',1),(2,2,NULL,'1994-01-01',1),(2,2,2,NULL,1)",
    ] {
        run(&mut session, sql);
    }
    let multi = "SELECT p.k FROM bp_multi p JOIN bp_multi_build b ON p.k=b.k AND p.x=b.x AND p.u=b.u AND p.d=b.d AND p.payload>=b.flag WHERE b.flag=1 ORDER BY p.k";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, multi).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    assert_eq!(run(&mut session, multi).rows, expected);
    assert_eq!(
        expected,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );

    assert_eq!(
        run(
            &mut session,
            "SELECT p.payload FROM bp_text p JOIN bp_build b ON p.k=b.k WHERE b.flag=1"
        )
        .rows,
        vec![vec![Cell::Text("abc".into())]; 3]
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    // String keys and payloads use the same equality and NULL rules, and
    // child JOIN results feed typed key batches into the next JOIN.
    for sql in [
        "INSERT INTO bp_text VALUES(2,NULL),(NULL,'abc')",
        "CREATE TABLE bp_text_build(k INT, label TEXT, flag INT)",
        "INSERT INTO bp_text_build VALUES(1,'abc',1),(1,'abc',1),(2,'abc',1),(2,NULL,1),(NULL,'abc',1)",
    ] {
        run(&mut session, sql);
    }
    let text_multi = "SELECT p.k,p.payload FROM bp_text p JOIN bp_text_build b ON p.k=b.k AND p.payload=b.label AND p.k>=b.flag JOIN bp_build c ON c.k=p.k WHERE b.flag=1 AND c.flag=1 ORDER BY p.k,p.payload";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, text_multi).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    assert_eq!(run(&mut session, text_multi).rows, expected);
    assert_eq!(
        expected,
        vec![
            vec![Cell::Int(1), Cell::Text("abc".into())],
            vec![Cell::Int(1), Cell::Text("abc".into())],
            vec![Cell::Int(1), Cell::Text("abc".into())],
            vec![Cell::Int(1), Cell::Text("abc".into())],
            vec![Cell::Int(2), Cell::Text("abc".into())],
        ]
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    // A complete but large text scan must also succeed under the unified executor.
    run(
        &mut session,
        "CREATE TABLE bp_large_text(k INT, payload TEXT)",
    );
    run(
        &mut session,
        "INSERT INTO bp_large_text SELECT result,repeat('x',20000) FROM generate_series(0,99,1) g",
    );
    assert_eq!(run(&mut session, "SELECT length(p.payload) FROM bp_large_text p JOIN bp_build b ON p.k=b.k WHERE b.flag=1").rows,
        vec![vec![Cell::Int(20000)]; 3]);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    // Preserve both unmatched sides when a hash key exists but its residual
    // rejects the candidate, and retain NULLs and duplicate matches.
    for mode in ["LEFT", "RIGHT", "FULL"] {
        let sql = format!(
            "SELECT b.k,t.k FROM bp_build b {mode} JOIN bp_text_build t ON b.k=t.k AND t.label='abc' AND b.flag<=t.flag ORDER BY b.k,t.k"
        );
        BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
        let expected = run(&mut session, &sql).rows;
        BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
        assert_eq!(run(&mut session, &sql).rows, expected);
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector),
            "{mode}"
        );
    }

    // Individual writes leave the Rocks row layout unsealed, as in an older
    // database without derived column blocks.
    run(&mut session, "CREATE TABLE bp_legacy(k INT, payload INT)");
    for value in 0..100 {
        run(
            &mut session,
            &format!("INSERT INTO bp_legacy VALUES({value},{value})"),
        );
    }
    assert_eq!(
        run(&mut session, "SELECT p.k FROM bp_legacy p JOIN bp_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );

    {
        let fields = (0..20)
            .map(|i| format!("v{i} INT"))
            .collect::<Vec<_>>()
            .join(",");
        let values = std::iter::repeat_n("result", 21)
            .collect::<Vec<_>>()
            .join(",");
        run(
            &mut session,
            &format!("CREATE TABLE bp_wide(k INT,{fields})"),
        );
        run(
            &mut session,
            &format!("INSERT INTO bp_wide SELECT {values} FROM generate_series(0,99,1) g"),
        );
        BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
        let rows = run(
            &mut session,
            "SELECT p.* FROM bp_wide p JOIN bp_build b ON p.k=b.k AND p.v0>b.flag WHERE b.flag=1",
        )
        .rows;
        assert_eq!(rows, vec![vec![Cell::Int(2); 21]]);
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
        println!("wide integer projection: vector join path");
    }

    // Write transactions retain transactional visibility and see their own changes.
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO bp_build VALUES(3,1)");
    assert_eq!(
        run(&mut session, sql).rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    run(&mut session, "ROLLBACK");
    assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(2)]]);

    assert_eq!(
        run(
            &mut session,
            "SELECT COUNT(*) FROM bp_probe p LEFT JOIN bp_build b ON p.k=b.k"
        )
        .rows,
        vec![vec![Cell::Int(2503)]]
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_runtime_filter_drop_in_pass_and_outer() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-runtime-filter-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE rf_probe(k INT, payload INT)",
        "INSERT INTO rf_probe SELECT result,result FROM generate_series(0,19999,1) g",
        "INSERT INTO rf_probe VALUES(NULL,42)",
        "CREATE TABLE rf_build(k INT, flag INT)",
        "INSERT INTO rf_build VALUES(1,1),(1,1),(2,1),(NULL,1)",
    ] {
        run(&mut session, sql);
    }
    let check = |session: &mut crate::engine::Session, sql: &str| {
        crate::execute::route::LAST_ROUTE.set(None);
        crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
        let rows = run(session, sql).rows;
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
        (rows, crate::execute::route::LAST_STATS.get())
    };
    let (rows, stats) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=0",
    );
    assert!(rows.is_empty());
    let _ = stats;
    let (rows, stats) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(2)]]);
    assert!(stats.2 > 0);
    let (rows, stats) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows.len(), 3);
    assert!(stats.2 > 0);
    let (rows, stats) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k<b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(4)]]);
    assert_eq!(stats.2, 0);
    for sql in [
        "CREATE TABLE rf_decimal_probe(k DECIMAL(10,2))",
        "INSERT INTO rf_decimal_probe VALUES(1.00),(NULL)",
        "CREATE TABLE rf_decimal_build(k DECIMAL(10,2))",
        "INSERT INTO rf_decimal_build VALUES(1.00),(NULL)",
    ] {
        run(&mut session, sql);
    }
    let (rows, _stats) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_decimal_probe p JOIN rf_decimal_build b ON p.k=b.k",
    );
    assert_eq!(rows, vec![vec![Cell::Int(1)]]);
    let (rows, stats) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p LEFT JOIN rf_build b ON p.k=b.k AND b.flag=0",
    );
    assert_eq!(rows, vec![vec![Cell::Int(20001)]]);
    assert_eq!(stats.2, 0);
    run(&mut session, "DELETE FROM rf_build");
    run(&mut session, "INSERT INTO rf_build VALUES(NULL,1)");
    let (rows, _stats) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert!(rows.is_empty());
    run(&mut session, "DELETE FROM rf_build");
    run(
        &mut session,
        "INSERT INTO rf_build SELECT result,1 FROM generate_series(0,9999,1) g",
    );
    let (rows, stats) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(10000)]]);
    assert!(stats.2 > 0);
    run(&mut session, "INSERT INTO rf_build VALUES(10000,1)");
    let (rows, stats) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(10001)]]);
    assert!(stats.2 > 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn direct_boundary_sql_probe() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!("mors-direct-boundary-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for sql in [
        "CREATE TABLE db_probe(k INT, d DATE, a DECIMAL(12,2), label TEXT)",
        "INSERT INTO db_probe VALUES(-7,'1996-02-03',-12.30,'long text payload beyond inline'),(NULL,'1996-02-03',-12.30,'null')",
        "CREATE TABLE db_build(k INT, f INT)",
        "INSERT INTO db_build SELECT -7,1 FROM generate_series(1,1100) g",
        "INSERT INTO db_build VALUES(-7,NULL)",
        "CREATE TABLE db_dim(f INT, pad TEXT)",
        "INSERT INTO db_dim VALUES(1,'dim'),(NULL,'null')",
    ] {
        run(&mut session, sql);
    }
    let cascade_sql = "SELECT q.label,q.d,q.a,COUNT(*) FROM (SELECT p.label,p.d,p.a FROM db_probe p JOIN db_build b ON p.k=b.k JOIN db_dim d ON b.f=d.f) q GROUP BY q.label,q.d,q.a ORDER BY q.label";
    let sql = "SELECT q.label,q.d,q.a,COUNT(*) FROM (SELECT p.label,p.d,p.a FROM db_probe p JOIN db_build b ON p.k=b.k AND p.k<7 JOIN db_dim d ON b.f=d.f) q GROUP BY q.label,q.d,q.a ORDER BY q.label";
    BATCH_PROBE_DISABLED.with(|v| v.set(true));
    let expected = run(&mut session, sql).rows;
    BATCH_PROBE_DISABLED.with(|v| v.set(false));
    let configure = |allowance, action| {
        DIRECT_BOUNDARY.with(|slot| {
            *slot.borrow_mut() = DirectBoundaryTrace {
                enabled: true,
                allowance,
                action,
                ..Default::default()
            };
        })
    };
    configure(None, 0);
    CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, cascade_sql).rows, expected);
    assert!(CASCADE_CREATED_TRACE.with(|trace| trace.get()) > 0);
    DIRECT_BOUNDARY.with(|slot| {
        let trace = slot.borrow();
        assert_eq!(trace.directions, vec![(true, 5, 0)]);
        assert_eq!(trace.charges.len(), 1100);
        assert_eq!(trace.null_probe_keys, 0);
        assert_eq!(trace.delivered, vec![1024, 76]);
    });
    configure(None, 0);
    let result = run(&mut session, sql).rows;
    assert_eq!(result, expected);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].last(), Some(&Cell::Int(1100)));
    let charge = DIRECT_BOUNDARY.with(|slot| {
        let t = slot.borrow();
        println!(
            "directions={:?}, charge={:?}, delivered={:?}",
            t.directions,
            t.charges.first(),
            t.delivered
        );
        assert_eq!(t.directions, vec![(true, 5, 0)]);
        assert_eq!(t.charges.len(), 1100);
        assert_eq!(t.null_probe_keys, 1);
        assert_eq!(t.charges, t.old_charges);
        assert_eq!(t.delivered, vec![1024, 76]);
        t.charges[0]
    });
    configure(Some(charge), 0);
    assert_eq!(run(&mut session, sql).rows, expected);
    DIRECT_BOUNDARY.with(|slot| {
        let t = slot.borrow();
        assert_eq!(t.charges, t.old_charges);
        assert_eq!(t.charges.len(), 1100);
        assert_eq!(t.delivered, vec![1; 1100]);
    });
    configure(Some(charge - 1), 0);
    assert_eq!(run(&mut session, sql).rows, expected);
    DIRECT_BOUNDARY.with(|slot| {
        let t = slot.borrow();
        assert_eq!(t.charges.len(), 1);
        assert!(t.delivered.is_empty());
    });
    configure(Some(charge), 1);
    let stopped = run(&mut session, sql).rows;
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].last(), Some(&Cell::Int(1)));
    DIRECT_BOUNDARY.with(|slot| {
        let t = slot.borrow();
        assert_eq!(t.delivered, vec![1]);
        assert_eq!(t.charges.len(), 2);
    });
    configure(Some(charge), 2);
    let err = session.execute(sql, &[], false).unwrap_err();
    assert_eq!(err.code, 1317);
    DIRECT_BOUNDARY.with(|slot| {
        let t = slot.borrow();
        assert_eq!(t.delivered, vec![1]);
        assert_eq!(t.charges.len(), 2);
    });
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    let right_subtree_sql = "SELECT q.label,COUNT(*) FROM (SELECT p.label FROM db_dim d JOIN (db_probe p JOIN db_build b ON p.k=b.k) ON d.f=b.f) q GROUP BY q.label";
    BATCH_PROBE_DISABLED.with(|v| v.set(true));
    let right_expected = run(&mut session, right_subtree_sql).rows;
    BATCH_PROBE_DISABLED.with(|v| v.set(false));
    configure(None, 0);
    DIRECT_BOUNDARY.with(|slot| slot.borrow_mut().force_right_subtree_probe = true);
    assert_eq!(run(&mut session, right_subtree_sql).rows, right_expected);
    DIRECT_BOUNDARY.with(|slot| {
        let trace = slot.borrow();
        println!(
            "forced right subtree probe directions={:?}",
            trace.directions
        );
        assert!(
            trace
                .directions
                .iter()
                .any(|&(right, probe, build)| !right && probe != build)
        );
        assert_eq!(trace.charges.len(), 1100);
        assert_eq!(trace.charges, trace.old_charges);
    });
    DIRECT_BOUNDARY.with(|slot| *slot.borrow_mut() = DirectBoundaryTrace::default());
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
