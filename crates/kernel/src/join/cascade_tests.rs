use super::*;
use crate::engine::Engine;
use crate::exec_guard::{ExecutionKnobs, with_knobs};

#[test]
fn inner_cascade_filters_before_external_partition() {
    let path = std::env::temp_dir().join(format!(
        "mors-cascade-{}-{}",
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
        "CREATE TABLE cascade_fact(k INT, n INT)",
        "CREATE TABLE cascade_join(n INT, d DATE)",
        "CREATE TABLE cascade_keys(k INT)",
        "INSERT INTO cascade_fact SELECT result,result FROM generate_series(1,2000) g",
        "INSERT INTO cascade_join SELECT result, DATE '1995-01-01' FROM generate_series(1,2000) g",
        "INSERT INTO cascade_keys VALUES(7),(7),(42),(NULL)",
        "INSERT INTO cascade_fact VALUES(NULL,7)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k ORDER BY f.k";
    let execute = |session: &mut crate::engine::Session, sql: &str, disabled, build_limit| {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: disabled,
            disable_batch_probe: true,
            ..Default::default()
        });
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(build_limit));
        CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
        EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
        EXTERNAL_PARTITION_TRACE.with(|trace| trace.borrow_mut().clear());
        RUNTIME_FILTER_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
        let rows = run(session, sql).rows;
        let trace = RUNTIME_FILTER_TRACE.with(|trace| *trace.borrow());
        let spills = EXTERNAL_JOIN_TRACE.with(|trace| trace.get());
        let cascades = CASCADE_CREATED_TRACE.with(|trace| trace.get());
        let partitions = EXTERNAL_PARTITION_TRACE.with(|trace| trace.borrow().clone());
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
        (rows, trace, spills, partitions, cascades)
    };
    let (expected, baseline, baseline_spills, baseline_partitions, _) =
        execute(&mut session, sql, true, 4096);
    let (actual, filtered, filtered_spills, filtered_partitions, created) =
        execute(&mut session, sql, false, 4096);
    assert_eq!(
        expected,
        vec![vec![Cell::Int(7)], vec![Cell::Int(7)], vec![Cell::Int(42)]]
    );
    assert_eq!(actual, expected);
    assert_eq!(created, 1);
    run(
        &mut session,
        "UPDATE cascade_join SET d=DATE '1996-12-31' WHERE n=42",
    );
    run(
        &mut session,
        "UPDATE cascade_join SET d=DATE '1994-12-31' WHERE n=8",
    );
    run(&mut session, "UPDATE cascade_join SET d=NULL WHERE n=9");
    run(&mut session, "INSERT INTO cascade_keys VALUES(8),(9),(10)");
    let date_sql = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k";
    let (date_expected, _, _, date_baseline, _) = execute(&mut session, date_sql, true, 4096);
    let (date_actual, _, _, date_filtered, date_created) =
        execute(&mut session, date_sql, false, 4096);
    assert_eq!(date_actual, date_expected);
    assert_eq!(
        date_actual,
        vec![
            vec![Cell::Int(7)],
            vec![Cell::Int(7)],
            vec![Cell::Int(10)],
            vec![Cell::Int(42)]
        ]
    );
    assert_eq!(date_created, 1);
    println!("DATE partitions baseline={date_baseline:?} filtered={date_filtered:?}");
    // The selective cascade may make the child build fit in memory. Add
    // duplicate matching target rows so the same shape also exercises spill.
    run(
        &mut session,
        "INSERT INTO cascade_fact SELECT 7,99 FROM generate_series(1,400) g",
    );
    let (spill_expected, _, _, spill_baseline, _) = execute(&mut session, date_sql, true, 4096);
    let (spill_actual, _, _, spill_filtered, spill_created) =
        execute(&mut session, date_sql, false, 4096);
    assert_eq!(spill_actual, spill_expected);
    assert_eq!(spill_created, 1);
    let total = |p: (usize, usize, usize, usize)| (p.0 + p.1, p.2 + p.3);
    assert_eq!(spill_baseline.len(), 1, "{spill_baseline:?}");
    assert_eq!(spill_filtered.len(), 1, "{spill_filtered:?}");
    assert!(total(spill_filtered[0]).0 < total(spill_baseline[0]).0);
    assert!(total(spill_filtered[0]).1 < total(spill_baseline[0]).1);
    println!("DATE spill partitions baseline={spill_baseline:?} filtered={spill_filtered:?}");
    let partition_files = || {
        let prefix = format!("mors-join-{}-", std::process::id());
        let mut names = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with(&prefix))
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let before = partition_files();
    {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
        external::FAILED_CASCADE_BYTES.with(|bytes| bytes.set(0));
        external::FAIL_CASCADE_PARTITION.with(|fail| fail.set(true));
        let error = session.execute(date_sql, &[], false).unwrap_err();
        assert!(error.message.contains("injected cascade partition failure"));
        assert!(external::FAILED_CASCADE_BYTES.with(|bytes| bytes.get()) > 0);
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    }
    assert_eq!(partition_files(), before);
    assert_eq!(
        execute(&mut session, date_sql, false, 4096).0,
        spill_expected
    );
    run(&mut session, "DELETE FROM cascade_fact WHERE k=7 AND n=99");
    run(&mut session, "DELETE FROM cascade_keys WHERE k IN (8,9,10)");
    assert!(baseline_spills > 0 && filtered_spills > 0);
    assert_eq!(baseline_partitions.len(), 1);
    assert_eq!(filtered_partitions.len(), 1);
    let total = |p: (usize, usize, usize, usize)| (p.0 + p.1, p.2 + p.3);
    let baseline_input = total(baseline_partitions[0]);
    let filtered_input = total(filtered_partitions[0]);
    assert!(
        filtered_input.0 < baseline_input.0 && filtered_input.1 < baseline_input.1,
        "external input baseline={baseline_input:?}, filtered={filtered_input:?}"
    );
    assert!(
        filtered.1 > 0 && filtered.3 < baseline.3,
        "enabled={filtered:?}, disabled={baseline:?}"
    );
    println!(
        "external partition rows/bytes baseline={baseline_input:?} filtered={filtered_input:?}"
    );
    // Route the parent filter to the child's build side as well as its probe.
    let flipped = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON j.n=d.k ORDER BY f.k";
    let (expected, _, baseline_spills, _, _) = execute(&mut session, flipped, true, 4096);
    let (actual, _, _, _, created) = execute(&mut session, flipped, false, 4096);
    assert_eq!(actual, expected);
    assert!(baseline_spills > 0);
    assert_eq!(created, 1);
    for boundary in [
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.n>0 ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE f.k>0 AND j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' AND j.n>0 ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n AND f.n>0 JOIN cascade_keys d ON f.k=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k+0=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n LEFT JOIN cascade_keys d ON f.k=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k ORDER BY f.k LIMIT 1",
        "SELECT f.k FROM cascade_keys d JOIN (cascade_fact f JOIN cascade_join j ON f.n=j.n) ON d.k=f.k ORDER BY f.k",
    ] {
        let (baseline, _, _, _, _) = execute(&mut session, boundary, true, 4096);
        let (actual, _, _, _, count) = execute(&mut session, boundary, false, 4096);
        assert_eq!(actual, baseline, "{boundary}");
        assert_eq!(count, 0, "{boundary}");
    }
    let fallible = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' AND j.n+9223372036854775807>0";
    let error = |session: &mut crate::engine::Session, disabled| {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: disabled,
            disable_batch_probe: true,
            ..Default::default()
        });
        CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
        let result = session.execute(fallible, &[], false).unwrap_err();
        (result.code, CASCADE_CREATED_TRACE.with(|trace| trace.get()))
    };
    let baseline_error = error(&mut session, true);
    let actual_error = error(&mut session, false);
    assert_eq!(actual_error, baseline_error);
    assert_eq!(actual_error.1, 0);
    run(&mut session, "DELETE FROM cascade_keys");
    let (empty_baseline, _, _, _, _) = execute(&mut session, sql, true, 4096);
    let (empty_actual, _, _, _, count) = execute(&mut session, sql, false, 4096);
    assert!(empty_actual.is_empty());
    assert_eq!(empty_actual, empty_baseline);
    assert_eq!(count, 1);
    let (empty_date_baseline, _, _, _, _) = execute(&mut session, date_sql, true, 4096);
    let (empty_date_actual, _, _, _, _) = execute(&mut session, date_sql, false, 4096);
    assert_eq!(empty_date_actual, empty_date_baseline);
    assert!(empty_date_actual.is_empty());
    run(
        &mut session,
        "INSERT INTO cascade_keys SELECT result FROM generate_series(1,10001) g",
    );
    let (large_baseline, _, _, _, _) = execute(&mut session, sql, true, 8 * 1024 * 1024);
    HASH_BUILD_TRACE.with(|trace| trace.borrow_mut().clear());
    let (large_actual, _, _, _, count) = execute(&mut session, sql, false, 8 * 1024 * 1024);
    assert_eq!(large_actual, large_baseline);
    assert_eq!(large_actual.len(), 2000);
    assert!(HASH_BUILD_TRACE.with(|trace| {
        trace
            .borrow()
            .iter()
            .any(|(build, _)| build.len() == 1 && build[0] == "d")
    }));
    assert_eq!(count, 0, "a build above the distinct-key budget must PASS");
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(run(&mut session, sql).rows, large_baseline);
    run(&mut session, "DELETE FROM cascade_join");
    let (empty_child_baseline, _, _, _, _) = execute(&mut session, date_sql, true, 4096);
    let (empty_child_actual, _, _, _, _) = execute(&mut session, date_sql, false, 4096);
    assert!(empty_child_actual.is_empty());
    assert_eq!(empty_child_actual, empty_child_baseline);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cascade_keeps_row_primary_lookup_and_allows_column_scan() {
    for column in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-cascade-primary-{}-{column}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = if column {
            Engine::open_column_candidate(&path).unwrap()
        } else {
            Engine::open(&path).unwrap()
        };
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE pc_fact(k INT, n INT)",
            "CREATE TABLE pc_join(n INT PRIMARY KEY, d DATE)",
            "CREATE TABLE pc_keys(k INT)",
            "INSERT INTO pc_fact SELECT result,result FROM generate_series(1,2000) g",
            "INSERT INTO pc_join SELECT result,DATE '1995-01-01' FROM generate_series(1,2000) g",
            "INSERT INTO pc_keys VALUES(7),(7),(42),(NULL)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let sql = "SELECT f.k FROM pc_fact f JOIN pc_join j ON f.n=j.n JOIN pc_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k";
        let execute = |session: &mut crate::engine::Session, disabled| {
            let _guard = with_knobs(ExecutionKnobs {
                disable_runtime_filter: disabled,
                disable_batch_probe: true,
                ..Default::default()
            });
            TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
            CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
            let rows = session.execute(sql, &[], false).unwrap().rows;
            let count = CASCADE_CREATED_TRACE.with(|trace| trace.get());
            TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
            (rows, count)
        };
        let (expected, _) = execute(&mut session, true);
        let (actual, count) = execute(&mut session, false);
        assert_eq!(actual, expected);
        assert_eq!(
            actual,
            vec![vec![Cell::Int(7)], vec![Cell::Int(7)], vec![Cell::Int(42)]]
        );
        assert_eq!(count, usize::from(column));
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}
