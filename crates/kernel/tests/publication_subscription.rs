mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableTable, TableDefinition};
use std::sync::Arc;

#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
#[cfg(not(feature = "rocks-sql"))]
const PUBLICATIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("publications_v1");

fn create_account(sys: &mut Session, name: &str) {
    sql(
        sys,
        &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
    );
}

fn admin(engine: &Arc<Engine>, account: &str) -> Session {
    let tenant = engine
        .internal_account_admin(account, "admin")
        .unwrap()
        .unwrap()
        .tenant;
    engine.session_for_tenant(tenant).unwrap()
}

fn text(cell: &Cell) -> &str {
    let Cell::Text(value) = cell else {
        panic!("expected text, got {cell:?}");
    };
    value
}

fn assert_read_only(session: &mut Session, statement: &str) {
    let error = session.execute(statement, &[], false).unwrap_err();
    assert!(
        error.message.contains("read-only"),
        "{statement}: {error:?}"
    );
}

#[test]
fn leading_comments_preserve_publication_subscription_dispatch() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    create_account(&mut sys, "publisher");
    create_account(&mut sys, "subscriber");
    let mut publisher = admin(engine, "publisher");
    let mut subscriber = admin(engine, "subscriber");
    sql(&mut publisher, "CREATE DATABASE source");
    sql(
        &mut publisher,
        "/* cloud_nonuser */ CREATE PUBLICATION shared_items DATABASE source ACCOUNT subscriber",
    );
    assert_eq!(
        sql(&mut publisher, "/* cloud_nonuser */ SHOW PUBLICATIONS")
            .rows
            .len(),
        1
    );
    assert_eq!(
        sql(
            &mut subscriber,
            "/* cloud_nonuser */ SHOW SUBSCRIPTIONS ALL"
        )
        .rows
        .len(),
        1
    );
    sql(
        &mut subscriber,
        "/* cloud_nonuser */ CREATE DATABASE shared FROM publisher PUBLICATION shared_items",
    );
    assert_eq!(
        sql(
            &mut subscriber,
            "/* cloud_nonuser */ SHOW CREATE DATABASE shared"
        )
        .rows[0][1],
        Cell::Text("create database shared from publisher publication shared_items".into())
    );
    sql(
        &mut publisher,
        "/* cloud_nonuser */ ALTER PUBLICATION shared_items COMMENT 'shared'",
    );
    assert_eq!(
        text(
            &sql(
                &mut publisher,
                "/* cloud_nonuser */ SHOW CREATE PUBLICATION shared_items"
            )
            .rows[0][0]
        ),
        "shared_items"
    );
    sql(
        &mut publisher,
        "/* cloud_nonuser */ DROP PUBLICATION shared_items",
    );
    assert_eq!(
        sql(&mut publisher, "/* cloud_nonuser */ SHOW PUBLICATIONS")
            .rows
            .len(),
        0
    );
    let error = publisher
        .execute(
            "/* cloud_nonuser */ SHOW /* interior */ PUBLICATIONS",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1235);
}

#[test]
fn leading_comments_pass_non_publication_sql_to_general_parser() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    sql(
        &mut sys,
        "/* cloud_nonuser */ CREATE TABLE ordinary_items(\
         id INT PRIMARY KEY,\
         semantic_profile TEXT COMMENT 'normalized profile', -- provenance\n\
         input_ui_schema TEXT COMMENT 'input schema')",
    );
    sql(
        &mut sys,
        "INSERT INTO ordinary_items VALUES (1,'profile','schema')",
    );
    assert_eq!(
        sql(&mut sys, "SELECT id FROM ordinary_items").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn live_subscription_and_matrixflow_catalogs_survive_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    create_account(&mut sys, "publisher");
    create_account(&mut sys, "subscriber");
    let mut publisher = admin(engine, "publisher");
    let mut subscriber = admin(engine, "subscriber");
    sql(&mut publisher, "CREATE DATABASE source");
    sql(
        &mut publisher,
        "CREATE TABLE source.items(id INT PRIMARY KEY, code VARCHAR(20))",
    );
    sql(&mut publisher, "INSERT INTO source.items VALUES (1,'one')");
    sql(
        &mut publisher,
        "CREATE PUBLICATION p_full DATABASE source ACCOUNT subscriber COMMENT 'matrixflow share'",
    );

    let publications = sql(&mut publisher, "SHOW PUBLICATIONS");
    assert_eq!(publications.columns.len(), 8);
    for index in [2, 3, 4, 7] {
        assert_eq!(publications.columns[index].kind, "manual_text");
    }
    assert_eq!(publications.rows.len(), 1);
    assert_eq!(text(&publications.rows[0][0]), "p_full");
    assert_eq!(text(&publications.rows[0][2]), "*");
    assert_eq!(text(&publications.rows[0][3]), "subscriber");
    assert_eq!(text(&publications.rows[0][4]), "");
    assert_eq!(text(&publications.rows[0][7]), "matrixflow share");
    let show_create = sql(&mut publisher, "SHOW CREATE PUBLICATION p_full");
    assert_eq!(
        text(&show_create.rows[0][1]),
        "CREATE PUBLICATION p_full DATABASE source ACCOUNT subscriber"
    );

    let candidates = sql(&mut subscriber, "SHOW SUBSCRIPTIONS ALL");
    assert_eq!(candidates.columns.len(), 9);
    assert_eq!(candidates.columns[3].kind, "manual_text");
    assert_eq!(candidates.columns[4].kind, "manual_text");
    assert_eq!(candidates.rows.len(), 1);
    assert_eq!(candidates.rows[0][6], Cell::Null);
    sql(
        &mut subscriber,
        "CREATE DATABASE shared FROM publisher PUBLICATION p_full",
    );
    let subscriptions = sql(&mut subscriber, "SHOW SUBSCRIPTIONS");
    assert_eq!(subscriptions.rows.len(), 1);
    assert_eq!(text(&subscriptions.rows[0][0]), "p_full");
    assert_eq!(text(&subscriptions.rows[0][1]), "publisher");
    assert_eq!(text(&subscriptions.rows[0][2]), "source");
    assert_eq!(text(&subscriptions.rows[0][6]), "shared");
    assert_eq!(subscriptions.rows[0][8], Cell::Int(0));
    assert_eq!(
        text(&sql(&mut publisher, "SHOW PUBLICATIONS").rows[0][4]),
        "subscriber"
    );
    assert_eq!(
        text(&sql(&mut subscriber, "SHOW CREATE DATABASE shared").rows[0][1]),
        "create database shared from publisher publication p_full"
    );

    sql(&mut subscriber, "USE shared");
    assert_eq!(sql(&mut subscriber, "SHOW TABLES").rows.len(), 1);
    assert_eq!(
        sql(&mut subscriber, "SELECT id,code FROM items").rows,
        vec![vec![Cell::Int(1), Cell::Text("one".into())]]
    );
    sql(&mut publisher, "INSERT INTO source.items VALUES (2,'two')");
    assert_eq!(
        sql(&mut subscriber, "SELECT id FROM items ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut publisher, "CREATE TABLE source.added_later(id INT)");
    assert_eq!(sql(&mut subscriber, "SHOW TABLES").rows.len(), 2);
    sql(&mut publisher, "DROP TABLE source.added_later");
    assert_eq!(sql(&mut subscriber, "SHOW TABLES").rows.len(), 1);

    let pubs = sql(
        &mut publisher,
        "SELECT account_name,pub_name,database_name,all_table,table_list,account_list,comment \
         FROM mo_catalog.mo_pubs WHERE pub_name='p_full'",
    );
    assert_eq!(pubs.rows.len(), 1);
    assert_eq!(pubs.rows[0].len(), 7);
    assert_eq!(text(&pubs.rows[0][0]), "publisher");
    assert_eq!(pubs.rows[0][3], Cell::Int(1));
    let subs = sql(
        &mut subscriber,
        "SELECT sub_account_name,sub_name,pub_account_name,pub_name,pub_database,pub_tables,status \
         FROM mo_catalog.mo_subs WHERE sub_name='shared'",
    );
    assert_eq!(subs.rows.len(), 1);
    assert_eq!(text(&subs.rows[0][0]), "subscriber");
    assert_eq!(text(&subs.rows[0][2]), "publisher");
    assert_eq!(text(&subs.rows[0][4]), "source");
    assert_eq!(text(&subs.rows[0][5]), "*");
    assert_eq!(subs.rows[0][6], Cell::Int(0));

    let discovery = sql(
        &mut sys,
        "SELECT d.account_id,a.account_name,d.datname,d.dat_id,\
         COALESCE(s.status,0),COALESCE(s.pub_account_id,0),\
         COALESCE(s.pub_database,''),COALESCE(s.pub_tables,'') \
         FROM mo_catalog.mo_database AS d \
         JOIN mo_catalog.mo_account AS a ON a.account_id=d.account_id \
         LEFT JOIN mo_catalog.mo_subs AS s \
         ON s.sub_account_id=d.account_id AND s.sub_name=d.datname \
         WHERE a.account_name='subscriber' AND d.datname='shared'",
    );
    assert_eq!(discovery.rows.len(), 1);
    assert_eq!(discovery.rows[0].len(), 8);
    assert_eq!(discovery.rows[0][4], Cell::Int(0));
    assert_eq!(text(&discovery.rows[0][6]), "source");
    assert_eq!(text(&discovery.rows[0][7]), "*");
    let fingerprints = sql(
        &mut sys,
        "SELECT t.account_id,t.reldatabase,COALESCE(MAX(t.rel_id),0),COUNT(*),\
         COALESCE(SUM(t.rel_id),0),COALESCE(SUM(t.rel_version),0) \
         FROM mo_catalog.mo_tables AS t \
         WHERE t.reldatabase IN ('source','shared') \
         GROUP BY t.account_id,t.reldatabase ORDER BY t.reldatabase",
    );
    assert_eq!(fingerprints.rows.len(), 2);
    assert_eq!(text(&fingerprints.rows[0][1]), "shared");
    assert_eq!(text(&fingerprints.rows[1][1]), "source");
    assert_eq!(fingerprints.rows[0][2..], fingerprints.rows[1][2..]);

    for query in [
        "SELECT table_name FROM information_schema.tables WHERE table_schema='shared' AND table_name='items'",
        "SELECT column_name FROM information_schema.columns WHERE table_schema='shared' AND table_name='items' AND column_name='code'",
        "SELECT relname FROM mo_catalog.mo_tables WHERE reldatabase='shared' AND relname='items'",
        "SELECT attname FROM mo_catalog.mo_columns WHERE att_database='shared' AND att_relname='items' AND attname='code'",
    ] {
        assert_eq!(sql(&mut subscriber, query).rows.len(), 1, "{query}");
    }

    drop((sys, publisher, subscriber));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut publisher = admin(engine, "publisher");
    let mut subscriber = admin(engine, "subscriber");
    assert_eq!(
        sql(&mut subscriber, "SELECT id FROM shared.items ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut publisher, "DROP PUBLICATION p_full");
    sql(&mut subscriber, "DROP DATABASE shared");
    sql(&mut publisher, "DROP DATABASE source");
}

#[test]
fn subscription_is_read_only_and_supports_composition_and_clone() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    create_account(&mut sys, "publisher");
    create_account(&mut sys, "subscriber");
    let mut publisher = admin(engine, "publisher");
    let mut subscriber = admin(engine, "subscriber");
    sql(&mut publisher, "CREATE DATABASE source");
    sql(
        &mut publisher,
        "CREATE TABLE source.items(id INT PRIMARY KEY, code VARCHAR(20), UNIQUE KEY u_code(code))",
    );
    sql(
        &mut publisher,
        "INSERT INTO source.items VALUES (1,'one'),(2,'two')",
    );
    sql(
        &mut publisher,
        "CREATE PUBLICATION p_items DATABASE source TABLE items ACCOUNT subscriber",
    );
    sql(
        &mut subscriber,
        "CREATE DATABASE shared FROM publisher PUBLICATION p_items",
    );
    sql(&mut publisher, "CREATE TABLE source.private(id INT)");
    assert!(
        !sql(&mut subscriber, "SHOW TABLES FROM shared")
            .rows
            .is_empty()
    );
    assert!(
        subscriber
            .execute("SELECT * FROM shared.private", &[], false)
            .is_err()
    );

    sql(&mut subscriber, "CREATE DATABASE local");
    sql(
        &mut subscriber,
        "CREATE TABLE local.copy CLONE shared.items",
    );
    assert_eq!(
        sql(&mut subscriber, "SELECT id FROM local.copy ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert!(
        subscriber
            .execute("INSERT INTO local.copy VALUES (3,'one')", &[], false)
            .is_err(),
        "CLONE must copy the publisher's unique index entries"
    );
    assert_eq!(
        sql(
            &mut subscriber,
            "SELECT l.id FROM local.copy AS l JOIN shared.items AS r ON l.id=r.id ORDER BY l.id",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut subscriber,
            "SELECT COUNT(*) FROM (SELECT id FROM shared.items UNION SELECT id FROM local.copy) AS u",
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );

    for statement in [
        "INSERT INTO shared.items VALUES (3,'three')",
        "UPDATE shared.items SET code='changed' WHERE id=1",
        "UPDATE shared.items AS s JOIN local.copy AS l ON s.id=l.id SET s.code=l.code",
        "DELETE FROM shared.items WHERE id=1",
        "CREATE TABLE shared.bad(id INT)",
        "CREATE TABLE shared.bad_clone CLONE shared.items",
        "DROP TABLE shared.items",
        "TRUNCATE shared.items",
        "CREATE INDEX bad ON shared.items(code)",
        "ALTER TABLE shared.items ADD COLUMN extra INT",
        "CREATE VIEW shared.bad_view AS SELECT * FROM shared.items",
        "DROP VIEW shared.bad_view",
        "LOAD DATA INFILE {'filepath'='/tmp/mors-publication-input-must-not-be-read.parquet','format'='parquet'} INTO TABLE shared.items",
    ] {
        assert_read_only(&mut subscriber, statement);
    }
    assert_eq!(
        sql(&mut publisher, "SELECT COUNT(*) FROM source.items").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn authorization_states_account_all_and_transaction_snapshots() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for account in ["publisher", "consumer", "later"] {
        create_account(&mut sys, account);
    }
    let mut publisher = admin(engine, "publisher");
    let mut consumer = admin(engine, "consumer");
    sql(&mut publisher, "CREATE DATABASE source");
    sql(
        &mut publisher,
        "CREATE TABLE source.items(id INT PRIMARY KEY)",
    );
    sql(&mut publisher, "INSERT INTO source.items VALUES (1)");
    sql(
        &mut publisher,
        "CREATE PUBLICATION p_all DATABASE source ACCOUNT ALL",
    );
    create_account(&mut sys, "after_publication");
    let mut after_publication = admin(engine, "after_publication");
    assert_eq!(
        sql(&mut after_publication, "SHOW SUBSCRIPTIONS ALL")
            .rows
            .len(),
        1
    );
    sql(
        &mut consumer,
        "CREATE DATABASE shared FROM publisher PUBLICATION p_all",
    );
    assert!(
        publisher
            .execute("DROP DATABASE source", &[], false)
            .is_err()
    );

    sql(&mut publisher, "BEGIN");
    sql(&mut publisher, "ALTER PUBLICATION p_all ACCOUNT consumer");
    assert_eq!(
        sql(&mut after_publication, "SHOW SUBSCRIPTIONS ALL")
            .rows
            .len(),
        1,
        "another transaction must retain the committed ACCOUNT ALL candidate"
    );
    sql(&mut publisher, "ROLLBACK");
    assert_eq!(
        sql(&mut after_publication, "SHOW SUBSCRIPTIONS ALL")
            .rows
            .len(),
        1
    );

    sql(&mut publisher, "BEGIN");
    sql(&mut publisher, "INSERT INTO source.items VALUES (2)");
    assert_eq!(
        sql(&mut consumer, "SELECT COUNT(*) FROM shared.items").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut publisher, "COMMIT");
    sql(&mut consumer, "BEGIN");
    assert_eq!(
        sql(&mut consumer, "SELECT COUNT(*) FROM shared.items").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut publisher, "INSERT INTO source.items VALUES (3)");
    assert_eq!(
        sql(&mut consumer, "SELECT COUNT(*) FROM shared.items").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut consumer, "ROLLBACK");
    assert_eq!(
        sql(&mut consumer, "SELECT COUNT(*) FROM shared.items").rows,
        vec![vec![Cell::Int(3)]]
    );

    sql(
        &mut publisher,
        "ALTER PUBLICATION p_all ACCOUNT consumer,later",
    );
    sql(
        &mut publisher,
        "ALTER PUBLICATION p_all ACCOUNT DROP consumer",
    );
    let revoked = sql(&mut consumer, "SHOW SUBSCRIPTIONS ALL");
    assert_eq!(revoked.rows.len(), 1);
    assert_eq!(revoked.rows[0][2], Cell::Null);
    assert_eq!(revoked.rows[0][3], Cell::Null);
    assert_eq!(revoked.rows[0][4], Cell::Null);
    assert_eq!(revoked.rows[0][5], Cell::Null);
    assert_eq!(revoked.rows[0][8], Cell::Int(1));
    assert!(
        consumer
            .execute("SELECT * FROM shared.items", &[], false)
            .is_err()
    );
    sql(
        &mut publisher,
        "ALTER PUBLICATION p_all ACCOUNT ADD consumer",
    );
    assert_eq!(
        sql(&mut consumer, "SHOW SUBSCRIPTIONS ALL").rows[0][8],
        Cell::Int(0)
    );

    sql(&mut publisher, "DROP PUBLICATION p_all");
    let deleted = sql(&mut consumer, "SHOW SUBSCRIPTIONS ALL");
    assert_eq!(deleted.rows.len(), 1);
    assert_eq!(deleted.rows[0][8], Cell::Int(2));
    assert_eq!(deleted.rows[0][2], Cell::Null);
    sql(
        &mut publisher,
        "CREATE PUBLICATION p_all DATABASE source ACCOUNT consumer",
    );
    assert_eq!(
        sql(&mut consumer, "SHOW SUBSCRIPTIONS ALL").rows[0][8],
        Cell::Int(0)
    );
    sql(&mut publisher, "DROP PUBLICATION p_all");
    sql(&mut consumer, "DROP DATABASE shared");
    assert_eq!(sql(&mut consumer, "SHOW SUBSCRIPTIONS ALL").rows.len(), 0);
    sql(
        &mut publisher,
        "CREATE PUBLICATION p_all DATABASE source ACCOUNT later",
    );
    assert_eq!(sql(&mut consumer, "SHOW SUBSCRIPTIONS ALL").rows.len(), 0);
    sql(&mut publisher, "DROP PUBLICATION p_all");
    sql(&mut publisher, "DROP DATABASE source");
}

#[test]
fn publication_ddl_rolls_back_and_corrupt_metadata_fails_closed() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE DATABASE source");
    sql(&mut sys, "BEGIN");
    sql(
        &mut sys,
        "CREATE PUBLICATION rolled_back DATABASE source ACCOUNT ALL",
    );
    sql(&mut sys, "ROLLBACK");
    assert_eq!(sql(&mut sys, "SHOW PUBLICATIONS").rows.len(), 0);
    sql(
        &mut sys,
        "CREATE PUBLICATION durable DATABASE source ACCOUNT ALL",
    );
    drop(sys);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let table = "publications_v1";
        let key = physical::keys_in(&db, table).into_iter().next().unwrap();
        db.put(physical::key(table, key.as_bytes()), b"not-json")
            .unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let database = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = database.begin_write().unwrap();
        let key = {
            let table = tx.open_table(PUBLICATIONS).unwrap();
            let (key, _) = table.iter().unwrap().next().unwrap().unwrap();
            key.value().to_owned()
        };
        tx.open_table(PUBLICATIONS)
            .unwrap()
            .insert(key.as_str(), b"not-json".as_slice())
            .unwrap();
        tx.commit().unwrap();
        drop(database);
    }
    assert!(Engine::open(&fixture.path).is_err());

    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE DATABASE source");
    sql(
        &mut sys,
        "CREATE PUBLICATION durable DATABASE source ACCOUNT ALL",
    );
    drop(sys);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        db.put(physical::key("format", b"version"), 74u64.to_le_bytes())
            .unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let database = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = database.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 74)
            .unwrap();
        tx.commit().unwrap();
        drop(database);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v74 reader"]
fn previous_reader_refuses_v75() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE DATABASE source");
    sql(
        &mut sys,
        "CREATE PUBLICATION durable DATABASE source ACCOUNT ALL",
    );
    drop(sys);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0", "--user", "root"])
        .env("MORS_PASSWORD", "synthetic")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
}
