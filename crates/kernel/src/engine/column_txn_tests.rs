//! Integration fixtures for the SQL owner's native transaction and column MVCC.
//! These exercise the SQL handoff and the underlying transaction primitives.

use super::*;
use crate::storage::column_mvcc::{CommitOutcome, Publisher, ReadView};

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

#[test]
fn column_sql_transaction_create_declared_names() {
    let path = r17b_test_path("declared-names");
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        assert!(
            writer
                .execute("CREATE TABLE bad(Mix INT, mix INT)", &[], false)
                .is_err()
        );
        sql(
            &mut writer,
            "CREATE TABLE names(Mix INT PRIMARY KEY, `Quoted Name` INT)",
        );
        sql(
            &mut writer,
            "INSERT INTO names(mix, `quoted name`) VALUES(1,2)",
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        let result = sql(&mut reader, "DESC names");
        assert_eq!(result.rows[0][0], Cell::Text("Mix".into()));
        assert_eq!(result.rows[1][0], Cell::Text("Quoted Name".into()));
        assert_eq!(
            sql(&mut reader, "SELECT MIX FROM names").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_drop_database_after_catalog_read() {
    let path = r17b_test_path("txn-drop-database");
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE DATABASE app");
        sql(&mut writer, "CREATE TABLE app.t(id INT PRIMARY KEY)");
        sql(&mut writer, "INSERT INTO app.t VALUES(1)");
        sql(&mut writer, "CREATE SNAPSHOT saved FOR DATABASE app");
        sql(&mut writer, "SET autocommit=0");
        for finish in ["ROLLBACK", "COMMIT"] {
            assert_eq!(sql(&mut writer, "SHOW TABLES FROM app").rows.len(), 1);
            sql(&mut writer, "DROP DATABASE app");
            assert!(writer.execute("SELECT * FROM app.t", &[], false).is_err());
            assert_eq!(
                sql(&mut reader, "SELECT * FROM app.t").rows,
                vec![vec![Cell::Int(1)]]
            );
            sql(&mut writer, finish);
        }
        assert!(reader.execute("SELECT * FROM app.t", &[], false).is_err());
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert!(reader.execute("SELECT * FROM app.t", &[], false).is_err());
        assert_eq!(
            sql(&mut reader, "SELECT * FROM app.t{snapshot='saved'}").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_deleted_accounts_cluster_dependencies() {
    let path = r17b_test_path("cluster-foreign-keys");
    let restore = "RESTORE CLUSTER{snapshot=frozen}";
    let targeted = "RESTORE ACCOUNT north{snapshot=frozen}";
    let read = "SELECT id FROM company.child WHERE pid=3";
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let old = engine
            .create_internal_account("north", "owner", [3; 20])
            .unwrap();
        let south = engine
            .create_internal_account("south", "owner", [4; 20])
            .unwrap();
        let west = engine
            .create_internal_account("west", "owner", [8; 20])
            .unwrap();
        for id in [old, south, west] {
            let mut account = engine.session_for_tenant(id).unwrap();
            sql(&mut account, "CREATE DATABASE company");
            sql(
                &mut account,
                "CREATE TABLE company.parent(id INT PRIMARY KEY)",
            );
            sql(
                &mut account,
                "CREATE TABLE company.child(id INT PRIMARY KEY, pid INT, FOREIGN KEY(pid) REFERENCES company.parent(id))",
            );
            sql(&mut account, "INSERT INTO company.parent VALUES(3)");
            sql(&mut account, "INSERT INTO company.child VALUES(7,3)");
        }
        sql(&mut sys, "CREATE SNAPSHOT frozen FOR CLUSTER");
        for name in ["north", "south", "west"] {
            sql(&mut sys, &format!("DROP ACCOUNT {name}"));
        }
        let extra = engine
            .create_internal_account("extra", "owner", [9; 20])
            .unwrap();
        let fresh = engine
            .create_internal_account("west", "owner", [5; 20])
            .unwrap();
        {
            let mut user = engine.session_for_tenant(extra).unwrap();
            assert!(user.execute(targeted, &[], false).is_err());
            assert!(user.execute(restore, &[], false).is_err());
        }
        let id = |name| {
            engine
                .internal_account_admin(name, "owner")
                .unwrap()
                .map(|a| a.tenant)
        };
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(restore, &[], false).unwrap_err().code, 1037);
        assert_eq!(id("extra"), Some(extra));
        assert_eq!(id("north"), None);
        assert_eq!(id("south"), None);
        assert!(
            engine
                .internal_account_admin("west", "owner")
                .unwrap()
                .unwrap()
                .verifier
                == [5; 20]
        );
        sql(&mut sys, targeted);
        assert_eq!(id("extra"), Some(extra));
        assert_eq!(id("south"), None);
        let current = id("north").unwrap();
        assert!(current > fresh);
        sql(&mut sys, restore);
        assert_eq!(id("extra"), None);
        assert_eq!(id("north"), Some(current));
        assert!(id("south").unwrap() > current);
        assert_eq!(id("west"), Some(fresh));
        assert!(
            engine
                .internal_account_admin("west", "owner")
                .unwrap()
                .unwrap()
                .verifier
                == [8; 20]
        );
        sql(&mut sys, restore);
    }
    {
        let engine = Engine::open(&path).unwrap();
        for name in ["north", "south", "west"] {
            let id = engine
                .internal_account_admin(name, "owner")
                .unwrap()
                .unwrap()
                .tenant;
            let mut admin = engine.session_for_tenant(id).unwrap();
            assert_eq!(sql(&mut admin, read).rows, vec![vec![Cell::Int(7)]]);
            assert!(
                admin
                    .execute("INSERT INTO company.child VALUES(9,42)", &[], false)
                    .is_err()
            );
            assert!(
                admin
                    .execute("DELETE FROM company.parent WHERE id=3", &[], false)
                    .is_err()
            );
            sql(&mut admin, "INSERT INTO company.child VALUES(8,3)");
        }
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_deleted_account_atomicity_and_authorization() {
    let path = r17b_test_path("recreate-tenant");
    let restore = "RESTORE ACCOUNT source_ac{snapshot=saved}";
    let history = "SELECT v FROM app.t{snapshot='saved'} WHERE id=1";
    let read = "SELECT id FROM app.t WHERE v=7";
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let old = engine
            .create_internal_account("source_ac", "owner", [7; 20])
            .unwrap();
        let other = engine
            .create_internal_account("other_ac", "owner", [8; 20])
            .unwrap();
        let mut source = engine.session_for_tenant(old).unwrap();
        let mut target = engine.session_for_tenant(other).unwrap();
        sql(&mut source, "CREATE DATABASE app");
        sql(
            &mut source,
            "CREATE TABLE app.t(id INT PRIMARY KEY, v INT, UNIQUE KEY k(v))",
        );
        sql(&mut source, "INSERT INTO app.t VALUES(1,7)");
        sql(&mut sys, "CREATE SNAPSHOT saved FOR ACCOUNT source_ac");
        sql(&mut sys, "DROP ACCOUNT source_ac");
        assert_eq!(sql(&mut sys, history).rows, vec![vec![Cell::Int(7)]]);
        assert!(target.execute(history, &[], false).is_err());
        assert!(target.execute(restore, &[], false).is_err());
        assert!(
            sys.execute(&format!("{restore} TO ACCOUNT missing"), &[], false)
                .is_err()
        );
        assert!(
            sys.execute(&format!("{restore} TO ACCOUNT sys"), &[], false)
                .is_err()
        );
        sql(&mut sys, &format!("{restore} TO ACCOUNT other_ac"));
        assert_eq!(sql(&mut target, read).rows, vec![vec![Cell::Int(1)]]);
        assert!(
            engine
                .internal_account_admin("source_ac", "owner")
                .unwrap()
                .is_none()
        );
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(restore, &[], false).unwrap_err().code, 1037);
        assert!(
            engine
                .internal_account_admin("source_ac", "owner")
                .unwrap()
                .is_none()
        );
        assert_eq!(sql(&mut sys, history).rows, vec![vec![Cell::Int(7)]]);
        sql(&mut sys, restore);
        let current = engine
            .internal_account_admin("source_ac", "owner")
            .unwrap()
            .unwrap();
        assert!(current.tenant > other && current.verifier == [7; 20]);
        assert!(source.execute(read, &[], false).is_err());
        assert!(engine.session_for_tenant(old).is_err());
        let mut new = engine.session_for_tenant(current.tenant).unwrap();
        assert_eq!(sql(&mut new, read).rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(
            new.execute("INSERT INTO app.t VALUES(2,7)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        assert!(new.execute(history, &[], false).is_err());
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let current = engine
            .internal_account_admin("source_ac", "owner")
            .unwrap()
            .unwrap();
        let mut new = engine.session_for_tenant(current.tenant).unwrap();
        assert_eq!(sql(&mut new, read).rows, vec![vec![Cell::Int(1)]]);
        sql(&mut sys, "DROP ACCOUNT source_ac");
        let same = engine
            .create_internal_account("source_ac", "owner", [5; 20])
            .unwrap();
        let mut connected = engine.session_for_tenant(same).unwrap();
        assert!(sys.execute(restore, &[], false).is_err());
        assert!(connected.execute(read, &[], false).is_err());
        drop(connected);
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(restore, &[], false).unwrap_err().code, 1037);
        let admin = || {
            engine
                .internal_account_admin("source_ac", "owner")
                .unwrap()
                .unwrap()
        };
        assert!(admin().verifier == [5; 20]);
        sql(&mut sys, restore);
        let recovered = admin();
        assert!(recovered.tenant == same && recovered.verifier == [7; 20]);
        let mut restored = engine.session_for_tenant(same).unwrap();
        assert_eq!(sql(&mut restored, read).rows, vec![vec![Cell::Int(1)]]);
        sql(&mut sys, "DROP ACCOUNT source_ac");
        let fresh = engine
            .create_internal_account("source_ac", "replacement", [9; 20])
            .unwrap();
        let mut replacement = engine.session_for_tenant(fresh).unwrap();
        sql(&mut replacement, "CREATE DATABASE unrelated");
        assert!(sys.execute(restore, &[], false).is_err());
        sql(&mut replacement, "DROP DATABASE unrelated");
        sql(&mut sys, restore);
        assert!(
            engine
                .internal_account_admin("source_ac", "owner")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            engine
                .internal_account_admin("source_ac", "replacement")
                .unwrap()
                .unwrap()
                .tenant,
            fresh
        );
        assert_eq!(sql(&mut replacement, read).rows, vec![vec![Cell::Int(1)]]);
        sql(&mut replacement, "CREATE ROLE custom_role");
        sql(&mut sys, "CREATE SNAPSHOT complex FOR ACCOUNT source_ac");
        sql(&mut sys, "DROP ACCOUNT source_ac");
        assert!(
            sys.execute("RESTORE ACCOUNT source_ac{snapshot=complex}", &[], false)
                .is_err()
        );
        assert!(
            engine
                .internal_account_admin("source_ac", "replacement")
                .unwrap()
                .is_none()
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_native_budget_row_statement_and_commit_history() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            WriteTransaction::set_restore_native_limit_for_test(None);
        }
    }
    let _reset = Reset;
    let path = std::env::temp_dir().join(format!(
        "mors-v2-native-row-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.t(id INT PRIMARY KEY, v INT)",
        "INSERT INTO app.t VALUES(1,10)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "INSERT INTO app.t VALUES(2,20)",
        "BEGIN",
        "INSERT INTO app.t VALUES(3,30)",
        "SAVEPOINT staged_prior",
    ] {
        sql(&mut session, statement);
    }
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1235, "{error:?}");
    sql(&mut session, "RELEASE SAVEPOINT staged_prior");
    WriteTransaction::set_restore_native_limit_for_test(Some(100));
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1037, "{error:?}");
    assert_eq!(
        sql(&mut session, "SELECT id FROM app.t ORDER BY id")
            .rows
            .len(),
        3
    );
    WriteTransaction::set_restore_native_limit_for_test(Some(1024 * 1024));
    sql(&mut session, "RESTORE DATABASE app{snapshot=saved}");
    assert_eq!(sql(&mut session, "SELECT id FROM app.t").rows.len(), 1);
    let Some(Transaction::Write(tx)) = &session.transaction else {
        panic!("expected native transaction")
    };
    tx.limit_next_native_write_for_test();
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1037, "{error:?}");
    assert_eq!(sql(&mut session, "SELECT id FROM app.t").rows.len(), 1);
    sql(&mut session, "ROLLBACK");
    assert_eq!(sql(&mut session, "SELECT id FROM app.t").rows.len(), 2);
    for statement in [
        "CREATE TABLE default.audit(id INT PRIMARY KEY, v INT)",
        "INSERT INTO default.audit VALUES(1,10)",
        "CREATE PITR p FOR TABLE default audit RANGE 1 'h'",
        "BEGIN",
        "RESTORE DATABASE app{snapshot=saved}",
        "UPDATE default.audit SET v=99 WHERE id=1",
    ] {
        sql(&mut session, statement);
    }
    let Some(Transaction::Write(tx)) = &session.transaction else {
        panic!("expected native transaction")
    };
    tx.limit_next_native_write_for_test();
    let error = session.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!(error.code, 1037, "{error:?}");
    assert_eq!(
        sql(&mut session, "SELECT v FROM default.audit").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(sql(&mut session, "SELECT id FROM app.t").rows.len(), 2);
    sql(&mut session, "RESTORE DATABASE app{snapshot=saved}");
    assert_eq!(sql(&mut session, "SELECT id FROM app.t").rows.len(), 1);
    sql(&mut session, "INSERT INTO app.t VALUES(4,40)");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_native_budget_publish_cleans_multiple_staged_objects() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-native-publish-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.a(id INT PRIMARY KEY)",
        "CREATE TABLE app.b(id INT PRIMARY KEY)",
        "INSERT INTO app.a VALUES(1)",
        "INSERT INTO app.b VALUES(1)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "INSERT INTO app.a VALUES(2)",
        "INSERT INTO app.b VALUES(2)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1037, "{error:?}");
    assert_eq!(r17b_mobj_files(&root), before);
    for table in ["a", "b"] {
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM app.{table}"))
                .rows
                .len(),
            2
        );
    }
    sql(&mut session, "RESTORE DATABASE app{snapshot=saved}");
    for table in ["a", "b"] {
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM app.{table}"))
                .rows
                .len(),
            1
        );
    }
    let restore_size = TEST_RESTORE_PUBLISH_SIZE.with(|size| size.get());
    assert!(restore_size > 256);
    for table in ["a", "b"] {
        sql(&mut session, &format!("INSERT INTO app.{table} VALUES(2)"));
    }
    let before = r17b_mobj_files(&root);
    WriteTransaction::set_restore_native_limit_for_test(Some(restore_size / 2));
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    WriteTransaction::set_restore_native_limit_for_test(None);
    assert_eq!(error.code, 1037, "{error:?}");
    assert_eq!(r17b_mobj_files(&root), before);
    for table in ["a", "b"] {
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM app.{table}"))
                .rows
                .len(),
            2
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn w3a_publication_boundaries_survive_process_kill() {
    const PATH_ENV: &str = "MORS_W3A_KILL_PATH";
    const MODE_ENV: &str = "MORS_W3A_KILL_MODE";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut session = engine.session();
        sql(&mut session, "BEGIN");
        let grouped = std::env::var(MODE_ENV).as_deref() == Ok("fragment-group");
        if grouped {
            // A buffered update would make the insert flush that one row
            // before the eight-piece spill batch.
            crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(1);
            std::fs::write(path.join("ready").with_extension("arm"), b"arm").unwrap();
            sql(
                &mut session,
                "INSERT INTO append_t SELECT result FROM generate_series(1,8) g",
            );
        } else {
            sql(&mut session, "UPDATE row_t SET v=20 WHERE id=1");
            sql(&mut session, "UPDATE col_t SET v=20 WHERE id=1");
            crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(1);
            std::fs::write(path.join("ready").with_extension("arm"), b"arm").unwrap();
        }
        sql(&mut session, "COMMIT");
        panic!("write returned before crash marker");
    }
    for (mode, marker) in [
        ("before", "MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH"),
        ("after", "MORS_TEST_COMMIT_AFTER_NATIVE_BEFORE_REPLY"),
        ("fragment", "MORS_TEST_COLUMN_PRIVATE_FRAGMENT_SYNCED"),
        ("fragment-group", "MORS_TEST_COLUMN_PRIVATE_FRAGMENT_SYNCED"),
    ] {
        let path =
            std::env::temp_dir().join(format!("mors-w3a-kill-{mode}-{}", std::process::id()));
        {
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            sql(
                &mut session,
                "CREATE TABLE row_t(id INT PRIMARY KEY, v INT)",
            );
            sql(&mut session, "INSERT INTO row_t VALUES(1,10)");
        }
        let (before_seq, before_commits) = {
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            sql(
                &mut session,
                "CREATE TABLE col_t(id INT PRIMARY KEY, v INT UNIQUE)",
            );
            sql(&mut session, "INSERT INTO col_t VALUES(1,10)");
            if mode == "fragment-group" {
                sql(&mut session, "CREATE TABLE append_t(a INT)");
            }
            let view = Publisher::open(&engine.db).unwrap().read_view().unwrap();
            let commits = view
                .snapshot()
                .column_page(&[1, 9, 3], &[1, 9, 3], 4096)
                .unwrap()
                .collect::<std::io::Result<Vec<_>>>()
                .unwrap();
            (view.read_seq, commits.len())
        };
        let ready = path.join("ready");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("engine::column_txn_tests::w3a_publication_boundaries_survive_process_kill")
            .env(PATH_ENV, &path)
            .env(MODE_ENV, mode)
            .env(marker, &ready)
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready.exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before {mode} marker"
            );
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("missing {mode} marker");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        if matches!(mode, "fragment" | "fragment-group") {
            let db = Database::builder()
                .create(path.join(crate::storage::DATABASE_FILE))
                .unwrap();
            let snapshot = db.begin_read().unwrap();
            let mut prefix = vec![1, 8];
            prefix.extend_from_slice(&[0; 16]);
            let pieces = snapshot
                .column_page(&prefix, &prefix, 16)
                .unwrap()
                .collect::<std::io::Result<Vec<_>>>()
                .unwrap();
            if mode == "fragment-group" {
                assert_eq!(pieces.len(), 8);
            } else {
                assert!(!pieces.is_empty());
            }
        }
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        if mode == "fragment-group" {
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM append_t").rows,
                vec![vec![Cell::Int(0)]]
            );
        }
        let value = if mode == "after" { 20 } else { 10 };
        for table in ["row_t", "col_t"] {
            assert_eq!(
                sql(&mut session, &format!("SELECT v FROM {table} WHERE id=1")).rows,
                vec![vec![Cell::Int(value)]]
            );
            assert_eq!(
                sql(
                    &mut session,
                    &format!("SELECT id FROM {table} WHERE v={value}")
                )
                .rows,
                vec![vec![Cell::Int(1)]]
            );
        }
        let view = Publisher::open(&engine.db).unwrap().read_view().unwrap();
        assert_eq!(view.read_seq, before_seq + u64::from(mode == "after"));
        let commits = view
            .snapshot()
            .column_page(&[1, 9, 3], &[1, 9, 3], 4096)
            .unwrap()
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(commits.len(), before_commits + usize::from(mode == "after"));
        let mut private_prefix = vec![1, 8];
        private_prefix.extend_from_slice(&[0; 16]);
        assert!(
            view.snapshot()
                .column_next_key(&private_prefix, &private_prefix)
                .unwrap()
                .is_none()
        );
        drop(view);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_index_budget_stops_before_later_invalid_row() {
    let path = std::env::temp_dir().join(format!(
        "mors-index-budget-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id BIGINT PRIMARY KEY, v INT, KEY idx(v))",
    );
    let tx = engine.db.begin_write().unwrap();
    let view = View::Write(&tx, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = view.key("default.t");
    let row = serde_json::to_vec(&vec![Cell::Int(1), Cell::Int(1)]).unwrap();
    let mut changes = vec![(format!("{table}/k01"), Some(row)); 100_001];
    changes.push((format!("{table}/k02"), Some(b"invalid".to_vec())));
    let error = match crate::indexes::prepare_column(
        &tx,
        &table,
        &schema,
        &Default::default(),
        &changes,
        &AtomicBool::new(false),
    ) {
        Err(error) => error,
        Ok(_) => panic!("expected budget error"),
    };
    assert_eq!(error.code, 1037, "{error:?}");
    drop(_access);
    drop(tx);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_parquet_publication_failure_rolls_back() {
    use parquet::{
        basic::{Repetition, Type as PhysicalType},
        data_type::Int64Type,
        file::writer::SerializedFileWriter,
        schema::types::Type,
    };
    let path = std::env::temp_dir().join(format!(
        "mors-parquet-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let schema = std::sync::Arc::new(
        Type::group_type_builder("schema")
            .with_fields(vec![std::sync::Arc::new(
                Type::primitive_type_builder("id", PhysicalType::INT64)
                    .with_repetition(Repetition::REQUIRED)
                    .build()
                    .unwrap(),
            )])
            .build()
            .unwrap(),
    );
    let mut writer = SerializedFileWriter::new(Vec::new(), schema, Default::default()).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let mut column = group.next_column().unwrap().unwrap();
    column
        .typed::<Int64Type>()
        .write_batch(&[1, 2, 3], None, None)
        .unwrap();
    column.close().unwrap();
    group.close().unwrap();
    let input = path.join("input.parquet");
    std::fs::write(&input, writer.into_inner().unwrap()).unwrap();
    let db = path.join("db");
    {
        let engine = Engine::open(&db).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id BIGINT PRIMARY KEY)");
        sql(&mut session, "BEGIN");
        sql(
            &mut session,
            &format!(
                "LOAD DATA INFILE {{'format'='parquet','filepath'='{}'}} INTO TABLE t PARALLEL 'TRUE'",
                input.display()
            ),
        );
        FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
        assert!(!session.execute("COMMIT", &[], false).unwrap_err().fatal);
        assert_eq!(
            sql(&mut session, "SELECT count(*) FROM t").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    let engine = Engine::open(&db).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn create_column_test_user(engine: &std::sync::Arc<Engine>) {
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r20_creator",
        "CREATE USER r20_user IDENTIFIED BY 'synthetic' DEFAULT ROLE r20_creator",
        "GRANT CREATE TABLE ON DATABASE * TO r20_creator",
    ] {
        sql(&mut admin, statement);
    }
}

fn column_test_user(engine: &std::sync::Arc<Engine>) -> Session {
    let identity = engine
        .internal_account_user("sys", "r20_user", None)
        .unwrap()
        .unwrap()
        .session;
    engine.session_for_user(identity).unwrap()
}

fn column_test_creator_exists(engine: &Engine, name: &str) -> bool {
    let tx = engine.db.begin_read().unwrap();
    let owners = tx.open_table(crate::ownership::OWNERS).unwrap();
    crate::ownership::creators(&owners, 0, &AtomicBool::new(false))
        .unwrap()
        .contains_key(&(0, format!("default.{name}")))
}

#[test]
fn column_sql_transaction_create_first_table() {
    let path = std::env::temp_dir().join(format!(
        "mors-r20-create-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "INSERT INTO t VALUES (1,10),(2,20)");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        reader
            .execute("SELECT * FROM t", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_drop_private_spilled_rows() {
    let path = r17b_test_path("drop-private");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE keep(id INT PRIMARY KEY)");
        let watermark = || {
            ReadView::from_snapshot(engine.db.begin_read().unwrap())
                .unwrap()
                .read_seq
        };
        let before = watermark();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "CREATE TABLE gone(id INT PRIMARY KEY, v INT UNIQUE)",
            );
            sql(
                &mut writer,
                "INSERT INTO gone VALUES(1,1),(2,2),(3,3),(4,4)",
            );
            sql(&mut writer, "UPDATE gone SET v=7 WHERE id=1");
            let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
                panic!("missing SQL writer")
            };
            assert!(tx.sql_private_fragment_count_for_test() > 0);
            sql(&mut writer, "DROP TABLE gone");
            assert_eq!(
                writer
                    .execute("SELECT * FROM gone", &[], false)
                    .unwrap_err()
                    .code,
                1146
            );
            sql(&mut writer, finish);
            assert_eq!(watermark(), before);
            assert_eq!(
                reader
                    .execute("SELECT * FROM gone", &[], false)
                    .unwrap_err()
                    .code,
                1146
            );
        }
        sql(&mut writer, "BEGIN");
        sql(
            &mut writer,
            "CREATE TABLE t(id INT PRIMARY KEY, v INT UNIQUE)",
        );
        sql(&mut writer, "INSERT INTO t VALUES(1,1),(2,2),(3,3),(4,4)");
        sql(&mut writer, "INSERT INTO keep VALUES(5)");
        sql(&mut writer, "DROP TABLE IF EXISTS t");
        sql(
            &mut writer,
            "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(8) UNIQUE)",
        );
        sql(&mut writer, "INSERT INTO t VALUES(1,'new')");
        assert_eq!(
            reader
                .execute("SELECT * FROM t", &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert!(sql(&mut reader, "SELECT * FROM keep").rows.is_empty());
        sql(&mut writer, "COMMIT");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM keep").rows,
            vec![vec![Cell::Int(5)]]
        );
        assert_eq!(
            sql(&mut reader, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Text("new".into())]]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(
            reader
                .execute("SELECT * FROM gone", &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(
            sql(&mut reader, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Text("new".into())]]
        );
        assert_eq!(
            reader
                .execute("INSERT INTO t VALUES(9,'new')", &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_add_column_and_publish() {
    let path = std::env::temp_dir().join(format!("mors-private-add-{}", std::process::id()));
    let read = "SELECT id, tag, n FROM t WHERE tag='x'";
    let expected = vec![vec![Cell::Int(2), Cell::Text("x".into()), Cell::Int(7)]];
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(&mut writer, "CREATE TABLE other(id INT)");
            sql(&mut writer, "INSERT INTO other VALUES(1)");
            sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut writer, "ALTER TABLE t ADD COLUMN tag VARCHAR(20)");
            sql(&mut writer, "CREATE UNIQUE INDEX ix ON t(tag)");
            sql(&mut writer, "ALTER TABLE t ADD COLUMN n INT DEFAULT 7");
            let duplicate = writer
                .execute("ALTER TABLE t ADD COLUMN TAG INT", &[], false)
                .unwrap_err();
            assert_eq!((duplicate.code, duplicate.state), (1060, "HY000"));
            sql(&mut writer, "INSERT INTO t(id,tag) VALUES(2,'x')");
            assert_eq!(sql(&mut writer, read).rows, expected);
            assert_eq!(reader.execute(read, &[], false).unwrap_err().code, 1146);
            assert_eq!(
                writer
                    .execute("INSERT INTO t(id,tag) VALUES(3,'x')", &[], false)
                    .unwrap_err()
                    .code,
                1062
            );
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert_eq!(reader.execute(read, &[], false).unwrap_err().code, 1146);
            }
        }
        assert_eq!(sql(&mut reader, read).rows, expected);
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(sql(&mut reader, read).rows, expected);
        assert_eq!(
            sql(&mut reader, "SELECT * FROM other").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_duplicate_column_preserves_writes() {
    let path =
        std::env::temp_dir().join(format!("mors-txn-duplicate-column-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    create_column_test_user(&engine);
    let mut other = column_test_user(&engine);
    sql(&mut other, "BEGIN");
    let denied = other
        .execute("ALTER TABLE t ADD COLUMN v INT", &[], false)
        .unwrap_err();
    assert_eq!(denied.code, 20101);
    assert_eq!(denied.state, "HY000");
    sql(&mut other, "ROLLBACK");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(1,2)");
    let error = writer
        .execute("ALTER TABLE t ADD COLUMN V INT", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1060);
    assert_eq!(error.state, "HY000");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut writer, "INSERT INTO t VALUES(2,3)");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(other);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn independent_database_and_composite_writes_outlive_outer_rollback() {
    let path = std::env::temp_dir().join(format!("mors-independent-write-{}", std::process::id()));
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut outer = engine.session();
        let mut inner = engine.session();
        sql(&mut inner, "SET lock_wait_timeout=1");
        sql(
            &mut outer,
            "CREATE TABLE models(id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(64) UNIQUE, changed TIMESTAMP DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)",
        );
        sql(
            &mut outer,
            "CREATE TABLE owners(w VARCHAR(32), r VARCHAR(32), v INT, PRIMARY KEY(w,r), INDEX ix(v))",
        );
        sql(&mut outer, "BEGIN");
        sql(&mut outer, "INSERT INTO models(name) VALUES('m')");
        sql(&mut outer, "UPDATE models SET name='n' WHERE id=1");
        sql(&mut inner, "CREATE DATABASE framedb");
        sql(&mut inner, "INSERT INTO owners VALUES('w','r',1)");
        assert_eq!(
            inner
                .execute("INSERT INTO models(name) VALUES('n')", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut outer, "ROLLBACK");
        sql(&mut outer, "INSERT INTO models(name) VALUES('n')");
        sql(&mut outer, "BEGIN");
        sql(&mut outer, "INSERT INTO owners VALUES('w','second',2)");
        assert_eq!(
            inner
                .execute("INSERT INTO owners VALUES('w','second',2)", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut outer, "COMMIT");
        assert_eq!(
            inner
                .execute("INSERT INTO owners VALUES('w','second',2)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM owners").rows,
            vec![vec![Cell::Int(2)]]
        );
        sql(&mut s, "USE framedb");
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn catalog_locking_read_tracks_only_the_existing_database() {
    let path = std::env::temp_dir().join(format!("mors-catalog-lock-{}", std::process::id()));
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut model = engine.session();
        let mut reader = engine.session();
        let mut peer = engine.session();
        for session in [&mut model, &mut reader, &mut peer] {
            sql(session, "SET lock_wait_timeout=1");
        }
        let lookup = |name: &str| {
            format!(
                "SELECT dat_id FROM mo_catalog.mo_database WHERE account_id=current_account_id() AND datname='{name}' FOR UPDATE"
            )
        };
        sql(
            &mut model,
            "CREATE TABLE models(id BIGINT AUTO_INCREMENT PRIMARY KEY, k VARCHAR(20) UNIQUE)",
        );
        sql(&mut model, "SET enable_remap_hint=1");
        sql(&mut model, "BEGIN");
        sql(&mut model, "INSERT INTO models(k) VALUES('hold')");
        sql(&mut reader, "CREATE DATABASE catalog_a");
        sql(&mut reader, "SET enable_remap_hint=1");
        sql(&mut reader, "BEGIN");
        let first = sql(&mut reader, &lookup("catalog_a")).rows;
        assert_eq!(first.len(), 1);
        sql(&mut peer, "CREATE DATABASE catalog_b");
        let second = sql(&mut peer, &lookup("catalog_b")).rows;
        assert_eq!(second.len(), 1);
        assert_ne!(first, second);
        assert_eq!(
            peer.execute(&lookup("catalog_a"), &[], false)
                .unwrap_err()
                .code,
            1205
        );
        assert!(sql(&mut reader, &lookup("catalog_c")).rows.is_empty());
        sql(&mut peer, "CREATE DATABASE catalog_c");
        assert_eq!(sql(&mut reader, &lookup("catalog_c")).rows.len(), 1);
        sql(&mut model, "ROLLBACK");
        assert_eq!(
            peer.execute("DROP DATABASE catalog_a", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut reader, "COMMIT");
        sql(&mut peer, "DROP DATABASE catalog_a");
        sql(&mut peer, "CREATE DATABASE catalog_a");
        let recreated = sql(&mut reader, &lookup("catalog_a")).rows;
        assert_eq!(recreated.len(), 1);
        assert_ne!(first, recreated);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn upsert_locks_both_branches_without_blocking_another_table() {
    let path = std::env::temp_dir().join(format!("mors-upsert-lock-{}", std::process::id()));
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut owner = engine.session();
        let mut peer = engine.session();
        for session in [&mut owner, &mut peer] {
            sql(session, "SET lock_wait_timeout=1");
        }
        sql(&mut owner, "CREATE TABLE unrelated(id BIGINT PRIMARY KEY)");
        sql(
            &mut owner,
            "CREATE TABLE mapping(id BIGINT PRIMARY KEY AUTO_INCREMENT, k VARCHAR(32) UNIQUE, v BIGINT)",
        );
        sql(&mut owner, "INSERT INTO mapping(k,v) VALUES('a',1)");
        sql(&mut owner, "BEGIN");
        sql(&mut owner, "INSERT INTO unrelated VALUES(7)");
        sql(&mut peer, "BEGIN");
        let statement =
            "INSERT INTO mapping(k,v) VALUES('a',2) ON DUPLICATE KEY UPDATE v=VALUES(v)";
        sql(&mut peer, statement);
        sql(
            &mut peer,
            "INSERT INTO mapping(k,v) VALUES('b',3) ON DUPLICATE KEY UPDATE v=VALUES(v)",
        );
        sql(
            &mut peer,
            "INSERT INTO mapping(k,v) VALUES('b',4) ON DUPLICATE KEY UPDATE v=VALUES(v)",
        );
        assert_eq!(
            sql(&mut peer, "SELECT v FROM mapping ORDER BY k").rows,
            vec![vec![Cell::Int(2)], vec![Cell::Int(4)]]
        );
        assert_eq!(owner.execute(statement, &[], false).unwrap_err().code, 1205);
        sql(&mut peer, "ROLLBACK");
        assert_eq!(
            sql(&mut owner, "SELECT v FROM mapping").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut owner, statement);
        sql(&mut owner, "COMMIT");
        assert_eq!(
            sql(&mut peer, "SELECT v FROM mapping").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn missing_drop_keeps_rc_workspace_and_rr_snapshot() {
    let path = r17b_test_path("missing-drop-admission");
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, true)
                .unwrap();
        let mut a = engine.session();
        let mut b = engine.session();
        sql(&mut a, "CREATE TABLE guard_row(id INT PRIMARY KEY)");
        sql(&mut a, "INSERT INTO guard_row VALUES(1)");
        sql(&mut a, "CREATE TABLE private_rows(id INT PRIMARY KEY)");
        sql(&mut a, "BEGIN");
        sql(&mut a, "SELECT id FROM guard_row WHERE id=1 FOR UPDATE");
        sql(&mut b, "SET lock_wait_timeout=1");
        sql(&mut b, "BEGIN");
        sql(&mut b, "INSERT INTO private_rows VALUES(1)");
        let before = engine.write_epoch.load(Ordering::Acquire);
        let drop = "DROP TABLE IF EXISTS missing_table";
        assert!(sql(&mut b, drop).in_transaction);
        assert_eq!(engine.write_epoch.load(Ordering::Acquire), before);
        assert!(matches!(b.transaction, Some(Transaction::Staged(_))));
        assert!(b.permit.is_none());
        assert_eq!(sql(&mut b, "SELECT id FROM private_rows").rows.len(), 1);
        assert!(sql(&mut a, "SELECT id FROM private_rows").rows.is_empty());
        b.cancel.store(true, Ordering::Release);
        let error = b.execute(drop, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1317, "70100"));
        b.cancel.store(false, Ordering::Release);
        sql(&mut b, "ROLLBACK");
        sql(
            &mut b,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        );
        sql(&mut b, "BEGIN");
        assert_eq!(b.execute(drop, &[], false).unwrap_err().code, 1205);
        assert!(matches!(b.transaction, Some(Transaction::Staged(_))));
        sql(&mut a, "ROLLBACK");
        sql(&mut a, "CREATE TABLE missing_table(id INT PRIMARY KEY)");
        assert_eq!(b.execute(drop, &[], false).unwrap_err().code, 1235);
        sql(&mut b, "ROLLBACK");
        assert_eq!(
            sql(&mut a, "SHOW TABLES LIKE 'missing_table'").rows.len(),
            1
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn existing_create_noop_preserves_catalog_admission_boundaries() {
    let path = r17b_test_path("existing-create-admission");
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, true)
                .unwrap();
        let mut a = engine.session();
        let mut b = engine.session();
        for statement in [
            "CREATE TABLE guard_row(id INT PRIMARY KEY)",
            "INSERT INTO guard_row VALUES(1)",
            "CREATE TABLE live_row(id INT PRIMARY KEY)",
            "INSERT INTO live_row VALUES(10)",
            "CREATE VIEW live_view AS SELECT id FROM live_row",
        ] {
            sql(&mut a, statement);
        }
        sql(&mut b, "SET lock_wait_timeout=1");
        sql(
            &mut b,
            "CREATE TEMPORARY TABLE live_row(id INT PRIMARY KEY)",
        );
        sql(&mut a, "BEGIN");
        sql(&mut a, "SELECT id FROM guard_row WHERE id=1 FOR UPDATE");
        let existing = "CREATE TABLE IF NOT EXISTS live_row(id INT PRIMARY KEY)";
        for statement in [
            existing,
            "CREATE TABLE IF NOT EXISTS live_view(id INT PRIMARY KEY)",
            "CREATE TABLE IF NOT EXISTS guard_row LIKE live_row",
            "CREATE TABLE IF NOT EXISTS guard_row AS SELECT id FROM live_row",
        ] {
            assert_eq!(b.execute(statement, &[], false).unwrap_err().code, 1205);
        }
        drop(b);
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=1");
        sql(&mut b, "BEGIN");
        let before = engine.write_epoch.load(Ordering::Acquire);
        assert!(sql(&mut b, existing).in_transaction);
        assert!(matches!(b.transaction, Some(Transaction::Staged(_))));
        assert!(b.permit.is_none());
        assert_eq!(engine.write_epoch.load(Ordering::Acquire), before);
        sql(&mut b, "SAVEPOINT s");
        assert_eq!(b.execute(existing, &[], false).unwrap_err().code, 1235);
        sql(&mut b, "ROLLBACK");
        b.cancel.store(true, Ordering::Release);
        assert_eq!(b.execute(existing, &[], false).unwrap_err().code, 1317);
        b.cancel.store(false, Ordering::Release);

        sql(
            &mut b,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        );
        sql(&mut b, "BEGIN");
        assert_eq!(b.execute(existing, &[], false).unwrap_err().code, 1205);
        sql(&mut a, "ROLLBACK");
        sql(&mut a, "DROP TABLE live_row");
        assert_eq!(b.execute(existing, &[], false).unwrap_err().code, 1235);
        sql(&mut b, "ROLLBACK");
        sql(
            &mut b,
            "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
        );
        sql(&mut b, existing);
        assert!(sql(&mut a, "SELECT id FROM live_row").rows.is_empty());
        assert_eq!(
            b.execute(
                "CREATE TABLE IF NOT EXISTS unknown_db.t(id INT)",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1049
        );
        assert_eq!(
            b.execute(
                "CREATE TABLE IF NOT EXISTS mo_catalog.mo_user(id INT)",
                &[],
                false
            )
            .unwrap_err()
            .code,
            20101
        );
        assert_eq!(
            b.execute(
                "CREATE TABLE IF NOT EXISTS live_row(id INT CHECK(id>0))",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1235
        );
        let consumer = engine
            .create_internal_account("consumer", "owner", [4; 20])
            .unwrap();
        sql(&mut a, "CREATE DATABASE owned_data");
        sql(
            &mut a,
            "CREATE TABLE owned_data.published(id INT PRIMARY KEY)",
        );
        sql(
            &mut a,
            "CREATE PUBLICATION shared_data DATABASE owned_data ACCOUNT consumer",
        );
        let mut reader = engine.session_for_tenant(consumer).unwrap();
        sql(
            &mut reader,
            "CREATE DATABASE subscribed FROM sys PUBLICATION shared_data",
        );
        let error = reader
            .execute(
                "CREATE TABLE IF NOT EXISTS subscribed.published(id INT)",
                &[],
                false,
            )
            .unwrap_err();
        assert!(error.message.contains("subscription"), "{error:?}");
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn autocommit_upsert_obeys_unique_range_and_conservative_targets() {
    let path = r17b_test_path("auto-upsert-range");
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, true)
                .unwrap();
        let mut a = engine.session();
        let mut b = engine.session();
        sql(
            &mut a,
            "CREATE TABLE independent(id INT PRIMARY KEY, v INT)",
        );
        sql(&mut a, "INSERT INTO independent VALUES(1,100)");
        sql(
            &mut a,
            "CREATE TABLE parent_row(id INT PRIMARY KEY, u INT UNIQUE, v INT)",
        );
        sql(&mut a, "INSERT INTO parent_row VALUES(1,10,7)");
        sql(&mut b, "SET lock_wait_timeout=1");
        let statement = "INSERT INTO parent_row VALUES(2,10,8) ON DUPLICATE KEY UPDATE v=VALUES(v)";
        let command = crate::sql::compile(statement, &[], false).unwrap();
        let candidate = row_lock_sql::candidate(&b, &command).unwrap().unwrap();
        let ranges = candidate.filtered_rows.unwrap();
        assert_eq!(ranges.len(), 2);
        // Isolate the unique-index namespace from primary-row conflicts.
        let index = a
            .acquire_logical_lock(ranges[1].clone(), Duration::from_secs(1))
            .unwrap();
        let independent =
            "INSERT INTO independent VALUES(1,200) ON DUPLICATE KEY UPDATE v=VALUES(v)";
        assert_eq!(sql(&mut b, independent).affected, 1);
        assert_eq!(b.execute(statement, &[], false).unwrap_err().code, 1205);
        drop(index);
        assert_eq!(sql(&mut b, statement).affected, 1);
        assert_eq!(
            sql(&mut a, "SELECT v FROM parent_row").rows,
            vec![vec![Cell::Int(8)]]
        );

        sql(&mut a, "BEGIN");
        sql(&mut a, "SELECT id FROM independent WHERE id=1 FOR UPDATE");
        let cross_table = "INSERT INTO parent_row VALUES(1,10,9) ON DUPLICATE KEY UPDATE v=(SELECT v FROM independent WHERE id=1)";
        assert_eq!(b.execute(cross_table, &[], false).unwrap_err().code, 1205);
        sql(&mut a, "ROLLBACK");
        sql(
            &mut a,
            "CREATE TABLE child_row(id INT PRIMARY KEY, p INT, FOREIGN KEY(p) REFERENCES parent_row(id))",
        );
        sql(&mut a, "BEGIN");
        sql(&mut a, "SELECT id FROM independent WHERE id=1 FOR UPDATE");
        assert_eq!(b.execute(statement, &[], false).unwrap_err().code, 1205);
        sql(&mut a, "ROLLBACK");
        assert_eq!(sql(&mut b, statement).affected, 1);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn secondary_text_locking_read_protects_all_matches_and_releases_on_rollback() {
    let path = std::env::temp_dir().join(format!("mors-text-lookup-{}", std::process::id()));
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut reader = engine.session();
        let mut writer = engine.session();
        for session in [&mut reader, &mut writer] {
            sql(session, "SET lock_wait_timeout=1");
        }
        sql(
            &mut reader,
            "CREATE TABLE entries(id BIGINT PRIMARY KEY, label VARCHAR(64), INDEX ix(label))",
        );
        sql(
            &mut reader,
            "INSERT INTO entries VALUES(1,'match'),(2,'other'),(3,'match')",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "UPDATE entries SET label='outside' WHERE id=2");
        sql(&mut reader, "BEGIN");
        let empty = "SELECT id FROM entries WHERE label='absent' ORDER BY id FOR UPDATE";
        assert!(sql(&mut reader, empty).rows.is_empty());
        let query = "SELECT id FROM entries WHERE 'match'=label ORDER BY id FOR UPDATE";
        assert_eq!(
            sql(&mut reader, query).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        sql(&mut writer, "ROLLBACK");
        for id in [1, 3] {
            let point = format!("SELECT id FROM entries WHERE id={id} FOR UPDATE");
            assert_eq!(writer.execute(&point, &[], false).unwrap_err().code, 1205);
        }
        sql(&mut reader, "ROLLBACK");
        assert_eq!(sql(&mut writer, query).rows.len(), 2);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn string_key_table_locks_allow_independent_writes() {
    let path = std::env::temp_dir().join(format!("mors-text-table-lock-{}", std::process::id()));
    {
        let engine =
            Engine::open_configured(&path, TransactionIsolation::ReadCommitted, false, false)
                .unwrap();
        let mut first = engine.session();
        let mut second = engine.session();
        for s in [&mut first, &mut second] {
            sql(s, "SET lock_wait_timeout=1");
        }
        sql(
            &mut first,
            "CREATE TABLE item(id VARCHAR(32) PRIMARY KEY, v INT UNIQUE)",
        );
        sql(
            &mut first,
            "CREATE TABLE audit(id VARCHAR(32) PRIMARY KEY, v INT, INDEX idx(v))",
        );
        sql(
            &mut first,
            "CREATE TABLE roles(id BIGINT PRIMARY KEY, v INT)",
        );
        sql(&mut first, "INSERT INTO roles VALUES(1,42)");
        sql(&mut first, "INSERT INTO item VALUES('first',1)");
        sql(&mut first, "BEGIN");
        sql(
            &mut first,
            "SELECT id FROM item WHERE id='first' FOR UPDATE",
        );
        sql(&mut second, "BEGIN");
        assert_eq!(
            sql(&mut second, "SELECT v FROM roles WHERE id='1' FOR UPDATE").rows,
            vec![vec![Cell::Int(42)]]
        );
        let mut contender = engine.session();
        sql(&mut contender, "SET lock_wait_timeout=1");
        assert_eq!(
            contender
                .execute("UPDATE roles SET v=43 WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut second, "ROLLBACK");
        sql(&mut first, "UPDATE item SET v=2 WHERE id='first'");
        sql(&mut second, "INSERT INTO audit VALUES('a',1),('b',1)");
        assert_eq!(
            second
                .execute("UPDATE item SET v=3 WHERE id='first'", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        assert_eq!(
            second
                .execute("DROP TABLE item", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut first, "ROLLBACK");
        assert_eq!(
            sql(&mut second, "SELECT v FROM item WHERE id='first'").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            sql(&mut second, "SELECT COUNT(*) FROM audit").rows,
            vec![vec![Cell::Int(2)]]
        );
        sql(&mut second, "UPDATE item SET v=3 WHERE id='first'");
        assert!(
            second
                .execute("INSERT INTO item VALUES('another',3)", &[], false)
                .is_err()
        );
        sql(&mut first, "BEGIN");
        sql(&mut first, "INSERT INTO item VALUES('other',4)");
        sql(&mut second, "INSERT INTO audit VALUES('c',4)");
        sql(&mut first, "COMMIT");
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(
            sql(&mut reader, "SELECT v FROM item ORDER BY v").rows,
            vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
        );
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM audit").rows,
            vec![vec![Cell::Int(3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_regular_indexes_and_publish() {
    let path = std::env::temp_dir().join(format!("mors-private-index-{}", std::process::id()));
    let indexes = "SELECT COUNT(*) FROM information_schema.statistics WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME='t' AND INDEX_NAME='ix' AND COLUMN_NAME='v'";
    let lookup = "SELECT id FROM t WHERE v=10 ORDER BY id";
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut writer, "INSERT INTO t VALUES(1,10)");
            sql(&mut writer, "CREATE UNIQUE INDEX ix ON t(v)");
            assert_eq!(
                writer
                    .execute("INSERT INTO t VALUES(2,10)", &[], false)
                    .unwrap_err()
                    .code,
                1062
            );
            sql(&mut writer, "DROP INDEX ix ON t");
            assert_eq!(sql(&mut writer, indexes).rows, vec![vec![Cell::Int(0)]]);
            sql(&mut writer, "INSERT INTO t VALUES(2,10)");
            assert_eq!(
                writer
                    .execute("CREATE UNIQUE INDEX ix ON t(v)", &[], false)
                    .unwrap_err()
                    .code,
                1062
            );
            assert_eq!(sql(&mut writer, indexes).rows, vec![vec![Cell::Int(0)]]);
            sql(&mut writer, "CREATE INDEX ix ON t(v)");
            assert_eq!(sql(&mut writer, indexes).rows, vec![vec![Cell::Int(1)]]);
            assert_eq!(
                sql(&mut writer, lookup).rows,
                vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
            );
            assert_eq!(sql(&mut reader, indexes).rows, vec![vec![Cell::Int(0)]]);
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert_eq!(sql(&mut reader, indexes).rows, vec![vec![Cell::Int(0)]]);
                assert_eq!(reader.execute(lookup, &[], false).unwrap_err().code, 1146);
            }
        }
        assert_eq!(sql(&mut reader, indexes).rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(
            sql(&mut reader, lookup).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
    }
    let engine = Engine::open(&path).unwrap();
    let mut reader = engine.session();
    assert_eq!(sql(&mut reader, indexes).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(&mut reader, lookup).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    drop((reader, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_vector_index_and_publish() {
    let path = std::env::temp_dir().join(format!("mors-private-ivfflat-{}", std::process::id()));
    let index_count = "SELECT COUNT(*) FROM information_schema.statistics WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME='vecs' AND COLUMN_NAME='v' AND LOWER(INDEX_TYPE)='ivfflat'";
    let ids = "SELECT id FROM vecs WHERE v IS NOT NULL ORDER BY cosine_similarity(v,'[1,0]') DESC LIMIT 2";
    let expected = vec![vec![Cell::Text("a".into())], vec![Cell::Text("b".into())]];
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "CREATE TABLE vecs(id VARCHAR(128) PRIMARY KEY, v VECF64(2), body TEXT, FULLTEXT KEY ft(body))",
            );
            sql(&mut writer, "INSERT INTO vecs VALUES('a','[1,0]','alpha')");
            assert_eq!(sql(&mut writer, index_count).rows, vec![vec![Cell::Int(0)]]);
            sql(
                &mut writer,
                "CREATE INDEX vi USING ivfflat ON vecs(v) LISTS=256 OP_TYPE 'vector_cosine_ops'",
            );
            assert_eq!(sql(&mut writer, index_count).rows, vec![vec![Cell::Int(3)]]);
            assert_eq!(
                writer
                    .execute("CREATE INDEX vi USING ivfflat ON vecs(v)", &[], false)
                    .unwrap_err()
                    .code,
                1061
            );
            sql(&mut writer, "INSERT INTO vecs VALUES('b','[0,1]','beta')");
            assert_eq!(sql(&mut writer, ids).rows, expected);
            assert_eq!(sql(&mut reader, index_count).rows, vec![vec![Cell::Int(0)]]);
            assert_eq!(reader.execute(ids, &[], false).unwrap_err().code, 1146);
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert_eq!(sql(&mut reader, index_count).rows, vec![vec![Cell::Int(0)]]);
                assert_eq!(reader.execute(ids, &[], false).unwrap_err().code, 1146);
            }
        }
        assert_eq!(sql(&mut reader, index_count).rows, vec![vec![Cell::Int(3)]]);
        assert_eq!(sql(&mut reader, ids).rows, expected);
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(sql(&mut reader, index_count).rows, vec![vec![Cell::Int(3)]]);
        assert_eq!(sql(&mut reader, ids).rows, expected);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_isolation_and_failures() {
    let path = std::env::temp_dir().join(format!("mors-r20-create-cases-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut old = engine.session();
    let mut fresh = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE existing(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut old, "BEGIN");
    sql(&mut old, "SELECT * FROM existing");
    sql(&mut writer, "SET autocommit=0");
    sql(&mut writer, "INSERT INTO existing VALUES(1,10)");
    assert_eq!(
        writer
            .execute(
                "CREATE TABLE existing(id INT PRIMARY KEY, v INT)",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1050
    );
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    assert!(sql(&mut writer, "SELECT id FROM t").rows.is_empty());
    sql(&mut writer, "INSERT INTO t VALUES(1,10),(2,20)");
    assert_eq!(
        writer
            .execute("INSERT INTO t VALUES(3,30),(1,99)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut writer, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut writer, "SELECT id,v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    assert_eq!(
        fresh
            .execute("SELECT * FROM t", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        old.execute("SELECT * FROM t", &[], false).unwrap_err().code,
        1146
    );
    assert_eq!(
        sql(&mut fresh, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut fresh, "SELECT v FROM existing").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut old, "ROLLBACK");
    sql(&mut writer, "CREATE TABLE rolled(id INT PRIMARY KEY)");
    sql(&mut writer, "ROLLBACK");
    sql(&mut writer, "CREATE TABLE rolled(id INT PRIMARY KEY)");
    sql(&mut writer, "SAVEPOINT s");
    sql(&mut writer, "INSERT INTO rolled VALUES(1)");
    assert!(
        writer
            .execute("CREATE TABLE denied(id INT PRIMARY KEY)", &[], false)
            .is_err()
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT s");
    sql(&mut writer, "COMMIT");
    assert!(sql(&mut fresh, "SELECT * FROM rolled").rows.is_empty());
    sql(&mut writer, "SET autocommit=1");
    sql(&mut writer, "BEGIN");
    assert!(
        writer
            .execute(
                "CREATE TABLE fk(id INT PRIMARY KEY, parent INT, FOREIGN KEY(parent) REFERENCES existing(id) ON DELETE CASCADE)",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut writer, "CREATE TABLE copied LIKE existing");
    assert_eq!(
        sql(&mut writer, "SELECT id, v FROM copied").rows,
        Vec::<crate::types::Row>::new()
    );
    sql(
        &mut writer,
        "CREATE TABLE selected AS SELECT * FROM existing",
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM selected").rows,
        sql(&mut writer, "SELECT COUNT(*) FROM existing").rows
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        writer
            .execute("SELECT * FROM selected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert_eq!(
        writer
            .execute("SELECT * FROM copied", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut writer, "START TRANSACTION READ ONLY");
    sql(&mut writer, "CREATE TABLE readonly_t(id INT PRIMARY KEY)");
    sql(&mut writer, "ROLLBACK");
    sql(&mut writer, "CREATE TABLE readonly_t(id INT PRIMARY KEY)");
    drop(writer);
    drop(old);
    drop(fresh);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_indexed_table_visibility() {
    fn check_indexes(session: &mut Session) {
        let rows = sql(session, "SHOW INDEX FROM t").rows;
        assert_eq!(rows.len(), 3);
        for (name, seq, column) in [("PRIMARY", 1, "k"), ("ab", 1, "a"), ("ab", 2, "b")] {
            assert!(
                rows.iter().any(|row| {
                    row[2] == Cell::Text(name.into())
                        && row[3] == Cell::Int(seq)
                        && row[4] == Cell::Text(column.into())
                }),
                "missing {name} part {seq} on {column}: {rows:?}"
            );
        }
    }

    let path = std::env::temp_dir().join(format!("mors-txn-create-indexed-{}", std::process::id()));
    let lookup = "SELECT k FROM t WHERE a='one' AND b='two'";
    let expected = vec![vec![Cell::Text("key".into())]];
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(
            &mut writer,
            "CREATE TABLE versions(a INT,b VARCHAR(20),PRIMARY KEY(a,b))",
        );
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "CREATE TABLE IF NOT EXISTS versions(a INT,b VARCHAR(20),PRIMARY KEY(a,b))",
            );
            sql(
                &mut writer,
                "CREATE TABLE t(k VARCHAR(64) PRIMARY KEY,a VARCHAR(64),b VARCHAR(64),INDEX ab(a,b))",
            );
            sql(&mut writer, "INSERT INTO t VALUES('key','one','two')");
            assert_eq!(
                writer
                    .execute("INSERT INTO t VALUES('key','bad','bad')", &[], false)
                    .unwrap_err()
                    .code,
                1062
            );
            assert_eq!(sql(&mut writer, lookup).rows, expected);
            check_indexes(&mut writer);
            assert_eq!(reader.execute(lookup, &[], false).unwrap_err().code, 1146);
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert_eq!(reader.execute(lookup, &[], false).unwrap_err().code, 1146);
            }
        }
        assert_eq!(sql(&mut reader, lookup).rows, expected);
        check_indexes(&mut reader);
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(sql(&mut reader, lookup).rows, expected);
        check_indexes(&mut reader);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_unique_and_hidden_keys() {
    let path = std::env::temp_dir().join(format!("mors-private-unique-{}", std::process::id()));
    let lookup = "SELECT id FROM labels WHERE scope='w' AND label='x'";
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "CREATE TABLE labels(id BIGINT PRIMARY KEY AUTO_INCREMENT, scope VARCHAR(20), label VARCHAR(20), UNIQUE KEY uk(scope,label))",
            );
            sql(&mut writer, "CREATE TABLE events(v INT, KEY ix(v))");
            sql(&mut writer, "INSERT INTO events VALUES(3),(3)");
            sql(
                &mut writer,
                "INSERT INTO labels(scope,label) VALUES('w','x')",
            );
            let error = writer
                .execute(
                    "INSERT INTO labels(id,scope,label) VALUES (20,'w','y'),(30,'w','x')",
                    &[],
                    false,
                )
                .unwrap_err();
            assert_eq!(error.code, 1062);
            crate::exec_guard::reset_stats();
            assert_eq!(sql(&mut writer, lookup).rows, vec![vec![Cell::Int(1)]]);
            assert!(crate::exec_guard::snapshot_stats().secondary_index_lookups > 0);
            assert_eq!(
                sql(&mut writer, "SELECT count(*) FROM labels").rows,
                vec![vec![Cell::Int(1)]]
            );
            assert_eq!(
                sql(&mut writer, "SELECT count(*) FROM events WHERE v=3").rows,
                vec![vec![Cell::Int(2)]]
            );
            assert_eq!(reader.execute(lookup, &[], false).unwrap_err().code, 1146);
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert_eq!(reader.execute(lookup, &[], false).unwrap_err().code, 1146);
            }
        }
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(sql(&mut reader, lookup).rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(
            sql(&mut reader, "SELECT count(*) FROM events WHERE v=3").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_fulltext_visibility() {
    let path = std::env::temp_dir().join(format!("mors-private-fulltext-{}", std::process::id()));
    let query =
        "SELECT id FROM articles WHERE MATCH(body) AGAINST ('quartz' IN BOOLEAN MODE) ORDER BY id";
    let a = vec![Cell::Text("a".into())];
    let b = vec![Cell::Text("b".into())];
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "CREATE TABLE articles(id VARCHAR(32) PRIMARY KEY, body TEXT, FULLTEXT KEY ft(body))",
            );
            sql(
                &mut writer,
                "INSERT INTO articles VALUES ('a','quartz mineral'),('b','wet clay'),('c','flint')",
            );
            assert_eq!(sql(&mut writer, query).rows, vec![a.clone()]);
            sql(
                &mut writer,
                "UPDATE articles SET body='green quartz' WHERE id='b'",
            );
            assert_eq!(sql(&mut writer, query).rows, vec![a.clone(), b.clone()]);
            assert_eq!(reader.execute(query, &[], false).unwrap_err().code, 1146);
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert!(
                    sql(&mut reader, "SHOW TABLES LIKE 'articles'")
                        .rows
                        .is_empty()
                );
            } else {
                assert_eq!(sql(&mut reader, query).rows, vec![a.clone(), b.clone()]);
            }
        }
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(sql(&mut engine.session(), query).rows, vec![a, b]);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_ngram_reads_chinese_terms() {
    let path = std::env::temp_dir().join(format!("mors-private-ngram-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let query =
        "SELECT id FROM pages WHERE MATCH(body) AGAINST('北京大学' IN BOOLEAN MODE) ORDER BY id";
    let first = vec![Cell::Int(1)];
    let both = vec![first.clone(), vec![Cell::Int(2)]];
    for finish in ["ROLLBACK", "COMMIT"] {
        sql(&mut writer, "BEGIN");
        sql(
            &mut writer,
            "CREATE TABLE pages(id INT PRIMARY KEY, body TEXT, FULLTEXT(body) WITH PARSER ngram)",
        );
        sql(
            &mut writer,
            "INSERT INTO pages VALUES(1,'北京大学 quartz'),(2,'上海大学 clay')",
        );
        assert_eq!(sql(&mut writer, query).rows, vec![first.clone()]);
        sql(
            &mut writer,
            "UPDATE pages SET body='北京大学 quartz' WHERE id=2",
        );
        assert_eq!(sql(&mut writer, query).rows, both);
        assert!(sql(&mut reader, "SHOW TABLES LIKE 'pages'").rows.is_empty());
        sql(&mut writer, finish);
    }
    assert_eq!(sql(&mut reader, query).rows, both);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_foreign_key_and_char_primary() {
    let path = std::env::temp_dir().join(format!("mors-private-fk-{}", std::process::id()));
    let children = "SELECT h FROM children WHERE pid=1 ORDER BY h";
    let expected = vec![
        vec![Cell::Text("AB".into())],
        vec![Cell::Text("ab".into())],
        vec![Cell::Text("ab ".into())],
    ];
    {
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut writer, "BEGIN");
            sql(&mut writer, "CREATE TABLE parents(id BIGINT PRIMARY KEY)");
            sql(
                &mut writer,
                "CREATE TABLE children(ns VARCHAR(8), h CHAR(4), pid BIGINT, PRIMARY KEY(ns,h), KEY ix(pid), FOREIGN KEY(pid) REFERENCES parents(id))",
            );
            sql(&mut writer, "INSERT INTO parents VALUES(1)");
            sql(
                &mut writer,
                "INSERT INTO children VALUES('w','ab',1),('w','ab ',1),('w','AB',1)",
            );
            assert_eq!(
                writer
                    .execute("INSERT INTO children VALUES('w','bad',2)", &[], false)
                    .unwrap_err()
                    .code,
                1452
            );
            assert_eq!(
                writer
                    .execute("DELETE FROM parents WHERE id=1", &[], false)
                    .unwrap_err()
                    .code,
                1451
            );
            assert_eq!(sql(&mut writer, children).rows, expected);
            assert_eq!(reader.execute(children, &[], false).unwrap_err().code, 1146);
            sql(&mut writer, finish);
            if finish == "ROLLBACK" {
                assert!(
                    sql(&mut reader, "SHOW TABLES LIKE 'children'")
                        .rows
                        .is_empty()
                );
            }
        }
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut reader = engine.session();
        assert_eq!(sql(&mut reader, children).rows, expected);
        assert_eq!(
            reader
                .execute("DELETE FROM parents WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1451
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_published_missing_catalog_fails_closed() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = std::env::temp_dir().join(format!("mors-r20-damaged-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE existing(id INT PRIMARY KEY)");
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.existing").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let mut head = table_prefix(KeyKind::Table, 0, schema.id.unwrap());
    head.push(0);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    let tx = engine.db.begin_write().unwrap();
    tx.column_delete(head).unwrap();
    tx.commit().unwrap();
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE private_t(id INT PRIMARY KEY)");
    let error = session
        .execute("SELECT * FROM existing", &[], false)
        .unwrap_err();
    assert!(error.fatal, "{error:?}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_rejects_orphan_committed_rows() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = std::env::temp_dir().join(format!("mors-r20-orphan-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing writer")
    };
    let view = View::Write(tx, 0, None);
    let _access = view.column_access();
    let id = view.schema("default.t").unwrap().id.unwrap();
    drop(_access);
    sql(&mut session, "ROLLBACK");
    let tx = engine.db.begin_write().unwrap();
    let mut key = table_prefix(KeyKind::Row, 0, id);
    key.push(1);
    tx.column_put(key, b"orphan").unwrap();
    tx.commit().unwrap();
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    let error = session.execute("SELECT * FROM t", &[], false).unwrap_err();
    assert!(error.fatal, "{error:?}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_cancel_and_rejected_publication() {
    let path = std::env::temp_dir().join(format!("mors-r20-create-failure-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    create_column_test_user(&engine);
    let mut session = column_test_user(&engine);
    sql(&mut session, "CREATE TABLE existing(id INT PRIMARY KEY)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO existing VALUES(7)");
    crate::write::CANCEL_AFTER_COLUMN_CREATE.with(|armed| armed.set(true));
    assert_eq!(
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing writer after cancelled create")
    };
    let owners = tx.open_table(crate::ownership::OWNERS).unwrap();
    assert!(
        !crate::ownership::creators(&owners, 0, &AtomicBool::new(false))
            .unwrap()
            .contains_key(&(0, "default.t".to_owned()))
    );
    drop(owners);
    session.cancel.store(false, Ordering::Release);
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "COMMIT");
    assert!(column_test_creator_exists(&engine, "t"));
    assert_eq!(
        sql(&mut session, "SELECT * FROM existing").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE rejected(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO rejected VALUES(1)");
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    assert!(!session.execute("COMMIT", &[], false).unwrap_err().fatal);
    assert_eq!(
        engine
            .session()
            .execute("SELECT * FROM rejected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE TABLE disconnected(id INT PRIMARY KEY)",
    );
    sql(&mut session, "INSERT INTO disconnected VALUES(1)");
    drop(session);
    let mut reader = engine.session();
    assert_eq!(
        reader
            .execute("SELECT * FROM disconnected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    drop(reader);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(column_test_creator_exists(&engine, "t"));
    assert!(!column_test_creator_exists(&engine, "rejected"));
    assert!(!column_test_creator_exists(&engine, "disconnected"));
    let mut session = engine.session();
    assert_eq!(
        session
            .execute("SELECT * FROM rejected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert_eq!(
        session
            .execute("SELECT * FROM disconnected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_survives_process_kill() {
    const PATH_ENV: &str = "MORS_R20_CREATE_KILL_PATH";
    const ROWS_ENV: &str = "MORS_R20_CREATE_KILL_ROWS";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = column_test_user(&engine);
        sql(&mut session, "BEGIN");
        if std::env::var_os("MORS_R20_CREATE_EXTRA_DDL").is_some() {
            sql(&mut session, "TRUNCATE TABLE original");
            if std::env::var(ROWS_ENV).unwrap() == "yes" {
                sql(&mut session, "INSERT INTO original VALUES(2)");
            }
            sql(&mut session, "CREATE TABLE gone(id INT PRIMARY KEY)");
            sql(&mut session, "INSERT INTO gone VALUES(1),(2),(3),(4)");
            sql(&mut session, "DROP TABLE gone");
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut session, "ALTER TABLE t ADD COLUMN v INT");
        } else {
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        }
        if std::env::var(ROWS_ENV).unwrap() == "yes" {
            sql(&mut session, "INSERT INTO t VALUES(1,10)");
        }
        sql(&mut session, "CREATE UNIQUE INDEX ix ON t(v)");
        sql(&mut session, "COMMIT");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for (rows, extra_ddl) in [(false, false), (true, false), (false, true), (true, true)] {
        for after in [false, true] {
            let path = std::env::temp_dir().join(format!(
                "mors-r20-kill-{}-{rows}-{after}-{extra_ddl}",
                std::process::id()
            ));
            let engine = Engine::open(&path).unwrap();
            create_column_test_user(&engine);
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            if extra_ddl {
                let mut admin = engine.session();
                sql(&mut admin, "GRANT ALTER TABLE ON DATABASE * TO r20_creator");
                sql(&mut admin, "GRANT DROP TABLE ON DATABASE * TO r20_creator");
                sql(&mut admin, "CREATE TABLE original(id INT PRIMARY KEY)");
                sql(&mut admin, "INSERT INTO original VALUES(1)");
                sql(
                    &mut admin,
                    "GRANT ALL ON TABLE default.original TO r20_creator",
                );
                command.env("MORS_R20_CREATE_EXTRA_DDL", "1");
            }
            drop(engine);
            command
                .arg("--exact")
                .arg(
                    "engine::column_txn_tests::column_sql_transaction_create_survives_process_kill",
                )
                .env(PATH_ENV, &path)
                .env(ROWS_ENV, if rows { "yes" } else { "no" })
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if !after {
                command.env(
                    if rows {
                        "MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH"
                    } else {
                        "MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT"
                    },
                    path.join("ready"),
                );
            }
            let mut child = command.spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !path.join("ready").exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "child exited before checkpoint"
                );
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("child checkpoint timeout");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child.kill().unwrap();
            child.wait().unwrap();
            let engine = Engine::open(&path).unwrap();
            assert_eq!(column_test_creator_exists(&engine, "t"), after);
            let mut session = engine.session();
            if extra_ddl {
                let expected = if !after {
                    vec![vec![Cell::Int(1)]]
                } else if rows {
                    vec![vec![Cell::Int(2)]]
                } else {
                    vec![]
                };
                assert_eq!(sql(&mut session, "SELECT * FROM original").rows, expected);
            }
            assert!(!column_test_creator_exists(&engine, "gone"));
            assert_eq!(
                session
                    .execute("SELECT * FROM gone", &[], false)
                    .unwrap_err()
                    .code,
                1146
            );
            if after {
                assert_eq!(sql(&mut session, "SHOW INDEX FROM t").rows.len(), 2);
                if rows {
                    assert_eq!(
                        session
                            .execute("INSERT INTO t VALUES(2,10)", &[], false)
                            .unwrap_err()
                            .code,
                        1062
                    );
                }
                assert_eq!(
                    sql(&mut session, "SELECT id,v FROM t").rows,
                    if rows {
                        vec![vec![Cell::Int(1), Cell::Int(10)]]
                    } else {
                        vec![]
                    }
                );
            } else {
                assert_eq!(
                    session
                        .execute("SELECT * FROM t", &[], false)
                        .unwrap_err()
                        .code,
                    1146
                );
                sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            }
            drop(session);
            drop(engine);
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn named_snapshot_catalog_and_root_survive_process_kill_together() {
    use crate::storage::column_catalog;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const DIRECTORY: &str = "MORS_TEST_NAMED_SNAPSHOT_KILL_DIRECTORY";
    const STATEMENT: &str = "MORS_TEST_NAMED_SNAPSHOT_KILL_STATEMENT";
    const CREATE: &str = "CREATE SNAPSHOT saved FOR TABLE default t";
    const DROP: &str = "DROP SNAPSHOT saved";

    if let Some(path) = std::env::var_os(DIRECTORY) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        sql(&mut engine.session(), &std::env::var(STATEMENT).unwrap());
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }

    for creating in [true, false] {
        for committed in [false, true] {
            let path = r17b_test_path(&format!("snapshot-kill-{creating}-{committed}"));
            {
                let engine = Engine::open(&path).unwrap();
                engine.column_maintenance.as_ref().unwrap().stop_for_test();
                let mut session = engine.session();
                sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
                sql(&mut session, "INSERT INTO t VALUES(1,10)");
                if !creating {
                    sql(&mut session, CREATE);
                    sql(&mut session, "UPDATE t SET v=20 WHERE id=1");
                }
            }
            let marker = path.join("ready");
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "engine::column_txn_tests::named_snapshot_catalog_and_root_survive_process_kill_together",
                    "--nocapture",
                ])
                .env(DIRECTORY, &path)
                .env(STATEMENT, if creating { CREATE } else { DROP });
            if !committed {
                command.env("MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT", &marker);
            }
            let mut child = command.spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !marker.exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "child exited before snapshot checkpoint (creating={creating}, committed={committed})"
                );
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!(
                        "snapshot checkpoint timed out (creating={creating}, committed={committed})"
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            {
                let engine = Engine::open(&path).unwrap();
                engine.column_maintenance.as_ref().unwrap().stop_for_test();
                let mut session = engine.session();
                let tx = engine.db.begin_read().unwrap();
                let view = View::Read(&tx, 0, None);
                let _access = view.column_access();
                let table = view.schema("default.t").unwrap().id.unwrap();
                let present = creating == committed;
                let mut root_count = 0;
                column_catalog::visit_named_roots(&tx, |tenant, owner, _, _, _| {
                    assert_eq!((tenant, owner), (0, table));
                    root_count += 1;
                    Ok(())
                })
                .unwrap();
                assert_eq!(root_count, usize::from(present));
                assert_eq!(
                    sql(&mut session, "SHOW SNAPSHOTS").rows.len(),
                    usize::from(present)
                );
                let history = "SELECT v FROM t {snapshot='saved'} WHERE id=1";
                if present {
                    assert_eq!(sql(&mut session, history).rows, vec![vec![Cell::Int(10)]]);
                } else {
                    assert!(session.execute(history, &[], false).is_err());
                }
            }
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn column_sql_spills_savepoints_commit_and_cleanup() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "spill-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let mut reader_rc = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut reader_rc,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut reader_rc, "BEGIN");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t VALUES (1,10),(2,20),(3,30),(4,40),(5,50),(6,60),(7,70),(8,80),(9,90),(10,100),(11,110),(12,120)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL write transaction");
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 3);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*), SUM(v) FROM t").rows,
        vec![vec![Cell::Int(12), Cell::Int(780)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut reader_rc, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(30)]]
    );
    sql(&mut writer, "SAVEPOINT s");
    sql(&mut writer, "UPDATE t SET v=31 WHERE id=3");
    sql(
        &mut writer,
        "INSERT INTO t VALUES (17,170),(18,180),(19,190)",
    );
    sql(&mut writer, "UPDATE t SET v=32 WHERE id=3");
    sql(&mut writer, "DELETE FROM t WHERE id=4");
    sql(
        &mut writer,
        "INSERT INTO t VALUES (13,130),(14,140),(15,150),(16,160)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer");
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 5);
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(32)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT s");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(30)]]
    );
    sql(&mut writer, "UPDATE t SET v=33 WHERE id=3");
    sql(&mut writer, "DELETE FROM t WHERE id=4");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut reader_rc, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut reader, "COMMIT");
    sql(&mut reader_rc, "COMMIT");
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count(),
        0
    );
    drop(snapshot);
    drop(writer);
    drop(reader);
    drop(reader_rc);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(33)]]
    );
    assert!(
        sql(&mut session, "SELECT v FROM t WHERE id=4")
            .rows
            .is_empty()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spilled_load_composite_keys_and_rollback() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "spill-load-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(a INT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut writer, "BEGIN");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    writer
        .execute_local(
            load,
            Box::new(std::io::Cursor::new(
                b"1,1,11\n1,2,12\n1,3,13\n1,4,14\n2,1,21\n2,2,22\n2,3,23\n2,4,24\n",
            )),
        )
        .unwrap();
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 2);
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE a=2 AND b=3").rows,
        vec![vec![Cell::Int(23)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "SAVEPOINT outer_s");
    sql(&mut writer, "UPDATE t SET v=99 WHERE a=2 AND b=3");
    sql(&mut writer, "SAVEPOINT inner_s");
    sql(&mut writer, "DELETE FROM t WHERE a=1 AND b=1");
    sql(&mut writer, "RELEASE SAVEPOINT inner_s");
    assert!(
        writer
            .execute("INSERT INTO t VALUES(3,1,31),(1,2,999)", &[], false)
            .is_err()
    );
    assert!(
        sql(&mut writer, "SELECT v FROM t WHERE a=3 AND b=1")
            .rows
            .is_empty()
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT outer_s");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE a=2 AND b=3").rows,
        vec![vec![Cell::Int(23)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(8)]]
    );
    sql(&mut writer, "ROLLBACK");
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count(),
        0
    );
    drop(snapshot);
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spilled_insert_then_delete_preserves_watermark() {
    let path = r17b_test_path("spill-empty-commit");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let watermark = || {
        crate::storage::column_mvcc::ReadView::from_snapshot(engine.db.begin_read().unwrap())
            .unwrap()
            .read_seq
    };
    let before = watermark();
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    sql(&mut session, "DELETE FROM t WHERE id BETWEEN 1 AND 4");
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() > 0);
    sql(&mut session, "COMMIT");
    assert_eq!(watermark(), before);
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(
        sql(&mut engine.session(), "SELECT * FROM t")
            .rows
            .is_empty()
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spill_corruption_rejects_commit_and_cleans_up() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("spill-corrupt-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    tx.corrupt_sql_private_for_test().unwrap();
    assert!(writer.execute("COMMIT", &[], false).is_err());
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count(),
        0
    );
    drop(snapshot);
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spill_inconsistent_original_version_rejects_commit() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("spill-version-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    let mut first = None;
    tx.for_each_column_row(|tenant, table, index, row| {
        if first.is_none() {
            first = Some((tenant, table, index, row));
        }
        Ok(())
    })
    .unwrap();
    let (tenant, table, index, mut row) = first.unwrap();
    row.expected = Some(9);
    tx.stage_column_row(tenant, table, index, row).unwrap();
    for row_id in 100_000..100_003 {
        tx.stage_column_row(
            tenant,
            table,
            index,
            crate::rocks::ColumnRowMutation {
                row_id,
                expected: None,
                sort_key: row_id.to_be_bytes().to_vec(),
                row: None,
            },
        )
        .unwrap();
    }
    assert!(tx.sql_private_fragment_count_for_test() >= 2);
    let error = writer.execute("COMMIT", &[], false).unwrap_err();
    assert!(error.message.contains("inconsistent original row version"));
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
#[ignore = "large real RocksDB SQL acceptance; run explicitly"]
fn column_sql_spills_more_than_65536_rows() {
    crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(4096);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("spill-large-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "BEGIN");
    let input = (1..=65_540)
        .map(|n| format!("{n},{n}\n"))
        .collect::<String>();
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    session
        .execute_local(load, Box::new(std::io::Cursor::new(input)))
        .unwrap();
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 16);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=65540").rows,
        vec![vec![Cell::Int(65_540)]]
    );
    sql(&mut session, "COMMIT");
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(65_540)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=65540").rows,
        vec![vec![Cell::Int(65_540)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_row_lock_candidate_admits_point_dml_and_excludes_unsafe_shapes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "column-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    for statement in [
        "UPDATE t SET v=2 WHERE id=1",
        "DELETE FROM t WHERE id=1",
        "INSERT INTO t VALUES(1,2)",
    ] {
        let command = crate::sql::compile(statement, &[], false).unwrap();
        let candidate = row_lock_sql::candidate(&session, &command).unwrap();
        assert!(
            candidate.as_ref().is_some_and(|c| c.shared_write),
            "{statement}"
        );
    }
    for statement in [
        "UPDATE t SET id=2 WHERE id=1",
        "UPDATE t SET v=2 WHERE v=1",
        "INSERT INTO t VALUES(1,2),(3,4)",
        "DELETE FROM t",
    ] {
        let command = crate::sql::compile(statement, &[], false).unwrap();
        assert!(
            row_lock_sql::candidate(&session, &command)
                .unwrap()
                .is_none(),
            "{statement}"
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_local_load_transaction_atomicity() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "load-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    assert_eq!(
        a.local_infile(load).unwrap().as_deref(),
        Some("synthetic.csv")
    );
    a.execute_local(load, Box::new(std::io::Cursor::new(b"1,10\n2,20\n")))
        .unwrap();
    let mut large = (100..100 + crate::batch::BATCH_ROWS as i32 + 1)
        .map(|id| format!("{id},10\n"))
        .collect::<String>();
    large.push_str("1,99\n");
    assert_eq!(
        a.execute_local(load, Box::new(std::io::Cursor::new(large)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT s");
    a.execute_local(load, Box::new(std::io::Cursor::new(b"3,30\n4,40\n")))
        .unwrap();
    assert_eq!(
        a.execute_local(load, Box::new(std::io::Cursor::new(b"5,50\n1,11\n")))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)]
        ]
    );
    assert_eq!(
        sql(&mut b, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT s");
    sql(&mut a, "COMMIT");
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    for kind in [KeyKind::Row, KeyKind::Index, KeyKind::RowPosition] {
        let prefix = table_prefix(kind, 0, schema.id.unwrap());
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            0
        );
    }
    let cat =
        crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
    assert_eq!(cat.block_count, 1);
    assert_eq!(cat.block_indexed_count, 1);
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 1);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    sql(&mut a, "BEGIN");
    a.execute_local(load, Box::new(std::io::Cursor::new(b"6,60\n")))
        .unwrap();
    assert_eq!(
        sql(&mut b, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "COMMIT");
    drop(a);
    drop(b);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(6)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_server_load_composite_key_and_duplicate_rollback() {
    let base = std::env::temp_dir().join(format!(
        "mors-column-server-load-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let input = base.join("input.csv");
    std::fs::write(&input, b"1,1,11\n1,2,12\n2,1,21\n").unwrap();
    let engine = Engine::open(&base.join("db")).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a INT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    let load = format!(
        "LOAD DATA INFILE '{}' INTO TABLE t FIELDS TERMINATED BY ','",
        input.display()
    );
    sql(&mut session, &load);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(3)]]
    );
    std::fs::write(&input, b"3,1,31\n1,2,999\n").unwrap();
    assert_eq!(session.execute(&load, &[], false).unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert!(
        sql(&mut session, "SELECT * FROM t WHERE a=3")
            .rows
            .is_empty()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn column_view_and_insert_select_sources() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-view-source-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE src(id INT PRIMARY KEY, grp INT, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE other(id INT PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO src VALUES(1,1,10),(2,1,20),(3,2,30)",
    );
    sql(&mut session, "INSERT INTO other VALUES(1,100),(3,300)");
    sql(
        &mut session,
        "CREATE VIEW grouped AS SELECT grp, SUM(v) AS total FROM src GROUP BY grp",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM grouped ORDER BY grp")
            .rows
            .len(),
        2
    );
    sql(
        &mut session,
        "CREATE VIEW joined AS SELECT src.id, other.v FROM src JOIN other ON src.id=other.id",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM joined ORDER BY id")
            .rows
            .len(),
        2
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn private_copy_source(writer: &mut Session) {
    sql(writer, "CREATE TABLE src(a INT PRIMARY KEY, b INT)");
    sql(
        writer,
        "INSERT INTO src SELECT result,7 FROM generate_series(1,8192) g",
    );
    sql(writer, "ALTER TABLE src DROP PRIMARY KEY");
    sql(writer, "INSERT INTO src VALUES(-1,NULL)");
}

const PRIVATE_COLUMN_COPY: &str = "INSERT INTO dst(y,x) SELECT s.* FROM src AS s";
const PRIVATE_COLUMN_COUNT: &str = "SELECT COUNT(*),COUNT(x) FROM dst";

fn private_copy_start(writer: &mut Session) {
    sql(writer, "BEGIN");
    sql(writer, "CREATE TABLE dst(x INT, y INT)");
}

fn assert_private_copy(writer: &Session) {
    assert_eq!(writer.column_copy.borrow().as_ref().unwrap().rows(), 8193);
    let Some(Transaction::Write(tx)) = &writer.transaction else {
        panic!("missing native writer")
    };
    assert!(!tx.has_column_pending());
}

#[test]
fn column_private_block_copy_savepoints_and_publication() {
    let path = r17b_test_path("private-block-copy");
    let copied = vec![vec![Cell::Int(8193), Cell::Int(8192)]];
    let empty = vec![vec![Cell::Int(0), Cell::Int(0)]];
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let (mut w, mut r) = (engine.session(), engine.session());
        private_copy_source(&mut w);
        let snapshot = engine.db.begin_read().unwrap();
        let root = snapshot.column_object_root().unwrap().to_path_buf();
        drop(snapshot);
        let original = r17b_mobj_files(&root);
        private_copy_start(&mut w);
        sql(&mut w, "SAVEPOINT before_copy");
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        assert!(r17b_mobj_files(&root).len() > original.len());
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COUNT).rows, copied);
        assert_eq!(
            sql(&mut w, "SELECT x,y FROM dst WHERE y<2 ORDER BY y").rows,
            vec![
                vec![Cell::Null, Cell::Int(-1)],
                vec![Cell::Int(7), Cell::Int(1)]
            ]
        );
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        sql(&mut w, "ROLLBACK TO SAVEPOINT before_copy");
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COUNT).rows, empty);
        sql(&mut w, "RELEASE SAVEPOINT before_copy");
        assert_eq!(r17b_mobj_files(&root), original);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        let failed = w
            .execute("INSERT INTO dst VALUES (1,2147483648)", &[], false)
            .unwrap_err();
        assert!(!failed.fatal);
        assert_private_copy(&w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COUNT).rows, copied);
        sql(&mut w, "SAVEPOINT after_copy");
        assert_eq!(sql(&mut w, "UPDATE dst SET x=8 WHERE y=1").affected, 1);
        assert_eq!(
            sql(&mut w, "SELECT x FROM dst WHERE y=1").rows,
            vec![vec![Cell::Int(8)]]
        );
        sql(&mut w, "ROLLBACK TO SAVEPOINT after_copy");
        // Rolled-back fragments may retain leases; the restored view uses the blocks.
        assert_eq!(
            sql(&mut w, "SELECT x FROM dst WHERE y=1").rows,
            vec![vec![Cell::Int(7)]]
        );
        sql(&mut w, "RELEASE SAVEPOINT after_copy");
        sql(&mut w, "COMMIT");
        assert_eq!(sql(&mut r, PRIVATE_COLUMN_COUNT).rows, copied);
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM src").rows,
            vec![vec![Cell::Int(8193)]]
        );
    }
    let report = Engine::verify_storage(&path).unwrap();
    assert_eq!(
        report.format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), PRIVATE_COLUMN_COUNT).rows,
            copied
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_drop_abort_and_failed_object() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_AFTER_OBJECT_WRITE;
    let path = r17b_test_path("private-block-copy-abort");
    let (root, original) = {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        private_copy_source(&mut w);
        let root = engine
            .db
            .begin_read()
            .unwrap()
            .column_object_root()
            .unwrap()
            .to_path_buf();
        let original = r17b_mobj_files(&root);
        private_copy_start(&mut w);
        FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|flag| flag.set(true));
        assert!(
            w.execute(PRIVATE_COLUMN_COPY, &[], false)
                .unwrap_err()
                .fatal
        );
        assert!(!FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|flag| flag.replace(false)));
        assert_eq!(r17b_mobj_files(&root), original);
        (root, original)
    };
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let (mut w, mut r) = (engine.session(), engine.session());
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        sql(&mut w, "DROP TABLE dst");
        sql(&mut w, "COMMIT");
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(r17b_mobj_files(&root), original);
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        for ddl in ["DROP TABLE src", "TRUNCATE TABLE src"] {
            let err = w.execute(ddl, &[], false).unwrap_err();
            assert_eq!(err.code, 1235);
            assert!(
                err.message
                    .contains("column lifecycle DDL requires autocommit")
            );
            assert_private_copy(&w);
        }
        sql(&mut w, "ROLLBACK");
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(r17b_mobj_files(&root), original);
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_rejected_and_unknown_publication() {
    use crate::storage::column_layout::bulk_load::{
        FAIL_BULK_LOAD_AFTER_COMMIT, FAIL_BULK_LOAD_BEFORE_PUBLISH,
    };
    let path = r17b_test_path("private-block-copy-publish-errors");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let (mut w, mut r) = (engine.session(), engine.session());
        private_copy_source(&mut w);
        let root = engine
            .db
            .begin_read()
            .unwrap()
            .column_object_root()
            .unwrap()
            .to_path_buf();
        let original = r17b_mobj_files(&root);
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|flag| flag.set(true));
        assert!(!w.execute("COMMIT", &[], false).unwrap_err().fatal);
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(r17b_mobj_files(&root), original);
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        FAIL_BULK_LOAD_AFTER_COMMIT.with(|flag| flag.set(true));
        let err = w.execute("COMMIT", &[], false).unwrap_err();
        assert!(err.fatal && err.message.contains("commit outcome unknown"));
        assert!(r17b_mobj_files(&root).len() > original.len());
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), PRIVATE_COLUMN_COUNT).rows,
            vec![vec![Cell::Int(8193), Cell::Int(8192)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_survives_process_kill() {
    const PATH_ENV: &str = "MORS_TEST_PRIVATE_BLOCK_COPY_KILL_PATH";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        if std::env::var_os("MORS_TEST_PRIVATE_BLOCK_COPY_COMMIT").is_some() {
            sql(&mut w, "COMMIT");
        }
        std::fs::write(path.join("ready"), b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }
    for committed in [false, true] {
        let path = r17b_test_path("private-block-copy-kill");
        let (root, original) = {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            private_copy_source(&mut engine.session());
            let root = engine
                .db
                .begin_read()
                .unwrap()
                .column_object_root()
                .unwrap()
                .to_path_buf();
            let original = r17b_mobj_files(&root);
            (root, original)
        };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "engine::column_txn_tests::column_private_block_copy_survives_process_kill",
            ])
            .env(PATH_ENV, &path)
            .stdout(std::process::Stdio::null());
        if committed {
            command.env("MORS_TEST_PRIVATE_BLOCK_COPY_COMMIT", "1");
        }
        kill_column_create_at_checkpoint(command, &path, false, true);
        assert!(r17b_mobj_files(&root).len() > original.len());
        Engine::verify_storage(&path).unwrap();
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
            let result = engine.session().execute(PRIVATE_COLUMN_COUNT, &[], false);
            if committed {
                assert_eq!(
                    result.unwrap().rows,
                    vec![vec![Cell::Int(8193), Cell::Int(8192)]]
                );
                assert!(r17b_mobj_files(&root).len() > original.len());
            } else {
                assert_eq!(result.unwrap_err().code, 1146);
                assert_eq!(r17b_mobj_files(&root), original);
            }
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_insert_select_commit_rollback_and_duplicate() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-insert-select-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE src(id INT PRIMARY KEY, v INT)");
    sql(
        &mut writer,
        "CREATE TABLE dst(id INT PRIMARY KEY, v INT, UNIQUE KEY uv(v))",
    );
    sql(&mut writer, "INSERT INTO src VALUES (1,10),(2,20)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO dst SELECT id,v FROM src");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO dst SELECT id,v FROM src");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        writer
            .execute("INSERT INTO dst SELECT id+10,v FROM src", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(
        &mut writer,
        "CREATE TABLE auto_dst(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    sql(&mut writer, "INSERT INTO auto_dst(v) SELECT v FROM src");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*),MIN(id),MAX(id) FROM auto_dst").rows,
        vec![vec![Cell::Int(2), Cell::Int(1), Cell::Int(2)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE conflict(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut writer, "INSERT INTO conflict VALUES (2,99)");
    assert_eq!(
        writer
            .execute("INSERT INTO conflict SELECT id,v FROM src", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut writer, "SELECT id,v FROM conflict").rows,
        vec![vec![Cell::Int(2), Cell::Int(99)]]
    );
    sql(&mut writer, "CREATE TABLE inferred AS SELECT id,v FROM src");
    assert_eq!(
        sql(&mut writer, "SELECT id,v FROM inferred ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    assert_eq!(
        writer
            .execute("INSERT INTO dst SELECT id,v FROM src", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_update_delete_and_reopen() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "update-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT original");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    a.cancel.store(true, Ordering::Release);
    assert_eq!(
        a.execute("DELETE FROM t WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    a.cancel.store(false, Ordering::Release);
    sql(&mut a, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut a, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT original");
    assert_eq!(
        sql(&mut a, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut a, "DELETE FROM t WHERE id=2");
    sql(&mut a, "INSERT INTO t VALUES(3,30)");
    sql(&mut a, "UPDATE t SET v=31 WHERE id=3");
    sql(&mut a, "DELETE FROM t WHERE id=3");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, schema.id.unwrap());
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            4
        );
    }
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 2);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(a);
    drop(b);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    let mut old_snapshot = engine.session();
    sql(&mut old_snapshot, "BEGIN");
    assert_eq!(
        sql(&mut old_snapshot, "SELECT id,v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "DELETE FROM t WHERE id=1");
    sql(&mut session, "INSERT INTO t VALUES(1,12)");
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES(1,13)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(12)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut old_snapshot, "SELECT id,v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    sql(&mut old_snapshot, "ROLLBACK");
    drop(old_snapshot);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_insert_savepoint_and_reopen() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "txn-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    let mut c = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "CREATE TABLE pending(id INT PRIMARY KEY)");
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "BEGIN");
    sql(
        &mut c,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut c, "BEGIN");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT initial");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(sql(&mut b, "SELECT id FROM t").rows.is_empty());
    sql(&mut a, "SAVEPOINT one");
    sql(&mut a, "INSERT INTO t VALUES(2,20)");
    assert_eq!(
        a.execute("INSERT INTO t VALUES(3,30),(1,11)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT one");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "SAVEPOINT duplicate");
    sql(&mut a, "INSERT INTO t VALUES(5,50)");
    sql(&mut a, "SAVEPOINT duplicate");
    sql(&mut a, "INSERT INTO t VALUES(6,60)");
    sql(&mut a, "ROLLBACK TO SAVEPOINT duplicate");
    sql(&mut a, "RELEASE SAVEPOINT duplicate");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT duplicate", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT one");
    {
        let snapshot = engine.db.begin_read().unwrap();
        let catalog = snapshot.open_table(CATALOG).unwrap();
        let encoded = catalog.get("default.t").unwrap().unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
        for kind in [KeyKind::Row, KeyKind::Index] {
            let prefix = table_prefix(kind, 0, schema.id.unwrap());
            assert_eq!(
                snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
                0
            );
        }
        assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 0);
    }
    sql(&mut a, "COMMIT");
    assert!(sql(&mut b, "SELECT id FROM t").rows.is_empty());
    assert_eq!(
        sql(&mut c, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut b, "ROLLBACK");
    sql(&mut c, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO t VALUES(4,40)");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let table = schema.id.unwrap();
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, table);
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            1
        );
    }
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    assert_eq!(read.read_seq, 1);
    drop(read);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(a);
    drop(b);
    drop(c);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_create_insert_scan_point_duplicate_and_reopen() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
    assert_eq!(
        sql(&mut session, "SELECT id, v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE v=10").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id DESC LIMIT 1").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        sql(&mut session, "SELECT v FROM t WHERE id=99")
            .rows
            .is_empty()
    );
    let error = session
        .execute("INSERT INTO t VALUES(3,30),(2,99)", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    let error = session
        .execute("INSERT INTO t VALUES(4,40),(4,41)", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert_eq!(
        sql(&mut session, "INSERT IGNORE INTO t VALUES(2,99),(1,99)").affected,
        0
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(6,60)");
    sql(&mut session, "ROLLBACK");
    let mut other = engine.session();
    assert_eq!(
        sql(&mut other, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    drop(other);
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let id = schema.id.unwrap();
    assert!(crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, id).is_ok());
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, id);
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 10).unwrap().count(),
            2
        );
    }
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_reads_sealed_sql_rows_after_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "sealed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO t VALUES(2,20),(1,10)");
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let index = schema.primary_id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let ids = [1, 2].map(|id| {
        let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
        column_layout::lookup(&read, 0, table, index, &key, 100, 65536)
            .unwrap()
            .unwrap()
    });
    let block = *reserve_column_ids(&engine.db, ColumnIdKind::Block, 1)
        .unwrap()
        .start();
    let scope = *reserve_column_ids(&engine.db, ColumnIdKind::Generation, 1)
        .unwrap()
        .start();
    let txn = *reserve_column_ids(&engine.db, ColumnIdKind::Transaction, 1)
        .unwrap()
        .start();
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &ids,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    let sealed = engine.db.begin_read().unwrap();
    let sealed_view = ReadView::borrow_snapshot(&sealed).unwrap();
    for (id, seq) in ids {
        assert!(
            matches!(column_layout::position(&sealed_view, 0, table, id, seq).unwrap(),
            column_layout::Position::Block { block: actual, .. } if actual == block)
        );
    }
    assert!(
        sealed
            .column_object_root()
            .unwrap()
            .join(format!("{block:016x}.mobj"))
            .is_file()
    );
    drop(sealed_view);
    drop(sealed);
    drop(_access);
    drop(read);
    drop(snapshot);
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(30)]]
    );
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| {
        let trace = trace.borrow();
        let trace = trace
            .as_ref()
            .expect("aggregate must use the column batch scanner");
        assert_eq!(trace.blocks, vec![block]);
        assert_eq!(trace.columns.len(), 3); // row identity, begin version and v
        assert!(!trace.columns.contains(&(block, 2))); // id was not projected
    });
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(10)],
        vec![Cell::Int(2), Cell::Int(20)],
    ];
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=15 WHERE id=1");
    sql(&mut session, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(15)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(15)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(15)]]
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(15)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(15)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_batch_prunes_sealed_blocks_but_keeps_hot_and_private_rows() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "batch-prune-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,10),(2,20),(3,100),(4,200)",
    );
    let mut blocks = Vec::new();
    let scope = *reserve_column_ids(&engine.db, ColumnIdKind::Generation, 1)
        .unwrap()
        .start();
    for ids in [[1, 2], [3, 4]] {
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let versions = ids.map(|id| {
            let key =
                column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
            column_layout::lookup(
                &read,
                0,
                table,
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap()
        });
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let txn = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &versions,
            column_layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        blocks.push(block);
    }
    sql(&mut session, "UPDATE t SET v=150 WHERE id=1");
    crate::exec_guard::reset_stats();
    assert_eq!(
        sql(&mut session, "SELECT SUM(v), SUM(id) FROM t").rows,
        vec![vec![Cell::Int(470), Cell::Int(10)]]
    );
    let baseline = crate::exec_guard::snapshot_stats();
    assert_eq!(baseline.blocks_total, blocks.len());
    assert_eq!(baseline.blocks_pruned, 0);
    crate::exec_guard::reset_stats();
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t WHERE v >= 100").rows,
        vec![vec![Cell::Int(450)]]
    );
    let filtered = crate::exec_guard::snapshot_stats();
    assert_eq!(filtered.blocks_total, blocks.len());
    assert_eq!(filtered.blocks_pruned, 1);
    assert!(filtered.column_bytes_read < baseline.column_bytes_read);
    crate::exec_guard::reset_stats();
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t WHERE v = 200").rows,
        vec![vec![Cell::Int(200)]]
    );
    let eq_filtered = crate::exec_guard::snapshot_stats();
    assert_eq!(eq_filtered.blocks_total, blocks.len());
    assert_eq!(eq_filtered.blocks_pruned, 1);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE v >= 100 ORDER BY v").rows,
        vec![
            vec![Cell::Int(100)],
            vec![Cell::Int(150)],
            vec![Cell::Int(200)]
        ]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=5 WHERE id=3");
    sql(&mut session, "DELETE FROM t WHERE id=4");
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t WHERE v >= 100").rows,
        vec![vec![Cell::Int(150)]]
    );
    sql(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_typed_values_survive_seal_updates_load_and_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "batch-types-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, name VARCHAR(30), amount DECIMAL(12,2), d DATE, dt DATETIME, ts TIMESTAMP, f FLOAT, u BIGINT UNSIGNED)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,'alpha',-12.34,'2020-02-29','2020-02-29 12:34:56','2020-02-29 12:34:56',-1.5,18446744073709551615),(2,NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
    );
    let query = "SELECT id,name,amount,d,dt,ts,f,u FROM t ORDER BY id";
    let before = sql(&mut session, query).rows;
    assert_eq!(before.len(), 2);
    assert_eq!(before[0][1], Cell::Text("alpha".into()));
    assert_eq!(before[0][2], Cell::Decimal("-12.34".into()));
    assert_eq!(before[0][7], Cell::UInt(u64::MAX));
    assert_eq!(
        before[1][1..],
        [
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null
        ]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let versions = [1, 2].map(|id| {
        let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
        column_layout::lookup(
            &read,
            0,
            table,
            schema.primary_id.unwrap(),
            &key,
            100,
            65536,
        )
        .unwrap()
        .unwrap()
    });
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let scope = reserve(ColumnIdKind::Generation);
    let txn = reserve(ColumnIdKind::Transaction);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    drop(_access);
    drop(read);
    drop(snapshot);
    assert_eq!(sql(&mut session, query).rows, before);
    sql(
        &mut session,
        "UPDATE t SET amount=23.45,name='updated' WHERE id=1",
    );
    sql(&mut session, "DELETE FROM t WHERE id=2");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    session
        .execute_local(
            load,
            Box::new(std::io::Cursor::new(
                b"3,load,1.25,2021-01-02,2021-01-02 03:04:05,2021-01-02 03:04:05,2.5,42\n",
            )),
        )
        .unwrap();
    let expected = sql(&mut session, query).rows;
    assert_eq!(expected.len(), 2);
    assert_eq!(expected[0][1], Cell::Text("updated".into()));
    assert_eq!(expected[0][2], Cell::Decimal("23.45".into()));
    assert_eq!(expected[1][1], Cell::Text("load".into()));
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(sql(&mut session, query).rows, expected);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_composite_primary_lookup_mutations_and_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "column-composite-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a VARCHAR(20), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES('x',-1,10),('x',2,20),('y',1,30)",
    );
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES('x',-1,99)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE a='x' AND b=-1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='x' ORDER BY b").rows,
        vec![
            vec![Cell::Int(-1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let kinds = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect::<Vec<_>>();
    let versions = [("x", -1), ("x", 2), ("y", 1)].map(|(a, b)| {
        let key = column_format::sort_key(&kinds, &[Cell::Text(a.into()), Cell::Int(b)]).unwrap();
        column_layout::lookup(
            &read,
            0,
            table,
            schema.primary_id.unwrap(),
            &key,
            100,
            65536,
        )
        .unwrap()
        .unwrap()
    });
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let scope = reserve(ColumnIdKind::Generation);
    let txn = reserve(ColumnIdKind::Transaction);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    drop(_access);
    drop(read);
    drop(snapshot);
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=11 WHERE a='x' AND b=-1");
    sql(&mut session, "DELETE FROM t WHERE a='x' AND b=2");
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE a='x'").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut session, "COMMIT");
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b,v FROM t ORDER BY a,b").rows,
        vec![
            vec![Cell::Text("x".into()), Cell::Int(-1), Cell::Int(11)],
            vec![Cell::Text("y".into()), Cell::Int(1), Cell::Int(30)]
        ]
    );
    sql(
        &mut session,
        "CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO u VALUES(18446744073709551615,7),(0,8)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM u WHERE id=18446744073709551615"
        )
        .rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(
        &mut session,
        "UPDATE u SET v=9 WHERE id=18446744073709551615",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM u WHERE id=18446744073709551615"
        )
        .rows,
        vec![vec![Cell::Int(9)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_join_uses_batch_probe() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "column-join-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE p(id INT PRIMARY KEY, k INT, payload INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE b(id INT PRIMARY KEY, k INT, flag INT)",
    );
    let rows = (0..100)
        .map(|i| format!("({i},{i},{i})"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut session, &format!("INSERT INTO p VALUES {rows}"));
    sql(&mut session, "INSERT INTO b VALUES(1,2,1),(2,90,0)");
    let scope = *reserve_column_ids(&engine.db, ColumnIdKind::Generation, 1)
        .unwrap()
        .start();
    let mut blocks = Vec::new();
    for start in [0, 50] {
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.p").unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let versions = (start..start + 50)
            .map(|id| {
                let key =
                    column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
                column_layout::lookup(
                    &read,
                    0,
                    table,
                    schema.primary_id.unwrap(),
                    &key,
                    100,
                    65536,
                )
                .unwrap()
                .unwrap()
            })
            .collect::<Vec<_>>();
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let txn = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &versions,
            column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        blocks.push(block);
    }
    crate::exec_guard::clear_physical_select_count();
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    let baseline_bytes = {
        let _pruning_off = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        });
        assert_eq!(
            sql(
                &mut session,
                "SELECT p.k FROM p JOIN b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1"
            )
            .rows,
            vec![vec![Cell::Int(2)]]
        );
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
            let trace = slot.borrow();
            let trace = trace.as_ref().expect("join must use column batches");
            assert_eq!(trace.blocks, blocks);
            trace.column_bytes
        })
    };
    // Round 18: with Runtime Filter enabled, build key k=2 prunes block 2 even before payload filter.
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    assert_eq!(
        sql(
            &mut session,
            "SELECT p.k FROM p JOIN b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
        let trace = slot.borrow();
        let trace = trace.as_ref().expect("join must use column batches");
        assert_eq!(trace.blocks, vec![blocks[0]]);
        assert!(trace.column_bytes < baseline_bytes);
    });
    sql(&mut session, "INSERT INTO b VALUES(3,90,1)");
    sql(&mut session, "UPDATE p SET payload=99 WHERE id=2");
    crate::exec_guard::clear_physical_select_count();
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    let mut result = sql(
        &mut session,
        "SELECT p.k FROM p JOIN b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1 AND p.payload>=50",
    )
    .rows;
    result.sort_by_key(|row| match row[0] {
        Cell::Int(value) => value,
        _ => unreachable!(),
    });
    assert_eq!(result, vec![vec![Cell::Int(2)], vec![Cell::Int(90)]]);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
        let trace = slot.borrow();
        let trace = trace.as_ref().expect("join must use column batches");
        // `p.payload >= 50` prunes block 0 (max payload 49) while reading id=2 from the hot overlay.
        assert_eq!(trace.blocks, vec![blocks[1]]);
        assert!(trace.column_bytes < baseline_bytes);
        println!("join batch evidence: result={result:?} baseline_bytes={baseline_bytes} blocks={:?} column_bytes={}", trace.blocks, trace.column_bytes);
    });
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_join_mixed_unsigned_key_representations() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("column-join-unsigned-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE a(id INT PRIMARY KEY, u INT UNSIGNED)",
    );
    sql(
        &mut session,
        "CREATE TABLE b(id BIGINT UNSIGNED PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO a VALUES(1,2),(2,4294967295),(3,NULL)",
    );
    let mut rows = (0..100)
        .map(|i| format!("({i},{i})"))
        .collect::<Vec<_>>()
        .join(",");
    rows.push_str(",(4294967295,1),(18446744073709551615,2)");
    sql(&mut session, &format!("INSERT INTO b VALUES {rows}"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.u FROM a JOIN b ON a.u=b.id ORDER BY a.u"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(4294967295)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.v FROM b RIGHT JOIN a ON b.id=a.u ORDER BY a.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null]
        ]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_scalar_primary_types_mutate_and_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("column-primary-types-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let cases = [
        ("decimal_key", "DECIMAL(12,2)", "-12.34", "23.45"),
        ("date_key", "DATE", "'2020-02-29'", "'2021-01-02'"),
        (
            "datetime_key",
            "DATETIME",
            "'2020-02-29 12:34:56'",
            "'2021-01-02 03:04:05'",
        ),
        (
            "timestamp_key",
            "TIMESTAMP",
            "'2020-02-29 12:34:56'",
            "'2021-01-02 03:04:05'",
        ),
        ("float_key", "FLOAT", "-1.5", "2.5"),
        ("text_key", "VARCHAR(30)", "'alpha'", "'beta'"),
    ];
    for (name, kind, first, second) in cases {
        sql(
            &mut session,
            &format!("CREATE TABLE {name}(id {kind} PRIMARY KEY, v INT)"),
        );
        sql(
            &mut session,
            &format!("INSERT INTO {name} VALUES({first},10),({second},20)"),
        );
        let keys = sql(&mut session, &format!("SELECT id FROM {name}")).rows;
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema(&format!("default.{name}")).unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let versions = keys
            .iter()
            .map(|row| {
                let key = column_format::sort_key_field(&schema.fields[0].kind, &row[0]).unwrap();
                column_layout::lookup(
                    &read,
                    0,
                    table,
                    schema.primary_id.unwrap(),
                    &key,
                    100,
                    65536,
                )
                .unwrap()
                .unwrap()
            })
            .collect::<Vec<_>>();
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let scope = reserve(ColumnIdKind::Generation);
        let txn = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &versions,
            column_layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        drop(_access);
        drop(read);
        drop(snapshot);
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT v FROM {name} WHERE id={first}")
            )
            .rows,
            vec![vec![Cell::Int(10)]]
        );
        sql(
            &mut session,
            &format!("UPDATE {name} SET v=11 WHERE id={first}"),
        );
        sql(
            &mut session,
            &format!("DELETE FROM {name} WHERE id={second}"),
        );
        assert_eq!(
            sql(&mut session, &format!("SELECT v FROM {name}")).rows,
            vec![vec![Cell::Int(11)]]
        );
    }
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for (name, _, first, _) in cases {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT v FROM {name} WHERE id={first}")
            )
            .rows,
            vec![vec![Cell::Int(11)]]
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_uses_existing_authorization() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "auth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "GRANT ALL ON DATABASE default TO r");
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut root = engine.session_for_user(identity).unwrap();
    sql(&mut root, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut root, "INSERT INTO t VALUES(1,10)");
    assert_eq!(
        sql(&mut root, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut admin, "CREATE ROLE restricted");
    sql(
        &mut admin,
        "CREATE USER denied IDENTIFIED BY 'synthetic' DEFAULT ROLE restricted",
    );
    let identity = engine
        .internal_account_user("sys", "denied", None)
        .unwrap()
        .unwrap()
        .session;
    let mut denied = engine.session_for_user(identity).unwrap();
    for statement in [
        "SELECT * FROM t",
        "INSERT INTO t VALUES(2,20)",
        "UPDATE t SET v=11 WHERE id=1",
        "DELETE FROM t WHERE id=1",
    ] {
        assert_eq!(
            denied.execute(statement, &[], false).unwrap_err().code,
            20101
        );
    }
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    assert_eq!(denied.local_infile(load).unwrap_err().code, 20101);
    assert_eq!(
        denied
            .execute_local(load, Box::new(std::io::Cursor::new(b"2,20\n")))
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        sql(&mut root, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    drop(denied);
    drop(root);
    drop(admin);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_read_snapshots_follow_isolation() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "isolation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut repeatable = engine.session();
    let mut committed = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(
        &mut committed,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut repeatable, "BEGIN");
    sql(&mut committed, "BEGIN");
    let initial = vec![vec![Cell::Int(1), Cell::Int(10)]];
    assert_eq!(
        sql(&mut repeatable, "SELECT id,v FROM t ORDER BY id").rows,
        initial
    );
    assert_eq!(
        sql(&mut committed, "SELECT id,v FROM t ORDER BY id").rows,
        initial
    );
    sql(&mut writer, "INSERT INTO t VALUES(2,20)");
    assert_eq!(
        sql(&mut repeatable, "SELECT id,v FROM t ORDER BY id").rows,
        initial
    );
    assert_eq!(
        sql(&mut committed, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut repeatable, "ROLLBACK");
    sql(&mut committed, "ROLLBACK");
    drop(repeatable);
    drop(committed);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_failed_publication_reopens_without_rows() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "txn-failure-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, UNIQUE KEY ix_v(v))",
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    let error = session.execute("COMMIT", &[], false).unwrap_err();
    assert!(!error.fatal);
    assert!(!engine.stopped.load(Ordering::Acquire));
    assert!(sql(&mut session, "SELECT id FROM t").rows.is_empty());
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(3,30)");
    sql(&mut session, "ROLLBACK");
    assert!(!FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.get()));
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert!(sql(&mut session, "SELECT id,v FROM t").rows.is_empty());
    assert!(
        sql(&mut session, "SELECT id FROM t WHERE v=10")
            .rows
            .is_empty()
    );
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, schema.id.unwrap());
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            0
        );
    }
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 0);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_logical_and_native_savepoint_lifecycle() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("savepoints-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "START TRANSACTION READ ONLY");
    sql(&mut a, "SAVEPOINT s1");
    sql(&mut a, "SAVEPOINT s2");
    sql(&mut a, "RELEASE SAVEPOINT s1");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT s2", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "COMMIT");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT before_read");
    sql(&mut b, "INSERT INTO t VALUES (7, 70)");
    assert!(sql(&mut a, "SELECT id FROM t").rows.is_empty());
    sql(&mut a, "ROLLBACK TO SAVEPOINT before_read");
    sql(&mut a, "COMMIT");
    sql(&mut b, "DELETE FROM t WHERE id=7");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT s1");
    sql(&mut a, "INSERT INTO t VALUES (1, 10)");
    sql(&mut a, "ROLLBACK TO SAVEPOINT s1");
    sql(&mut a, "COMMIT");
    assert!(sql(&mut b, "SELECT id FROM t").rows.is_empty());
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO t VALUES (2, 20)");
    for _ in 0..2000 {
        sql(&mut a, "SAVEPOINT s");
        sql(&mut a, "RELEASE SAVEPOINT s");
    }
    sql(&mut a, "SAVEPOINT earlier");
    for _ in 0..2000 {
        sql(&mut a, "SAVEPOINT repeated");
    }
    sql(&mut a, "SAVEPOINT later");
    sql(&mut a, "SAVEPOINT repeated");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT later", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT earlier");
    sql(&mut a, "SAVEPOINT s1");
    sql(&mut a, "SAVEPOINT s2");
    sql(&mut a, "RELEASE SAVEPOINT s1");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT s2", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(a);
    drop(b);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_unknown_commit_stops_and_identifies_transaction() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("unknown-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO t VALUES (1, 10)");
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    let error = s.execute("COMMIT", &[], false).unwrap_err();
    assert!(error.fatal);
    assert!(error.message.contains("txn_id="));
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(s.execute("SELECT * FROM t", &[], false).is_err());
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_scan_budget_does_not_stop_engine_or_force_point_write_scan() {
    use crate::storage::column_format::overlay_key;
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "INSERT INTO t VALUES (1, 10)");
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let id = schema.id.unwrap();
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    assert!(
        crate::storage::column_layout::try_auto_seal_table(
            &engine.db,
            0,
            id,
            &schema.primary,
            1,
            65536,
            crate::storage::column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap()
        .is_some()
    );
    let tx = engine.db.begin_write().unwrap();
    // Hot positions are now paged. Coverage is still collected as a bounded
    // input, so exercise its limit instead of relying on corrupt positions
    // without row heads to overflow the former all-at-once hot scan.
    for offset in 0..100_001 {
        tx.column_put(overlay_key(0, id, 1, offset, 1), 1_u64.to_be_bytes())
            .unwrap();
    }
    tx.commit().unwrap();
    // Exceeding the coverage budget must not stop the engine or block point
    // UPDATE/DELETE, which do not need a full scan.
    let error = s.execute("SELECT * FROM t", &[], false).unwrap_err();
    assert_eq!(error.code, 1037);
    assert!(!error.fatal);
    assert!(!engine.stopped.load(Ordering::Acquire));
    sql(&mut s, "UPDATE t SET v=11 WHERE id=1");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut s, "DELETE FROM t WHERE id=1");
    assert!(sql(&mut s, "SELECT v FROM t WHERE id=1").rows.is_empty());
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_read_prepared_metadata_and_lifecycle() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("sql-entries-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE DATABASE d");
    sql(&mut s, "CREATE TABLE d.t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "CREATE TABLE d.other(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "PREPARE p FROM 'INSERT INTO d.t VALUES (?, ?)'");
    sql(&mut s, "SET @id=1, @v=10");
    sql(&mut s, "EXECUTE p USING @id, @v");
    sql(&mut s, "INSERT INTO d.t VALUES (2,20),(3,20)");
    sql(&mut s, "INSERT INTO d.other VALUES (1,90)");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM d.t").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT SUM(v), MIN(v), MAX(v) FROM d.t").rows,
        vec![vec![Cell::Int(50), Cell::Int(10), Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT AVG(v) FROM d.t WHERE v=20").rows,
        vec![vec![Cell::Float(20.0)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT v,COUNT(*) FROM d.t GROUP BY v HAVING COUNT(*) > 1"
        )
        .rows,
        vec![vec![Cell::Int(20), Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a.id FROM d.t a JOIN d.other b ON a.id=b.id").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT a.id FROM d.t a JOIN d.t b ON a.id=b.id WHERE a.id=1"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT a.id FROM d.t a JOIN d.other b ON a.id=b.id JOIN d.t c ON b.id=c.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    for statement in [
        "DESCRIBE d.t",
        "EXPLAIN d.t",
        "SHOW CREATE TABLE d.t",
        "SHOW INDEX FROM d.t",
    ] {
        sql(&mut s, statement);
    }
    sql(&mut s, "PREPARE u FROM 'UPDATE d.t SET v=? WHERE id=?'");
    sql(&mut s, "SET @v=11, @id=1");
    sql(&mut s, "EXECUTE u USING @v,@id");
    sql(&mut s, "PREPARE x FROM 'DELETE FROM d.t WHERE id=?'");
    sql(&mut s, "SET @id=2");
    sql(&mut s, "EXECUTE x USING @id");
    let mut snapshot = engine.session();
    sql(&mut snapshot, "BEGIN");
    assert_eq!(
        sql(&mut snapshot, "SELECT v FROM d.t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut s, "TRUNCATE TABLE d.t");
    assert!(sql(&mut s, "SELECT id FROM d.t").rows.is_empty());
    assert_eq!(
        sql(&mut snapshot, "SELECT v FROM d.t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut snapshot, "COMMIT");
    drop(snapshot);
    sql(&mut s, "INSERT INTO d.t VALUES (1,77)");
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT v FROM d.t WHERE id=1").rows,
        vec![vec![Cell::Int(77)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM d.other WHERE id=1").rows,
        vec![vec![Cell::Int(90)]]
    );
    sql(&mut s, "DROP TABLE d.t");
    sql(&mut s, "CREATE TABLE d.t(id INT PRIMARY KEY, v INT)");
    assert!(sql(&mut s, "SELECT id FROM d.t").rows.is_empty());
    sql(&mut s, "DROP DATABASE d");
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert!(s.execute("SELECT * FROM d.t", &[], false).is_err());
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_explain_select() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("explain-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let table = s.execute("EXPLAIN TABLE t", &[], false);
    let query = s.execute("EXPLAIN SELECT * FROM t", &[], false);
    assert!(
        table.is_ok() && query.is_ok(),
        "table={table:?}, query={query:?}"
    );
    let reply = query.unwrap();
    assert!(
        reply.rows.iter().flatten().any(
            |cell| matches!(cell, Cell::Text(text) if text.contains("Table Scan on default.t"))
        )
    );
    assert_eq!(sql(&mut s, "EXPLAIN TABLE `default`.`t`").rows.len(), 2);
    assert!(s.execute("EXPLAIN TABLE SELECT 1", &[], false).is_err());
    assert!(s.execute("EXPLAIN TABLE t extra", &[], false).is_err());
    assert!(
        s.execute("EXPLAIN SELECT missing FROM t", &[], false)
            .is_err()
    );
    let prepared = s.execute("EXPLAIN SELECT ? FROM t", &[], true).unwrap();
    assert_eq!(prepared.parameters, 1);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_explicit_transaction_survives_process_kill() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    const PATH_ENV: &str = "MORS_COLUMN_SQL_TXN_KILL_PATH";
    const MODE_ENV: &str = "MORS_COLUMN_SQL_TXN_KILL_MODE";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, v INT, UNIQUE KEY ix_v(v))",
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
        sql(&mut session, "SAVEPOINT s");
        sql(
            &mut session,
            "INSERT INTO t VALUES(3,30),(4,40),(5,50),(6,60),(7,70),(8,80),(9,90),(10,100)",
        );
        let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
            panic!("missing SQL write transaction");
        };
        assert!(tx.sql_private_fragment_count_for_test() >= 2);
        sql(&mut session, "ROLLBACK TO SAVEPOINT s");
        sql(&mut session, "COMMIT");
        assert_eq!(std::env::var(MODE_ENV).unwrap(), "after");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/sql-test-dbs")
            .join(format!(
                "txn-kill-{mode}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("engine::column_txn_tests::column_sql_explicit_transaction_survives_process_kill")
            .env(PATH_ENV, &path)
            .env(MODE_ENV, mode)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if mode == "before" {
            command.env("MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH", path.join("ready"));
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !path.join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "SQL child exited before {mode} checkpoint"
            );
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("SQL child did not reach {mode} checkpoint");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let expected = if mode == "after" {
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Int(20)],
            ]
        } else {
            vec![]
        };
        assert_eq!(
            sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
            expected
        );
        assert_eq!(
            sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
            if mode == "after" {
                vec![vec![Cell::Int(20)]]
            } else {
                vec![]
            }
        );
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM t WHERE v=20").rows,
            vec![vec![Cell::Int(if mode == "after" { 1 } else { 0 })]]
        );
        let snapshot = engine.db.begin_read().unwrap();
        let private_count = snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count();
        assert_eq!(private_count, 0);
        let entries = snapshot
            .open_table(crate::storage::SECONDARY_ENTRIES)
            .unwrap();
        assert_eq!(
            entries
                .range("default.t/ix_v/".."default.t/ix_v/\x7f")
                .unwrap()
                .count(),
            if mode == "after" { 2 } else { 0 }
        );
        drop(entries);
        let catalog = snapshot.open_table(CATALOG).unwrap();
        let encoded = catalog.get("default.t").unwrap().unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
        for kind in [KeyKind::Row, KeyKind::Index] {
            let prefix = table_prefix(kind, 0, schema.id.unwrap());
            assert_eq!(
                snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
                if mode == "after" { 2 } else { 0 }
            );
        }
        assert_eq!(
            ReadView::borrow_snapshot(&snapshot).unwrap().read_seq,
            if mode == "after" { 1 } else { 0 }
        );
        drop(encoded);
        drop(catalog);
        drop(snapshot);
        sql(&mut session, "INSERT INTO t VALUES(42,420)");
        assert_eq!(
            sql(&mut session, "SELECT v FROM t WHERE id=42").rows,
            vec![vec![Cell::Int(420)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_sql_committed_rows_survive_process_kill() {
    const ENV: &str = "MORS_COLUMN_SQL_KILL_TEST_PATH";
    if let Some(path) = std::env::var_os(ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "kill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("engine::column_txn_tests::column_sql_committed_rows_survive_process_kill")
        .env(ENV, &path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !path.join("ready").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "SQL child exited before commit"
        );
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("SQL child did not commit in time");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_keeps_existing_row_tables_working() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "mixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE old_t(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut session, "INSERT INTO old_t VALUES(1,10)");
    sql(
        &mut session,
        "CREATE TABLE child_t(id INT PRIMARY KEY, pid INT, CONSTRAINT fk FOREIGN KEY(pid) REFERENCES old_t(id) ON DELETE CASCADE)",
    );
    sql(&mut session, "INSERT INTO child_t VALUES(1,1)");
    sql(
        &mut session,
        "CREATE TABLE new_t(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut session, "INSERT INTO new_t VALUES(2,20)");
    sql(&mut session, "UPDATE old_t SET v=11 WHERE id=1");
    sql(&mut session, "INSERT INTO old_t VALUES(3,30)");
    assert!(
        session
            .execute("INSERT INTO child_t VALUES(2,99)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM old_t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(30)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM new_t").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );
    sql(&mut session, "DELETE FROM old_t WHERE id=1");
    assert!(sql(&mut session, "SELECT id FROM child_t").rows.is_empty());
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_marker_rejects_damaged_layout() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-marker-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    // A damaged marker makes the maintenance scan stop the engine. This test
    // checks SQL rejection, so the background scan must not be running.
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE DATABASE column_guard");
    sql(
        &mut session,
        "CREATE TABLE column_guard.t(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut session, "CREATE TABLE other(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO column_guard.t VALUES(1,10)");
    sql(&mut session, "INSERT INTO other VALUES(2)");
    assert_eq!(
        sql(&mut session, "SELECT * FROM column_guard.t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let id = View::Read(&snapshot, 0, None)
        .schema("column_guard.t")
        .unwrap()
        .id
        .unwrap();
    drop(snapshot);

    // The SQL row lives in the column layout. A damaged marker fails closed.
    let key = crate::storage::column_catalog::layout_key(0, id);
    let tx = engine.db.begin_write().unwrap();
    tx.column_put(&key, [2]).unwrap();
    tx.commit().unwrap();
    let error = session
        .execute("SELECT * FROM column_guard.t", &[], false)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("unknown or damaged table layout marker"),
        "{error:?}"
    );
    assert_eq!(sql(&mut session, "SELECT * FROM other").rows.len(), 1);
    let tx = engine.db.begin_write().unwrap();
    tx.column_put(&key, [1]).unwrap();
    tx.commit().unwrap();
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT * FROM column_guard.t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_metadata_initialization_follows_sql_writer_commit_and_rollback() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(1,10)");
    let Some(Transaction::Write(tx)) = &session.transaction else {
        panic!("SQL did not retain its writer");
    };
    Publisher::initialize_in(tx).unwrap();
    Publisher::initialize_in(tx).unwrap();
    let before = engine.db.begin_read().unwrap();
    assert!(ReadView::borrow_snapshot(&before).is_ok());
    sql(&mut session, "ROLLBACK");
    let after = engine.db.begin_read().unwrap();
    assert!(ReadView::borrow_snapshot(&after).is_ok());
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(2,20)");
    let Some(Transaction::Write(tx)) = &session.transaction else {
        panic!("SQL did not retain its writer");
    };
    Publisher::initialize_in(tx).unwrap();
    sql(&mut session, "COMMIT");
    let committed = engine.db.begin_read().unwrap();
    assert_eq!(ReadView::borrow_snapshot(&committed).unwrap().read_seq, 1);
    assert_eq!(
        sql(&mut session, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );
    drop(committed);
    drop(after);
    drop(before);
    drop(session);
    drop(engine);

    let engine = Engine::open(&path).unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 1);
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );
    drop(session);
    drop(snapshot);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_view_borrows_the_snapshot_selected_by_sql_isolation() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-read-view-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    {
        let engine = Engine::open(&path).unwrap();
        let publisher = Publisher::open(&engine.db).unwrap();
        let mut repeatable = engine.session();
        let mut committed = engine.session();
        committed.isolation = TransactionIsolation::ReadCommitted;
        sql(&mut repeatable, "BEGIN");
        sql(&mut committed, "BEGIN");

        let select_view = |session: &Session| {
            session
                .with_view(|view| {
                    let View::Read(snapshot, _, _) = view else {
                        panic!("expected a SQL read snapshot");
                    };
                    let column = ReadView::borrow_snapshot(snapshot).map_err(storage)?;
                    assert!(std::ptr::eq(column.snapshot(), snapshot));
                    Ok((column.read_seq, column.catalog_root))
                })
                .unwrap()
        };
        assert_eq!(select_view(&repeatable), (0, 0));
        assert_eq!(select_view(&committed), (0, 0));
        assert!(matches!(
            publisher.publish(1, None, Some(7), |_, _| Ok(())),
            CommitOutcome::Committed(1)
        ));

        sql(&mut repeatable, "SELECT 1");
        sql(&mut committed, "SELECT 1");
        assert_eq!(select_view(&repeatable), (0, 0));
        assert_eq!(select_view(&committed), (1, 7));
        sql(&mut repeatable, "COMMIT");
        assert_eq!(select_view(&repeatable), (1, 7));
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_writer_handoff_preserves_locks_snapshot_and_pitr() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-owner-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let publisher = Publisher::open(&engine.db).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(&mut writer, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1");
    let before = ReadView::from_snapshot(engine.db.begin_read().unwrap()).unwrap();
    let before_history = before.snapshot().history_time().unwrap().unwrap();
    let table_id = serde_json::from_slice::<crate::types::Schema>(
        before
            .snapshot()
            .open_table(CATALOG)
            .unwrap()
            .get("default.t")
            .unwrap()
            .unwrap()
            .value(),
    )
    .unwrap()
    .id
    .unwrap();
    sql(&mut writer, "BEGIN");
    writer.promote_staged_exclusive().unwrap();
    sql(&mut writer, "UPDATE t SET v=20 WHERE id=1");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut reader, "SET lock_wait_timeout=1");
    assert_eq!(
        reader
            .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );

    let Some(Transaction::Write(tx)) = writer.transaction.take() else {
        panic!("SQL writer did not retain its native transaction")
    };
    tx.begin_statement().unwrap();
    tx.column_put([1, 9, 98, 2], b"rolled back").unwrap();
    tx.end_statement(true).unwrap();
    assert!(tx.column_get([1, 9, 98, 2]).unwrap().is_none());
    tx.begin_statement().unwrap();
    tx.column_put([1, 9, 98, 3], b"own write").unwrap();
    tx.end_statement(false).unwrap();
    assert_eq!(tx.column_get([1, 9, 98, 3]).unwrap().unwrap(), b"own write");
    assert!(
        engine
            .db
            .begin_read()
            .unwrap()
            .column_get([1, 9, 98, 3])
            .unwrap()
            .is_none()
    );
    // The caller still owns both the SQL permit and logical lock here.
    assert!(writer.permit.is_some());
    assert!(writer.logical.is_some());
    let outcome = Publisher::publish_in(*tx, 123, None, Some(7), |tx, seq| {
        // CREATE and INSERT already took two sequences. This handoff publishes
        // the in-transaction column update with the third.
        apply_sql_column_rows(tx, seq)?;
        assert_eq!(seq, 3);
        assert_eq!(
            reader
                .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        tx.column_put([1, 9, 98, 1], b"committed")?;
        Ok(())
    });
    assert!(matches!(outcome, CommitOutcome::Committed(3)));
    assert!(writer.permit.is_some());
    assert!(writer.logical.is_some());
    writer.permit.take();
    writer.logical.take();
    assert_eq!(publisher.resolve(123).unwrap(), Some(3));
    // CREATE and INSERT already published two column sequences. The explicit
    // transaction's UPDATE is the third, observed inside publish_in above.
    assert_eq!((before.read_seq, before.catalog_root), (2, 0));
    assert!(
        before
            .snapshot()
            .column_get([1, 9, 98, 1])
            .unwrap()
            .is_none()
    );
    let after = publisher.read_view().unwrap();
    assert_eq!((after.read_seq, after.catalog_root), (3, 7));
    assert!(after.snapshot().history_time().unwrap().unwrap() > before_history);
    let historical = after
        .snapshot()
        .history_row_at(
            "default.t",
            table_id,
            &crate::storage::row_key("default.t", 1),
            before_history,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Vec<Cell>>(&historical).unwrap(),
        vec![Cell::Int(1), Cell::Int(11)]
    );
    assert_eq!(
        after.snapshot().column_get([1, 9, 98, 1]).unwrap().unwrap(),
        b"committed"
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut reader, "UPDATE t SET v=30 WHERE id=1");
    sql(&mut writer, "BEGIN");
    writer.promote_staged_exclusive().unwrap();
    sql(&mut writer, "UPDATE t SET v=40 WHERE id=1");
    let Some(Transaction::Write(tx)) = writer.transaction.take() else {
        panic!("SQL writer did not retain its native transaction")
    };
    let outcome = Publisher::publish_in(*tx, 124, None, None, |tx, seq| {
        // Stage the in-transaction UPDATE into this publication, then reject
        // the batch so the staged row is discarded with it.
        apply_sql_column_rows(tx, seq)?;
        tx.column_put([1, 9, 98, 4], b"rejected")?;
        Err(std::io::Error::other("injected publication rejection"))
    });
    assert!(matches!(outcome, CommitOutcome::Rejected(_)));
    writer.permit.take();
    writer.logical.take();
    assert_eq!(publisher.resolve(124).unwrap(), None);
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(30)]]
    );
    assert!(
        publisher
            .read_view()
            .unwrap()
            .snapshot()
            .column_get([1, 9, 98, 4])
            .unwrap()
            .is_none()
    );
    drop(before);
    drop(after);
    drop(writer);
    drop(reader);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let publisher = Publisher::open(&engine.db).unwrap();
    assert_eq!(publisher.resolve(123).unwrap(), Some(3));
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(30)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn session_writer_stages_private_fragments_under_both_leases() {
    use crate::column_buffer::{Mutation, PrivateWrites, StagedRow};
    use crate::object_ids::{ColumnIdKind, reserve_column_ids, reserve_column_ids_in};
    use crate::storage::column_format::private_key;
    use std::mem::size_of;

    for (isolation, shared) in [
        (TransactionIsolation::Snapshot, false),
        (TransactionIsolation::ReadCommitted, true),
    ] {
        let path = std::env::temp_dir().join(format!(
            "mors-column-session-stage-{}-{}-{shared}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_with_isolation(&path, isolation).unwrap();
        let publisher = Publisher::open(&engine.db).unwrap();
        if shared {
            reserve_column_ids(&engine.db, ColumnIdKind::Row, 1).unwrap();
        }
        let mut writer = engine.session();
        sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut writer, "INSERT INTO t VALUES(1,10)");
        let before = publisher.read_view().unwrap();
        // This fixture exercises native shared and exclusive leases directly.
        writer.isolation = TransactionIsolation::Snapshot;
        sql(&mut writer, "BEGIN");
        writer.isolation = isolation;
        sql(&mut writer, "UPDATE t SET v=20 WHERE id=1");
        assert_eq!(writer.permit.as_ref().unwrap().shared, shared);
        let Some(Transaction::Write(tx)) = writer.transaction.take() else {
            panic!("missing session writer")
        };
        let owner = *reserve_column_ids_in(&tx, ColumnIdKind::Transaction, 1)
            .unwrap()
            .start();
        let generation = *reserve_column_ids_in(&tx, ColumnIdKind::Generation, 1)
            .unwrap()
            .start();
        let make = || {
            PrivateWrites::new(
                1,
                2,
                owner,
                generation,
                false,
                4,
                4 * size_of::<StagedRow>() + 128,
                4,
                512,
            )
            .unwrap()
        };
        let mutation = |value: &'static [u8]| Mutation {
            row_id: 1,
            sort_key: Box::from(&b""[..]),
            value: Some(Box::from(value)),
        };
        let mut writes = make();
        writes.push_with_expected(mutation(b"first"), None).unwrap();
        let savepoint = writes.savepoint();
        tx.begin_statement().unwrap();
        tx.column_put([1, 9, 98, 98], b"rolled back").unwrap();
        writes
            .push_with_expected(mutation(b"discarded"), None)
            .unwrap();
        writes.stage_in(&tx).unwrap();
        let mut retry = make();
        retry.push_with_expected(mutation(b"first"), None).unwrap();
        retry
            .push_with_expected(mutation(b"discarded"), None)
            .unwrap();
        retry.stage_in(&tx).unwrap();
        assert_eq!(writes.fragments(), retry.fragments());
        let mut conflict = make();
        conflict
            .push_with_expected(mutation(b"different"), None)
            .unwrap();
        assert!(
            conflict
                .stage_in(&tx)
                .unwrap_err()
                .to_string()
                .contains("identity reused")
        );
        tx.end_statement(true).unwrap();
        writes.rollback(savepoint).unwrap();
        assert!(tx.column_get([1, 9, 98, 98]).unwrap().is_none());
        writes.push_with_expected(mutation(b"last"), None).unwrap();
        writes.stage_in(&tx).unwrap();
        let private = private_key(1, 2, owner, generation, 0);
        assert!(before.snapshot().column_get(&private).unwrap().is_none());
        assert!(
            publisher
                .read_view()
                .unwrap()
                .snapshot()
                .column_get([1, 9, 98, 99])
                .unwrap()
                .is_none()
        );
        let staged_view = engine.db.begin_read().unwrap();
        let durable_through = staged_view
            .open_table(FORMAT)
            .unwrap()
            .get("column_last_transaction_id")
            .unwrap()
            .unwrap()
            .value();
        assert!(durable_through >= owner);
        let outcome = Publisher::publish_in(*tx, owner, None, None, |tx, _seq| {
            let mut rows = Vec::new();
            for reference in writes.fragments() {
                let bytes = staged_view
                    .column_get_bounded(reference.key(), reference.bytes)?
                    .ok_or_else(|| std::io::Error::other("missing private fragment"))?;
                crate::column_buffer::visit_fragment(&bytes, reference, |row| rows.push(row))?;
            }
            rows.extend(writes.buffer.rows.iter().cloned());
            rows.sort_unstable_by_key(|row| (row.mutation.row_id, row.sequence));
            rows.dedup_by(|later, first| {
                if later.mutation.row_id == first.mutation.row_id {
                    std::mem::swap(later, first);
                    true
                } else {
                    false
                }
            });
            for row in &rows {
                if let Some(value) = row.mutation.value.as_deref() {
                    tx.column_put([1, 9, 98, 99], value)?;
                }
            }
            Ok(())
        });
        assert!(matches!(outcome, CommitOutcome::Committed(_)));
        writer.permit.take();
        writer.logical.take();
        assert!(
            before
                .snapshot()
                .column_get([1, 9, 98, 99])
                .unwrap()
                .is_none()
        );
        assert_eq!(
            publisher
                .read_view()
                .unwrap()
                .snapshot()
                .column_get([1, 9, 98, 99])
                .unwrap(),
            Some(b"last".to_vec())
        );
        drop(staged_view);
        drop(before);
        drop(writer);
        drop(engine);
        let engine = Engine::open_with_isolation(&path, isolation).unwrap();
        assert!(
            engine
                .db
                .begin_read()
                .unwrap()
                .column_get(private)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            engine
                .db
                .begin_read()
                .unwrap()
                .column_get([1, 9, 98, 99])
                .unwrap(),
            Some(b"last".to_vec())
        );
        // Reopen skips the unused part of the durable transaction ID window.
        let first_after_reopen = durable_through + 1;
        assert_eq!(
            reserve_column_ids(&engine.db, ColumnIdKind::Transaction, 1).unwrap(),
            first_after_reopen..=first_after_reopen
        );
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

fn round12_seal_int_rows(engine: &Engine, ids: &[i64]) {
    seal_int_rows(engine, "default.t", ids);
}

#[test]
fn staged_commit_relocates_after_seal_without_native_permit() {
    let path = std::env::temp_dir().join(format!(
        "mors-staged-seal-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    if let Some(maintenance) = &engine.column_maintenance {
        maintenance.stop_for_test();
    }
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=11 WHERE id=1");
    assert!(matches!(session.transaction, Some(Transaction::Staged(_))));
    assert!(session.permit.is_none());
    sql(&mut session, "SELECT id FROM t WHERE id=2 FOR UPDATE");
    assert!(session.permit.is_none());
    round12_seal_int_rows(&engine, &[1, 2]);
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(11)], vec![Cell::Int(20)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn staged_unknown_commit_stops_before_waiter_can_proceed() {
    let path = std::env::temp_dir().join(format!(
        "mors-staged-unknown-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1");
    let other = engine.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut session = other.session();
        sql(&mut session, "SET lock_wait_timeout=5");
        started_tx.send(()).unwrap();
        done_tx
            .send(session.execute("UPDATE t SET v=12 WHERE id=1", &[], false))
            .unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(200)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    crate::rocks::TEST_UNKNOWN_RETAINED.with(|observed| observed.set(false));
    assert!(writer.execute("COMMIT", &[], false).unwrap_err().fatal);
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(crate::rocks::TEST_UNKNOWN_RETAINED.with(|observed| observed.get()));
    assert!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_err()
    );
    waiter.join().unwrap();
    drop(writer);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn seal_int_rows(engine: &Engine, name: &str, ids: &[i64]) {
    seal_int_rows_with_scope(engine, name, ids, None);
}

fn seal_int_rows_with_scope(engine: &Engine, name: &str, ids: &[i64], scope: Option<u64>) {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(name).unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let versions = ids
        .iter()
        .map(|id| {
            let key =
                column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(*id)).unwrap();
            column_layout::lookup(
                &read,
                0,
                schema.id.unwrap(),
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap()
        })
        .collect::<Vec<_>>();
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        schema.id.unwrap(),
        reserve(ColumnIdKind::Block),
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 100,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    let transaction = reserve(ColumnIdKind::Transaction);
    let generation = scope.unwrap_or_else(|| reserve(ColumnIdKind::Generation));
    assert!(matches!(
        column_layout::publish_seal(
            engine.db.begin_write().unwrap(),
            transaction,
            generation,
            candidate
        ),
        CommitOutcome::Committed(_)
    ));
}

#[test]
fn column_sql_point_directory_get_for_text_and_prepared() {
    use crate::storage::{column_catalog, column_layout};
    let path = std::env::temp_dir().join(format!(
        "mors-point-directory-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let scope = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, c CHAR(120), pad CHAR(60))",
    );
    for id in 1..=4 {
        sql(
            &mut session,
            &format!("INSERT INTO t VALUES ({id},{},'c','pad')", id * 10),
        );
        if id <= 3 {
            seal_int_rows_with_scope(&engine, "default.t", &[id], Some(scope));
        }
    }
    session
        .execute("SELECT k FROM t WHERE id = ?", &[], true)
        .unwrap();
    for (statement, params, expected) in [
        ("SELECT k FROM t WHERE id = 1", vec![], 10),
        ("SELECT k FROM t WHERE id = 3", vec![], 30),
        ("SELECT k FROM t WHERE id = ?", vec![Cell::Int(3)], 30),
    ] {
        column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
        column_layout::POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().clear());
        crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
        assert_eq!(
            session.execute(statement, &params, false).unwrap().rows,
            vec![vec![Cell::Int(expected)]]
        );
        assert_eq!(
            column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
            (1, 0)
        );
        column_layout::POINT_COLUMN_TRACE.with(|trace| assert_eq!(&*trace.borrow(), &[0, 1, 2, 3]));
        crate::storage::COLUMN_BATCH_TRACE.with(|trace| assert!(trace.borrow().is_none()));
    }
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let table = {
        let _access = view.column_access();
        view.schema("default.t").unwrap().id.unwrap()
    };
    let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table).unwrap();
    let blocks = catalog.block_pages().next_page(4).unwrap();
    assert_eq!(blocks.len(), 3);
    let block_id = blocks.last().unwrap().block_id;
    drop(snapshot);
    for (count, indexed) in [(0, 0), (3, 3)] {
        let tx = engine.db.begin_write().unwrap();
        column_catalog::set_head_counts_for_test(&tx, 0, table, count, indexed).unwrap();
        tx.commit().unwrap();
        let snapshot = engine.db.begin_read().unwrap();
        let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table).unwrap();
        assert_eq!(
            catalog.block_by_id(block_id).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        drop(snapshot);
    }
    let tx = engine.db.begin_write().unwrap();
    column_catalog::set_head_counts_for_test(&tx, 0, table, 3, 0).unwrap();
    tx.commit().unwrap();
    column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
    assert_eq!(
        sql(&mut session, "SELECT k FROM t WHERE id=4").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert!(
        sql(&mut session, "SELECT k FROM t WHERE id=99")
            .rows
            .is_empty()
    );
    assert_eq!(
        column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
        (0, 0)
    );
    sql(&mut session, "DELETE FROM t WHERE id=3");
    column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
    assert!(
        sql(&mut session, "SELECT k FROM t WHERE id=3")
            .rows
            .is_empty()
    );
    assert_eq!(
        column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
        (0, 0)
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_point_directory_rejects_empty_head() {
    use crate::storage::column_catalog;
    let path = std::env::temp_dir().join(format!(
        "mors-point-empty-directory-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let scope = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    for id in 1..=3 {
        sql(
            &mut session,
            &format!("INSERT INTO t VALUES ({id},{})", id * 10),
        );
        seal_int_rows_with_scope(&engine, "default.t", &[id], Some(scope));
    }
    assert_eq!(
        sql(&mut session, "SELECT k FROM t WHERE id = 3").rows,
        vec![vec![Cell::Int(30)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let table = {
        let _access = view.column_access();
        view.schema("default.t").unwrap().id.unwrap()
    };
    let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table).unwrap();
    assert_eq!(catalog.block_count, 3);
    let block_id = catalog
        .block_pages()
        .next_page(4)
        .unwrap()
        .last()
        .unwrap()
        .block_id;
    drop(snapshot);
    let tx = engine.db.begin_write().unwrap();
    column_catalog::set_head_counts_for_test(&tx, 0, table, 0, 0).unwrap();
    tx.commit().unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        column_catalog::catalog_snapshot(&snapshot, 0, table)
            .unwrap()
            .block_by_id(block_id)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData
    );
    drop(snapshot);
    let error = session
        .execute("SELECT k FROM t WHERE id = 3", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1105);
    assert!(
        error.message.contains("block reference in empty directory"),
        "{error:?}"
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round12_autoincrement_recovery_and_load() {
    let path = std::env::temp_dir().join(format!(
        "mors-r12-auto-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id BIGINT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(32))",
    );
    sql(&mut session, "INSERT INTO t(v) VALUES('a'),('b')");
    sql(
        &mut session,
        "INSERT INTO t VALUES(10,'ten'),(NULL,'eleven'),(0,'twelve')",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(10)],
            vec![Cell::Int(11)],
            vec![Cell::Int(12)]
        ]
    );
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES(10,'duplicate')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "SAVEPOINT s");
    sql(&mut session, "INSERT INTO t(v) VALUES('rolled')");
    sql(&mut session, "ROLLBACK TO SAVEPOINT s");
    sql(&mut session, "COMMIT");
    round12_seal_int_rows(&engine, &[1, 2]);
    sql(&mut session, "INSERT INTO t(v) VALUES('after seal')");
    sql(&mut session, "BEGIN");
    session
        .execute_local(
            "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','",
            Box::new(std::io::Cursor::new(b"0,load\n")),
        )
        .unwrap();
    sql(&mut session, "COMMIT");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t(v) VALUES('rollback')");
    sql(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "INSERT INTO t(v) VALUES('reopened')");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(8)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM t WHERE v='rolled' OR v='rollback'"
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut session,
        "CREATE TABLE u(id INT UNSIGNED AUTO_INCREMENT, k VARCHAR(8), PRIMARY KEY(id,k))",
    );
    sql(&mut session, "INSERT INTO u(k) VALUES('x'),('y')");
    sql(&mut session, "TRUNCATE TABLE u");
    sql(&mut session, "INSERT INTO u(k) VALUES('x'),('y')");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM u WHERE id=1").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM u").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(
        &mut session,
        "CREATE TABLE exhaustion(id BIGINT UNSIGNED PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(
        &mut session,
        "INSERT INTO exhaustion VALUES(18446744073709551615)",
    );
    assert_eq!(
        session
            .execute("INSERT INTO exhaustion VALUES(NULL)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round12_pk_update_cold_spill_and_ddl_guards() {
    let path = std::env::temp_dir().join(format!(
        "mors-r12-pk-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40),(5,50),(6,60)",
    );
    round12_seal_int_rows(&engine, &[1, 2, 3]);
    let fk_statement = "ALTER TABLE t ADD CONSTRAINT fk FOREIGN KEY (v) REFERENCES t(id)";
    let fk_error = s.execute(fk_statement, &[], false).unwrap_err();
    assert_eq!(fk_error.code, 1452, "{fk_statement}: {fk_error:?}");
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t ADD COLUMN z INT");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE z IS NULL").rows,
        vec![vec![Cell::Int(6)]]
    );
    sql(&mut s, "ROLLBACK");
    assert!(s.execute("SELECT z FROM t", &[], false).is_err());
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t RENAME COLUMN v TO z");
    assert_eq!(
        sql(&mut s, "SELECT z FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(s.execute("SELECT v FROM t", &[], false).is_err());
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "UPDATE t SET id=id+1");
    sql(&mut s, "UPDATE t SET id=9-id WHERE id=2 OR id=7");
    sql(&mut s, "UPDATE t SET id=9-id WHERE id=2 OR id=7");
    assert!(sql(&mut s, "SELECT v FROM t WHERE id=1").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        s.execute("UPDATE t SET id=7 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*),SUM(v) FROM t").rows,
        vec![vec![Cell::Int(6), Cell::Int(210)]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET id=20 WHERE id=2");
    assert_eq!(
        s.execute("UPDATE t SET id=7 WHERE id=20", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=20").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "SAVEPOINT s");
    sql(&mut s, "UPDATE t SET id=id+100");
    let Some(Transaction::Write(tx)) = s.transaction.as_ref() else {
        panic!("missing transaction")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 2);
    sql(&mut s, "ROLLBACK TO SAVEPOINT s");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=20").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "UPDATE t SET id=21 WHERE id=20");
    sql(&mut s, "ROLLBACK");
    sql(
        &mut s,
        "CREATE TABLE c(a VARCHAR(10), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut s, "INSERT INTO c VALUES('x',1,10),('x',2,20)");
    sql(&mut s, "UPDATE c SET b=b+1");
    assert_eq!(
        sql(&mut s, "SELECT v FROM c WHERE a='x' AND b=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert!(sql(&mut s, "SELECT v FROM t WHERE id=1").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*),SUM(v) FROM t").rows,
        vec![vec![Cell::Int(6), Cell::Int(210)]]
    );
    assert!(
        sql(&mut s, "SELECT v FROM c WHERE a='x' AND b=1")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM c WHERE a='x' AND b=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "DROP TABLE t");
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_secondary_indexes_transactions_and_backfill() {
    let path = std::env::temp_dir().join(format!(
        "mors-r13-index-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, u INT, INDEX idx_v(v), UNIQUE KEY uq_u(u))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES (1,10,1),(2,20,2),(3,30,NULL),(4,40,NULL),(5,50,5)",
    );
    round12_seal_int_rows(&engine, &[1, 2]);
    assert_eq!(
        s.execute("INSERT INTO t VALUES (6,60,1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("UPDATE t SET u=1 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "SAVEPOINT a");
    sql(&mut s, "UPDATE t SET id=11, v=99 WHERE id=1");
    sql(
        &mut s,
        "INSERT INTO t VALUES (6,60,6),(7,70,7),(8,80,8),(9,90,9),(10,100,10)",
    );
    let Some(Transaction::Write(tx)) = s.transaction.as_ref() else {
        panic!("missing writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 1);
    sql(&mut s, "ROLLBACK TO SAVEPOINT a");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "COMMIT");
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "INSERT INTO t VALUES (6,60,6),(7,70,7),(8,80,8),(9,90,9),(10,100,10)",
    );
    sql(&mut s, "CREATE UNIQUE INDEX private_idx ON t(v)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES (11,60,11)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "CREATE UNIQUE INDEX uq_v ON t(v)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES (6,10,6)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP INDEX uq_v ON t");
    sql(&mut s, "UPDATE t SET id=11, v=99 WHERE id=1");
    sql(&mut s, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE v=99").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "TRUNCATE TABLE t");
    sql(&mut s, "INSERT INTO t VALUES (1,10,1)");
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_sysbench_index_lifecycle_and_snapshot() {
    let path = std::env::temp_dir().join(format!(
        "mors-r13-sb-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    let mut rr = engine.session();
    let mut rc = engine.session();
    sql(
        &mut s,
        "CREATE TABLE sbtest(id INT PRIMARY KEY AUTO_INCREMENT, k INT NOT NULL, c VARCHAR(120) NOT NULL, pad VARCHAR(60) NOT NULL, INDEX k_1(k))",
    );
    sql(
        &mut s,
        "INSERT INTO sbtest(k,c,pad) VALUES (10,'a','p'),(20,'b','p'),(10,'c','p'),(30,'d','p'),(40,'e','p'),(50,'f','p')",
    );
    seal_int_rows(&engine, "default.sbtest", &[1, 2, 3]);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT COUNT(*) FROM sbtest a JOIN sbtest b ON a.id=b.id WHERE a.k=10"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "BEGIN");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(
        &mut rc,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut rc, "BEGIN");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE sbtest SET k=99 WHERE k=10");
    sql(&mut s, "UPDATE sbtest SET id=11 WHERE id=1");
    sql(&mut s, "SAVEPOINT a");
    sql(&mut s, "DELETE FROM sbtest WHERE k=99");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut s, "ROLLBACK TO SAVEPOINT a");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "COMMIT");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut rc, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "COMMIT");
    sql(&mut rc, "COMMIT");
    sql(&mut s, "BEGIN");
    sql(&mut s, "DELETE FROM sbtest WHERE k=99");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "BEGIN");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "TRUNCATE TABLE sbtest");
    sql(&mut s, "INSERT INTO sbtest(k,c,pad) VALUES (10,'z','p')");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "COMMIT");
    assert_eq!(
        sql(&mut s, "SELECT id FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(rr);
    drop(rc);
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT id FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_unique_backfill_drop_and_physical_cleanup() {
    use crate::kv::TableDefinition;
    let path = std::env::temp_dir().join(format!(
        "mors-r13-ddl-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE DATABASE d");
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ab(a,b))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,1,1),(2,2,1),(3,NULL,1),(4,NULL,1),(5,1,2)",
    );
    round12_seal_int_rows(&engine, &[1, 2]);
    assert_eq!(
        s.execute("INSERT INTO t VALUES(6,1,1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("CREATE UNIQUE INDEX bad ON t(b)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "CREATE INDEX ix_b ON t(b)");
    sql(&mut s, "DROP INDEX ix_b ON t");
    sql(
        &mut s,
        "CREATE TABLE d.u(id INT PRIMARY KEY, v INT, INDEX ix(v))",
    );
    sql(&mut s, "INSERT INTO d.u VALUES(1,1)");
    sql(&mut s, "DROP DATABASE d");
    sql(&mut s, "DROP TABLE t");
    let snap = engine.db.begin_read().unwrap();
    let indexes = snap
        .open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
        .unwrap();
    assert_eq!(
        indexes.range("default.t/".."default.t0").unwrap().count(),
        0
    );
    assert_eq!(indexes.range("d.".."d/").unwrap().count(), 0);
    drop(indexes);
    drop(snap);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_prefix_load_and_statement_rollback() {
    use crate::kv::TableDefinition;
    let path = std::env::temp_dir().join(format!(
        "mors-r13-load-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, u VARCHAR(20), INDEX ix_v(v), UNIQUE KEY uq_u(u(3)))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,1,'abcd'),(2,2,'defg')");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(3,3,'abcz')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "BEGIN");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    let failed = s.execute_local(
        load,
        Box::new(std::io::Cursor::new(
            b"3,3,ghi\n4,4,jkl\n5,5,mno\n6,6,pqr\n7,7,stu\n8,8,abcZ\n",
        )),
    );
    assert_eq!(failed.unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE v=3").rows,
        vec![vec![Cell::Int(0)]]
    );
    s.execute_local(
        load,
        Box::new(std::io::Cursor::new(
            b"3,3,ghi\n4,4,jkl\n5,5,mno\n6,6,pqr\n7,7,stu\n",
        )),
    )
    .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE v=7").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "SAVEPOINT a");
    assert_eq!(
        s.execute("UPDATE t SET id=2 WHERE v=7", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE v=7").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut s, "ROLLBACK TO SAVEPOINT a");
    sql(&mut s, "COMMIT");
    let snap = engine.db.begin_read().unwrap();
    assert_eq!(
        snap.open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
            .unwrap()
            .range("default.t/ix_v/".."default.t/ix_v/\x7f")
            .unwrap()
            .count(),
        7
    );
    drop(snap);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

// Seal explicitly selected SQL primary keys so every assertion observes real
// published RocksDB catalog metadata and immutable column objects.
fn round14_seal(engine: &Engine, name: &str, keys: &[Vec<Cell>], generation: u64) -> u64 {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema(name).unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let kinds = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect::<Vec<_>>();
    let versions = keys
        .iter()
        .map(|values| {
            let key = column_format::sort_key(&kinds, values).unwrap();
            column_layout::lookup(
                &read,
                0,
                schema.id.unwrap(),
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap()
        })
        .collect::<Vec<_>>();
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        schema.id.unwrap(),
        block,
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 100,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    let transaction = reserve(ColumnIdKind::Transaction);
    assert!(matches!(
        column_layout::publish_seal(
            engine.db.begin_write().unwrap(),
            transaction,
            generation,
            candidate
        ),
        CommitOutcome::Committed(_)
    ));
    block
}

fn round14_trace() -> (Vec<u64>, usize) {
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
        let trace = slot.borrow();
        let trace = trace.as_ref().expect("column scan trace");
        (trace.blocks.clone(), trace.column_bytes)
    })
}

#[test]
fn column_round14_sql_pruning_and_error_semantics() {
    let path = std::env::temp_dir().join(format!(
        "mors-r14-prune-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, d DATE, k INT, v INT, s VARCHAR(20), n INT, x DECIMAL(10,2))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,'2024-01-01',10,1,'alpha',NULL,-10.50),(2,'2024-02-01',10,2,'zulu',NULL,-2.10),(3,'2025-06-01',20,3,'target',7,1.00),(4,'2025-07-01',30,4,'target',8,1.00),(5,'2025-08-01',80,5,'zzzz',9,2.00),(6,'2025-09-01',90,6,'zzzz',10,3.00)",
    );
    let generation = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let blocks = [[1, 2], [3, 4], [5, 6]].map(|ids| {
        round14_seal(
            &engine,
            "default.t",
            &ids.map(|id| vec![Cell::Int(id)]),
            generation,
        )
    });
    sql(&mut session, "SELECT id,s FROM t");
    let (all, baseline) = round14_trace();
    assert_eq!(all, blocks);
    let rows = sql(
        &mut session,
        "SELECT id,s FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50",
    )
    .rows;
    assert_eq!(
        rows,
        vec![
            vec![Cell::Int(3), Cell::Text("target".into())],
            vec![Cell::Int(4), Cell::Text("target".into())]
        ]
    );
    let (selected, bytes) = round14_trace();
    assert_eq!(selected, vec![blocks[1]]);
    assert!(bytes < baseline);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE d = DATE '2025-06-01'").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d BETWEEN '2025-01-01' AND '2025-12-31' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(7)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE s='middle'").rows,
        Vec::<Vec<Cell>>::new()
    );
    assert!(
        round14_trace().0.is_empty(),
        "Bloom must reject a gap within alpha..zulu"
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE n IS NULL")
            .rows
            .len(),
        2
    );
    assert_eq!(round14_trace().0, vec![blocks[0]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE n IS NOT NULL")
            .rows
            .len(),
        4
    );
    assert_eq!(round14_trace().0, vec![blocks[1], blocks[2]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE x = 1.0")
            .rows
            .len(),
        2
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE x >= -2.1 AND x <= 1.00"
        )
        .rows
        .len(),
        3
    );
    sql(
        &mut session,
        "UPDATE t SET d='2025-05-01', k=10, n=1 WHERE id=1",
    );
    sql(&mut session, "UPDATE t SET n=NULL WHERE id=3");
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(8)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE n IS NULL")
            .rows
            .len(),
        2
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT INTO t VALUES (7,'2025-10-01',25,7,'target',NULL,1.00)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE k >= 20 AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(14)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(15)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "UPDATE t SET k=1 WHERE id=5");
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut session, "ROLLBACK");
    // Use an operation that always errors in this engine, independently of sql_mode.
    assert!(
        session
            .execute("SELECT id FROM t WHERE d='bad' AND k=999", &[], false)
            .is_err()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round14_composite_prefix_prunes_blocks_and_keeps_hot_rows() {
    let path = std::env::temp_dir().join(format!(
        "mors-r14-prefix-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a VARCHAR(20), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES ('a',1,10),('m',1,20),('z',1,30)",
    );
    let generation = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let blocks = ["a", "m", "z"].map(|a| {
        round14_seal(
            &engine,
            "default.t",
            &[vec![Cell::Text(a.into()), Cell::Int(1)]],
            generation,
        )
    });
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='m'").rows,
        vec![vec![Cell::Int(1), Cell::Int(20)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "UPDATE t SET v=21 WHERE a='m' AND b=1");
    sql(&mut session, "INSERT INTO t VALUES ('m',2,22)");
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='m'")
            .rows
            .len(),
        2
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES ('m',3,23)");
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='m'")
            .rows
            .len(),
        3
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round14_temporal_and_narrow_integer_pruning() {
    let path = std::env::temp_dir().join(format!(
        "mors-r14-temporal-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, dt DATETIME, ts TIMESTAMP, tm TIME, k TINYINT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,'2024-01-01 00:00:00','2024-01-01 00:00:00','10:00:00',1),(2,'2025-06-01 00:00:00','2025-06-01 00:00:00','12:00:00',2),(3,'2027-01-01 00:00:00','2027-01-01 00:00:00','13:00:00',3)",
    );
    let generation = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let blocks =
        [1, 2, 3].map(|id| round14_seal(&engine, "default.t", &[vec![Cell::Int(id)]], generation));
    let rows = sql(&mut session, "SELECT id FROM t WHERE dt >= '2025-01-01 00:00:00' AND ts < '2026-01-01 00:00:00' AND tm >= '12:00:00' AND k < 3").rows;
    assert_eq!(rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_append_scan_reads_only_needed_fragments() {
    let path = r17b_test_path("private-append-scan");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT,b INT,c VARCHAR(20))");
    sql(&mut writer, "INSERT INTO t VALUES(0,0,'committed')");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(-1,-1,'previous')");
    sql(&mut writer, "SAVEPOINT s");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO t SELECT *,*,'valid' FROM generate_series(1,48) g",
        )
        .affected,
        48,
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("expected native writer")
    };
    let fragments = tx.sql_private_fragment_count_for_test();
    assert!(fragments >= 4);
    WriteTransaction::take_sql_merge_reads_for_test();
    let limit = sql(&mut writer, "SELECT a FROM t WHERE a > 0 LIMIT 1").rows;
    assert!(matches!(&limit[..], [r] if matches!(r[..], [Cell::Int(1..=48)])));
    let limited_reads = WriteTransaction::take_sql_merge_reads_for_test();
    let count = "SELECT COUNT(*) FROM t";
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(50)]]);
    let count_reads = WriteTransaction::take_sql_merge_reads_for_test();
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut writer, "ROLLBACK TO SAVEPOINT s");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO t SELECT *,*,'valid' FROM generate_series(1,48) g",
        )
        .affected,
        48,
    );
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a = 1 LIMIT 1").affected,
        1
    );
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(49)]]);
    assert!(
        sql(&mut writer, "SELECT a FROM t WHERE a = 1")
            .rows
            .is_empty()
    );
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut writer, "ROLLBACK");
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(1)]]);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(
        limited_reads, 1,
        "LIMIT should end within the first fragment"
    );
    assert_eq!(
        count_reads, fragments,
        "one read per fragment for a full scan"
    );
}

#[test]
fn staged_column_update_resolves_one_lineage_per_target() {
    let path = r17b_test_path("staged-update-lineage");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(id INT PRIMARY KEY, b INT NOT NULL, UNIQUE KEY kb(b))",
    );
    sql(
        &mut writer,
        "INSERT INTO t SELECT *,* FROM generate_series(1,128) g",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(129,129)");
    assert!(matches!(
        writer.transaction.as_ref(),
        Some(Transaction::Staged(_))
    ));
    crate::write::take_staged_lineage_probes_for_test();
    assert_eq!(sql(&mut writer, "UPDATE t SET b=b+1000").affected, 129);
    let probes = crate::write::take_staged_lineage_probes_for_test();
    let totals = "SELECT COUNT(*), SUM(id), MIN(b), MAX(b) FROM t";
    let before = vec![vec![
        Cell::Int(128),
        Cell::Int(8256),
        Cell::Int(1),
        Cell::Int(128),
    ]];
    let changed = vec![vec![
        Cell::Int(129),
        Cell::Int(8385),
        Cell::Int(1001),
        Cell::Int(1129),
    ]];
    let scan = |session: &mut Session, statement| sql(session, statement).rows;
    assert_eq!(scan(&mut writer, totals), changed);
    assert_eq!(scan(&mut reader, totals), before);
    assert_eq!(
        scan(&mut writer, "SELECT id FROM t WHERE b=1129"),
        vec![vec![Cell::Int(129)]]
    );
    sql(&mut writer, "SAVEPOINT moved");
    assert_eq!(
        sql(&mut writer, "UPDATE t SET id=id+1000 WHERE id IN (1,129)").affected,
        2
    );
    assert_eq!(
        scan(&mut writer, "SELECT id FROM t WHERE b=1129"),
        vec![vec![Cell::Int(1129)]]
    );
    assert_eq!(
        writer
            .execute("UPDATE t SET b=1002 WHERE id=1129", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        scan(&mut writer, "SELECT id FROM t WHERE b=1129"),
        vec![vec![Cell::Int(1129)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT moved");
    assert_eq!(scan(&mut writer, totals), changed);
    assert_eq!(scan(&mut reader, totals), before);
    sql(&mut writer, "COMMIT");
    assert_eq!(scan(&mut reader, totals), changed);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(probes, 129, "one lineage probe per target");
}

#[test]
fn column_private_scan_merges_only_sparse_overrides() {
    let path = r17b_test_path("private-sparse-scan");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT,b INT,c VARCHAR(20))");
    sql(&mut writer, "INSERT INTO t VALUES(0,0,'committed')");
    sql(&mut writer, "BEGIN");
    let insert = "INSERT INTO t SELECT *,*,'private' FROM generate_series(1,97) g";
    assert_eq!(sql(&mut writer, insert).affected, 97);
    sql(&mut writer, "SAVEPOINT prefix");
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a = 1 LIMIT 1").affected,
        1
    );
    assert_eq!(
        sql(&mut writer, "UPDATE t SET b = -7 WHERE a = 2").affected,
        1
    );
    assert_eq!(
        sql(&mut writer, "UPDATE t SET b = -1 WHERE a = 0").affected,
        1
    );
    sql(&mut writer, "INSERT INTO t VALUES(98,98,'suffix')");
    let aggregate = "SELECT COUNT(*), SUM(b), MIN(b), MAX(b) FROM t";
    let previous = WriteTransaction::set_sql_merge_bytes_for_test(1024);
    let actual = writer.execute(aggregate, &[], false);
    WriteTransaction::set_sql_merge_bytes_for_test(previous);
    assert_eq!(
        actual
            .expect("small version budget covers sparse overrides")
            .rows,
        vec![vec![
            Cell::Int(98),
            Cell::Int(4840),
            Cell::Int(-7),
            Cell::Int(98)
        ]],
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*), MIN(b), MAX(b) FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(0), Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT a,b FROM t WHERE a <= 2 ORDER BY a").rows,
        vec![
            vec![Cell::Int(0), Cell::Int(-1)],
            vec![Cell::Int(2), Cell::Int(-7)]
        ]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT prefix");
    sql(&mut writer, "INSERT INTO t VALUES(99,99,'after rollback')");
    assert_eq!(
        sql(&mut writer, aggregate).rows,
        vec![vec![
            Cell::Int(99),
            Cell::Int(4852),
            Cell::Int(0),
            Cell::Int(99)
        ]]
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, aggregate).rows,
        vec![vec![
            Cell::Int(99),
            Cell::Int(4852),
            Cell::Int(0),
            Cell::Int(99)
        ]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_merge_budget_keeps_both_sessions_live() {
    let path = r17b_test_path("private-merge-budget");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT)");
    sql(&mut writer, "INSERT INTO t VALUES(0)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t SELECT * FROM generate_series(1,48) g",
    );
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a BETWEEN 1 AND 8 LIMIT 8").affected,
        8
    );
    let count = "SELECT COUNT(*) FROM t";
    let previous = WriteTransaction::set_sql_merge_bytes_for_test(256);
    let result = writer.execute(count, &[], false);
    WriteTransaction::set_sql_merge_bytes_for_test(previous);
    let error = result.unwrap_err();
    let writer_count = writer.execute(count, &[], false);
    let before = reader.execute(count, &[], false);
    let rollback = writer.execute("ROLLBACK", &[], false);
    let after = reader.execute(count, &[], false);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!((error.code, error.state), (1037, "HY001"), "{error:?}");
    assert_eq!(writer_count.unwrap().rows, vec![vec![Cell::Int(41)]]);
    assert_eq!(before.unwrap().rows, vec![vec![Cell::Int(1)]]);
    rollback.unwrap();
    assert_eq!(after.unwrap().rows, vec![vec![Cell::Int(1)]]);
}

#[test]
fn column_append_scan_rejects_corrupted_fragment() {
    let path = r17b_test_path("private-append-corrupt");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t SELECT * FROM generate_series(1,48) g",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("expected native writer")
    };
    assert!(tx.column_appends_only());
    tx.corrupt_sql_private_for_test().unwrap();
    let error = writer
        .execute("SELECT COUNT(*) FROM t", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1105);
    assert!(
        error.fatal && error.message.contains("checksum"),
        "{error:?}"
    );
    drop(writer);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]],
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_composite_insert_reuses_statement_lookup_catalog() {
    use crate::storage::column_layout::take_primary_lookup_catalog_reads;

    let path = std::env::temp_dir().join(format!(
        "mors-column-chk-statement-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(a INT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut writer, "INSERT INTO t VALUES(5,0,-1)");
    sql(&mut writer, "BEGIN");
    take_primary_lookup_catalog_reads();
    let insert = "INSERT INTO t SELECT 5, result, result % 7 FROM generate_series(1,48) g";
    let reply = sql(&mut writer, insert);
    assert_eq!(reply.affected, 48);
    assert_eq!(
        take_primary_lookup_catalog_reads(),
        1,
        "one catalog per statement"
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut writer, "SAVEPOINT before_duplicate");
    let err = writer
        .execute("INSERT INTO t VALUES(5,49,1),(5,0,99)", &[], false)
        .unwrap_err();
    assert_eq!(err.code, 1062);
    assert!(
        sql(&mut writer, "SELECT v FROM t WHERE a=5 AND b=49")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE a=5 AND b=48").rows,
        vec![vec![Cell::Int(6)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT before_duplicate");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(49)]]
    );
    take_primary_lookup_catalog_reads();
    sql(
        &mut writer,
        "INSERT INTO t SELECT 6, result, result FROM generate_series(1,48) g",
    );
    assert_eq!(
        take_primary_lookup_catalog_reads(),
        1,
        "next statement uses its own catalog"
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(97)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_large_composite_commit_reuses_private_merge_plan() {
    crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(4096);
    let path = std::env::temp_dir().join(format!(
        "mors-composite-merge-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a BIGINT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut session, "BEGIN");
    let input = (1..=23_000)
        .map(|n| format!("1,{n},{n}\n"))
        .collect::<String>();
    session
        .execute_local(
            "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','",
            Box::new(std::io::Cursor::new(input)),
        )
        .unwrap();
    sql(&mut session, "SAVEPOINT s");
    sql(&mut session, "UPDATE t SET v=99 WHERE a=1 AND b=10");
    sql(&mut session, "DELETE FROM t WHERE a=1 AND b=11");
    let later = (23_001..=25_000)
        .map(|n| format!("1,{n},{n}\n"))
        .collect::<String>();
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    session
        .execute_local(load, Box::new(std::io::Cursor::new(later.clone())))
        .unwrap();
    sql(&mut session, "ROLLBACK TO SAVEPOINT s");
    session
        .execute_local(load, Box::new(std::io::Cursor::new(later)))
        .unwrap();
    sql(&mut session, "UPDATE t SET b=25001 WHERE a=1 AND b=1");
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES(1,2,999)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    let fragments = tx.sql_private_fragment_count_for_test();
    assert!(fragments >= 6);
    crate::rocks::WriteTransaction::take_sql_merge_reads_for_test();
    let mut visited = 0;
    let mut tombstones = 0;
    tx.for_each_column_row(|_, _, _, row| {
        if row.row.is_some() {
            visited += 1;
        } else {
            tombstones += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(visited, 25_000);
    assert_eq!(tombstones, 1);
    assert_eq!(
        crate::rocks::WriteTransaction::take_sql_merge_reads_for_test(),
        2 * fragments
    );
    crate::storage::column_layout::take_row_publish_metadata_ops();
    sql(&mut session, "COMMIT");
    assert_eq!(
        crate::storage::column_layout::take_row_publish_metadata_ops(),
        [1, 1, 1, 1, 1],
        "one token lock, format read, marker read, marker write and token write per table run"
    );
    assert_eq!(
        crate::rocks::WriteTransaction::take_sql_merge_reads_for_test(),
        2 * fragments
    );
    let rows = sql(&mut session, "SELECT a,b,v FROM t ORDER BY b").rows;
    assert_eq!(rows.len(), 25_000);
    for (i, row) in rows.iter().enumerate() {
        let b = i as i64 + 2;
        let value = if b == 25_001 { 1 } else { b };
        assert_eq!(row, &vec![Cell::Int(1), Cell::Int(b), Cell::Int(value)]);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(4);
}

#[test]
fn column_private_merge_same_row_moves_keys_across_fragments() {
    let path = std::env::temp_dir().join(format!(
        "mors-private-move-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let tx = engine.db.begin_write().unwrap();
    let stage = |key: &[u8], value: Option<i64>| {
        tx.stage_column_row(
            1,
            2,
            3,
            crate::rocks::ColumnRowMutation {
                row_id: 42,
                expected: Some(7),
                sort_key: key.to_vec(),
                row: value.map(|v| vec![Cell::Int(v)]),
            },
        )
        .unwrap();
    };
    stage(b"a", Some(1));
    stage(b"z", None);
    stage(b"x", Some(2));
    stage(b"y", Some(3));
    assert_eq!(tx.sql_private_fragment_count_for_test(), 1);
    tx.sql_savepoint("s".into()).unwrap();
    stage(b"a", Some(4));
    stage(b"b", None);
    stage(b"c", Some(5));
    stage(b"d", Some(6));
    assert_eq!(tx.sql_private_fragment_count_for_test(), 2);
    assert!(tx.sql_rollback_to("s").unwrap());
    stage(b"b", Some(7));
    let mut rows = Vec::new();
    tx.for_each_column_row(|_, _, _, row| {
        rows.push(row);
        Ok(())
    })
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].sort_key, b"b");
    assert_eq!(rows[0].row, Some(vec![Cell::Int(7)]));
    assert_eq!(rows[0].expected, Some(7));
    drop(tx);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn r17b_test_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mors-r17b-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn r17b_count_prefix(snapshot: &crate::kv::ReadTransaction, prefix: &[u8]) -> usize {
    let mut start = prefix.to_vec();
    let mut count = 0usize;
    loop {
        let page: Vec<_> = snapshot
            .column_page(prefix, &start, 256)
            .unwrap()
            .collect::<std::io::Result<_>>()
            .unwrap();
        if page.is_empty() {
            break;
        }
        count += page.len();
        start = page.last().unwrap().0.to_vec();
        start.push(0);
    }
    count
}

fn r17b_mobj_files(root: &Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(root) {
        Ok(entries) => {
            let mut out: Vec<_> = entries
                .filter_map(std::result::Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mobj"))
                .collect();
            out.sort();
            out
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => panic!("read_dir failed: {err}"),
    }
}

#[test]
fn v2_restore_gc_preserves_snapshot_and_reclaims_replaced_objects() {
    for database_restore in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-v2-restore-gc-{}-{:?}-{database_restore}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        if database_restore {
            sql(&mut session, "CREATE DATABASE d");
            sql(&mut session, "USE d");
        }
        let database = if database_restore { "d" } else { "default" };
        for statement in [
            "CREATE TABLE t(id INT PRIMARY KEY, v INT)".to_owned(),
            "INSERT INTO t VALUES(1,10)".to_owned(),
            format!("CREATE SNAPSHOT seed FOR DATABASE {database}"),
            format!("RESTORE TABLE {database}.t{{snapshot='seed'}}"),
            format!("CREATE SNAPSHOT held FOR DATABASE {database}"),
        ] {
            sql(&mut session, &statement);
        }
        let root = engine
            .db
            .begin_read()
            .unwrap()
            .create_column_object_root()
            .unwrap()
            .to_path_buf();
        let old = r17b_mobj_files(&root);
        assert!(!old.is_empty(), "first restore must publish an object");
        sql(&mut session, "INSERT INTO t VALUES(2,20)");
        let restore = if database_restore {
            "RESTORE DATABASE d{snapshot='held'}"
        } else {
            "RESTORE TABLE default.t{snapshot='held'}"
        };
        sql(&mut session, restore);
        let current: Vec<_> = r17b_mobj_files(&root)
            .into_iter()
            .filter(|file| !old.contains(file))
            .collect();
        assert!(
            !current.is_empty(),
            "second restore must publish a new object"
        );
        crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(old.iter().all(|file| file.exists()));
        assert!(current.iter().all(|file| file.exists()));
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t {snapshot='held'}").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        sql(&mut session, "DROP SNAPSHOT held");
        sql(&mut session, "DROP SNAPSHOT seed");
        crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(old.iter().all(|file| !file.exists()));
        assert!(current.iter().all(|file| file.exists()));
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        drop(session);
        drop(engine);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        if database_restore {
            sql(&mut session, "USE d");
        }
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn v2_restored_account_drop_detaches_only_target_and_respects_readers() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-account-drop-gc-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut sys = engine.session();
    for name in ["source_gc", "target_gc"] {
        sql(
            &mut sys,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let tenant = |name| {
        engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant
    };
    let mut source = engine.session_for_tenant(tenant("source_gc")).unwrap();
    let mut target = engine.session_for_tenant(tenant("target_gc")).unwrap();
    for session in [&mut source, &mut target] {
        sql(session, "CREATE DATABASE app");
        sql(session, "CREATE TABLE app.t(id INT PRIMARY KEY)");
        sql(session, "INSERT INTO app.t VALUES(1)");
    }
    sql(&mut sys, "CREATE SNAPSHOT saved_gc FOR ACCOUNT source_gc");
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    sql(
        &mut sys,
        "RESTORE ACCOUNT source_gc{snapshot=saved_gc} TO ACCOUNT target_gc",
    );
    let restored: Vec<_> = r17b_mobj_files(&root)
        .into_iter()
        .filter(|file| !before.contains(file))
        .collect();
    assert!(!restored.is_empty());
    sql(&mut target, "CREATE SNAPSHOT held_gc FOR ACCOUNT target_gc");
    crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(restored.iter().all(|file| file.exists()));
    assert_eq!(
        sql(&mut target, "SELECT id FROM app.t {snapshot='held_gc'}").rows,
        vec![vec![Cell::Int(1)]]
    );
    let reader = engine.db.begin_read().unwrap();
    sql(&mut sys, "DROP ACCOUNT target_gc");
    assert!(crate::storage::column_catalog::try_reclaim_unreachable_objects(&engine.db).is_err());
    assert!(restored.iter().all(|file| file.exists()));
    drop(reader);
    crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(restored.iter().all(|file| file.exists()));
    sql(&mut sys, "DROP SNAPSHOT held_gc");
    assert_eq!(
        sql(&mut source, "SELECT id FROM app.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(target);
    drop(source);
    drop(sys);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(restored.iter().all(|file| !file.exists()));
    let source_tenant = engine
        .internal_account_admin("source_gc", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut source = engine.session_for_tenant(source_tenant).unwrap();
    assert_eq!(
        sql(&mut source, "SELECT id FROM app.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(restored.iter().all(|file| !file.exists()));
    drop(source);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_sql_index_probes_and_commit_outcomes() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, KEY ordinary(a), UNIQUE KEY uniq(b))",
        "INSERT INTO t VALUES(1,10,20)",
        "CREATE SNAPSHOT saved FOR DATABASE default",
        "INSERT INTO t VALUES(2,11,21)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    crate::snapshots::CANCEL_RESTORE_AFTER_STAGE.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1317);
    session.cancel.store(false, Ordering::Release);
    assert_eq!(r17b_mobj_files(&root), before);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows.len(),
        2
    );
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert!(!error.fatal, "{error:?}");
    assert_eq!(r17b_mobj_files(&root), before);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut session, "RESTORE TABLE default.t{snapshot='saved'}");
    for predicate in ["a=10", "b=20"] {
        crate::exec_guard::reset_stats();
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM t WHERE {predicate}")).rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            crate::exec_guard::snapshot_stats().secondary_index_lookups > 0,
            "{predicate}"
        );
    }
    sql(&mut session, "INSERT INTO t VALUES(3,30,40)");
    let before_unknown = r17b_mobj_files(&root);
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert!(
        error.fatal && error.message.contains("txn_id="),
        "{error:?}"
    );
    let txn_id: u64 = error
        .message
        .split("txn_id=")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(engine.stopped.load(Ordering::Acquire));
    let after_unknown = r17b_mobj_files(&root);
    assert!(
        after_unknown
            .iter()
            .any(|path| !before_unknown.contains(path))
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(
        Publisher::open(&engine.db)
            .unwrap()
            .resolve(txn_id)
            .unwrap()
            .is_some()
    );
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t {snapshot='saved'}").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_sql_block_budget_cleans_staged_objects() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct ResetLimits;
    impl Drop for ResetLimits {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _reset = ResetLimits;
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-budget-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY)",
        "INSERT INTO t VALUES(1),(2)",
        "CREATE SNAPSHOT saved FOR DATABASE default",
        "INSERT INTO t VALUES(3)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 1,
            max_blocks: 1,
            ..BulkLoadLimits::default()
        })
    });
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert!(error.message.contains("block limit"), "{error:?}");
    FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
    assert_eq!(r17b_mobj_files(&root), before);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows.len(),
        3
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_sql_missing_database_identity_is_atomic_on_failure_and_unknown() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-db-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.t(id INT PRIMARY KEY)",
        "INSERT INTO app.t VALUES(1)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "DROP DATABASE app",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    assert!(
        session
            .execute("RESTORE TABLE app.t{snapshot='saved'}", &[], false)
            .is_err()
    );
    assert_eq!(r17b_mobj_files(&root), before);
    assert!(session.execute("SELECT * FROM app.t", &[], false).is_err());
    assert!(
        !sql(&mut session, "SHOW DATABASES")
            .rows
            .iter()
            .any(|row| row.contains(&Cell::Text("app".into())))
    );
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    assert!(
        session
            .execute("RESTORE TABLE app.t{snapshot='saved'}", &[], false)
            .unwrap_err()
            .fatal
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM app.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut session, "RESTORE TABLE app.t{snapshot='saved'}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_database_multiple_targets_budget_failure_and_unknown() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct ResetLimits;
    impl Drop for ResetLimits {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _reset = ResetLimits;
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-multiple-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.a(id INT PRIMARY KEY, x INT, y INT, KEY ordinary(x), UNIQUE KEY uniq(y))",
        "CREATE TABLE app.b(id INT PRIMARY KEY)",
        "INSERT INTO app.a VALUES(1,10,20)",
        "INSERT INTO app.b VALUES(1)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "INSERT INTO app.a VALUES(2,11,21)",
        "INSERT INTO app.b VALUES(2)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_blocks: 1,
            ..BulkLoadLimits::default()
        })
    });
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert!(error.message.contains("cumulative"), "{error:?}");
    FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
    assert_eq!(r17b_mobj_files(&root), before);
    for table in ["a", "b"] {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM app.{table} ORDER BY id")
            )
            .rows
            .len(),
            2
        );
    }
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    assert!(
        session
            .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
            .is_err()
    );
    assert_eq!(r17b_mobj_files(&root), before);
    for table in ["a", "b"] {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM app.{table} ORDER BY id")
            )
            .rows
            .len(),
            2
        );
    }
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert!(
        error.fatal && error.message.contains("txn_id="),
        "{error:?}"
    );
    let id: u64 = error
        .message
        .split("txn_id=")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(
        r17b_mobj_files(&root)
            .iter()
            .filter(|path| !before.contains(path))
            .count()
            >= 2
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(
        Publisher::open(&engine.db)
            .unwrap()
            .resolve(id)
            .unwrap()
            .is_some()
    );
    let mut session = engine.session();
    for table in ["a", "b"] {
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM app.{table}")).rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    for predicate in ["x=10", "y=20"] {
        crate::exec_guard::reset_stats();
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM app.a WHERE {predicate}")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            crate::exec_guard::snapshot_stats().secondary_index_lookups > 0,
            "{predicate}"
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn r17b_lineitem_csv(rows: usize) -> String {
    let mut out = String::with_capacity(rows * 128);
    for idx in 0..rows {
        let orderkey = (idx / 5) + 1;
        let linenumber = (idx % 5) + 1;
        let partkey = (idx % 1000) + 1;
        let suppkey = (idx % 100) + 1;
        let qty = ((idx % 50) + 1) as f64;
        let price = qty * 10.25;
        let disc = (idx % 10) as f64 * 0.01;
        let tax = (idx % 8) as f64 * 0.01;
        let rf = if idx % 3 == 0 { "R" } else { "A" };
        let ls = if idx % 2 == 0 { "F" } else { "O" };
        let day = (idx % 28) + 1;
        use std::fmt::Write as _;
        writeln!(
            out,
            "{orderkey}|{partkey}|{suppkey}|{linenumber}|{qty:.2}|{price:.2}|{disc:.2}|{tax:.2}|{rf}|{ls}|1996-03-{day:02}|1996-02-{day:02}|1996-04-{day:02}|DELIVER IN PERSON|TRUCK|row-{orderkey}-{linenumber}"
        )
        .unwrap();
    }
    out
}

#[test]
fn column_r17b_wide_primary_key_read_and_duplicate() {
    use std::fmt::Write as _;
    let path = r17b_test_path("wide-primary");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id VARCHAR(1024) PRIMARY KEY, v INT)",
    );
    let load = "LOAD DATA LOCAL INFILE 'wide.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    let suffix = "x".repeat(1020);
    let mut data = String::new();
    for n in 0..7000 {
        writeln!(data, "{n:04}{suffix},{n}").unwrap();
    }
    let reply = session
        .execute_local(load, Box::new(std::io::Cursor::new(data)))
        .unwrap();
    assert_eq!(reply.affected, 7000);
    let key = format!("{:04}{suffix}", 3500);
    assert_eq!(
        sql(&mut session, &format!("SELECT v FROM t WHERE id = '{key}'")).rows,
        vec![vec![Cell::Int(3500)]]
    );
    let duplicate = format!("{key},1\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(duplicate)))
            .unwrap_err()
            .code,
        1062
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_auto_increment_mixed_explicit_across_blocks() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 2,
            ..BulkLoadLimits::default()
        });
    });
    let path = r17b_test_path("mixed-auto");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE bulk(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE ordinary(id INT AUTO_INCREMENT PRIMARY KEY, v INT, KEY(v))",
    );
    for table in ["ordinary", "bulk"] {
        let statement = format!(
            "LOAD DATA LOCAL INFILE 'auto.csv' INTO TABLE {table} FIELDS TERMINATED BY ','"
        );
        let result = session.execute_local(
            &statement,
            Box::new(std::io::Cursor::new(b"\\N,10\n\\N,20\n1,30\n")),
        );
        let result = result.unwrap();
        assert_eq!(result.affected, 3, "{table}");
        assert_eq!(result.insert_id, 3, "{table}");
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id, v FROM {table} ORDER BY v")
            )
            .rows,
            vec![
                vec![Cell::Int(2), Cell::Int(10)],
                vec![Cell::Int(3), Cell::Int(20)],
                vec![Cell::Int(1), Cell::Int(30)],
            ]
        );
    }
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    for table in ["ordinary", "bulk"] {
        sql(&mut session, &format!("INSERT INTO {table}(v) VALUES (40)"));
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM {table} WHERE v = 40")
            )
            .rows,
            vec![vec![Cell::Int(4)]]
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_auto_increment_matches_parser_batch_boundaries() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 128,
            ..BulkLoadLimits::default()
        });
    });
    let path = r17b_test_path("auto-parser-batches");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE bulk(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE ordinary(id INT AUTO_INCREMENT PRIMARY KEY, v INT, KEY(v))",
    );
    let mut data = String::new();
    for value in 0..1030 {
        if value == 1024 {
            data.push_str(&format!("5000,{value}\n"));
        } else {
            data.push_str(&format!("\\N,{value}\n"));
        }
    }
    let mut replies = Vec::new();
    let mut results = Vec::new();
    for table in ["ordinary", "bulk"] {
        let statement = format!(
            "LOAD DATA LOCAL INFILE 'auto.csv' INTO TABLE {table} FIELDS TERMINATED BY ','"
        );
        let reply = session
            .execute_local(&statement, Box::new(std::io::Cursor::new(data.clone())))
            .unwrap();
        replies.push((reply.affected, reply.insert_id));
        results.push(
            sql(
                &mut session,
                &format!("SELECT id, v FROM {table} ORDER BY v"),
            )
            .rows,
        );
    }
    assert_eq!(replies[0], replies[1]);
    assert_eq!(results[0], results[1]);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_object_write_failure_cleans_before_reopen() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_AFTER_OBJECT_WRITE;
    let path = r17b_test_path("object-write-failure");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(32))",
    );
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|armed| armed.set(true));
    let load = "LOAD DATA LOCAL INFILE 'data.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    assert!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(b"9,linked\n")))
            .is_err()
    );
    assert!(r17b_mobj_files(&root).is_empty());
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    use crate::storage::column_objects::{FAIL_OBJECT_DIR_SYNC, OBJECT_DIR_SYNCS};
    let rows = crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS + 1;
    OBJECT_DIR_SYNCS.with(|n| n.set(0));
    FAIL_OBJECT_DIR_SYNC.with(|flag| flag.set(true));
    let error = session
        .execute(
            &format!("INSERT INTO t SELECT result,'batch' FROM generate_series(1,{rows}) g"),
            &[],
            false,
        )
        .unwrap_err();
    assert!(
        error
            .message
            .contains("injected object directory sync failure"),
        "{error:?}"
    );
    assert_eq!(OBJECT_DIR_SYNCS.with(|n| n.get()), 1);
    assert!(r17b_mobj_files(&root).is_empty());
    assert!(error.fatal);
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_bulk_load_50k_lineitem_both_entries_mvcc_compact_gc_reopen() {
    use crate::storage::{
        column_catalog,
        column_format::{KeyKind, TABLE_HOT_INDEX, TABLE_ROW_HEAD, table_prefix},
        column_layout,
    };
    const ROW_COUNT: usize = 50_000;
    let payload = r17b_lineitem_csv(ROW_COUNT);
    for local in [false, true] {
        let label = if local { "local-50k" } else { "server-50k" };
        let path = r17b_test_path(label);
        let csv_path = path.join("lineitem.tbl");
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE lineitem(\
                l_orderkey BIGINT NOT NULL,\
                l_partkey INT NOT NULL,\
                l_suppkey INT NOT NULL,\
                l_linenumber INT NOT NULL,\
                l_quantity DECIMAL(15,2) NOT NULL,\
                l_extendedprice DECIMAL(15,2) NOT NULL,\
                l_discount DECIMAL(15,2) NOT NULL,\
                l_tax DECIMAL(15,2) NOT NULL,\
                l_returnflag VARCHAR(1) NOT NULL,\
                l_linestatus VARCHAR(1) NOT NULL,\
                l_shipdate DATE NOT NULL,\
                l_commitdate DATE NOT NULL,\
                l_receiptdate DATE NOT NULL,\
                l_shipinstruct VARCHAR(25) NOT NULL,\
                l_shipmode VARCHAR(10) NOT NULL,\
                l_comment VARCHAR(44) NOT NULL,\
                PRIMARY KEY(l_orderkey, l_linenumber)\
            )",
        );
        let started = std::time::Instant::now();
        let reply = if local {
            let stmt = "LOAD DATA LOCAL INFILE 'lineitem.tbl' INTO TABLE lineitem FIELDS TERMINATED BY '|'";
            assert_eq!(
                session.local_infile(stmt).unwrap().as_deref(),
                Some("lineitem.tbl")
            );
            session
                .execute_local(
                    stmt,
                    Box::new(std::io::Cursor::new(payload.as_bytes().to_vec())),
                )
                .unwrap()
        } else {
            std::fs::write(&csv_path, &payload).unwrap();
            let stmt = format!(
                "LOAD DATA INFILE '{}' INTO TABLE lineitem FIELDS TERMINATED BY '|'",
                csv_path.display()
            );
            sql(&mut session, &stmt)
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(reply.affected, ROW_COUNT as u64);

        // Verify Format 87 (LZ4 MCOL), >= 6 MOBJ v2 files, and ZERO per-row RocksDB keys!
        let snapshot = engine.db.begin_read().unwrap();
        let version = snapshot
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
        let cat_entry = snapshot
            .open_table(CATALOG)
            .unwrap()
            .get("default.lineitem")
            .unwrap()
            .unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(cat_entry.value()).unwrap();
        let table_id = schema.id.unwrap();
        let col_cat = column_catalog::catalog_snapshot(&snapshot, 0, table_id).unwrap();
        assert!(col_cat.block_count >= 6);
        assert_eq!(col_cat.block_indexed_count, col_cat.block_count);
        let obj_root = snapshot.column_object_root().unwrap().to_path_buf();
        let mobjs = r17b_mobj_files(&obj_root);
        assert!(
            mobjs.len() >= 6,
            "expected >= 6 .mobj files, got {}",
            mobjs.len()
        );
        assert_eq!(mobjs.len() as u64, col_cat.block_count);
        for mobj in &mobjs {
            let header = std::fs::read(mobj).unwrap();
            assert_eq!(&header[..4], b"MOBJ");
            assert_eq!(&header[4..6], &[2, 0], "bulk load must emit MOBJ v2");
        }
        let mut hot_index_prefix = table_prefix(KeyKind::Table, 0, table_id);
        hot_index_prefix.push(TABLE_HOT_INDEX);
        let mut row_head_prefix = table_prefix(KeyKind::Table, 0, table_id);
        row_head_prefix.push(TABLE_ROW_HEAD);
        let hot_index_keys = r17b_count_prefix(&snapshot, &hot_index_prefix);
        let primary_index_keys =
            r17b_count_prefix(&snapshot, &table_prefix(KeyKind::Index, 0, table_id));
        let row_pos_keys =
            r17b_count_prefix(&snapshot, &table_prefix(KeyKind::RowPosition, 0, table_id));
        let row_head_keys = r17b_count_prefix(&snapshot, &row_head_prefix);
        let hot_row_keys = r17b_count_prefix(&snapshot, &table_prefix(KeyKind::Row, 0, table_id));
        let overlay_keys =
            r17b_count_prefix(&snapshot, &table_prefix(KeyKind::Overlay, 0, table_id));
        assert_eq!(hot_index_keys, 0);
        assert_eq!(primary_index_keys, 0);
        assert_eq!(row_pos_keys, 0);
        assert_eq!(row_head_keys, 0);
        assert_eq!(hot_row_keys, 0);
        assert_eq!(overlay_keys, 0);
        eprintln!(
            "[r17b-50k] mode={label} rows={ROW_COUNT} elapsed_ms={elapsed_ms:.2} blocks={} mobjs={} hot_idx={hot_index_keys} primary_idx={primary_index_keys} row_pos={row_pos_keys} row_head={row_head_keys}",
            col_cat.block_count,
            mobjs.len()
        );
        drop(cat_entry);
        drop(snapshot);

        // Queries: COUNT(*), PK point lookup, composite PK filter.
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int(ROW_COUNT as i64)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment, l_shipmode FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![
                Cell::Text("row-1000-2".into()),
                Cell::Text("TRUCK".into())
            ]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 10000 AND l_linenumber = 5"
            )
            .rows,
            vec![vec![Cell::Text("row-10000-5".into())]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*), SUM(l_linenumber) FROM lineitem WHERE l_orderkey = 1000"
            )
            .rows,
            vec![vec![Cell::Int(5), Cell::Int(15)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*) FROM lineitem WHERE l_orderkey BETWEEN 500 AND 509"
            )
            .rows,
            vec![vec![Cell::Int(50)]]
        );

        // Exercise the internal SI snapshot across UPDATE (non-PK + PK) and DELETE.
        // Service sessions normally use RC; this test also checks that view below.
        let mut reader = engine.session();
        reader.isolation = TransactionIsolation::Snapshot;
        sql(&mut reader, "BEGIN");
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int(ROW_COUNT as i64)]]
        );
        // Non-PK update (twice on same row to cover first and second overlay writes).
        sql(
            &mut session,
            "UPDATE lineitem SET l_comment = 'updated-once', l_quantity = 99.50 WHERE l_orderkey = 1000 AND l_linenumber = 2",
        );
        sql(
            &mut session,
            "UPDATE lineitem SET l_comment = 'updated-twice' WHERE l_orderkey = 1000 AND l_linenumber = 2",
        );
        // PK update (moves composite PK).
        sql(
            &mut session,
            "UPDATE lineitem SET l_linenumber = 99 WHERE l_orderkey = 1000 AND l_linenumber = 3",
        );
        // Delete.
        sql(
            &mut session,
            "DELETE FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 4",
        );

        // Old snapshot must still see pre-mutation state for point lookup and scan!
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int(ROW_COUNT as i64)]]
        );
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-2".into())]]
        );
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 3"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-3".into())]]
        );
        assert!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 99"
            )
            .rows
            .is_empty()
        );
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 4"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-4".into())]]
        );

        // The service RC session sees all mutations.
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int((ROW_COUNT - 1) as i64)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment, l_quantity FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![
                Cell::Text("updated-twice".into()),
                Cell::Decimal("99.50".into())
            ]]
        );
        assert!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 3"
            )
            .rows
            .is_empty()
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 99"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-3".into())]]
        );
        assert!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 4"
            )
            .rows
            .is_empty()
        );

        // Active snapshot blocks GC reclamation.
        assert_eq!(
            column_catalog::try_reclaim_unreachable_objects(&engine.db)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        // Publish compaction while the old reader still holds its snapshot.
        let original_objects = r17b_mobj_files(&obj_root);
        let before_blocks = {
            let snap = engine.db.begin_read().unwrap();
            column_catalog::catalog_snapshot(&snap, 0, table_id)
                .unwrap()
                .block_count
        };
        let compact_outcome = column_layout::try_compact_table(
            &engine.db,
            0,
            table_id,
            2,
            column_layout::SealBudget {
                max_rows: 16_384,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 16_384,
            },
        )
        .unwrap();
        assert!(matches!(compact_outcome, Some(CommitOutcome::Committed(_))));
        let after_blocks = {
            let snap = engine.db.begin_read().unwrap();
            let cat = column_catalog::catalog_snapshot(&snap, 0, table_id).unwrap();
            assert_eq!(cat.block_indexed_count, cat.block_count);
            cat.block_count
        };
        assert!(after_blocks < before_blocks);
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-2".into())]]
        );
        assert_eq!(
            column_catalog::try_reclaim_unreachable_objects(&engine.db)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(original_objects.iter().all(|path| path.exists()));
        sql(&mut reader, "COMMIT");
        drop(reader);

        // Reclaim and identify the original files replaced by compaction.
        let reclaimed = column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(
            reclaimed >= 2,
            "expected GC to reclaim >= 2 objects, got {reclaimed}"
        );
        assert!(
            original_objects
                .iter()
                .filter(|path| !path.exists())
                .count()
                >= 2
        );
        assert_eq!(r17b_mobj_files(&obj_root).len() as u64, after_blocks);

        // Reopen engine, run inspect_sql_catalog, and verify full read consistency.
        drop(session);
        drop(engine);
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        {
            let tx = engine.db.begin_write().unwrap();
            column_catalog::inspect_sql_catalog(&tx, crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
        }
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int((ROW_COUNT - 1) as i64)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment, l_quantity FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![
                Cell::Text("updated-twice".into()),
                Cell::Decimal("99.50".into())
            ]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 99"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-3".into())]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1 AND l_linenumber = 1"
            )
            .rows,
            vec![vec![Cell::Text("row-1-1".into())]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_r17b_duplicates_append_cancel_parse_rejected_and_unknown_cleanup() {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, FAIL_BULK_LOAD_AFTER_COMMIT, FAIL_BULK_LOAD_BEFORE_PUBLISH,
        FORCE_BULK_LOAD_LIMITS,
    };
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
            FAIL_BULK_LOAD_AFTER_COMMIT.with(|c| c.set(false));
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 16,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });

    let path = r17b_test_path("faults");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(32))",
    );
    let load = "LOAD DATA LOCAL INFILE 'data.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    let obj_root = {
        let snap = engine.db.begin_read().unwrap();
        snap.create_column_object_root().unwrap().to_path_buf()
    };

    // 0. Empty LOAD DATA leaves DB format at 85 and writes zero objects.
    let empty_reply = session
        .execute_local(load, Box::new(std::io::Cursor::new(b"")))
        .unwrap();
    assert_eq!(empty_reply.affected, 0);
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        engine
            .db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        crate::storage::STORAGE_FORMAT_VERSION
    );

    // 1. Intra-batch duplicate -> 1062, 0 rows, 0 orphan .mobj.
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(b"1,a\n2,b\n1,dup\n")))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 2. Cross-batch out-of-order duplicate (batch 1 writes .mobj #1, batch 2 writes #2,
    //    batch 3 repeats key 100 from batch 1) -> 1062, ALL unpublished .mobj removed immediately.
    let mut cross_dup = String::new();
    for i in 0..16 {
        cross_dup.push_str(&format!("{},b1-{i}\n", 100 + i * 3));
    }
    for i in 0..16 {
        cross_dup.push_str(&format!("{},b2-{i}\n", 50 + i * 3));
    }
    cross_dup.push_str("100,dup-from-b1\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(cross_dup)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 3. Cancel mid-stream after batch 1 has already written an .mobj -> 1317 + immediate cleanup.
    struct CancelingReader {
        first: Vec<u8>,
        sent_first: bool,
        cancel: Arc<AtomicBool>,
        object_root: std::path::PathBuf,
    }
    impl std::io::Read for CancelingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.sent_first {
                self.sent_first = true;
                let n = self.first.len().min(buf.len());
                buf[..n].copy_from_slice(&self.first[..n]);
                self.first.drain(..n);
                self.sent_first = self.first.is_empty();
                return Ok(n);
            }
            assert!(
                !r17b_mobj_files(&self.object_root).is_empty(),
                "cancellation must occur after an object was persisted"
            );
            self.cancel.store(true, Ordering::Release);
            let next = b"999,after-cancel\n";
            let n = next.len().min(buf.len());
            buf[..n].copy_from_slice(&next[..n]);
            Ok(n)
        }
    }
    let mut batch_one = String::new();
    for i in 1..=2000 {
        batch_one.push_str(&format!("{i},v{i}\n"));
    }
    let cancel_handle = session.cancel.clone();
    let cancel_err = session
        .execute_local(
            load,
            Box::new(CancelingReader {
                first: batch_one.into_bytes(),
                sent_first: false,
                cancel: cancel_handle.clone(),
                object_root: obj_root.clone(),
            }),
        )
        .unwrap_err();
    cancel_handle.store(false, Ordering::Release);
    assert_eq!(cancel_err.code, 1317);
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 4. Parse / coercion failure mid-stream in strict server LOAD DATA INFILE -> rollback + cleanup.
    let bad_csv = path.join("bad.csv");
    let mut bad_data = String::new();
    for i in 1..=20 {
        bad_data.push_str(&format!("{i},ok{i}\n"));
    }
    bad_data.push_str("not_an_integer,bad\n");
    std::fs::write(&bad_csv, bad_data).unwrap();
    let server_stmt = format!(
        "LOAD DATA INFILE '{}' INTO TABLE t FIELDS TERMINATED BY ','",
        bad_csv.display()
    );
    assert!(session.execute(&server_stmt, &[], false).is_err());
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 5. CommitOutcome::Rejected -> 0 rows, 0 orphan .mobj, engine remains usable.
    let mut valid_40 = String::new();
    for i in 1..=40 {
        valid_40.push_str(&format!("{i},row{i}\n"));
    }
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    let rejected = session
        .execute_local(load, Box::new(std::io::Cursor::new(valid_40.clone())))
        .unwrap_err();
    assert!(!rejected.fatal);
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 6. Successful load of 40 rows (3 blocks), then append conflict (1062) + hot conflict + deleted key re-insert.
    session
        .execute_local(load, Box::new(std::io::Cursor::new(valid_40)))
        .unwrap();
    assert_eq!(r17b_mobj_files(&obj_root).len(), 3);
    sql(&mut session, "INSERT INTO t VALUES (1000, 'hot')");
    sql(&mut session, "DELETE FROM t WHERE id = 10");

    // Append conflicting with existing block-indexed key 5 after writing a new batch -> 1062, keep only 3 committed .mobj.
    let mut append_dup_cold = String::new();
    for i in 501..=520 {
        append_dup_cold.push_str(&format!("{i},new{i}\n"));
    }
    append_dup_cold.push_str("5,conflict\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(append_dup_cold)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 3);

    // Append conflicting with existing hot key 1000 -> 1062, keep only 3 committed .mobj.
    let mut append_dup_hot = String::new();
    for i in 601..=620 {
        append_dup_hot.push_str(&format!("{i},new{i}\n"));
    }
    append_dup_hot.push_str("1000,hot-conflict\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(append_dup_hot)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 3);

    // Append re-inserting previously deleted key 10 plus new keys -> succeeds!
    session
        .execute_local(
            load,
            Box::new(std::io::Cursor::new(b"10,revived\n41,r41\n")),
        )
        .unwrap();
    assert_eq!(r17b_mobj_files(&obj_root).len(), 4);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id = 10").rows,
        vec![vec![Cell::Text("revived".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(42)]]
    );

    // 7. CommitOutcome::Unknown -> MUST NOT delete `.mobj` files and MUST stop engine!
    FAIL_BULK_LOAD_AFTER_COMMIT.with(|c| c.set(true));
    let unknown = session
        .execute_local(load, Box::new(std::io::Cursor::new(b"2001,u1\n2002,u2\n")))
        .unwrap_err();
    assert!(unknown.fatal);
    assert!(unknown.message.contains("commit outcome unknown"));
    // The 5th `.mobj` MUST remain on disk!
    assert_eq!(r17b_mobj_files(&obj_root).len(), 5);
    let stopped = session
        .execute("SELECT COUNT(*) FROM t", &[], false)
        .unwrap_err();
    assert!(stopped.message.contains("engine stopped"));

    // Reopen reconciles and proves the committed objects survived intact.
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(44)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id = 2002").rows,
        vec![vec![Cell::Text("u2".into())]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_autoincrement_secondary_fallback_format84_upgrade_and_old_reader_rejection() {
    use crate::storage::{
        column_format::{KeyKind, table_prefix},
        column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS},
    };
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 8,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });

    // 1. AUTO_INCREMENT continuity across bulk load + reopen.
    let ai_path = r17b_test_path("autoincrement");
    {
        let engine = Engine::open_service(&ai_path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE ai(id BIGINT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(16))",
        );
        let load = "LOAD DATA LOCAL INFILE 'ai.csv' INTO TABLE ai FIELDS TERMINATED BY ',' (v)";
        let input = (1..=20).map(|i| format!("row{i}\n")).collect::<String>();
        let reply = session
            .execute_local(load, Box::new(std::io::Cursor::new(input)))
            .unwrap();
        assert_eq!(reply.affected, 20);
        assert_eq!(reply.insert_id, 20);
        let snap = engine.db.begin_read().unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(
            snap.open_table(CATALOG)
                .unwrap()
                .get("default.ai")
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        assert_eq!(
            r17b_count_prefix(&snap, &table_prefix(KeyKind::Index, 0, schema.id.unwrap())),
            0
        );
        drop(snap);
        sql(&mut session, "INSERT INTO ai(v) VALUES ('next1')");
        assert_eq!(
            sql(&mut session, "SELECT id FROM ai WHERE v = 'next1'").rows,
            vec![vec![Cell::Int(21)]]
        );
    }
    {
        let engine = Engine::open_service(&ai_path, TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        sql(&mut session, "INSERT INTO ai(v) VALUES ('after-reopen')");
        assert_eq!(
            sql(&mut session, "SELECT id FROM ai WHERE v = 'after-reopen'").rows,
            vec![vec![Cell::Int(22)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM ai").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    {
        let engine = Engine::open(&ai_path).unwrap();
        assert!(!engine.service);
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM ai").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    {
        let db = crate::kv::Database::builder()
            .open(ai_path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let version = db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
    }
    std::fs::remove_dir_all(ai_path).unwrap();

    // 2. Table with secondary index safely falls back without regression.
    let sec_path = r17b_test_path("secondary-fallback");
    {
        let engine =
            Engine::open_service(&sec_path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE sec(id INT PRIMARY KEY, k INT, v VARCHAR(16), INDEX idx_k(k))",
        );
        let load = "LOAD DATA LOCAL INFILE 'sec.csv' INTO TABLE sec FIELDS TERMINATED BY ','";
        session
            .execute_local(
                load,
                Box::new(std::io::Cursor::new(b"1,10,a\n2,20,b\n3,10,c\n")),
            )
            .unwrap();
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 10 ORDER BY id").rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        // Fallback did NOT upgrade DB format to 86 and wrote normal index rows.
        let version = engine
            .db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
        sql(&mut session, "UPDATE sec SET k = 30 WHERE id = 1");
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 10 ORDER BY id").rows,
            vec![vec![Cell::Int(3)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 30").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    {
        let engine =
            Engine::open_service(&sec_path, TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 30").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(sec_path).unwrap();
}

#[test]
fn column_r17b_bulk_load_process_kill_crash_recovery() {
    use crate::storage::column_catalog;
    const CHILD: &str = "MORS_R17B_BULK_KILL_CHILD";
    const ROOT: &str = "MORS_R17B_BULK_KILL_ROOT";
    if std::env::var(CHILD).is_ok() {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(16))",
        );
        let load = "LOAD DATA LOCAL INFILE 'kill.csv' INTO TABLE t FIELDS TERMINATED BY ','";
        let _ = session.execute_local(
            load,
            Box::new(std::io::Cursor::new(b"1,a\n2,b\n3,c\n4,d\n")),
        );
        std::process::exit(0);
    }
    for mode in ["partial", "before", "after"] {
        let root = r17b_test_path(&format!("kill-{mode}"));
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join("ready");
        let env_hook = if mode == "partial" {
            "MORS_TEST_RESERVED_OBJECT_HEADER"
        } else if mode == "before" {
            "MORS_TEST_BULK_LOAD_BEFORE_PUBLISH"
        } else {
            "MORS_TEST_BULK_LOAD_AFTER_PUBLISH"
        };
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("engine::column_txn_tests::column_r17b_bulk_load_process_kill_crash_recovery")
            .env(CHILD, mode)
            .env(ROOT, &root)
            .env(env_hook, &marker)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !marker.exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before crash point ({mode}): {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(marker.exists(), "child did not reach crash point ({mode})");
        child.kill().unwrap();
        child.wait().unwrap();

        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        let version = engine
            .db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        if mode != "after" {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(0)]]
            );
            // Orphan `.mobj` written before crash is safely reclaimed by GC!
            let reclaimed = column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
            assert_eq!(reclaimed, 1);
        } else {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT id, v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(1), Cell::Text("a".into())],
                    vec![Cell::Int(2), Cell::Text("b".into())],
                    vec![Cell::Int(3), Cell::Text("c".into())],
                    vec![Cell::Int(4), Cell::Text("d".into())],
                ]
            );
            let tx = engine.db.begin_write().unwrap();
            column_catalog::inspect_sql_catalog(&tx, crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn r18_hidden_row_id_duplicate_and_transaction() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::column_layout;
    for id in [1, i64::MAX as u64, 1 << 63, u64::MAX] {
        let key = crate::storage::row_key("relation", id as i64);
        assert_eq!(
            crate::storage::column_hidden_row_id("relation", &key).unwrap(),
            id
        );
    }
    let path = std::env::temp_dir().join(format!("r18-hidden-row-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE no_pk(a INT, b INT)");
    let create = sql(&mut s, "SHOW CREATE TABLE no_pk");
    assert!(
        !format!("{:?}", create.rows)
            .to_lowercase()
            .contains("row_id")
    );
    for statement in ["DESCRIBE no_pk", "SHOW COLUMNS FROM no_pk"] {
        let columns = sql(&mut s, statement).rows;
        assert_eq!(columns.len(), 2);
        assert!(!format!("{columns:?}").to_lowercase().contains("row_id"));
    }
    assert!(
        s.execute("CREATE FULLTEXT INDEX ft_no_pk ON no_pk(a)", &[], false)
            .is_err()
    );
    sql(&mut s, "CREATE TABLE bad(a INT, UNIQUE INDEX u(a))");
    assert_eq!(
        s.execute("INSERT INTO bad VALUES(1),(1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP TABLE bad");
    sql(&mut s, "INSERT INTO no_pk VALUES (1,2),(1,2),(3,4)");
    let rows = sql(&mut s, "SELECT * FROM no_pk").rows;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.len() == 2));
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*), SUM(a) FROM no_pk").rows,
        vec![vec![Cell::Int(3), Cell::Int(5)]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "SAVEPOINT before_update");
    sql(&mut s, "UPDATE no_pk SET b=9 WHERE a=1");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk WHERE b=9").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "ROLLBACK TO SAVEPOINT before_update");
    sql(&mut s, "DELETE FROM no_pk WHERE a=1");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(3)]]
    );

    // Seal all three physical identities, including the two equal business rows.
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.no_pk").unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let table = schema.id.unwrap();
    let versions = column_layout::select_hot_candidates(&read, 0, table, None, 10, 65536)
        .unwrap()
        .rows;
    assert_eq!(versions.len(), 3);
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        reserve(ColumnIdKind::Block),
        &[],
        &versions,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    let transaction = reserve(ColumnIdKind::Transaction);
    assert!(matches!(
        column_layout::publish_seal(
            engine.db.begin_write().unwrap(),
            transaction,
            table,
            candidate
        ),
        CommitOutcome::Committed(_)
    ));
    drop(read);
    drop(access);
    drop(snapshot);
    let mut old = engine.session();
    sql(&mut old, "BEGIN");
    assert_eq!(
        sql(&mut old, "SELECT COUNT(*) FROM no_pk WHERE b=2").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "UPDATE no_pk SET b=9 WHERE a=1");
    sql(&mut s, "DELETE FROM no_pk WHERE a=3");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk WHERE b=9").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut old, "SELECT COUNT(*) FROM no_pk WHERE b=2").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut old, "COMMIT");
    sql(&mut s, "INSERT INTO no_pk SELECT a,b FROM no_pk");
    s.execute_local(
        "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE no_pk FIELDS TERMINATED BY ','",
        Box::new(std::io::Cursor::new(b"7,8\n7,8\n")),
    )
    .unwrap();
    let csv = path.join("server-load.csv");
    std::fs::write(&csv, b"10,11\n10,11\n").unwrap();
    sql(
        &mut s,
        &format!(
            "LOAD DATA INFILE '{}' INTO TABLE no_pk FIELDS TERMINATED BY ','",
            csv.display()
        ),
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    drop(old);
    let budget = || column_layout::SealBudget {
        max_rows: 20,
        max_bytes: 65536,
        max_blocks: 20,
    };
    match column_layout::try_auto_seal_table(&engine.db, 0, table, &[], 1, 1, budget()).unwrap() {
        Some(CommitOutcome::Committed(_)) => {}
        Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
            panic!("seal failed: {error}")
        }
        None => panic!("seal was not admitted or found no candidates"),
    }
    assert!(matches!(
        column_layout::try_compact_table(&engine.db, 0, table, 2, budget()).unwrap(),
        Some(CommitOutcome::Committed(_))
    ));
    assert!(crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap() >= 2);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    // Reserve identities without allocating rows, then exercise the upper u64 half.
    reserve_column_ids(&engine.db, ColumnIdKind::Row, i64::MAX as u64).unwrap();
    sql(&mut s, "INSERT INTO no_pk VALUES (99,99),(99,99)");
    sql(&mut s, "UPDATE no_pk SET b=100 WHERE a=99");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk WHERE b=100").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "DELETE FROM no_pk WHERE a=99");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn r18_scan_over_100k_unsealed_rows() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = std::env::temp_dir().join(format!("r18-hot-scan-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE hot(id INT PRIMARY KEY, v INT)");
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.hot").unwrap();
    let table = schema.id.unwrap();
    let index = schema.primary_id.unwrap();
    drop(access);
    drop(snapshot);
    let ids = reserve_column_ids(&engine.db, ColumnIdKind::Row, 105_000).unwrap();
    let first = *ids.start();
    let publisher = Publisher::open(&engine.db).unwrap();
    for start in (0..105_000u64).step_by(1500) {
        let transaction = *reserve_column_ids(&engine.db, ColumnIdKind::Transaction, 1)
            .unwrap()
            .start();
        let outcome = publisher.publish(transaction, None, None, |tx, seq| {
            for offset in start..start + 1500 {
                let id = offset as i64;
                let sort_key =
                    column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id))
                        .map_err(|error| std::io::Error::other(error.message))?;
                column_layout::commit_row(
                    tx,
                    0,
                    table,
                    Some(index),
                    seq,
                    column_layout::RowMutation {
                        row_id: first + offset,
                        expected: None,
                        sort_key,
                        row: Some(vec![Cell::Int(id), Cell::Int(id % 7)]),
                    },
                )?;
            }
            Ok(())
        });
        assert!(matches!(outcome, CommitOutcome::Committed(_)));
    }
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM hot").rows,
        vec![vec![Cell::Int(105_000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*), SUM(v) FROM hot WHERE v >= 3"
        )
        .rows,
        vec![vec![Cell::Int(60_000), Cell::Int(270_000)]]
    );
    sql(&mut session, "CREATE TABLE probe(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO probe VALUES (104999)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM hot JOIN probe ON hot.id=probe.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn r18_hidden_row_id_survives_process_kill() {
    const ENV: &str = "MORS_R18_HIDDEN_KILL_PATH";
    if let Some(path) = std::env::var_os(ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(a INT, b INT)");
        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES (1,2),(1,2)");
        sql(&mut session, "SAVEPOINT s");
        sql(&mut session, "INSERT INTO t VALUES (9,9)");
        sql(&mut session, "ROLLBACK TO SAVEPOINT s");
        sql(&mut session, "COMMIT");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let path =
            std::env::temp_dir().join(format!("r18-hidden-kill-{mode}-{}", std::process::id()));
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("engine::column_txn_tests::r18_hidden_row_id_survives_process_kill")
            .env(ENV, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if mode == "before" {
            command.env("MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH", path.join("ready"));
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !path.join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before {mode} checkpoint"
            );
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("child did not reach {mode} checkpoint");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let count = if mode == "after" { 2 } else { 0 };
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(count)]]
        );
        sql(&mut session, "INSERT INTO t VALUES (1,2)");
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(count + 1)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_insert_select_varchar_stream_and_fallback() {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, FAIL_BULK_LOAD_BEFORE_PUBLISH, FORCE_BULK_LOAD_LIMITS,
    };
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        }
    }
    let _guard = Guard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 4,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });
    let path = r17b_test_path("insert-varchar-stream");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    // Keep the internal snapshot pinned to test old-generation visibility.
    reader.isolation = TransactionIsolation::Snapshot;
    sql(
        &mut writer,
        "CREATE TABLE strings(id VARCHAR(11) PRIMARY KEY, v VARCHAR(11))",
    );
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM strings").rows,
        vec![vec![Cell::Int(0)]]
    );
    let insert = "INSERT INTO strings SELECT *, * FROM generate_series(20,-20,-1) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, insert).affected, 41);
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM strings").rows,
        vec![vec![Cell::Int(41)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM strings").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut reader, "COMMIT");
    for key in ["-20", "-10", "-2", "-1", "0", "9", "10", "20"] {
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT COUNT(*) FROM strings WHERE id='{key}'")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    for key in ["-21", "21", "11x"] {
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT COUNT(*) FROM strings WHERE id='{key}'")
            )
            .rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM strings WHERE id IN ('9','10','-10','-2','-1') ORDER BY id"
        )
        .rows,
        ["-1", "-10", "-2", "10", "9"]
            .into_iter()
            .map(|value| vec![Cell::Text(value.into())])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM strings WHERE id >= '9' AND id <= '10' ORDER BY id"
        )
        .rows
        .len(),
        0
    );
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM strings WHERE id >= '-2' AND id <= '-1' ORDER BY id"
        )
        .rows
        .len(),
        0
    );
    sql(
        &mut writer,
        "CREATE TABLE narrow_strings(id VARCHAR(11) PRIMARY KEY, v VARCHAR(2))",
    );
    {
        let statement = "INSERT INTO narrow_strings SELECT *, * FROM generate_series(-9,-10,-1) s";
        sql(&mut writer, "BEGIN");
        let original = writer.execute(statement, &[], false).unwrap_err();
        sql(&mut writer, "ROLLBACK");
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let fallback = writer.execute(statement, &[], false).unwrap_err();
        assert_eq!(fallback.code, original.code);
        assert_eq!(format!("{fallback:?}"), format!("{original:?}"));
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM narrow_strings").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    sql(
        &mut writer,
        "CREATE TABLE narrow_positive(id VARCHAR(11) PRIMARY KEY, v VARCHAR(1))",
    );
    let positive = "INSERT INTO narrow_positive SELECT *, * FROM generate_series(9,10) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(positive, &[], false).is_err());
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM narrow_positive").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE min_string(id VARCHAR(11) PRIMARY KEY, v VARCHAR(11))",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO min_string SELECT *, * FROM generate_series(-2147483648,-2147483648) s"
        )
        .affected,
        1
    );
    sql(
        &mut writer,
        "CREATE TABLE empty_strings(id VARCHAR(1) PRIMARY KEY, v VARCHAR(1))",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO empty_strings SELECT *, * FROM generate_series(10,1,1) s"
        )
        .affected,
        0
    );
    let unreached = "INSERT INTO empty_strings SELECT *, * FROM generate_series(9,10,2) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(unreached, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, unreached).affected, 1);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_datetime_text_stream_and_fallback() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("datetime-insert-stream");
    let statement = "INSERT INTO dates(v,k) SELECT -3,result FROM generate_series(\
        '2024-03-01 00:01:00','2024-02-29 23:59:00','-1 minute') g";
    let read = "SELECT v FROM dates WHERE k='2024-02-29 23:59:00'";
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(
            &mut w,
            "CREATE TABLE dates(k VARCHAR(19) PRIMARY KEY,v INT)",
        );
        sql(&mut r, "BEGIN");
        assert!(sql(&mut r, read).rows.is_empty());
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(w.execute(statement, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
        assert!(sql(&mut w, read).rows.is_empty());
        assert_eq!(sql(&mut w, statement).affected, 3);
        assert!(sql(&mut r, read).rows.is_empty());
        sql(&mut r, "COMMIT");
        assert_eq!(sql(&mut r, read).rows, vec![vec![Cell::Int(-3)]]);
        assert_eq!(w.execute(statement, &[], false).unwrap_err().code, 1062);

        sql(
            &mut w,
            "CREATE TABLE narrow(k VARCHAR(18) PRIMARY KEY,v INT)",
        );
        sql(&mut w, "CREATE TABLE micros(k VARCHAR(26) PRIMARY KEY)");
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(
            w.execute(&statement.replace("dates", "narrow"), &[], false)
                .is_err()
        );
        let duplicate = "INSERT INTO micros SELECT * FROM generate_series(\
            '2024-01-01 00:00:00','2024-01-01 00:00:01','500000 microseconds') s";
        assert_eq!(w.execute(duplicate, &[], false).unwrap_err().code, 1062);
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert!(sql(&mut r, "SELECT * FROM micros").rows.is_empty());
        assert!(sql(&mut r, "SELECT * FROM narrow").rows.is_empty());
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), read).rows,
            vec![vec![Cell::Int(-3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_compound_keys_require_an_injective_component() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("compound-insert-stream");
    let query =
        "INSERT INTO compound(v,k,id) SELECT *,result%7,result FROM generate_series(-33,33) s";
    let read = "SELECT v FROM compound WHERE k=-3 AND id=-10";
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut writer = engine.session();
        let mut observer = engine.session();
        observer.isolation = TransactionIsolation::Snapshot;
        sql(
            &mut writer,
            "CREATE TABLE compound(k INT, id INT, v INT, PRIMARY KEY(k,id))",
        );
        sql(&mut observer, "BEGIN");
        assert!(sql(&mut observer, read).rows.is_empty());
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        assert!(writer.execute(query, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM compound").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(sql(&mut writer, query).affected, 67);
        assert!(sql(&mut observer, read).rows.is_empty());
        sql(&mut observer, "COMMIT");
        assert_eq!(sql(&mut observer, read).rows, vec![vec![Cell::Int(-10)]]);
        assert_eq!(writer.execute(query, &[], false).unwrap_err().code, 1062);
        sql(
            &mut writer,
            "CREATE TABLE repeated(k INT, id INT, v INT, PRIMARY KEY(k,id))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let constant = "INSERT INTO repeated SELECT -1,result,13 FROM generate_series(32,-32,-1) s";
        assert!(writer.execute(constant, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.replace(true)));
        let overflow =
            "INSERT INTO repeated SELECT 2147483648,result,0 FROM generate_series(1,5) s";
        assert!(writer.execute(overflow, &[], false).is_err());
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        let repeated =
            "INSERT INTO repeated(v,k,id) SELECT *,result%2,result%3 FROM generate_series(1,10) s";
        assert_eq!(writer.execute(repeated, &[], false).unwrap_err().code, 1062);
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.replace(false)));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM repeated").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(sql(&mut writer, constant).affected, 65);
        assert_eq!(
            sql(&mut writer, "SELECT v FROM repeated WHERE k=-1 AND id=-32").rows,
            vec![vec![Cell::Int(13)]]
        );
    }
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert_eq!(
            sql(&mut engine.session(), read).rows,
            vec![vec![Cell::Int(-10)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_independent_stream_atomicity_and_fallback() {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, FAIL_BULK_LOAD_BEFORE_PUBLISH, FORCE_BULK_LOAD_LIMITS,
    };
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        }
    }
    let _guard = Guard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 16,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });
    let path = r17b_test_path("insert-stream");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    // Keep the internal snapshot pinned to test old-generation visibility.
    reader.isolation = TransactionIsolation::Snapshot;
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    let insert = "INSERT INTO t SELECT *, * FROM generate_series(1,40) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert!(r17b_mobj_files(&root).is_empty());
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(sql(&mut writer, insert).affected, 40);
    assert_eq!(r17b_mobj_files(&root).len(), 3);
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut reader, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(writer.execute(insert, &[], false).unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(r17b_mobj_files(&root).len(), 3);
    sql(
        &mut writer,
        "CREATE TABLE fallback(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut writer, "BEGIN");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO fallback SELECT *, * FROM generate_series(1,10) s"
        )
        .affected,
        10
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM fallback").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE decimals(id DECIMAL(15,2) PRIMARY KEY, v DECIMAL(3,2))",
    );
    let decimal_insert = "INSERT INTO decimals SELECT *, * FROM generate_series(9,-9,-1) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(decimal_insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, decimal_insert).affected, 19);
    for key in [-9, -2, -1, 0, 6, 7, 9] {
        assert_eq!(
            sql(
                &mut writer,
                &format!("SELECT COUNT(*) FROM decimals WHERE id={key}")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM decimals WHERE id=10").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE decimal_narrow(id DECIMAL(15,2) PRIMARY KEY, v DECIMAL(3,2))",
    );
    for (start, end, step, bad) in [(9, 10, 1, "10"), (-9, -10, -1, "-10")] {
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let error = writer.execute(&format!("INSERT INTO decimal_narrow SELECT *, * FROM generate_series({start},{end},{step}) s"), &[], false).unwrap_err();
        assert_eq!(error.code, 20301);
        assert!(format!("{error:?}").contains(&format!("{bad} beyond the range")));
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM decimal_narrow").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    sql(
        &mut writer,
        "CREATE TABLE decimal_zero(id DECIMAL(2,2) PRIMARY KEY, v DECIMAL(2,2))",
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(
        writer
            .execute(
                "INSERT INTO decimal_zero SELECT *, * FROM generate_series(0,0) s",
                &[],
                false
            )
            .is_err()
    );
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO decimal_zero SELECT *, * FROM generate_series(0,0) s"
        )
        .affected,
        1
    );
    sql(
        &mut writer,
        "CREATE TABLE decimal_wide(id DECIMAL(65,2) PRIMARY KEY, v DECIMAL(65,65))",
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(
        writer
            .execute(
                "INSERT INTO decimal_wide SELECT *, * FROM generate_series(0,0) s",
                &[],
                false
            )
            .is_err()
    );
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO decimal_wide SELECT *, * FROM generate_series(0,0) s"
        )
        .affected,
        1
    );
    sql(
        &mut writer,
        "CREATE TABLE decimal_empty(id DECIMAL(2,2) PRIMARY KEY, v DECIMAL(2,2))",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO decimal_empty SELECT *, * FROM generate_series(10,1,1) s"
        )
        .affected,
        0
    );
    sql(
        &mut writer,
        "CREATE TABLE floats(id FLOAT PRIMARY KEY, v FLOAT)",
    );
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM floats").rows,
        vec![vec![Cell::Int(0)]]
    );
    let float_insert = "INSERT INTO floats SELECT *, * FROM generate_series(20,-20,-1) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(float_insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, float_insert).affected, 41);
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM floats").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut reader, "COMMIT");
    for key in [-20, -12, -11, 0, 4, 5, 20] {
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT COUNT(*) FROM floats WHERE id={key}")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM floats WHERE id=21").rows,
        vec![vec![Cell::Int(0)]]
    );
    for (table, start, end, step) in [
        ("pos", 16777215, 16777216, 1),
        ("neg", -16777215, -16777216, -1),
    ] {
        sql(
            &mut writer,
            &format!("CREATE TABLE {table}(id FLOAT PRIMARY KEY, v FLOAT)"),
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let insert =
            format!("INSERT INTO {table} SELECT *, * FROM generate_series({start},{end},{step}) s");
        assert!(writer.execute(&insert, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        assert_eq!(sql(&mut writer, &insert).affected, 2);
    }
    sql(
        &mut writer,
        "CREATE TABLE collision(id FLOAT PRIMARY KEY, v FLOAT)",
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    let error = writer
        .execute(
            "INSERT INTO collision SELECT *, * FROM generate_series(16777221,16777216,-1) s",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert!(format!("{error:?}").contains("16777220"));
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM collision").rows,
        vec![vec![Cell::Int(0)]]
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert_eq!(
        writer
            .execute(
                "INSERT INTO collision SELECT *, * FROM generate_series(-16777216,-16777217,-1) s",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1062
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM collision").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE displayed(id FLOAT(3,2) PRIMARY KEY, v FLOAT(3,2))",
    );
    assert!(
        writer
            .execute(
                "INSERT INTO displayed SELECT *, * FROM generate_series(9,10) s",
                &[],
                false
            )
            .is_err()
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM displayed").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE float_tx(id FLOAT PRIMARY KEY, v FLOAT)",
    );
    sql(&mut writer, "BEGIN");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO float_tx SELECT *, * FROM generate_series(1,2) s"
        )
        .affected,
        2
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    sql(&mut writer, "ROLLBACK");
    sql(&mut writer, "SET autocommit=0");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO float_tx SELECT *, * FROM generate_series(1,2) s"
        )
        .affected,
        2
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    sql(&mut writer, "ROLLBACK");
    sql(&mut writer, "SET autocommit=1");
    sql(&mut writer, "INSERT INTO float_tx VALUES (1,1)");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO float_tx SELECT *, * FROM generate_series(2,3) s"
        )
        .affected,
        2
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
    assert!(
        writer
            .execute(
                "INSERT INTO fallback SELECT *, * FROM generate_series(2147483647,2147483648) s",
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM fallback").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut reopened = engine.session();
    assert_eq!(
        sql(&mut reopened, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(
        sql(&mut reopened, "SELECT COUNT(*) FROM floats WHERE id=-11").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(reopened);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_block_publishes_at_current_format_and_rejects_other_versions() {
    use crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS;

    let path = r17b_test_path("hidden-block-current");
    let insert = format!("INSERT INTO h SELECT result FROM generate_series(1,{BLOCK_MAX_ROWS}) s");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE h(k INT)");
        assert_eq!(sql(&mut session, &insert).affected, BLOCK_MAX_ROWS as u64);
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM h").rows,
            vec![vec![Cell::Int(BLOCK_MAX_ROWS as i64)]]
        );
    }
    assert_eq!(
        Engine::verify_storage(&path).unwrap().format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    {
        let db = Database::builder()
            .open(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 88)
            .unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(
        Engine::verify_storage(&path).unwrap_err().message,
        "unsupported storage format; rebuild the development database for the current format"
    );
    {
        let db = Database::builder()
            .open(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT COUNT(*) FROM h", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(BLOCK_MAX_ROWS as i64)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_block_delete_reuses_verified_ids_per_read_and_publication() {
    use crate::storage::column_layout::{bulk_load::BLOCK_MAX_ROWS, take_hidden_id_decodes};
    let path = r17b_test_path("hidden-delete");
    let n = BLOCK_MAX_ROWS as i64;
    let count = |s: &mut Session, n| {
        assert_eq!(
            sql(s, "SELECT COUNT(*) FROM h").rows,
            vec![vec![Cell::Int(n)]]
        );
    };
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE h(k INT)");
        sql(
            &mut w,
            &format!("INSERT INTO h SELECT result FROM generate_series(1,{n}) g"),
        );
        sql(&mut w, "INSERT INTO h SELECT * FROM h");
        for end in ["ROLLBACK", "COMMIT"] {
            sql(&mut w, "BEGIN");
            sql(&mut w, "INSERT INTO h SELECT * FROM h");
            take_hidden_id_decodes();
            assert_eq!(sql(&mut w, "DELETE FROM h WHERE k<=32").affected, 128);
            let staged = take_hidden_id_decodes();
            count(&mut w, n * 4 - 128);
            count(&mut r, n * 2);
            take_hidden_id_decodes();
            sql(&mut w, end);
            let published = take_hidden_id_decodes();
            assert!(staged <= 4, "staged {staged}, published {published}");
            assert!(published <= 4, "published {published}");
            count(&mut r, if end == "COMMIT" { n * 4 - 128 } else { n * 2 });
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut r = engine.session();
        count(&mut r, n * 4 - 128);
        assert_eq!(
            sql(&mut r, "SELECT MIN(k) FROM h").rows,
            vec![vec![Cell::Int(33)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_block_insert_preserves_duplicates_snapshots_and_compaction() {
    use crate::storage::{column_catalog, column_layout};
    use column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("hidden-block");
    let n = BLOCK_MAX_ROWS as i64;
    let insert = format!("INSERT INTO h SELECT result FROM generate_series(1,{n}) s");
    let count = |session: &mut Session, query: &str, n| {
        assert_eq!(sql(session, query).rows, vec![vec![Cell::Int(n)]])
    };
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        r.isolation = TransactionIsolation::Snapshot;
        sql(&mut w, "CREATE TABLE h(k INT NOT NULL)");
        sql(&mut r, "BEGIN");
        count(&mut r, "SELECT COUNT(*) FROM h", 0);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(w.execute(&insert, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
        count(&mut w, "SELECT COUNT(*) FROM h", 0);
        assert_eq!(sql(&mut w, &insert).affected, n as u64);
        assert_eq!(
            sql(&mut w, "INSERT INTO h SELECT * FROM h").affected,
            n as u64
        );
        count(&mut r, "SELECT COUNT(*) FROM h", 0);
        sql(&mut r, "COMMIT");
        count(&mut r, "SELECT COUNT(*) FROM h", n * 2);
        sql(&mut w, "CREATE SNAPSHOT frozen FOR TABLE default h");
        sql(&mut w, "BEGIN");
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k=2").affected, 2);
        count(&mut r, "SELECT COUNT(*) FROM h WHERE k=2", 2);
        sql(&mut w, "ROLLBACK");
        assert_eq!(sql(&mut w, "UPDATE h SET k=-2 WHERE k=2").affected, 2);
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k=1").affected, 2);
        let table = {
            let view = engine.db.begin_read().unwrap();
            let schema: crate::types::Schema = serde_json::from_slice(
                view.open_table(CATALOG)
                    .unwrap()
                    .get("default.h")
                    .unwrap()
                    .unwrap()
                    .value(),
            )
            .unwrap();
            let id = schema.id.unwrap();
            let cat = column_catalog::catalog_snapshot(&view, 0, id).unwrap();
            assert_eq!(cat.block_indexed_count, 2);
            let mut block = cat.block_pages().next_page(1).unwrap().pop().unwrap();
            assert!(block.hidden_key());
            let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(&view).unwrap();
            let mut lookup = column_layout::PrimaryLookup::new(&read);
            let key = block.max_sort_key.as_deref().unwrap();
            let hit = lookup
                .lookup(0, id, u64::MAX, key, 100, crate::types::MAX_SCAN)
                .unwrap()
                .unwrap();
            assert_eq!(Some(hit.0), block.max_row_id);
            // A warm proof must not let a caller bypass the read budget.
            assert!(lookup.lookup(0, id, u64::MAX, key, 100, 1).is_err());
            block.max_sort_key = block.min_sort_key.clone();
            assert!(column_catalog::validate_block_meta(&block, &cat.schema).is_err());
            id
        };
        let outcome = column_layout::try_compact_table(
            &engine.db,
            0,
            table,
            2,
            column_layout::SealBudget {
                max_rows: BLOCK_MAX_ROWS * 2,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 16,
            },
        )
        .unwrap();
        assert!(matches!(outcome, Some(CommitOutcome::Committed(_))));
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        count(&mut r, "SELECT COUNT(*) FROM h WHERE k=-2", 2);
        count(
            &mut r,
            "SELECT COUNT(*) FROM h{snapshot='frozen'} WHERE k=2",
            2,
        );
    }
    let report = Engine::verify_storage(&path).unwrap();
    assert_eq!(
        report.format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut s = engine.session();
        count(&mut s, "SELECT COUNT(*) FROM h", n * 2 - 2);
        count(&mut s, "SELECT COUNT(*) FROM h{snapshot='frozen'}", n * 2);
        count(&mut s, "SELECT COUNT(*) FROM h WHERE k=1", 0);
        sql(&mut s, "DROP SNAPSHOT frozen");
        sql(&mut s, "CREATE TABLE later(z INT)");
        sql(&mut s, "INSERT INTO later VALUES(1)");
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_stream_process_kill_recovery() {
    use crate::storage::column_catalog;
    const CHILD: &str = "MORS_R20_INSERT_STREAM_KILL_CHILD";
    const ROOT: &str = "MORS_R20_INSERT_STREAM_KILL_ROOT";
    if let Ok(rows) = std::env::var(CHILD) {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        if std::env::var_os("MORS_HIDDEN_STREAM_CHILD").is_some() {
            sql(&mut session, "CREATE TABLE t(id INT, v INT)");
        } else if std::env::var_os("MORS_INDEX_STREAM_CHILD").is_some() {
            sql(
                &mut session,
                "CREATE TABLE t(id INT PRIMARY KEY,v INT,KEY k(v))",
            );
        } else {
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        }
        let _ = session.execute(
            &format!("INSERT INTO t SELECT *, * FROM generate_series(1,{rows}) s"),
            &[],
            false,
        );
        std::process::exit(0);
    }
    let block_rows = crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS as i64;
    for (mode, rows) in [
        ("before", 4),
        ("after", 4),
        ("before", 41),
        ("after", 41),
        ("before", 40),
        ("after", 40),
        ("before", block_rows),
        ("after", block_rows),
        ("before", 2 * block_rows),
        ("after", 2 * block_rows),
    ] {
        let root = r17b_test_path(&format!("insert-stream-kill-{mode}-{rows}"));
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join("ready");
        let hook = if mode == "before" {
            "MORS_TEST_BULK_LOAD_BEFORE_PUBLISH"
        } else {
            "MORS_TEST_BULK_LOAD_AFTER_PUBLISH"
        };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        if rows == block_rows {
            command.env("MORS_HIDDEN_STREAM_CHILD", "1");
        }
        if rows == 41 {
            command.env("MORS_INDEX_STREAM_CHILD", "1");
        }
        let mut child = command
            .arg("--exact")
            .arg("engine::column_txn_tests::column_insert_select_stream_process_kill_recovery")
            .env(CHILD, rows.to_string())
            .env(ROOT, &root)
            .env(hook, &marker)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !marker.exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before {mode}: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            marker.exists(),
            "child did not reach {mode} publication boundary"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        let version = engine
            .db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        if mode == "before" {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(0)]]
            );
            assert_eq!(
                column_catalog::reclaim_unreachable_objects(&engine.db).unwrap(),
                1
            );
        } else {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(rows)]]
            );
            let tx = engine.db.begin_write().unwrap();
            column_catalog::inspect_sql_catalog(&tx, crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
        }
        if rows == 41 {
            let values = sql(&mut session, "SELECT id FROM t WHERE v=3").rows;
            if mode == "before" {
                assert!(values.is_empty());
                sql(&mut session, "INSERT INTO t VALUES(3,3)");
            } else {
                assert_eq!(values, vec![vec![Cell::Int(3)]]);
            }
            sql(&mut session, "DELETE FROM t WHERE id=3");
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn staged_commit_admission_timeout_and_cancel_preserve_transaction() {
    for cancel_commit in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-staged-commit-retry-{cancel_commit}-{}",
            std::process::id()
        ));
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES(1,10)");
        sql(&mut session, "SET lock_wait_timeout=1");
        let native = engine.db.begin_write().unwrap();
        let cancel = session.cancel.clone();
        let (started, ready) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            let result = session.execute("COMMIT", &[], false);
            (session, result)
        });
        ready.recv().unwrap();
        if cancel_commit {
            std::thread::sleep(Duration::from_millis(100));
            engine.cancel(&cancel);
        }
        let (mut session, result) = worker.join().unwrap();
        assert_eq!(
            result.unwrap_err().code,
            if cancel_commit { 1317 } else { 1205 }
        );
        cancel.store(false, Ordering::Release);
        let own = sql(&mut session, "SELECT v FROM t WHERE id=1");
        assert!(own.in_transaction);
        assert_eq!(own.rows, vec![vec![Cell::Int(10)]]);
        drop(native);
        sql(&mut session, "COMMIT");
        let mut reader = engine.session();
        assert_eq!(
            sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(10)]]
        );
        drop(reader);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn snapshot_v2_column_scopes_freeze_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-snapshot-v2-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE a(id INT PRIMARY KEY, v INT)");
        sql(
            &mut session,
            "CREATE TABLE b(id INT PRIMARY KEY AUTO_INCREMENT, v INT, KEY idx(v)) AUTO_INCREMENT=70",
        );
        sql(&mut session, "CREATE DATABASE otherdb");
        sql(&mut session, "CREATE DATABASE emptydb");
        sql(&mut session, "CREATE TABLE otherdb.c(id INT PRIMARY KEY)");
        sql(&mut session, "INSERT INTO a VALUES(1,10),(2,12)");
        seal_int_rows(&engine, "default.a", &[1, 2]);
        sql(&mut session, "BEGIN");
        sql(&mut session, "UPDATE a SET v=20 WHERE id=1");
        sql(
            &mut session,
            "CREATE SNAPSHOT snap_table FOR TABLE default a",
        );
        {
            let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
                panic!("missing writer")
            };
            let view = View::Write(tx, 0, None);
            let a =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.a")
                    .unwrap()
                    .unwrap();
            assert!(
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.b")
                    .unwrap()
                    .is_some()
            );
            assert!(
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "otherdb.c")
                    .is_err()
            );
            let mut rows = Vec::new();
            let mut overlays = Vec::new();
            crate::storage::column_catalog::visit_frozen(
                tx,
                0,
                a.table_id,
                a.snapshot_id,
                |row| {
                    rows.push(row);
                    Ok(())
                },
                |overlay| {
                    overlays.push(overlay);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].row.as_ref().unwrap()[1], Cell::Int(20));
            assert_eq!(overlays.len(), 1);
        }
        sql(&mut session, "UPDATE a SET v=30 WHERE id=1");
        assert_eq!(
            sql(
                &mut session,
                "SELECT v FROM a {snapshot='snap_table'} WHERE id=2",
            )
            .rows,
            vec![vec![Cell::Int(12)]],
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*) FROM a {snapshot='snap_table'}",
            )
            .rows,
            vec![vec![Cell::Int(2)]],
        );
        {
            let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
                panic!("missing writer")
            };
            let view = View::Write(tx, 0, None);
            let a =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.a")
                    .unwrap()
                    .unwrap();
            let mut values = Vec::new();
            crate::storage::column_catalog::visit_frozen(
                tx,
                0,
                a.table_id,
                a.snapshot_id,
                |row| {
                    values.push(row.row.unwrap()[1].clone());
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(values, vec![Cell::Int(20)]);
        }
        sql(&mut session, "COMMIT");
        sql(&mut session, "INSERT INTO b(v) VALUES(99)");
        sql(&mut session, "CREATE SNAPSHOT snap_db FOR DATABASE default");
        sql(&mut session, "CREATE SNAPSHOT snap_account FOR ACCOUNT sys");
        sql(&mut session, "CREATE SNAPSHOT snap_cluster FOR CLUSTER");
        sql(
            &mut session,
            "CREATE SNAPSHOT snap_empty FOR DATABASE emptydb",
        );
        assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 5);
    }
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 5);
        {
            let tx = engine.db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            assert!(
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.b")
                    .unwrap()
                    .is_some()
            );
            let saved =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_db", "default.b")
                    .unwrap()
                    .unwrap();
            assert_eq!(saved.auto_increment_next.get(&0), Some(&71));
        }
        for name in [
            "snap_table",
            "snap_db",
            "snap_account",
            "snap_cluster",
            "snap_empty",
        ] {
            sql(&mut session, &format!("DROP SNAPSHOT {name}"));
        }
        assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn snapshot_v2_preserves_sql_index_definitions_across_ddl() {
    let path = std::env::temp_dir().join(format!("mors-snapshot-index-ddl-{}", std::process::id()));
    let indexes = |session: &mut Session, snapshot| {
        session
            .with_view(|view| {
                let member =
                    crate::snapshots::v2::lookup_relation(&view, 0, false, snapshot, "default.t")?
                        .expect("expected a V2 snapshot");
                Ok(member
                    .schema
                    .indexes
                    .into_iter()
                    .map(|index| index.name)
                    .collect::<Vec<_>>())
            })
            .unwrap()
    };
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        session
            .execute_local(
                "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','",
                Box::new(std::io::Cursor::new(b"1,10\n2,20\n")),
            )
            .unwrap();
        {
            let tx = engine.db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            let _access = view.column_access();
            let table = view.schema("default.t").unwrap();
            let cat = crate::storage::column_catalog::catalog_snapshot(&tx, 0, table.id.unwrap())
                .unwrap();
            assert_eq!(cat.block_indexed_count, 1);
        }
        for statement in [
            "INSERT INTO t VALUES(3,30)",
            "CREATE INDEX original ON t(v)",
            "CREATE SNAPSHOT original_snap FOR TABLE default t",
            "ALTER TABLE t ADD UNIQUE KEY added(v)",
            "CREATE SNAPSHOT added_snap FOR TABLE default t",
            "BEGIN",
            "DROP INDEX original ON t",
            "UPDATE t SET v=21 WHERE id=2",
            "DELETE FROM t WHERE id=1",
            "CREATE SNAPSHOT staged FOR TABLE default t",
        ] {
            sql(&mut session, statement);
        }
        assert_eq!(indexes(&mut session, "staged"), ["added"]);
        assert_eq!(
            sql(
                &mut session,
                "SELECT v FROM t{snapshot='staged'} ORDER BY id"
            )
            .rows,
            vec![vec![Cell::Int(21)], vec![Cell::Int(30)]],
        );
        sql(&mut session, "DROP INDEX added ON t");
        sql(&mut session, "CREATE SNAPSHOT rolled FOR TABLE default t");
        assert!(indexes(&mut session, "rolled").is_empty());
        sql(&mut session, "ROLLBACK");
        assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 2);
        assert_eq!(sql(&mut session, "SHOW INDEX FROM t").rows.len(), 3);
        for statement in [
            "BEGIN",
            "DROP INDEX original ON t",
            "UPDATE t SET v=22 WHERE id=2",
            "CREATE SNAPSHOT updated FOR TABLE default t",
            "DROP INDEX added ON t",
            "CREATE SNAPSHOT dropped FOR TABLE default t",
            "COMMIT",
        ] {
            sql(&mut session, statement);
        }
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(indexes(&mut session, "original_snap"), ["original"]);
        assert_eq!(indexes(&mut session, "added_snap"), ["added", "original"]);
        assert_eq!(indexes(&mut session, "updated"), ["added"]);
        assert!(indexes(&mut session, "dropped").is_empty());
        for (snapshot, value) in [
            ("original_snap", 20),
            ("added_snap", 20),
            ("updated", 22),
            ("dropped", 22),
        ] {
            assert_eq!(
                sql(
                    &mut session,
                    &format!("SELECT v FROM t{{snapshot='{snapshot}'}} WHERE id=2")
                )
                .rows,
                vec![vec![Cell::Int(value)]],
            );
        }
        sql(&mut session, "RESTORE TABLE default.t{snapshot='updated'}");
        let indexes = sql(&mut session, "SHOW INDEX FROM t");
        assert_eq!(indexes.rows.len(), 2);
        assert_eq!(indexes.rows[0][2], Cell::Text("added".into()));
        assert_eq!(
            session
                .execute("INSERT INTO t VALUES(4,22)", &[], false)
                .unwrap_err()
                .code,
            1062,
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn snapshot_v2_private_new_table_and_rollback() {
    let path = std::env::temp_dir().join(format!("mors-snapshot-new-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "BEGIN");
        sql(
            &mut session,
            "CREATE TABLE fresh(id INT PRIMARY KEY, v INT)",
        );
        sql(&mut session, "INSERT INTO fresh VALUES(1,10)");
        sql(
            &mut session,
            "CREATE SNAPSHOT private_snap FOR TABLE default fresh",
        );
        {
            let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
                panic!("missing writer")
            };
            let view = View::Write(tx, 0, None);
            let member = crate::snapshots::v2::lookup_relation(
                &view,
                0,
                false,
                "private_snap",
                "default.fresh",
            )
            .unwrap()
            .unwrap();
            let mut rows = Vec::new();
            crate::storage::column_catalog::visit_frozen(
                tx,
                0,
                member.table_id,
                member.snapshot_id,
                |row| {
                    rows.push(row);
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].row.as_ref().unwrap()[1], Cell::Int(10));
        }
        sql(&mut session, "ROLLBACK");
        assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn snapshot_v2_reopen_rejects_missing_root_or_sql_member() {
    for missing_root in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-snapshot-corrupt-{}-{missing_root}",
            std::process::id()
        ));
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut session = engine.session();
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut session, "CREATE SNAPSHOT saved FOR TABLE default t");
            drop(session);
            let tx = engine.db.begin_write().unwrap();
            let view = View::Write(&tx, 0, None);
            let relation =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "saved", "default.t")
                    .unwrap()
                    .unwrap();
            if missing_root {
                crate::storage::column_catalog::release_named(
                    &tx,
                    0,
                    relation.table_id,
                    relation.snapshot_id,
                )
                .unwrap();
            } else {
                let definition =
                    crate::kv::TableDefinition::<&[u8], &[u8]>::new("snapshot_tables_v2");
                let mut key = Vec::new();
                key.extend_from_slice(&relation.snapshot_id.to_be_bytes());
                key.extend_from_slice(&0u64.to_be_bytes());
                key.extend_from_slice(&relation.table_id.to_be_bytes());
                tx.open_table(definition)
                    .unwrap()
                    .remove(key.as_slice())
                    .unwrap();
            }
            tx.commit().unwrap();
        }
        assert!(Engine::open(&path).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_sql_clone_and_like_preserve_cold_hot_indexes_and_sequences_across_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-clone-like-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE origin(id INT PRIMARY KEY AUTO_INCREMENT, u INT UNIQUE, v VARCHAR(30))",
        );
        sql(&mut session, "INSERT INTO origin(u, v) VALUES(10, 'cold')");
        seal_int_rows(&engine, "default.origin", &[1]);
        sql(&mut session, "INSERT INTO origin(u, v) VALUES(20, 'hot')");
        sql(&mut session, "CREATE TABLE copied CLONE origin");
        sql(&mut session, "CREATE TABLE like_tbl LIKE origin");

        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM copied ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("cold".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM copied WHERE u=10").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            session
                .execute("INSERT INTO copied(u, v) VALUES(10, 'dup')", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut session, "INSERT INTO copied(u, v) VALUES(30, 'next')");
        sql(&mut session, "UPDATE copied SET v='mutated' WHERE id=1");
        assert_eq!(
            sql(&mut session, "SELECT v FROM origin WHERE id=1").rows,
            vec![vec![Cell::Text("cold".into())]]
        );
        assert!(sql(&mut session, "SELECT id FROM like_tbl").rows.is_empty());
        sql(
            &mut session,
            "INSERT INTO like_tbl(u, v) VALUES(10, 'fresh')",
        );
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM like_tbl").rows,
            vec![vec![
                Cell::Int(1),
                Cell::Int(10),
                Cell::Text("fresh".into())
            ]]
        );

        sql(&mut session, "CREATE TABLE keyless(a INT, b VARCHAR(10))");
        sql(&mut session, "INSERT INTO keyless VALUES(7, 'x'),(8, 'y')");
        sql(&mut session, "CREATE TABLE keyless_copy CLONE keyless");
        assert_eq!(
            sql(&mut session, "SELECT a, b FROM keyless_copy ORDER BY a").rows,
            vec![
                vec![Cell::Int(7), Cell::Text("x".into())],
                vec![Cell::Int(8), Cell::Text("y".into())],
            ]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "CREATE TABLE bad CLONE origin");
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM bad ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("cold".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
            ]
        );
        sql(&mut session, "CREATE TABLE bad_like LIKE origin");
        assert!(sql(&mut session, "SELECT id FROM bad_like").rows.is_empty());
        sql(&mut session, "ROLLBACK");
        assert_eq!(
            session
                .execute("SELECT id FROM bad", &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(
            session
                .execute("SELECT id FROM bad_like", &[], false)
                .unwrap_err()
                .code,
            1146
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM copied ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("mutated".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
                vec![Cell::Int(10002), Cell::Int(30), Cell::Text("next".into())],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM copied WHERE u=30").rows,
            vec![vec![Cell::Int(10002)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_alter_modify_column_cold_hot_indexes_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-alter-modify-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE items(id INT PRIMARY KEY, u INT UNIQUE, note VARCHAR(20))",
        );
        sql(&mut session, "INSERT INTO items VALUES(1, 10, 'cold')");
        seal_int_rows(&engine, "default.items", &[1]);
        sql(&mut session, "INSERT INTO items VALUES(2, 20, NULL)");

        assert!(
            session
                .execute(
                    "ALTER TABLE items MODIFY COLUMN note VARCHAR(80) NOT NULL DEFAULT 'unknown'",
                    &[],
                    false
                )
                .is_err()
        );
        sql(&mut session, "UPDATE items SET note='hot' WHERE id=2");
        sql(
            &mut session,
            "ALTER TABLE items MODIFY COLUMN note VARCHAR(80) NOT NULL DEFAULT 'unknown'",
        );
        sql(&mut session, "INSERT INTO items(id, u) VALUES(3, 30)");
        let wide = "x".repeat(60);
        sql(
            &mut session,
            &format!("INSERT INTO items VALUES(4, 40, '{wide}')"),
        );

        sql(
            &mut session,
            "ALTER TABLE items ADD COLUMN extra INT DEFAULT 7",
        );
        sql(&mut session, "ALTER TABLE items RENAME COLUMN u TO uk");
        assert_eq!(
            sql(&mut session, "SELECT id FROM items WHERE uk=30").rows,
            vec![vec![Cell::Int(3)]]
        );
        sql(&mut session, "ALTER TABLE items DROP COLUMN extra");
        assert!(
            session
                .execute(
                    "ALTER TABLE items ADD CONSTRAINT fk_bad FOREIGN KEY (id) REFERENCES missing_parent(id)",
                    &[],
                    false
                )
                .is_err()
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "ALTER TABLE items ADD COLUMN bad INT");
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM items WHERE bad IS NULL").rows,
            vec![vec![Cell::Int(4)]]
        );
        sql(&mut session, "ROLLBACK");
        assert!(
            session
                .execute("SELECT bad FROM items", &[], false)
                .is_err()
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, uk, note FROM items ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("cold".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
                vec![Cell::Int(3), Cell::Int(30), Cell::Text("unknown".into())],
                vec![Cell::Int(4), Cell::Int(40), Cell::Text("x".repeat(60))],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM items WHERE uk=10").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_upsert_and_replace_into_cold_hot_savepoint_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-upsert-replace-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE, v INT)",
        );
        sql(
            &mut session,
            "INSERT INTO t VALUES(1, 10, 100),(2, 20, 200)",
        );
        seal_int_rows(&engine, "default.t", &[1, 2]);
        sql(&mut session, "INSERT INTO t VALUES(3, 30, 300)");

        assert_eq!(
            sql(
                &mut session,
                "INSERT IGNORE INTO t VALUES(1, 99, 999),(4, 20, 400),(5, 50, 500)",
            )
            .affected,
            1
        );
        assert_eq!(
            sql(
                &mut session,
                "INSERT INTO t VALUES(1, 10, 10),(3, 30, 30),(6, 60, 600),(6, 60, 40) ON DUPLICATE KEY UPDATE v = v + VALUES(v)",
            )
            .affected,
            4
        );
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(110)],
                vec![Cell::Int(2), Cell::Int(20), Cell::Int(200)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(5), Cell::Int(50), Cell::Int(500)],
                vec![Cell::Int(6), Cell::Int(60), Cell::Int(640)],
            ]
        );

        assert_eq!(
            sql(&mut session, "REPLACE INTO t VALUES(2, 50, 999)").affected,
            3
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM t WHERE u=20").rows,
            Vec::<crate::types::Row>::new()
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM t WHERE u=50").rows,
            vec![vec![Cell::Int(2)]]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES(7, 70, 700)");
        sql(&mut session, "SAVEPOINT sp1");
        sql(
            &mut session,
            "INSERT IGNORE INTO t VALUES(7, 70, 7),(8, 80, 800)",
        );
        sql(
            &mut session,
            "INSERT INTO t VALUES(7, 70, 77) ON DUPLICATE KEY UPDATE v = v + VALUES(v)",
        );
        sql(&mut session, "REPLACE INTO t VALUES(3, 80, 888)");
        sql(&mut session, "ROLLBACK TO sp1");
        sql(&mut session, "COMMIT");

        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(110)],
                vec![Cell::Int(2), Cell::Int(50), Cell::Int(999)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(6), Cell::Int(60), Cell::Int(640)],
                vec![Cell::Int(7), Cell::Int(70), Cell::Int(700)],
            ]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(110)],
                vec![Cell::Int(2), Cell::Int(50), Cell::Int(999)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(6), Cell::Int(60), Cell::Int(640)],
                vec![Cell::Int(7), Cell::Int(70), Cell::Int(700)],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM t WHERE u=50").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_foreign_keys_restrict_cascade_set_null_savepoint_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-fk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE parents(id INT PRIMARY KEY, code INT UNIQUE, name VARCHAR(32))",
        );
        sql(
            &mut session,
            "CREATE TABLE children(
                cid INT PRIMARY KEY,
                pid INT,
                pcode INT,
                label VARCHAR(32),
                INDEX idx_label (label),
                CONSTRAINT fk_pid FOREIGN KEY (pid) REFERENCES parents(id) ON DELETE CASCADE ON UPDATE CASCADE,
                CONSTRAINT fk_pcode FOREIGN KEY (pcode) REFERENCES parents(code) ON DELETE SET NULL ON UPDATE CASCADE
            )",
        );
        sql(
            &mut session,
            "CREATE TABLE strict_children(
                sid INT PRIMARY KEY,
                pid INT NOT NULL,
                CONSTRAINT fk_strict FOREIGN KEY (pid) REFERENCES parents(id) ON DELETE RESTRICT ON UPDATE RESTRICT
            )",
        );
        sql(
            &mut session,
            "INSERT INTO parents VALUES(1, 100, 'alpha'),(2, 200, 'beta'),(3, 300, 'gamma')",
        );
        seal_int_rows(&engine, "default.parents", &[1, 2]);
        sql(
            &mut session,
            "INSERT INTO children VALUES(10, 1, 200, 'c10'),(11, 1, 200, 'c11'),(12, 3, NULL, 'c12')",
        );
        seal_int_rows(&engine, "default.children", &[10]);
        sql(&mut session, "INSERT INTO strict_children VALUES(1, 2)");

        // Duplicate PK + missing parent rejections match row semantics.
        assert_eq!(
            session
                .execute("INSERT INTO children VALUES(10, 1, 200, 'dup')", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        assert_eq!(
            session
                .execute(
                    "INSERT INTO children VALUES(13, 999, 200, 'bad')",
                    &[],
                    false
                )
                .unwrap_err()
                .code,
            1452
        );
        assert_eq!(
            session
                .execute("DELETE FROM parents WHERE id = 2", &[], false)
                .unwrap_err()
                .code,
            1451
        );
        assert!(session.execute("DROP TABLE parents", &[], false).is_err());

        // Cascade delete and SET NULL across cold + hot column rows & indexes.
        sql(&mut session, "DELETE FROM parents WHERE id = 1");
        assert_eq!(
            sql(&mut session, "SELECT cid FROM children ORDER BY cid").rows,
            vec![vec![Cell::Int(12)]]
        );
        sql(&mut session, "DELETE FROM strict_children WHERE sid = 1");
        sql(&mut session, "DELETE FROM parents WHERE id = 2");
        assert_eq!(
            sql(&mut session, "SELECT cid, pid, pcode FROM children").rows,
            vec![vec![Cell::Int(12), Cell::Int(3), Cell::Null]]
        );

        // Self-FK via ALTER TABLE + ON UPDATE CASCADE + savepoint rollback.
        sql(
            &mut session,
            "ALTER TABLE parents ADD CONSTRAINT fk_self FOREIGN KEY (id) REFERENCES parents(id)",
        );
        sql(
            &mut session,
            "INSERT INTO children VALUES(20, 3, 300, 'tag')",
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "SAVEPOINT sp1");
        sql(&mut session, "UPDATE parents SET code = 333 WHERE id = 3");
        assert_eq!(
            sql(&mut session, "SELECT pcode FROM children WHERE cid = 20").rows,
            vec![vec![Cell::Int(333)]]
        );
        sql(&mut session, "ROLLBACK TO sp1");
        sql(
            &mut session,
            "INSERT INTO children VALUES(21, 3, 300, 'kept')",
        );
        sql(&mut session, "COMMIT");

        sql(&mut session, "ALTER TABLE parents DROP FOREIGN KEY fk_self");
        sql(
            &mut session,
            "UPDATE parents SET id = 30, code = 330 WHERE id = 3",
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT cid, pid, pcode, label FROM children WHERE label IN ('tag','kept') ORDER BY cid",
            )
            .rows,
            vec![
                vec![Cell::Int(20), Cell::Int(30), Cell::Int(330), Cell::Text("tag".into())],
                vec![Cell::Int(21), Cell::Int(30), Cell::Int(330), Cell::Text("kept".into())],
            ]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, code FROM parents ORDER BY id").rows,
            vec![vec![Cell::Int(30), Cell::Int(330)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT cid, pid, pcode FROM children ORDER BY cid",
            )
            .rows,
            vec![
                vec![Cell::Int(12), Cell::Int(30), Cell::Null],
                vec![Cell::Int(20), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(21), Cell::Int(30), Cell::Int(330)],
            ]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_fulltext_default_ngram_json_value_postings_savepoint_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-ft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE docs(id INT PRIMARY KEY, title VARCHAR(64), body TEXT, payload JSON, FULLTEXT(title) WITH PARSER ngram)",
        );
        sql(
            &mut session,
            r#"INSERT INTO docs VALUES
                (1, 'vector engine', 'columnar storage with postings', '{"tag":"alphatag"}'),
                (2, 'foreign key', 'referential integrity and cascade', '{"tag":"betatag"}'),
                (3, 'plain row', 'nothing relevant here', '{"tag":"gammatag"}')"#,
        );
        seal_int_rows(&engine, "default.docs", &[1, 2]);
        sql(&mut session, "CREATE FULLTEXT INDEX ft_body ON docs(body)");
        sql(
            &mut session,
            "CREATE FULLTEXT INDEX ft_json ON docs(payload) WITH PARSER json_value",
        );

        let rows = session
            .execute(
                "SELECT id FROM docs WHERE MATCH(body) AGAINST(? IN BOOLEAN MODE) ORDER BY id",
                &[Cell::Text("+columnar +postings".into())],
                false,
            )
            .unwrap()
            .rows;
        assert_eq!(rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(title) AGAINST('vect*' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(payload) AGAINST('+alphatag' IN BOOLEAN MODE)",
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "SAVEPOINT sp1");
        sql(
            &mut session,
            r#"UPDATE docs SET body = 'updated cascade index' WHERE id = 2"#,
        );
        sql(&mut session, "DELETE FROM docs WHERE id = 1");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('cascade' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![vec![Cell::Int(2)]]
        );
        sql(&mut session, "ROLLBACK TO sp1");
        sql(
            &mut session,
            r#"INSERT INTO docs VALUES(4, 'hybrid', 'postings fulltext live', '{"tag":"delta"}')"#,
        );
        sql(
            &mut session,
            r#"UPDATE docs SET body = 'postings updated entry' WHERE id = 2"#,
        );
        sql(&mut session, "DELETE FROM docs WHERE id = 3");
        sql(&mut session, "COMMIT");

        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('postings' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(2)],
                vec![Cell::Int(4)],
            ]
        );
        assert!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('cascade' IN BOOLEAN MODE)",
            )
            .rows
            .is_empty()
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('postings' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(2)],
                vec![Cell::Int(4)],
            ]
        );
        sql(&mut session, "DROP INDEX ft_json ON docs");
        sql(&mut session, "TRUNCATE TABLE docs");
        assert!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('postings' IN BOOLEAN MODE)",
            )
            .rows
            .is_empty()
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_ivfflat_create_incremental_dml_savepoint_truncate_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-ivf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE vecs(id INT PRIMARY KEY, v VECF32(3))",
        );
        sql(
            &mut session,
            "INSERT INTO vecs VALUES(1, '[0,0,0]'),(2, '[10,10,10]'),(3, '[0.2,0,0]')",
        );
        seal_int_rows(&engine, "default.vecs", &[1, 2]);
        sql(
            &mut session,
            "CREATE INDEX idx_vec USING ivfflat ON vecs(v) LISTS = 2 OP_TYPE 'vector_l2_ops'",
        );

        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[0.05,0,0]') LIMIT 2",
            )
            .rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "SAVEPOINT sp1");
        sql(&mut session, "INSERT INTO vecs VALUES(4, '[0.05,0,0]')");
        sql(&mut session, "ROLLBACK TO sp1");
        sql(&mut session, "INSERT INTO vecs VALUES(5, '[9.9,0,0]')");
        sql(
            &mut session,
            "UPDATE vecs SET id = 30, v = '[0.01,0,0]' WHERE id = 3",
        );
        sql(&mut session, "DELETE FROM vecs WHERE id = 2");
        sql(&mut session, "COMMIT");

        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[0.02,0,0]') LIMIT 2",
            )
            .rows,
            vec![vec![Cell::Int(30)], vec![Cell::Int(1)]]
        );

        // Verify keyless IVFFLAT column table too.
        sql(
            &mut session,
            "CREATE TABLE vecs_nopk(label VARCHAR(16), v VECF32(2), INDEX idx_np USING ivfflat (v) lists = 1 op_type 'vector_l2_ops')",
        );
        sql(
            &mut session,
            "INSERT INTO vecs_nopk VALUES('far', '[10,10]'),('near', '[0,1]')",
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT label FROM vecs_nopk ORDER BY l2_distance(v, '[0,0]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Text("near".into())]]
        );
        sql(
            &mut session,
            "ALTER TABLE vecs_nopk ADD COLUMN tag INT DEFAULT 1",
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[10,0,0]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Int(5)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT label FROM vecs_nopk ORDER BY l2_distance(v, '[0,0]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Text("near".into())]]
        );
        sql(&mut session, "TRUNCATE TABLE vecs");
        sql(&mut session, "INSERT INTO vecs VALUES(9, '[1,2,3]')");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[1,2,3]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Int(9)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_deleted_account_view_rebinds_only_to_its_frozen_database() {
    let path = r17b_test_path("account-view");
    let restore = "RESTORE ACCOUNT original{snapshot=saved}";
    let read = "SELECT id FROM app.visible";
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let old = engine
            .create_internal_account("original", "owner", [2; 20])
            .unwrap();
        let mut source = engine.session_for_tenant(old).unwrap();
        for statement in [
            "CREATE DATABASE app",
            "USE app",
            "CREATE TABLE t(id INT PRIMARY KEY)",
            "INSERT INTO t VALUES(1)",
            "CREATE VIEW visible AS SELECT * FROM t",
            "CREATE VIEW nested AS SELECT id FROM visible",
        ] {
            sql(&mut source, statement);
        }
        assert!(
            sys.execute(
                "CREATE SNAPSHOT nested_view FOR ACCOUNT original",
                &[],
                false
            )
            .is_err()
        );
        sql(&mut source, "DROP VIEW nested");
        sql(&mut source, "CREATE DATABASE unrelated");
        sql(
            &mut source,
            "CREATE TABLE unrelated.other(id INT PRIMARY KEY)",
        );
        sql(
            &mut source,
            "CREATE VIEW external_v AS SELECT id FROM unrelated.other",
        );
        assert!(
            sys.execute("CREATE SNAPSHOT cross_db FOR ACCOUNT original", &[], false)
                .is_err()
        );
        sql(&mut source, "DROP VIEW external_v");
        sql(&mut sys, "CREATE SNAPSHOT saved FOR ACCOUNT original");
        sql(&mut source, "INSERT INTO t VALUES(2)");
        assert!(
            source
                .execute("SELECT * FROM app.visible{snapshot='saved'}", &[], false)
                .is_err()
        );
        sql(&mut sys, "DROP ACCOUNT original");
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(restore, &[], false).unwrap_err().code, 1037);
        assert!(
            engine
                .internal_account_admin("original", "owner")
                .unwrap()
                .is_none()
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        sql(&mut sys, restore);
        let id = engine
            .internal_account_admin("original", "owner")
            .unwrap()
            .unwrap()
            .tenant;
        let mut account = engine.session_for_tenant(id).unwrap();
        assert_eq!(sql(&mut account, read).rows, vec![vec![Cell::Int(1)]]);
        sql(&mut account, "INSERT INTO app.t VALUES(3)");
        assert_eq!(sql(&mut account, read).rows.len(), 2);
        sql(&mut sys, restore);
        sql(&mut sys, "DROP SNAPSHOT saved");
    }
    {
        let engine = Engine::open(&path).unwrap();
        let id = engine
            .internal_account_admin("original", "owner")
            .unwrap()
            .unwrap()
            .tenant;
        assert_eq!(
            sql(&mut engine.session_for_tenant(id).unwrap(), read).rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_publications_follow_cluster_and_account_scope() {
    let path = r17b_test_path("restore-pubs");
    let cluster = "RESTORE CLUSTER{snapshot=saved}";
    let account = "RESTORE ACCOUNT sys{snapshot=saved}";
    let read = "SELECT id FROM shared.t";
    let id;
    {
        let engine = Engine::open(&path).unwrap();
        id = engine
            .create_internal_account("consumer", "owner", [4; 20])
            .unwrap();
        let mut sys = engine.session();
        let mut user = engine.session_for_tenant(id).unwrap();
        for statement in [
            "CREATE DATABASE app",
            "CREATE TABLE app.t(id INT PRIMARY KEY)",
            "INSERT INTO app.t VALUES(1)",
            "CREATE PUBLICATION original DATABASE app ACCOUNT consumer",
            "CREATE SNAPSHOT saved FOR CLUSTER",
            "DROP PUBLICATION original",
            "CREATE PUBLICATION later DATABASE app ACCOUNT consumer",
            "INSERT INTO app.t VALUES(2)",
        ] {
            sql(&mut sys, statement);
        }
        assert!(sys.execute("DROP DATABASE app", &[], false).is_err());
        assert!(user.execute(cluster, &[], false).is_err());
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(cluster, &[], false).unwrap_err().code, 1037);
        assert_eq!(
            sql(&mut sys, "SHOW PUBLICATIONS").rows[0][0],
            Cell::Text("later".into())
        );
        assert_eq!(sql(&mut sys, "SELECT id FROM app.t").rows.len(), 2);
        sql(&mut sys, cluster);
        assert_eq!(
            sql(&mut sys, "SHOW PUBLICATIONS").rows[0][0],
            Cell::Text("original".into())
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let mut user = engine.session_for_tenant(id).unwrap();
        sql(
            &mut user,
            "CREATE DATABASE shared FROM sys PUBLICATION original",
        );
        assert_eq!(sql(&mut user, read).rows, vec![vec![Cell::Int(1)]]);
        assert!(
            user.execute("INSERT INTO shared.t VALUES(3)", &[], false)
                .is_err()
        );
        assert!(sys.execute(cluster, &[], false).is_err());
        assert_eq!(sql(&mut user, read).rows.len(), 1);
        sql(&mut sys, account);
        assert!(sql(&mut sys, "SHOW PUBLICATIONS").rows.is_empty());
        assert!(user.execute(read, &[], false).is_err());
        assert_eq!(sql(&mut sys, "SELECT id FROM app.t").rows.len(), 1);
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert!(
            sql(&mut engine.session(), "SHOW PUBLICATIONS")
                .rows
                .is_empty()
        );
        assert!(
            engine
                .session_for_tenant(id)
                .unwrap()
                .execute(read, &[], false)
                .is_err()
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_wide_text_series_stream_and_fallback() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("wide-text-stream");
    let n = BLOCK_MAX_ROWS;
    let statement = format!(
        "INSERT INTO wt(b,a) SELECT repeat('ab',600) AS v,result FROM generate_series(1,{n}) g"
    );
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE wt(a INT, b TEXT)");
        sql(&mut r, "BEGIN");
        let count = "SELECT count(*) FROM wt";
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(0)]]);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(w.execute(&statement, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
        assert_eq!(sql(&mut w, count).rows, vec![vec![Cell::Int(0)]]);
        {
            let snap = engine.db.begin_read().unwrap();
            assert!(
                r17b_mobj_files(snap.column_object_root().unwrap()).is_empty(),
                "rejected bulk load left an object"
            );
        }
        assert_eq!(sql(&mut w, &statement).affected, n as u64);
        // Wide text does not fit one scannable block. The committed insert is
        // three blocks, and the rejected attempt above left none behind.
        {
            let snap = engine.db.begin_read().unwrap();
            assert_eq!(r17b_mobj_files(snap.column_object_root().unwrap()).len(), 3);
        }
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(0)]]);
        sql(&mut r, "COMMIT");
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(n as i64)]]);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        sql(
            &mut w,
            "INSERT INTO wt SELECT result,repeat('x',result) FROM generate_series(1,2) g",
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(
                &mut r,
                "SELECT b FROM wt WHERE a=2 ORDER BY length(b) LIMIT 1"
            )
            .rows,
            vec![vec![Cell::Text("xx".into())]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT b FROM wt WHERE a=3").rows,
            vec![vec![Cell::Text("ab".repeat(600))]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn parenthesized_insert_select_keeps_inner_clauses_and_rejects_outer_limit() {
    let path = r17b_test_path("insert-parens");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(&mut w, "CREATE TABLE dst(a INT PRIMARY KEY,b INT)");
        assert_eq!(
            sql(
                &mut w,
                "INSERT INTO dst (SELECT result,7 FROM generate_series(1,4) g LIMIT 2)"
            )
            .affected,
            2
        );
        assert!(
            w.execute(
                "INSERT INTO dst (SELECT result,8 FROM generate_series(5,8) g) LIMIT 1",
                &[],
                false
            )
            .is_err()
        );
        assert_eq!(
            sql(&mut w, "SELECT * FROM dst ORDER BY a").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(7)],
                vec![Cell::Int(2), Cell::Int(7)]
            ]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn private_delete_reads_fragments_by_statement_and_preserves_savepoint() {
    let path = r17b_test_path("private-delete");
    WriteTransaction::set_sql_spill_rows_for_test(16);
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE h(k INT)");
        sql(
            &mut w,
            "INSERT INTO h SELECT result FROM generate_series(1,128) g",
        );
        sql(&mut w, "BEGIN");
        sql(&mut w, "INSERT INTO h SELECT * FROM h");
        sql(&mut w, "SAVEPOINT before_delete");
        WriteTransaction::take_sql_merge_reads_for_test();
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k>1").affected, 254);
        let delete_reads = WriteTransaction::take_sql_merge_reads_for_test();
        let count = "SELECT COUNT(*) FROM h";
        assert_eq!(sql(&mut w, count).rows, vec![vec![Cell::Int(2)]]);
        let scan_reads = WriteTransaction::take_sql_merge_reads_for_test();
        let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
            panic!("expected native writer")
        };
        let pieces = tx.sql_private_fragment_count_for_test();
        assert!(pieces >= 16);
        println!("fragments={pieces} DELETE={delete_reads} scan={scan_reads}");
        assert!(
            delete_reads <= 2 * pieces && scan_reads <= 3 * pieces,
            "fragments={pieces} DELETE={delete_reads} scan={scan_reads}"
        );
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(128)]]);
        sql(&mut w, "ROLLBACK TO SAVEPOINT before_delete");
        assert_eq!(sql(&mut w, count).rows, vec![vec![Cell::Int(256)]]);
        assert_eq!(sql(&mut w, "UPDATE h SET k=0 WHERE k=1").affected, 2);
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k>1").affected, 254);
        assert_eq!(
            sql(&mut w, "SELECT k FROM h").rows,
            vec![vec![Cell::Int(0)]; 2]
        );
        sql(&mut w, "COMMIT");
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(2)]]);
    }
    WriteTransaction::set_sql_spill_rows_for_test(4);
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_append_commit_streams_sparse_deletes_within_merge_budget() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("commit-hidden-append");
    let totals = "SELECT COUNT(*), SUM(a) FROM t";
    let initial = vec![vec![Cell::Int(2), Cell::Int(301)]];
    let expected = vec![vec![Cell::Int(96), Cell::Int(4754)]];
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE t(a INT)");
        sql(&mut writer, "INSERT INTO t VALUES(150),(151)");
        for fail in [true, false] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "INSERT INTO t SELECT * FROM generate_series(1,96) g",
            );
            sql(&mut writer, "SAVEPOINT before_delete");
            sql(&mut writer, "DELETE FROM t WHERE a>40");
            sql(&mut writer, "ROLLBACK TO SAVEPOINT before_delete");
            assert_eq!(
                sql(&mut writer, "DELETE FROM t WHERE a=53 OR a=150").affected,
                2
            );
            assert_eq!(sql(&mut writer, totals).rows, expected);
            assert_eq!(sql(&mut reader, totals).rows, initial);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(fail));
            let previous = WriteTransaction::set_sql_merge_bytes_for_test(1024);
            let result = writer.execute("COMMIT", &[], false);
            WriteTransaction::set_sql_merge_bytes_for_test(previous);
            if fail {
                let error = result.unwrap_err();
                assert!(
                    error.message.contains("injected column bulk load"),
                    "{error:?}"
                );
                assert_eq!(sql(&mut reader, totals).rows, initial);
                let snap = engine.db.begin_read().unwrap();
                assert!(r17b_mobj_files(snap.column_object_root().unwrap()).is_empty());
            } else {
                result.unwrap();
                assert_eq!(sql(&mut reader, totals).rows, expected);
            }
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut s = engine.session();
        assert_eq!(sql(&mut s, totals).rows, expected);
        assert_eq!(
            sql(&mut s, "DELETE FROM t WHERE a BETWEEN 52 AND 54").affected,
            2
        );
        assert_eq!(
            sql(&mut s, totals).rows,
            vec![vec![Cell::Int(94), Cell::Int(4648)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_append_commit_rejects_mixed_and_corrupt_writes_and_recovers_unknown() {
    let path = r17b_test_path("commit-hidden-fences");
    let count = "SELECT COUNT(*) FROM t";
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(a INT)");
        sql(&mut w, "CREATE TABLE u(a INT)");
        for case in ["mixed", "corrupt", "unknown"] {
            sql(&mut w, "BEGIN");
            sql(
                &mut w,
                "INSERT INTO t SELECT * FROM generate_series(1,96) g",
            );
            if case == "mixed" {
                sql(&mut w, "INSERT INTO u VALUES(10)");
            }
            let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
                panic!("expected native writer")
            };
            if case == "corrupt" {
                tx.corrupt_sql_private_for_test().unwrap();
            }
            if case == "unknown" {
                crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|f| f.set(true));
            }
            let old = WriteTransaction::set_sql_merge_bytes_for_test(1024);
            let result = w.execute("COMMIT", &[], false);
            WriteTransaction::set_sql_merge_bytes_for_test(old);
            let error = result.unwrap_err();
            if case == "unknown" {
                assert!(
                    error.fatal && error.message.contains("txn_id="),
                    "{error:?}"
                );
                assert!(engine.stopped.load(Ordering::Acquire));
            } else {
                assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(0)]]);
                assert_eq!(
                    sql(&mut r, "SELECT COUNT(*) FROM u").rows,
                    vec![vec![Cell::Int(0)]]
                );
                let snap = engine.db.begin_read().unwrap();
                assert!(r17b_mobj_files(snap.column_object_root().unwrap()).is_empty());
            }
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(sql(&mut s, count).rows, vec![vec![Cell::Int(96)]]);
        let snap = engine.db.begin_read().unwrap();
        assert_eq!(r17b_mobj_files(snap.column_object_root().unwrap()).len(), 1);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn indexed_update_resolves_layout_once_per_statement() {
    use crate::storage::COLUMN_TABLE_LOOKUPS;
    let path = r17b_test_path("update-layout");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(
            &mut w,
            "CREATE TABLE t(id BIGINT PRIMARY KEY, v BIGINT NOT NULL, INDEX k(v))",
        );
        sql(
            &mut w,
            "INSERT INTO t SELECT *,* FROM generate_series(1,128) g",
        );
        let mut probes = Vec::new();
        for n in [2, 128] {
            sql(&mut w, "BEGIN");
            COLUMN_TABLE_LOOKUPS.with(|c| c.set(0));
            let update = format!("UPDATE t SET v=v+1000 WHERE id <= {n}");
            assert_eq!(sql(&mut w, &update).affected, n);
            probes.push(COLUMN_TABLE_LOOKUPS.with(|c| c.replace(0)));
            let query = "SELECT id FROM t WHERE v=1001";
            assert_eq!(sql(&mut w, query).rows, vec![vec![Cell::Int(1)]]);
            assert!(sql(&mut r, query).rows.is_empty());
            sql(&mut w, if n == 2 { "ROLLBACK" } else { "COMMIT" });
        }
        assert!(probes[0] > 0);
        assert_eq!(
            probes[0], probes[1],
            "metadata lookups must not scale with changed rows"
        );
        assert!(sql(&mut r, "SELECT id FROM t WHERE v=1").rows.is_empty());
        assert_eq!(
            sql(&mut r, "SELECT id FROM t WHERE v=1128").rows,
            vec![vec![Cell::Int(128)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_delete_builds_keys_only_for_selected_rows() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("delete-filter-keys");
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE t(a INT)");
        sql(
            &mut writer,
            "INSERT INTO t SELECT * FROM generate_series(1,128) g",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "INSERT INTO t VALUES(NULL),(17),(99),(17)");
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        assert_eq!(
            sql(&mut writer, "DELETE FROM t WHERE a=17 LIMIT 2").affected,
            2
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.replace(0)), 2);
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*),COUNT(a) FROM t").rows,
            vec![vec![Cell::Int(130), Cell::Int(129)]]
        );
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(128)]]
        );
        assert!(
            writer
                .execute("DELETE FROM t WHERE a=1 OR BIN('bad')='0'", &[], false)
                .is_err()
        );
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM t WHERE a=1").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut writer, "ROLLBACK");
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM t WHERE a=17").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_mixed_series_checks_width_and_index_maintenance() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("mixed-series");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(
            &mut w,
            "CREATE TABLE docs(id INT PRIMARY KEY,b VARCHAR(12),c VARCHAR(16),FULLTEXT ft (c) WITH PARSER ngram)",
        );
        sql(&mut w, "CREATE TABLE raw(id INT,b VARCHAR(16))");
        sql(
            &mut w,
            "CREATE TABLE marked(id INT PRIMARY KEY,b VARCHAR(16),FULLTEXT ft (b))",
        );
        sql(
            &mut w,
            "CREATE TABLE short(id INT PRIMARY KEY,b VARCHAR(2))",
        );
        for statement in [
            "INSERT INTO docs(c,id,b) SELECT NULL,result,'sample' FROM generate_series(1,5) g"
                .to_string(),
            format!("INSERT INTO raw SELECT result, -7 FROM generate_series(1,{BLOCK_MAX_ROWS}) g"),
        ] {
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
            let e = w.execute(&statement, &[], false).unwrap_err();
            assert!(e.message.contains("injected column bulk load"), "{e:?}");
            assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
            sql(&mut w, &statement);
        }
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*),COUNT(c) FROM docs").rows,
            vec![vec![Cell::Int(5), Cell::Int(0)]]
        );
        sql(&mut w, "UPDATE docs SET c='columnar' WHERE id=3");
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        sql(
            &mut w,
            "INSERT INTO marked SELECT result,'sample' FROM generate_series(1,3) g",
        );
        assert!(
            w.execute(
                "INSERT INTO short SELECT result,'abc' FROM generate_series(1,4) g",
                &[],
                false
            )
            .is_err()
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM short").rows,
            vec![vec![Cell::Int(0)]]
        );
        sql(
            &mut w,
            "INSERT INTO short SELECT result,'ab' FROM generate_series(1,4) g",
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(
                &mut r,
                "SELECT id,b FROM docs WHERE MATCH(c) AGAINST('columnar' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(3), Cell::Text("sample".into())]]
        );
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM raw WHERE b='-7'").rows,
            vec![vec![Cell::Int(BLOCK_MAX_ROWS as i64)]]
        );
        assert_eq!(
            sql(
                &mut r,
                "SELECT COUNT(*) FROM marked WHERE MATCH(b) AGAINST('sample' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_append_commit_reuses_blocks_only_after_format_activation() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("format-bound-append");
    let n = BLOCK_MAX_ROWS;
    let load = format!("INSERT INTO t SELECT result FROM generate_series(1,{n}) g");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(a INT)");
        sql(&mut w, "BEGIN");
        sql(&mut w, &load);
        sql(&mut w, "COMMIT");
        sql(&mut w, "CREATE TABLE seed(a INT)");
        sql(&mut w, &load.replace("INTO t", "INTO seed"));
        for fail in [true, false] {
            sql(&mut w, "BEGIN");
            sql(&mut w, &load);
            assert_eq!(sql(&mut w, "DELETE FROM t WHERE a=7").affected, 2);
            assert_eq!(
                sql(&mut r, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(n as i64)]]
            );
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(fail));
            let result = w.execute("COMMIT", &[], false);
            if fail {
                assert!(
                    result
                        .unwrap_err()
                        .message
                        .contains("injected column bulk load")
                );
                assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
                assert_eq!(
                    sql(&mut r, "SELECT COUNT(*) FROM t").rows,
                    vec![vec![Cell::Int(n as i64)]]
                );
            } else {
                result.unwrap();
            }
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int((2 * n - 2) as i64)]]
        );
        assert!(sql(&mut r, "SELECT a FROM t WHERE a=7").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_ignore_filters_visible_keys_before_publish() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("ignore-hot-series");
    let count = BLOCK_MAX_ROWS as i64 + 4;
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(&mut w, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(
            &mut w,
            &format!("INSERT INTO t VALUES (1,-1),(2,-2),(3,-3),({count},-4)"),
        );
        sql(&mut w, "DELETE FROM t WHERE id IN (2,3)");
        sql(&mut w, "INSERT INTO t VALUES (3,-5)");
        let stmt = format!(
            "INSERT IGNORE INTO t(v,id) SELECT result,result FROM generate_series({count},1,-1) g"
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = w.execute(&stmt, &[], false);
        let missed = FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false));
        assert!(!missed, "did not reach bulk publication");
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(3)]]
        );
        assert_eq!(sql(&mut w, &stmt).affected, (count - 3) as u64);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert_eq!(
            sql(
                &mut w,
                "INSERT IGNORE INTO t SELECT result,0 FROM generate_series(1,3) g"
            )
            .affected,
            0
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        sql(&mut w, "CREATE TABLE other(id INT PRIMARY KEY,v INT)");
        sql(&mut w, "INSERT INTO other VALUES(1,42),(2,43)");
        assert_eq!(
            sql(
                &mut w,
                "INSERT IGNORE INTO other SELECT result,0 FROM generate_series(1,2) g"
            )
            .affected,
            0
        );
        assert_eq!(
            sql(
                &mut w,
                "INSERT IGNORE INTO other SELECT result % 2,result FROM generate_series(1,4) g"
            )
            .affected,
            1
        );
        assert_eq!(
            sql(&mut w, "SELECT v FROM other WHERE id=0").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(count)]]
        );
        assert_eq!(
            sql(
                &mut r,
                &format!("SELECT v FROM t WHERE id IN (1,2,3,{count}) ORDER BY id")
            )
            .rows,
            vec![
                vec![Cell::Int(-1)],
                vec![Cell::Int(2)],
                vec![Cell::Int(-5)],
                vec![Cell::Int(-4)]
            ]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_string_quotes_preserve_stream_and_width() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-quoted");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        for (name, expr, value) in [
            ("plain", r#""abc""#, "abc"),
            ("repeated", r#"REPEAT("x",3)"#, "xxx"),
            ("single", "'abc'", "abc"),
        ] {
            sql(
                &mut s,
                &format!("CREATE TABLE {name}(id INT PRIMARY KEY, v VARCHAR(3))"),
            );
            let stmt = format!("INSERT INTO {name} SELECT result,{expr} FROM generate_series(5) g");
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
            let result = s.execute(&stmt, &[], false);
            let missed = FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false));
            assert!(!missed, "missed bulk publication for {expr}");
            assert!(
                result
                    .unwrap_err()
                    .message
                    .contains("injected column bulk load")
            );
            assert_eq!(sql(&mut s, &stmt).affected, 5);
            assert_eq!(
                sql(&mut s, &format!("SELECT v FROM {name} WHERE id=2")).rows,
                vec![vec![Cell::Text(value.into())]]
            );
        }
        sql(
            &mut s,
            "CREATE TABLE narrow(id INT PRIMARY KEY,v VARCHAR(2))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(
            s.execute(
                r#"INSERT INTO narrow SELECT result,"long" FROM generate_series(2) g"#,
                &[],
                false
            )
            .is_err()
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(&mut s, "SELECT COUNT(*) FROM narrow").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_fulltext_dense_and_sparse_candidates_share_visibility() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("dense-fulltext");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE docs(id INT PRIMARY KEY, body VARCHAR(80))",
        );
        sql(
            &mut session,
            "INSERT INTO docs SELECT result, 'common words' FROM generate_series(1,8192) g",
        );
        sql(&mut session, "INSERT INTO docs VALUES (0,'rare term')");
        sql(&mut session, "CREATE FULLTEXT INDEX ft ON docs(body)");
        let dense =
            "SELECT COUNT(*) FROM docs WHERE MATCH(body) AGAINST('+common +words' IN BOOLEAN MODE)";
        let sparse = "SELECT id FROM docs WHERE MATCH(body) AGAINST('rare' IN BOOLEAN MODE)";
        COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
        assert_eq!(sql(&mut session, dense).rows, vec![vec![Cell::Int(8192)]]);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.replace(0)), 8193);
        assert_eq!(sql(&mut session, sparse).rows, vec![vec![Cell::Int(0)]]);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.replace(0)), 1);
        sql(&mut session, "BEGIN");
        sql(&mut session, "DELETE FROM docs WHERE id=3");
        sql(
            &mut session,
            "UPDATE docs SET body='common only' WHERE id=5",
        );
        COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
        assert_eq!(sql(&mut session, dense).rows, vec![vec![Cell::Int(8190)]]);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.replace(0)), 8192);
        sql(&mut session, "INSERT INTO docs VALUES (-1,'common words')");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('common' IN BOOLEAN MODE) LIMIT 1"
            )
            .rows,
            vec![vec![Cell::Int(-1)]]
        );
        sql(&mut session, "ROLLBACK");
        assert_eq!(sql(&mut session, dense).rows, vec![vec![Cell::Int(8192)]]);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_fulltext_text_json_checks_existing_and_new_rows() {
    let path = r17b_test_path("json-text-validation");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE docs(id INT PRIMARY KEY, a TEXT, b VARCHAR(120))",
        );
        sql(
            &mut session,
            r#"INSERT INTO docs VALUES (1,'["green"]','{"x":"blue"}'),(2,'bad','true')"#,
        );
        let create = "CREATE FULLTEXT INDEX ft ON docs(a,b) WITH PARSER json";
        assert!(session.execute(create, &[], false).is_err());
        sql(&mut session, "DELETE FROM docs WHERE id=2");
        sql(&mut session, create);
        assert!(
            session
                .execute(
                    "INSERT INTO docs VALUES(2,'[]','[]'),(3,'bad','true')",
                    &[],
                    false
                )
                .is_err()
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM docs").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            session
                .execute("UPDATE docs SET a='bad' WHERE id=1", &[], false)
                .is_err()
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, r#"UPDATE docs SET a='["orange"]' WHERE id=1"#);
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('+orange +blue' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut session, "ROLLBACK");
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('+green +blue' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_injective_concat_and_bigint_width() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-concat");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        sql(
            &mut s,
            "CREATE TABLE docs(id VARCHAR(6) PRIMARY KEY, n INT)",
        );
        sql(
            &mut s,
            "CREATE TABLE ints(id BIGINT PRIMARY KEY, n VARCHAR(16))",
        );
        sql(&mut s, "CREATE TABLE small(id VARCHAR(3) PRIMARY KEY)");
        for statement in [
            r#"INSERT INTO docs SELECT "a" || 'bc' || result,7 FROM generate_series(-10,9) g"#,
            "INSERT INTO ints SELECT result,result%3 FROM generate_series(-10,9) g",
        ] {
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
            let result = s.execute(statement, &[], false);
            assert!(
                !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
                "missed publication for {statement}"
            );
            assert!(
                result
                    .unwrap_err()
                    .message
                    .contains("injected column bulk load")
            );
            assert_eq!(sql(&mut s, statement).affected, 20);
        }
        assert_eq!(
            sql(&mut s, "SELECT n FROM docs WHERE id='abc-10'").rows,
            vec![vec![Cell::Int(7)]]
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(
            s.execute(
                "INSERT INTO small SELECT CONCAT('ab',result) FROM generate_series(8,10) g",
                &[],
                false
            )
            .is_err()
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(&mut s, "SELECT COUNT(*) FROM small").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(
            s.execute(
                "INSERT INTO small SELECT CONCAT('a',result%2) FROM generate_series(1,4) g",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1062
        );
        assert_eq!(
            sql(
                &mut s,
                "INSERT INTO small SELECT CONCAT('b',result,'a') FROM generate_series(3) g"
            )
            .affected,
            3
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT COUNT(*) FROM docs").rows,
            vec![vec![Cell::Int(20)]]
        );
        assert_eq!(
            sql(&mut s, "SELECT n FROM ints WHERE id=8").rows,
            vec![vec![Cell::Text("2".into())]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_nullable_unique_projection_and_transitions() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-null-unique");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        sql(
            &mut s,
            "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY u(a,b))",
        );
        let load =
            "INSERT INTO t(b,id,a) SELECT NULL,result,result%2 FROM generate_series(1,8193) g";
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let failed = s.execute(load, &[], false);
        assert!(
            !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
            "missed publication"
        );
        assert!(
            failed
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM t").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(sql(&mut s, load).affected, 8193);
        sql(&mut s, "UPDATE t SET b=5 WHERE id=1");
        assert_eq!(
            s.execute("UPDATE t SET b=5 WHERE id=3", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut s, "BEGIN");
        sql(&mut s, "UPDATE t SET b=NULL WHERE id=1");
        sql(&mut s, "UPDATE t SET b=5 WHERE id=3");
        sql(&mut s, "ROLLBACK");
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=1 AND b=5").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(
            &mut s,
            "CREATE TABLE blocked(id INT PRIMARY KEY,a INT,b INT,UNIQUE KEY u(a,b),UNIQUE KEY other_key(a))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = s.execute(
            "INSERT INTO blocked SELECT result,result%2,NULL FROM generate_series(1,4) g",
            &[],
            false,
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(result.unwrap_err().code, 1062);
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM blocked").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM t WHERE b IS NULL").rows,
            vec![vec![Cell::Int(8192)]]
        );
        sql(&mut s, "UPDATE t SET b=NULL WHERE id=1");
        sql(&mut s, "UPDATE t SET b=5 WHERE id=3");
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=1 AND b=5").rows,
            vec![vec![Cell::Int(3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn integer_block_delete_reuses_verified_offsets_without_caching_visibility() {
    use crate::storage::column_layout::{bulk_load::BLOCK_MAX_ROWS, take_hidden_id_decodes};
    let path = r17b_test_path("integer-block-delete");
    let n = BLOCK_MAX_ROWS as i64;
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(k BIGINT PRIMARY KEY,v INT)");
        sql(
            &mut w,
            &format!(
                "INSERT INTO t SELECT result,result%3 FROM generate_series(-100,{}) g",
                n - 101
            ),
        );
        for end in ["ROLLBACK", "COMMIT"] {
            sql(&mut w, "BEGIN");
            take_hidden_id_decodes();
            assert_eq!(
                sql(&mut w, "DELETE FROM t WHERE k>=-32 AND k<32").affected,
                64
            );
            let staged = take_hidden_id_decodes();
            assert_eq!(
                sql(&mut r, "SELECT count(*) FROM t").rows,
                vec![vec![Cell::Int(n)]]
            );
            take_hidden_id_decodes();
            sql(&mut w, end);
            let published = take_hidden_id_decodes();
            assert!(
                (1..=4).contains(&staged) && published <= 4,
                "staged {staged}, published {published}"
            );
        }
        sql(&mut w, "INSERT INTO t VALUES(-1,77)");
        sql(&mut w, "UPDATE t SET k=9000 WHERE k=32");
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=-1").rows,
            vec![vec![Cell::Int(77)]]
        );
        assert!(sql(&mut r, "SELECT v FROM t WHERE k=32").rows.is_empty());
        sql(&mut w, "CREATE TABLE gaps(k INT PRIMARY KEY)");
        sql(
            &mut w,
            "INSERT INTO gaps SELECT result FROM generate_series(-200,200,2) g",
        );
        assert_eq!(
            sql(&mut w, "DELETE FROM gaps WHERE k>=-8 AND k<8").affected,
            8
        );
        sql(&mut w, "INSERT INTO gaps VALUES(-1)");
        assert_eq!(
            w.execute("INSERT INTO gaps VALUES(8)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=9000").rows,
            vec![vec![Cell::Int(2)]]
        );
        assert_eq!(
            sql(&mut r, "SELECT count(*) FROM t").rows,
            vec![vec![Cell::Int(n - 63)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_typed_append_retains_source_order_and_statement_atomicity() {
    let path = r17b_test_path("hidden-typed-append");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut w = engine.session();
    let mut r = engine.session();
    sql(&mut w, "CREATE TABLE t(a INT NOT NULL, b VARCHAR(8))");
    sql(&mut w, "INSERT INTO t VALUES (1,'x'),(1,NULL)");
    sql(&mut w, "BEGIN");
    assert_eq!(sql(&mut w, "INSERT INTO t SELECT * FROM t").affected, 2);
    sql(&mut w, "SAVEPOINT start_append");
    assert_eq!(sql(&mut w, "INSERT INTO t SELECT * FROM t").affected, 4);
    assert_eq!(
        sql(&mut w, "SELECT COUNT(*),COUNT(b) FROM t").rows,
        vec![vec![Cell::Int(8), Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut r, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut w, "ROLLBACK TO SAVEPOINT start_append");
    assert_eq!(
        sql(&mut w, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(4)]]
    );
    sql(&mut w, "ROLLBACK");
    sql(&mut w, "BEGIN");
    assert!(
        w.execute("INSERT INTO t SELECT NULL,b FROM t", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut w, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut w,
            "INSERT INTO t(b,a) SELECT 'data',result FROM generate_series(1,5000) g"
        )
        .affected,
        5000
    );
    let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
        panic!("expected private writes")
    };
    assert!(tx.column_appends_only());
    let mut last = 0;
    let mut n = 0;
    tx.for_each_column_row(|_, _, _, row| {
        n += 1;
        assert!(row.row_id > last && row.expected.is_none());
        last = row.row_id;
        assert_eq!(row.row, Some(vec![Cell::Int(n), Cell::Text("data".into())]));
        Ok(())
    })
    .unwrap();
    assert_eq!(n, 5000);
    sql(&mut w, "COMMIT");
    drop((w, r, engine));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*),COUNT(b),MAX(a) FROM t").rows,
        vec![vec![Cell::Int(5002), Cell::Int(5001), Cell::Int(5000)]]
    );
    drop((s, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_integer_projection_matches_scalar_execution() {
    let path = r17b_test_path("integer-projection");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for (table, projection, src) in [
            (
                "descending_ids",
                "result AS n, *, result",
                "generate_series(9,-13,-4)",
            ),
            ("empty_ids", "*, result, *", "generate_series(1,0,2)"),
            (
                "mixed_ids",
                "result, result % 3, 7",
                "generate_series(-8,8,2)",
            ),
            (
                "filtered_ids",
                "result, *, *",
                "generate_series(1,6) s WHERE result > 2 LIMIT 2",
            ),
        ] {
            sql(
                &mut session,
                &format!("CREATE TABLE {table}(a INT PRIMARY KEY, b BIGINT, c INT)"),
            );
            let query = format!("SELECT {projection} FROM {src}");
            let mut expected = sql(&mut session, &query).rows;
            expected.sort_by_key(|row| match row[0] {
                Cell::Int(n) => n,
                _ => unreachable!(),
            });
            let insert = format!("INSERT INTO {table}(a,c,b) {query}");
            assert_eq!(sql(&mut session, &insert).affected, expected.len() as u64);
            assert_eq!(
                sql(
                    &mut session,
                    &format!("SELECT a,c,b FROM {table} ORDER BY a")
                )
                .rows,
                expected
            );
        }
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_series_assigns_literals_and_rolls_back_late_overflow() {
    let path = r17b_test_path("staged-literal");
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(a INT, b VARCHAR(4), c BIGINT)");
        sql(&mut w, "BEGIN");
        assert_eq!(sql(&mut w,r#"INSERT INTO t(c,b,a) SELECT *, "数据", result AS n FROM generate_series(3,-1,-2) g"#).affected,3);
        let expected = vec![-1, 1, 3]
            .into_iter()
            .map(|n| vec![Cell::Int(n), Cell::Text("数据".into()), Cell::Int(n)])
            .collect::<Vec<_>>();
        let read = "SELECT a,b,c FROM t ORDER BY a";
        assert_eq!(sql(&mut w, read).rows, expected);
        assert!(sql(&mut r, read).rows.is_empty());
        for bad in [
            "INSERT INTO t SELECT *, 'x', * FROM generate_series(2147483646,2147483649) g",
            "INSERT INTO t SELECT *, 'toolong', * FROM generate_series(2) g",
            "INSERT INTO t SELECT unknown, 'x', * FROM generate_series(2) g",
        ] {
            assert!(w.execute(bad, &[], false).is_err(), "{bad}");
            assert_eq!(sql(&mut w, read).rows, expected);
        }
        sql(&mut w, "ROLLBACK");
        assert!(sql(&mut r, read).rows.is_empty());
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_replace_committed_table() {
    let path = r17b_test_path("replace-committed");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(id INT PRIMARY KEY, v INT UNIQUE)");
        sql(&mut w, "INSERT INTO t VALUES(1,9)");
        let original = vec![vec![Cell::Int(1), Cell::Int(9)]];
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut w, "BEGIN");
            assert_eq!(sql(&mut w, "SELECT * FROM t").rows, original);
            sql(&mut w, "TRUNCATE t");
            assert!(sql(&mut w, "SELECT * FROM t").rows.is_empty());
            sql(&mut w, "INSERT INTO t VALUES(1,9),(2,8),(3,7),(4,6)");
            sql(&mut w, "TRUNCATE TABLE t");
            sql(&mut w, "INSERT INTO t VALUES(2,9)");
            assert_eq!(
                sql(&mut w, "SELECT id FROM t WHERE v=9").rows,
                vec![vec![Cell::Int(2)]]
            );
            assert_eq!(sql(&mut r, "SELECT * FROM t").rows, original);
            sql(&mut w, "DROP TABLE t");
            sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY)");
            sql(&mut w, "INSERT INTO t VALUES (15)");
            assert_eq!(sql(&mut r, "SELECT * FROM t").rows, original);
            sql(&mut w, finish);
            if finish == "ROLLBACK" {
                assert_eq!(sql(&mut r, "SELECT * FROM t").rows, original);
            }
        }
        sql(&mut w, "BEGIN");
        sql(&mut w, "DROP TABLE t");
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY)");
        sql(&mut w, "INSERT INTO t VALUES(16)");
        sql(&mut w, "ROLLBACK");
        sql(&mut w, "BEGIN");
        sql(&mut w, "INSERT INTO t VALUES(18)");
        assert_eq!(w.execute("TRUNCATE t", &[], false).unwrap_err().code, 1235);
        sql(&mut w, "DROP TABLE t");
        sql(&mut w, "ROLLBACK");
        assert_eq!(
            sql(&mut r, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(15)]]
        );
        sql(&mut w, "BEGIN");
        sql(&mut w, "TRUNCATE t");
        sql(&mut w, "INSERT INTO t VALUES(99)");
        FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
        assert!(w.execute("COMMIT", &[], false).is_err());
        assert_eq!(
            sql(&mut r, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(15)]]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(15)]]
        );
        sql(&mut s, "BEGIN");
        sql(&mut s, "TRUNCATE TABLE t");
        sql(&mut s, "INSERT INTO t VALUES(22)");
        sql(&mut s, "COMMIT");
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), "SELECT * FROM t").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_show_accounts_is_scoped_and_counts_pinned_blocks() {
    let path = r17b_test_path("show-accounts");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut sys = engine.session();
        let tenant = engine
            .create_internal_account("reports", "owner", [14; 20])
            .unwrap();
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        create_column_test_user(&engine);
        assert!(
            column_test_user(&engine)
                .execute("SHOW ACCOUNTS", &[], false)
                .is_err()
        );
        assert!(
            admin
                .execute("SHOW ACCOUNTS LIKE 'sys'", &[], false)
                .is_err()
        );
        let reply = sql(&mut admin, "SHOW ACCOUNTS");
        assert_eq!(reply.columns.len(), 10);
        assert_eq!(reply.rows.len(), 1);
        let initial = &reply.rows[0];
        assert_eq!(
            &initial[..2],
            &[Cell::Text("reports".into()), Cell::Text("owner".into())]
        );
        assert!(matches!(initial[2], Cell::Timestamp(_)));
        assert_eq!(initial[3], Cell::Text("open".into()));
        assert_eq!(initial[4], Cell::Null);
        assert_eq!(
            sql(&mut sys, "SHOW ACCOUNTS LIKE 'repo_ts'").rows,
            reply.rows
        );
        assert!(sql(&mut sys, "SHOW ACCOUNTS LIKE 'nope%'").rows.is_empty());
        sql(&mut admin, "CREATE DATABASE inventory");
        sql(
            &mut admin,
            "CREATE TABLE inventory.events (id INT PRIMARY KEY)",
        );
        sql(
            &mut admin,
            "INSERT INTO inventory.events SELECT result FROM generate_series(1,20000) g",
        );
        let live = sql(&mut admin, "SHOW ACCOUNTS").rows.remove(0);
        for i in [5, 6] {
            let Cell::Int(n) = initial[i] else { panic!() };
            assert_eq!(live[i], Cell::Int(n + 1));
        }
        assert!(matches!(live[7],Cell::Float(n) if n>0.0));
        assert_eq!(live[8], Cell::Float(0.0));
        sql(
            &mut admin,
            "CREATE SNAPSHOT audit_one FOR TABLE inventory events",
        );
        sql(
            &mut admin,
            "CREATE SNAPSHOT audit_two FOR TABLE inventory events",
        );
        assert_eq!(
            sql(&mut admin, "SHOW ACCOUNTS").rows[0][8],
            Cell::Float(0.0)
        );
        sql(&mut admin, "DROP TABLE inventory.events");
        let pinned = sql(&mut admin, "SHOW ACCOUNTS").rows.remove(0);
        assert_eq!(pinned[7], Cell::Float(0.0));
        assert_eq!(pinned[8], live[7]);
        sql(&mut admin, "DROP SNAPSHOT audit_one");
        assert_eq!(sql(&mut admin, "SHOW ACCOUNTS").rows[0][8], live[7]);
        sql(&mut admin, "DROP SNAPSHOT audit_two");
        assert_eq!(
            sql(&mut admin, "SHOW ACCOUNTS").rows[0][8],
            Cell::Float(0.0)
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_regular_indexes_share_publication() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-secondary");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut reader = engine.session();
        reader.isolation = TransactionIsolation::Snapshot;
        sql(
            &mut w,
            "CREATE TABLE t(id BIGINT PRIMARY KEY, a INT, b INT, KEY k(a), KEY ab(a,b))",
        );
        sql(&mut reader, "BEGIN");
        assert!(
            sql(&mut reader, "SELECT id FROM t WHERE a=7")
                .rows
                .is_empty()
        );
        let insert =
            "INSERT INTO t(b,id,a) SELECT result%3,result,result FROM generate_series(1,8193) g";
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = w.execute(insert, &[], false);
        assert!(
            !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
            "missed publication"
        );
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert!(sql(&mut w, "SELECT id FROM t WHERE a=7").rows.is_empty());
        assert_eq!(sql(&mut w, insert).affected, 8193);
        assert!(
            sql(&mut reader, "SELECT id FROM t WHERE a=7")
                .rows
                .is_empty()
        );
        sql(&mut reader, "COMMIT");
        crate::exec_guard::reset_stats();
        assert_eq!(
            sql(&mut reader, "SELECT id FROM t WHERE a=7").rows,
            vec![vec![Cell::Int(7)]]
        );
        assert!(crate::exec_guard::snapshot_stats().secondary_index_lookups > 0);
        sql(&mut w, "UPDATE t SET a=8 WHERE id=7");
        sql(&mut w, "DELETE FROM t WHERE id=8193");
        assert_eq!(w.execute(insert, &[], false).unwrap_err().code, 1062);
        sql(
            &mut w,
            "CREATE TABLE u(id INT PRIMARY KEY, v INT, UNIQUE KEY uq(v), KEY idx(v))",
        );
        assert_eq!(
            w.execute(
                "INSERT INTO u SELECT result,result%2 FROM generate_series(1,5) g",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1062
        );
        assert!(sql(&mut w, "SELECT id FROM u").rows.is_empty());
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=8 ORDER BY id").rows,
            vec![vec![Cell::Int(7)], vec![Cell::Int(8)]]
        );
        assert!(sql(&mut s, "SELECT id FROM t WHERE a=8193").rows.is_empty());
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=8 AND b=1").rows,
            vec![vec![Cell::Int(7)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_injective_unique_index_keeps_conflicts_atomic() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-unique");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(
            &mut w,
            "CREATE TABLE t(a INT,b INT,c INT,d INT,PRIMARY KEY(a,b),KEY kd(d),UNIQUE KEY u(c),UNIQUE KEY both_keys(d,c))",
        );
        let insert = "INSERT INTO t(c,b,d,a) SELECT result,result,result%3,result FROM generate_series(8194,1,-1) s";
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = w.execute(insert, &[], false);
        assert!(
            !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
            "missed unique publication"
        );
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert!(sql(&mut w, "SELECT a FROM t WHERE c=2").rows.is_empty());
        assert_eq!(sql(&mut w, insert).affected, 8194);
        assert_eq!(
            w.execute("INSERT INTO t VALUES(0,0,2,3)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        assert_eq!(
            w.execute("UPDATE t SET c=2 WHERE a=4 AND b=4", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut w, "UPDATE t SET c=NULL WHERE a=2 AND b=2");
        sql(&mut w, "INSERT INTO t VALUES(0,0,2,3)");
        assert_eq!(
            sql(&mut w, "SELECT a FROM t WHERE c=2").rows,
            vec![vec![Cell::Int(0)]]
        );
        sql(
            &mut w,
            "CREATE TABLE reject_dup(id INT PRIMARY KEY,b INT NOT NULL,UNIQUE KEY uk(b))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert_eq!(
            w.execute(
                "INSERT INTO reject_dup SELECT result,result%2 FROM generate_series(1,5) s",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1062
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert!(sql(&mut w, "SELECT id FROM reject_dup").rows.is_empty());
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT a FROM t WHERE c=8194").rows,
            vec![vec![Cell::Int(8194)]]
        );
        assert_eq!(
            s.execute("INSERT INTO t VALUES(0,1,2,3)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn private_replace_probes_fragments_once_per_statement() {
    let path = r17b_test_path("private-replace");
    WriteTransaction::set_sql_spill_rows_for_test(16);
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
        sql(&mut w, "INSERT INTO t VALUES(-5,42),(0,0)");
        sql(&mut w, "BEGIN");
        sql(
            &mut w,
            "REPLACE INTO t SELECT result,result FROM generate_series(1,128) g",
        );
        sql(&mut w, "SAVEPOINT s");
        for (lo, hi, old) in [(65, 192, 64), (97, 224, 96)] {
            let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
                panic!("expected native writer")
            };
            let pieces = tx.sql_private_fragment_count_for_test();
            assert!(pieces >= 8);
            WriteTransaction::take_sql_merge_reads_for_test();
            let reply = sql(
                &mut w,
                &format!("REPLACE INTO t SELECT result,{hi} FROM generate_series({lo},{hi}) g"),
            );
            let reads = WriteTransaction::take_sql_merge_reads_for_test();
            assert_eq!(reply.affected, 128 + old);
            assert!(
                reads <= 4 * pieces,
                "fragment reads {reads} for {pieces} pieces"
            );
            assert_eq!(
                sql(&mut w, "SELECT v FROM t WHERE k=100").rows,
                vec![vec![Cell::Int(hi)]]
            );
        }
        assert!(sql(&mut r, "SELECT v FROM t WHERE k=100").rows.is_empty());
        sql(&mut w, "ROLLBACK TO SAVEPOINT s");
        assert_eq!(
            sql(&mut w, "SELECT v FROM t WHERE k=100").rows,
            vec![vec![Cell::Int(100)]]
        );
        sql(&mut w, "DELETE FROM t WHERE k IN (-5,2,4)");
        sql(
            &mut w,
            "REPLACE INTO t SELECT result,9 FROM generate_series(-8,20) g",
        );
        sql(&mut w, "COMMIT");
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(137)]]
        );
    }
    WriteTransaction::set_sql_spill_rows_for_test(4);
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(
                &mut s,
                "SELECT k FROM t WHERE k IN (-5,2,4) AND v=9 ORDER BY k"
            )
            .rows,
            vec![vec![Cell::Int(-5)], vec![Cell::Int(2)], vec![Cell::Int(4)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_dense_secondary_materializes_in_index_order() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("dense-secondary");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(
            &mut w,
            "CREATE TABLE t(k INT PRIMARY KEY,v INT, KEY idx(v))",
        );
        sql(
            &mut w,
            "INSERT INTO t SELECT result,result%2 FROM generate_series(1,4096) s",
        );
        sql(&mut w, "INSERT INTO t VALUES (-5,1),(0,3)");
        let query = "SELECT k FROM t WHERE v=1 LIMIT 3";
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        assert_eq!(
            sql(&mut w, query).rows,
            vec![vec![Cell::Int(-5)], vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.replace(0)), 4098);
        assert_eq!(
            sql(&mut w, "SELECT k FROM t WHERE v=3").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.replace(0)), 1);
        sql(&mut w, "BEGIN");
        sql(&mut w, "UPDATE t SET v=2 WHERE k=1");
        sql(&mut w, "DELETE FROM t WHERE k=3");
        sql(&mut w, "INSERT INTO t VALUES(-9,1)");
        assert_eq!(
            sql(&mut w, query).rows,
            vec![vec![Cell::Int(-9)], vec![Cell::Int(-5)], vec![Cell::Int(5)]]
        );
        assert_eq!(
            sql(&mut r, query).rows,
            vec![vec![Cell::Int(-5)], vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        sql(&mut w, "ROLLBACK");
        assert_eq!(
            sql(&mut w, "SELECT k FROM t WHERE v=1 ORDER BY k DESC LIMIT 2").rows,
            vec![vec![Cell::Int(4095)], vec![Cell::Int(4093)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_duplicate_probes_share_the_statement_layout() {
    use crate::storage::COLUMN_TABLE_LOOKUPS;
    let path = r17b_test_path("duplicate-layout");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(id INT PRIMARY KEY, a INT)");
        sql(&mut w, "INSERT INTO t VALUES(1,42)");
        for suffix in ["", " ON DUPLICATE KEY UPDATE a=99"] {
            let mut probes = Vec::new();
            for n in [3, 128] {
                let op = if suffix.is_empty() {
                    "INSERT IGNORE"
                } else {
                    "INSERT"
                };
                let values = (1..=n)
                    .map(|i| format!("({i},{i})"))
                    .collect::<Vec<_>>()
                    .join(",");
                let query = format!("{op} INTO t VALUES {values}{suffix}");
                sql(&mut w, "BEGIN");
                COLUMN_TABLE_LOOKUPS.with(|c| c.set(0));
                sql(&mut w, &query);
                probes.push(COLUMN_TABLE_LOOKUPS.with(|c| c.replace(0)));
                let expected = if suffix.is_empty() { 42 } else { 99 };
                assert_eq!(
                    sql(&mut w, "SELECT a FROM t WHERE id=1").rows,
                    vec![vec![Cell::Int(expected)]]
                );
                assert_eq!(
                    sql(&mut w, "SELECT COUNT(*) FROM t").rows,
                    vec![vec![Cell::Int(n)]]
                );
                assert_eq!(
                    sql(&mut r, "SELECT a FROM t").rows,
                    vec![vec![Cell::Int(42)]]
                );
                sql(&mut w, "ROLLBACK");
            }
            assert!(probes[0] > 0);
            assert_eq!(probes[0], probes[1], "{suffix}");
        }
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_whole_delete_keeps_sequence_reader_and_index_semantics() {
    let path = r17b_test_path("whole-delete");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        let identity = || {
            let snapshot = engine.db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            let schema = view.schema("default.t").unwrap();
            (schema.id.unwrap(), schema.sequence.unwrap())
        };
        sql(
            &mut w,
            "CREATE TABLE t(k BIGINT AUTO_INCREMENT PRIMARY KEY, a INT, b INT, KEY ix(a), UNIQUE KEY ux(b))",
        );
        sql(
            &mut w,
            "INSERT INTO t(k,a,b) SELECT result,result,result FROM generate_series(1,8192) g",
        );
        sql(&mut w, "INSERT INTO t(a,b) VALUES(-3,NULL)");
        let old = identity();
        sql(&mut w, "BEGIN");
        assert_eq!(sql(&mut w, "DELETE FROM t LIMIT 1").affected, 1);
        sql(&mut w, "ROLLBACK");
        assert_eq!(identity(), old);
        sql(&mut r, "BEGIN");
        let query = "SELECT k FROM t WHERE b=2";
        assert_eq!(sql(&mut r, query).rows, vec![vec![Cell::Int(2)]]);
        assert_eq!(sql(&mut w, "DELETE FROM t").affected, 8193);
        let new = identity();
        assert_ne!(new.0, old.0);
        assert_eq!(new.1, old.1);
        assert_eq!(sql(&mut r, query).rows, vec![vec![Cell::Int(2)]]);
        assert!(sql(&mut w, query).rows.is_empty());
        sql(&mut w, "INSERT INTO t(a,b) VALUES(-1,2)");
        assert_eq!(sql(&mut w, query).rows, vec![vec![Cell::Int(8194)]]);
        sql(&mut r, "COMMIT");
        assert_eq!(sql(&mut r, query).rows, vec![vec![Cell::Int(8194)]]);
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        assert_eq!(
            sql(&mut w, "SELECT k FROM t WHERE a=-1").rows,
            vec![vec![Cell::Int(8194)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_whole_delete_rejects_missing_index_and_preserves_named_snapshot() {
    use crate::storage::SECONDARY_ENTRIES;
    let path = r17b_test_path("whole-delete-index");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        w.isolation = TransactionIsolation::ReadCommitted;
        sql(
            &mut w,
            "CREATE TABLE t(k INT PRIMARY KEY, v INT, KEY ix(v))",
        );
        sql(
            &mut w,
            "INSERT INTO t SELECT result,result FROM generate_series(1,4096) g",
        );
        let identity = || {
            let read = engine.db.begin_read().unwrap();
            let view = View::Read(&read, 0, None);
            let _access = view.column_access();
            view.schema("default.t").unwrap().id.unwrap()
        };
        let old = identity();
        let key = {
            let tx = engine.db.begin_write().unwrap();
            let mut entries = tx.open_table(SECONDARY_ENTRIES).unwrap();
            let key = entries.first().unwrap().unwrap().0.value().to_owned();
            entries.remove(key.as_str()).unwrap();
            drop(entries);
            tx.commit().unwrap();
            key
        };
        assert!(
            w.execute("DELETE FROM t", &[], false)
                .unwrap_err()
                .message
                .contains("secondary index entry")
        );
        assert_eq!(identity(), old);
        assert!(engine.stopped.load(Ordering::Acquire));
        // Restore the deliberately removed fixture entry before reopening.
        let tx = engine.db.begin_write().unwrap();
        tx.open_table(SECONDARY_ENTRIES)
            .unwrap()
            .insert(key.as_str(), 1)
            .unwrap();
        tx.commit().unwrap();
        drop((w, engine));
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        w.isolation = TransactionIsolation::ReadCommitted;
        let identity = || {
            let read = engine.db.begin_read().unwrap();
            let view = View::Read(&read, 0, None);
            let _access = view.column_access();
            view.schema("default.t").unwrap().id.unwrap()
        };
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(4096)]]
        );
        sql(&mut w, "CREATE SNAPSHOT preserved FOR TABLE default t");
        assert_eq!(sql(&mut w, "DELETE FROM t").affected, 4096);
        assert_eq!(identity(), old);
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM t{snapshot='preserved'}").rows,
            vec![vec![Cell::Int(4096)]]
        );
        assert!(sql(&mut w, "SELECT k FROM t WHERE v=1").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_groups_blocks_without_losing_visibility_or_gc_roots() {
    use crate::storage::{column_catalog, column_layout::bulk_load::BLOCK_MAX_ROWS};
    let path = r17b_test_path("grouped-blocks");
    let n = BLOCK_MAX_ROWS * 9;
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
        sql(&mut w, "INSERT INTO t VALUES(7,-1)");
        let statement =
            format!("INSERT IGNORE INTO t SELECT result,result FROM generate_series(1,{n}) g");
        assert_eq!(sql(&mut w, &statement).affected, n as u64 - 1);
        let snap = engine.db.begin_read().unwrap();
        let objects = r17b_mobj_files(snap.column_object_root().unwrap());
        assert_eq!(objects.len(), 2);
        drop(snap);
        sql(&mut w, "CREATE SNAPSHOT multi FOR TABLE default t");
        sql(&mut w, "UPDATE t SET v=1 WHERE k=12345");
        sql(&mut w, "DELETE FROM t WHERE k=65000");
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(
                &mut r,
                "SELECT v FROM t WHERE k IN (7,12345,65000,70000) ORDER BY k"
            )
            .rows,
            vec![
                vec![Cell::Int(-1)],
                vec![Cell::Int(1)],
                vec![Cell::Int(70000)]
            ]
        );
        assert_eq!(
            sql(
                &mut r,
                "SELECT v FROM t{snapshot='multi'} WHERE k IN (7,12345,65000,70000) ORDER BY k"
            )
            .rows,
            vec![
                vec![Cell::Int(-1)],
                vec![Cell::Int(12345)],
                vec![Cell::Int(65000)],
                vec![Cell::Int(70000)]
            ]
        );
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(n as i64 - 1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

fn kill_column_create_at_checkpoint(
    mut command: std::process::Command,
    path: &std::path::Path,
    rows: bool,
    after: bool,
) {
    if !after {
        command.env(
            if rows {
                "MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH"
            } else {
                "MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT"
            },
            path.join("ready"),
        );
    }
    let mut child = command.spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !path.join("ready").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited before checkpoint"
        );
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("child checkpoint timeout");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn column_drop_primary_reuses_ordered_blocks_atomically() {
    use crate::storage::{COLUMN_OUTPUT_KEY_TRACE, column_catalog, column_layout};
    let path = r17b_test_path("drop-primary-reuse");
    let alter = "ALTER TABLE t DROP PRIMARY KEY";
    let data = "SELECT COUNT(*), SUM(k), SUM(v) FROM t";
    let original = vec![vec![
        Cell::Int(16384),
        Cell::Int(134225920),
        Cell::Int(16384),
    ]];
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
        sql(
            &mut w,
            "INSERT INTO t SELECT *,1 FROM generate_series(1,16384) g",
        );
        let before = engine.db.begin_read().unwrap();
        let old_view = View::Read(&before, 0, None);
        let _access = old_view.column_access();
        let old = old_view.schema("default.t").unwrap().id.unwrap();
        let root = before.column_object_root().unwrap();
        let objects = r17b_mobj_files(root);
        assert!(!objects.is_empty());
        sql(&mut r, "BEGIN");
        let expected = sql(&mut r, data).rows;
        assert_eq!(expected, original);

        COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.set(0));
        sql(&mut w, alter);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.replace(0)), 0);
        let after = engine.db.begin_read().unwrap();
        let new_view = View::Read(&after, 0, None);
        let _new_access = new_view.column_access();
        let schema = new_view.schema("default.t").unwrap();
        assert!(schema.primary.is_empty());
        assert!(!schema.fields[0].nullable);
        let new = schema.id.unwrap();
        assert_ne!(old, new);
        assert_eq!(
            column_catalog::catalog_snapshot(&before, 0, old)
                .unwrap()
                .block_count,
            2
        );
        assert_eq!(
            column_catalog::catalog_snapshot(&after, 0, old)
                .unwrap()
                .block_count,
            0
        );
        let cat = column_catalog::catalog_snapshot(&after, 0, new).unwrap();
        let blocks = cat.indexed_blocks().unwrap();
        assert_eq!(blocks.len(), 2);
        assert!(blocks.iter().all(column_catalog::BlockMeta::hidden_key));
        assert_eq!(r17b_mobj_files(root), objects);
        let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(&after).unwrap();
        let raw = crate::storage::column_format::sort_key_field(
            &crate::types::Kind::Uint64,
            &Cell::UInt(blocks[0].min_row_id.unwrap()),
        )
        .unwrap();
        assert!(
            column_layout::lookup_located(
                &read,
                0,
                new,
                u64::MAX,
                &raw,
                10,
                crate::types::MAX_SCAN
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(sql(&mut w, data).rows, expected);
        sql(&mut w, "UPDATE t SET v=7 WHERE k=1");
        sql(&mut w, "DELETE FROM t WHERE k=2");
        sql(&mut w, "INSERT INTO t VALUES (1,9)");
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=1").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(sql(&mut r, data).rows, expected);
        sql(&mut r, "COMMIT");
        let root = root.to_owned();
        drop((_access, _new_access));
        drop((before, after));
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert_eq!(r17b_mobj_files(&root), objects);
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=1 ORDER BY v").rows,
            vec![vec![Cell::Int(7)], vec![Cell::Int(9)]]
        );
        assert!(sql(&mut r, "SELECT v FROM t WHERE k=2").rows.is_empty());
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(16384)]]
        );
        assert_eq!(r.execute(alter, &[], false).unwrap_err().code, 1091);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_drop_primary_survives_process_kill() {
    use crate::storage::column_catalog;
    const PATH_ENV: &str = "MORS_TEST_DROP_PRIMARY_KILL_PATH";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        sql(&mut engine.session(), "ALTER TABLE t DROP PRIMARY KEY");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for after in [false, true] {
        let path = r17b_test_path("drop-primary-kill");
        let old = {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut w = engine.session();
            sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
            sql(
                &mut w,
                "INSERT INTO t SELECT *,1 FROM generate_series(1,8192) g",
            );
            let snapshot = engine.db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.t").unwrap().id.unwrap()
        };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "engine::column_txn_tests::column_drop_primary_survives_process_kill",
            ])
            .env(PATH_ENV, &path)
            .stdout(std::process::Stdio::null());
        kill_column_create_at_checkpoint(command, &path, false, after);
        let report = Engine::verify_storage(&path).unwrap();
        assert_eq!(
            report.format_version,
            crate::storage::STORAGE_FORMAT_VERSION
        );
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let snapshot = engine.db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            let schema = view.schema("default.t").unwrap();
            assert_eq!(schema.primary.is_empty(), after);
            assert_eq!(schema.id != Some(old), after);
            let old_blocks = column_catalog::catalog_snapshot(&snapshot, 0, old)
                .unwrap()
                .block_count;
            assert_eq!(old_blocks, u64::from(!after));
            assert_eq!(
                sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(8192)]]
            );
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_drop_primary_with_row_overrides_uses_copy() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("drop-primary-overrides");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut w = engine.session();
    sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
    sql(
        &mut w,
        "INSERT INTO t SELECT *,1 FROM generate_series(1,8192) g",
    );
    sql(&mut w, "DELETE FROM t WHERE k=2");
    sql(&mut w, "UPDATE t SET v=7 WHERE k=1");
    COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.set(0));
    sql(&mut w, "ALTER TABLE t DROP PRIMARY KEY");
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.replace(0)), 8191);
    assert_eq!(
        sql(&mut w, "SELECT * FROM t WHERE k<4 ORDER BY k").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(7)],
            vec![Cell::Int(3), Cell::Int(1)]
        ]
    );
    drop((w, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_batches_durable_hidden_row_reservations() {
    let path = r17b_test_path("insert-select-batched-row-ids");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE src(a INT PRIMARY KEY)");
    sql(
        &mut writer,
        "INSERT INTO src SELECT result FROM generate_series(1,16385) g",
    );
    sql(&mut writer, "CREATE TABLE empty_src(a INT)");
    sql(&mut writer, "CREATE TABLE dst(a INT)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "SAVEPOINT before_insert");
    let count = "SELECT COUNT(*) FROM dst";
    let copy = "INSERT INTO dst SELECT a FROM src";
    let series = "INSERT INTO dst SELECT result FROM generate_series(1,16385) g";
    WriteTransaction::take_column_row_reservations_for_test();
    assert_eq!(
        sql(&mut writer, "INSERT INTO dst SELECT a FROM empty_src").affected,
        0
    );
    assert_eq!(WriteTransaction::take_column_row_reservations_for_test(), 0);
    let reservations = [series, copy].map(|insert| {
        assert_eq!(sql(&mut writer, insert).affected, 16385);
        let reservations = WriteTransaction::take_column_row_reservations_for_test();
        assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(16385)]]);
        assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(0)]]);
        sql(&mut writer, "ROLLBACK TO SAVEPOINT before_insert");
        assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(0)]]);
        reservations
    });
    assert_eq!(reservations, [1, 1], "series and table-copy reservations");
    sql(&mut writer, "RELEASE SAVEPOINT before_insert");
    sql(&mut writer, copy);
    sql(&mut writer, "COMMIT");
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(16385)]]);
    drop((writer, reader, engine));
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "INSERT INTO dst VALUES (0)");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(16386)]]);
    drop((writer, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_direct_copy_into_private_table() {
    use super::insert_select::MATERIALIZED_INSERT_ROWS;

    let path = r17b_test_path("insert-select-private-copy");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE src(a INT PRIMARY KEY, b INT)");
        sql(
            &mut writer,
            "INSERT INTO src VALUES (1,NULL),(2,7),(3,7),(4,8)",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "CREATE TABLE dst(x INT, y INT)");
        let check = "SELECT x,y FROM dst ORDER BY y";
        let copy = "INSERT INTO dst(y,x) SELECT s.* FROM src AS s";
        MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
        assert_eq!(sql(&mut writer, copy).affected, 4);
        assert_eq!(MATERIALIZED_INSERT_ROWS.with(|count| count.get()), 0);
        let rows = vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(7), Cell::Int(2)],
            vec![Cell::Int(7), Cell::Int(3)],
            vec![Cell::Int(8), Cell::Int(4)],
        ];
        assert_eq!(sql(&mut writer, check).rows, rows);
        assert_eq!(reader.execute(check, &[], false).unwrap_err().code, 1146);
        sql(&mut writer, "DROP TABLE dst");
        sql(&mut writer, "COMMIT");
        assert_eq!(reader.execute(check, &[], false).unwrap_err().code, 1146);
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM src").rows,
            vec![vec![Cell::Int(4)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_direct_copy_uses_bounded_statement_workspace() {
    use super::insert_select::MATERIALIZED_INSERT_ROWS;

    let path = r17b_test_path("insert-select-direct-copy");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE src(a INT PRIMARY KEY, b INT)");
    sql(
        &mut writer,
        "INSERT INTO src SELECT result,7 FROM generate_series(1,8192) g",
    );
    sql(&mut writer, "CREATE TABLE dst(x INT, y INT)");
    let copy = "INSERT INTO dst(x,y) SELECT s.b,s.a FROM src AS s";
    let data = "SELECT COUNT(*), MIN(x), MAX(y) FROM dst";
    let empty = vec![vec![Cell::Int(0), Cell::Null, Cell::Null]];
    let copied = vec![vec![Cell::Int(8192), Cell::Int(7), Cell::Int(8192)]];

    sql(&mut writer, "BEGIN");
    sql(&mut writer, "SAVEPOINT before_copy");
    MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    crate::storage::COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
    assert_eq!(sql(&mut writer, copy).affected, 8192);
    assert_eq!(MATERIALIZED_INSERT_ROWS.with(|count| count.get()), 0);
    assert_eq!(
        crate::storage::COLUMN_OUTPUT_KEY_TRACE.with(|count| count.get()),
        0
    );
    assert_eq!(sql(&mut writer, data).rows, copied);
    assert_eq!(sql(&mut reader, data).rows, empty);
    sql(&mut writer, "ROLLBACK TO SAVEPOINT before_copy");
    assert_eq!(sql(&mut writer, data).rows, empty);
    sql(&mut writer, "UPDATE src SET b=9 WHERE a=1");
    MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    assert_eq!(sql(&mut writer, copy).affected, 8192);
    assert_eq!(MATERIALIZED_INSERT_ROWS.with(|count| count.get()), 8192);
    assert_eq!(
        sql(&mut writer, "SELECT x FROM dst WHERE y=1").rows,
        vec![vec![Cell::Int(9)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(sql(&mut reader, data).rows, empty);
    sql(&mut writer, "BEGIN");
    assert_eq!(sql(&mut writer, copy).affected, 8192);
    sql(&mut writer, "COMMIT");
    assert_eq!(sql(&mut reader, data).rows, copied);
    drop((writer, reader, engine));
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    assert_eq!(sql(&mut engine.session(), data).rows, copied);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_reuses_assigned_hidden_series_row() {
    use crate::write::SELECTED_HIDDEN_ROW_PREPARATIONS;

    let path = r17b_test_path("insert-select-assigned-series");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE dst(a INT NOT NULL, b BIGINT, c VARCHAR(2))",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "SAVEPOINT before_insert");
    SELECTED_HIDDEN_ROW_PREPARATIONS.with(|count| count.set(0));
    let insert = "INSERT INTO dst(c,b,a) SELECT '甲乙',*,result FROM generate_series(8192,1,-1) g";
    assert_eq!(sql(&mut writer, insert).affected, 8192);
    let preparations = SELECTED_HIDDEN_ROW_PREPARATIONS.with(|count| count.replace(0));
    assert_eq!(
        sql(&mut writer, "SELECT a,b,c FROM dst WHERE a=8192").rows,
        vec![vec![
            Cell::Int(8192),
            Cell::Int(8192),
            Cell::Text("甲乙".into())
        ]]
    );
    let count = "SELECT COUNT(*) FROM dst";
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(0)]]);
    let overflow = "INSERT INTO dst(c,b,a) SELECT '甲乙',*,result FROM generate_series(2147483647,2147483648) g";
    let error = writer.execute(overflow, &[], false).unwrap_err();
    assert_eq!(error.code, 1690);
    assert!(error.message.contains("2147483648"), "{error:?}");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(8192)]]);
    sql(&mut writer, "ROLLBACK TO SAVEPOINT before_insert");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(0)]]);
    sql(&mut writer, "RELEASE SAVEPOINT before_insert");
    sql(&mut writer, insert);
    sql(&mut writer, "COMMIT");
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(8192)]]);
    drop((writer, reader, engine));
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        sql(&mut engine.session(), count).rows,
        vec![vec![Cell::Int(8192)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(
        preparations, 0,
        "proven series uses the borrowed assigned row"
    );
}

#[test]
fn column_sql_commit_dropped_private_append_under_merge_budget() {
    for corrupt in [false, true] {
        let path = r17b_test_path(&format!("commit-dropped-append-{corrupt}"));
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut writer = engine.session();
            let mut reader = engine.session();
            sql(&mut writer, "BEGIN");
            sql(&mut writer, "CREATE TABLE t(a INT)");
            sql(
                &mut writer,
                "INSERT INTO t SELECT * FROM generate_series(1,48) g",
            );
            sql(&mut writer, "DROP TABLE t");
            let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
                panic!("missing SQL writer")
            };
            assert!(tx.sql_private_fragment_count_for_test() > 0);
            if corrupt {
                tx.corrupt_sql_private_for_test().unwrap();
            }
            let limit = WriteTransaction::set_sql_merge_bytes_for_test(256);
            let result = writer.execute("COMMIT", &[], false);
            WriteTransaction::set_sql_merge_bytes_for_test(limit);
            if corrupt {
                let error = result.unwrap_err();
                assert!(error.message.contains("checksum"), "{error:?}");
            } else {
                result.unwrap();
            }
            assert_eq!(
                reader
                    .execute("SELECT * FROM t", &[], false)
                    .unwrap_err()
                    .code,
                1146
            );
        }
        Engine::verify_storage(&path).unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_sql_transaction_alter_primary_on_private_spilled_rows() {
    let path = r17b_test_path("alter-private-primary");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "CREATE TABLE t(a INT, b DECIMAL)");
        let rows = "SELECT a,b FROM t ORDER BY a";
        let add = "ALTER TABLE t ADD PRIMARY KEY (b)";
        let drop = "ALTER TABLE t DROP PRIMARY KEY";
        sql(
            &mut writer,
            "INSERT INTO t VALUES (1,10),(2,20),(3,30),(4,40),(5,10)",
        );
        let before = sql(&mut writer, rows).rows;
        assert_eq!(writer.execute(add, &[], false).unwrap_err().code, 1062);
        assert_eq!(sql(&mut writer, rows).rows, before);
        sql(&mut writer, "UPDATE t SET b=50 WHERE a=5");
        let values = sql(&mut writer, rows).rows;
        sql(&mut writer, "SAVEPOINT before_primary");
        assert_eq!(writer.execute(add, &[], false).unwrap_err().code, 1235);
        sql(&mut writer, "RELEASE SAVEPOINT before_primary");
        sql(&mut writer, add);
        assert_eq!(sql(&mut writer, rows).rows, values);
        let duplicate = "INSERT INTO t VALUES (6,10)";
        assert_eq!(
            writer.execute(duplicate, &[], false).unwrap_err().code,
            1062
        );
        assert_eq!(reader.execute(rows, &[], false).unwrap_err().code, 1146);
        sql(&mut writer, drop);
        sql(&mut writer, duplicate);
        let released = sql(&mut writer, rows).rows;
        assert_eq!(released.len(), 6);
        sql(&mut writer, "COMMIT");
        assert_eq!(sql(&mut reader, rows).rows, released);
    }
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t WHERE b=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_repeatable_read_keeps_hot_cold_and_index_views_until_last_reader_ends() {
    use crate::storage::{column_catalog, column_layout};

    let path = r17b_test_path("service-rr-cold");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE rr(id INT PRIMARY KEY, v INT, KEY iv(v))",
    );
    sql(&mut writer, "INSERT INTO rr VALUES (1,10),(2,20)");
    let (table_id, primary, object_root) = {
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.rr").unwrap();
        (
            schema.id.unwrap(),
            schema.primary,
            snapshot.column_object_root().unwrap().to_owned(),
        )
    };
    let limits = || column_layout::SealBudget {
        max_rows: 16,
        max_bytes: 65536,
        max_blocks: 10,
    };
    let committed = |stage, result| {
        use crate::storage::column_mvcc::CommitOutcome;
        match result {
            Some(CommitOutcome::Committed(_)) => (),
            Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                panic!("{stage}: {error}")
            }
            None => panic!("{stage}: no candidate"),
        }
    };
    let seal = || {
        let result = column_layout::try_auto_seal_table(
            &engine.db,
            0,
            table_id,
            &primary,
            1,
            65536,
            limits(),
        )
        .unwrap();
        committed("seal", result);
    };
    seal();
    let old = r17b_mobj_files(&object_root);
    assert_eq!(old.len(), 1);
    sql(&mut writer, "INSERT INTO rr VALUES(3,30)");

    let mut readers = [engine.session(), engine.session(), engine.session()];
    for reader in &mut readers {
        sql(reader, "BEGIN");
    }
    sql(&mut writer, "UPDATE rr SET v=11 WHERE id=1");
    sql(&mut writer, "DELETE FROM rr WHERE id=2");
    sql(&mut writer, "INSERT INTO rr VALUES(4,40)");
    seal();
    let compacted = column_layout::try_compact_table(&engine.db, 0, table_id, 2, limits()).unwrap();
    committed("compact", compacted);
    assert_eq!(
        column_catalog::reclaim_unreachable_objects(&engine.db)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(old[0].exists());
    for reader in &mut readers {
        assert_eq!(
            sql(reader, "SELECT v FROM rr WHERE id=1").rows,
            vec![vec![Cell::Int(10)]]
        );
        for query in [
            "SELECT id,v FROM rr WHERE v BETWEEN 10 AND 30 ORDER BY id",
            "SELECT id,v FROM rr WHERE v+0 BETWEEN 10 AND 30 ORDER BY id",
        ] {
            assert_eq!(
                sql(reader, query).rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(3), Cell::Int(30)],
                ]
            );
        }
    }
    let [mut commit, mut rollback, disconnect] = readers;
    sql(&mut commit, "COMMIT");
    sql(&mut rollback, "ROLLBACK");
    assert_eq!(
        column_catalog::reclaim_unreachable_objects(&engine.db)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(old[0].exists());
    drop(disconnect);
    column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(!old[0].exists());
    assert_eq!(
        sql(&mut commit, "SELECT v FROM rr ORDER BY id").rows,
        vec![
            vec![Cell::Int(11)],
            vec![Cell::Int(30)],
            vec![Cell::Int(40)]
        ]
    );
    drop((writer, commit, rollback, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_repeatable_read_commit_rejection_and_unknown_have_distinct_outcomes() {
    let path = r17b_test_path("service-rr-commit-errors");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE rr(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO rr VALUES(1,10)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE rr SET v=11 WHERE id=1");
    sql(&mut reader, "UPDATE rr SET v=12 WHERE id=1");
    let conflict = writer.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((conflict.code, conflict.state), (20619, "HY000"));
    assert!(!conflict.fatal);
    assert!(!engine.stopped.load(Ordering::Acquire));
    assert_eq!(
        sql(&mut reader, "SELECT v FROM rr").rows,
        vec![vec![Cell::Int(12)]]
    );

    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE rr SET v=13 WHERE id=1");
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    assert!(writer.execute("COMMIT", &[], false).unwrap_err().fatal);
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(
        reader
            .execute("SELECT v FROM rr", &[], false)
            .unwrap_err()
            .fatal
    );
    drop((writer, reader, engine));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT v FROM rr").rows,
        vec![vec![Cell::Int(13)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
