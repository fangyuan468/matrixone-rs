use super::*;
use crate::engine::Engine;
use crate::execute::route::TEST_PARENT_BUDGET;
use crate::kv::ReadableDatabase;
use crate::storage::{
    column_engine_read::{PruneOp, ScanSpec},
    column_layout::{SealBudget, try_auto_seal_table},
    column_mvcc::CommitOutcome,
};

struct S2aTestGuards {
    dir: std::path::PathBuf,
}

impl S2aTestGuards {
    fn new(tag: &str, parent_limit: usize) -> (Self, Budget) {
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
        (Self { dir }, parent)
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
fn external_sort_preserves_input_order_across_merge_passes() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use crate::execute::route::LAST_STATS;
    let (guard, parent) = S2aTestGuards::new("stable-sort", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    let dir = guard.dir.join("spill");
    std::fs::create_dir(&dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(dir.clone())));
    exec(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,k INT,z INT)",
    );
    let rows = (1..=171)
        .map(|i| format!("({i},3,NULL)"))
        .collect::<Vec<_>>();
    exec(
        &mut session,
        &format!("INSERT INTO t VALUES {}", rows.join(",")),
    );
    for (n, order, runs) in [
        (64, "k", 64),
        (65, "k", 65),
        (65, "z", 65),
        (65, "k,id DESC", 65),
        (128, "k", 128),
        (171, "k", 171),
        (171, "z DESC,k", 171),
        (171, "id % 5 DESC,k", 171),
        (171, "k LIMIT 9 OFFSET 4", 0),
    ] {
        let sql = format!("SELECT id FROM t WHERE id <= {n} ORDER BY {order}");
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
        let memory = exec(&mut session, &sql);
        assert_eq!(LAST_STATS.get().0, 0, "{sql}");
        if order == "k" {
            assert_eq!(
                memory.rows,
                (1..=n).map(|id| vec![Cell::Int(id)]).collect::<Vec<_>>()
            );
        }
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(1));
        let actual = exec(&mut session, &sql);
        assert_eq!(LAST_STATS.get().0, runs, "{sql}");
        assert_eq!(actual.rows, memory.rows, "{sql}");
        assert_eq!(
            serde_json::to_value(actual.columns).unwrap(),
            serde_json::to_value(memory.columns).unwrap(),
            "{sql}"
        );
        assert_eq!(parent.used(), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
    assert_eq!(spill::spill_used_bytes(), 0);
}

#[test]
fn window_sort_uses_shared_workers_and_keeps_row_numbers_when_spilling() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use super::window::WINDOW_SORT_TASKS;
    let (guard, parent) = S2aTestGuards::new("window-sort", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    exec(&mut session, "CREATE TABLE w (id INT PRIMARY KEY, k INT)");
    exec(
        &mut session,
        "INSERT INTO w SELECT result,3 FROM generate_series(1,4097) g",
    );
    let sql = "SELECT id, ROW_NUMBER() OVER (ORDER BY k, id DESC) AS rn FROM w ORDER BY id";
    WINDOW_SORT_TASKS.set(0);
    let actual = exec(&mut session, sql);
    assert_eq!(
        WINDOW_SORT_TASKS.get(),
        usize::from(crate::cpu_pool::CpuPool::shared().limit() > 1)
    );
    assert_eq!(actual.rows.len(), 4097);
    for (row, id) in actual.rows.iter().zip(1..=4097) {
        assert_eq!(row, &[Cell::Int(id), Cell::Int(4098 - id)]);
    }
    assert_eq!(parent.used(), 0);
    WINDOW_SORT_TASKS.set(0);
    spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(32 * 1024));
    assert_eq!(exec(&mut session, sql).rows, actual.rows);
    assert_eq!(WINDOW_SORT_TASKS.get(), 0);
    assert!(crate::execute::route::LAST_STATS.get().0 > 1);
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
}

#[test]
fn external_sort_charges_each_merge_buffer_once_and_releases_on_stop() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use crate::sort::SortDirection;
    use crate::types::Error;
    let (guard, parent) = S2aTestGuards::new("merge-budget", 3 * 65536);
    std::fs::create_dir(&guard.dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(guard.dir.clone())));
    let asc = SortDirection {
        ascending: true,
        nulls_first: true,
    };
    for (n, limit, stop, code) in [
        (1, 64, "none", 0),
        (2, 128, "none", 0),
        (4, 192, "none", 0),
        (9, 192, "none", 0),
        (4, 191, "none", 1037),
        (9, 192, "cancel", 1317),
        (9, 192, "sink", 1105),
    ] {
        let budget = Budget::with_parent(limit * 1024, &parent);
        let cancel = AtomicBool::new(false);
        let mut runs = spill::ExternalSortRuns::new().unwrap();
        for i in 1..=n {
            runs.write_run([(&[Cell::Null][..], &[Cell::Int(i)][..])], &budget, &cancel)
                .unwrap();
            assert_eq!(parent.used(), 0);
        }
        let mut rows = Vec::new();
        let result = runs.merge_into(&[asc], &budget, &cancel, |row| {
            rows.push(row[0].clone());
            match stop {
                "cancel" => cancel.store(true, AtomicOrdering::Release),
                "sink" => return Err(Error::new(1105, "HY000", "test sink stopped")),
                _ => {}
            }
            Ok(())
        });
        if code == 0 {
            result.unwrap();
            assert_eq!(rows, (1..=n).map(Cell::Int).collect::<Vec<_>>());
            assert_eq!(budget.peak(), limit * 1024);
        } else {
            assert_eq!(result.unwrap_err().code, code);
            assert_eq!(rows.len(), usize::from(stop != "none"));
        }
        assert_eq!(budget.used(), 0);
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(std::fs::read_dir(&guard.dir).unwrap().count(), 0);
    }
}

#[test]
fn external_sort_propagates_key_comparison_errors_across_runs() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use crate::sort::{SortDirection, compare_sort_values};
    let (guard, parent) = S2aTestGuards::new("merge-compare", 3 * 65536);
    std::fs::create_dir(&guard.dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(guard.dir.clone())));
    let asc = SortDirection {
        ascending: true,
        nulls_first: true,
    };
    let cancel = AtomicBool::new(false);
    for bad in [Cell::Text("bad".into()), Cell::Float(f64::NAN)] {
        let expected = compare_sort_values(&Cell::Int(3), &bad, asc).unwrap_err();
        for (count, prefix) in [(2, false), (5, false), (2, true)] {
            let budget = Budget::with_parent(3 * 65536, &parent);
            let mut runs = spill::ExternalSortRuns::new().unwrap();
            for _ in 1..count {
                runs.write_run([(&[Cell::Int(3)][..], &[][..])], &budget, &cancel)
                    .unwrap();
            }
            let keys = [[Cell::Int(1)], [bad.clone()]];
            runs.write_run(
                keys[usize::from(!prefix)..]
                    .iter()
                    .map(|k| (&k[..], &k[..])),
                &budget,
                &cancel,
            )
            .unwrap();
            let mut emitted = Vec::new();
            let error = runs
                .merge_into(&[asc], &budget, &cancel, |row| {
                    emitted.push(row.to_vec());
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(error.code, expected.code);
            assert_eq!(error.state, expected.state);
            assert_eq!(error.message, expected.message);
            assert_eq!(
                emitted,
                if prefix {
                    vec![vec![Cell::Int(1)]]
                } else {
                    vec![]
                }
            );
            assert_eq!(budget.used(), 0);
            assert_eq!(parent.used(), 0);
            assert_eq!(spill::spill_used_bytes(), 0);
            assert_eq!(std::fs::read_dir(&guard.dir).unwrap().count(), 0);
        }
    }
}

#[test]
fn external_sort_reserves_actual_record_sizes_for_wide_runs() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use crate::sort::SortDirection;
    let (guard, parent) = S2aTestGuards::new("wide-merge", 384 * 1024);
    std::fs::create_dir(&guard.dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(guard.dir.clone())));
    let cancel = AtomicBool::new(false);
    let asc = SortDirection {
        ascending: true,
        nulls_first: true,
    };
    let rows = [Cell::Text("a".repeat(65537)), Cell::Text("b".repeat(87234))];
    for short in [true, false] {
        let mut runs = spill::ExternalSortRuns::new().unwrap();
        for row in &rows {
            runs.write_run(
                [(&[Cell::Null][..], std::slice::from_ref(row))],
                &parent,
                &cancel,
            )
            .unwrap();
        }
        // Serialized bytes plus the decoded text, both cells and heap/reader slots.
        let required = runs.total_bytes() - 4 * runs.run_count()
            + 65537
            + 87234
            + 2 * (2 * size_of::<Cell>() + spill::merge_metadata_bytes());
        let budget = Budget::with_parent(required - usize::from(short), &parent);
        let mut n = 0;
        let result = runs.merge_into(&[asc], &budget, &cancel, |row| {
            assert_eq!(row, &rows[n..=n]);
            n += 1;
            Ok(())
        });
        if short {
            assert_eq!(result.unwrap_err().code, 1037);
            assert_eq!(n, 0);
        } else {
            result.unwrap();
            assert_eq!(n, 2);
            assert_eq!(budget.peak(), required);
        }
        assert_eq!(budget.used(), 0);
        assert_eq!(parent.used(), 0);
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(std::fs::read_dir(&guard.dir).unwrap().count(), 0);
    }
}

#[test]
fn spill_partition_budget_follows_open_readers_and_writers() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    let (guard, parent) = S2aTestGuards::new("partition-budget", 2 * 65536);
    std::fs::create_dir(&guard.dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(guard.dir.clone())));
    for limit in [0, 4095, 4096, 65536, 2 * 65536] {
        let budget = Budget::with_parent(limit, &parent);
        let mut parts = spill::HashPartitions::new("budget", 2, &budget).unwrap();
        assert!(parts.open_partition(1).unwrap().is_none());
        assert_eq!(budget.used(), 0);
        let result = parts.write_record(0, b"row");
        if limit < 4096 {
            assert_eq!(result.unwrap_err().code, 1037);
            assert_eq!(parts.partition_rows(0), 0);
            assert_eq!(parent.used(), 0);
            continue;
        }
        result.unwrap();
        let capacity = limit.min(65536);
        let premature = parts.open_partition(0).err().unwrap();
        assert_eq!(premature.code, 1105);
        assert!(premature.message.contains("writer is still open"));
        assert_eq!(budget.used(), capacity);
        assert_eq!(parent.used(), capacity);
        parts.finish_writers().unwrap();
        assert_eq!(parent.used(), 0);
        let mut reader = parts.open_partition(0).unwrap().unwrap();
        assert_eq!(parent.used(), capacity);
        let second = parts.open_partition(0);
        if limit > capacity {
            let other = second.unwrap().unwrap();
            assert_eq!(budget.used(), 2 * capacity);
            drop(other);
        } else {
            assert_eq!(second.err().unwrap().code, 1037);
        }
        assert_eq!(spill::read_record(&mut reader).unwrap(), Some(&b"row"[..]));
        assert_eq!(spill::read_record(&mut reader).unwrap(), None);
        assert_eq!(budget.used(), capacity);
        drop(reader);
        assert_eq!(parent.used(), 0);
        parts.truncate_last_for_test(8);
        assert_eq!(parts.open_partition(0).err().unwrap().code, 1105);
        assert_eq!(budget.used(), 0);
        assert_eq!(parent.used(), 0);
    }
    assert_eq!(std::fs::read_dir(&guard.dir).unwrap().count(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
}

#[test]
fn spill_partition_checks_framing_and_large_records_before_replay() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    let (guard, parent) = S2aTestGuards::new("framing", 256 * 1024);
    std::fs::create_dir(&guard.dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(guard.dir.clone())));
    for size in [0, 3, 4096, 65536, 65537] {
        let row = vec![7; size];
        let limit = size.max(4096);
        let budget = Budget::with_parent(limit, &parent);
        let mut parts = spill::HashPartitions::new("record", 1, &budget).unwrap();
        parts.write_record(0, &row).unwrap();
        parts.finish_writers().unwrap();
        if size > 4096 {
            let other = budget.reserve(1).unwrap();
            assert_eq!(parts.open_partition(0).err().unwrap().code, 1037);
            drop(other);
        }
        let mut r = parts.open_partition(0).unwrap().unwrap();
        assert_eq!(parent.used(), limit);
        assert_eq!(spill::read_record(&mut r).unwrap(), Some(row.as_slice()));
        assert_eq!(spill::read_record(&mut r).unwrap(), None);
        drop(r);
        assert_eq!(parent.used(), 0);
        parts.replace_record_length_for_test(0, u32::MAX);
        let mut r = parts.open_partition(0).unwrap().unwrap();
        assert_eq!(spill::read_record(&mut r).unwrap_err().code, 1105);
        drop(r);
        assert_eq!(parent.used(), 0);
    }
    {
        let mut parts = spill::HashPartitions::new("missing", 1, &parent).unwrap();
        parts.write_record(0, b"abc").unwrap();
        parts.write_record(0, b"def").unwrap();
        parts.finish_writers().unwrap();
        parts.truncate_last_for_test(7);
        assert_eq!(parts.open_partition(0).err().unwrap().code, 1105);
    }
    for (tag, n) in [(14, 24), (15, 4)] {
        let mut bytes = vec![tag];
        bytes.extend(vec![0x7f; n]);
        assert_eq!(
            spill::Cursor::new(&bytes).decode_cell().unwrap_err().code,
            1105
        );
    }
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
    assert_eq!(std::fs::read_dir(&guard.dir).unwrap().count(), 0);
}

#[test]
fn s2a_spill_cap_exceeded_returns_resource_error_without_leak() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
    // The directory needs 1 MiB. With only two keys, reserving all 32
    // writers up front would reject a query that fits with on-demand buffers.
    let partial = Budget::new(1536 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(partial.clone())));
    assert_eq!(exec(&mut session, scalar).rows, vec![vec![Cell::Int(2)]]);
    assert!(crate::execute::route::LAST_STATS.get().0 > 0);
    assert!(partial.peak() > 1024 * 1024);
    assert_eq!(partial.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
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

#[test]
fn compact_payloads_match_after_spill_and_release_memory() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use crate::execute::route::LAST_STATS;
    let (guard, parent) = S2aTestGuards::new("compact-spill", 96 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut s = engine.session();
    exec(&mut s, "SET time_zone='+00:00'");
    exec(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(2), b VECF64(2), j JSON, d DATETIME(6), t TIMESTAMP(6), x VARBINARY(4))",
    );
    let values = (1..=96).map(|i| {
        if i % 11 == 0 {
            format!("({i},NULL,NULL,NULL,NULL,NULL,NULL)")
        } else {
            format!("({i},'[{i},3]','[1.5,{i}]','[{i}]','1969-12-31 23:59:59.{i:06}','2024-01-01 23:59:59.{i:06}','ab')")
        }
    }).collect::<Vec<_>>();
    exec(
        &mut s,
        &format!("INSERT INTO v VALUES {}", values.join(",")),
    );
    seal_blocks(&engine, "default.v", 24);
    for sql in [
        "SELECT a,b,x,j,d,t FROM v ORDER BY id DESC",
        "SELECT l.id,l.a,r.a,l.b,r.b,l.x,r.x,l.j,r.j,l.d,r.d,l.t,r.t FROM v l JOIN v r ON l.t=r.t AND l.d=r.d ORDER BY l.id",
        "SELECT l.a,r.a,l.b,r.b,l.d,r.t FROM v l LEFT JOIN v r ON l.id=r.id ORDER BY l.id",
    ] {
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
        spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
        let expected = exec(&mut s, sql);
        assert_eq!(
            expected.rows.len(),
            if sql.contains("l.t=r.t") { 88 } else { 96 }
        );
        assert_eq!(LAST_STATS.get().0, 0);
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(1));
        spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(2048));
        let actual = exec(&mut s, sql);
        assert!(LAST_STATS.get().0 > 0);
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(parent.used(), 0);
    }
}

#[test]
fn vector_metric_projection_borrows_flat_columns_and_keeps_error_semantics() {
    use crate::execute::expression::{
        TEST_VECTOR_METRIC_ROWS, expr_eval_counters, reset_expr_eval_counters,
    };
    let (guard, parent) = S2aTestGuards::new("metric-path", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(2), b VECF64(2))",
    );
    exec(
        &mut s,
        "INSERT INTO v VALUES(1,'[3,4]','[3,4]'),(2,NULL,NULL),(3,'[16777216,0]','[16777217,0]')",
    );
    reset_expr_eval_counters();
    let result = exec(
        &mut s,
        "SELECT vector_dims(a),summation(a),l1_norm(a),l2_norm(a),inner_product(a,b),cosine_similarity(a,b),cosine_distance(a,b),l2_distance(a,b),l2_distance_sq(b,'[0,0]') FROM v WHERE id<=2",
    );
    assert_eq!(
        result.rows[0],
        vec![
            Cell::Int(2),
            Cell::Float(7.0),
            Cell::Float(7.0),
            Cell::Float(5.0),
            Cell::Float(-25.0),
            Cell::Float(1.0),
            Cell::Float(0.0),
            Cell::Float(0.0),
            Cell::Float(25.0)
        ]
    );
    assert_eq!(result.rows[1], vec![Cell::Null; 9]);
    assert_eq!(TEST_VECTOR_METRIC_ROWS.get(), 18);
    assert_eq!(expr_eval_counters().1, 0);
    assert_eq!(
        exec(
            &mut s,
            "SELECT l2_distance(a,b),inner_product(a,b) FROM v WHERE id=3"
        )
        .rows[0],
        vec![Cell::Float(1.0), Cell::Float(-281474976710656.0)]
    );
    assert_eq!(
        exec(&mut s, "SELECT l2_distance(a,'invalid') FROM v WHERE id=2").rows[0],
        vec![Cell::Null]
    );
    assert!(
        exec(&mut s, "SELECT l2_distance(a,'invalid') FROM v WHERE id<0")
            .rows
            .is_empty()
    );
    for (sql, message) in [
        (
            "SELECT l2_distance(a,'invalid') FROM v WHERE id=1",
            "internal error: malformed vector input: invalid",
        ),
        (
            "SELECT cosine_similarity(a,'[0,0]') FROM v WHERE id=1",
            "internal error: cosine similarity: one of the vector is zero",
        ),
        (
            "SELECT l2_distance(a,'[1]') FROM v WHERE id=1",
            "internal error: vector dimension not matched",
        ),
    ] {
        let error = s
            .execute(sql, &[], false)
            .expect_err("invalid metric succeeded");
        assert_eq!((error.code, error.state), (20101, "HY000"), "{sql}");
        assert_eq!(error.message, message, "{sql}");
        assert_eq!(parent.used(), 0);
    }
    reset_expr_eval_counters();
    exec(&mut s, "SELECT normalize_l2(a) FROM v WHERE id=1");
    assert!(expr_eval_counters().1 > 0);
    assert_eq!(TEST_VECTOR_METRIC_ROWS.get(), 0);
    assert_eq!(parent.used(), 0);
}

#[test]
fn gather_rejects_large_vector_before_appending_and_releases_ticket() {
    let (guard, _) = S2aTestGuards::new("gather-budget", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(&mut s, "CREATE TABLE v(id INT PRIMARY KEY, a VECF64(4096))");
    let schema = exec(&mut s, "SELECT a FROM v").result_schema.unwrap();
    let base = DataBatch::scan_allocation_bound(&schema, 1, CHUNK_ROWS, 0).unwrap();
    let parent = Budget::new(base + 1024);
    let budget = Budget::with_parent(base * 2, &parent);
    let mut gather = ChunkGather::new(schema, &budget);
    let elements = [1.0; 4096];
    let value = crate::batch::BatchValue::Vector64(&elements);
    let err = gather
        .push_row_with(
            &AtomicBool::new(false),
            &mut |_| panic!("delivered partial row"),
            |batch, charge| {
                charge(value.payload_bytes())?;
                batch.push_projected_fixed(0, value)
            },
        )
        .unwrap_err();
    assert_eq!(err.code, 1037);
    assert!(gather.batch.as_ref().unwrap().0.complete_columns());
    assert_eq!((parent.used(), budget.used()), (base, base));
    drop(gather);
    assert_eq!((parent.used(), budget.used()), (0, 0));
}

#[test]
fn vector_groups_use_the_same_keys_on_spill_and_release_resources() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    use crate::execute::route::LAST_STATS;
    let (guard, parent) = S2aTestGuards::new("vector-groups", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE vectors(id INT PRIMARY KEY,a VECF32(2),b VECF64(2))",
    );
    exec(
        &mut s,
        "INSERT INTO vectors VALUES (1,'[2,1]','[2,1]'),(2,'[0,1]','[0,1]'),(3,NULL,NULL),(4,'[-0,1]','[-0,1]'),(5,NULL,NULL),(6,'[0,-1]','[0,-1]')",
    );
    exec(
        &mut s,
        "INSERT INTO vectors SELECT id+6,subvector(a,3),subvector(b,3) FROM vectors WHERE id IN (1,2)",
    );
    let all = "SELECT id,a,b FROM vectors ORDER BY id";
    let before = exec(&mut s, all).rows;
    assert_eq!(before.len(), 8);
    assert_eq!(
        &before[6][1..],
        &[Cell::Vector(vec![]), Cell::Vector64(vec![])]
    );
    seal_blocks(&engine, "default.vectors", 4);
    drop(s);
    drop(engine);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    assert_eq!(exec(&mut s, all).rows, before);
    assert_eq!(
        exec(&mut s, "SELECT id,a,b FROM vectors WHERE id=7").rows,
        [before[6].clone()]
    );
    let values = [
        Cell::Null,
        Cell::Vector(vec![]),
        Cell::Vector(vec![0., -1.]),
        Cell::Vector(vec![0., 1.]),
        Cell::Vector(vec![2., 1.]),
    ];
    let grouped = "SELECT a,COUNT(*) FROM vectors GROUP BY a ORDER BY a";
    let count = "SELECT COUNT(DISTINCT a), COUNT(DISTINCT b) FROM vectors";
    let distinct = "SELECT DISTINCT a,a FROM vectors ORDER BY 1";
    let expr = "SELECT subvector(a,1),COUNT(*) FROM vectors GROUP BY subvector(a,1) ORDER BY 1";
    let expected = values
        .iter()
        .zip([2, 2, 1, 2, 1])
        .map(|(v, n)| vec![v.clone(), Cell::Int(n)])
        .collect::<Vec<_>>();
    for (query, rows) in [
        (grouped, expected.clone()),
        (expr, expected),
        (
            distinct,
            values.iter().map(|v| vec![v.clone(), v.clone()]).collect(),
        ),
        (count, vec![vec![Cell::Int(4), Cell::Int(4)]]),
    ] {
        spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
        assert_eq!(exec(&mut s, query).rows, rows, "{query}");
        assert_eq!(LAST_STATS.get().0, 0);
        spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(1));
        aggregate::FORCE_DISTINCT_COLLISIONS.set(true);
        assert_eq!(exec(&mut s, query).rows, rows, "{query}");
        assert!(LAST_STATS.get().0 > 0, "{query}");
        assert_eq!((parent.used(), spill::spill_used_bytes()), (0, 0));
    }
    for query in [grouped, count] {
        aggregate::CANCEL_AGG_SPILL_REPLAY.set(true);
        let err = s.execute(query, &[], false).unwrap_err();
        assert_eq!(err.code, 1317);
        s.cancel.store(false, AtomicOrdering::Release);
        assert_eq!((parent.used(), spill::spill_used_bytes()), (0, 0));
    }
    let small = Budget::new(1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(small.clone())));
    assert_eq!(s.execute(count, &[], false).unwrap_err().code, 1037);
    assert_eq!((small.used(), spill::spill_used_bytes()), (0, 0));
}

#[test]
fn vector_arithmetic_borrows_typed_columns_including_decimal64() {
    use crate::execute::expression::{
        TEST_VECTOR_ARITHMETIC_ROWS, expr_eval_counters, reset_expr_eval_counters,
    };
    let (guard, parent) = S2aTestGuards::new("vector-numeric", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE vec(id INT PRIMARY KEY,a VECF32(2), b VECF64(2), d DECIMAL(4,2))",
    );
    exec(
        &mut s,
        "INSERT INTO vec VALUES(1,'[3,4]','[3,4]',0.5),(2,NULL,NULL,0.0),(3,'[3,4]','[3,4]',NULL)",
    );
    reset_expr_eval_counters();
    let actual = exec(&mut s, "SELECT a+d,a-d,a*d,a/d,b+d,b-d,d*b,b/d FROM vec");
    assert_eq!(
        actual.rows[0],
        vec![
            Cell::Vector(vec![3.5, 4.5]),
            Cell::Vector(vec![2.5, 3.5]),
            Cell::Vector(vec![1.5, 2.]),
            Cell::Vector(vec![6., 8.]),
            Cell::Vector64(vec![3.5, 4.5]),
            Cell::Vector64(vec![2.5, 3.5]),
            Cell::Vector64(vec![1.5, 2.]),
            Cell::Vector64(vec![6., 8.]),
        ]
    );
    assert_eq!(actual.rows[1..], [vec![Cell::Null; 8], vec![Cell::Null; 8]]);
    assert_eq!(TEST_VECTOR_ARITHMETIC_ROWS.get(), 24);
    assert_eq!(expr_eval_counters().1, 0);
    reset_expr_eval_counters();
    assert_eq!(
        exec(&mut s, "SELECT a+b,a+1,a*a FROM vec WHERE id=1").rows[0],
        vec![
            Cell::Vector64(vec![6., 8.]),
            Cell::Vector(vec![4., 5.]),
            Cell::Vector(vec![9., 16.])
        ]
    );
    assert_eq!(TEST_VECTOR_ARITHMETIC_ROWS.get(), 3);
    assert_eq!(expr_eval_counters().1, 0);
    reset_expr_eval_counters();
    exec(&mut s, "SELECT a+'[1,1]' FROM vec WHERE id=1");
    assert_eq!(TEST_VECTOR_ARITHMETIC_ROWS.get(), 0);
    assert!(expr_eval_counters().1 > 0);
    assert_eq!(parent.used(), 0);
}

#[test]
fn external_sort_charges_encoding_before_writing() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    let (guard, parent) = S2aTestGuards::new("encode-budget", 65536);
    std::fs::create_dir(&guard.dir).unwrap();
    spill::TEST_SPILL_ROOT.with(|slot| slot.replace(Some(guard.dir.clone())));
    let mut runs = spill::ExternalSortRuns::new().unwrap();
    let wide = [Cell::Text("a".repeat(70000))];
    let error = runs
        .write_run(
            [(&[Cell::Null][..], &wide[..])],
            &parent,
            &AtomicBool::new(false),
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    drop(runs);
    assert_eq!(parent.used(), 0);
    assert_eq!(spill::spill_used_bytes(), 0);
    assert_eq!(std::fs::read_dir(&guard.dir).unwrap().count(), 0);
}

#[test]
fn scan_projects_slots_and_borrows_contiguous_mixed_columns() {
    use super::pipeline::{TEST_PROJECT_COPIES, TEST_PROJECT_SLICES};
    use crate::execute::scheduler::LEASED_LANES;
    let (guard, parent) = S2aTestGuards::new("borrowed-projection", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    exec(
        &mut session,
        "CREATE TABLE projected (id INT PRIMARY KEY, s VARCHAR(32), tag VARCHAR(32))",
    );
    exec(
        &mut session,
        "INSERT INTO projected VALUES (1,'a',NULL),(2,NULL,'b'),(3,'c',NULL)",
    );
    LEASED_LANES.set(0);
    TEST_PROJECT_COPIES.set(0);
    TEST_PROJECT_SLICES.set(0);
    let q = "SELECT s,id,s,MD5(s) FROM projected";
    let hot = exec(&mut session, q);
    assert_eq!(hot.rows.len(), 3);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert!(!trace.borrow().0));
    assert_eq!(TEST_PROJECT_COPIES.get(), 0);
    assert_eq!(TEST_PROJECT_SLICES.get(), 9);
    assert_eq!(LEASED_LANES.get(), 0);
    let repeated = exec(&mut session, "SELECT s,id,s FROM projected");
    assert_eq!(
        repeated.rows[0],
        vec![Cell::Text("a".into()), Cell::Int(1), Cell::Text("a".into())]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (false, vec![0, 1])));
    let sparse = exec(
        &mut session,
        "SELECT s,id,s,MD5(s) FROM projected WHERE tag IS NULL",
    );
    assert_eq!(sparse.rows, vec![hot.rows[0].clone(), hot.rows[2].clone()]);
    assert_eq!(TEST_PROJECT_COPIES.get(), 6);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert!(trace.borrow().0));
    assert_eq!(LEASED_LANES.get(), 0);
    seal_blocks(&engine, "default.projected", 1);
    assert_eq!(
        exec(
            &mut session,
            "SELECT s,id,s,MD5(s) FROM projected ORDER BY id"
        )
        .rows,
        hot.rows
    );
    if crate::cpu_pool::effective_worker_limit() > 1 {
        assert!(LEASED_LANES.get() > 0);
    }
    let nulls = exec(
        &mut session,
        "SELECT tag,id,tag FROM projected WHERE s IS NULL",
    );
    assert_eq!(
        nulls.rows,
        vec![vec![
            Cell::Text("b".into()),
            Cell::Int(2),
            Cell::Text("b".into())
        ]]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (true, vec![2, 0, 2])));
    let negative = exec(
        &mut session,
        "SELECT id FROM projected WHERE LOWER(s) IS NULL",
    );
    assert_eq!(negative.rows, vec![vec![Cell::Int(2)]]);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert!(!trace.borrow().0));
    assert_eq!(parent.used(), 0);
}

#[test]
fn column_pruning_crosses_derived_and_union_all_but_preserves_set_keys() {
    let (guard, budget) = S2aTestGuards::new("derived-prune", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE pruning(id INT PRIMARY KEY, label VARCHAR(32), noise INT)",
    );
    exec(
        &mut s,
        "INSERT INTO pruning VALUES (1, 'x', 10),(2, 'x', 20),(3, NULL, 30)",
    );
    let all = exec(
        &mut s,
        "SELECT d.label FROM (SELECT id,label,noise FROM pruning UNION ALL SELECT id,label,noise FROM pruning) d",
    );
    assert_eq!(all.rows.len(), 6);
    assert_eq!(
        all.rows.iter().filter(|row| row[0] == Cell::Null).count(),
        2
    );
    assert_eq!(
        all.rows
            .iter()
            .filter(|row| row[0] == Cell::Text("x".into()))
            .count(),
        4
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![1]));
    let distinct = exec(
        &mut s,
        "SELECT d.label FROM (SELECT id,label,noise FROM pruning UNION SELECT id,label,noise FROM pruning) d",
    );
    assert_eq!(distinct.rows.len(), 3);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![0, 1, 2]));
    let reordered = exec(
        &mut s,
        "SELECT d.c, d.a, d.c FROM (SELECT label AS a, noise AS b, id AS c FROM pruning) d",
    );
    assert_eq!(reordered.rows.len(), 3);
    assert_eq!(
        reordered.rows[0],
        vec![Cell::Int(1), Cell::Text("x".into()), Cell::Int(1)]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert!(!trace.borrow().1.contains(&2)));
    assert_eq!(budget.used(), 0);
}

#[test]
fn prune_and_filter_union_branches_before_aggregate_and_join() {
    let (guard, budget) = S2aTestGuards::new("union-filter", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE prune_edges(id INT PRIMARY KEY, label VARCHAR(32), noise INT)",
    );
    exec(
        &mut s,
        "INSERT INTO prune_edges VALUES (1, 'x', 10),(2, 'y', 20),(3, NULL, 30)",
    );
    seal_blocks(&engine, "default.prune_edges", 1);
    let union = "(SELECT label,id,noise FROM prune_edges UNION ALL SELECT label,id,noise FROM prune_edges) d";
    let read_columns = || {
        crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
            let trace = slot.take().expect("cold columns must be read");
            assert!(trace.column_bytes > 0);
            trace
                .columns
                .into_iter()
                .map(|(_, id)| id)
                .filter(|&id| id >= 2)
                .collect::<std::collections::BTreeSet<_>>()
        })
    };
    let all = exec(
        &mut s,
        &format!("SELECT COUNT(d.label) FROM {union} WHERE 1 < d.id"),
    );
    assert_eq!(all.rows, vec![vec![Cell::Int(2)]]);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (true, vec![1])));
    assert_eq!(read_columns(), [2, 3].into());
    let filtered = exec(
        &mut s,
        &format!("SELECT d.id FROM {union} WHERE d.label IS NULL"),
    );
    assert_eq!(filtered.rows, vec![vec![Cell::Int(3)]; 2]);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (true, vec![0])));
    assert_eq!(read_columns(), [2, 3].into());
    let filtered = exec(
        &mut s,
        &format!("SELECT d.label FROM {union} WHERE 1 < d.id AND d.label IS NOT NULL"),
    );
    assert_eq!(filtered.rows, vec![vec![Cell::Text("y".into())]; 2]);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (true, vec![1])));
    assert_eq!(read_columns(), [2, 3].into());
    let guarded = "(SELECT label,id,noise FROM prune_edges WHERE id>1 UNION ALL SELECT label,id,noise FROM prune_edges WHERE id>1) d";
    let filtered = exec(
        &mut s,
        &format!(
            "SELECT d.id FROM {guarded} WHERE (d.id=1 OR d.label IS NULL) AND d.id BETWEEN 1 AND 3"
        ),
    );
    assert_eq!(filtered.rows, vec![vec![Cell::Int(3)]; 2]);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (true, vec![0])));
    assert_eq!(read_columns(), [2, 3].into());
    let joined = exec(
        &mut s,
        &format!("SELECT d.label FROM {union} JOIN prune_edges b ON b.id=d.id WHERE b.id=2"),
    );
    assert_eq!(joined.rows, vec![vec![Cell::Text("y".into())]; 2]);
    assert_eq!(read_columns(), [2, 3].into());
    let distinct = exec(
        &mut s,
        "SELECT d.label FROM (SELECT * FROM prune_edges UNION SELECT * FROM prune_edges) d",
    );
    assert_eq!(distinct.rows.len(), 3);
    assert_eq!(read_columns(), [2, 3, 4].into());
    assert_eq!(budget.used(), 0);
}

#[test]
fn window_source_uses_only_bound_slots() {
    let (guard, budget) = S2aTestGuards::new("window-slots", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE by_text(id INT PRIMARY KEY, unused INT, label VARCHAR(32))",
    );
    exec(
        &mut s,
        "INSERT INTO by_text VALUES(1,9,'aa'), (2,8,'b'), (3,7,'a')",
    );
    let q = "SELECT id, ROW_NUMBER() OVER(PARTITION BY LENGTH(label) ORDER BY ORD(label)) AS rn FROM by_text ORDER BY id";
    crate::execute::window::TEST_WINDOW_SCALAR.set(0);
    crate::execute::expression::reset_expr_eval_counters();
    let reply = exec(&mut s, q);
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(1)]
        ]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![0, 2]));
    assert_eq!(crate::execute::window::TEST_WINDOW_SCALAR.get(), 0);
    assert_eq!(crate::execute::expression::expr_eval_counters(), (6, 0));
    exec(
        &mut s,
        "SELECT FIRST_VALUE(HEX(label)) OVER(ORDER BY id) FROM by_text",
    );
    assert_eq!(crate::execute::window::TEST_WINDOW_SCALAR.get(), 1);
    let result = exec(
        &mut s,
        "SELECT id,ROW_NUMBER() OVER (ORDER BY LENGTH(label),id), \
        FIRST_VALUE(label) OVER (ORDER BY ORD(label),id) FROM by_text ORDER BY 1",
    );
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::Int(1), Cell::Int(3), Cell::Text("aa".into())],
            vec![Cell::Int(2), Cell::Int(1), Cell::Text("aa".into())],
            vec![Cell::Int(3), Cell::Int(2), Cell::Text("aa".into())],
        ]
    );
    exec(&mut s, "CREATE TABLE text_first(s TEXT, unused INT)");
    exec(&mut s, "INSERT INTO text_first VALUES ('aa', 3), ('bb', 2)");
    let result = exec(&mut s, "SELECT COUNT(*) OVER () FROM text_first");
    assert_eq!(result.rows, vec![vec![Cell::Int(2)]; 2]);
    assert_eq!(budget.used(), 0);
}

#[test]
fn apply_keeps_generated_series_inputs_and_discards_unrelated_columns() {
    let (guard, budget) = S2aTestGuards::new("apply-slots", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE apply_left(id INT PRIMARY KEY, unused VARCHAR(32), low_n INT, high_n INT)",
    );
    exec(
        &mut s,
        "INSERT INTO apply_left VALUES (1,'x',1,2),(2,'y',3,2)",
    );
    pipeline::TEST_SERIES_ROWS.set(0);
    crate::series::TEST_INTEGER_EVALS.set(0);
    let q = "SELECT a.id,g.result FROM apply_left a CROSS APPLY generate_series(a.low_n,a.high_n) g ORDER BY a.id,g.result";
    assert_eq!(
        exec(&mut s, q).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(3)]
        ]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![0, 2, 3]));
    assert_eq!(pipeline::TEST_SERIES_ROWS.get(), 2);
    assert_eq!(crate::series::TEST_INTEGER_EVALS.get(), 0);
    pipeline::TEST_SERIES_ROWS.set(0);
    let computed = q.replace("a.low_n,", "a.low_n+0,");
    assert_eq!(exec(&mut s, &computed).rows.len(), 4);
    assert_eq!(crate::series::TEST_INTEGER_EVALS.get(), 4);
    assert_eq!(pipeline::TEST_SERIES_ROWS.get(), 0);
    exec(&mut s, "INSERT INTO apply_left VALUES (3, 'z', 3, NULL)");
    for query in [q, &computed] {
        for (sql, msg) in [
            (query.to_owned(), "end can't be NULL"),
            (
                query.replace("a.high_n)", "a.high_n,0)"),
                "step cannot be zero",
            ),
        ] {
            let err = s.execute(&sql, &[], false).unwrap_err();
            assert_eq!((err.code, err.state), (20101, "HY000"));
            assert!(err.message.contains(msg), "{sql}: {err:?}");
        }
    }
    exec(&mut s, "CREATE TABLE docs(id INT, unused INT, doc JSON)");
    exec(&mut s, "INSERT INTO docs VALUES(9,100,'[1,2]')");
    let reply = exec(
        &mut s,
        "SELECT d.id,u.col,u.value FROM docs d CROSS APPLY unnest(d.doc) u WHERE u.`index`=1",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(9),
            Cell::Text("d.doc".into()),
            Cell::Json("2".into())
        ]]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![0, 2]));
    assert_eq!(budget.used(), 0);
}

#[test]
fn pruning_retains_limit_membership_and_fallible_expressions() {
    let (guard, budget) = S2aTestGuards::new("prune-barrier", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE guarded(id INT PRIMARY KEY, label VARCHAR(24), n BIGINT)",
    );
    exec(
        &mut s,
        "INSERT INTO guarded VALUES (1,'x',10),(2,'x',20),(3,'y',-9223372036854775808)",
    );
    let limited = exec(
        &mut s,
        "SELECT d.label FROM (SELECT * FROM guarded LIMIT 1) d WHERE d.id > 1",
    );
    assert!(limited.rows.is_empty());
    scan::TEST_SCAN_OUTPUT.with(|trace| assert!(!trace.borrow().0));
    for (op, count) in [("EXCEPT", 1), ("INTERSECT", 2)] {
        let query = format!(
            "SELECT d.label FROM (SELECT * FROM guarded {op} SELECT * FROM guarded WHERE id<>1) d"
        );
        let rows = exec(&mut s, &query).rows;
        assert_eq!(rows.len(), count, "{query}");
        assert_eq!(
            rows.iter()
                .filter(|row| row[0] == Cell::Text("x".into()))
                .count(),
            1
        );
        scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![0, 1, 2]));
    }
    let coerced = exec(
        &mut s,
        "SELECT d.label FROM (SELECT label,id FROM guarded UNION ALL SELECT label,n FROM guarded) d",
    );
    assert_eq!(coerced.rows.len(), 6);
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(trace.borrow().1, vec![1, 2]));
    let failure = |s: &mut crate::engine::Session, sql| s.execute(sql, &[], false).unwrap_err();
    let base = failure(&mut s, "SELECT ABS(n) FROM guarded");
    let through_derived = failure(
        &mut s,
        "SELECT d.label FROM (SELECT label, ABS(n) AS danger FROM guarded) d",
    );
    assert_eq!(
        (base.code, base.state, &base.message),
        (
            through_derived.code,
            through_derived.state,
            &through_derived.message
        )
    );
    let lazy = exec(
        &mut s,
        "SELECT FIRST_VALUE(ABS(n)) OVER(ORDER BY id) FROM guarded",
    );
    assert_eq!(lazy.rows, vec![vec![Cell::Int(10)]; 3]);
    let lazy_multi = exec(
        &mut s,
        "SELECT FIRST_VALUE(ABS(n)) OVER(ORDER BY id), \
        ROW_NUMBER() OVER(ORDER BY id DESC) FROM guarded ORDER BY id",
    );
    assert_eq!(
        lazy_multi.rows,
        vec![
            vec![Cell::Int(10), Cell::Int(3)],
            vec![Cell::Int(10), Cell::Int(2)],
            vec![Cell::Int(10), Cell::Int(1)],
        ]
    );
    let first_row_error = failure(
        &mut s,
        "SELECT FIRST_VALUE(ABS(n)) OVER(ORDER BY id DESC), \
        ROW_NUMBER() OVER(ORDER BY id) FROM guarded",
    );
    assert_eq!(
        (first_row_error.code, first_row_error.state),
        (1690, "22001")
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn multi_window_first_value_is_lazy_per_partition_and_releases_state() {
    let (guard, budget) = S2aTestGuards::new("first-value-multi", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE first_edges(id INT PRIMARY KEY, grp INT, tie INT, n BIGINT)",
    );
    exec(
        &mut s,
        "INSERT INTO first_edges VALUES \
        (1,1,1,10),(2,1,1,20),(3,1,2,30),\
        (4,2,1,NULL),(5,2,2,-9223372036854775808)",
    );

    crate::execute::window::TEST_WINDOW_SCALAR.set(0);
    let result = exec(
        &mut s,
        "SELECT id, FIRST_VALUE(ABS(n)) OVER(PARTITION BY grp ORDER BY tie), \
        ROW_NUMBER() OVER(PARTITION BY grp ORDER BY id DESC) \
        FROM first_edges ORDER BY id",
    );
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(3)],
            vec![Cell::Int(2), Cell::Int(10), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(10), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Null, Cell::Int(2)],
            vec![Cell::Int(5), Cell::Null, Cell::Int(1)],
        ]
    );
    assert_eq!(crate::execute::window::TEST_WINDOW_SCALAR.get(), 2);

    let ordered_count = exec(
        &mut s,
        "SELECT FIRST_VALUE(ABS(n)) OVER(PARTITION BY grp ORDER BY tie), \
        COUNT(*) OVER(PARTITION BY grp ORDER BY tie), \
        ROW_NUMBER() OVER(ORDER BY id DESC) FROM first_edges ORDER BY id",
    );
    assert_eq!(
        ordered_count.rows,
        vec![
            vec![Cell::Int(10), Cell::Int(2), Cell::Int(5)],
            vec![Cell::Int(10), Cell::Int(2), Cell::Int(4)],
            vec![Cell::Int(10), Cell::Int(3), Cell::Int(3)],
            vec![Cell::Null, Cell::Int(1), Cell::Int(2)],
            vec![Cell::Null, Cell::Int(2), Cell::Int(1)],
        ]
    );

    let unordered_count = exec(
        &mut s,
        "SELECT FIRST_VALUE(ABS(n)) OVER(PARTITION BY grp), \
        COUNT(*) OVER(PARTITION BY grp) FROM first_edges ORDER BY grp,id",
    );
    assert_eq!(
        unordered_count.rows,
        vec![
            vec![Cell::Int(10), Cell::Int(3)],
            vec![Cell::Int(10), Cell::Int(3)],
            vec![Cell::Int(10), Cell::Int(3)],
            vec![Cell::Null, Cell::Int(2)],
            vec![Cell::Null, Cell::Int(2)],
        ]
    );

    let empty = exec(
        &mut s,
        "SELECT FIRST_VALUE(ABS(n)) OVER(PARTITION BY grp, tie ORDER BY id), \
        ROW_NUMBER() OVER(ORDER BY id DESC) FROM first_edges WHERE id > 9",
    );
    assert!(empty.rows.is_empty());
    assert_eq!(budget.used(), 0);
}

#[test]
fn text_kernels_preserve_raw_bytes_and_scalar_conversions() {
    use crate::execute::expression::{expr_eval_counters, reset_expr_eval_counters};
    let (guard, budget) = S2aTestGuards::new("typed-text", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE unary_args(id INT PRIMARY KEY,b BLOB,j JSON,s VARCHAR(20),n DECIMAL(12,2))",
    );
    exec(
        &mut s,
        r#"INSERT INTO unary_args VALUES(1,X'ffe282','{"t1":"a"}','ff',1.20),(2,NULL,NULL,NULL,NULL)"#,
    );
    let text = |v: &str| Cell::Text(v.to_owned());
    reset_expr_eval_counters();
    let result = exec(
        &mut s,
        "SELECT HEX(b),ORD(b),CHAR_LENGTH(b),LENGTHUTF8(b),LENGTH(b),CRC32(b),CRC32(j),\
         ASCII(b),LOWER(b),SHA(b),MD5(b),HEX(UNHEX(s)) FROM unary_args ORDER BY id",
    );
    assert_eq!(
        result.rows,
        vec![
            vec![
                text("FFE282"),
                Cell::Int(255),
                Cell::UInt(3),
                Cell::UInt(3),
                Cell::Int(3),
                Cell::Int(774348445),
                Cell::Int(3719146973),
                Cell::Int(255),
                text("���"),
                text("8b1889efd04b21fbfcfb302f657990f70a9e6910"),
                text("c28ebb9c116c26b66fc87e61f9a0a2cd"),
                text("FF")
            ],
            vec![Cell::Null; 12]
        ]
    );
    assert_eq!(expr_eval_counters(), (26, 0));

    reset_expr_eval_counters();
    let trimmed = exec(
        &mut s,
        "SELECT LTRIM(b),RTRIM(b),TRIM(b) FROM unary_args ORDER BY id",
    );
    assert_eq!(
        trimmed.rows,
        vec![
            vec![Cell::Binary(vec![0xff, 0xe2, 0x82]); 3],
            vec![Cell::Null; 3]
        ]
    );
    assert_eq!(expr_eval_counters(), (6, 0));

    reset_expr_eval_counters();
    let scalar = exec(
        &mut s,
        "SELECT RTRIM(n),CHAR_LENGTH(n),REVERSE(n),HEX(id) FROM unary_args WHERE id=1",
    );
    assert_eq!(
        scalar.rows,
        vec![vec![text("1.20"), Cell::UInt(4), text("02.1"), text("1")]]
    );
    assert!(expr_eval_counters().1 > 0);
    assert_eq!(budget.used(), 0);
}

#[test]
fn scan_predicate_capacity_preserves_all_conditions_and_both_branches() {
    let (guard, budget) = S2aTestGuards::new("scan-capacity", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE scan_cap(id INT PRIMARY KEY, n INT, extra INT)",
    );
    exec(
        &mut s,
        "INSERT INTO scan_cap VALUES (1,1,9),(2,2,8),(3,NULL,7)",
    );
    // Sixteen tests and fifteen conjunctions leave room for one instruction.
    let full = (0..16)
        .map(|i| format!("n < {}", i + 4))
        .collect::<Vec<_>>()
        .join(" AND ");
    let direct = format!("SELECT id FROM scan_cap WHERE {full} AND id > 1");
    assert_eq!(exec(&mut s, &direct).rows, vec![vec![Cell::Int(2)]]);
    // The outer filter fits the first branch but not the second one. The
    // second must keep both its initial filter and the outer condition.
    let union = format!(
        "SELECT d.id FROM (SELECT * FROM scan_cap UNION ALL SELECT * FROM scan_cap WHERE {full}) d WHERE d.id > 1 ORDER BY d.id"
    );
    assert_eq!(
        exec(&mut s, &union).rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    scan::TEST_SCAN_OUTPUT.with(|trace| assert_eq!(*trace.borrow(), (true, vec![0, 1, 2])));
    assert_eq!(budget.used(), 0);
}

#[test]
fn compact_join_children_keep_keys_duplicates_and_outer_rows() {
    let (guard, budget) = S2aTestGuards::new("join-prune", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut s = engine.session();
    exec(
        &mut s,
        "CREATE TABLE lhs(extra INT, v INT, id INT PRIMARY KEY)",
    );
    exec(
        &mut s,
        "CREATE TABLE rhs(noise INT, k INT, tag VARCHAR(12))",
    );
    exec(&mut s, "INSERT INTO lhs VALUES (10,11,1),(20,22,2)");
    exec(
        &mut s,
        "INSERT INTO rhs VALUES (100,1,'a'),(200,1,'b'),(300,3,'c')",
    );
    let text = |v: &str| Cell::Text(v.into());
    for (kind, threshold) in [
        ("INNER", None),
        ("LEFT", None),
        ("FULL", None),
        ("INNER", Some(256)),
    ] {
        let q = format!(
            "SELECT d.tag,d.v,d.tag FROM (SELECT l.extra, r.noise, l.v, r.tag FROM lhs l {kind} JOIN rhs r ON l.id=r.k) d ORDER BY d.v,d.tag"
        );
        spill::TEST_FORCE_JOIN_SPILL_BYTES.set(threshold);
        scan::TEST_SCAN_COLUMNS.set(0);
        let rows = exec(&mut s, &q).rows;
        let mut want = vec![
            vec![text("a"), Cell::Int(11), text("a")],
            vec![text("b"), Cell::Int(11), text("b")],
        ];
        if kind != "INNER" {
            want.push(vec![Cell::Null, Cell::Int(22), Cell::Null]);
        }
        if kind == "FULL" {
            want.insert(0, vec![text("c"), Cell::Null, text("c")]);
        }
        assert_eq!(rows, want, "{q}");
        assert_eq!(scan::TEST_SCAN_COLUMNS.get(), 4, "{q}");
        assert_eq!(budget.used(), 0);
    }
    spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    scan::TEST_SCAN_COLUMNS.set(0);
    let rows = exec(
        &mut s,
        "SELECT d.v FROM (SELECT l.extra,r.noise,l.v FROM lhs l CROSS JOIN rhs r) d ORDER BY d.v",
    )
    .rows;
    assert_eq!(
        rows,
        [vec![vec![Cell::Int(11)]; 3], vec![vec![Cell::Int(22)]; 3]].concat()
    );
    // CROSS JOIN needs one column to carry each side's row count.
    assert_eq!(scan::TEST_SCAN_COLUMNS.get(), 2);
    assert_eq!(budget.used(), 0);
}

#[test]
fn bound_comparison_direction_nulls_and_quantifiers_agree() {
    let (guard, budget) = S2aTestGuards::new("compare", 64 * 1024 * 1024);
    let engine = Engine::open(&guard.dir).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut s = engine.session();
    exec(&mut s, "CREATE TABLE cmp_rows(id INT PRIMARY KEY,n BIGINT)");
    exec(
        &mut s,
        "INSERT INTO cmp_rows VALUES(1,1),(2,2),(3,3),(4,NULL)",
    );
    exec(&mut s, "CREATE TABLE cmp_bounds(v BIGINT)");
    exec(&mut s, "INSERT INTO cmp_bounds VALUES(2),(NULL)");
    for cold in [false, true] {
        if cold {
            seal_blocks(&engine, "default.cmp_rows", 2);
        }
        for (op, reverse, ids) in [
            ("=", "=", vec![2]),
            ("<>", "<>", vec![1, 3]),
            ("<", ">", vec![1]),
            ("<=", ">=", vec![1, 2]),
            (">", "<", vec![3]),
            (">=", "<=", vec![2, 3]),
        ] {
            let expected: Vec<_> = ids.into_iter().map(|id| vec![Cell::Int(id)]).collect();
            for q in [
                format!("SELECT id FROM cmp_rows WHERE n {op} 2 ORDER BY id"),
                format!(
                    "SELECT d.id FROM (SELECT n,id FROM cmp_rows) d WHERE 2 {reverse} d.n ORDER BY d.id"
                ),
                format!(
                    "SELECT id FROM cmp_rows WHERE n {op} ANY (SELECT v FROM cmp_bounds) ORDER BY id"
                ),
                format!(
                    "SELECT id FROM cmp_rows WHERE n {op} ALL (SELECT v FROM cmp_bounds WHERE v IS NOT NULL) ORDER BY id"
                ),
                format!(
                    "SELECT a.id FROM cmp_rows a WHERE EXISTS(SELECT 1 FROM cmp_bounds b WHERE a.n {op} b.v) ORDER BY a.id"
                ),
            ] {
                assert_eq!(exec(&mut s, &q).rows, expected, "{q} cold={cold}");
            }
            let q = format!("SELECT id FROM cmp_rows WHERE n {op} ALL (SELECT v FROM cmp_bounds)");
            assert!(exec(&mut s, &q).rows.is_empty(), "{q}");
            assert_eq!(budget.used(), 0);
        }
    }
}
