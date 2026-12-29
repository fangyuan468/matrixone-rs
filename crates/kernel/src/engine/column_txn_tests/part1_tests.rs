use super::*;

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
            .arg("engine::column_txn_tests::part1_tests::w3a_publication_boundaries_survive_process_kill")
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
