//! General-mechanism guard suite covering invariant rewrites, heterogeneous
//! shapes, conservative counterexamples, and scalar differential baselines.

use crate::engine::{Engine, Session};
use crate::exec_guard::{ExecutionKnobs, ExecutionStats, reset_stats, snapshot_stats, with_knobs};
use crate::rocks::ReadableDatabase;
use crate::storage::{View, column_layout, column_mvcc::CommitOutcome};
use crate::types::{Cell, Reply};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("mors-guard-{prefix}-{}-{seq}", std::process::id()));
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn run_ok(session: &mut Session, sql: &str) -> Reply {
    session
        .execute(sql, &[], false)
        .unwrap_or_else(|err| panic!("SQL failed: {sql}\nerror: {err:?}"))
}

fn run_with_stats(session: &mut Session, sql: &str) -> (Reply, ExecutionStats) {
    reset_stats();
    let reply = run_ok(session, sql);
    (reply, snapshot_stats())
}

fn column_kinds(reply: &Reply) -> Vec<String> {
    reply
        .columns
        .iter()
        .map(|col| col.kind.clone())
        .collect::<Vec<_>>()
}

fn assert_reply_eq(label: &str, actual: &Reply, expected: &Reply) {
    assert_eq!(
        column_kinds(actual),
        column_kinds(expected),
        "{label}: column kinds mismatch"
    );
    assert_eq!(actual.rows, expected.rows, "{label}: rows mismatch");
}

fn seal_column_table(engine: &Engine, table_name: &str, min_rows: usize) {
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(table_name).unwrap();
    drop(_access);
    drop(snapshot);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match column_layout::try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            min_rows,
            65536,
            column_layout::SealBudget {
                max_rows: 1000,
                max_bytes: 1024 * 1024,
                max_blocks: 32,
            },
        )
        .unwrap()
        {
            Some(CommitOutcome::Committed(_)) => break,
            None => {
                assert!(
                    Instant::now() < deadline,
                    "sealing {table_name} stayed busy"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Some(_) => panic!("unexpected seal outcome for {table_name}"),
        }
    }
}

#[test]
fn knob_guard_restores_on_drop_and_unwind() {
    assert!(!crate::exec_guard::batch_aggregate_disabled());
    {
        let _outer = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        assert!(crate::exec_guard::batch_aggregate_disabled());
        let panicked = std::panic::catch_unwind(|| {
            let _inner = with_knobs(ExecutionKnobs {
                disable_runtime_filter: true,
                ..Default::default()
            });
            assert!(crate::exec_guard::runtime_filter_disabled());
            assert!(!crate::exec_guard::batch_aggregate_disabled());
            panic!("intentional unwind check");
        });
        assert!(panicked.is_err());
        assert!(crate::exec_guard::batch_aggregate_disabled());
        assert!(!crate::exec_guard::runtime_filter_disabled());
    }
    assert!(!crate::exec_guard::batch_aggregate_disabled());
    assert!(!crate::exec_guard::runtime_filter_disabled());
}

// Layer 1: Vectorized scan and grouped/global aggregation.
#[test]
fn vectorized_scan_and_group_aggregate_guard() {
    let dir = TempDirGuard::new("vec-agg");
    let engine = Engine::open(&dir.path).unwrap();
    let mut session = engine.session();

    run_ok(
        &mut session,
        "CREATE TABLE alpha_metrics(\
            grp_tag VARCHAR(16), \
            qty INT, \
            price DECIMAL(10,2), \
            dt DATE, \
            code INT\
        )",
    );
    run_ok(
        &mut session,
        "CREATE TABLE z_events_99(\
            pad_a VARCHAR(128), \
            k_cat VARCHAR(16), \
            pad_b VARCHAR(128), \
            n_cnt INT, \
            amt DECIMAL(10,2), \
            day_col DATE, \
            flag_num INT\
        )",
    );

    let rows = [
        (
            "east",
            Some(10),
            Some("12.50"),
            Some("2024-01-10"),
            Some(15),
        ),
        ("east", Some(10), Some("7.50"), Some("2024-01-11"), Some(25)),
        ("east", None, None, Some("2024-01-12"), Some(30)),
        (
            "west",
            Some(40),
            Some("99.95"),
            Some("2024-02-01"),
            Some(40),
        ),
        ("west", Some(50), Some("0.05"), None, Some(50)),
        (
            "west",
            Some(120),
            Some("50.00"),
            Some("2024-02-05"),
            Some(20),
        ),
        ("north", Some(15), Some("3.25"), Some("2024-03-01"), Some(5)),
        (
            "north",
            Some(20),
            Some("6.75"),
            Some("2024-03-02"),
            Some(60),
        ),
        ("south", Some(30), Some("10.00"), Some("2024-03-03"), None),
    ];
    let sql_cell_int = |v: Option<i64>| match v {
        Some(n) => n.to_string(),
        None => "NULL".to_owned(),
    };
    for (idx, (tag, qty, price, dt, code)) in rows.iter().enumerate() {
        let tag_expr = if idx == 8 {
            "NULL".to_owned()
        } else {
            format!("'{tag}'")
        };
        let price_expr = match price {
            Some(p) => format!("CAST({p} AS DECIMAL(10,2))"),
            None => "NULL".to_owned(),
        };
        let dt_expr = match dt {
            Some(d) => format!("CAST('{d}' AS DATE)"),
            None => "NULL".to_owned(),
        };
        run_ok(
            &mut session,
            &format!(
                "INSERT INTO alpha_metrics VALUES ({tag_expr}, {}, {price_expr}, {dt_expr}, {})",
                sql_cell_int(*qty),
                sql_cell_int(*code),
            ),
        );
        let pad_a = "A".repeat(80);
        let pad_b = "B".repeat(80);
        run_ok(
            &mut session,
            &format!(
                "INSERT INTO z_events_99 VALUES ('{pad_a}', {tag_expr}, '{pad_b}', {}, {price_expr}, {dt_expr}, {})",
                sql_cell_int(*qty),
                sql_cell_int(*code),
            ),
        );
    }
    // Add an extra NULL-group row inside the predicate range to exercise NULL group keys.
    run_ok(
        &mut session,
        "INSERT INTO alpha_metrics VALUES (NULL, 22, CAST(4.50 AS DECIMAL(10,2)), CAST('2024-01-15' AS DATE), 20)",
    );
    run_ok(
        &mut session,
        &format!(
            "INSERT INTO z_events_99 VALUES ('{}', NULL, '{}', 22, CAST(4.50 AS DECIMAL(10,2)), CAST('2024-01-15' AS DATE), 20)",
            "X".repeat(80),
            "Y".repeat(80),
        ),
    );

    let variants = [
        (
            "canonical",
            "SELECT grp_tag, COUNT(*), COUNT(DISTINCT qty), SUM(qty), SUM(price), MIN(dt), MAX(dt) \
             FROM alpha_metrics \
             WHERE code >= 10 AND code <= 50 AND qty < 100 \
             GROUP BY grp_tag ORDER BY grp_tag",
        ),
        (
            "renamed_wide_table",
            "SELECT k_cat, COUNT(*), COUNT(DISTINCT n_cnt), SUM(n_cnt), SUM(amt), MIN(day_col), MAX(day_col) \
             FROM z_events_99 \
             WHERE flag_num >= 10 AND flag_num <= 50 AND n_cnt < 100 \
             GROUP BY k_cat ORDER BY k_cat",
        ),
        (
            "flipped_comparisons",
            "SELECT k_cat, COUNT(*), COUNT(DISTINCT n_cnt), SUM(n_cnt), SUM(amt), MIN(day_col), MAX(day_col) \
             FROM z_events_99 \
             WHERE 10 <= flag_num AND 50 >= flag_num AND 100 > n_cnt \
             GROUP BY k_cat ORDER BY k_cat",
        ),
        (
            "reordered_and",
            "SELECT k_cat, COUNT(*), COUNT(DISTINCT n_cnt), SUM(n_cnt), SUM(amt), MIN(day_col), MAX(day_col) \
             FROM z_events_99 \
             WHERE 100 > n_cnt AND flag_num <= 50 AND 10 <= flag_num \
             GROUP BY k_cat ORDER BY k_cat",
        ),
        (
            "between_equivalent",
            "SELECT k_cat, COUNT(*), COUNT(DISTINCT n_cnt), SUM(n_cnt), SUM(amt), MIN(day_col), MAX(day_col) \
             FROM z_events_99 \
             WHERE flag_num BETWEEN 10 AND 50 AND n_cnt < 100 \
             GROUP BY k_cat ORDER BY k_cat",
        ),
    ];

    let mut canonical_reply: Option<Reply> = None;
    for (label, sql) in variants {
        let (reply, stats) = run_with_stats(&mut session, sql);
        assert!(
            stats.batch_agg_batches > 0,
            "{label}: expected batch aggregate hit, got {stats:?}"
        );
        assert_eq!(
            stats.batch_agg_fallbacks, 0,
            "{label}: unexpected batch aggregate fallback, got {stats:?}"
        );
        if let Some(expected) = &canonical_reply {
            assert_reply_eq(&format!("{label}_vs_canonical"), &reply, expected);
        } else {
            canonical_reply = Some(reply);
        }
    }

    // Global (ungrouped) batch aggregate differential check.
    let global_sql = "SELECT COUNT(*), SUM(n_cnt), SUM(amt), MIN(day_col), MAX(k_cat) \
         FROM z_events_99 WHERE flag_num BETWEEN 10 AND 50";
    let (global_reply, global_stats) = run_with_stats(&mut session, global_sql);
    assert!(
        global_stats.batch_agg_batches > 0 && global_stats.batch_agg_fallbacks == 0,
        "global batch agg stats: {global_stats:?}"
    );
    let (global_base, _) = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        run_with_stats(&mut session, global_sql)
    };
    assert_reply_eq("global_agg", &global_reply, &global_base);

    // Overflow error parity between batch and scalar paths.
    let overflow_sql = "SELECT k_cat, SUM(n_cnt + 9223372036854775807) FROM z_events_99 WHERE flag_num BETWEEN 10 AND 50 GROUP BY k_cat";
    let batch_err = session.execute(overflow_sql, &[], false).unwrap_err();
    let scalar_err = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        session.execute(overflow_sql, &[], false).unwrap_err()
    };
    assert_eq!(batch_err.code, scalar_err.code);
}

// Layer 2: Column engine block pruning and column projection.
#[test]
fn column_engine_block_pruning_and_projection_guard() {
    let _legacy = crate::execute::route::with_legacy_mode();
    let dir = TempDirGuard::new("col-prune");
    let engine = Engine::open(&dir.path).unwrap();
    let mut session = engine.session();

    run_ok(
        &mut session,
        "CREATE TABLE wide_ledger(\
            id INT PRIMARY KEY, \
            bucket INT, \
            event_day DATE, \
            score DECIMAL(10,2), \
            payload_a VARCHAR(256), \
            payload_b VARCHAR(256), \
            payload_c VARCHAR(256)\
        )",
    );
    run_ok(
        &mut session,
        "CREATE TABLE renamed_blocks_42(\
            pk_id INT PRIMARY KEY, \
            part_no INT, \
            d_col DATE, \
            val_dec DECIMAL(10,2), \
            blob_1 VARCHAR(256), \
            blob_2 VARCHAR(256), \
            blob_3 VARCHAR(256)\
        )",
    );

    // Insert 4 disjoint ranges and seal after each batch to produce 4 distinct cold blocks.
    let mut next_id = 1;
    let dates = ["2024-01-10", "2024-02-10", "2024-03-10", "2024-04-10"];
    for (block_idx, date_str) in dates.iter().enumerate() {
        let base_bucket = (block_idx as i64 + 1) * 100;
        for offset in 0..20 {
            let id = next_id;
            next_id += 1;
            let bucket = base_bucket + offset;
            let pa = format!("pa-{id}-{}", "P".repeat(160));
            let pb = format!("pb-{id}-{}", "Q".repeat(160));
            let pc = format!("pc-{id}-{}", "R".repeat(160));
            run_ok(
                &mut session,
                &format!(
                    "INSERT INTO wide_ledger VALUES ({id}, {bucket}, CAST('{date_str}' AS DATE), CAST({bucket}.50 AS DECIMAL(10,2)), '{pa}', '{pb}', '{pc}')"
                ),
            );
            run_ok(
                &mut session,
                &format!(
                    "INSERT INTO renamed_blocks_42 VALUES ({id}, {bucket}, CAST('{date_str}' AS DATE), CAST({bucket}.50 AS DECIMAL(10,2)), '{pa}', '{pb}', '{pc}')"
                ),
            );
        }
        seal_column_table(&engine, "default.wide_ledger", 20);
        seal_column_table(&engine, "default.renamed_blocks_42", 20);
    }

    let variants = [
        (
            "canonical_range",
            "SELECT id, bucket FROM wide_ledger WHERE bucket >= 300 AND bucket <= 319 ORDER BY id",
        ),
        (
            "renamed_range",
            "SELECT pk_id, part_no FROM renamed_blocks_42 WHERE part_no >= 300 AND part_no <= 319 ORDER BY pk_id",
        ),
        (
            "flipped_bounds",
            "SELECT pk_id, part_no FROM renamed_blocks_42 WHERE 300 <= part_no AND 319 >= part_no ORDER BY pk_id",
        ),
        (
            "reordered_and_with_date",
            "SELECT pk_id, part_no FROM renamed_blocks_42 WHERE '2024-03-01' <= d_col AND part_no <= 319 AND 300 <= part_no ORDER BY pk_id",
        ),
        (
            "between_rewrite",
            "SELECT pk_id, part_no FROM renamed_blocks_42 WHERE part_no BETWEEN 300 AND 319 ORDER BY pk_id",
        ),
    ];

    let mut canonical: Option<Reply> = None;
    for (label, sql) in variants {
        let (reply, stats) = run_with_stats(&mut session, sql);
        assert!(
            stats.blocks_total >= 4 && stats.blocks_pruned >= 3,
            "{label}: expected block pruning, got {stats:?}"
        );
        let (baseline, base_stats) = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_block_pruning: true,
                ..Default::default()
            });
            run_with_stats(&mut session, sql)
        };
        assert_eq!(
            base_stats.blocks_pruned, 0,
            "{label}: disable_block_pruning must not prune blocks"
        );
        assert!(
            stats.column_bytes_read < base_stats.column_bytes_read,
            "{label}: pruning did not reduce column bytes: enabled={stats:?}, disabled={base_stats:?}"
        );
        assert_reply_eq(label, &reply, &baseline);
        if let Some(expected) = &canonical {
            assert_reply_eq(&format!("{label}_vs_canonical"), &reply, expected);
        } else {
            canonical = Some(reply);
        }
    }

    // Column projection byte savings: projecting narrow columns must read far fewer bytes than SELECT *.
    let (_, full_stats) = run_with_stats(
        &mut session,
        "SELECT * FROM wide_ledger WHERE bucket BETWEEN 300 AND 319 ORDER BY id",
    );
    let (_, narrow_stats) = run_with_stats(
        &mut session,
        "SELECT id, bucket FROM wide_ledger WHERE bucket BETWEEN 300 AND 319 ORDER BY id",
    );
    assert!(
        narrow_stats.column_bytes_read > 0
            && narrow_stats.column_bytes_read * 2 < full_stats.column_bytes_read,
        "expected significant projection byte savings: narrow={} full={}",
        narrow_stats.column_bytes_read,
        full_stats.column_bytes_read
    );

    // Counterexamples: OR and non-monotonic expressions must never drop rows.
    for (label, sql) in [
        (
            "or_disjunction",
            "SELECT id, bucket FROM wide_ledger WHERE bucket = 105 OR bucket = 305 ORDER BY id",
        ),
        (
            "non_monotonic_expr",
            "SELECT id, bucket FROM wide_ledger WHERE (bucket * -1) = -305 ORDER BY id",
        ),
    ] {
        let (reply, _) = run_with_stats(&mut session, sql);
        let (baseline, _) = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_block_pruning: true,
                ..Default::default()
            });
            run_with_stats(&mut session, sql)
        };
        assert_reply_eq(label, &reply, &baseline);
        assert!(!reply.rows.is_empty(), "{label}: unexpected empty result");
    }

    // Uncommitted private UPDATE / DELETE / INSERT + NULL must preserve exact visibility.
    run_ok(&mut session, "BEGIN");
    // Move a row from block 1 (id=1, bucket=100) into the target range [300, 319].
    run_ok(
        &mut session,
        "UPDATE wide_ledger SET bucket = 305 WHERE id = 1",
    );
    // Delete a row from block 3 (id=42, bucket=301).
    run_ok(&mut session, "DELETE FROM wide_ledger WHERE id = 42");
    // Insert a private row matching the range and another with NULL bucket.
    run_ok(
        &mut session,
        "INSERT INTO wide_ledger VALUES (999, 310, CAST('2024-03-15' AS DATE), CAST(9.99 AS DECIMAL(10,2)), 'a', 'b', 'c')",
    );
    run_ok(
        &mut session,
        "INSERT INTO wide_ledger VALUES (1000, NULL, NULL, NULL, 'x', 'y', 'z')",
    );
    let txn_sql = "SELECT id, bucket FROM wide_ledger WHERE bucket BETWEEN 300 AND 319 ORDER BY id";
    let (txn_reply, _) = run_with_stats(&mut session, txn_sql);
    let (txn_baseline, _) = {
        let _guard = with_knobs(ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        });
        run_with_stats(&mut session, txn_sql)
    };
    assert_reply_eq("uncommitted_private_overlay", &txn_reply, &txn_baseline);
    assert!(
        txn_reply.rows.iter().any(|r| r[0] == Cell::Int(1))
            && !txn_reply.rows.iter().any(|r| r[0] == Cell::Int(42))
            && txn_reply.rows.iter().any(|r| r[0] == Cell::Int(999)),
        "private overlay rows wrong: {:?}",
        txn_reply.rows
    );
    run_ok(&mut session, "ROLLBACK");
}

// Layer 3: Runtime Filter + Batch Hash Join Probe + Join Order + EXPLAIN consistency.
#[test]
fn runtime_filter_batch_probe_join_order_and_explain_guard() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let dir = TempDirGuard::new("rf-join");
    let engine = Engine::open(&dir.path).unwrap();
    let mut session = engine.session();

    run_ok(
        &mut session,
        "CREATE TABLE fact_big(k INT, k2 VARCHAR(16), v INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO fact_big SELECT result, CONCAT('s', result % 50), result * 2 FROM generate_series(1, 300) g",
    );
    run_ok(
        &mut session,
        "INSERT INTO fact_big VALUES (NULL, NULL, 999)",
    );

    run_ok(
        &mut session,
        "CREATE TABLE dim_small(k INT, k2 VARCHAR(16), label VARCHAR(16))",
    );
    run_ok(
        &mut session,
        "INSERT INTO dim_small VALUES (7, 's7', 'hit7'), (7, 's7', 'dup7'), (42, 's42', 'hit42'), (NULL, 's1', 'nullk')",
    );

    // Renamed + wide-column copies to verify no name/width dependence.
    run_ok(
        &mut session,
        "CREATE TABLE renamed_large_99(pad1 VARCHAR(64), jk INT, jtxt VARCHAR(16), pad2 VARCHAR(64), metric INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO renamed_large_99 SELECT 'wide-padding-1', k, k2, 'wide-padding-2', v FROM fact_big",
    );
    run_ok(
        &mut session,
        "CREATE TABLE renamed_tiny_99(extra VARCHAR(64), dk INT, dtxt VARCHAR(16), tag VARCHAR(16))",
    );
    run_ok(
        &mut session,
        "INSERT INTO renamed_tiny_99 SELECT 'tiny-pad', k, k2, label FROM dim_small",
    );

    // 3rd table for 3-way chain & star topologies.
    run_ok(
        &mut session,
        "CREATE TABLE dim_chain(label VARCHAR(16), grp INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO dim_chain VALUES ('hit7', 100), ('dup7', 100), ('hit42', 200)",
    );
    run_ok(
        &mut session,
        "CREATE TABLE dim_star(k2 VARCHAR(16), weight INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO dim_star VALUES ('s7', 11), ('s42', 22)",
    );

    use crate::execute::route::LAST_STATS;

    let assert_diff_all_knobs = |session: &mut Session, label: &str, sql: &str| {
        let full = run_ok(session, sql);
        let (_, _, filters, pruned) = LAST_STATS.get();
        for (mode, knobs) in [
            (
                "no_rf",
                ExecutionKnobs {
                    disable_runtime_filter: true,
                    ..Default::default()
                },
            ),
            (
                "no_batch_probe",
                ExecutionKnobs {
                    disable_batch_probe: true,
                    ..Default::default()
                },
            ),
            (
                "no_rf_no_batch_probe",
                ExecutionKnobs {
                    disable_runtime_filter: true,
                    disable_batch_probe: true,
                    ..Default::default()
                },
            ),
        ] {
            let rf_disabled = knobs.disable_runtime_filter;
            let base = {
                let _guard = with_knobs(knobs);
                run_ok(session, sql)
            };
            assert_reply_eq(&format!("{label}_{mode}"), &full, &base);
            if rf_disabled {
                let (_, _, filters, pruned) = LAST_STATS.get();
                assert_eq!((filters, pruned), (0, 0), "{label}_{mode}");
            }
        }
        (full, filters, pruned)
    };

    // Equivalent join variants: big-first, small-first, flipped ON, renamed wide tables.
    let join_variants = [
        (
            "big_first",
            "SELECT f.k, f.v, d.label FROM fact_big f INNER JOIN dim_small d ON f.k = d.k ORDER BY f.k, d.label",
            "d",
        ),
        (
            "small_first",
            "SELECT f.k, f.v, d.label FROM dim_small d INNER JOIN fact_big f ON f.k = d.k ORDER BY f.k, d.label",
            "d",
        ),
        (
            "flipped_on",
            "SELECT f.k, f.v, d.label FROM fact_big f INNER JOIN dim_small d ON d.k = f.k ORDER BY f.k, d.label",
            "d",
        ),
        (
            "renamed_wide_swapped",
            "SELECT l.jk, l.metric, t.tag FROM renamed_tiny_99 t INNER JOIN renamed_large_99 l ON t.dk = l.jk ORDER BY l.jk, t.tag",
            "t",
        ),
    ];

    let mut canonical: Option<Reply> = None;
    for (label, sql, expected_build_alias) in join_variants {
        let (reply, filters, pruned) = assert_diff_all_knobs(&mut session, label, sql);
        assert!(
            filters > 0 && pruned > 0,
            "{label}: filters={filters}, pruned={pruned}"
        );
        // EXPLAIN consistency: verify the unified vector executor plans a HashJoin
        // with runtime-filter and places the small table on the build side (second child).
        let explain = run_ok(&mut session, &format!("EXPLAIN {sql}"));
        let explain_lines = explain
            .rows
            .iter()
            .filter_map(|row| match &row[0] {
                Cell::Text(s) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let explain_text = explain_lines.join("\n");
        assert!(
            explain_text.contains("HashJoin(INNER, keys=1) [runtime-filter]"),
            "{label}: expected HashJoin [runtime-filter] in EXPLAIN:\n{explain_text}"
        );
        let expected_build_table = match expected_build_alias {
            "d" => "dim_small",
            "t" => "renamed_tiny_99",
            other => other,
        };
        let scans: Vec<&str> = explain_lines
            .iter()
            .copied()
            .filter(|line| line.trim().contains("Scan("))
            .collect();
        assert_eq!(
            scans.len(),
            2,
            "{label}: expected 2 scans in EXPLAIN:\n{explain_text}"
        );
        assert!(
            scans[1].contains(expected_build_table),
            "{label}: expected small table '{expected_build_table}' as second (build) child:\n{explain_text}"
        );
        if let Some(expected) = &canonical {
            assert_reply_eq(&format!("{label}_vs_canonical"), &reply, expected);
        } else {
            canonical = Some(reply);
        }
    }

    // Empty build table -> empty result across all knobs.
    let drop_sql = "SELECT f.k FROM fact_big f INNER JOIN dim_small d ON f.k = d.k WHERE d.label = 'no_such_label'";
    let (drop_reply, filters, _) = assert_diff_all_knobs(&mut session, "rf_drop", drop_sql);
    assert!(drop_reply.rows.is_empty());
    assert!(filters > 0, "empty build must publish a filter");

    // Heterogeneous topologies: composite key, VARCHAR key, 3-table chain, star join.
    for (label, sql) in [
        (
            "composite_key",
            "SELECT f.k, f.k2, d.label FROM fact_big f INNER JOIN dim_small d ON f.k = d.k AND f.k2 = d.k2 ORDER BY f.k, d.label",
        ),
        (
            "varchar_key",
            "SELECT f.k, d.weight FROM fact_big f INNER JOIN dim_star d ON f.k2 = d.k2 ORDER BY f.k",
        ),
        (
            "three_way_chain",
            "SELECT f.k, d.label, c.grp FROM fact_big f INNER JOIN dim_small d ON f.k = d.k INNER JOIN dim_chain c ON d.label = c.label ORDER BY f.k, d.label",
        ),
        (
            "star_join",
            "SELECT f.k, d.label, s.weight FROM fact_big f INNER JOIN dim_small d ON f.k = d.k INNER JOIN dim_star s ON f.k2 = s.k2 ORDER BY f.k, d.label",
        ),
    ] {
        let (reply, _, _) = assert_diff_all_knobs(&mut session, label, sql);
        assert!(!reply.rows.is_empty(), "{label}: unexpected empty join");
    }

    // Counterexample 1: LEFT JOIN must preserve all left rows across all knobs.
    let left_sql = "SELECT d.k, COUNT(f.v) FROM dim_small d LEFT JOIN fact_big f ON d.k = f.k GROUP BY d.k ORDER BY d.k";
    let (left_reply, filters, pruned) = assert_diff_all_knobs(&mut session, "left_join", left_sql);
    assert_eq!(left_reply.rows.len(), 3);
    assert_eq!((filters, pruned), (0, 0));

    // Counterexample 2: Disjunctive OR join condition must keep exact semantics.
    let or_sql = "SELECT f.k, d.label FROM fact_big f INNER JOIN dim_small d ON f.k = d.k OR f.k = d.k + 1 ORDER BY f.k, d.label";
    let (or_reply, _, _) = assert_diff_all_knobs(&mut session, "or_join", or_sql);
    assert!(!or_reply.rows.is_empty());

    // Counterexample 3: High build cardinality (>10% selectivity) keeps exact semantics across all knobs.
    run_ok(&mut session, "CREATE TABLE dim_dense(k INT)");
    run_ok(
        &mut session,
        "INSERT INTO dim_dense SELECT result FROM generate_series(1, 60) g",
    );
    let dense_sql = "SELECT f.k FROM fact_big f INNER JOIN dim_dense d ON f.k = d.k ORDER BY f.k";
    let (dense_reply, _, _) = assert_diff_all_knobs(&mut session, "dense_build", dense_sql);
    assert_eq!(dense_reply.rows.len(), 60);
}

// Layer 4: Subquery decorrelation & batch SEMI / ANTI / MARK probing.
#[test]
fn subquery_decorrelation_and_batch_semi_anti_mark_guard() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let dir = TempDirGuard::new("subquery-guard");
    let engine = Engine::open(&dir.path).unwrap();
    let mut session = engine.session();

    run_ok(
        &mut session,
        "CREATE TABLE outer_small(k INT, grp INT, v INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO outer_small SELECT result, result % 4, result * 3 FROM generate_series(1, 30) g",
    );
    run_ok(
        &mut session,
        "CREATE TABLE outer_large(k INT, grp INT, v INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO outer_large SELECT result, result % 4, result * 3 FROM generate_series(1, 240) g",
    );
    run_ok(
        &mut session,
        "CREATE TABLE renamed_outer_77(ok INT, og INT, ov INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO renamed_outer_77 SELECT k, grp, v FROM outer_small",
    );
    run_ok(&mut session, "CREATE TABLE inner_rel(k INT, threshold INT)");
    run_ok(
        &mut session,
        "INSERT INTO inner_rel VALUES (2, 1), (4, 10), (6, 999), (10, 5), (20, 10), (100, 10)",
    );
    run_ok(
        &mut session,
        "CREATE TABLE renamed_inner_77(ik INT, ith INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO renamed_inner_77 SELECT k, threshold FROM inner_rel",
    );
    run_ok(
        &mut session,
        "CREATE TABLE outer_dim(grp INT, tag VARCHAR(8))",
    );
    run_ok(
        &mut session,
        "INSERT INTO outer_dim VALUES (1, 'g1'), (2, 'g2')",
    );
    run_ok(
        &mut session,
        "CREATE TABLE outer_join_fact(k INT, grp INT, v INT)",
    );
    run_ok(
        &mut session,
        "INSERT INTO outer_join_fact SELECT result, result % 50, result * 3 FROM generate_series(1, 250) g",
    );

    let assert_diff_subquery =
        |session: &mut Session, label: &str, sql: &str| -> (Reply, ExecutionStats) {
            let (opt, stats) = run_with_stats(session, sql);
            let (base, _) = {
                let _guard = with_knobs(ExecutionKnobs {
                    disable_batch_subquery: true,
                    ..Default::default()
                });
                run_with_stats(session, sql)
            };
            assert_reply_eq(label, &opt, &base);
            (opt, stats)
        };

    // 1) Correlated EXISTS with residual predicate: O(1) inner scans & batch_exists hit.
    let exists_small_sql = "SELECT o.grp, COUNT(*) FROM outer_small o \
        WHERE EXISTS (SELECT 1 FROM inner_rel i WHERE i.k = o.k AND o.v > i.threshold) \
        GROUP BY o.grp ORDER BY o.grp";
    let exists_large_sql = "SELECT o.grp, COUNT(*) FROM outer_large o \
        WHERE EXISTS (SELECT 1 FROM inner_rel i WHERE i.k = o.k AND o.v > i.threshold) \
        GROUP BY o.grp ORDER BY o.grp";
    let exists_renamed_sql = "SELECT r.og, COUNT(*) FROM renamed_outer_77 r \
        WHERE EXISTS (SELECT 1 FROM renamed_inner_77 j WHERE j.ik = r.ok AND r.ov > j.ith) \
        GROUP BY r.og ORDER BY r.og";

    let (exists_small, small_stats) =
        assert_diff_subquery(&mut session, "exists_small", exists_small_sql);
    let (_, large_stats) = assert_diff_subquery(&mut session, "exists_large", exists_large_sql);
    let (exists_renamed, renamed_stats) =
        assert_diff_subquery(&mut session, "exists_renamed", exists_renamed_sql);
    assert_reply_eq("exists_renamed_vs_small", &exists_renamed, &exists_small);

    for (label, st) in [
        ("exists_small", &small_stats),
        ("exists_large", &large_stats),
        ("exists_renamed", &renamed_stats),
    ] {
        assert!(
            st.batch_exists_batches > 0 && st.batch_exists_rows > 0,
            "{label}: expected batch_exists hit, got {st:?}"
        );
        assert!(
            (1..=2).contains(&st.vector_subquery_builds),
            "{label}: expected O(1) inner scans, got {}",
            st.vector_subquery_builds
        );
    }
    assert_eq!(
        small_stats.vector_subquery_builds, large_stats.vector_subquery_builds,
        "decorrelated EXISTS inner scans must stay constant regardless of outer row count"
    );

    // Both routes use the same plan. Disabling batch probing must still
    // visit the larger input without rereading the six inner rows.
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_subquery: true,
        ..Default::default()
    });
    let (_, small) = run_with_stats(&mut session, exists_small_sql);
    let (_, large) = run_with_stats(&mut session, exists_large_sql);
    drop(_guard);
    assert_eq!(small.batch_exists_rows, 0);
    assert_eq!(large.batch_exists_rows, 0);
    assert!(large.subquery_probes > small.subquery_probes * 4);
    for stats in [&small, &large, &small_stats, &large_stats, &renamed_stats] {
        assert_eq!(stats.subquery_build_rows, 6, "{stats:?}");
        assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");
    }

    // 2) NOT EXISTS.
    let not_exists_sql = "SELECT o.grp, COUNT(*) FROM outer_small o \
        WHERE NOT EXISTS (SELECT 1 FROM inner_rel i WHERE i.k = o.k) \
        GROUP BY o.grp ORDER BY o.grp";
    let (_, not_exists_stats) = assert_diff_subquery(&mut session, "not_exists", not_exists_sql);
    assert!(
        not_exists_stats.batch_exists_batches > 0 && not_exists_stats.vector_subquery_builds == 1,
        "not_exists stats: {not_exists_stats:?}"
    );

    // 3) IN and NOT IN (both independent and correlated) hit batch_mark with O(1) scans.
    for (label, sql) in [
        (
            "in_independent",
            "SELECT o.grp, COUNT(*) FROM outer_small o WHERE o.k IN (SELECT i.k FROM inner_rel i) GROUP BY o.grp ORDER BY o.grp",
        ),
        (
            "not_in_independent",
            "SELECT o.grp, COUNT(*) FROM outer_small o WHERE o.k NOT IN (SELECT i.k FROM inner_rel i) GROUP BY o.grp ORDER BY o.grp",
        ),
        (
            "in_correlated",
            "SELECT o.grp, COUNT(*) FROM outer_small o WHERE o.k IN (SELECT i.k FROM inner_rel i WHERE i.k = o.k AND o.v > i.threshold) GROUP BY o.grp ORDER BY o.grp",
        ),
        (
            "not_in_correlated",
            "SELECT o.grp, COUNT(*) FROM outer_small o WHERE o.k NOT IN (SELECT i.k FROM inner_rel i WHERE i.k = o.k AND o.v > i.threshold) GROUP BY o.grp ORDER BY o.grp",
        ),
    ] {
        let (_, stats) = assert_diff_subquery(&mut session, label, sql);
        assert!(
            stats.batch_mark_batches > 0 && stats.batch_mark_rows > 0,
            "{label}: expected batch_mark hit, got {stats:?}"
        );
        assert!(
            (1..=2).contains(&stats.vector_subquery_builds),
            "{label}: expected O(1) inner scans, got {}",
            stats.vector_subquery_builds
        );
    }

    // 4) Outer query containing JOIN + EXISTS.
    let outer_join_exists_sql = "SELECT d.tag, COUNT(*) FROM outer_join_fact o \
        INNER JOIN outer_dim d ON o.grp = d.grp \
        WHERE EXISTS (SELECT 1 FROM inner_rel i WHERE i.k = o.k) \
        GROUP BY d.tag ORDER BY d.tag";
    let (join_exists_reply, _join_exists_stats) =
        assert_diff_subquery(&mut session, "outer_join_exists", outer_join_exists_sql);
    assert!(!join_exists_reply.rows.is_empty());

    // Counterexample 1: NOT IN with NULL in inner relation must preserve SQL 3-valued logic.
    run_ok(&mut session, "CREATE TABLE inner_with_null(k INT)");
    run_ok(
        &mut session,
        "INSERT INTO inner_with_null VALUES (2), (NULL)",
    );
    let null_not_in_sql = "SELECT o.grp, COUNT(*) FROM outer_small o \
        WHERE o.k NOT IN (SELECT n.k FROM inner_with_null n) \
        GROUP BY o.grp ORDER BY o.grp";
    let (null_not_in_reply, _) =
        assert_diff_subquery(&mut session, "not_in_with_null", null_not_in_sql);
    assert!(
        null_not_in_reply.rows.is_empty(),
        "NOT IN with inner NULL must yield UNKNOWN (empty result), got {:?}",
        null_not_in_reply.rows
    );

    // Per-key LIMIT is applied by the physical semi join.
    let limit_subquery_sql = "SELECT o.grp, COUNT(*) FROM outer_small o \
        WHERE EXISTS (SELECT 1 FROM inner_rel i WHERE i.k = o.k LIMIT 1) \
        GROUP BY o.grp ORDER BY o.grp";
    let (_, limit_stats) =
        assert_diff_subquery(&mut session, "exists_with_limit", limit_subquery_sql);
    assert!(limit_stats.batch_exists_batches > 0);
    assert_eq!(limit_stats.vector_subquery_builds, 1);
    assert_eq!(limit_stats.subquery_build_rows, 6);
}

// Layer 5: Secondary integer index lookup.
#[test]
fn independent_integer_dml_in_subquery_uses_physical_mark() {
    let dir = TempDirGuard::new("dml-in-subquery");
    let engine = Engine::open(&dir.path).unwrap();
    let mut session = engine.session();
    let mut observer = engine.session();
    for sql in [
        "CREATE TABLE write_target(id INT PRIMARY KEY,k INT,v INT)",
        "CREATE TABLE write_source(k BIGINT UNSIGNED)",
        "INSERT INTO write_target VALUES(1,7,10),(2,9,20),(3,NULL,30)",
        "INSERT INTO write_source VALUES(NULL)",
    ] {
        run_ok(&mut session, sql);
    }
    run_ok(&mut session, "BEGIN");
    run_ok(&mut session, "INSERT INTO write_source VALUES(7),(7)");
    let update = "UPDATE write_target SET v=v+1 WHERE k IN(SELECT k FROM write_source)";
    let delete = "DELETE FROM write_target WHERE k IN(SELECT k FROM write_source)";
    for sql in [update, delete] {
        reset_stats();
        session.execute(sql, &[], true).unwrap();
        let prepared = snapshot_stats();
        assert_eq!(prepared.vector_subquery_builds, 0, "{sql}: {prepared:?}");
        assert_eq!(prepared.vector_subquery_builds, 0, "{sql}: {prepared:?}");
        let (reply, stats) = run_with_stats(&mut session, sql);
        assert_eq!(reply.affected, 1, "{sql}");
        assert_eq!(stats.vector_subquery_builds, 1, "{sql}: {stats:?}");
        assert_eq!(stats.vector_subquery_builds, 1, "{sql}: {stats:?}");
    }
    let select = "SELECT v FROM write_target ORDER BY id";
    assert_eq!(
        run_ok(&mut session, select).rows,
        vec![vec![Cell::Int(20)], vec![Cell::Int(30)]]
    );
    let original = vec![
        vec![Cell::Int(10)],
        vec![Cell::Int(20)],
        vec![Cell::Int(30)],
    ];
    assert_eq!(run_ok(&mut observer, select).rows, original);
    run_ok(&mut session, "ROLLBACK");
    assert_eq!(run_ok(&mut session, select).rows, original);
}

#[test]
fn secondary_integer_index_lookup_guard() {
    let dir = TempDirGuard::new("sec-idx");
    let engine = Engine::open(&dir.path).unwrap();
    let mut session = engine.session();

    run_ok(
        &mut session,
        "CREATE TABLE idx_items(\
            id INT PRIMARY KEY, \
            k1 INT, \
            k2 INT, \
            tag VARCHAR(32), \
            note VARCHAR(64), \
            INDEX i_k1(k1), \
            INDEX i_comp(k1, k2), \
            INDEX i_tag(tag)\
        )",
    );
    run_ok(
        &mut session,
        "CREATE TABLE idx_renamed_88(\
            pk INT PRIMARY KEY, \
            a_int INT, \
            b_int INT, \
            label VARCHAR(32), \
            memo VARCHAR(64), \
            INDEX r_a(a_int), \
            INDEX r_ab(a_int, b_int)\
        )",
    );

    for (id, k1, k2, tag, note) in [
        (1, Some(42), Some(7), "alpha", "keep"),
        (2, Some(42), Some(8), "beta", "skip"),
        (3, Some(42), Some(7), "gamma", "keep"),
        (4, Some(99), Some(7), "beta", "keep"),
        (5, None, Some(7), "beta", "keep"),
        (6, Some(-5), Some(3), "delta", "keep"),
    ] {
        let k1s = k1.map_or_else(|| "NULL".to_owned(), |v| v.to_string());
        let k2s = k2.map_or_else(|| "NULL".to_owned(), |v| v.to_string());
        run_ok(
            &mut session,
            &format!("INSERT INTO idx_items VALUES ({id}, {k1s}, {k2s}, '{tag}', '{note}')"),
        );
        run_ok(
            &mut session,
            &format!("INSERT INTO idx_renamed_88 VALUES ({id}, {k1s}, {k2s}, '{tag}', '{note}')"),
        );
    }
    seal_column_table(&engine, "default.idx_items", 4);
    seal_column_table(&engine, "default.idx_renamed_88", 4);

    let assert_diff_index =
        |session: &mut Session, label: &str, sql: &str| -> (Reply, ExecutionStats) {
            let (opt, stats) = run_with_stats(session, sql);
            let (base, base_stats) = {
                let _guard = with_knobs(ExecutionKnobs {
                    disable_secondary_index_lookup: true,
                    ..Default::default()
                });
                run_with_stats(session, sql)
            };
            assert_eq!(
                base_stats.secondary_index_lookups, 0,
                "{label}: disable_secondary_index_lookup did not bypass index"
            );
            assert_reply_eq(label, &opt, &base);
            (opt, stats)
        };

    // Equivalent positive variants: col = 42, 42 = col, reordered AND, composite index, renamed table.
    let mut direct_reply = None;
    let mut composite_reply = None;
    for (label, sql) in [
        (
            "eq_direct",
            "SELECT id, k1, k2 FROM idx_items WHERE k1 = 42 ORDER BY id",
        ),
        (
            "eq_flipped",
            "SELECT id, k1, k2 FROM idx_items WHERE 42 = k1 ORDER BY id",
        ),
        (
            "reordered_and_with_residual",
            "SELECT id, k1, k2 FROM idx_items WHERE note <> 'skip' AND 42 = k1 ORDER BY id",
        ),
        (
            "composite_key_reordered",
            "SELECT id, k1, k2 FROM idx_items WHERE 7 = k2 AND k1 = 42 ORDER BY id",
        ),
        (
            "negative_integer_literal",
            "SELECT id, k1, k2 FROM idx_items WHERE -5 = k1 ORDER BY id",
        ),
        (
            "text_column_eq",
            "SELECT id, tag FROM idx_items WHERE tag = 'beta' ORDER BY id",
        ),
        (
            "renamed_table_eq",
            "SELECT pk, a_int, b_int FROM idx_renamed_88 WHERE 7 = b_int AND 42 = a_int ORDER BY pk",
        ),
    ] {
        let (reply, stats) = assert_diff_index(&mut session, label, sql);
        assert!(!reply.rows.is_empty(), "{label}: unexpected empty result");
        assert!(
            stats.secondary_index_lookups > 0,
            "{label}: expected secondary_index_lookups > 0, got {stats:?}"
        );
        match label {
            "eq_direct" => direct_reply = Some(reply),
            "eq_flipped" => assert_reply_eq(label, &reply, direct_reply.as_ref().unwrap()),
            "composite_key_reordered" => composite_reply = Some(reply),
            "renamed_table_eq" => {
                assert_reply_eq(label, &reply, composite_reply.as_ref().unwrap());
            }
            _ => {}
        }
    }

    // Counterexamples: arithmetic expression, OR, and unindexed column must not use index lookup.
    for (label, sql) in [
        (
            "expr_plus_zero",
            "SELECT id, k1 FROM idx_items WHERE k1 + 0 = 42 ORDER BY id",
        ),
        (
            "or_predicate",
            "SELECT id, k1 FROM idx_items WHERE k1 = 42 OR k1 = 99 ORDER BY id",
        ),
        (
            "unindexed_column",
            "SELECT id, note FROM idx_items WHERE note = 'keep' ORDER BY id",
        ),
    ] {
        let (reply, stats) = assert_diff_index(&mut session, label, sql);
        assert!(!reply.rows.is_empty(), "{label}: unexpected empty result");
        assert_eq!(
            stats.secondary_index_lookups, 0,
            "{label}: counterexample unexpectedly used secondary index"
        );
    }

    // Differential check under transactional UPDATE / DELETE / INSERT + NULL.
    run_ok(&mut session, "BEGIN");
    run_ok(&mut session, "UPDATE idx_items SET k1 = 88 WHERE id = 1");
    run_ok(&mut session, "UPDATE idx_items SET k1 = 42 WHERE id = 4");
    run_ok(&mut session, "DELETE FROM idx_items WHERE id = 2");
    run_ok(
        &mut session,
        "INSERT INTO idx_items VALUES (7, 42, 7, 'zeta', 'keep'), (8, NULL, 7, 'eta', 'keep')",
    );
    for (label, sql) in [
        (
            "txn_eq_42",
            "SELECT id, k1, k2 FROM idx_items WHERE k1 = 42 ORDER BY id",
        ),
        (
            "txn_eq_88",
            "SELECT id, k1, k2 FROM idx_items WHERE k1 = 88 ORDER BY id",
        ),
        (
            "txn_is_null",
            "SELECT id, k1 FROM idx_items WHERE k1 IS NULL ORDER BY id",
        ),
    ] {
        assert_diff_index(&mut session, label, sql);
    }
    run_ok(&mut session, "COMMIT");
    assert_diff_index(
        &mut session,
        "post_commit_eq_42",
        "SELECT id, k1, k2 FROM idx_items WHERE k1 = 42 ORDER BY id",
    );
}
