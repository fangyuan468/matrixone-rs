use super::route;
use super::route::{LAST_ROUTE, Mode, TEST_MODE};
use crate::batch::lease::Budget;
use crate::engine::{Engine, Session};
use crate::types::{Cell, Reply};

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

fn test_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mors-b3-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ))
}

#[test]
fn w4_p1f3_typed_sql_detail_is_independent() {
    use super::cte::TEST_CTE_DETAIL;
    use crate::batch::TEST_CTE_TELEMETRY;

    let engine = Engine::open_column_candidate(&test_path("cte-detail")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        "INSERT INTO source_rows VALUES (1,18.00,0.00,'1995-12-01'), (2,NULL,0.00,'1995-12-01')",
        "INSERT INTO sellers VALUES (1,'one','address','1'), (2,'two','address','2')",
    ] {
        sql(&mut session, statement);
    }
    let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
    TEST_MODE.set(Some(Mode::Vector));
    TEST_CTE_TELEMETRY.set(Some(false));
    let trace_ids_before = crate::batch::TEST_CTE_QUERY_ID_BUILDS.get();
    let expected = sql(&mut session, statement);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    if std::env::var_os("MORS_EXEC_ROUTE_TRACE").is_none() {
        assert_eq!(
            crate::batch::TEST_CTE_QUERY_ID_BUILDS.get(),
            trace_ids_before
        );
    }
    TEST_CTE_DETAIL.with(|detail| *detail.borrow_mut() = None);
    TEST_CTE_TELEMETRY.set(Some(true));
    session.execute(statement, &[], true).unwrap();
    assert!(TEST_CTE_DETAIL.with(|detail| detail.borrow().is_none()));
    let actual = sql(&mut session, statement);
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&expected.columns).unwrap()
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    TEST_CTE_DETAIL.with(|detail| {
        let detail = detail.borrow();
        let detail = detail.as_ref().unwrap();
        assert!(detail.has_query_id && detail.complete);
        assert_eq!(
            (detail.spool_rows, detail.max_rows, detail.join_rows),
            (2, 2, 2)
        );
        assert_eq!((detail.max_bytes, detail.join_bytes), (Some(32), Some(48)));
        assert_eq!(detail.payload_bytes, Some(56));
        assert!(detail.capacity_bytes.unwrap() > detail.payload_bytes.unwrap());
        assert!(detail.spool_budget_bytes.unwrap() >= detail.capacity_bytes.unwrap());
        assert!(detail.max_first_ns.unwrap() <= detail.max_last_ns.unwrap());
        assert!(detail.max_last_ns.unwrap() <= detail.join_first_ns.unwrap());
        assert!(detail.join_first_ns.unwrap() <= detail.join_last_ns.unwrap());
    });
    sql(&mut session, "DELETE FROM sellers WHERE k=1");
    crate::cte_diagnostics::TEST_EVENTS.with(|events| events.borrow_mut().clear());
    assert!(sql(&mut session, statement).rows.is_empty());
    crate::cte_diagnostics::TEST_EVENTS.with(|events| {
        assert!(
            events
                .borrow()
                .iter()
                .any(|event| event.contains("event=terminal ")
                    && event.contains("status=ok_empty")
                    && event.contains("spool_rows=2"))
        );
    });
    sql(
        &mut session,
        "INSERT INTO sellers VALUES (1,'one','address','1')",
    );
    for enabled in [false, true] {
        use crate::cte_diagnostics::TEST_EVENTS;
        TEST_CTE_TELEMETRY.set(Some(enabled));
        let parent = Budget::new(128 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let cancel = session.cancel.clone();
        route::TEST_READ_HOOK.with(|slot| {
            let cancel = cancel.clone();
            *slot.borrow_mut() = Some(Box::new(move |_| {
                cancel.store(true, std::sync::atomic::Ordering::Release)
            }));
        });
        TEST_EVENTS.with(|events| events.borrow_mut().clear());
        LAST_ROUTE.set(None);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1317
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(parent.used(), 0);
        TEST_EVENTS.with(|events| {
            let events = events.borrow();
            assert_eq!(
                events.iter().any(|event| event.contains("event=terminal")
                    && event.contains("status=cancelled")
                    && event.contains("completes=0")),
                enabled,
                "{events:#?}"
            );
            assert_eq!(
                events
                    .iter()
                    .any(|event| event.contains("event=execution_terminal")
                        && event.contains("status=cancelled")
                        && event.contains("error_code=1317")
                        && event.contains("query_budget_used=0")
                        && event.contains("parent_budget_used=0")),
                enabled,
                "{events:#?}"
            );
        });
        route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
        cancel.store(false, std::sync::atomic::Ordering::Release);
        let small = Budget::new(256);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
        TEST_EVENTS.with(|events| events.borrow_mut().clear());
        LAST_ROUTE.set(None);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1037
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(small.used(), 0);
        TEST_EVENTS.with(|events| {
            let events = events.borrow();
            assert_eq!(
                events.iter().any(|event| event.contains("event=terminal")
                    && event.contains("status=error")
                    && event.contains("completes=0")),
                enabled,
                "{events:#?}"
            );
            assert_eq!(
                events
                    .iter()
                    .any(|event| event.contains("event=execution_terminal")
                        && event.contains("status=resource_exhausted")
                        && event.contains("error_code=1037")
                        && event.contains("query_budget_used=0")
                        && event.contains("parent_budget_used=0")),
                enabled,
                "{events:#?}"
            );
        });
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    }
    // Both SQL routes must survive a writer that really returns an I/O error.
    use crate::cte_diagnostics::{TEST_FAIL_DIAGNOSTIC, TEST_FAILED_WRITES};
    TEST_FAIL_DIAGNOSTIC.set(true);
    TEST_FAILED_WRITES.set(0);
    let failed_io_parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(failed_io_parent.clone()));
    TEST_MODE.set(Some(Mode::Legacy));
    let legacy_query = "WITH a AS (SELECT k FROM source_rows) SELECT k FROM a";
    assert_eq!(sql(&mut session, legacy_query).rows.len(), 2);
    assert!(TEST_FAILED_WRITES.get() > 0);
    TEST_FAILED_WRITES.set(0);
    TEST_MODE.set(Some(Mode::Vector));
    assert_eq!(sql(&mut session, statement).rows, expected.rows);
    assert!(TEST_FAILED_WRITES.get() > 0);

    TEST_FAILED_WRITES.set(0);
    // The I/O error is returned after the read hook sets cancellation.
    TEST_CTE_TELEMETRY.set(Some(true));
    let cancel = session.cancel.clone();
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| {
            cancel.store(true, std::sync::atomic::Ordering::Release)
        }));
    });
    route::TEST_READ_ERROR.set(true);
    crate::cte_diagnostics::TEST_EVENTS.with(|events| events.borrow_mut().clear());
    let error = session.execute(statement, &[], false).unwrap_err();
    route::TEST_READ_ERROR.set(false);
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    cancel.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        (error.code, error.state, error.message.as_str()),
        (1205, "HY000", "injected scan I/O failure")
    );
    crate::cte_diagnostics::TEST_EVENTS.with(|events| {
        let events = events.borrow();
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=terminal ") && event.contains("status=error")),
            "{events:#?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=execution_terminal ")
                    && event.contains("status=error")
                    && event.contains("error_code=1205")),
            "{events:#?}"
        );
    });
    assert!(TEST_FAILED_WRITES.get() > 0);
    TEST_FAIL_DIAGNOSTIC.set(false);
    assert_eq!(sql(&mut session, statement).rows, expected.rows);

    // A later I/O failure retains the sealed spool and both consumed prefixes.
    super::cte::TEST_AFTER_CTE_JOIN.set(false);
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| {
            if super::cte::TEST_AFTER_CTE_JOIN.get() {
                cancel.store(true, std::sync::atomic::Ordering::Release);
                route::TEST_READ_ERROR.set(true);
            }
        }));
    });
    crate::cte_diagnostics::TEST_EVENTS.with(|events| events.borrow_mut().clear());
    let error = session.execute(statement, &[], false).unwrap_err();
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    route::TEST_READ_ERROR.set(false);
    cancel.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        (error.code, error.state, error.message.as_str()),
        (1205, "HY000", "injected scan I/O failure")
    );
    crate::cte_diagnostics::TEST_EVENTS.with(|events| {
        let events = events.borrow();
        let terminal = events
            .iter()
            .find(|event| event.contains("event=terminal "))
            .unwrap();
        assert!(
            terminal.contains("status=error")
                && terminal.contains("memo_generation=1")
                && terminal.contains("completes=1")
                && terminal.contains("max_rows=2")
                && terminal.contains("join_rows=2"),
            "{terminal}"
        );
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=execution_terminal ")
                    && event.contains("status=error")
                    && event.contains("error_code=1205")),
            "{events:#?}"
        );
    });
    assert_eq!(failed_io_parent.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    sql(
        &mut session,
        "INSERT INTO source_rows SELECT result, CAST('1.00' AS DECIMAL(15,2)), CAST('0.00' AS DECIMAL(15,2)), DATE '1995-12-01' FROM generate_series(3,4100) g",
    );
    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    TEST_CTE_TELEMETRY.set(Some(true));
    crate::cte_diagnostics::TEST_EVENTS.with(|events| events.borrow_mut().clear());
    assert_eq!(sql(&mut session, statement).rows, actual.rows);
    assert_eq!(parent.used(), 0);
    crate::cte_diagnostics::TEST_EVENTS.with(|events| {
        let events = events.borrow();
        let terminal = events
            .iter()
            .find(|event| event.contains("event=terminal "))
            .unwrap();
        let number = |field: &str| {
            terminal
                .split_whitespace()
                .find_map(|part| part.strip_prefix(field))
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        assert_eq!(number("spool_rows="), 4100);
        assert_eq!(number("max_rows="), 4100);
        assert_eq!(number("join_rows="), 4100);
        assert!(
            number("capacity_peak_bytes=") > number("capacity_bytes="),
            "{terminal}"
        );
    });
    for enabled in [false, true] {
        TEST_CTE_TELEMETRY.set(Some(enabled));
        crate::cte_diagnostics::TEST_EVENTS.with(|events| events.borrow_mut().clear());
        super::cte::TEST_CANCEL_AFTER_APPEND.set(true);
        LAST_ROUTE.set(None);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1317
        );
        super::cte::TEST_CANCEL_AFTER_APPEND.set(false);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(parent.used(), 0);
        crate::cte_diagnostics::TEST_EVENTS.with(|events| {
            let events = events.borrow();
            assert_eq!(
                events.iter().any(|event| event.contains("event=stage_cpu ")
                    && event.contains("stage=append_seal ")
                    && event.contains("status=cancelled")
                    && event.contains("seal_cpu_ns=unavailable")),
                enabled,
                "{events:#?}"
            );
            assert_eq!(
                events.iter().any(|event| event.contains("event=terminal ")
                    && event.contains("status=cancelled")
                    && event.contains("completes=0")
                    && event.contains("appended_rows=1024")
                    && event.contains("memo_generation=none")),
                enabled,
                "{events:#?}"
            );
            assert_eq!(
                events
                    .iter()
                    .any(|event| event.contains("event=execution_terminal")
                        && event.contains("status=cancelled")
                        && event.contains("query_budget_used=0")),
                enabled,
                "{events:#?}"
            );
        });
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);
    }
    assert_eq!(sql(&mut session, statement).rows, actual.rows);
    assert_eq!(parent.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    TEST_CTE_TELEMETRY.set(None);
    TEST_MODE.set(None);
}

#[test]
fn w4_p1d2_order_by_resolves_projection_before_source() {
    use super::cte::{TEST_METRICS, TestMetrics};

    let engine = Engine::open_column_candidate(&test_path("cte-order-alias")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        "INSERT INTO source_rows VALUES (1,18.00,0.00,'1995-12-01'), (2,18.00,0.00,'1995-12-01')",
        "INSERT INTO sellers VALUES (1,'z','address one','1'), (2,'a','address two','2')",
    ] {
        sql(&mut session, statement);
    }
    for (projection, ordering) in [
        ("s.k AS actual_k, s.name AS k", "k"),
        ("s.k AS actual_k, s.name AS k", "(k)"),
        ("s.k AS name, s.name", "(name) ASC"),
    ] {
        let query = format!(
            "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT {projection}, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY {ordering}"
        );
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, &query);
        assert_eq!(expected.rows[0][0], Cell::Int(2));

        for mode in [Mode::Auto, Mode::Vector] {
            TEST_MODE.set(Some(mode));
            TEST_METRICS.set(TestMetrics::default());
            assert_eq!(sql(&mut session, &query).rows, expected.rows);
            assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        }
    }
}

#[test]
fn w4_p1f3_source_scan_cold_q15_sql() {
    use crate::batch::TEST_CTE_TELEMETRY;
    use crate::cte_diagnostics::TEST_EVENTS;
    use crate::rocks::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };

    let engine = Engine::open_column_candidate(&test_path("cte-source-cold")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        "INSERT INTO source_rows VALUES (1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(3,NULL,0.00,'1996-01-01'),(1,100.00,0.00,'1996-03-01')",
        "INSERT INTO sellers VALUES (1,'one','address','1'),(2,'two','address','2')",
    ] {
        sql(&mut session, statement);
    }
    let db = engine.test_db();
    let schema = {
        let tx = db.begin_read().unwrap();
        let view = View::Read(&tx, 0, None);
        let _access = view.column_access();
        view.schema("default.source_rows").unwrap()
    };
    assert!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 10,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap()
        .is_some()
    );
    let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
    TEST_CTE_TELEMETRY.set(Some(false));
    TEST_EVENTS.with(|events| events.borrow_mut().clear());
    TEST_MODE.set(Some(Mode::Legacy));
    let disabled_rows = sql(&mut session, statement).rows;
    TEST_EVENTS.with(|events| assert!(events.borrow().is_empty()));
    TEST_CTE_TELEMETRY.set(Some(true));
    session.execute(statement, &[], true).unwrap();
    TEST_EVENTS.with(|events| assert!(events.borrow().is_empty()));
    let mut results = Vec::new();
    for mode in [Mode::Legacy, Mode::Vector] {
        TEST_MODE.set(Some(mode));
        TEST_EVENTS.with(|events| events.borrow_mut().clear());
        let result = sql(&mut session, statement);
        if mode == Mode::Vector {
            assert_eq!(LAST_ROUTE.get(), Some(mode));
        }
        TEST_EVENTS.with(|events| {
            let events = events.borrow();
            for event in events.iter() {
                println!("source_scan_sql mode={mode:?} {event}");
            }
            let starts: Vec<_> = events.iter().filter(|e| e.contains("event=source_scan_start ")).collect();
            let terminals: Vec<_> = events.iter().filter(|e| e.contains("event=source_scan_terminal ")).collect();
            let expected = if mode == Mode::Legacy {
                vec![("1", "cold_batches", "4"), ("2", "hot_rows", "0")]
            } else {
                vec![("1", "morsel_stream", "4")]
            };
            assert_eq!(starts.len(), expected.len(), "{events:#?}");
            assert_eq!(terminals.len(), expected.len(), "{events:#?}");
            for (id, kind, rows) in expected {
                for (event, name) in [(starts.iter().find(|e| e.contains(&format!("physical_scan_id={id} "))), "start"), (terminals.iter().find(|e| e.contains(&format!("physical_scan_id={id} "))), "terminal")] {
                    let event = event.unwrap_or_else(|| panic!("missing {name} for {id}: {events:#?}"));
                    assert!(event.contains("producer_run=1 producer_cte=0:0 ") && event.contains("attempt=1 ") && event.contains(&format!("scan_kind={kind}")), "{event}");
                    if name == "terminal" {
                        assert!(event.contains(&format!(" rows={rows} ")) && event.contains("status=ok"), "{event}");
                    }
                }
            }
            if mode == Mode::Legacy {
                let first_hit = events.iter().position(|e| e.contains("event=memo_lookup") && e.contains("hit=true")).unwrap();
                assert!(!events[first_hit..].iter().any(|e| e.contains("event=source_scan_start")), "{events:#?}");
                for consumer in ["max", "join"] {
                    assert!(events.iter().any(|e| e.contains("event=consumer_close") && e.contains(&format!("consumer={consumer}")) && e.contains("memo_generation=1") && e.contains("rows=3")), "{events:#?}");
                }
            } else {
                assert!(events.iter().any(|e| e.contains("event=terminal ") && e.contains("producer_run=1 memo_generation=1 status=ok starts=1 completes=1 scan_starts=1 scan_rows=4") && e.contains("max_rows=3") && e.contains("join_rows=3") && e.contains("physical_scan_id=1")), "{events:#?}");
                let number = |line: &str, key: &str| -> u64 {
                    line.split_whitespace().find_map(|field| field.strip_prefix(key)).unwrap().parse().unwrap()
                };
                let scan = events.iter().find(|e| e.contains("event=stage_cpu ") && e.contains("stage=scan_group")).unwrap();
                assert!(number(scan, "cpu_ns=") > 0);
                let append = events.iter().find(|e| e.contains("event=stage_cpu ") && e.contains("stage=append_seal")).unwrap();
                assert!(number(append, "append_cpu_ns=") > 0);
                let _ = number(append, "seal_cpu_ns=");
                for (consumer, instance, bytes) in [("max", 1, 48), ("join", 2, 72)] {
                    let open = events.iter().find(|e| e.contains("event=consumer_cursor_open ") && e.contains(&format!("consumer={consumer} consumer_instance={instance} "))).unwrap();
                    let close = events.iter().find(|e| e.contains("event=consumer_cursor_close ") && e.contains(&format!("consumer={consumer} consumer_instance={instance} "))).unwrap();
                    assert!(open.contains("producer_run=1 memo_generation=1") && close.contains("producer_run=1 memo_generation=1 rows=3") && close.contains(&format!("logical_slot_bytes={bytes} ")) && close.contains("read_payload_bytes=unavailable"), "{close}");
                    let _ = number(close, "cpu_ns=");
                }
            }
        });
        results.push(result.rows);
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[0], disabled_rows);
    TEST_MODE.set(Some(Mode::Vector));
    TEST_EVENTS.with(|events| events.borrow_mut().clear());
    route::TEST_READ_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_| {
            if TEST_EVENTS.with(|events| {
                events
                    .borrow()
                    .iter()
                    .any(|event| event.contains("event=source_scan_start"))
            }) {
                route::TEST_READ_ERROR.set(true);
            }
        }));
    });
    let error = session.execute(statement, &[], false).unwrap_err();
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    route::TEST_READ_ERROR.set(false);
    assert_eq!(error.code, 1205);
    TEST_EVENTS.with(|events| {
        let events = events.borrow();
        for event in events.iter() {
            println!("source_scan_error {event}");
        }
        assert_eq!(
            events
                .iter()
                .filter(|event| event.contains("event=source_scan_start "))
                .count(),
            1,
            "{events:#?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=source_scan_terminal ")
                    && event.contains("physical_scan_id=1 ")
                    && event.contains("status=error")),
            "{events:#?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| event.contains("event=terminal ") && event.contains("completes=1")),
            "{events:#?}"
        );
    });
    TEST_EVENTS.with(|events| events.borrow_mut().clear());
    super::cte::TEST_CANCEL_BEFORE_CURSOR_NEXT.set(true);
    let error = session.execute(statement, &[], false).unwrap_err();
    super::cte::TEST_CANCEL_BEFORE_CURSOR_NEXT.set(false);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(error.code, 1317);
    TEST_EVENTS.with(|events| {
        let events = events.borrow();
        for event in events.iter() {
            println!("consumer_cancel {event}");
        }
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=consumer_cursor_open ")
                    && event.contains("consumer=max consumer_instance=1")),
            "{events:#?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=consumer_cursor_close ")
                    && event.contains("consumer=max consumer_instance=1")
                    && event.contains("rows=0")
                    && event.contains("status=error_or_cancelled")),
            "{events:#?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| event.contains("event=consumer_cursor_open ")
                    && event.contains("consumer=join")),
            "{events:#?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event.contains("event=execution_terminal ")
                    && event.contains("status=cancelled")
                    && event.contains("error_code=1317")
                    && event.contains("query_budget_used=0")
                    && event.contains("parent_budget_used=0")),
            "{events:#?}"
        );
    });
    TEST_CTE_TELEMETRY.set(None);
    TEST_MODE.set(None);
}

#[test]
fn w4_p1f3_column_memo_eviction_rescans() {
    use crate::batch::TEST_CTE_TELEMETRY;
    use crate::cte_diagnostics::TEST_EVENTS;

    let engine = Engine::open_column_candidate(&test_path("cte-source-rescan")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
    sql(
        &mut session,
        "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,90) g",
    );
    let query = "WITH a AS (SELECT k,pad FROM wide) SELECT (SELECT SUM(k) FROM a), OCTET_LENGTH((SELECT REPLACE(REPEAT('a',30000),'a',REPEAT('b',60)))), (SELECT SUM(k+0) FROM a)";
    TEST_MODE.set(Some(Mode::Legacy));
    TEST_CTE_TELEMETRY.set(Some(false));
    let expected = sql(&mut session, query).rows;
    TEST_EVENTS.with(|events| events.borrow_mut().clear());
    TEST_CTE_TELEMETRY.set(Some(true));
    assert_eq!(sql(&mut session, query).rows, expected);
    TEST_EVENTS.with(|events| {
        let events = events.borrow();
        for event in events.iter() {
            println!("source_scan_rescan {event}");
        }
        assert!(
            events.iter().any(|event| event.contains("event=memo_evict")
                && event.contains("memo_generation=1")),
            "{events:#?}"
        );
        let starts: Vec<_> = events
            .iter()
            .filter(|event| {
                event.contains("event=source_scan_start ")
                    && event.contains("producer_cte=0:0 ")
            })
            .collect();
        assert_eq!(starts.len(), 4, "{events:#?}");
        for (run, id, kind, rows) in [(1, 1, "cold_batches", 0), (1, 2, "hot_rows", 90), (2, 3, "cold_batches", 0), (2, 4, "hot_rows", 90)] {
            for event_name in ["source_scan_start", "source_scan_terminal"] {
                let event = events.iter().find(|event| event.contains(&format!("event={event_name} ")) && event.contains(&format!("producer_run={run} producer_cte=0:0 physical_scan_id={id} attempt=1 scan_kind={kind}"))).unwrap_or_else(|| panic!("missing scan event: {events:#?}"));
                if event_name == "source_scan_terminal" {
                    assert!(event.contains(&format!(" rows={rows} ")) && event.contains("status=ok"), "{event}");
                }
            }
        }
        let first = starts
            .iter()
            .find(|event| event.contains("producer_run=1 "))
            .expect("first producer scan");
        let second = starts
            .iter()
            .find(|event| event.contains("producer_run=2 "))
            .expect("second producer scan");
        let id = |line: &str| {
            line.split_whitespace()
                .find(|field| field.starts_with("physical_scan_id="))
                .unwrap()
                .to_owned()
        };
        assert_ne!(id(first), id(second), "{events:#?}");
    });
    TEST_CTE_TELEMETRY.set(None);
    TEST_MODE.set(None);
}

#[test]
fn w4_p1d2_real_sql_shared_spool() {
    use super::cte::{TEST_METRICS, TestMetrics};
    let engine = Engine::open_column_candidate(&test_path("cte-shared")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for ddl in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
    ] {
        sql(&mut session, ddl);
    }
    let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
    TEST_MODE.set(Some(Mode::Legacy));
    let empty = sql(&mut session, statement);
    assert!(empty.rows.is_empty());
    for mode in [Mode::Auto, Mode::Vector] {
        TEST_MODE.set(Some(mode));
        LAST_ROUTE.set(None);
        TEST_METRICS.set(TestMetrics::default());
        let actual = sql(&mut session, statement);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(actual.rows, empty.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&empty.columns).unwrap()
        );
        assert_eq!(
            TEST_METRICS.get(),
            TestMetrics {
                starts: 1,
                completes: 1,
                ..TestMetrics::default()
            }
        );
    }
    TEST_MODE.set(Some(Mode::Legacy));
    for insert in [
        "INSERT INTO sellers VALUES (1,'one','address one','123'), (1,'duplicate','addr','456'), (2,'two','address two','789'), (3,NULL,'address','000')",
        "INSERT INTO source_rows VALUES (1, 20.00, 0.10, '1995-12-01'), (2, 18.00, 0.00, '1996-02-29'), (3, NULL, 0.00, '1996-01-01'), (NULL, 10.00, 0.00, '1996-01-01'), (1, 100.00, 0.00, '1996-03-01')",
    ] {
        sql(&mut session, insert);
    }
    {
        use crate::rocks::ReadableDatabase;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
        };
        let db = engine.test_db();
        let source = {
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.source_rows").unwrap()
        };
        assert!(
            try_auto_seal_table(
                db,
                0,
                source.id.unwrap(),
                &source.primary,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 10,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                }
            )
            .unwrap()
            .is_some()
        );
    }
    let legacy = sql(&mut session, statement);
    assert_eq!(legacy.rows.len(), 3);
    for mode in [Mode::Auto, Mode::Vector] {
        TEST_MODE.set(Some(mode));
        LAST_ROUTE.set(None);
        TEST_METRICS.set(TestMetrics::default());
        let parent = Budget::new(128 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        crate::exec_guard::reset_stats();
        crate::join::DENY_STATS_READ.set(true);
        let actual = sql(&mut session, statement);
        crate::join::DENY_STATS_READ.set(false);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(crate::exec_guard::snapshot_stats().subquery_inner_scans, 0);
        assert_eq!(actual.rows, legacy.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&legacy.columns).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&actual.result_schema).unwrap(),
            serde_json::to_value(&legacy.result_schema).unwrap()
        );
        assert_eq!(
            TEST_METRICS.get(),
            TestMetrics {
                starts: 1,
                completes: 1,
                source_rows: 5,
                spool_rows: 4,
                max_rows: 4,
                join_rows: 4
            }
        );
        assert_eq!(parent.used(), 0);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    }
    let unqualified = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT k, name, address, phone, total_revenue FROM sellers, revenue WHERE k = supplier_no AND total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY k";
    TEST_MODE.set(Some(Mode::Legacy));
    let expected = sql(&mut session, unqualified);
    for mode in [Mode::Auto, Mode::Vector] {
        TEST_MODE.set(Some(mode));
        TEST_METRICS.set(TestMetrics::default());
        let actual = sql(&mut session, unqualified);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&expected.columns).unwrap()
        );
        assert_eq!(
            TEST_METRICS.get(),
            TestMetrics {
                starts: 1,
                completes: 1,
                source_rows: 5,
                spool_rows: 4,
                max_rows: 4,
                join_rows: 4
            }
        );
    }
    let unsupported = format!("{statement} LIMIT 1");
    TEST_MODE.set(Some(Mode::Legacy));
    let expected = sql(&mut session, &unsupported);
    TEST_MODE.set(Some(Mode::Vector));
    TEST_METRICS.set(TestMetrics::default());
    LAST_ROUTE.set(None);
    let actual = sql(&mut session, &unsupported);
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    assert_ne!(LAST_ROUTE.get(), Some(Mode::Vector));
    let unsupported_input = statement.replace("p * (1 - d)", "p + d");
    TEST_MODE.set(Some(Mode::Legacy));
    let expected = sql(&mut session, &unsupported_input);
    TEST_MODE.set(Some(Mode::Auto));
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(sql(&mut session, &unsupported_input).rows, expected.rows);
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    TEST_MODE.set(Some(Mode::Vector));
    assert_eq!(
        session
            .execute(&unsupported_input, &[], false)
            .unwrap_err()
            .code,
        1235
    );
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let cancel = session.cancel.clone();
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| {
            cancel.store(true, std::sync::atomic::Ordering::Release)
        }));
    });
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1317
    );
    assert_eq!(TEST_METRICS.get().starts, 1);
    assert_eq!(TEST_METRICS.get().completes, 0);
    assert_eq!(parent.used(), 0);
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    cancel.store(false, std::sync::atomic::Ordering::Release);
    route::TEST_READ_ERROR.set(true);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1205
    );
    assert_eq!(parent.used(), 0);
    route::TEST_READ_ERROR.set(false);
    let small = Budget::new(256);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1037
    );
    assert_eq!(small.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);

    sql(&mut session, "CREATE ROLE cte_reader");
    sql(
        &mut session,
        "CREATE USER cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_reader",
    );
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.source_rows TO cte_reader",
    );
    let identity = engine
        .internal_account_user("sys", "cte_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(
        reader.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.sellers TO cte_reader",
    );
    assert_eq!(sql(&mut reader, statement).rows, legacy.rows);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    sql(
        &mut session,
        "REVOKE SELECT ON TABLE default.source_rows FROM cte_reader",
    );
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(
        reader.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());

    let mut rr = engine.session();
    let mut rc = engine.session();
    sql(
        &mut rc,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut rr, "BEGIN");
    sql(&mut rc, "BEGIN");
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(sql(&mut rr, statement).rows, legacy.rows);
    assert_eq!(TEST_METRICS.get().starts, 1);
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(sql(&mut rc, statement).rows, legacy.rows);
    assert_eq!(TEST_METRICS.get().starts, 0);
    sql(
        &mut session,
        "INSERT INTO source_rows VALUES (3, 50.00, 0.00, '1996-01-01')",
    );
    assert_eq!(sql(&mut rr, statement).rows, legacy.rows);
    TEST_METRICS.set(TestMetrics::default());
    let fresh = sql(&mut rc, statement);
    assert_eq!(TEST_METRICS.get().starts, 0);
    assert_eq!(fresh.rows.len(), 1);
    TEST_MODE.set(Some(Mode::Legacy));
    assert_eq!(sql(&mut rc, statement).rows, fresh.rows);
    TEST_MODE.set(Some(Mode::Vector));
    sql(&mut rr, "ROLLBACK");
    sql(&mut rc, "ROLLBACK");
    let mut private_session = engine.session();
    sql(&mut private_session, "BEGIN");
    sql(
        &mut private_session,
        "INSERT INTO source_rows VALUES (2, 100.00, 0.00, '1996-01-01')",
    );
    TEST_METRICS.set(TestMetrics::default());
    let private = sql(&mut private_session, statement);
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    TEST_MODE.set(Some(Mode::Legacy));
    assert_eq!(sql(&mut private_session, statement).rows, private.rows);
    TEST_MODE.set(Some(Mode::Vector));
    sql(&mut private_session, "ROLLBACK");

    sql(
        &mut session,
        "CREATE VIEW source_view AS SELECT k,p,d,dt FROM source_rows",
    );
    let through_view = statement.replace("FROM source_rows WHERE", "FROM source_view WHERE");
    TEST_MODE.set(Some(Mode::Legacy));
    let view_expected = sql(&mut session, &through_view);
    TEST_MODE.set(Some(Mode::Vector));
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(sql(&mut session, &through_view).rows, view_expected.rows);
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    sql(
        &mut session,
        "INSERT INTO source_rows VALUES (NULL, 200.00, 0.00, '1996-01-01')",
    );
    TEST_MODE.set(Some(Mode::Legacy));
    assert!(sql(&mut session, statement).rows.is_empty());
    TEST_MODE.set(Some(Mode::Vector));
    assert!(sql(&mut session, statement).rows.is_empty());
    assert_eq!(TEST_METRICS.get().join_rows, TEST_METRICS.get().spool_rows);
    sql(&mut session, "DROP TABLE sellers");
    TEST_METRICS.set(TestMetrics::default());
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1146
    );
    assert_eq!(TEST_METRICS.get(), TestMetrics::default());
    TEST_MODE.set(None);
}

#[test]
fn w4_p1c3_inner_binding_tracks_instances_and_rejects_unbound_names() {
    use sqlparser::ast::{Expr, SetExpr, Statement};
    let Statement::Query(query) =
        crate::sql::parse("SELECT a.id = b.id, b.id = c.id FROM t AS a, t AS b, t AS c").unwrap()
    else {
        panic!("expected query");
    };
    let SetExpr::Select(select) = *query.body else {
        panic!("expected select");
    };
    let mut relation_schema = super::schema(vec![crate::types::Kind::Int]);
    relation_schema.fields[0].name = "id".into();
    let inputs = select
        .from
        .iter()
        .map(|source| (source.relation.clone(), relation_schema.clone()))
        .collect::<Vec<_>>();
    let mut expressions = select
        .projection
        .iter()
        .map(|item| match item {
            sqlparser::ast::SelectItem::UnnamedExpr(expr) => expr.clone(),
            _ => panic!("expected expression"),
        })
        .collect::<Vec<_>>();
    let ranges = crate::join::bind_inner_slots(&inputs, &mut expressions).unwrap();
    assert_eq!(ranges, vec![0..1, 1..2, 2..3]);
    assert_eq!(expressions[0].to_string(), "__mors_join_0 = __mors_join_1");
    assert_eq!(expressions[1].to_string(), "__mors_join_1 = __mors_join_2");
    let mut ambiguous = [Expr::Identifier(sqlparser::ast::Ident::new("id"))];
    assert!(crate::join::bind_inner_slots(&inputs, &mut ambiguous).is_err());
    let mut forged = [Expr::Identifier(sqlparser::ast::Ident::new(
        "__mors_join_0",
    ))];
    assert!(crate::join::bind_inner_slots(&inputs, &mut forged).is_err());
    let mut repeated = inputs.clone();
    repeated[1].0 = repeated[0].0.clone();
    assert!(crate::join::bind_inner_slots(&repeated, &mut []).is_err());
}

#[test]
fn w4_p1c3_unsupported_derived_sql_records_legacy_only_on_execute() {
    let engine = Engine::open_column_candidate(&test_path("derived-route")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t (id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES (1)");
    let statement = "SELECT id FROM (SELECT id FROM t) AS d";
    TEST_MODE.set(Some(Mode::Vector));
    LAST_ROUTE.set(None);
    let prepared = session.execute(statement, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(LAST_ROUTE.get(), None);
    let reply = sql(&mut session, statement);
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    TEST_MODE.set(None);
}

#[test]
fn w4_p1f_r1_first_cte_initialization() {
    use std::sync::atomic::Ordering;
    if std::env::var_os("MORS_P1F_INIT_CHILD").is_none() {
        let path = test_path("first-cte-stderr");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "execute::route_tests::w4_p1f_r1_first_cte_initialization",
                "--nocapture",
            ])
            .env("MORS_P1F_INIT_CHILD", "1")
            .env("MORS_CTE_TELEMETRY", "1")
            .env_remove("MORS_SCAN_DIAGNOSTIC")
            .env_remove("MORS_EXEC_ROUTE_TRACE")
            .env_remove("MORS_BATCH_TELEMETRY")
            .env_remove("MORS_P1F1_TEST_SINK")
            .stderr(std::process::Stdio::from(
                std::fs::File::create(&path).unwrap(),
            ))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("first CTE initialization child timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        use std::io::Read;
        let mut stdout = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        let stderr = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        eprintln!("first_cte_child={status}\n{stdout}\n{stderr}");
        assert!(status.success(), "first CTE child failed: {stderr}");
        assert!(stdout.contains("first_cte_init_waiters=2 active_cpu=0 typed_ok=2"));
        return;
    }
    crate::batch::TEST_CTE_TELEMETRY.set(Some(false));
    assert!(!crate::scan_diagnostic::output_initialized_for_test());
    let engine = Engine::open_column_candidate(&test_path("first-cte")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut setup = engine.session();
    for statement in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        "INSERT INTO source_rows VALUES (1,18.00,0.00,'1995-12-01'), (2,NULL,0.00,'1995-12-01')",
        "INSERT INTO sellers VALUES (1,'one','address','1'), (2,'two','address','2')",
    ] {
        sql(&mut setup, statement);
    }
    drop(setup);
    assert!(!crate::scan_diagnostic::output_initialized_for_test());
    let query = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
    struct ReleaseInit;
    impl Drop for ReleaseInit {
        fn drop(&mut self) {
            crate::scan_diagnostic::TEST_INIT_HOLD.store(false, Ordering::Release);
        }
    }
    let _release = ReleaseInit;
    crate::scan_diagnostic::TEST_INIT_HOLD.store(true, Ordering::Release);
    let (send, recv) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for _ in 0..2 {
        let engine = engine.clone();
        let send = send.clone();
        workers.push(std::thread::spawn(move || {
            TEST_MODE.set(Some(Mode::Vector));
            let mut session = engine.session();
            let reply = session.execute(query, &[], false);
            send.send((reply.map(|r| r.rows), LAST_ROUTE.get()))
                .unwrap();
        }));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while crate::scan_diagnostic::TEST_INIT_CALLS.load(Ordering::Acquire) < 2
        || !crate::scan_diagnostic::TEST_INIT_ENTERED.load(Ordering::Acquire)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "two initializers did not arrive"
        );
        std::thread::yield_now();
    }
    assert!(crate::scan_diagnostic::TEST_INIT_ENTERED.load(Ordering::Acquire));
    assert_eq!(super::scheduler::CpuPool::shared().active_for_test(), 0);
    assert!(recv.try_recv().is_err());
    crate::scan_diagnostic::TEST_INIT_HOLD.store(false, Ordering::Release);
    for _ in 0..2 {
        let (rows, route) = recv
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap();
        assert_eq!(route, Some(Mode::Vector));
        assert_eq!(rows.unwrap().len(), 1);
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(super::scheduler::CpuPool::shared().active_for_test(), 0);
    assert!(crate::scan_diagnostic::wait_for_output_for_test());
    println!("first_cte_init_waiters=2 active_cpu=0 typed_ok=2");
}

#[test]
fn w4_p1f_r1_q9_backpressure() {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::process::{Command, Stdio};

    for mode in ["normal", "blocked", "broken", "pipe"] {
        let path = test_path(&format!("q9-trace-{mode}"));
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "execute::route_tests::w4_p1c3_q9_dual_route_on_synthetic_relations",
                "--nocapture",
            ])
            .env("MORS_P1F_Q9_CHILD", "1")
            .env("MORS_EXEC_ROUTE_TRACE", "1")
            .env_remove("MORS_SCAN_DIAGNOSTIC")
            .env_remove("MORS_CTE_TELEMETRY")
            .env_remove("MORS_BATCH_TELEMETRY")
            .stdout(Stdio::piped());
        if mode == "blocked" || mode == "broken" {
            command.env("MORS_P1F1_TEST_SINK", mode);
        } else if mode == "pipe" {
            command.env("MORS_P1F1_TEST_SINK", "pipe");
        } else {
            command.env_remove("MORS_P1F1_TEST_SINK");
        }
        if mode == "pipe" {
            let mut fds = [-1; 2];
            // SAFETY: the array has room for both descriptors; only the write end is inherited.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            // SAFETY: fds[0] is the fresh read descriptor and is closed once.
            assert_eq!(unsafe { libc::close(fds[0]) }, 0);
            // SAFETY: fds[1] is a fresh owned descriptor transferred to File exactly once.
            command.stderr(Stdio::from(unsafe { std::fs::File::from_raw_fd(fds[1]) }));
        } else {
            command.stderr(Stdio::from(std::fs::File::create(&path).unwrap()));
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("Q9 child timed out: {mode}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let mut stdout = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        let stderr = if mode == "pipe" {
            String::new()
        } else {
            let value = std::fs::read_to_string(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            value
        };
        eprintln!("q9_mode={mode} status={status}\n{stdout}\n{stderr}");
        assert!(status.success(), "Q9 child failed: {mode} {stderr}");
        assert!(stdout.contains("q9_cancel_1317_cpu_released=true sql_recovered=true"));
        assert!(
            stdout
                .contains("q9_cancel_at_trace_cpu_held=true cpu_released=true sql_recovered=true")
        );
        if mode == "broken" || mode == "pipe" {
            assert!(stdout.contains("q9_sink_failed=true q9_events_dropped=true"));
        }
        if mode == "blocked" {
            assert!(stdout.contains("q9_writer_blocked_queue_full=true q9_events_dropped=true"));
        }
        if mode == "normal" {
            for kind in [
                "grouped_join_guard_scan leaf=dated",
                "grouped_join_guard_scan leaf=fact",
                "grouped_join_scan leaf=",
                "grouped_join_stage node=",
            ] {
                assert!(stderr.contains(kind), "missing {kind}");
            }
            let mut sequences = std::collections::HashMap::<String, u64>::new();
            let mut terminals = std::collections::HashSet::new();
            for line in stderr.lines().filter(|line| line.starts_with("mors_exec ")) {
                let (body, crc) = line.rsplit_once(" crc32=").unwrap();
                assert_eq!(
                    u32::from_str_radix(crc, 16).unwrap(),
                    crc32fast::hash(body.as_bytes())
                );
                let field = |key: &str| {
                    body.split_whitespace()
                        .find_map(|s| s.strip_prefix(key))
                        .unwrap()
                };
                let id = field("query_id=").trim_matches('"').to_owned();
                let n: u64 = field("event_seq=").parse().unwrap();
                let previous = sequences.entry(id.clone()).or_default();
                *previous += 1;
                assert_eq!(n, *previous);
                if body.contains("role=terminal") {
                    assert!(body.contains("evidence_status=complete dropped=0"));
                    assert!(terminals.insert(id));
                }
            }
            assert!(!terminals.is_empty());
            assert_eq!(sequences.len(), terminals.len());
        }
    }
}

#[test]
fn w4_p1c3_q9_dual_route_on_synthetic_relations() {
    use crate::rocks::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };
    use std::sync::atomic::Ordering;

    let engine = Engine::open_column_candidate(&test_path("q9-both")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for ddl in [
        "CREATE TABLE part (p_partkey INT, p_name VARCHAR(55))",
        "CREATE TABLE supplier (s_suppkey INT, s_nationkey INT)",
        "CREATE TABLE lineitem (l_suppkey INT, l_partkey INT, l_orderkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_quantity DECIMAL(15,2), id INT PRIMARY KEY)",
        "CREATE TABLE partsupp (ps_suppkey INT, ps_partkey INT, ps_supplycost DECIMAL(15,2))",
        "CREATE TABLE orders (o_orderkey INT PRIMARY KEY, o_orderdate DATE)",
        "CREATE TABLE nation (n_nationkey INT PRIMARY KEY, n_name VARCHAR(25))",
    ] {
        sql(&mut session, ddl);
    }
    let statement = "SELECT nation, o_year, SUM(amount) AS sum_profit FROM \
        (SELECT n_name AS nation, EXTRACT(YEAR FROM o_orderdate) AS o_year, \
         l_extendedprice * (1 - l_discount) - ps_supplycost * l_quantity AS amount \
         FROM part, supplier, lineitem, partsupp, orders, nation \
         WHERE s_suppkey = l_suppkey AND ps_suppkey = l_suppkey \
         AND ps_partkey = l_partkey AND p_partkey = l_partkey \
         AND o_orderkey = l_orderkey AND s_nationkey = n_nationkey \
         AND p_name LIKE '%pink%') AS profit \
         GROUP BY nation, o_year ORDER BY nation, o_year DESC";
    TEST_MODE.set(Some(Mode::Legacy));
    LAST_ROUTE.set(None);
    let empty = sql(&mut session, statement);
    assert!(empty.rows.is_empty());
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    for insert in [
        "INSERT INTO part VALUES (1, 'hot pink'), (1, 'pink'), (2, 'black'), (3, NULL)",
        "INSERT INTO supplier VALUES (9, 4), (9, 4), (11, 99)",
        "INSERT INTO partsupp VALUES (9, 1, 3.00), (9, 2, 99.00), (9, 3, 99.00), (11, 1, 3.00)",
        "INSERT INTO lineitem VALUES (9, 1, 5, 20.00, 0.10, 2.00, 1), (9, 1, 5, 20.00, 0.10, 2.00, 2), (9, 1, 6, NULL, 0.10, 2.00, 3), (9, 2, 5, 20.00, 0.10, 2.00, 4), (9, NULL, 5, 20.00, 0.10, 2.00, 5), (9, 1, 99, 20.00, 0.10, 2.00, 6), (11, 1, 5, 20.00, 0.10, 2.00, 7)",
        "INSERT INTO orders VALUES (5, '2003-01-01'), (6, NULL)",
        "INSERT INTO nation VALUES (4, 'NZ')",
    ] {
        sql(&mut session, insert);
    }
    let db = engine.test_db();
    let line_schema = {
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        view.schema("default.lineitem").unwrap()
    };
    assert!(
        try_auto_seal_table(
            db,
            0,
            line_schema.id.unwrap(),
            &line_schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 1,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            },
        )
        .unwrap()
        .is_some()
    );

    let legacy = sql(&mut session, statement);
    assert_eq!(legacy.rows.len(), 2);
    assert_eq!(
        legacy.rows[0],
        [
            Cell::Text("NZ".into()),
            Cell::Int(2003),
            Cell::Decimal("96.0000".into())
        ]
    );
    assert_eq!(
        legacy.rows[1],
        [Cell::Text("NZ".into()), Cell::Null, Cell::Null]
    );
    crate::join::DENY_STATS_READ.set(true);
    let prepared = session.execute(statement, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(
        serde_json::to_value(&prepared.columns).unwrap(),
        serde_json::to_value(&legacy.columns).unwrap()
    );
    TEST_MODE.set(Some(Mode::Vector));
    LAST_ROUTE.set(None);
    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let vector = sql(&mut session, statement);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert!(super::grouped_join::TEST_SMALL_ORDER.get());
    assert_eq!(vector.rows, legacy.rows);
    assert_eq!(
        serde_json::to_value(vector.columns).unwrap(),
        serde_json::to_value(legacy.columns).unwrap()
    );
    assert!(parent.peak() > 0);
    assert_eq!(parent.used(), 0);
    if std::env::var_os("MORS_P1F_Q9_CHILD").is_some()
        && std::env::var_os("MORS_P1F1_TEST_SINK").as_deref()
            == Some(std::ffi::OsStr::new("blocked"))
    {
        for _ in 0..100 {
            assert_eq!(sql(&mut session, statement).rows, legacy.rows);
            if crate::scan_diagnostic::output_queue_is_full_for_test() {
                break;
            }
        }
        assert!(crate::scan_diagnostic::output_queue_is_full_for_test());
        let before = crate::cte_diagnostics::TEST_TRACE_DROPPED.get();
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert!(crate::cte_diagnostics::TEST_TRACE_DROPPED.get() > before);
        println!("q9_writer_blocked_queue_full=true q9_events_dropped=true");
    }
    if std::env::var_os("MORS_P1F_Q9_CHILD").is_some() {
        let sink = std::env::var("MORS_P1F1_TEST_SINK").unwrap_or_default();
        if sink == "broken" || sink == "pipe" {
            assert!(crate::scan_diagnostic::wait_for_output_for_test());
            assert!(crate::scan_diagnostic::output_unavailable_for_test());
            assert!(crate::cte_diagnostics::TEST_TRACE_DROPPED.get() > 0);
            println!("q9_sink_failed=true q9_events_dropped=true");
        }
        super::grouped_join::TEST_CANCEL_AT_TRACE.set(true);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1317
        );
        assert!(!super::grouped_join::TEST_CANCEL_AT_TRACE.get());
        assert_eq!(super::grouped_join::TEST_CPU_AT_TRACE.get(), 1);
        assert_eq!(super::scheduler::CpuPool::shared().active_for_test(), 0);
        assert_eq!(parent.used(), 0);
        session.cancel.store(false, Ordering::Release);
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        println!("q9_cancel_at_trace_cpu_held=true cpu_released=true sql_recovered=true");
    }
    crate::join::DENY_STATS_READ.set(false);
    super::grouped_join::TEST_ORDER_LIMIT.set(Some(0));
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    assert!(!super::grouped_join::TEST_SMALL_ORDER.get());
    super::grouped_join::TEST_ORDER_LIMIT.set(None);
    // Seven fact rows with at most two matches per key on each build
    // side fit 28 contributions, although the product of table sizes does not.
    super::grouped_join::TEST_MATCH_LIMIT.set(Some(28));
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    assert!(super::grouped_join::TEST_SMALL_ORDER.get());
    super::grouped_join::TEST_MATCH_LIMIT.set(Some(27));
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    assert!(!super::grouped_join::TEST_SMALL_ORDER.get());
    super::grouped_join::TEST_MATCH_LIMIT.set(None);

    // A synthetic legacy DATE can exist in stored rows although current
    // SQL assignment rejects it. Its YEAR error must remain unreachable
    // until both the order and nation join predicates match.
    {
        use crate::object_ids::{ColumnIdKind, reserve_column_ids};
        use crate::storage::{column_format, column_layout, column_mvcc};
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.orders").unwrap();
        let row_id = *reserve_column_ids(db, ColumnIdKind::Row, 1)
            .unwrap()
            .start();
        let txn_id = *reserve_column_ids(db, ColumnIdKind::Transaction, 1)
            .unwrap()
            .start();
        let sort_key =
            column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(77)).unwrap();
        let publisher = column_mvcc::Publisher::open(db).unwrap();
        let outcome = publisher.publish(txn_id, None, None, |tx, seq| {
            column_layout::commit_row(
                tx,
                0,
                schema.id.unwrap(),
                schema.primary_id,
                seq,
                column_layout::RowMutation {
                    row_id,
                    expected: None,
                    sort_key,
                    row: Some(vec![Cell::Int(77), Cell::Date("0000-00-00".into())]),
                },
            )
        });
        assert!(matches!(outcome, column_mvcc::CommitOutcome::Committed(_)));
    }
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    assert!(
        sql(&mut session, &statement.replace("%pink%", "%absent%"))
            .rows
            .is_empty()
    );
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES (11, 1, 77, 20.00, 0.10, 2.00, 101)",
    );
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    sql(&mut session, "DELETE FROM lineitem WHERE id = 101");
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES (9, 1, 77, 20.00, 0.10, 2.00, 100)",
    );
    TEST_MODE.set(Some(Mode::Legacy));
    let expected = session.execute(statement, &[], false).unwrap_err();
    TEST_MODE.set(Some(Mode::Vector));
    let actual = session.execute(statement, &[], false).unwrap_err();
    assert!(super::grouped_join::TEST_SMALL_ORDER.get());
    assert_eq!(
        (actual.code, actual.state, actual.message),
        (expected.code, expected.state, expected.message)
    );
    sql(&mut session, "DELETE FROM lineitem WHERE id = 100");
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);

    let alternate = statement
        .replace("%pink%", "%hot%")
        .replace("1 - l_discount", "2 - l_discount");
    TEST_MODE.set(Some(Mode::Legacy));
    let alternate_legacy = sql(&mut session, &alternate);
    TEST_MODE.set(Some(Mode::Vector));
    LAST_ROUTE.set(None);
    assert_eq!(sql(&mut session, &alternate).rows, alternate_legacy.rows);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));

    for predicate in ["ps_partkey = l_partkey AND ", "p_partkey = l_partkey AND "] {
        let missing = statement.replace(predicate, "");
        LAST_ROUTE.set(None);
        crate::join::DENY_STATS_READ.set(true);
        assert_eq!(
            session.execute(&missing, &[], false).unwrap_err().code,
            1235
        );
        crate::join::DENY_STATS_READ.set(false);
        assert_eq!(LAST_ROUTE.get(), None);
    }
    let cancel = session.cancel.clone();
    crate::join::DENY_STATS_READ.set(true);
    cancel.store(true, Ordering::Release);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1317
    );
    cancel.store(false, Ordering::Release);
    crate::join::DENY_STATS_READ.set(false);
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| cancel.store(true, Ordering::Release)));
    });
    LAST_ROUTE.set(None);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1317
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(parent.used(), 0);
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    cancel.store(false, Ordering::Release);
    if std::env::var_os("MORS_P1F_Q9_CHILD").is_some() {
        assert_eq!(super::scheduler::CpuPool::shared().active_for_test(), 0);
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert_eq!(parent.used(), 0);
        println!("q9_cancel_1317_cpu_released=true sql_recovered=true");
    }
    route::TEST_READ_ERROR.set(true);
    LAST_ROUTE.set(None);
    let error = session.execute(statement, &[], false).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (1205, "injected scan I/O failure")
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(parent.used(), 0);
    route::TEST_READ_ERROR.set(false);

    let small = Budget::new(256);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
    LAST_ROUTE.set(None);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1037
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(small.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);

    sql(&mut session, "CREATE ROLE profit_reader");
    sql(
        &mut session,
        "CREATE USER profit_user IDENTIFIED BY 'synthetic' DEFAULT ROLE profit_reader",
    );
    for table in ["part", "supplier", "lineitem", "partsupp", "orders"] {
        sql(
            &mut session,
            &format!("GRANT SELECT ON TABLE default.{table} TO profit_reader"),
        );
    }
    let identity = engine
        .internal_account_user("sys", "profit_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    LAST_ROUTE.set(None);
    crate::join::DENY_STATS_READ.set(true);
    assert_eq!(
        reader.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    crate::join::DENY_STATS_READ.set(false);
    assert_eq!(LAST_ROUTE.get(), None);
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.nation TO profit_reader",
    );
    assert_eq!(sql(&mut reader, statement).rows, legacy.rows);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    for start in (1000..5100).step_by(500) {
        let values = (start..(start + 500).min(5100))
            .map(|id| format!("({id}, '2000-01-01')"))
            .collect::<Vec<_>>()
            .join(",");
        sql(&mut session, &format!("INSERT INTO orders VALUES {values}"));
    }
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    assert!(!super::grouped_join::TEST_SMALL_ORDER.get());
    TEST_MODE.set(None);
}

#[test]
fn w4_p1f2_real_sql_event_switch() {
    use crate::join::diagnostic::TestCommandOutput;
    use std::process::Command;
    let run = |enabled: bool| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "execute::route_tests::w4_p1c3_q9_dual_route_on_synthetic_relations",
                "--nocapture",
            ])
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
        let stderr = String::from_utf8(output.stderr).unwrap();
        if enabled && std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
            eprintln!("{stderr}");
        }
        stderr
            .lines()
            .filter_map(|line| line.strip_prefix("mors_join_event "))
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line.split(" event_seq=").next().unwrap())
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    assert!(run(false).is_empty());
    let events = run(true);
    assert!(events.iter().any(|e| e["route"] == "legacy"));
    for node in ["J1", "J2", "J3", "J4", "J5"] {
        assert!(
            events
                .iter()
                .any(|e| e["route"] == "vector" && e["node"] == node && e["status"] == "complete"),
            "missing {node}"
        );
    }
    assert!(
        events
            .iter()
            .any(|e| e["node"] == "J4" && e["status"] == "abandoned")
    );
    assert!(events.iter().all(|e| e["statement_id"].is_string()));
    for code in [1037, 1317] {
        assert!(events.iter().any(|event| event["route"] == "vector"
            && event["status"] == "error"
            && event["error_code"] == code));
    }
    assert!(
        events
            .iter()
            .filter(|event| event["record_type"] == "resources")
            .all(|event| event["query_budget_used_bytes"] == 0)
    );
    assert!(events.iter().any(|abandoned| abandoned["node"] == "J4"
        && abandoned["status"] == "abandoned"
        && events.iter().any(|retry| retry["node"] == "J4"
            && retry["attempt"] == 2
            && retry["statement_id"] == abandoned["statement_id"]
            && retry["invocation"] == abandoned["invocation"])));
    assert!(events.iter().any(|abandoned| {
        abandoned["node"] == "J4"
            && abandoned["status"] == "abandoned"
            && events.iter().any(|life| {
                life["record_type"] == "allocation_lifecycle"
                    && life["allocation_owner"] == "typed_hash"
                    && life["statement_id"] == abandoned["statement_id"]
                    && life["invocation"] == abandoned["invocation"]
                    && life["attempt"] == 1
                    && life["outcome"] == "discarded_before_complete"
            })
            && events.iter().any(|life| {
                life["record_type"] == "allocation_lifecycle"
                    && life["statement_id"] == abandoned["statement_id"]
                    && life["invocation"] == abandoned["invocation"]
                    && life["attempt"] == 2
                    && life["outcome"] == "released_after_complete"
            })
    }));

    let mut statements = std::collections::BTreeMap::<&str, Vec<&serde_json::Value>>::new();
    for event in &events {
        if event["route"] == "vector" && event["status"] == "complete" {
            statements
                .entry(event["statement_id"].as_str().unwrap())
                .or_default()
                .push(event);
        }
    }
    let mut complete_graphs = 0;
    for nodes in statements.values() {
        let find = |name: &str| nodes.iter().copied().find(|event| event["node"] == name);
        let (Some(j1), Some(j2), Some(j3), Some(j4), Some(j5)) =
            (find("J1"), find("J2"), find("J3"), find("J4"), find("J5"))
        else {
            continue;
        };
        assert_eq!(j1["delivered_rows"], j2["build_input_rows"]);
        assert_eq!(j1["gather_buffered_rows"], j1["delivered_rows"]);
        assert_eq!(j1["delivered_rows"], j1["downstream_success_rows"]);
        assert_eq!(j2["output_rows"], j3["probe_input_rows"]);
        if j4["build"] == "J3" {
            assert_eq!(j3["delivered_rows"], j4["build_input_rows"]);
            assert_eq!(j3["gather_buffered_rows"], j3["delivered_rows"]);
            assert_eq!(j3["delivered_rows"], j3["downstream_success_rows"]);
        } else {
            assert_eq!(j3["delivered_rows"], j4["probe_input_rows"]);
        }
        assert_eq!(j4["output_rows"], j5["probe_input_rows"]);
        assert_eq!(j2["key_slots"].as_array().unwrap().len(), 2);
        assert_eq!(j2["residual"]["operation"], "equal");
        assert_eq!(
            [j2, j3, j4, j5]
                .into_iter()
                .map(|node| node["key_parts"].as_u64().unwrap())
                .sum::<u64>()
                + 1,
            6
        );
        let instances = j5["build_instances"]
            .as_array()
            .unwrap()
            .iter()
            .chain(j5["probe_instances"].as_array().unwrap())
            .map(|item| item["instance"].as_u64().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(instances.len(), 6);
        assert!(j2["candidate_pairs"].as_u64().unwrap() >= j2["output_rows"].as_u64().unwrap());
        complete_graphs += 1;
    }
    assert!(complete_graphs > 0, "no complete five-node graph");
}

#[test]
fn w4_p1c3_prepare_comma_metadata_and_explain_sampling() {
    let engine = Engine::open_column_candidate(&test_path("prepare-comma")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE a (id INT, av DECIMAL(15,2))",
        "CREATE TABLE b (id INT, bv VARCHAR(20))",
        "CREATE TABLE c (id INT, cv DATE)",
        "INSERT INTO a VALUES (1, 2.50)",
        "INSERT INTO b VALUES (1, 'x')",
        "INSERT INTO c VALUES (1, '2001-01-01')",
    ] {
        sql(&mut session, statement);
    }
    let query = "SELECT x.av AS amount, y.bv AS label, z.cv AS day FROM a x, b y, c z WHERE x.id=y.id AND y.id=z.id";
    let executed = sql(&mut session, query);
    crate::join::DENY_STATS_READ.set(true);
    let prepared = session.execute(query, &[], true).unwrap();
    assert_eq!(
        serde_json::to_value(prepared.columns).unwrap(),
        serde_json::to_value(executed.columns).unwrap()
    );
    assert!(
        session
            .execute(
                "SELECT id FROM a x, b y, c z WHERE x.id=y.id AND y.id=z.id",
                &[],
                true
            )
            .is_err()
    );
    assert_eq!(
        session
            .execute(&format!("EXPLAIN {query}"), &[], false)
            .unwrap_err()
            .code,
        1037
    );
    crate::join::DENY_STATS_READ.set(false);
}

#[test]
fn w4_p1c3_small_orders_avoid_detail_build_budget() {
    let engine = Engine::open_column_candidate(&test_path("small-orders")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE part (p_partkey INT, p_name VARCHAR(55))",
        "CREATE TABLE supplier (s_suppkey INT, s_nationkey INT)",
        "CREATE TABLE lineitem (l_suppkey INT, l_partkey INT, l_orderkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_quantity DECIMAL(15,2), id INT PRIMARY KEY)",
        "CREATE TABLE partsupp (ps_suppkey INT, ps_partkey INT, ps_supplycost DECIMAL(15,2))",
        "CREATE TABLE orders (o_orderkey INT PRIMARY KEY, o_orderdate DATE)",
        "CREATE TABLE nation (n_nationkey INT PRIMARY KEY, n_name VARCHAR(25))",
        "INSERT INTO part VALUES (1, 'pink')",
        "INSERT INTO supplier VALUES (9, 4)",
        "INSERT INTO partsupp VALUES (9, 1, 3.00)",
        "INSERT INTO orders VALUES (5, '2003-01-01')",
        "INSERT INTO nation VALUES (4, 'NZ')",
    ] {
        sql(&mut session, statement);
    }
    for start in (0..40_000).step_by(500) {
        let values = (start..start + 500)
            .map(|id| {
                format!(
                    "(9, 1, {}, 20.00, 0.10, 2.00, {id})",
                    if id == 0 { 5 } else { id + 100 }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        sql(
            &mut session,
            &format!("INSERT INTO lineitem VALUES {values}"),
        );
    }
    let statement = "SELECT nation, o_year, SUM(amount) AS sum_profit FROM \
        (SELECT n_name AS nation, EXTRACT(YEAR FROM o_orderdate) AS o_year, \
         l_extendedprice * (1 - l_discount) - ps_supplycost * l_quantity AS amount \
         FROM part, supplier, lineitem, partsupp, orders, nation \
         WHERE s_suppkey = l_suppkey AND ps_suppkey = l_suppkey \
         AND ps_partkey = l_partkey AND p_partkey = l_partkey \
         AND o_orderkey = l_orderkey AND s_nationkey = n_nationkey \
         AND p_name LIKE '%pink%') AS profit \
         GROUP BY nation, o_year ORDER BY nation, o_year DESC";
    let metadata = session.execute(statement, &[], true).unwrap().columns;
    TEST_MODE.set(Some(Mode::Vector));
    let parent = Budget::new(4 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    super::grouped_join::TEST_ORDER_LIMIT.set(Some(0));
    let error = session.execute(statement, &[], false).unwrap_err();
    assert_eq!(
        error.code, 1037,
        "detail build must exceed this test budget"
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(parent.used(), 0);
    super::grouped_join::TEST_ORDER_LIMIT.set(None);
    let result = sql(&mut session, statement);
    assert!(super::grouped_join::TEST_SMALL_ORDER.get());
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("NZ".into()),
            Cell::Int(2003),
            Cell::Decimal("12.0000".into())
        ]]
    );
    assert_eq!(
        serde_json::to_value(result.columns).unwrap(),
        serde_json::to_value(metadata).unwrap()
    );
    assert_eq!(parent.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    TEST_MODE.set(None);
}

#[test]
fn w4_p1b3_shared_budget_limits_concurrent_sql_reads() {
    use crate::rocks::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };
    use std::sync::{Arc, Condvar, Mutex, atomic::Ordering};
    use std::time::Duration;
    let engine = Engine::open_column_candidate(&test_path("shared-budget")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut setup = engine.session();
    sql(
        &mut setup,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(30,2), factor DECIMAL(10,2))",
    );
    sql(&mut setup, "INSERT INTO sales VALUES (1, 10, 2)");
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.sales").unwrap();
    drop(access);
    drop(snapshot);
    assert!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 1,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap()
        .is_some()
    );
    let parent = Budget::new(7 * 1024 * 1024);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let first = engine.session();
    let first_cancel = first.cancel.clone();
    let second = engine.session();
    std::thread::scope(|scope| {
        for (id, mut session) in [(0, first), (1, second)] {
            let parent = parent.clone();
            let gate = gate.clone();
            let entered = entered_tx.clone();
            let done = done_tx.clone();
            scope.spawn(move || {
                route::TEST_MODE.set(Some(route::Mode::Vector));
                route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent));
                let once = std::cell::Cell::new(false);
                route::TEST_READ_HOOK.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move |used| {
                        if used > 2 * 1024 * 1024 && !once.replace(true) {
                            entered.send(id).unwrap();
                            let (lock, ready) = &*gate;
                            let mut release = lock.lock().unwrap();
                            while !*release {
                                release = ready.wait(release).unwrap();
                            }
                        }
                    }))
                });
                let result = session.execute(
                    "SELECT SUM(amount * factor) FROM sales WHERE amount > 0",
                    &[],
                    false,
                );
                route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
                route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
                done.send((id, result.map(|_| ()))).unwrap();
            });
        }
        let arrived_a = entered_rx.recv_timeout(Duration::from_secs(60));
        let arrived_b = entered_rx.recv_timeout(Duration::from_secs(60));
        let mut third = engine.session();
        route::TEST_MODE.set(Some(route::Mode::Vector));
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let rejected = third.execute(
            "SELECT SUM(amount * factor) FROM sales WHERE amount > 0",
            &[],
            false,
        );
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        route::TEST_MODE.set(None);
        let peak = parent.used();
        first_cancel.store(true, Ordering::Release);
        engine.cancel(&first_cancel);
        let (lock, ready) = &*gate;
        *lock.lock().unwrap() = true;
        ready.notify_all();
        let first_result = done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
        let second_result = done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(
            arrived_a.is_ok() && arrived_b.is_ok(),
            "both SQL scans must reach cold read"
        );
        assert!(peak <= 7 * 1024 * 1024);
        assert_eq!(rejected.unwrap_err().code, 1037);
        for (id, result) in [first_result, second_result] {
            if id == 0 {
                assert_eq!(result.unwrap_err().code, 1317);
            } else {
                result.unwrap();
            }
        }
    });
    assert_eq!(parent.used(), 0);
}

#[test]
fn w4_sum_of_one_decimal_column_uses_vector_pipeline() {
    let engine = Engine::open_column_candidate(&test_path("sum-column")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), qty INT, eligible INT)",
    );
    sql(
        &mut session,
        "INSERT INTO sales VALUES (1, 10.50, 3, 1), (2, 20.25, 4, 1), (3, NULL, 5, 1), (4, 99.00, 6, 0)",
    );
    for statement in [
        "SELECT SUM(amount) FROM sales WHERE eligible > 0",
        "SELECT SUM((amount)) FROM sales WHERE eligible > 0",
        "SELECT SUM(amount) FROM sales WHERE eligible > 9",
    ] {
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, statement).rows;
        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        assert_eq!(sql(&mut session, statement).rows, expected, "{statement}");
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector), "{statement}");
        TEST_MODE.set(Some(Mode::Vector));
        LAST_ROUTE.set(None);
        assert_eq!(sql(&mut session, statement).rows, expected, "{statement}");
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector), "{statement}");
    }
    let integer = "SELECT SUM(qty) FROM sales WHERE eligible > 0";
    TEST_MODE.set(Some(Mode::Legacy));
    let integer_expected = sql(&mut session, integer).rows;
    TEST_MODE.set(Some(Mode::Auto));
    LAST_ROUTE.set(None);
    assert_eq!(sql(&mut session, integer).rows, integer_expected);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    TEST_MODE.set(Some(Mode::Vector));
    assert_eq!(session.execute(integer, &[], false).unwrap_err().code, 1235);
    TEST_MODE.set(None);
}

#[test]
fn w4_p1b3_variable_projection_is_not_a_column() {
    let engine = Engine::open_column_candidate(&test_path("variable-projection")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, `@amount` DECIMAL(10,0), factor DECIMAL(10,0), eligible INT)",
    );
    sql(&mut session, "INSERT INTO sales VALUES (1, 40, 2, 1)");
    sql(&mut session, "SET @amount = 1");
    for expr in ["@amount * factor", "factor * @amount"] {
        let statement = format!("SELECT SUM({expr}) FROM sales WHERE eligible > 0");
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, &statement).rows;
        assert_eq!(expected, vec![vec![Cell::Float(2.0)]]);
        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        assert_eq!(sql(&mut session, &statement).rows, expected);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
        TEST_MODE.set(Some(Mode::Vector));
        assert_eq!(
            session.execute(&statement, &[], false).unwrap_err().code,
            1235
        );
    }
    TEST_MODE.set(Some(Mode::Vector));
    for expr in ["`@amount` * factor", "factor * `@amount`"] {
        LAST_ROUTE.set(None);
        let statement = format!("SELECT SUM({expr}) FROM sales WHERE eligible > 0");
        assert_eq!(
            sql(&mut session, &statement).rows,
            vec![vec![Cell::Decimal("80".into())]]
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    }
    TEST_MODE.set(None);
}

#[test]
fn w4_p1b3_primary_prefix_keeps_lookup() {
    let engine = Engine::open_column_candidate(&test_path("primary-prefix")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (k INT, id INT, amount DECIMAL(10,2), factor DECIMAL(4,2), PRIMARY KEY(k,id))",
    );
    sql(
        &mut session,
        "INSERT INTO sales VALUES (7, 1, 10, 0.25), (8, 2, 40, 0.25)",
    );
    let statement = "SELECT SUM(amount * factor) FROM sales WHERE k = 7";
    TEST_MODE.set(Some(Mode::Auto));
    LAST_ROUTE.set(None);
    crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Decimal("2.5000".into())]]
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    assert!(crate::query::PRIMARY_PREFIX_LOOKUPS.get() > 0);
    TEST_MODE.set(Some(Mode::Vector));
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1235
    );
    TEST_MODE.set(None);
}

#[test]
fn w4_p1b3_wide_scale_predicate_uses_exact_comparison() {
    let engine = Engine::open_column_candidate(&test_path("wide-scale")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), factor DECIMAL(4,2), quantity DECIMAL(15,2))",
    );
    sql(
        &mut session,
        "INSERT INTO sales VALUES (1, 10, 0.25, 1), (2, 20, 0.25, 0)",
    );
    let statement = "SELECT SUM(amount * factor) FROM sales WHERE quantity > 0.0000000000000000000000000000000000001";
    TEST_MODE.set(Some(Mode::Legacy));
    let expected = sql(&mut session, statement).rows;
    assert_eq!(expected, vec![vec![Cell::Decimal("2.5000".into())]]);
    TEST_MODE.set(Some(Mode::Vector));
    LAST_ROUTE.set(None);
    assert_eq!(sql(&mut session, statement).rows, expected);
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    TEST_MODE.set(None);
}

#[test]
fn w4_p1b3_same_view_and_authorization() {
    let engine = Engine::open_column_candidate(&test_path("views")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), discount DECIMAL(4,2), eligible INT)",
    );
    sql(&mut writer, "INSERT INTO sales VALUES (1, 10, 0.25, 1)");
    sql(
        &mut writer,
        "CREATE SNAPSHOT initial FOR TABLE default sales",
    );
    sql(&mut writer, "CREATE ROLE restricted");
    sql(
        &mut writer,
        "CREATE USER denied IDENTIFIED BY 'synthetic' DEFAULT ROLE restricted",
    );
    let identity = engine
        .internal_account_user("sys", "denied", None)
        .unwrap()
        .unwrap()
        .session;
    let mut denied = engine.session_for_user(identity).unwrap();

    let mut rr = engine.session();
    let mut rc = engine.session();
    let statement = "SELECT SUM(amount * discount) FROM sales WHERE eligible > 0";
    TEST_MODE.set(Some(Mode::Vector));
    sql(
        &mut rr,
        "SET SESSION transaction_isolation='REPEATABLE-READ'",
    );
    sql(
        &mut rc,
        "SET SESSION transaction_isolation='READ-COMMITTED'",
    );
    sql(&mut rr, "BEGIN");
    sql(&mut rc, "BEGIN");
    let read = |session: &mut Session, expected, route| {
        LAST_ROUTE.set(None);
        assert_eq!(
            sql(session, statement).rows,
            vec![vec![Cell::Decimal(expected)]]
        );
        assert_eq!(LAST_ROUTE.get(), Some(route));
    };
    read(&mut rr, "2.5000".into(), Mode::Vector);
    read(&mut rc, "2.5000".into(), Mode::Legacy);

    sql(&mut writer, "INSERT INTO sales VALUES (2, 20, 0.25, 1)");
    read(&mut rr, "2.5000".into(), Mode::Vector);
    read(&mut rc, "7.5000".into(), Mode::Legacy);

    sql(
        &mut writer,
        "SET SESSION transaction_isolation='READ-COMMITTED'",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO sales VALUES (3, 40, 0.25, 1)");
    read(&mut writer, "17.5000".into(), Mode::Legacy);
    read(&mut rc, "7.5000".into(), Mode::Legacy);
    sql(&mut writer, "ROLLBACK");
    sql(&mut rr, "ROLLBACK");
    sql(&mut rc, "ROLLBACK");

    LAST_ROUTE.set(None);
    assert_eq!(
        sql(
            &mut writer,
            "SELECT SUM(amount * discount) FROM sales {snapshot='initial'} WHERE eligible > 0",
        )
        .rows,
        vec![vec![Cell::Decimal("2.5000".into())]]
    );
    assert_eq!(LAST_ROUTE.get(), None);

    let peers = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut session = engine.session();
                TEST_MODE.set(Some(Mode::Vector));
                peers.wait();
                read(&mut session, "7.5000".into(), Mode::Vector);
            });
        }
    });

    LAST_ROUTE.set(None);
    assert_eq!(
        denied.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(LAST_ROUTE.get(), None);

    sql(
        &mut writer,
        "PREPARE product_sum FROM 'SELECT SUM(amount * discount) FROM sales WHERE eligible > ?'",
    );
    sql(&mut writer, "SET @minimum = 0");
    LAST_ROUTE.set(None);
    assert_eq!(
        sql(&mut writer, "EXECUTE product_sum USING @minimum").rows,
        vec![vec![Cell::Decimal("7.5000".into())]]
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    TEST_MODE.set(None);
}

#[test]
fn w4_p1b3_first_projection_or_sum_error_matches_legacy() {
    let engine = Engine::open_column_candidate(&test_path("first-error")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(38,0), multiplier DECIMAL(1,0), eligible INT)",
    );
    let almost_max = "90000000000000000000000000000000000000";
    sql(
        &mut session,
        &format!(
            "INSERT INTO sales VALUES (1, {almost_max}, 1, 1), (2, {almost_max}, 1, 1), (3, {almost_max}, 3, 1)"
        ),
    );
    let statement = "SELECT SUM(amount * multiplier) FROM sales WHERE eligible > 0";
    let error = |session: &mut Session, mode, statement: &str| {
        TEST_MODE.set(Some(mode));
        LAST_ROUTE.set(None);
        let err = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(LAST_ROUTE.get(), Some(mode));
        (err.code, err.state, err.message)
    };
    let sum_legacy = error(&mut session, Mode::Legacy, statement);
    let sum_vector = error(&mut session, Mode::Vector, statement);
    assert_eq!(sum_legacy, sum_vector);
    sql(&mut session, "DELETE FROM sales WHERE id = 2");
    let product_legacy = error(&mut session, Mode::Legacy, statement);
    let product_vector = error(&mut session, Mode::Vector, statement);
    assert_eq!(product_legacy, product_vector);
    assert_ne!(product_legacy, sum_legacy);
    TEST_MODE.set(None);
}
