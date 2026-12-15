use super::*;
use crate::engine::Engine;

#[test]
fn batch_direct_integer_admission_and_row_charge() {
    let mut s = schema(&[]);
    let mut field = row_key_field();
    field.kind = Kind::Int32;
    s.fields = vec![field.clone(), field.clone()];
    let col = |n| Expr::Identifier(Ident::new(format!("__mors_join_{n}")));
    let equality = Expr::BinaryOp {
        left: Box::new(col(0)),
        op: BinaryOperator::Eq,
        right: Box::new(col(1)),
    };
    let plan = hash_plan(Some(&equality), 1, &s).unwrap();
    assert_eq!(
        batch_direct_integer_keys(Some(&equality), 1, &s, &plan, true),
        Some((0, 0))
    );
    assert_eq!(
        batch_direct_integer_keys(Some(&equality), 1, &s, &plan, false),
        Some((0, 0))
    );
    let residual = Expr::BinaryOp {
        left: Box::new(equality.clone()),
        op: BinaryOperator::And,
        right: Box::new(equality.clone()),
    };
    assert!(batch_direct_integer_keys(Some(&residual), 1, &s, &plan, true).is_none());
    s.fields[1].kind = Kind::Int;
    assert!(batch_direct_integer_keys(Some(&equality), 1, &s, &plan, true).is_none());
    s.fields = vec![field.clone(), field.clone(), field.clone()];
    let shifted = Expr::BinaryOp {
        left: Box::new(col(2)),
        op: BinaryOperator::Eq,
        right: Box::new(col(1)),
    };
    let shifted_plan = hash_plan(Some(&shifted), 2, &s).unwrap();
    assert_eq!(
        batch_direct_integer_keys(Some(&shifted), 2, &s, &shifted_plan, true),
        Some((1, 0))
    );
    assert_eq!(
        batch_direct_integer_keys(Some(&shifted), 2, &s, &shifted_plan, false),
        Some((0, 1))
    );

    s.fields = vec![field.clone(), field.clone(), field.clone(), field.clone()];
    s.fields[1].kind = Kind::Varchar(65535);
    s.fields[2].kind = Kind::Date;
    s.fields[3].kind = Kind::Decimal(15, 2);
    for text in ["", "short", "long text payload beyond inline"] {
        let values = [
            Cell::Int(-123),
            Cell::Text(text.into()),
            Cell::Date("2020-01-02".into()),
            Cell::Decimal("-12.30".into()),
        ];
        let mut batch = crate::batch::DataBatch::new_empty(&s, None).unwrap();
        for (index, value) in values.iter().enumerate() {
            batch.push_projected_value(index, value).unwrap();
        }
        batch.finish_projected_row();
        let converted = (0..values.len())
            .map(|i| batch.row(0).value(i).unwrap().into_cell())
            .collect::<Row>();
        for build in [
            vec![Cell::Int(-123)],
            vec![Cell::Null, Cell::Text("payload".into())],
        ] {
            let mut joined = converted.clone();
            joined.extend(build.iter().cloned());
            assert_eq!(
                row_size(&joined),
                row_size(&build) + batch_probe_row_charge(batch.row(0), values.len()).unwrap()
            );
        }
    }
    let nulls = vec![Cell::Null; 4];
    let mut batch = crate::batch::DataBatch::new_empty(&s, None).unwrap();
    for (index, value) in nulls.iter().enumerate() {
        batch.push_projected_value(index, value).unwrap();
    }
    batch.finish_projected_row();
    assert_eq!(
        batch_probe_row_charge(batch.row(0), 4).unwrap() + row_size(&vec![]),
        row_size(&nulls)
    );
}

#[test]
fn fixed_decimal_hash_keys_follow_numeric_equality() {
    let key = |value: &str| join_equality_key(&Cell::Decimal(value.into())).unwrap();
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
            == crate::keys::EqualityKey::Decimal("1234567890123456789012345678901234567890".into())
    );
}

#[test]
fn large_three_way_join_matches_forced_binary_spill() {
    let _legacy = crate::execute::route::with_legacy_mode();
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
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let expected = values(run(&mut session, sql).rows);
    assert_eq!(expected, (1..=50000).collect::<Vec<_>>());
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let actual = values(run(&mut session, sql).rows);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(actual, expected);
    assert!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()) > 0);
    println!(
        "three-way join: {} identical rows; default spills=0, forced spill operators={}",
        actual.len(),
        EXTERNAL_JOIN_TRACE.with(|trace| trace.get())
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cold_multikey_runtime_filter_matches_disabled_scan() {
    let _legacy = crate::execute::route::with_legacy_mode();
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
    assert!(
        enabled.blocks_pruned > disabled.blocks_pruned,
        "enabled={enabled:?} disabled={disabled:?}"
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
        assert!(
            enabled.blocks_pruned > disabled.blocks_pruned,
            "{label}: enabled={enabled:?}, disabled={disabled:?}"
        );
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
    assert!(enabled.rf_in_ops > 0, "{enabled:?}");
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
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    assert_eq!(
        run(
            &mut session,
            "SELECT COUNT(*) FROM r18_cold p JOIN r18_many_probe q ON p.k=q.k"
        )
        .rows,
        vec![vec![Cell::Int(3000)]]
    );
    assert_eq!(
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
        [(0, 2, false)]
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
