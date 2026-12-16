use crate::engine::Engine;
use crate::types::*;
use std::sync::atomic::AtomicBool;

#[test]
fn fixed_decimal_hash_keys_follow_numeric_equality() {
    let key = |value: &str| crate::join::hash_key(&[Cell::Decimal(value.into())], &[0]).unwrap();
    assert!(key("1.00") == key("1.0"));
    assert!(key("-0.00") == key("0"));
    assert!(key("-12.340") == key("-12.34"));
    assert!(key("1.01") != key("1.10"));
    for left in ["-12.340", "-0.00", "0", "0.001", "1.00", "1.10"] {
        for right in ["-12.34", "0.0", "0.0010", "1", "1.1", "9.99"] {
            let a = Cell::Decimal(left.into());
            let b = Cell::Decimal(right.into());
            assert_eq!(
                key(left) == key(right),
                crate::expr::compare(&a, &b).unwrap() == std::cmp::Ordering::Equal,
                "{left} / {right}"
            );
        }
    }
    assert!(
        key("1234567890123456789012345678901234567890")
            == Some(crate::join::HashKey::Scalar(
                crate::keys::EqualityKey::Decimal(
                    "1234567890123456789012345678901234567890".into()
                )
            ))
    );
}

#[test]
fn large_three_way_join_matches_forced_binary_spill() {
    let path = std::env::temp_dir().join(format!(
        "mors-r18-join-{}-{}",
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
        "CREATE TABLE r18_probe(k INT, payload TEXT)",
        "CREATE TABLE r18_build(k INT)",
        "CREATE TABLE r18_dim(k INT)",
        "INSERT INTO r18_build SELECT result FROM generate_series(1,50000) g",
        "INSERT INTO r18_dim SELECT result FROM generate_series(1,50000) g",
    ] {
        run(&mut session, sql);
    }
    run(
        &mut session,
        &format!(
            "INSERT INTO r18_probe SELECT result,'{}' FROM generate_series(1,50000) g",
            "x".repeat(96)
        ),
    );
    let sql = "SELECT p.k FROM r18_probe p JOIN r18_build b ON p.k=b.k JOIN r18_dim d ON b.k=d.k WHERE LENGTH(p.payload)>0";
    let values = |rows: Vec<Row>| {
        let mut values = rows
            .into_iter()
            .map(|row| match row[0] {
                Cell::Int(value) => value,
                ref other => panic!("unexpected value {other:?}"),
            })
            .collect::<Vec<_>>();
        values.sort_unstable();
        values
    };
    crate::execute::route::LAST_ROUTE.set(None);
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    let expected = values(run(&mut session, sql).rows);
    assert_eq!(expected, (1..=50000).collect::<Vec<_>>());
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    assert_eq!(crate::execute::route::LAST_STATS.get().0, 0);
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(4096));
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    let actual = values(run(&mut session, sql).rows);
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(actual, expected);
    assert!(crate::execute::route::LAST_STATS.get().0 > 0);
    println!(
        "three-way join: {} identical rows; default spills=0, forced spill partitions={}",
        actual.len(),
        crate::execute::route::LAST_STATS.get().0
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cold_multikey_runtime_filter_matches_disabled_scan() {
    use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
    use crate::rocks::ReadableDatabase;
    use crate::storage::{View, column_layout, column_mvcc::CommitOutcome};
    let path = std::env::temp_dir().join(format!(
        "mors-r18-cold-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    // This fixture publishes its own cold blocks and depends on their layout.
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE r18_cold(id INT PRIMARY KEY, k INT, s VARCHAR(16), payload VARCHAR(256), d DATE, v DECIMAL(10,2))",
        "CREATE TABLE r18_keys(id INT PRIMARY KEY, k INT, s VARCHAR(16), d DATE, v DECIMAL(10,2))",
        "INSERT INTO r18_cold SELECT result,result,CASE WHEN result<=2000 THEN 'low' ELSE 'key' END,'wide payload',CASE WHEN result<=2000 THEN CAST('2020-01-01' AS DATE) ELSE CAST('2030-01-01' AS DATE) END,CAST(result AS DECIMAL(10,2)) FROM generate_series(1,3000) g",
        "INSERT INTO r18_keys VALUES(1,2500,'key','2030-01-01',2500)",
    ] {
        run(&mut session, sql);
    }
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.r18_cold").unwrap();
    drop(access);
    drop(snapshot);
    for _ in 0..3 {
        let mut sealed = false;
        for _ in 0..100 {
            match column_layout::try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                65536,
                column_layout::SealBudget {
                    max_rows: 1000,
                    max_bytes: 1024 * 1024,
                    max_blocks: 32,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => {
                    sealed = true;
                    break;
                }
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("unexpected seal outcome: {error}")
                }
            }
        }
        assert!(sealed);
    }
    let sql = "SELECT p.k,p.s FROM r18_cold p JOIN r18_keys b ON p.k=b.k AND p.s=b.s";
    reset_stats();
    let actual = run(&mut session, sql).rows;
    let enabled = snapshot_stats();
    let (baseline, disabled) = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        reset_stats();
        let rows = run(&mut session, sql).rows;
        (rows, snapshot_stats())
    };
    assert_eq!(
        actual,
        vec![vec![Cell::Int(2500), Cell::Text("key".into())]]
    );
    assert_eq!(actual, baseline);
    println!(
        "cold multikey RF: enabled blocks seen={}, pruned={}, RF-specific counter={}; disabled blocks seen={}, pruned={}; matching rows={}",
        enabled.blocks_total,
        enabled.blocks_pruned,
        enabled.rf_pruned_blocks,
        disabled.blocks_total,
        disabled.blocks_pruned,
        actual.len()
    );
    for (label, sql, expected_count) in [
        (
            "date",
            "SELECT COUNT(*) FROM r18_cold p JOIN r18_keys b ON p.d=b.d",
            1000,
        ),
        (
            "decimal",
            "SELECT COUNT(*) FROM r18_cold p JOIN r18_keys b ON p.v=b.v",
            1,
        ),
        (
            "text",
            "SELECT COUNT(*) FROM r18_cold p JOIN r18_keys b ON p.s=b.s",
            1000,
        ),
    ] {
        reset_stats();
        let actual = run(&mut session, sql).rows;
        let enabled = snapshot_stats();
        let (baseline, disabled) = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_runtime_filter: true,
                ..Default::default()
            });
            reset_stats();
            let rows = run(&mut session, sql).rows;
            (rows, snapshot_stats())
        };
        assert_eq!(actual, vec![vec![Cell::Int(expected_count)]]);
        assert_eq!(actual, baseline);
        println!(
            "cold {label} RF: enabled pruned={}, disabled pruned={}",
            enabled.blocks_pruned, disabled.blocks_pruned
        );
    }
    for sql in [
        "CREATE TABLE r18_many_probe(id INT PRIMARY KEY, k INT)",
        "CREATE TABLE r18_many_build(id INT PRIMARY KEY, k INT)",
        // Keep the probe hot for the eight explicit seals below. Autocommit
        // can publish this projection directly as immutable indexed blocks.
        "BEGIN",
        "INSERT INTO r18_many_probe SELECT result,result FROM generate_series(1,12000) g",
        "COMMIT",
        "INSERT INTO r18_many_build SELECT result,result FROM generate_series(1,10001) g",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT COUNT(*) FROM r18_many_probe p JOIN r18_many_build b ON p.k=b.k";
    reset_stats();
    let actual = run(&mut session, sql).rows;
    let enabled_rf = crate::execute::route::LAST_STATS.get().2;
    let enabled = snapshot_stats();
    let baseline = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        run(&mut session, sql).rows
    };
    assert_eq!(actual, vec![vec![Cell::Int(10001)]]);
    assert_eq!(actual, baseline);
    assert!(enabled_rf > 0, "{enabled:?}");
    println!("column RF: 10001 build keys, matching rows=10001");
    let probe_schema = {
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        view.schema("default.r18_many_probe").unwrap()
    };
    for _ in 0..8 {
        let mut sealed = false;
        for _ in 0..100 {
            match column_layout::try_auto_seal_table(
                db,
                0,
                probe_schema.id.unwrap(),
                &probe_schema.primary,
                1,
                65536,
                column_layout::SealBudget {
                    max_rows: 1000,
                    max_bytes: 1024 * 1024,
                    max_blocks: 32,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => {
                    sealed = true;
                    break;
                }
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("unexpected seal outcome: {error}")
                }
            }
        }
        assert!(sealed);
    }
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let cancel = AtomicBool::new(false);
    reset_stats();
    let physical = view
        .join_cold_rows_hint("default.r18_cold", &cancel)
        .unwrap()
        .unwrap();
    assert!(physical > 0 && physical <= 3000);
    let other = view
        .join_cold_rows_hint("default.r18_many_probe", &cancel)
        .unwrap()
        .unwrap();
    assert!(physical < other, "{physical} >= {other}");
    assert_eq!(snapshot_stats().columns_read, 0);
    // EXPLAIN lists the probe child first and the build child second.
    for (left, right) in [
        ("r18_cold", "r18_many_probe"),
        ("r18_many_probe", "r18_cold"),
    ] {
        let plan = run(
            &mut session,
            &format!("EXPLAIN SELECT COUNT(*) FROM {left} p JOIN {right} q ON p.k=q.k"),
        );
        let scans: Vec<_> = plan
            .rows
            .iter()
            .filter_map(|row| match &row[0] {
                Cell::Text(t) if t.contains("ColumnScan(") => Some(t.trim()),
                _ => None,
            })
            .collect();
        assert_eq!(
            scans,
            [
                "ColumnScan(default.r18_many_probe)",
                "ColumnScan(default.r18_cold)"
            ]
        );
    }
    crate::execute::route::LAST_ROUTE.set(None);
    assert_eq!(
        run(
            &mut session,
            "SELECT COUNT(*) FROM r18_cold p JOIN r18_many_probe q ON p.k=q.k"
        )
        .rows,
        vec![vec![Cell::Int(3000)]]
    );
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    cancel.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        view.join_cold_rows_hint("default.r18_cold", &cancel)
            .is_err()
    );
    cancel.store(false, std::sync::atomic::Ordering::Release);
    run(&mut session, "UPDATE r18_cold SET k=9001 WHERE id=1");
    run(&mut session, "DELETE FROM r18_cold WHERE id=2");
    run(
        &mut session,
        "INSERT INTO r18_cold VALUES(3001,9001,'key','hot','2030-01-01',1)",
    );
    assert_eq!(
        view.join_cold_rows_hint("default.r18_cold", &cancel)
            .unwrap(),
        Some(physical)
    );
    assert_eq!(
        run(&mut session, "SELECT COUNT(*) FROM r18_cold WHERE k=9001").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(_access);
    drop(snapshot);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn batch_direct_integer_admission_and_row_charge() {
    use super::{CompactHashTable, KeyLayout};
    use crate::batch::SlotId;
    use crate::batch::lease::Budget;
    use crate::execute::chunk;
    let budget = Budget::new(1 << 20);
    let cancel = AtomicBool::new(false);
    for (build, probe) in [(0, 1), (1, 0)] {
        let layout =
            KeyLayout::bind(&[(SlotId(build), Kind::Int32, SlotId(probe), Kind::Int)]).unwrap();
        assert!(layout.is_int_part(0));
        let payload = [SlotId(2)];
        for value in [
            Cell::Null,
            Cell::Text(String::new()),
            Cell::Text("payload".repeat(1024)),
        ] {
            let input = chunk(
                &[
                    vec![Cell::Int(-5), Cell::Int(7), value],
                    vec![Cell::Null, Cell::Null, Cell::Null],
                ],
                vec![Kind::Int32, Kind::Int32, Kind::Text],
                &budget,
            );
            let baseline = budget.used();
            let mut table =
                CompactHashTable::new(&layout, &payload, &budget, ahash::RandomState::new())
                    .unwrap();
            table.build(&input, &cancel).unwrap();
            table.finish().unwrap();
            assert_eq!(table.rows(), 1);
            assert_eq!(budget.used() - baseline, table.allocated_bytes());
            let keys = chunk(
                &[
                    vec![Cell::Int(7), Cell::Int(-5)],
                    vec![Cell::Null, Cell::Null],
                ],
                vec![Kind::Int, Kind::Int],
                &budget,
            );
            assert!(
                table
                    .contains_probe_row(&keys, 0, &mut Vec::new(), &cancel)
                    .unwrap()
            );
            assert!(
                !table
                    .contains_probe_row(&keys, 1, &mut Vec::new(), &cancel)
                    .unwrap()
            );
            drop(keys);
            drop(table);
            assert_eq!(budget.used(), baseline);
        }
        assert_eq!(budget.used(), 0);
    }
}
