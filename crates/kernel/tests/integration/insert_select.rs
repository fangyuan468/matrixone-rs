use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn insert_select_materializes_sources_and_uses_transaction_view() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE src(id INT PRIMARY KEY, v INT)",
        "CREATE TABLE dst(id INT PRIMARY KEY, v INT, n INT DEFAULT 7)",
        "INSERT INTO src VALUES(1,10),(2,20)",
    ] {
        sql(&mut session, statement);
    }
    let statement = "INSERT INTO dst(id,v) SELECT id,v FROM src WHERE id>?";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(statement, &[Cell::Int(0)], false)
            .unwrap()
            .affected,
        2
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO dst SELECT id+10,v,n FROM dst").affected,
        2
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v,n FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(7)],
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(7)],
            vec![Cell::Int(11), Cell::Int(10), Cell::Int(7)],
            vec![Cell::Int(12), Cell::Int(20), Cell::Int(7)],
        ]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO src VALUES(3,30)");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO dst(id,v) SELECT id,v FROM src WHERE id=3"
        )
        .affected,
        1
    );
    sql(&mut session, "ROLLBACK");
    assert!(
        sql(&mut session, "SELECT id FROM dst WHERE id=3")
            .rows
            .is_empty()
    );
    assert!(
        sql(&mut session, "SELECT id FROM src WHERE id=3")
            .rows
            .is_empty()
    );

    sql(&mut session, "CREATE TABLE sums(v INT, n BIGINT)");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO sums SELECT v,COUNT(*) FROM dst GROUP BY v"
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut session, "SELECT v,n FROM sums ORDER BY v").rows,
        vec![
            vec![Cell::Int(10), Cell::Int(2)],
            vec![Cell::Int(20), Cell::Int(2)]
        ]
    );
    sql(&mut session, "CREATE TABLE time_src(t TIME(3))");
    sql(&mut session, "CREATE TABLE time_dst(t TIME(3))");
    sql(&mut session, "INSERT INTO time_src VALUES('-12:34:56.125')");
    sql(
        &mut session,
        "INSERT INTO time_dst SELECT x.t FROM (SELECT t FROM time_src) x",
    );
    assert_eq!(
        sql(&mut session, "SELECT t FROM time_dst").rows,
        vec![vec![Cell::Time(-45_296_125_000)]]
    );
}

#[test]
fn insert_select_validates_empty_input_and_fails_atomically() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE src(id INT, v INT)",
        "CREATE TABLE dst(id INT PRIMARY KEY, v INT NOT NULL UNIQUE)",
        "INSERT INTO src VALUES(1,10),(2,NULL),(3,10)",
        "INSERT INTO dst VALUES(9,90)",
    ] {
        sql(&mut session, statement);
    }
    for query in [
        "INSERT INTO dst SELECT id FROM src WHERE id=0",
        "INSERT INTO dst SELECT id,v FROM src WHERE id<3",
        "INSERT INTO dst SELECT id,v FROM src WHERE id<>2",
        "INSERT INTO dst(id,id) SELECT id,v FROM src",
        "INSERT IGNORE INTO dst SELECT id,v FROM src",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM dst").rows,
        vec![vec![Cell::Int(9), Cell::Int(90)]]
    );
    assert!(
        session
            .execute("INSERT INTO dst SELECT id FROM src WHERE id=0", &[], true)
            .is_err()
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO dst SELECT id,v FROM src WHERE id=0"
        )
        .affected,
        0
    );
}

#[test]
fn insert_select_integer_key_dedup_preserves_prior_write() {
    for fixture in [
        Fixture::new(),
        Fixture::new_column_service(mors_kernel::engine::TransactionIsolation::ReadCommitted),
    ] {
        let mut writer = fixture.session();
        sql(
            &mut writer,
            "CREATE TABLE source_ids(id BIGINT UNSIGNED, v VARCHAR(16))",
        );
        sql(
            &mut writer,
            "CREATE TABLE target_ids(id BIGINT UNSIGNED PRIMARY KEY, v VARCHAR(16))",
        );
        sql(
            &mut writer,
            "INSERT INTO source_ids VALUES(0,'zero'),(9223372036854775808,'high'),(18446744073709551615,'max'),(18446744073709551615,'duplicate')",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "INSERT INTO target_ids VALUES(7,'prior')");
        let error = writer
            .execute(
                "INSERT INTO target_ids SELECT id,v FROM source_ids",
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!((error.code, error.state), (1062, "HY000"));
        assert!(error.message.contains("18446744073709551615"));
        assert_eq!(
            sql(&mut writer, "SELECT v FROM target_ids ORDER BY id").rows,
            [[Cell::Text("prior".into())]]
        );
        let reply = sql(
            &mut writer,
            "INSERT INTO target_ids(v,id) SELECT v,id FROM source_ids WHERE v<>'duplicate'",
        );
        assert_eq!(reply.affected, 3);
        sql(&mut writer, "COMMIT");
        assert_eq!(
            sql(
                &mut fixture.session(),
                "SELECT v FROM target_ids ORDER BY id"
            )
            .rows,
            [
                [Cell::Text("zero".into())],
                [Cell::Text("prior".into())],
                [Cell::Text("high".into())],
                [Cell::Text("max".into())]
            ]
        );
    }
}

#[test]
fn insert_select_rechecks_source_and_destination_privileges() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.src(id INT)",
        "CREATE TABLE d.extra(id INT)",
        "CREATE TABLE d.dst(id INT)",
        "INSERT INTO d.src VALUES(1)",
        "INSERT INTO d.extra VALUES(1)",
        "CREATE ROLE writer",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE writer",
        "GRANT INSERT ON TABLE d.dst TO writer",
    ] {
        sql(&mut admin, statement);
    }
    let identity = fixture
        .engine
        .as_ref()
        .unwrap()
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_user(identity)
        .unwrap();
    let query = "INSERT INTO d.dst SELECT id FROM d.src WHERE id>?";
    assert!(user.execute(query, &[], true).is_err());
    assert!(user.execute(query, &[Cell::Int(0)], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE d.src TO writer");
    assert_eq!(user.execute(query, &[], true).unwrap().parameters, 1);
    let join = "INSERT INTO d.dst SELECT s.id FROM d.src s JOIN d.extra e ON s.id=e.id";
    assert!(user.execute(join, &[], true).is_err());
    assert!(user.execute(join, &[], false).is_err());
    assert_eq!(
        user.execute(query, &[Cell::Int(0)], false)
            .unwrap()
            .affected,
        1
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.src FROM writer");
    assert!(user.execute(query, &[], true).is_err());
    assert!(user.execute(query, &[Cell::Int(0)], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE d.src TO writer");
    sql(&mut admin, "REVOKE INSERT ON TABLE d.dst FROM writer");
    assert!(user.execute(query, &[Cell::Int(0)], false).is_err());
    assert_eq!(
        sql(&mut admin, "SELECT id FROM d.dst").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn insert_select_source_rows_are_not_client_result() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE src(v VARCHAR(30000))");
    sql(&mut session, "CREATE TABLE dst(v VARCHAR(30000))");
    sql(&mut session, "BEGIN");
    let value = Cell::Text("x".repeat(30000));
    for _ in 0..145 {
        session
            .execute(
                "INSERT INTO src VALUES(?)",
                std::slice::from_ref(&value),
                false,
            )
            .unwrap();
    }
    sql(&mut session, "COMMIT");
    assert_eq!(
        session
            .execute("INSERT INTO dst SELECT v FROM src", &[], false)
            .unwrap()
            .affected,
        145
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(145)]]
    );
}

#[test]
fn create_table_as_preserves_query_clauses_and_infers_schema() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE x1(a INT, b INT)");
    sql(&mut session, "INSERT INTO x1 VALUES(1,10),(2,20),(3,30)");

    sql(&mut session, "CREATE TABLE x2 AS SELECT * FROM x1 LIMIT 10");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM x2 ORDER BY a").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );

    let statement = "CREATE TABLE limited AS SELECT a AS id,b+1 AS value FROM x1 WHERE a>1 ORDER BY a DESC LIMIT 1 OFFSET 1";
    session.execute(statement, &[], true).unwrap();
    assert!(
        session
            .execute("SELECT * FROM limited", &[], false)
            .is_err()
    );
    sql(&mut session, statement);
    assert_eq!(
        sql(&mut session, "SELECT id,value FROM limited").rows,
        vec![vec![Cell::Int(2), Cell::Int(21)]]
    );

    sql(
        &mut session,
        "CREATE TABLE empty_copy AS SELECT a,b FROM x1 WHERE a<0 LIMIT 1",
    );
    assert!(
        sql(&mut session, "SELECT * FROM empty_copy")
            .rows
            .is_empty()
    );
    sql(&mut session, "INSERT INTO empty_copy VALUES(4,40)");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM empty_copy").rows,
        vec![vec![Cell::Int(4), Cell::Int(40)]]
    );

    sql(
        &mut session,
        "CREATE TABLE defaults(a INT NOT NULL DEFAULT 7,b INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE default_copy AS SELECT a AS id FROM defaults WHERE FALSE",
    );
    sql(&mut session, "INSERT INTO default_copy VALUES()");
    assert_eq!(
        sql(&mut session, "SELECT id FROM default_copy").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert!(
        session
            .execute("INSERT INTO default_copy VALUES(NULL)", &[], false)
            .is_err()
    );
    sql(
        &mut session,
        "CREATE TABLE default_star AS SELECT * FROM defaults WHERE FALSE",
    );
    sql(&mut session, "INSERT INTO default_star(b) VALUES(1)");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM default_star").rows,
        vec![vec![Cell::Int(7), Cell::Int(1)]]
    );

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temporary_copy AS SELECT a,b FROM x1 ORDER BY a LIMIT 1",
    );
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM temporary_copy").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
}

#[test]
fn create_table_as_validates_before_create_and_rolls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE source(a INT, b INT)");
    sql(&mut session, "INSERT INTO source VALUES(1,10)");

    for statement in [
        "CREATE TABLE invalid AS SELECT missing FROM source LIMIT 1",
        "CREATE TABLE invalid AS SELECT a AS same,b AS same FROM source",
        "CREATE TABLE invalid(a INT) AS SELECT a FROM source",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
        assert!(
            session
                .execute("SELECT * FROM invalid", &[], false)
                .is_err()
        );
    }

    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE TABLE rolled_back AS SELECT a,b FROM source LIMIT 1",
    );
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM rolled_back").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    sql(&mut session, "ROLLBACK");
    assert!(
        session
            .execute("SELECT * FROM rolled_back", &[], false)
            .is_err()
    );
}

#[test]
fn mixed_insert_batches_define_stable_unordered_ctas_row_sets() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE x1(a INT, b INT)");
    sql(&mut session, "INSERT INTO x1 VALUES(1,1),(2,2),(3,3)");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO x1 SELECT 42,result FROM generate_series(1,4096,1) g",
        )
        .affected,
        4096
    );
    sql(&mut session, "INSERT INTO x1 VALUES(10,10),(20,20)");

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM x1 LIMIT 8").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(3)],
            vec![Cell::Int(42), Cell::Int(1)],
            vec![Cell::Int(42), Cell::Int(2)],
            vec![Cell::Int(42), Cell::Int(3)],
            vec![Cell::Int(42), Cell::Int(4)],
            vec![Cell::Int(42), Cell::Int(5)],
        ]
    );

    sql(&mut session, "CREATE TABLE x2 AS SELECT * FROM x1 LIMIT 10");
    let mut expected = vec![
        vec![Cell::Int(1), Cell::Int(1)],
        vec![Cell::Int(2), Cell::Int(2)],
        vec![Cell::Int(3), Cell::Int(3)],
    ];
    expected.extend((1..=7).map(|value| vec![Cell::Int(42), Cell::Int(value)]));
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM x2 ORDER BY a,b").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM x2 JOIN x1 ON x1.a=x2.a",).rows,
        vec![vec![Cell::Int(28675)]]
    );

    sql(&mut session, "CREATE TABLE small_select(a INT)");
    sql(&mut session, "INSERT INTO small_select VALUES(1)");
    sql(&mut session, "INSERT INTO small_select SELECT 2");
    sql(&mut session, "INSERT INTO small_select VALUES(3)");
    assert_eq!(
        sql(&mut session, "SELECT a FROM small_select").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}

#[test]
fn create_table_as_covers_indexes_explicit_columns_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE src(id INT PRIMARY KEY, v INT, INDEX idx_v(v))",
    );
    sql(&mut session, "INSERT INTO src VALUES (1,10),(2,20)");
    sql(
        &mut session,
        "CREATE TABLE empty_copy AS SELECT id,v FROM src WHERE id<0",
    );
    assert!(
        sql(&mut session, "SELECT id,v FROM empty_copy")
            .rows
            .is_empty()
    );
    sql(
        &mut session,
        "CREATE TABLE copied AS SELECT id,v FROM src ORDER BY id",
    );
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(10)],
        vec![Cell::Int(2), Cell::Int(20)],
    ];
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM copied ORDER BY id").rows,
        expected
    );
    let explicit = session
        .execute(
            "CREATE TABLE explicit(id INT) AS SELECT id FROM src",
            &[],
            false,
        )
        .unwrap_err();
    assert!(
        explicit.message.contains("explicit column definitions"),
        "{explicit:?}"
    );
    assert!(
        session
            .execute("SELECT * FROM explicit", &[], false)
            .is_err()
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE visible AS SELECT id,v FROM src");
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM visible ORDER BY id").rows,
        expected
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        session
            .execute("SELECT * FROM visible", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM copied ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM src WHERE v=20").rows,
        vec![vec![Cell::Int(20)]]
    );
}

#[test]
fn insert_select_division_and_remainder_fill_composite_integer_key() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t2(a INT,b INT,PRIMARY KEY(a,b))",
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO t2 SELECT result/100,result%100 FROM generate_series(1,10000,1) g",
        )
        .affected,
        10000
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t2").rows,
        vec![vec![Cell::Int(10000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,b FROM t2 WHERE b=50 ORDER BY a LIMIT 4"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(50)],
            vec![Cell::Int(2), Cell::Int(50)],
            vec![Cell::Int(3), Cell::Int(50)],
            vec![Cell::Int(4), Cell::Int(50)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,b FROM t2 WHERE b=0 ORDER BY a DESC LIMIT 2"
        )
        .rows,
        vec![
            vec![Cell::Int(100), Cell::Int(0)],
            vec![Cell::Int(99), Cell::Int(0)]
        ]
    );
}
