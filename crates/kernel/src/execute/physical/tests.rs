use super::*;
use crate::engine::Engine;
use crate::execute::route::TEST_PARENT_BUDGET;
use crate::kv::ReadableDatabase;
use crate::storage::{
    column_engine_read::{PruneOp, ScanSpec},
    column_layout::{SealBudget, try_auto_seal_table},
    column_mvcc::CommitOutcome,
};

static TEST_SPILL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct S2aTestGuards {
    dir: std::path::PathBuf,
    _spill_lock: std::sync::MutexGuard<'static, ()>,
}

impl S2aTestGuards {
    fn new(tag: &str, parent_limit: usize) -> (Self, Budget) {
        let lock = TEST_SPILL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let parent = Budget::new(parent_limit);
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let dir = std::env::temp_dir().join(format!(
            "mors-s2a-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        (
            Self {
                dir,
                _spill_lock: lock,
            },
            parent,
        )
    }
}

impl Drop for S2aTestGuards {
    fn drop(&mut self) {
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
        spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
        spill::TEST_SPILL_CAP.set(None);
        aggregate::FORCE_DISTINCT_COLLISIONS.set(false);
        aggregate::CUT_DISTINCT_BYTES.set(0);
        aggregate::CANCEL_AGG_SPILL_REPLAY.set(false);
        spill::TEST_SPILL_ROOT.with(|slot| slot.replace(None));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn exec(session: &mut crate::engine::Session, sql: &str) -> Reply {
    session
        .execute(sql, &[], false)
        .unwrap_or_else(|e| panic!("{sql}: {} ({})", e.message, e.code))
}

fn seal_blocks(engine: &Engine, table: &str, rows_per_block: usize) {
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(table).unwrap();
    let tid = schema.id.unwrap();
    let pk = schema.primary.clone();
    drop(_access);
    drop(snapshot);
    loop {
        match try_auto_seal_table(
            db,
            0,
            tid,
            &pk,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: rows_per_block,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 256,
            },
        )
        .unwrap()
        {
            Some(CommitOutcome::Committed(_)) => continue,
            None => break,
            _ => panic!("unexpected seal outcome"),
        }
    }
}

fn assert_physical_algorithms_agree(session: &mut crate::engine::Session, sql: &str) {
    let baseline = spill::TEST_FORCE_JOIN_SPILL_BYTES.with(|join| {
        let previous_join = join.replace(None);
        let previous_agg = spill::TEST_FORCE_AGG_SPILL_BYTES.replace(None);
        let previous_sort = spill::TEST_FORCE_SORT_SPILL_BYTES.replace(None);
        let actual = {
            let _knobs = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
                disable_block_pruning: true,
                disable_runtime_filter: true,
                disable_batch_aggregate: true,
                ..Default::default()
            });
            exec(session, sql)
        };
        join.set(previous_join);
        spill::TEST_FORCE_AGG_SPILL_BYTES.set(previous_agg);
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(previous_sort);
        actual
    });
    crate::exec_guard::clear_physical_select_count();
    let actual = exec(session, sql);
    assert_eq!(crate::exec_guard::physical_select_count(), 1, "{sql}");
    assert_eq!(actual.rows, baseline.rows, "{sql}");
}

#[test]
fn s2a_cold_block_zonemap_pruning_and_hot_overlay_parity() {
    let (guard, parent) = S2aTestGuards::new("zm", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    exec(
        &mut session,
        "CREATE TABLE items (id INT PRIMARY KEY, dt DATE, tag VARCHAR(16), amt DECIMAL(10,2))",
    );
    let mut vals = Vec::new();
    for i in 1..=40 {
        let dt = if i <= 20 { "1995-01-10" } else { "1996-06-15" };
        let tag = if i % 2 == 0 { "EVEN" } else { "ODD" };
        vals.push(format!("({i}, '{dt}', '{tag}', {}.25)", i * 10));
    }
    exec(
        &mut session,
        &format!("INSERT INTO items VALUES {}", vals.join(",")),
    );
    seal_blocks(&engine, "default.items", 5);
    // Update one cold row so its new value moves into hot overlay while old cold version stays covered.
    exec(
        &mut session,
        "UPDATE items SET dt = '1994-12-01' WHERE id = 35",
    );
    exec(
        &mut session,
        "INSERT INTO items VALUES (41, '1995-02-01', 'EVEN', 99.50)",
    );

    assert_physical_algorithms_agree(
        &mut session,
        "SELECT tag, COUNT(*), SUM(amt) FROM items WHERE dt < DATE '1995-06-01' GROUP BY tag ORDER BY tag",
    );

    // Verify ScanSource actually prunes the 1996 cold blocks when scanning with ScanSpec::prune.
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let cancel = AtomicBool::new(false);
    let mut pruned = 0u64;
    let spec = ScanSpec {
        batch_rows: 1024,
        prune: vec![(1, PruneOp::Lt(Cell::Date("1995-06-01".into())))],
    };
    view.with_scan("default.items", &spec, &parent, &cancel, |source| {
        source.for_each_morsel(&cancel, |_| Ok(true))?;
        pruned = source.metrics().cold_blocks_pruned;
        Ok(())
    })
    .unwrap();
    assert!(
        pruned >= 3,
        "expected >= 3 pruned cold blocks, got {pruned}"
    );
    assert_eq!(parent.used(), 0);
    drop(snapshot);
    drop(session);
    drop(engine);
}

#[test]
fn s2a_runtime_filter_pushdown_and_empty_short_circuit_parity() {
    let (guard, parent) = S2aTestGuards::new("rf", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    exec(
        &mut session,
        "CREATE TABLE dim (id INT PRIMARY KEY, grp VARCHAR(16))",
    );
    exec(
        &mut session,
        "CREATE TABLE mid (id INT PRIMARY KEY, dim_id INT, tag INT)",
    );
    exec(
        &mut session,
        "CREATE TABLE fact (id INT PRIMARY KEY, mid_id INT, val DECIMAL(10,2))",
    );
    exec(
        &mut session,
        "INSERT INTO dim VALUES (1,'KEEP'),(2,'DROP'),(3,'DROP'),(4,'DROP')",
    );
    let mut mid_vals = Vec::new();
    for i in 1..=20 {
        mid_vals.push(format!("({i}, {}, {})", ((i - 1) % 4) + 1, i * 10));
    }
    exec(
        &mut session,
        &format!("INSERT INTO mid VALUES {}", mid_vals.join(",")),
    );
    let mut fact_vals = Vec::new();
    for i in 1..=80 {
        fact_vals.push(format!("({i}, {}, {}.50)", ((i - 1) % 20) + 1, i));
    }
    exec(
        &mut session,
        &format!("INSERT INTO fact VALUES {}", fact_vals.join(",")),
    );
    seal_blocks(&engine, "default.dim", 2);
    seal_blocks(&engine, "default.mid", 5);
    seal_blocks(&engine, "default.fact", 10);

    assert_physical_algorithms_agree(
        &mut session,
        "SELECT f.mid_id, SUM(f.val), COUNT(*) \
         FROM dim d, mid m, fact f \
         WHERE d.id = m.dim_id AND m.id = f.mid_id AND d.grp = 'KEEP' \
         GROUP BY f.mid_id ORDER BY f.mid_id LIMIT 10",
    );
    // Empty build short-circuit check
    assert_physical_algorithms_agree(
        &mut session,
        "SELECT f.id, m.tag FROM dim d, mid m, fact f \
         WHERE d.id = m.dim_id AND m.id = f.mid_id AND d.grp = 'NONE' ORDER BY f.id",
    );
    assert_eq!(spill::spill_used_bytes(), 0);
    assert_eq!(parent.used(), 0);
}

#[test]
fn s2a_forced_join_agg_sort_spill_parity_and_cleanup() {
    let (guard, parent) = S2aTestGuards::new("spill", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    exec(
        &mut session,
        "CREATE TABLE b (id INT PRIMARY KEY, tag VARCHAR(16))",
    );
    exec(
        &mut session,
        "CREATE TABLE p (id INT PRIMARY KEY, bid INT, dt DATE, price DECIMAL(10,2), disc DECIMAL(4,2))",
    );
    let mut b_vals = Vec::new();
    for i in 1..=60 {
        b_vals.push(format!("({i}, 'g{}')", i % 15));
    }
    exec(
        &mut session,
        &format!("INSERT INTO b VALUES {}", b_vals.join(",")),
    );

    let mut p_vals = Vec::new();
    for i in 1..=240 {
        let dt = if i % 2 == 0 {
            "1995-03-01"
        } else {
            "1996-01-01"
        };
        let sign = if i % 7 == 0 { "-" } else { "" };
        p_vals.push(format!(
            "({i}, {}, '{dt}', {sign}{}.25, 0.10)",
            ((i - 1) % 60) + 1,
            i
        ));
    }
    exec(
        &mut session,
        &format!("INSERT INTO p VALUES {}", p_vals.join(",")),
    );
    // Force spill at tiny thresholds (256 B) for Join, HashAggregate, and Sort!
    spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(256));
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(256));
    spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(256));

    // TopN bounded heap + Join spill + Agg spill
    assert_physical_algorithms_agree(
        &mut session,
        "SELECT b.id, b.tag, p.dt, SUM(p.price * (1 - p.disc)) AS rev, MIN(p.price), MAX(p.price), COUNT(*) \
         FROM b INNER JOIN p ON b.id = p.bid \
         WHERE p.dt <= DATE '1996-01-01' \
         GROUP BY b.id, b.tag, p.dt \
         ORDER BY rev DESC, b.id ASC LIMIT 7 OFFSET 2",
    );

    // Full external sort spill (no LIMIT -> unbounded ORDER BY)
    assert_physical_algorithms_agree(
        &mut session,
        "SELECT b.tag, SUM(p.price) AS total \
         FROM b INNER JOIN p ON b.id = p.bid \
         GROUP BY b.tag ORDER BY total DESC, b.tag ASC",
    );

    assert_eq!(spill::spill_used_bytes(), 0);
    assert_eq!(parent.used(), 0);
}

#[test]
fn s2a_spill_cap_exceeded_returns_resource_error_without_leak() {
    let (guard, parent) = S2aTestGuards::new("cap", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    exec(&mut session, "CREATE TABLE l (id INT PRIMARY KEY, k INT)");
    exec(
        &mut session,
        "CREATE TABLE r (id INT PRIMARY KEY, k INT, pad VARCHAR(64))",
    );
    let mut l_vals = Vec::new();
    let mut r_vals = Vec::new();
    for i in 1..=40 {
        l_vals.push(format!("({i}, {i})"));
        r_vals.push(format!(
            "({i}, {i}, 'payload-padding-for-spill-budget-cap-{i}')"
        ));
    }
    exec(
        &mut session,
        &format!("INSERT INTO l VALUES {}", l_vals.join(",")),
    );
    exec(
        &mut session,
        &format!("INSERT INTO r VALUES {}", r_vals.join(",")),
    );

    spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(128));
    spill::TEST_SPILL_CAP.set(Some(128));

    let err = session
        .execute(
            "SELECT l.id, r.pad FROM l INNER JOIN r ON l.k = r.k",
            &[],
            false,
        )
        .unwrap_err();
    assert!(
        err.message.contains("spill budget"),
        "unexpected error: {} ({})",
        err.message,
        err.code
    );
    assert_eq!(spill::spill_used_bytes(), 0);
    assert_eq!(parent.used(), 0);
}

#[test]
fn count_distinct_integer_boundary_and_having() {
    let (guard, parent) = S2aTestGuards::new("distinct-boundary", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    exec(&mut session, "CREATE TABLE d(a INT, b INT)");
    exec(
        &mut session,
        "INSERT INTO d SELECT 1,result FROM generate_series(1,65536) g",
    );
    aggregate::DISTINCT_INSERTS.set(0);
    assert_eq!(
        exec(&mut session, "SELECT COUNT(b) FROM d").rows,
        vec![vec![Cell::Int(65536)]]
    );
    assert_eq!(aggregate::DISTINCT_INSERTS.get(), 0);
    for n in [32767, 32768, 32769, 65536] {
        let sql = format!(
            "SELECT a,COUNT(DISTINCT b) FROM d WHERE b<={n} GROUP BY a HAVING COUNT(DISTINCT b)>50"
        );
        aggregate::DISTINCT_INSERTS.set(0);
        crate::exec_guard::clear_physical_select_count();
        let rows = exec(&mut session, &sql).rows;
        let (parts, bytes, _, _) = crate::execute::route::LAST_STATS.get();
        let keys = aggregate::DISTINCT_INSERTS.get();
        eprintln!(
            "n={n} rows={rows:?} keys={keys} partitions={parts} bytes={bytes} peak={}",
            parent.peak()
        );
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        assert_eq!(keys, n as usize);
        assert_eq!(parts > 0, n > 32768);
        assert_eq!(bytes > 0, n > 32768);
        assert_eq!(rows, vec![vec![Cell::Int(1), Cell::Int(n)]]);
        assert_eq!(parent.used(), 0);
    }
}

#[test]
fn select_distinct_json_batches_spill_and_release() {
    let (guard, parent) = S2aTestGuards::new("json-distinct", 32 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    exec(
        &mut session,
        "CREATE TABLE docs(id INT PRIMARY KEY, j JSON)",
    );
    exec(
        &mut session,
        r#"INSERT INTO docs SELECT result,
            CASE WHEN result%3=0 THEN NULL WHEN result%3=1 THEN 'null' ELSE '"null"' END
            FROM generate_series(1,2048) g"#,
    );
    exec(
        &mut session,
        r#"INSERT INTO docs VALUES (2049,'{"a":[true,{"1":"a2"}]}'),(2050,'[1.0]')"#,
    );
    seal_blocks(&engine, "default.docs", 64);
    let dir = guard.dir.join("spill");
    std::fs::create_dir(&dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(dir.clone())));
    let query = "SELECT DISTINCT id%3 AS bucket,j FROM docs WHERE id<=2048 ORDER BY bucket";
    let expected = vec![
        vec![Cell::Int(0), Cell::Null],
        vec![Cell::Int(1), Cell::Json("null".into())],
        vec![Cell::Int(2), Cell::Json(r#""null""#.into())],
    ];
    let released = || {
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    };
    crate::exec_guard::reset_stats();
    assert_eq!(exec(&mut session, query).rows, expected);
    let stats = crate::exec_guard::snapshot_stats();
    assert_eq!(stats.physical_selects, 1);
    assert!(stats.batch_agg_batches > 1);
    assert_eq!(crate::aggregate::core::GROUP_BATCH_TRACE.get().1, 2048);
    released();

    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(1));
    assert_eq!(exec(&mut session, query).rows, expected);
    let (parts, bytes, _, _) = crate::execute::route::LAST_STATS.get();
    assert!(parts > 0 && bytes > 0);
    eprintln!(
        "JSON DISTINCT batches={} spill={parts}/{bytes}",
        stats.batch_agg_batches
    );
    released();
    let prefix = "SELECT DISTINCT j FROM docs WHERE id<=2048 LIMIT 1";
    assert_eq!(exec(&mut session, prefix).rows.len(), 1);
    released();

    let invalid = "SELECT DISTINCT j FROM docs LIMIT 1";
    let err = session.execute(invalid, &[], false).unwrap_err();
    assert_eq!((err.code, err.state), (1235, "0A000"));
    released();
    let empty = "SELECT DISTINCT j FROM docs LIMIT 0";
    crate::aggregate::core::GROUP_BATCH_TRACE.set((0, 0));
    assert!(exec(&mut session, empty).rows.is_empty());
    assert_eq!(crate::aggregate::core::GROUP_BATCH_TRACE.get(), (0, 0));
    released();

    aggregate::CANCEL_AGG_SPILL_REPLAY.set(true);
    let err = session.execute(query, &[], false).unwrap_err();
    assert_eq!(err.code, 1317);
    assert!(!aggregate::CANCEL_AGG_SPILL_REPLAY.get());
    session.cancel.store(false, AtomicOrdering::Release);
    released();

    spill::TEST_SPILL_CAP.set(Some(1));
    let err = session.execute(query, &[], false).unwrap_err();
    assert_eq!(err.code, 1037);
    released();
    spill::TEST_SPILL_CAP.set(None);

    let tiny = Budget::new(128 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tiny.clone())));
    let err = session
        .execute("SELECT DISTINCT JSON_ARRAY(REPEAT('x',50000))", &[], false)
        .unwrap_err();
    assert_eq!(err.code, 1037);
    assert_eq!(tiny.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(parent.clone())));
    assert_eq!(exec(&mut session, query).rows, expected);
    released();
    drop(session);
    drop(engine);
    let reopened = Engine::open(&guard.dir).unwrap();
    assert_eq!(exec(&mut reopened.session(), query).rows, expected);
    released();
}

#[test]
fn count_distinct_spill_mixed_cancel_and_release() {
    let (guard, parent) = S2aTestGuards::new("count-distinct", 32 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    exec(&mut session, "CREATE TABLE d(a INT, b INT)");
    exec(
        &mut session,
        "INSERT INTO d VALUES (1,1),(2,NULL),(1,2),(1,1),(1,NULL),(1,2),(3,1),(3,2),(3,2)",
    );
    let sql = "SELECT a,COUNT(DISTINCT b) AS n,COUNT(*),COUNT(b),SUM(b),COUNT(DISTINCT a) FROM d GROUP BY a HAVING n>=0 ORDER BY a";
    let expected = vec![
        vec![
            Cell::Int(1),
            Cell::Int(2),
            Cell::Int(5),
            Cell::Int(4),
            Cell::Int(6),
            Cell::Int(1),
        ],
        vec![
            Cell::Int(2),
            Cell::Int(0),
            Cell::Int(1),
            Cell::Int(0),
            Cell::Null,
            Cell::Int(1),
        ],
        vec![
            Cell::Int(3),
            Cell::Int(2),
            Cell::Int(3),
            Cell::Int(3),
            Cell::Int(5),
            Cell::Int(1),
        ],
    ];
    assert_eq!(exec(&mut session, sql).rows, expected);
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(128));
    aggregate::DISTINCT_INSERTS.set(0);
    assert_eq!(exec(&mut session, sql).rows, expected);
    let (parts, bytes, _, _) = crate::execute::route::LAST_STATS.get();
    eprintln!(
        "mixed keys={} partitions={parts} bytes={bytes}",
        aggregate::DISTINCT_INSERTS.get()
    );
    assert!(parts > 0 && bytes > 0);
    assert_eq!(aggregate::DISTINCT_INSERTS.get(), 7);
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
    let scalar = "SELECT COUNT(DISTINCT b) FROM d";
    let tight = Budget::new(1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
    let err = session.execute(scalar, &[], false).unwrap_err();
    assert_eq!(err.code, 1037);
    assert_eq!(tight.used(), 0);
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
    assert_eq!(exec(&mut session, scalar).rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(tight.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(parent.clone())));
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(128));
    spill::TEST_SPILL_CAP.set(Some(1));
    let err = session.execute(scalar, &[], false).unwrap_err();
    assert_eq!(err.code, 1037);
    spill::TEST_SPILL_CAP.set(None);
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
    aggregate::CANCEL_AGG_SPILL_REPLAY.set(true);
    let err = session.execute(scalar, &[], false).unwrap_err();
    assert_eq!(err.code, 1317);
    session.cancel.store(false, AtomicOrdering::Release);
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
    exec(&mut session, "BEGIN");
    exec(&mut session, "INSERT INTO d VALUES (1,3)");
    assert_eq!(exec(&mut session, scalar).rows, vec![vec![Cell::Int(3)]]);
    exec(&mut session, "ROLLBACK");
    assert_eq!(exec(&mut session, scalar).rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(
        exec(&mut session, "SELECT COUNT(DISTINCT b) FROM d WHERE a=0").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert!(
        exec(
            &mut session,
            "SELECT a,COUNT(DISTINCT b) FROM d WHERE a=0 GROUP BY a"
        )
        .rows
        .is_empty()
    );
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
}

#[test]
fn count_distinct_repeat_order_and_spill_bytes() {
    let (guard, parent) = S2aTestGuards::new("distinct-repeat", 32 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(128));
    spill::TEST_SPILL_CAP.set(Some(512));
    aggregate::FORCE_DISTINCT_COLLISIONS.set(true);
    // The first key stays resident. Make every other key collide in the spill index.
    for (expr, n) in [
        ("result", 8),
        ("case when result<8 then result else 8 end", 8192),
        (
            "case when result=1 then 8 when result<=8 then result-1 else 8 end",
            8192,
        ),
        ("result%8+1", 8192),
        ("8-result%8", 8192),
    ] {
        let sql = format!("SELECT COUNT(DISTINCT {expr}),COUNT(*) FROM generate_series(1,{n}) g");
        let rows = exec(&mut session, &sql).rows;
        assert_eq!(rows, vec![vec![Cell::Int(8), Cell::Int(n)]]);
        let (parts, bytes, _, _) = crate::execute::route::LAST_STATS.get();
        eprintln!("expr={expr} rows={n} parts={parts} bytes={bytes}");
        assert_eq!(parts, 1);
        assert_eq!(bytes, 7 * 21);
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
    }
}

#[test]
fn count_distinct_rejects_truncated_partition_and_retries() {
    let (guard, parent) = S2aTestGuards::new("distinct-truncated", 32 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(128));
    let dir = guard.dir.join("spill");
    std::fs::create_dir(&dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(dir.clone())));
    let query = "SELECT COUNT(DISTINCT result) FROM generate_series(1,1024) g";
    for cut in [21, 20, 19, 18, 1] {
        aggregate::CUT_DISTINCT_BYTES.set(cut);
        let err = session.execute(query, &[], false).unwrap_err();
        assert_eq!(aggregate::CUT_DISTINCT_BYTES.get(), 0);
        assert_eq!(err.code, 1105, "cut={cut} {err:?}");
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(exec(&mut session, query).rows, vec![vec![Cell::Int(1024)]]);
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[test]
fn count_distinct_interleaved_wide_keys_across_groups() {
    let (guard, parent) = S2aTestGuards::new("distinct-wide-repeat", 32 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(512));
    spill::TEST_SPILL_CAP.set(Some(64 * 1024));
    // Same text in two slots must remain distinct, even on a hash collision.
    aggregate::FORCE_DISTINCT_COLLISIONS.set(true);
    for n in [8, 4096] {
        let sql = format!(
            "SELECT result%2 AS grp,COUNT(DISTINCT repeat('x',4096+result%4)),COUNT(DISTINCT repeat('x',4097+result%4)),COUNT(*) FROM generate_series(1,{n}) g GROUP BY result%2 ORDER BY grp"
        );
        let rows = exec(&mut session, &sql).rows;
        assert_eq!(
            rows,
            vec![
                vec![Cell::Int(0), Cell::Int(2), Cell::Int(2), Cell::Int(n / 2)],
                vec![Cell::Int(1), Cell::Int(2), Cell::Int(2), Cell::Int(n / 2)],
            ]
        );
        let (parts, bytes, _, _) = crate::execute::route::LAST_STATS.get();
        eprintln!("wide rows={n} parts={parts} bytes={bytes}");
        assert_eq!(parts, 1);
        // Eight records, each with a 4-byte length, two u32s, text tag and length.
        assert_eq!(bytes, 8 * (17 + 4096) + 16);
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
    }
}
