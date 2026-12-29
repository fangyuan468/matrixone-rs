use super::*;
use crate::{
    exec_guard,
    storage::{column_catalog, column_layout, column_mvcc::CommitOutcome},
};
use std::path::PathBuf;

const SAMPLE: &str = "SELECT ts FROM (SELECT JSON_UNQUOTE(JSON_EXTRACT(    Mo_CtL('CN','getSnapshot',''),'$.result')) AS ts) AS sample";

fn path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("mors-read-point-{name}-{}", std::process::id()))
}

fn query(session: &mut Session, sql: &str) -> Reply {
    session
        .execute(sql, &[], false)
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
}

fn sample(session: &mut Session) -> String {
    let result = query(session, SAMPLE);
    let [row] = result.rows.as_slice() else {
        panic!("{result:?}")
    };
    let [Cell::Text(point)] = row.as_slice() else {
        panic!("{row:?}")
    };
    point.clone()
}

fn age(points: &ReadPoints, id: &str) {
    let mut state = points.state.lock().unwrap();
    state
        .points
        .iter_mut()
        .find(|point| point.id == id)
        .unwrap()
        .expires = Instant::now();
}

#[test]
fn read_point_timestamp_domain_and_instance_lookup() {
    let first_path = path("first-instance");
    let second_path = path("second-instance");
    {
        let first = Engine::open(&first_path).unwrap();
        let second = Engine::open(&second_path).unwrap();
        let mut session = first.session();
        query(&mut session, "CREATE TABLE t(v INT)");
        let mut previous = 0;
        for _ in 0..CAPACITY {
            let point = sample(&mut session);
            let (physical, logical) = point.split_once('-').unwrap();
            let physical: i64 = physical.parse().unwrap();
            let logical: u32 = logical.parse().unwrap();
            assert_eq!(point, format!("{physical}-{logical}"));
            assert!(physical > previous);
            previous = physical;
            assert!(second.read_points.acquire(&point).is_err());
        }
        let other_point = sample(&mut second.session());
        assert!(first.read_points.acquire(&other_point).is_err());

        for (point, expected) in [
            ("0-0", "invalid MO_TS read point"),
            ("9223372036854775808-0", "invalid MO_TS read point"),
            ("1-4294967296", "invalid MO_TS read point"),
            (
                "9223372036854775807-4294967295",
                "unknown or expired historical read point",
            ),
        ] {
            let sql = format!("SELECT v FROM t {{MO_TS='{point}'}}");
            for prepare in [true, false] {
                let error = session.execute(&sql, &[], prepare).unwrap_err();
                assert_eq!(error.code, 20301);
                assert_eq!(error.message, expected);
            }
        }
    }
    std::fs::remove_dir_all(first_path).unwrap();
    std::fs::remove_dir_all(second_path).unwrap();
}

#[test]
fn read_point_prepare_committed_visibility_and_physical_index() {
    let path = path("visibility");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        let mut reader = engine.session();
        query(
            &mut writer,
            "CREATE TABLE t(id INT PRIMARY KEY, v INT, INDEX by_value(v))",
        );
        query(&mut writer, "INSERT INTO t VALUES(1,10),(2,20),(3,30)");
        exec_guard::reset_stats();
        assert!(reader.execute(SAMPLE, &[], true).unwrap().rows.is_empty());
        assert!(engine.read_points.state.lock().unwrap().points.is_empty());
        assert_eq!(exec_guard::snapshot_stats().physical_selects, 0);
        query(&mut writer, "BEGIN");
        query(&mut writer, "UPDATE t SET v=11 WHERE id=1");
        let first = sample(&mut writer);
        query(&mut writer, "COMMIT");
        let second = sample(&mut reader);
        query(&mut writer, "BEGIN");
        query(&mut writer, "UPDATE t SET v=12 WHERE id=1");
        let third = sample(&mut reader);
        query(&mut writer, "ROLLBACK");
        assert_ne!(first, second);
        assert_ne!(second, third);

        let old = format!("SELECT id FROM t {{MO_TS='{first}'}} WHERE v=10");
        exec_guard::reset_stats();
        assert!(reader.execute(&old, &[], true).unwrap().rows.is_empty());
        assert_eq!(exec_guard::snapshot_stats().physical_selects, 0);
        assert_eq!(query(&mut reader, &old).rows, vec![vec![Cell::Int(1)]]);
        let stats = exec_guard::snapshot_stats();
        assert!(stats.physical_selects > 0, "{stats:?}");
        assert_eq!(stats.secondary_index_lookups, 1, "{stats:?}");
        for point in [second, third] {
            assert_eq!(
                query(
                    &mut reader,
                    &format!("SELECT v FROM t {{MO_TS='{point}'}} WHERE id=1")
                )
                .rows,
                vec![vec![Cell::Int(11)]],
            );
        }
        assert!(
            query(&mut reader, "SELECT id FROM t WHERE v=10")
                .rows
                .is_empty()
        );

        for bad_sql in [
            "SELECT * FROM t {MO_TS='1-0'}".to_owned(),
            "SELECT * FROM t {MO_TS='bad'}".to_owned(),
            format!("SELECT t.v FROM t {{MO_TS='{first}'}} JOIN t AS u ON t.id=u.id"),
            format!("SELECT v FROM t {{MO_TS='{first}'}} WHERE EXISTS(SELECT 1 FROM t)"),
            format!("SELECT v FROM t {{MO_TS='{first}'}} FOR UPDATE"),
            format!("WITH c AS (SELECT v FROM t {{MO_TS='{first}'}}) SELECT * FROM c"),
            format!("CREATE TABLE copy AS SELECT v FROM t {{MO_TS='{first}'}}"),
        ] {
            for prepare in [true, false] {
                assert!(reader.execute(&bad_sql, &[], prepare).is_err(), "{bad_sql}");
            }
        }
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn read_point_rank_applies_to_historical_candidates_only() {
    let path = path("rank");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    query(
        &mut session,
        "CREATE TABLE ranked(id INT PRIMARY KEY, v VECF32(1))",
    );
    let rows = (1..=240)
        .map(|id| format!("({id},'[{id}]')"))
        .collect::<Vec<_>>()
        .join(",");
    query(&mut session, &format!("INSERT INTO ranked VALUES {rows}"));
    query(
        &mut session,
        "CREATE INDEX idx USING ivfflat ON ranked(v) LISTS=8",
    );
    query(&mut session, "SET probe_limit=8");
    let point = sample(&mut session);
    query(&mut session, "UPDATE ranked SET v='[0.01]' WHERE id=210");
    let ranking = "SELECT id FROM ranked WHERE id>100 AND v IS NOT NULL ORDER BY l2_distance(v,'[0]') LIMIT 5 BY RANK WITH OPTION ";
    let old = ranking.replace("FROM ranked ", &format!("FROM ranked {{MO_TS='{point}'}} "));
    for (statement, expected, probe) in [
        (format!("{ranking}'mode=post'"), vec![210], true),
        (format!("{old}'mode=post'"), vec![], true),
        (
            format!("{old}'mode=force'"),
            vec![101, 102, 103, 104, 105],
            false,
        ),
        (
            format!("{ranking}'mode=force'"),
            vec![210, 101, 102, 103, 104],
            false,
        ),
    ] {
        crate::ivfflat::DECODED_ENTRIES.set(0);
        assert!(
            session
                .execute(&statement, &[], true)
                .unwrap()
                .rows
                .is_empty()
        );
        assert_eq!(crate::ivfflat::DECODED_ENTRIES.get(), 0);
        assert_eq!(
            query(&mut session, &statement).rows,
            expected
                .into_iter()
                .map(|id| vec![Cell::Int(id)])
                .collect::<Vec<_>>()
        );
        assert_eq!(crate::ivfflat::DECODED_ENTRIES.get() > 0, probe);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn read_points_bound_retention_and_never_rebind_after_reopen() {
    let path = path("lifecycle");
    let old;
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        old = sample(&mut session);
        let mut points = vec![old.clone()];
        for _ in 1..CAPACITY {
            points.push(sample(&mut session));
        }
        assert_eq!(engine.db.foreground_read_count(), 0);
        let mut readers = points
            .iter()
            .map(|id| engine.read_points.acquire(id).unwrap())
            .collect::<Vec<_>>();
        assert!(session.execute(SAMPLE, &[], false).is_err());
        age(&engine.read_points, &old);
        assert!(engine.read_points.acquire(&old).is_err());
        assert_eq!(
            engine.read_points.state.lock().unwrap().points.len(),
            CAPACITY
        );
        readers.pop();
        let new = sample(&mut session);
        assert!(engine.read_points.acquire(&new).is_ok());
        assert!(engine.read_points.acquire(points.last().unwrap()).is_err());
        {
            let mut state = engine.read_points.state.lock().unwrap();
            let expired = Instant::now();
            state.window = Some(expired);
            for point in &mut state.points {
                point.expires = expired;
            }
        }
        assert!(session.execute(SAMPLE, &[], false).is_err());
        assert!(engine.read_points.drained_window().is_none());
        drop(readers);
        assert!(engine.read_points.drained_window().is_some());
        assert!(session.execute(SAMPLE, &[], false).is_err());
        let maintenance = column_maintenance::Maintenance::start(
            engine.db.clone(),
            engine.stopped.clone(),
            engine.read_points.clone(),
        )
        .unwrap();
        maintenance.configure_test(4096, 4, Duration::from_millis(20));
        let timeout = Instant::now() + Duration::from_secs(3);
        while engine.read_points.state.lock().unwrap().window.is_some() {
            assert!(
                Instant::now() < timeout,
                "maintenance did not reopen the drained window"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.read_points.acquire(&sample(&mut session)).is_ok());
        assert!(engine.read_points.acquire(&old).is_err());
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_ne!(sample(&mut session), old);
        assert!(engine.read_points.acquire(&old).is_err());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn read_point_cold_object_survives_expiry_while_query_is_cancelled() {
    struct CancelAtChunk<'a> {
        engine: &'a Engine,
        point: &'a str,
        object: &'a std::path::Path,
        cancel: Arc<AtomicBool>,
        hit: bool,
    }
    impl ColumnResultSink for CancelAtChunk<'_> {
        fn begin(&mut self, _: &[Column]) -> bool {
            true
        }
        fn push_chunk(&mut self, chunk: &ColumnChunkView<'_>) -> Result<ChunkAction> {
            assert!(matches!(chunk.cell(0, 0)?, ColumnCell::Int(10)));
            age(&self.engine.read_points, self.point);
            self.engine.read_points.reap();
            assert!(self.engine.read_points.acquire(self.point).is_err());
            let error = column_catalog::reclaim_unreachable_objects(&self.engine.db).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
            assert!(self.object.exists());
            self.hit = true;
            self.cancel.store(true, Ordering::Release);
            check_cancel(&self.cancel)?;
            Ok(ChunkAction::Consumed)
        }
        fn drain_rows(&mut self, _: &mut Vec<Vec<Cell>>) -> Result<()> {
            unreachable!("the cancelled sink must not drain")
        }
    }

    let path = path("gc");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        query(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        query(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
        column_concurrency_tests::seal(&engine);
        let (id, object) = {
            let tx = engine.db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            let id = view.schema("default.t").unwrap().id.unwrap();
            let catalog = column_catalog::catalog_snapshot(&tx, 0, id).unwrap();
            let block = catalog.block_pages().next_page(10).unwrap()[0].block_id;
            (
                id,
                tx.column_object_root()
                    .unwrap()
                    .join(format!("{block:016x}.mobj")),
            )
        };
        let point = sample(&mut session);
        query(&mut session, "UPDATE t SET v=100 WHERE id=1");
        query(&mut session, "INSERT INTO t VALUES(3,30)");
        column_concurrency_tests::seal(&engine);
        let limits = column_layout::SealBudget {
            max_rows: 100,
            max_bytes: 65536,
            max_blocks: 10,
        };
        assert!(matches!(
            column_layout::try_compact_table(&engine.db, 0, id, 2, limits).unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
        let error = column_catalog::reclaim_unreachable_objects(&engine.db).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert!(object.exists());
        let read = format!("SELECT v FROM t {{MO_TS='{point}'}} ORDER BY id");
        assert_eq!(
            query(&mut session, &read).rows,
            vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]
        );
        let mut sink = CancelAtChunk {
            engine: &engine,
            point: &point,
            object: &object,
            cancel: session.cancel.clone(),
            hit: false,
        };
        let error = session
            .execute_with_sink(&read, &[], false, Some(&mut sink))
            .unwrap_err();
        assert!(sink.hit, "historical read did not reach the column sink");
        assert_eq!((error.code, error.state), (1317, "70100"));
        engine.read_points.reap();
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(
            !object.exists(),
            "retired object remained pinned after cancelled reader"
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn read_point_concurrent_readers_keep_their_view_during_writes() {
    let path = path("concurrent");
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        query(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        query(&mut writer, "INSERT INTO t VALUES(1,10)");
        let point = sample(&mut writer);
        let historical = format!("SELECT v FROM t {{MO_TS='{point}'}} WHERE id=1");
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut reader = engine.session();
                    let shared = engine.read_points.acquire(&point).unwrap();
                    let view = View::Read(&shared, 0, None);
                    let access = view.column_access();
                    start.wait();
                    for _ in 0..4 {
                        assert_eq!(
                            query(&mut reader, &historical).rows,
                            vec![vec![Cell::Int(10)]]
                        );
                    }
                    drop(access);
                });
            }
            start.wait();
            for value in 11..15 {
                query(&mut writer, &format!("UPDATE t SET v={value} WHERE id=1"));
            }
        });
        let tx = engine.read_points.acquire(&point).unwrap();
        assert_eq!(tx.column_access.load(Ordering::Acquire), 0);
        assert_eq!(
            query(&mut writer, "SELECT v FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(14)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}
