use super::*;
use crate::join::diagnostic::TestCommandOutput;

#[test]
fn w4_p1f2_r2_group_retry_edge() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::join_group_budget_retries_external_aggregate",
            "--nocapture",
        ])
        .env_remove("MORS_BATCH_TELEMETRY")
        .env("MORS_JOIN_EVENTS", "1")
        .env("MORS_EXEC_ENGINE", "legacy")
        .join_test_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
        eprintln!("{stderr}");
    }
    let events = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("mors_join_event "))
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l.split(" event_seq=").next().unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let edge = events
        .iter()
        .find(|e| {
            e["record_type"] == "join_group_carrier"
                && e["retry_from"].is_number()
                && e["retry_to"].is_number()
        })
        .expect("missing top-level retry edge");
    assert_eq!(edge["status"], "complete");
    assert_eq!(edge["retry_from_attempt"], 1);
    assert_eq!(edge["retry_to_attempt"], 2);
    for (root, carrier, accounting, attempt) in [
        (&edge["retry_from"], "batch", "provisional_batch", 1),
        (&edge["retry_to"], "row", "retry_result", 2),
    ] {
        assert!(events.iter().any(|e| e["record_type"] == "invocation"
            && e["invocation"] == *root
            && e["retry_edge"] == edge["invocation"]
            && e["statement_id"] == edge["statement_id"]
            && e["carrier"] == carrier
            && e["carrier_attempt"] == attempt
            && e["delivery_accounting"] == accounting));
    }
}

#[test]
fn w4_p1f2_r2_non_equi_output() {
    if std::env::var_os("MORS_P1F2_R2_NON_EQUI_CHILD").is_some() {
        let path =
            std::env::temp_dir().join(format!("mors-p1f2-r2-non-equi-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE la(k INT)",
            "CREATE TABLE lb(k INT)",
            "INSERT INTO la VALUES (1),(3)",
            "INSERT INTO lb VALUES (2)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let rows = session
            .execute(
                "SELECT a.k,b.k FROM la a LEFT JOIN lb b ON a.k < b.k ORDER BY a.k",
                &[],
                false,
            )
            .unwrap()
            .rows;
        assert_eq!(
            rows,
            vec![
                vec![Cell::Int(1), Cell::Int(2)],
                vec![Cell::Int(3), Cell::Null]
            ]
        );
        println!("RESULT={}", serde_json::to_string(&rows).unwrap());
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
        return;
    }
    let run = |enabled: bool| {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args([
            "--exact",
            "join::runtime_filter_tests::w4_p1f2_r2_non_equi_output",
            "--nocapture",
        ])
        .env("MORS_P1F2_R2_NON_EQUI_CHILD", "1")
        .env_remove("MORS_BATCH_TELEMETRY")
        .env_remove("MORS_JOIN_EVENTS");
        if enabled {
            c.env("MORS_JOIN_EVENTS", "1");
        }
        let out = c.join_test_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (off, _) = run(false);
    let (on, stderr) = run(true);
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
        eprintln!("{stderr}");
    }
    assert_eq!(
        off.lines().find(|l| l.starts_with("RESULT=")),
        on.lines().find(|l| l.starts_with("RESULT="))
    );
    let events = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("mors_join_event "))
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l.split(" event_seq=").next().unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let event = events
        .iter()
        .find(|e| e["record_type"] == "invocation" && e["mode"] == "left")
        .unwrap();
    assert_eq!(event["matched_output_rows"], 1);
    assert_eq!(event["null_extended_output_rows"], 1);
    assert_eq!(event["output_rows"], 2);
    assert_eq!(event["delivered_rows"], 2);
}

#[test]
fn w4_p1f2_derived_batch_to_row_retry_edge() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::derived_group_consumes_join_chain_batches",
            "--nocapture",
        ])
        .env_remove("MORS_BATCH_TELEMETRY")
        .env_remove("MORS_JOIN_DIAG")
        .env("MORS_JOIN_EVENTS", "1")
        .env("MORS_EXEC_ENGINE", "legacy")
        .join_test_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
        eprintln!("{stderr}");
    }
    let events = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("mors_join_event "))
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line.split(" event_seq=").next().unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(
        events
            .iter()
            .any(|event| event["record_type"] == "invocation"
                && event["batch_probe"] == true
                && event["output_rows"].as_u64().is_some_and(|n| n > 0)
                && event["pair_evaluator_calls"].is_null()
                && event["matched_output_rows"] == event["output_rows"]),
        "missing direct integer batch match counts"
    );
    let edge = events
        .iter()
        .find(|event| {
            event["record_type"] == "derived_group_carrier"
                && event["retry_reason"] == "batch_resource_error"
                && event["retry_from"].is_number()
                && event["retry_to"].is_number()
        })
        .unwrap();
    for (root, carrier, accounting) in [
        (&edge["retry_from"], "batch", "provisional_batch"),
        (&edge["retry_to"], "row", "retry_result"),
    ] {
        assert!(
            events
                .iter()
                .any(|event| event["record_type"] == "invocation"
                    && event["invocation"] == *root
                    && event["retry_edge"] == edge["invocation"]
                    && event["statement_id"] == edge["statement_id"]
                    && event["carrier"] == carrier
                    && event["delivery_accounting"] == accounting)
        );
    }
}

#[test]
fn w4_p1f2_sql_failure_events_keep_errors_and_cleanup() {
    for (test, code, path) in [
        (
            "authoritative_text_probe_cancel_after_batch_returns_1317",
            1317,
            None,
        ),
        (
            "external_column_frames_reach_sql_group_and_match_row_spill",
            1037,
            Some("column_spill"),
        ),
    ] {
        let temp = std::env::temp_dir().join(format!("mors-p1f2-{}-{test}", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("join::runtime_filter_tests::{test}"),
                "--nocapture",
            ])
            .env_remove("MORS_BATCH_TELEMETRY")
            .env_remove("MORS_JOIN_DIAG")
            .env("MORS_JOIN_EVENTS", "1")
            .env("MORS_EXEC_ENGINE", "legacy")
            .env("TMPDIR", &temp)
            .join_test_output()
            .unwrap();
        std::fs::remove_dir_all(temp).unwrap();
        assert!(
            output.status.success(),
            "{test}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
            eprintln!("{stderr}");
        }
        let events: Vec<serde_json::Value> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("mors_join_event "))
            .map(|line| serde_json::from_str(line.split(" event_seq=").next().unwrap()).unwrap())
            .collect();
        let event = events
            .iter()
            .find(|event| {
                event["status"] == "error"
                    && event["error_code"] == code
                    && path.is_none_or(|path| event["path"] == path)
            })
            .unwrap_or_else(|| panic!("missing error {code} for {test}"));
        assert!(event["statement_id"].is_string());
        if code == 1317 {
            assert!(event["column_probe_delivered_rows"].as_u64().unwrap() > 0);
            assert!(event["column_probe_deliveries"].as_u64().unwrap() > 0);
        }
        if path.is_some() {
            assert!(event["spill_write_frame_bytes"].as_u64().unwrap() > 0);
            assert_eq!(event["partition_count"], 0);
        }
    }
}

#[test]
fn w4_p1f2_column_probe_reports_scanner_deliveries() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::authoritative_text_probe_over_8192_in_pass_and_no_rf",
            "--nocapture",
        ])
        .env_remove("MORS_BATCH_TELEMETRY")
        .env_remove("MORS_JOIN_DIAG")
        .env("MORS_JOIN_EVENTS", "1")
        .env("MORS_EXEC_ENGINE", "legacy")
        .join_test_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
        eprintln!("{stderr}");
    }
    assert!(
        stderr
            .lines()
            .filter_map(|line| line.strip_prefix("mors_join_event "))
            .map(|line| serde_json::from_str::<serde_json::Value>(
                line.split(" event_seq=").next().unwrap()
            )
            .unwrap())
            .any(|event| event["status"] == "complete"
                && event["column_probe_delivered_rows"]
                    .as_u64()
                    .is_some_and(|rows| rows > 0)
                && event["column_probe_deliveries"]
                    .as_u64()
                    .is_some_and(|count| count > 0))
    );
}

#[test]
fn w4_p1f2_legacy_candidates_residual_and_switch() {
    for carrier in ["row", "batch"] {
        let run = |enabled: bool| {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "storage::column_engine_read::join_diag_tests::join_diag_subprocess",
                    "--nocapture",
                ])
                .env("MORS_JOIN_DIAG_TEST_CHILD", carrier)
                .env_remove("MORS_BATCH_TELEMETRY")
                .env_remove("MORS_JOIN_DIAG")
                .env_remove("MORS_JOIN_EVENTS");
            if enabled {
                command.env("MORS_JOIN_EVENTS", "1");
            }
            let output = command.join_test_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            if enabled && std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
                eprintln!("{stderr}");
            }
            let rows = stdout
                .lines()
                .filter(|line| line.starts_with("RESULT="))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let events = stderr
                .lines()
                .filter_map(|line| line.strip_prefix("mors_join_event "))
                .map(|line| {
                    serde_json::from_str::<serde_json::Value>(
                        line.split(" event_seq=").next().unwrap(),
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>();
            (rows, events)
        };
        let (off_rows, off_events) = run(false);
        let (on_rows, events) = run(true);
        assert_eq!(off_rows, on_rows);
        assert!(off_events.is_empty());
        let inner = events
            .iter()
            .find(|event| {
                event["record_type"] == "invocation"
                    && event["mode"] == "inner"
                    && event["status"] == "complete"
            })
            .unwrap();
        assert_eq!(inner["candidate_pairs"], 4);
        assert_eq!(inner["output_rows"], 2);
        assert_eq!(inner["delivered_rows"], 2);
        let left = events
            .iter()
            .find(|event| {
                event["record_type"] == "invocation"
                    && event["mode"] == "left"
                    && event["status"] == "complete"
                    && event["delivered_rows"] == 5
            })
            .unwrap();
        assert_eq!(left["matched_output_rows"], 2);
        assert_eq!(left["null_extended_output_rows"], 3);
        assert_eq!(left["output_rows"], 5);
    }
}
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
    let engine = Engine::open_column_candidate(&path).unwrap();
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
    let _legacy = crate::execute::route::with_legacy_mode();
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
        TEST_FORCE_RF_PASS.with(|v| v.set(label == "PASS"));
        BATCH_PROBE_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0));
        RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
        let actual = session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{label}: {e:?}"))
            .rows;
        TEST_FORCE_RF_PASS.with(|v| v.set(false));
        let trace = BATCH_PROBE_TRACE.with(|t| *t.borrow());
        let rf = RUNTIME_FILTER_TRACE.with(|t| *t.borrow());
        println!("{label}: probe_batches={} rf={rf:?}", trace.0);
        assert_eq!(actual, expected, "{label}");
        assert!(trace.0 > 0, "{label}: {trace:?}");
        if label == "full outer" {
            assert!(
                actual
                    .iter()
                    .any(|row| row[0] == Cell::Null && row[2] == Cell::Int(200000))
            );
        }
        if label == "IN" {
            assert!(rf.1 > 0, "{rf:?}");
        }
        if label == "PASS" || no_rf {
            assert!(rf.2 > 0, "{rf:?}");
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
    assert!(TEST_COLUMN_PROBE_SEEN.with(|v| v.get()) > 0);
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
    // A later numeric bound must not prune the cold block containing the
    // earlier LIKE error. Verify that this error path actually probes batches.
    let prune_error_sql = "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.payload LIKE p.payload AND p.id>=1024 AND b.flag>0";
    let scalar_error = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            disable_runtime_filter: true,
            ..Default::default()
        });
        session.execute(prune_error_sql, &[], false).unwrap_err()
    };
    assert_eq!(scalar_error.code, 1037);
    assert_eq!(scalar_error.message, "LIKE match exceeds work budget");
    TEST_COLUMN_PROBE_SEEN.with(|v| v.set(0));
    let batch_error = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: true,
            ..Default::default()
        });
        session.execute(prune_error_sql, &[], false).unwrap_err()
    };
    let error_probe_batches = TEST_COLUMN_PROBE_SEEN.with(|v| v.get());
    assert!(error_probe_batches > 0);
    assert_eq!(
        (batch_error.code, &batch_error.message),
        (scalar_error.code, &scalar_error.message)
    );
    println!(
        "prune error: batch_probes={error_probe_batches} code={} message={}",
        batch_error.code, batch_error.message
    );
    TEST_FORCE_RF_PASS.with(|v| v.set(true));
    let pass = session.execute(error_sql, &[], false).unwrap_err();
    TEST_FORCE_RF_PASS.with(|v| v.set(false));
    assert_eq!(
        (pass.code, &pass.message),
        (expected.code, &expected.message)
    );
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(error_sql, &[], false).unwrap().rows
    };
    for limit in [usize::MAX, 1024] {
        TEST_COLUMN_PROBE_BYTES.with(|v| v.set(limit));
        RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
        let actual = session.execute(error_sql, &[], false).unwrap().rows;
        assert_eq!(actual, expected);
        assert!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().1) > 0);
    }
    // Primary-key prefix lookup must keep row-path lookup and first-error
    // ordering even when RF IN is enabled.
    let pk_error_sql = "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k WHERE p.id=0 AND p.payload LIKE p.payload AND b.flag>0";
    let pk_expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(pk_error_sql, &[], false).unwrap_err()
    };
    for limit in [usize::MAX, 1024] {
        TEST_COLUMN_PROBE_BYTES.with(|v| v.set(limit));
        TEST_COLUMN_PROBE_SEEN.with(|v| v.set(0));
        let actual = session.execute(pk_error_sql, &[], false).unwrap_err();
        assert_eq!(
            (actual.code, &actual.message),
            (pk_expected.code, &pk_expected.message)
        );
        assert_eq!(TEST_COLUMN_PROBE_SEEN.with(|v| v.get()), 0);
    }
    TEST_COLUMN_PROBE_BYTES.with(|v| v.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_text_probe_wide_row_is_ordered_and_not_replayed() {
    let _legacy = crate::execute::route::with_legacy_mode();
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
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(sql, &[], false).unwrap().rows
    };
    TEST_COLUMN_PROBE_BYTES.with(|v| v.set(1024));
    TEST_COLUMN_PROBE_WIDE.with(|v| v.set(0));
    BATCH_PROBE_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0));
    let actual = session.execute(sql, &[], false).unwrap().rows;
    TEST_COLUMN_PROBE_BYTES.with(|v| v.set(usize::MAX));
    assert_eq!(actual, expected);
    assert!(BATCH_PROBE_TRACE.with(|t| t.borrow().0) > 0);
    assert_eq!(TEST_COLUMN_PROBE_WIDE.with(|v| v.get()), 3);
    let grouped = "SELECT p.k,COUNT(p.payload) FROM text_probe p JOIN text_small b ON p.k=b.k GROUP BY p.k ORDER BY p.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(grouped, &[], false).unwrap().rows
    };
    TEST_COLUMN_PROBE_BYTES.with(|v| v.set(1024));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|v| v.set(0));
    BATCH_JOIN_GROUP_TRACE.with(|v| v.set(0));
    TEST_COLUMN_PROBE_WIDE.with(|v| v.set(0));
    assert_eq!(session.execute(grouped, &[], false).unwrap().rows, expected);
    assert!(TEST_COLUMN_PROBE_WIDE.with(|v| v.get()) > 0);
    assert!(BATCH_JOIN_GROUP_TRACE.with(|v| v.get()) > 0);
    assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|v| v.get()), 0);
    let derived = "SELECT q.k,COUNT(q.payload) FROM (SELECT p.k,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k) q GROUP BY q.k ORDER BY q.k";
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(derived, &[], false).unwrap().rows
    };
    BATCH_DERIVED_FALLBACK_TRACE.with(|v| v.set(0));
    BATCH_DERIVED_TRACE.with(|v| *v.borrow_mut() = (0, 0, 0, 0));
    TEST_COLUMN_PROBE_WIDE.with(|v| v.set(0));
    assert_eq!(session.execute(derived, &[], false).unwrap().rows, expected);
    assert!(TEST_COLUMN_PROBE_WIDE.with(|v| v.get()) > 0);
    assert!(BATCH_DERIVED_TRACE.with(|v| v.borrow().3) > 0);
    assert_eq!(BATCH_DERIVED_FALLBACK_TRACE.with(|v| v.get()), 0);
    TEST_COLUMN_PROBE_BYTES.with(|v| v.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_text_probe_cancel_after_batch_returns_1317() {
    let _legacy = crate::execute::route::with_legacy_mode();
    let (engine, path) = text_probe_fixture();
    let mut session = engine.session();
    TEST_COLUMN_PROBE_SEEN.with(|v| v.set(0));
    TEST_COLUMN_PROBE_CANCEL_AFTER.with(|v| v.set(1));
    let err = session
        .execute(
            "SELECT p.id,p.payload FROM text_probe p JOIN text_small b ON p.k=b.k",
            &[],
            false,
        )
        .unwrap_err();
    TEST_COLUMN_PROBE_CANCEL_AFTER.with(|v| v.set(usize::MAX));
    assert_eq!(err.code, 1317);
    assert!(TEST_COLUMN_PROBE_SEEN.with(|v| v.get()) > 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_single_hot_batch_cancel_and_limit() {
    let _legacy = crate::execute::route::with_legacy_mode();
    let path = std::env::temp_dir().join(format!(
        "mors-hot-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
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
    TEST_COLUMN_PROBE_SEEN.with(|v| v.set(0));
    TEST_COLUMN_PROBE_CANCEL_AFTER.with(|v| v.set(1));
    let sql = "SELECT p.k FROM hot_probe p JOIN hot_build b ON p.k=b.k";
    let err = session.execute(sql, &[], false).unwrap_err();
    assert_eq!(err.code, 1317);
    assert_eq!(TEST_COLUMN_PROBE_SEEN.with(|v| v.get()), 1);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    let rows = session
        .execute(&format!("{sql} LIMIT 1"), &[], false)
        .unwrap()
        .rows;
    assert_eq!(rows, vec![vec![Cell::Int(1)]]);
    TEST_COLUMN_PROBE_CANCEL_AFTER.with(|v| v.set(usize::MAX));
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
    let engine = Engine::open_column_candidate(&path).unwrap();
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
        TEST_COLUMN_PROBE_SEEN.with(|v| v.set(0));
        assert_eq!(
            session
                .execute(&format!("{base} LIMIT 1"), &[], false)
                .unwrap()
                .rows,
            expected
        );
        assert!(TEST_COLUMN_PROBE_SEEN.with(|v| v.get()) > 0);
    }
    let error = session.execute(base, &[], false).unwrap_err();
    assert!(error.no_batch_retry);
    TEST_HOT_FAIL_AFTER.with(|v| v.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn authoritative_wide_pair_respects_join_workspace() {
    let _legacy = crate::execute::route::with_legacy_mode();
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
    TEST_COLUMN_PROBE_WIDE.with(|v| v.set(0));
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(3 * 1024 * 1024));
    let fit_actual = session.execute(fit_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(fit_actual, fit_expected);
    assert!(TEST_COLUMN_PROBE_WIDE.with(|v| v.get()) > 0);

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
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(3 * 1024 * 1024));
    let err = session.execute(sql, &[], false).unwrap_err();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(err.code, 1037);
    assert!(err.message.contains("join probe workspace exceeds budget"));
    assert!(err.no_batch_retry);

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
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(3 * 1024 * 1024));
    let full_err = session.execute(full_sql, &[], false).unwrap_err();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(full_err.code, 1037);
    assert!(
        full_err
            .message
            .contains("join probe workspace exceeds budget")
    );
    assert!(full_err.no_batch_retry);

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
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(3 * 1024 * 1024));
    let key_err = session
        .execute(
            "SELECT LENGTH(p.k) FROM text_key_p p FULL JOIN text_key_b b ON p.k=b.k LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(key_err.code, 1037);
    assert!(key_err.no_batch_retry);

    // Ordinary narrow batch probe row hitting a wide build row (2.25 MiB)
    // must check pair workspace before copying the wide build payload.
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
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4480 * 1024));
    let batch_pair_err = session
        .execute(
            "SELECT LENGTH(p.payload), LENGTH(b.payload) FROM text_probe p FULL JOIN wide_build_b b ON p.k=b.k LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(batch_pair_err.code, 1037);
    assert!(batch_pair_err.no_batch_retry);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn external_column_frames_reach_sql_group_and_match_row_spill() {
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
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    let expected = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(sql, &[], false).unwrap()
    };
    external::COLUMN_TRACE.with(|trace| trace.set((0, 0, 0)));
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    let actual = session.execute(sql, &[], false).unwrap();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&expected.columns).unwrap()
    );
    let (written, read, emitted) = external::COLUMN_TRACE.with(|trace| trace.get());
    let (physical, logical, start, peak, end) = external::COLUMN_BYTES.with(|trace| trace.get());
    assert!(
        written > 0 && read > 0 && emitted > 0,
        "{written}/{read}/{emitted}"
    );
    println!(
        "column spill frames_written={written} frames_read={read} output_batches={emitted} physical_bytes={physical} logical_row_bytes={logical} spill_start={start} spill_peak={peak} spill_end={end}"
    );
    assert!(physical > 0 && logical > 0 && peak >= start + physical);
    assert_eq!(start, end);
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 0);
    let files = || {
        let prefix = format!("mors-join-{}-", std::process::id());
        let mut files = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with(&prefix))
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    let before = files();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
    external::FAIL_COLUMN_AFTER_WRITE.with(|fail| fail.set(true));
    let error = session.execute(sql, &[], false).unwrap_err();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(error.code, 1037);
    assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get()), 0);
    assert_eq!(files(), before);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    external::COLUMN_TRACE.with(|trace| trace.set((0, 0, 0)));
    let residual = session.execute("SELECT l.k,COUNT(*) FROM cs_left l JOIN cs_right r ON l.k=r.k AND l.k>0 GROUP BY l.k ORDER BY l.k", &[], false).unwrap();
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(residual.rows, expected.rows);
    assert_eq!(external::COLUMN_TRACE.with(|trace| trace.get()), (0, 0, 0));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bounded_statistics_choose_runtime_filter_or_pass() {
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
    assert!(
        text.contains("p.k=b.k")
            && text.contains("build-right: candidate (build=1.00, probe=100.00"),
        "{text}"
    );
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(7)]]);
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().1), 1);
    run(&mut session, "CREATE TABLE rf_low_ndv(k INT)");
    run(
        &mut session,
        "INSERT INTO rf_low_ndv SELECT 7 FROM generate_series(1,100) g",
    );
    let low_ndv = "SELECT p.k FROM rf_low_ndv p JOIN rf_cost_build b ON p.k=b.k";
    PROBE_NDV_TRACE.with(|t| t.set(None));
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(run(&mut session, low_ndv).rows.len(), 100);
    assert_eq!(PROBE_NDV_TRACE.with(|t| t.get()), Some((100, 1)));
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().2), 1);
    run(&mut session, "CREATE TABLE rf_projected_ndv(v INT,k INT)");
    run(
        &mut session,
        "INSERT INTO rf_projected_ndv SELECT result,7 FROM generate_series(1,99) g",
    );
    run(
        &mut session,
        "INSERT INTO rf_projected_ndv VALUES(100,NULL)",
    );
    PROBE_NDV_TRACE.with(|t| t.set(None));
    let projected = "SELECT p.k FROM rf_projected_ndv p JOIN rf_cost_build b ON p.k=b.k";
    assert_eq!(run(&mut session, projected).rows.len(), 99);
    assert_eq!(PROBE_NDV_TRACE.with(|t| t.get()), Some((100, 1)));
    // The prefix of a larger relation is not an NDV estimate of its tail.
    run(&mut session, "CREATE TABLE rf_incomplete_ndv(k INT)");
    run(
        &mut session,
        "INSERT INTO rf_incomplete_ndv SELECT 7 FROM generate_series(1,1025) g",
    );
    let incomplete = "SELECT p.k FROM rf_incomplete_ndv p JOIN rf_cost_build b ON p.k=b.k";
    PROBE_NDV_TRACE.with(|t| t.set(None));
    assert_eq!(run(&mut session, incomplete).rows.len(), 1025);
    assert_eq!(PROBE_NDV_TRACE.with(|t| t.get()), None);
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
    assert!(
        text.contains("build-right: pass (build=21.00, probe=100.00"),
        "{text}"
    );
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(run(&mut session, sql).rows.len(), 21);
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().2), 1);
    // Twenty-one build rows share one non-NULL hash key. The planning
    // estimate remains a pass, but execution knows the actual hash NDV.
    run(&mut session, "CREATE TABLE rf_cost_duplicates(k INT)");
    run(
        &mut session,
        "INSERT INTO rf_cost_duplicates SELECT 7 FROM generate_series(1,21) g",
    );
    run(&mut session, "INSERT INTO rf_cost_duplicates VALUES(NULL)");
    let duplicates = "SELECT p.k FROM rf_cost_probe p JOIN rf_cost_duplicates b ON p.k=b.k";
    let plan = run(&mut session, &format!("EXPLAIN {duplicates}"));
    assert!(
        format!("{:?}", plan.rows).contains("build-right: pass (build=22.00, probe=100.00"),
        "{:?}",
        plan.rows
    );
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(
        run(&mut session, duplicates).rows,
        vec![vec![Cell::Int(7)]; 21]
    );
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().1), 1);
    println!("non-primary integer plan: 1/100 IN; 21/100 PASS; actual rows 1 and 21");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn date_runtime_filter_prunes_blocks_and_preserves_join_semantics() {
    let path = std::env::temp_dir().join(format!(
        "mors-rf-date-{}-{}",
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
    let sql = "SELECT p.v,b.v FROM rf_date_probe p JOIN rf_date_build b ON p.k=b.k AND p.v>b.v JOIN rf_date_dim d ON b.v=d.v";
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    assert!(
        explain
            .rows
            .iter()
            .any(|row| matches!(&row[0], Cell::Text(line) if line.contains("Runtime Filter")))
    );
    RUNTIME_BLOCK_TRACE.with(|n| n.set(0));
    let rows = run(&mut session, sql).rows;
    assert_eq!(rows.len(), 3);
    assert!(rows.contains(&vec![Cell::Int(2999), Cell::Int(2998)]));
    assert!(rows.contains(&vec![Cell::Int(3000), Cell::Int(2998)]));
    assert!(rows.contains(&vec![Cell::Int(3000), Cell::Int(2999)]));
    let pruned = RUNTIME_BLOCK_TRACE.with(|n| n.get());
    assert!(pruned > 0, "no physical DATE blocks pruned");
    println!("date runtime filter blocks pruned={pruned}, rows={rows:?}");
    RUNTIME_BLOCK_TRACE.with(|n| n.set(0));
    let outer = run(
        &mut session,
        "SELECT COUNT(*) FROM rf_date_probe p LEFT JOIN rf_date_build b ON p.k=b.k",
    );
    assert_eq!(outer.rows, vec![vec![Cell::Int(9001)]]);
    assert_eq!(RUNTIME_BLOCK_TRACE.with(|n| n.get()), 0);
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
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert!(run(&mut session, gap).rows.is_empty());
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().0), 1);
    run(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn derived_group_consumes_join_chain_batches() {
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
    let direct = "SELECT q.label,COUNT(*) FROM (SELECT b.label FROM dj_probe p JOIN dj_build b ON p.k=b.k JOIN dj_dim d ON b.f=d.f) q GROUP BY q.label ORDER BY q.label";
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
    let leaf = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    let chain = BATCH_DERIVED_TRACE.with(|trace| *trace.borrow());
    let group = BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get());
    let fallback = BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get());
    let directions = DIRECT_BOUNDARY.with(|trace| trace.borrow().directions.clone());
    println!(
        "PASS chain leaf={leaf:?} parents={chain:?} group={group} fallback={fallback} directions={directions:?}"
    );
    assert!(leaf.0 > 0 && chain.1 >= 2 && group > 0 && directions.len() >= 2 && fallback == 0);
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
    CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
    CASCADE_FILTER_WIDTH_TRACE.with(|trace| trace.set(0));
    let actual = run(&mut session, selective);
    assert_eq!(actual.rows, expected.rows);
    let created = CASCADE_CREATED_TRACE.with(|trace| trace.get());
    let width = CASCADE_FILTER_WIDTH_TRACE.with(|trace| trace.get());
    assert!(
        created >= 2 && width >= 2,
        "created={created}, width={width}"
    );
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
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 0);
    let chained = "SELECT b.label,COUNT(*),COUNT(DISTINCT p.v),SUM(p.v) FROM jg_probe p JOIN (jg_build b JOIN jg_dim d ON b.flag=d.flag) ON p.k=b.k AND p.v>=b.flag WHERE p.v>b.flag GROUP BY b.label ORDER BY b.label LIMIT 2";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let chained_expected = run(&mut session, chained).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, chained).rows, chained_expected);
    assert_eq!(chained_expected, expected);
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 0);
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO jg_build VALUES(4,1,'x')");
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, sql).rows[1][1], Cell::Int(2));
    assert_eq!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()), 0);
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
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
    let rows = run(&mut session, "SELECT p.v,COUNT(DISTINCT p.v) FROM jgb_probe p JOIN jgb_build b ON p.k=b.k WHERE p.v>b.flag GROUP BY p.v").rows;
    assert_eq!(rows.len(), 10000);
    assert!(rows.iter().all(|row| row[1] == Cell::Int(1)));
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 0);
    assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get()), 1);
    // The first batch can prepare and charge a correlated semi filter before
    // group state exceeds its budget. Retrying must reuse a valid plan and
    // return the same complete result through the external aggregate.
    run(&mut session, "CREATE TABLE jgb_semi(k INT, flag INT)");
    run(&mut session, "INSERT INTO jgb_semi VALUES(1,1),(1,2)");
    BATCH_JOIN_GROUP_TRACE.with(|trace| trace.set(0));
    BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
    let rows = run(&mut session, "SELECT p.v,COUNT(DISTINCT p.v) FROM jgb_probe p JOIN jgb_build b ON p.k=b.k WHERE EXISTS(SELECT 1 FROM jgb_semi s WHERE s.k=p.k AND s.flag>b.flag) GROUP BY p.v").rows;
    assert_eq!(rows.len(), 10000);
    assert!(rows.iter().all(|row| row[1] == Cell::Int(1)));
    assert!(BATCH_JOIN_GROUP_TRACE.with(|trace| trace.get()) > 0);
    assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get()), 1);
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
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    BATCH_LEAF_FILTER_TRACE.with(|trace| trace.set(0));
    let actual = run(&mut session, sql).rows;
    assert_eq!(actual, baseline);
    assert_eq!(actual, vec![vec![Cell::Int(2)]]);
    let trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    println!(
        "signed batch: batches={} scanned={} materialized={}",
        trace.0, trace.1, trace.2
    );
    assert!(trace.0 >= 3);
    assert_eq!(trace.1, 2501);
    assert_eq!(trace.2, 2);

    // A pushed filter on the scanned side must not force the row join path.
    // The predicate column is projected independently of the join key, and
    // NULL and duplicate build keys retain the ordinary SQL semantics.
    let filtered = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE p.payload>1 AND b.flag=1 ORDER BY p.k";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    let expected = run(&mut session, filtered).rows;
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(run(&mut session, filtered).rows, expected);
    assert_eq!(expected, vec![vec![Cell::Int(2)]]);
    let trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    assert!(
        trace.0 >= 3,
        "filtered probe did not use batches: {trace:?}"
    );
    assert_eq!((trace.1, trace.2), (2501, 1));
    assert_eq!(BATCH_LEAF_FILTER_TRACE.with(|trace| trace.get()), 2);
    println!(
        "filtered batch: scanned={}, typed_filter_rows=2, materialized={}",
        trace.1, trace.2
    );

    let duplicates = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE p.payload<2 AND b.flag=1 ORDER BY p.k";
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(&mut session, duplicates).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    assert!(BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);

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
    BATCH_LEAF_FILTER_TRACE.with(|trace| trace.set(0));
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(run(&mut session, decimal).rows, expected);
    assert_eq!(expected, vec![vec![Cell::Int(2)]]);
    // Decimal literal comparison is not admitted by the typed evaluator.
    assert!(BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);
    assert_eq!(BATCH_LEAF_FILTER_TRACE.with(|trace| trace.get()), 0);
    let decimal_integer = "SELECT p.k FROM bp_projected p JOIN bp_build b ON p.k=b.k WHERE p.amount>1 AND b.flag=1 ORDER BY p.k";
    BATCH_LEAF_FILTER_TRACE.with(|trace| trace.set(0));
    assert_eq!(run(&mut session, decimal_integer).rows, expected);
    assert!(BATCH_LEAF_FILTER_TRACE.with(|trace| trace.get()) > 0);

    run(&mut session, "INSERT INTO bp_probe VALUES(2,NULL)");
    let null_filter = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE p.payload IS NULL AND b.flag=1";
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(&mut session, null_filter).rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);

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
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(run(&mut session, multi).rows, expected);
    assert_eq!(
        expected,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    let multi_trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    assert!(multi_trace.0 >= 3);
    assert_eq!((multi_trace.1, multi_trace.2), (2504, 2));

    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(
            &mut session,
            "SELECT p.payload FROM bp_text p JOIN bp_build b ON p.k=b.k WHERE b.flag=1"
        )
        .rows,
        vec![vec![Cell::Text("abc".into())]; 3]
    );
    let text_trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    assert!(text_trace.0 >= 3);
    assert_eq!((text_trace.1, text_trace.2), (2500, 2));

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
    BATCH_INTERMEDIATE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0));
    BATCH_BUILD_TRACE.with(|trace| *trace.borrow_mut() = (0, 0));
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
    assert!(BATCH_INTERMEDIATE_TRACE.with(|trace| trace.borrow().0) > 0);
    assert!(BATCH_BUILD_TRACE.with(|trace| trace.borrow().0) > 0);

    // A complete but large text scan must retain the old bounded path.
    run(
        &mut session,
        "CREATE TABLE bp_large_text(k INT, payload TEXT)",
    );
    run(
        &mut session,
        "INSERT INTO bp_large_text SELECT result,repeat('x',20000) FROM generate_series(0,99,1) g",
    );
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(run(&mut session, "SELECT length(p.payload) FROM bp_large_text p JOIN bp_build b ON p.k=b.k WHERE b.flag=1").rows,
        vec![vec![Cell::Int(20000)]; 3]);
    assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));

    // Preserve both unmatched sides when a hash key exists but its residual
    // rejects the candidate, and retain NULLs and duplicate matches.
    for mode in ["LEFT", "RIGHT", "FULL"] {
        let sql = format!(
            "SELECT b.k,t.k FROM bp_build b {mode} JOIN bp_text_build t ON b.k=t.k AND t.label='abc' AND b.flag<=t.flag ORDER BY b.k,t.k"
        );
        BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
        let expected = run(&mut session, &sql).rows;
        BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
        BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
        assert_eq!(run(&mut session, &sql).rows, expected);
        assert!(
            BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0,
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
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(&mut session, "SELECT p.k FROM bp_legacy p JOIN bp_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1").rows,
        vec![vec![Cell::Int(2)]]
    );
    let legacy = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    println!(
        "unsealed rows: batches={} scanned={} materialized={}",
        legacy.0, legacy.1, legacy.2
    );
    assert_eq!(legacy, (1, 100, 2));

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
        assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));
        println!("wide projection: scan allowance exceeds budget; used existing path");
    }

    // Write transactions retain the row path and see their own changes.
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO bp_build VALUES(3,1)");
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(&mut session, sql).rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));
    run(&mut session, "ROLLBACK");
    assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(2)]]);

    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(
            &mut session,
            "SELECT COUNT(*) FROM bp_probe p LEFT JOIN bp_build b ON p.k=b.k"
        )
        .rows,
        vec![vec![Cell::Int(2503)]]
    );
    assert!(BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_runtime_filter_drop_in_pass_and_outer() {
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
        RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
        let rows = run(session, sql).rows;
        let trace = RUNTIME_FILTER_TRACE.with(|t| *t.borrow());
        (rows, trace)
    };
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=0",
    );
    assert!(rows.is_empty());
    assert_eq!(trace, (1, 0, 0, 0));
    println!("empty build: probe rows={}", trace.3);
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(trace, (0, 1, 0, 2));
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(trace, (0, 1, 0, 2));
    println!(
        "duplicate/null build, key-only projection: probe rows={}",
        trace.3
    );
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k<b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(4)]]);
    assert_eq!(trace, (0, 0, 0, 0));
    for sql in [
        "CREATE TABLE rf_decimal_probe(k DECIMAL(10,2))",
        "INSERT INTO rf_decimal_probe VALUES(1.00),(NULL)",
        "CREATE TABLE rf_decimal_build(k DECIMAL(10,2))",
        "INSERT INTO rf_decimal_build VALUES(1.00),(NULL)",
    ] {
        run(&mut session, sql);
    }
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_decimal_probe p JOIN rf_decimal_build b ON p.k=b.k",
    );
    assert_eq!(rows, vec![vec![Cell::Int(1)]]);
    // Round 18: safe same-type DECIMAL equality keys now participate in Runtime Filter pruning.
    assert_eq!(trace, (0, 0, 1, 2));
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p LEFT JOIN rf_build b ON p.k=b.k AND b.flag=0",
    );
    assert_eq!(rows, vec![vec![Cell::Int(20001)]]);
    assert_eq!(trace.0 + trace.1, 0);
    run(&mut session, "DELETE FROM rf_build");
    run(&mut session, "INSERT INTO rf_build VALUES(NULL,1)");
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert!(rows.is_empty());
    assert_eq!(trace, (1, 0, 0, 0));
    run(&mut session, "DELETE FROM rf_build");
    run(
        &mut session,
        "INSERT INTO rf_build SELECT result,1 FROM generate_series(0,9999,1) g",
    );
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(10000)]]);
    assert_eq!(trace, (0, 1, 0, 10000));
    println!("10000 unique keys: probe rows={}", trace.3);
    run(&mut session, "INSERT INTO rf_build VALUES(10000,1)");
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(10001)]]);
    assert_eq!(trace, (0, 0, 1, 20001));
    println!("10001 unique keys: probe rows={}", trace.3);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn direct_boundary_sql_probe() {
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

#[test]
fn w4_p1f2_r3_combined_carrier_primary() {
    if std::env::var_os("MORS_P1F2_R3_CHILD").is_some() {
        let path = std::env::temp_dir().join(format!("mors-p1f2-r3-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE r3_probe(k INT,v INT)",
            "CREATE TABLE r3_target(k INT PRIMARY KEY,enabled INT)",
            "INSERT INTO r3_probe SELECT 1,result FROM generate_series(1,10000,1) g",
            "INSERT INTO r3_target VALUES(1,1),(2,0)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
        BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.set(0));
        let rows = session.execute("SELECT p.v,COUNT(DISTINCT p.v) FROM r3_probe p JOIN r3_target t ON p.k=t.k WHERE t.enabled=1 GROUP BY p.v", &[], false).unwrap().rows;
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
        assert_eq!(rows.len(), 10000);
        assert!(rows.iter().all(|row| row[1] == Cell::Int(1)));
        let mut keys: Vec<_> = rows.iter().map(|row| row[0].clone()).collect();
        keys.sort_by_key(|cell| match cell {
            Cell::Int(value) => *value,
            _ => unreachable!(),
        });
        assert_eq!(keys, (1..=10000).map(Cell::Int).collect::<Vec<_>>());
        assert_eq!(BATCH_JOIN_GROUP_FALLBACK_TRACE.with(|trace| trace.get()), 1);
        println!("RESULT={}", rows.len());
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
        return;
    }
    let off = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::w4_p1f2_r3_combined_carrier_primary",
            "--nocapture",
        ])
        .env("MORS_P1F2_R3_CHILD", "1")
        .env_remove("MORS_JOIN_EVENTS")
        .env_remove("MORS_BATCH_TELEMETRY")
        .join_test_output()
        .unwrap();
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stderr)
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::w4_p1f2_r3_combined_carrier_primary",
            "--nocapture",
        ])
        .env("MORS_P1F2_R3_CHILD", "1")
        .env("MORS_JOIN_EVENTS", "1")
        .env_remove("MORS_BATCH_TELEMETRY")
        .join_test_output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() || !output.status.success() {
        eprintln!("{stderr}");
    }
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let off_stdout = String::from_utf8(off.stdout).unwrap();
    let on_stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        off_stdout.lines().find(|l| l.starts_with("RESULT=")),
        on_stdout.lines().find(|l| l.starts_with("RESULT="))
    );
    let events: Vec<serde_json::Value> = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("mors_join_event "))
        .map(|l| serde_json::from_str(l.split(" event_seq=").next().unwrap()).unwrap())
        .collect();
    let edge = events
        .iter()
        .find(|e| e["record_type"] == "join_group_carrier" && e["retry_to"].is_number())
        .expect("carrier retry");
    for (root, carrier, account, attempt) in [
        (&edge["retry_from"], "batch", "provisional_batch", 1),
        (&edge["retry_to"], "row", "retry_result", 2),
    ] {
        let parent = events
            .iter()
            .find(|e| e["record_type"] == "invocation" && e["invocation"] == *root)
            .unwrap();
        assert_eq!(parent["delivery_accounting"], "delegated_to_retry");
        assert_eq!(parent["carrier_delivery_accounting"], account);
        let child = events
            .iter()
            .find(|e| {
                e["record_type"] == "invocation"
                    && e["parent_invocation"] == *root
                    && e["primary_retry"] == true
            })
            .expect("primary retry child");
        assert_eq!(child["retry_edge"], edge["invocation"]);
        assert_eq!(child["carrier"], carrier);
        assert_eq!(child["carrier_attempt"], attempt);
        assert_eq!(child["delivery_accounting"], account);
        assert_eq!(child["carrier_delivery_accounting"], account);
        assert_eq!(child["retry_from"], *root);
        assert_eq!(
            child["carrier_retry_from"],
            if carrier == "row" {
                edge["retry_from"].clone()
            } else {
                serde_json::Value::Null
            }
        );
        assert_eq!(child["statement_id"], edge["statement_id"]);
        assert!(child["delivered_rows"].as_u64().unwrap_or(0) > 0);
        assert_eq!(parent["delivered_rows"], child["delivered_rows"]);
    }
    let accepted: u64 = events
        .iter()
        .filter(|e| {
            e["record_type"] == "invocation"
                && e["retry_edge"] == edge["invocation"]
                && e["delivery_accounting"] == "retry_result"
        })
        .map(|e| e["delivered_rows"].as_u64().unwrap_or(0))
        .sum();
    assert_eq!(accepted, 10000);
}

#[test]
fn w4_p1f2_r3_spill_final_batch_stage() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::external_join_feeds_bounded_mark_group_batches",
            "--nocapture",
        ])
        .env("MORS_JOIN_EVENTS", "1")
        .env_remove("MORS_BATCH_TELEMETRY")
        .join_test_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
        eprintln!("{stderr}");
    }
    let events: Vec<serde_json::Value> = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("mors_join_event "))
        .map(|l| serde_json::from_str(l.split(" event_seq=").next().unwrap()).unwrap())
        .collect();
    let event = events
        .iter()
        .find(|e| {
            e["record_type"] == "invocation"
                && e["path"] == "row_spill"
                && e["output_stage"] == "emit_final_batch"
        })
        .expect("actual final batch event");
    assert_eq!(event["status"], "complete");
    assert!(event["delivered_rows"].as_u64().unwrap_or(0) > 0);
    let partitions: Vec<_> = events
        .iter()
        .filter(|e| {
            e["record_type"] == "join_partition"
                && e["statement_id"] == event["statement_id"]
                && e["route"] == event["route"]
                && e["node"] == event["node"]
                && e["invocation"] == event["invocation"]
                && e["active_build_attempt"] == event["active_build_attempt"]
        })
        .collect();
    assert_eq!(partitions.len(), 64);
    assert_eq!(event["partition_count"], 64);
    // The frozen caller trace for this synthetic fixture records 100 rows
    // and 2,500 frame bytes on each side; hash seeds may redistribute partitions.
    assert_eq!(event["delivered_rows"], 100);
    assert_eq!(event["downstream_success_rows"], 100);
    assert_eq!(
        partitions
            .iter()
            .map(|p| p["left_frame_bytes"].as_u64().unwrap())
            .sum::<u64>(),
        2500
    );
    assert_eq!(
        partitions
            .iter()
            .map(|p| p["right_frame_bytes"].as_u64().unwrap())
            .sum::<u64>(),
        2500
    );
    let mut indices: Vec<_> = partitions
        .iter()
        .map(|part| {
            assert_eq!(part["status"], "complete");
            assert!(part["left_frame_bytes"].is_u64());
            assert!(part["right_frame_bytes"].is_u64());
            part["partition"].as_u64().unwrap()
        })
        .collect();
    indices.sort_unstable();
    assert_eq!(indices, (0..64).collect::<Vec<_>>());
}

#[test]
fn w4_p1f2_r3_final_batch_callback_result() {
    if std::env::var_os("MORS_P1F2_R3_CALLBACK_CHILD").is_some() {
        let _statement = diagnostic::Statement::start("test-callback");
        for scenario in ["complete", "stop", "error"] {
            let event = diagnostic::Event::new("legacy", scenario.into(), 1);
            let mut calls = 0;
            let result = emit_final_spill_batch(Some(&event), || {
                calls += 1;
                match scenario {
                    "stop" => Ok(false),
                    "error" => Err(Error::new(1317, "70100", "injected cancellation")),
                    _ => Ok(true),
                }
            });
            finish_node_observation(&event, &result);
            assert_eq!(calls, 1);
            match scenario {
                "stop" => assert!(!result.unwrap()),
                "error" => assert_eq!(result.unwrap_err().code, 1317),
                _ => assert!(result.unwrap()),
            }
        }
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::w4_p1f2_r3_final_batch_callback_result",
            "--nocapture",
        ])
        .env("MORS_P1F2_R3_CALLBACK_CHILD", "1")
        .env("MORS_JOIN_EVENTS", "1")
        .env("MORS_EXEC_ENGINE", "legacy")
        .join_test_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
        eprintln!("{stderr}");
    }
    let events: Vec<serde_json::Value> = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("mors_join_event "))
        .map(|l| serde_json::from_str(l.split(" event_seq=").next().unwrap()).unwrap())
        .collect();
    for (scenario, status, code) in [
        ("complete", "complete", None),
        ("stop", "stopped", None),
        ("error", "error", Some(1317)),
    ] {
        let event = events.iter().find(|e| e["node"] == scenario).unwrap();
        assert_eq!(event["output_stage"], "emit_final_batch");
        assert_eq!(event["status"], status);
        assert_eq!(event["error_code"].as_u64(), code);
    }
}
