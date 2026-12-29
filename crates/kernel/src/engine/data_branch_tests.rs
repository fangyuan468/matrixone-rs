use super::*;
use crate::kv::{ReadableTable, TableDefinition};

// Documents the current physical-key counterexample; replace this test
// when an independently verified stable branch identity is introduced.
#[test]
fn local_hidden_keys_collide_after_clone_and_tail_reuse() {
    let path = std::env::temp_dir().join(format!(
        "mors-branch-local-hidden-keys-{}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE src(a INT, b VARCHAR(10))",
        "INSERT INTO src VALUES(1,NULL),(1,NULL)",
        "CREATE TABLE dst CLONE src",
        "INSERT INTO src VALUES(2,'left')",
        "INSERT INTO dst VALUES(3,'right')",
    ] {
        session.execute(statement, &[], false).unwrap();
    }
    let rows = |name: &str| {
        let tx = engine.db.begin_read().unwrap();
        View::Read(&tx, 0, None)
            .rows(name, &AtomicBool::new(false), None)
            .unwrap()
    };
    let src = rows("default.src");
    let dst = rows("default.dst");
    let suffix = |key: &str| key.rsplit_once('/').unwrap().1.to_owned();
    // A column clone allocates its own row ids. The two tables stay distinct.
    assert_ne!(suffix(&src[0].0), suffix(&dst[0].0));
    assert_ne!(suffix(&src[1].0), suffix(&dst[1].0));
    assert_ne!(suffix(&src[2].0), suffix(&dst[2].0));
    assert_ne!(src[2].1, dst[2].1);
    session
        .execute("DELETE FROM dst WHERE a=3", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO dst VALUES(4,'again')", &[], false)
        .unwrap();
    assert_eq!(
        session
            .execute("SELECT a, b FROM dst ORDER BY a, b", &[], false)
            .unwrap()
            .rows,
        vec![
            vec![Cell::Int(1), Cell::Null],
            vec![Cell::Int(1), Cell::Null],
            vec![Cell::Int(4), Cell::Text("again".into())],
        ]
    );
    assert!(
        session
            .execute("DATA BRANCH CREATE TABLE branch FROM src", &[], false)
            .is_err()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn failure_child() {
    let path = std::env::var("MORS_BRANCH_TEST_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE src(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO src VALUES(1)", &[], false)
        .unwrap();
    let result = session.execute("DATA BRANCH CREATE TABLE dst FROM src", &[], false);
    assert!(result.is_err());
    assert!(session.execute("SELECT * FROM dst", &[], false).is_err());
}

#[test]
fn branch_failures_and_crashes_rollback_every_stage() {
    use std::{
        fs,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");
    let executable = std::env::current_exe().unwrap();
    for mode in ["FAIL", "CRASH"] {
        for stage in [
            "branch_after_target",
            "branch_after_protection",
            "branch_after_metadata",
        ] {
            let path = std::env::temp_dir().join(format!(
                "mors-branch-fault-{}-{mode}-{stage}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let log = path.join("child.log");
            let output = fs::File::create(&log).unwrap();
            let mut child = Command::new(&executable)
                .args([
                    "--ignored",
                    "--exact",
                    "engine::data_branch_tests::failure_child",
                    "--nocapture",
                ])
                .env("MORS_BRANCH_TEST_PATH", &path)
                .env(format!("MORS_TEST_OWNERSHIP_{mode}"), stage)
                .stdout(Stdio::from(output))
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            if mode == "CRASH" {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !fs::read_to_string(&log)
                    .unwrap()
                    .contains(&format!("ownership-checkpoint:{stage}"))
                {
                    assert!(
                        Instant::now() < deadline && child.try_wait().unwrap().is_none(),
                        "child did not reach {stage}"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                child.kill().unwrap();
                child.wait().unwrap();
            } else {
                assert!(child.wait().unwrap().success());
            }
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            assert_eq!(
                session
                    .execute("SELECT * FROM src", &[], false)
                    .unwrap()
                    .rows
                    .len(),
                1
            );
            assert!(session.execute("SELECT * FROM dst", &[], false).is_err());
            let tx = engine.db.begin_write().unwrap();
            assert!(
                tx.open_table(BRANCHES)
                    .unwrap()
                    .iter()
                    .unwrap()
                    .next()
                    .is_none()
            );
            drop(tx);
            drop(session);
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn merge_failure_child() {
    let path = std::env::var("MORS_BRANCH_MERGE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    assert!(
        session
            .execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
}

#[test]
fn merge_fault_and_process_kill_preserve_rows_and_indexes() {
    use std::{
        fs,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    let executable = std::env::current_exe().unwrap();
    for mode in ["FAIL", "CRASH"] {
        for stage in ["index_rows_written", "index_entries_written"] {
            let path = std::env::temp_dir().join(format!(
                "mors-merge-fault-{}-{mode}-{stage}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            for sql in [
                "CREATE TABLE parent(id INT PRIMARY KEY, val INT UNIQUE)",
                "INSERT INTO parent VALUES(1,10),(2,20)",
                "DATA BRANCH CREATE TABLE child FROM parent",
                "UPDATE child SET val=11 WHERE id=1",
                "DELETE FROM child WHERE id=2",
                "INSERT INTO child VALUES(3,30)",
            ] {
                session.execute(sql, &[], false).unwrap();
            }
            drop(session);
            drop(engine);
            let log = path.join("child.log");
            let mut child = Command::new(&executable)
                .args([
                    "--ignored",
                    "--exact",
                    "engine::data_branch_tests::merge_failure_child",
                    "--nocapture",
                ])
                .env("MORS_BRANCH_MERGE_PATH", &path)
                .env(format!("MORS_TEST_OWNERSHIP_{mode}"), stage)
                .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            if mode == "CRASH" {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !fs::read_to_string(&log)
                    .unwrap()
                    .contains(&format!("ownership-checkpoint:{stage}"))
                {
                    assert!(
                        Instant::now() < deadline && child.try_wait().unwrap().is_none(),
                        "child did not reach {stage}"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                child.kill().unwrap();
                child.wait().unwrap();
            } else {
                assert!(child.wait().unwrap().success());
            }
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            let actual = session
                .execute("SELECT id,val FROM parent ORDER BY id", &[], false)
                .unwrap()
                .rows;
            assert_eq!(
                actual,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)]
                ]
            );
            assert!(
                session
                    .execute("INSERT INTO parent VALUES(4,10)", &[], false)
                    .is_err()
            );
            session
                .execute("DATA BRANCH MERGE child INTO parent", &[], false)
                .unwrap();
            assert_eq!(
                session
                    .execute("SELECT id,val FROM parent ORDER BY id", &[], false)
                    .unwrap()
                    .rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(11)],
                    vec![Cell::Int(3), Cell::Int(30)]
                ]
            );
            drop(session);
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn protected_base_and_version_validation() {
    const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");
    let path = std::env::temp_dir().join(format!("mors-branch-base-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE src(id INT PRIMARY KEY, val INT NOT NULL)",
        "INSERT INTO src VALUES(1,10)",
        "DATA BRANCH CREATE TABLE dst FROM src",
        "UPDATE src SET val=20 WHERE id=1",
        "UPDATE dst SET val=30 WHERE id=1",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let tx = engine.db.begin_write().unwrap();
    let branches = tx.open_table(BRANCHES).unwrap();
    let (key, value) = branches.iter().unwrap().next().unwrap().unwrap();
    let child = key.value();
    let mut record: serde_json::Value = serde_json::from_slice(value.value()).unwrap();
    let view = View::Write(&tx, 0, None);
    assert_eq!(
        record["parent"].as_u64(),
        view.schema("default.src").unwrap().id
    );
    assert_eq!(Some(child), view.schema("default.dst").unwrap().id);
    let internal = View::Write(&tx, crate::snapshots::INTERNAL_TENANT, None);
    let base = format!("__mors_b{child:x}.base");
    assert_eq!(
        internal.schema(&base).unwrap().id,
        record["protection_id"].as_u64()
    );
    assert_eq!(
        internal.rows(&base, &AtomicBool::new(false), None).unwrap()[0].1,
        vec![Cell::Int(1), Cell::Int(10)]
    );
    drop(value);
    drop(key);
    drop(branches);
    assert!(crate::snapshots::validate_branches(&tx).is_ok());
    record["parent"] = child.into();
    let bytes = serde_json::to_vec(&record).unwrap();
    tx.open_table(BRANCHES)
        .unwrap()
        .insert(child, bytes.as_slice())
        .unwrap();
    assert!(crate::snapshots::validate_branches(&tx).is_err());
    tx.commit().unwrap();
    drop(session);
    drop(engine);
    assert!(Engine::open(&path).is_err());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn healthy_v2_snapshot_keeps_select_and_supplies_branch_rows() {
    const SNAPSHOTS: TableDefinition<&str, &[u8]> = TableDefinition::new("snapshots_v1");
    let path =
        std::env::temp_dir().join(format!("mors-snapshot-branch-order-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE src(id INT PRIMARY KEY, val INT)",
        "INSERT INTO src VALUES(1,10)",
        "CREATE SNAPSHOT saved FOR TABLE default src",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    {
        let tx = engine.db.begin_read().unwrap();
        let headers = tx.open_table(SNAPSHOTS).unwrap();
        let raw = headers.get("saved").unwrap().unwrap();
        assert!(raw.value().starts_with(b"MSH2"));
        let catalog = crate::snapshots::v2::load(&View::Read(&tx, 0, None), "saved").unwrap();
        assert!(catalog.header.order > catalog.tables[0].table_id);
    }
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        session
            .execute("SELECT val FROM src{snapshot='saved'}", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(10)]]
    );
    session
        .execute(
            "DATA BRANCH CREATE TABLE dst FROM src{snapshot='saved'}",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(
        session
            .execute("SELECT id, val FROM dst", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    assert!(
        session
            .execute(
                "DATA BRANCH DIFF src AGAINST src{snapshot='saved'}",
                &[],
                false,
            )
            .unwrap()
            .rows
            .is_empty()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn obsolete_or_corrupt_snapshot_headers_never_fall_back_or_mutate_data() {
    const HEADERS: TableDefinition<&str, &[u8]> = TableDefinition::new("snapshots_v1");
    // A complete, formerly valid, empty sys account snapshot (including the ID high-water mark).
    const JSON: &[u8] = br#"{"name":"saved","id":1,"owner":0,"scope":"Account","databases":[]}"#;
    for corrupt_current in [false, true] {
        // Storage errors poison the engine. Exercise each entry point on
        // a fresh database so that an earlier rejection cannot mask a later one.
        for statement in [
            "SHOW SNAPSHOTS",
            "SELECT id FROM src{snapshot='saved'}",
            "SHOW CREATE TABLE src{snapshot='saved'}",
            "DATA BRANCH CREATE TABLE dst FROM src{snapshot='saved'}",
            "RESTORE TABLE default.src{snapshot=saved}",
            "RESTORE DATABASE default{snapshot=saved}",
            "RESTORE ACCOUNT sys{snapshot=saved}",
            "RESTORE CLUSTER{snapshot=saved}",
            "CREATE SNAPSHOT IF NOT EXISTS saved FOR ACCOUNT sys",
            "DROP SNAPSHOT IF EXISTS saved",
            "DROP SNAPSHOT saved",
        ] {
            let path = std::env::temp_dir().join(format!(
                "mors-reject-snapshot-{}-{corrupt_current}",
                std::process::id()
            ));
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut session = engine.session();
            for statement in [
                "CREATE TABLE src(id INT PRIMARY KEY)",
                "INSERT INTO src VALUES(1)",
                "DROP SNAPSHOT IF EXISTS saved",
            ] {
                session.execute(statement, &[], false).unwrap();
            }
            if corrupt_current {
                session
                    .execute("CREATE SNAPSHOT saved FOR ACCOUNT sys", &[], false)
                    .unwrap();
            }
            drop(session);
            let tx = engine.db.begin_write().unwrap();
            let mut headers = tx.open_table(HEADERS).unwrap();
            let (invalid, expected) = if corrupt_current {
                let mut bytes = headers.get("saved").unwrap().unwrap().value().to_vec();
                assert!(bytes.starts_with(b"MSH2"));
                *bytes.last_mut().unwrap() ^= 1;
                (bytes, "checksum")
            } else {
                tx.open_table(crate::storage::FORMAT)
                    .unwrap()
                    .insert("last_snapshot_id", 1)
                    .unwrap();
                (JSON.to_vec(), "rebuild")
            };
            headers.insert("saved", invalid.as_slice()).unwrap();
            drop(headers);
            tx.commit().unwrap();
            let error = engine.session().execute(statement, &[], false).unwrap_err();
            assert_eq!(error.code, 1105, "{statement}: {error:?}");
            assert!(error.message.contains(expected), "{statement}: {error:?}");
            assert!(error.fatal, "{statement}");
            drop(engine);
            let error = Engine::open(&path)
                .err()
                .expect("invalid snapshot accepted at startup");
            assert!(error.message.contains(expected), "{error:?}");
            {
                let db = crate::storage::open_test_database(&path);
                let tx = db.begin_read().unwrap();
                let view = View::Read(&tx, 0, None);
                let _access = view.column_access();
                let rows = view
                    .rows("default.src", &AtomicBool::new(false), None)
                    .unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].1, vec![Cell::Int(1)]);
                assert_eq!(view.schema("default.dst").unwrap_err().code, 1146);
                let headers = tx.open_table(HEADERS).unwrap();
                assert_eq!(
                    headers.get("saved").unwrap().unwrap().value(),
                    invalid.as_slice()
                );
            }
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn missing_branch_clone_order_is_rejected() {
    const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");
    let path =
        std::env::temp_dir().join(format!("mors-missing-branch-order-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE src(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    session
        .execute("DATA BRANCH CREATE TABLE dst FROM src", &[], false)
        .unwrap();
    let tx = engine.db.begin_write().unwrap();
    let mut branches = tx.open_table(BRANCHES).unwrap();
    let (child, mut record) = {
        let (key, value) = branches.iter().unwrap().next().unwrap().unwrap();
        (
            key.value(),
            serde_json::from_slice::<serde_json::Value>(value.value()).unwrap(),
        )
    };
    record.as_object_mut().unwrap().remove("clone_order");
    branches
        .insert(child, serde_json::to_vec(&record).unwrap().as_slice())
        .unwrap();
    drop(branches);
    tx.commit().unwrap();
    drop(session);
    drop(engine);
    let error = Engine::open(&path).err().unwrap();
    assert!(error.message.contains("invalid data branch metadata"));
    std::fs::remove_dir_all(path).unwrap();
}
