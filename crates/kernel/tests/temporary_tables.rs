mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn index_names(session: &mut Session, table: &str) -> Vec<String> {
    let mut names = sql(session, &format!("SHOW INDEX FROM {table}"))
        .rows
        .into_iter()
        .map(|row| match &row[2] {
            Cell::Text(name) => name.clone(),
            value => panic!("unexpected index name: {value:?}"),
        })
        .collect::<Vec<_>>();
    names.dedup();
    names
}

#[test]
fn session_aliases_isolate_shadow_and_disappear_without_disk_state() {
    let mut f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE same(id INT PRIMARY KEY, s TEXT)");
    sql(&mut a, "INSERT INTO same VALUES(1,'durable')");
    sql(
        &mut a,
        "CREATE TEMPORARY TABLE same(id INT PRIMARY KEY, s MEDIUMTEXT)",
    );
    sql(&mut a, "INSERT INTO same VALUES(2,'session a')");
    assert_eq!(
        sql(&mut b, "SELECT s FROM same").rows,
        vec![vec![text("durable")]]
    );
    sql(
        &mut b,
        "CREATE TEMPORARY TABLE same(id INT PRIMARY KEY, s TEXT)",
    );
    sql(&mut b, "INSERT INTO same VALUES(3,'session b')");
    assert_eq!(
        sql(&mut a, "SELECT s FROM same").rows,
        vec![vec![text("session a")]]
    );
    assert_eq!(
        sql(&mut b, "SELECT s FROM same").rows,
        vec![vec![text("session b")]]
    );
    assert!(
        matches!(&sql(&mut a, "SHOW CREATE TABLE same").rows[0][1], Cell::Text(ddl) if ddl.starts_with("CREATE TEMPORARY TABLE"))
    );
    sql(&mut a, "DROP TABLE same");
    assert_eq!(
        sql(&mut a, "SELECT s FROM same").rows,
        vec![vec![text("durable")]]
    );
    sql(&mut a, "CREATE TEMPORARY TABLE invisible(id INT)");
    assert_eq!(sql(&mut a, "SHOW TABLES").rows, vec![vec![text("same")]]);
    assert!(
        sql(
            &mut a,
            "SELECT relname FROM mo_catalog.mo_tables WHERE relname='invisible'"
        )
        .rows
        .is_empty()
    );
    assert_eq!(
        b.execute("SELECT * FROM invisible", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    drop(a);
    drop(b);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT s FROM same").rows,
        vec![vec![text("durable")]]
    );
    assert_eq!(
        s.execute("SELECT * FROM invisible", &[], false)
            .unwrap_err()
            .code,
        1146
    );
}

#[test]
fn temporary_transactions_restore_ddl_data_and_keep_statement_atomicity() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE durable(id INT PRIMARY KEY)");
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE tmp(id INT PRIMARY KEY,s VARCHAR(8))",
    );
    sql(&mut s, "INSERT INTO tmp VALUES(1,'before')");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO durable VALUES(2)");
    sql(&mut s, "UPDATE tmp SET s='changed'");
    assert_eq!(
        s.execute("INSERT INTO tmp VALUES(2,'ok'),(1,'dup')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT s FROM tmp").rows,
        vec![vec![text("changed")]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT s FROM tmp").rows,
        vec![vec![text("before")]]
    );
    assert!(sql(&mut s, "SELECT * FROM durable").rows.is_empty());
    sql(&mut s, "BEGIN");
    sql(&mut s, "DROP TABLE tmp");
    sql(&mut s, "CREATE TEMPORARY TABLE created(id INT)");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT s FROM tmp").rows,
        vec![vec![text("before")]]
    );
    assert_eq!(
        s.execute("SELECT * FROM created", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut s, "SET autocommit=0");
    sql(&mut s, "INSERT INTO tmp VALUES(2,'commit')");
    sql(&mut s, "COMMIT");
    sql(&mut s, "DELETE FROM tmp WHERE id=1");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id FROM tmp ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut s, "SET autocommit=1");
    for ddl in ["TRUNCATE tmp", "ALTER TABLE tmp ADD COLUMN extra INT"] {
        assert!(s.execute(ddl, &[], false).is_err(), "{ddl}");
    }
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE seq(id BIGINT PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(&mut s, "BEGIN");
    assert_eq!(sql(&mut s, "INSERT INTO seq VALUES(NULL)").insert_id, 1);
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "INSERT INTO seq VALUES(NULL)").insert_id, 2);
    assert!(
        !f.path.join("sequences.redb").exists(),
        "temporary sequences escaped to disk"
    );
}

#[test]
fn temporary_index_ddl_uses_shared_backfill_and_transaction_owner() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE same(id INT PRIMARY KEY,a INT,b INT,KEY durable_a(a))",
    );
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE same(id INT PRIMARY KEY,a INT,b INT)",
    );
    sql(&mut s, "INSERT INTO same VALUES(1,10,100),(2,20,100)");

    sql(&mut s, "CREATE INDEX composite ON same(a,b)");
    sql(&mut s, "ALTER TABLE same ADD UNIQUE INDEX ua(a)");
    assert_eq!(index_names(&mut s, "same"), ["ua", "composite", "PRIMARY"]);
    assert_eq!(
        s.execute("ALTER TABLE same ADD UNIQUE INDEX ub(b)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(index_names(&mut s, "same"), ["ua", "composite", "PRIMARY"]);

    sql(
        &mut s,
        "PREPARE add_b FROM 'ALTER TABLE same ADD INDEX kb(b)'",
    );
    sql(&mut s, "EXECUTE add_b");
    sql(&mut s, "DEALLOCATE PREPARE add_b");
    assert_eq!(
        index_names(&mut s, "same"),
        ["ua", "composite", "kb", "PRIMARY"]
    );
    sql(
        &mut s,
        "PREPARE drop_composite FROM 'ALTER TABLE same DROP KEY composite'",
    );
    sql(&mut s, "EXECUTE drop_composite");
    sql(&mut s, "DEALLOCATE PREPARE drop_composite");
    assert_eq!(index_names(&mut s, "same"), ["ua", "kb", "PRIMARY"]);

    sql(&mut s, "BEGIN");
    sql(&mut s, "CREATE INDEX rollback_index ON same(b)");
    sql(&mut s, "ALTER TABLE same DROP INDEX ua");
    assert_eq!(
        index_names(&mut s, "same"),
        ["kb", "rollback_index", "PRIMARY"]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(index_names(&mut s, "same"), ["ua", "kb", "PRIMARY"]);
    assert_eq!(
        s.execute("INSERT INTO same VALUES(3,10,300)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    assert_eq!(
        s.execute(
            "ALTER TABLE same DROP INDEX kb, DROP KEY absent",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1091
    );
    assert_eq!(index_names(&mut s, "same"), ["ua", "kb", "PRIMARY"]);
    sql(&mut s, "DROP INDEX kb ON same");
    assert_eq!(index_names(&mut s, "same"), ["ua", "PRIMARY"]);
    for statement in [
        "ALTER TABLE same ADD COLUMN extra INT",
        "ALTER TABLE same DROP PRIMARY KEY",
        "ALTER TABLE same RENAME COLUMN a TO renamed",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }

    sql(&mut s, "DROP TABLE same");
    assert_eq!(index_names(&mut s, "same"), ["durable_a", "PRIMARY"]);
}

#[test]
fn temporary_fulltext_index_shares_ddl_rollback_and_query_semantics() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE docs(id INT PRIMARY KEY,title VARCHAR(40),body VARCHAR(80))",
    );
    sql(
        &mut s,
        "INSERT INTO docs VALUES(1,'apple news','red apple and fruit'),(2,'banana news','yellow banana')",
    );
    sql(&mut s, "ALTER TABLE docs ADD FULLTEXT INDEX ft(title,body)");
    assert_eq!(index_names(&mut s, "docs"), ["ft", "PRIMARY"]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(title,body) AGAINST('apple')",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(&mut s, "BEGIN");
    sql(&mut s, "DROP INDEX ft ON docs");
    assert_eq!(index_names(&mut s, "docs"), ["PRIMARY"]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(index_names(&mut s, "docs"), ["ft", "PRIMARY"]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(title,body) AGAINST('apple')",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(
        &mut s,
        "PREPARE drop_ft FROM 'ALTER TABLE docs DROP INDEX ft'",
    );
    sql(&mut s, "EXECUTE drop_ft");
    sql(&mut s, "DEALLOCATE PREPARE drop_ft");
    assert_eq!(index_names(&mut s, "docs"), ["PRIMARY"]);
    assert!(
        s.execute(
            "SELECT id FROM docs WHERE MATCH(title,body) AGAINST('apple')",
            &[],
            false,
        )
        .is_err()
    );
}

#[test]
fn mixed_sources_prepare_and_stored_views_keep_their_owners() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE base(id INT PRIMARY KEY,s VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO base VALUES(1,'durable')");
    sql(&mut s, "CREATE VIEW persistent AS SELECT id,s FROM base");
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE tmp(id INT PRIMARY KEY,s VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO tmp SELECT id,s FROM base");
    assert_eq!(
        sql(
            &mut s,
            "SELECT tmp.s,base.s FROM tmp JOIN base ON tmp.id=base.id"
        )
        .rows,
        vec![vec![text("durable"), text("durable")]]
    );
    sql(&mut s, "INSERT INTO base SELECT id+1,s FROM tmp");
    assert_eq!(
        sql(&mut s, "SELECT (SELECT s FROM tmp WHERE id=1)").rows,
        vec![vec![text("durable")]]
    );
    assert!(
        s.execute("CREATE VIEW forbidden AS SELECT * FROM tmp", &[], false)
            .is_err()
    );
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE base(id INT PRIMARY KEY,s VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO base VALUES(9,'session')");
    assert_eq!(
        sql(&mut s, "SELECT s FROM persistent ORDER BY id").rows,
        vec![vec![text("durable")], vec![text("durable")]]
    );
    assert!(
        s.execute("CREATE VIEW forbidden AS SELECT * FROM base", &[], false)
            .is_err()
    );
    sql(&mut s, "PREPARE p FROM 'SELECT LOCATE(?,s) FROM base'");
    sql(&mut s, "SET @needle='s'");
    assert_eq!(sql(&mut s, "EXECUTE p USING @needle").rows.len(), 1);
    sql(&mut s, "DROP TABLE base");
    assert_eq!(sql(&mut s, "EXECUTE p USING @needle").rows.len(), 2);
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE persistent(id INT PRIMARY KEY,s VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO persistent VALUES(4,'shadow view')");
    assert_eq!(
        sql(&mut s, "SELECT s FROM persistent").rows,
        vec![vec![text("shadow view")]]
    );
    f.engine
        .as_ref()
        .unwrap()
        .create_tenant_namespace(42)
        .unwrap();
    let mut tenant = f.engine.as_ref().unwrap().session_for_tenant(42).unwrap();
    sql(&mut tenant, "CREATE TEMPORARY TABLE tmp(s TEXT)");
    sql(&mut tenant, "INSERT INTO tmp VALUES('tenant')");
    assert_eq!(
        sql(&mut tenant, "SELECT s FROM tmp").rows,
        vec![vec![text("tenant")]]
    );
    assert_eq!(
        sql(&mut s, "SELECT s FROM tmp").rows,
        vec![vec![text("durable")]]
    );
}

#[test]
fn grammar_diagnostics_use_scanner_positions_without_accepting_invalid_sql() {
    let f = Fixture::new();
    let mut s = f.session();
    let error = s
        .execute("select locate(col1, col2, -10) form locate02;", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1064, "HY000"));
    assert_eq!(
        error.message,
        "SQL parser error: You have an error in your SQL syntax; check the manual that corresponds to your MatrixOne server version for the right syntax to use. syntax error at line 1 column 44 near \" locate02;\";"
    );
    for invalid in [
        "SELECT 1 +",
        "SELECT '中'\nFROM ;",
        "CREATE TABLE bad (id INT,,name TEXT)",
    ] {
        let error = s.execute(invalid, &[], false).unwrap_err();
        assert!(
            error.message.contains("SQL parser error:"),
            "{invalid}: {error:?}"
        );
    }
}

#[test]
fn database_drop_generations_invalidate_other_sessions_and_rollback_is_local() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE DATABASE lifecycle");
    sql(&mut a, "CREATE TEMPORARY TABLE lifecycle.tmp(id INT)");
    sql(&mut a, "INSERT INTO lifecycle.tmp VALUES(1)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "DROP DATABASE lifecycle");
    sql(&mut a, "CREATE DATABASE lifecycle");
    assert_eq!(
        a.execute("SELECT * FROM lifecycle.tmp", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT * FROM lifecycle.tmp").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut b, "BEGIN");
    sql(&mut b, "DROP DATABASE lifecycle");
    sql(&mut b, "CREATE DATABASE lifecycle");
    assert_eq!(sql(&mut a, "SELECT * FROM lifecycle.tmp").rows.len(), 1);
    sql(&mut b, "ROLLBACK");
    assert_eq!(sql(&mut a, "SELECT * FROM lifecycle.tmp").rows.len(), 1);
    sql(&mut b, "DROP DATABASE lifecycle");
    sql(&mut b, "CREATE DATABASE lifecycle");
    assert_eq!(
        a.execute("SELECT * FROM lifecycle.tmp", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut a, "CREATE TEMPORARY TABLE lifecycle.tmp(id INT)");
    sql(&mut a, "INSERT INTO lifecycle.tmp VALUES(2)");
    sql(&mut b, "BEGIN");
    sql(&mut b, "DROP DATABASE lifecycle");
    sql(&mut b, "CREATE DATABASE lifecycle");
    sql(&mut b, "COMMIT");
    assert_eq!(
        a.execute("SELECT * FROM lifecycle.tmp", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut a, "CREATE TEMPORARY TABLE lifecycle.tmp(id INT)");
    sql(&mut a, "INSERT INTO lifecycle.tmp VALUES(3)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "DROP DATABASE lifecycle");
    sql(&mut a, "CREATE DATABASE lifecycle");
    sql(&mut a, "CREATE TEMPORARY TABLE lifecycle.tmp(id INT)");
    sql(&mut a, "INSERT INTO lifecycle.tmp VALUES(4)");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT * FROM lifecycle.tmp").rows,
        vec![vec![Cell::Int(4)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "DROP DATABASE lifecycle");
    sql(&mut a, "CREATE DATABASE lifecycle");
    sql(&mut a, "CREATE TEMPORARY TABLE lifecycle.tmp(id INT)");
    sql(&mut a, "INSERT INTO lifecycle.tmp VALUES(5)");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT * FROM lifecycle.tmp").rows,
        vec![vec![Cell::Int(4)]]
    );
}

#[test]
fn temporary_capabilities_do_not_authorize_durable_sources_or_revoked_users() {
    let f = Fixture::new();
    let engine = f.engine.as_ref().unwrap();
    let mut root = f.session();
    sql(
        &mut root,
        "CREATE ACCOUNT app ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("app", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "CREATE TABLE same(id INT PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO same VALUES(99)");
    let identity = engine
        .internal_account_user("app", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute(
            "CREATE TEMPORARY TABLE same(id INT PRIMARY KEY)",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE default TO r");
    sql(&mut user, "CREATE TEMPORARY TABLE same(id INT PRIMARY KEY)");
    sql(&mut user, "INSERT INTO same VALUES(1)");
    assert_eq!(
        sql(&mut user, "SELECT id FROM same").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut user, "SHOW CREATE TABLE same");
    sql(&mut admin, "CREATE TABLE secret(id INT PRIMARY KEY)");
    for denied in [
        "SELECT same.id FROM same JOIN secret ON same.id=secret.id",
        "SELECT (SELECT id FROM secret) FROM same",
        "INSERT INTO same SELECT id FROM secret",
    ] {
        assert_eq!(
            user.execute(denied, &[], false).unwrap_err().code,
            20101,
            "{denied}"
        );
    }
    sql(&mut admin, "REVOKE CREATE TABLE ON DATABASE default FROM r");
    sql(&mut user, "UPDATE same SET id=2");
    sql(&mut user, "DROP TABLE same");
    assert_eq!(
        user.execute("SELECT id FROM same", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE default TO r");
    sql(&mut user, "CREATE TEMPORARY TABLE private(id INT)");
    sql(&mut admin, "REVOKE r FROM u");
    assert_eq!(
        user.execute("SELECT * FROM private", &[], false)
            .unwrap_err()
            .code,
        20101
    );
}

#[test]
fn temporary_table_and_page_limits_abort_the_rejected_statement() {
    let f = Fixture::new();
    let mut s = f.session();
    for i in 0..128 {
        sql(&mut s, &format!("CREATE TEMPORARY TABLE empty{i}(id INT)"));
    }
    assert!(
        s.execute("CREATE TEMPORARY TABLE overflow(id INT)", &[], false)
            .unwrap_err()
            .message
            .contains("count exceeds 128")
    );
    sql(&mut s, "DROP TABLE empty127");
    sql(&mut s, "CREATE TEMPORARY TABLE overflow(id INT)");
    drop(s);
    let mut s = f.session();
    let mut rejected = false;
    'tables: for i in 0..10 {
        sql(&mut s, &format!("CREATE TEMPORARY TABLE pages{i}(s TEXT)"));
        for count in 0..10 {
            match s.execute(
                &format!(
                    "INSERT INTO pages{i} VALUES(CONCAT({}))",
                    vec!["REPEAT('x',62500)"; 16].join(",")
                ),
                &[],
                false,
            ) {
                Ok(_) => (),
                Err(error) => {
                    assert!(error.message.contains("64 MiB page budget"), "{error:?}");
                    assert_eq!(
                        sql(&mut s, &format!("SELECT COUNT(*) FROM pages{i}")).rows,
                        vec![vec![Cell::Int(count)]]
                    );
                    sql(&mut s, &format!("DROP TABLE pages{i}"));
                    rejected = true;
                    break 'tables;
                }
            }
        }
    }
    assert!(rejected, "temporary storage budget was not enforced");
}

#[test]
fn temporary_types_leave_the_durable_reader_version_and_catalog_unchanged() {
    use redb::{Database, ReadableDatabase, ReadableTableMetadata, TableDefinition};
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE only_memory(id BIGINT PRIMARY KEY AUTO_INCREMENT,b VARBINARY(10),t TIME(3))",
    );
    sql(
        &mut s,
        "INSERT INTO only_memory(b,t) VALUES(X'00ff','26:00:00.123')",
    );
    s.cancel.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        s.execute("INSERT INTO only_memory(b) VALUES(X'01')", &[], false)
            .is_err()
    );
    s.cancel.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM only_memory").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    f.engine.take();
    assert!(!f.path.join("sequences.redb").exists());
    let db = Database::open(f.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    assert_eq!(
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        1
    );
    assert_eq!(
        tx.open_table(TableDefinition::<&str, &[u8]>::new("catalog_v1"))
            .unwrap()
            .len()
            .unwrap(),
        0
    );
    drop((tx, db));
}
