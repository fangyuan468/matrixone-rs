mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::ReadableDatabase;
use std::sync::atomic::Ordering;

#[test]
fn matrixflow_chunked_identity_lookup_uses_bounded_or_chain() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE identity_metadata(\
         node_id VARCHAR(255),version VARCHAR(255),user_id VARCHAR(255),deleted_at TIMESTAMP NULL)",
    );
    sql(
        &mut session,
        "INSERT INTO identity_metadata VALUES ('moi:stage101.depth.099','v1','worker',NULL)",
    );
    let predicates = |count| {
        (0..count)
            .map(|index| {
                format!(
                    "(node_id='moi:stage101.depth.{index:03}' AND version='v1' AND user_id='worker')"
                )
            })
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    let result = sql(
        &mut session,
        &format!(
            "SELECT node_id FROM identity_metadata WHERE deleted_at IS NULL AND ({})",
            predicates(100)
        ),
    );
    assert_eq!(
        result.rows,
        vec![vec![Cell::Text("moi:stage101.depth.099".into())]]
    );
    let result = sql(
        &mut session,
        &format!(
            "SELECT node_id FROM identity_metadata WHERE deleted_at IS NULL AND ({})",
            predicates(256)
        ),
    );
    assert_eq!(
        result.rows,
        vec![vec![Cell::Text("moi:stage101.depth.099".into())]]
    );
    let error = session
        .execute(
            &format!(
                "SELECT node_id FROM identity_metadata WHERE deleted_at IS NULL AND ({})",
                predicates(513)
            ),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1064);
    assert!(error.message.contains("boolean chain exceeds 512 operands"));
}

#[test]
fn matrixflow_receiver_lease_renewal_uses_bounded_boolean_chains() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE managed_receiver_shard_leases(\
         provider VARCHAR(32),shard_id INT,owner_id VARCHAR(64),fence BIGINT,\
         lease_until TIMESTAMP(6),updated_at TIMESTAMP(6),\
         PRIMARY KEY(provider,shard_id))",
    );
    let values = (0..256)
        .map(|shard| {
            format!("('wecom',{shard},'',0,'2026-11-20 15:20:21.341','2026-11-20 15:20:21.341')")
        })
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &mut session,
        &format!("INSERT INTO managed_receiver_shard_leases VALUES {values}"),
    );
    let predicates = (0..256)
        .map(|shard| {
            format!(
                "(shard_id={shard} AND owner_id='' AND fence=0 \
                 AND lease_until='2026-11-20 15:20:21.341')"
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    let result = sql(
        &mut session,
        &format!(
            "UPDATE managed_receiver_shard_leases \
             SET lease_until='2026-11-20 15:30:02.366',updated_at='2026-11-20 15:11:32.366' \
             WHERE provider='wecom' AND lease_until>'2026-11-20 15:11:32.366' \
             AND ({predicates})"
        ),
    );
    assert_eq!(result.affected, 256);
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM managed_receiver_shard_leases \
             WHERE lease_until='2026-11-20 15:30:02.366'",
        )
        .rows,
        vec![vec![Cell::Int(256)]]
    );
}

#[test]
fn transactions_vectors_statement_atomicity_and_restart() {
    let mut f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE DATABASE app");
    sql(&mut a, "USE app");
    sql(&mut b, "USE app");
    sql(
        &mut a,
        "CREATE TABLE items(id BIGINT PRIMARY KEY, tenant INT NOT NULL, note TEXT, embedding VECF32(2))",
    );
    sql(
        &mut a,
        "INSERT INTO items VALUES(1,1,NULL,'[0,0]'),(2,1,'second','[3,4]'),(3,2,'other','[0,0]')",
    );
    let result = sql(
        &mut a,
        "SELECT id, l2_distance(embedding, '[0,0]') AS distance FROM items WHERE tenant=1 ORDER BY distance,id LIMIT 2",
    );
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::Int(1), Cell::Float(0.0)],
            vec![Cell::Int(2), Cell::Float(5.0)]
        ]
    );
    sql(&mut a, "BEGIN");
    sql(
        &mut a,
        "UPDATE items SET embedding='[6,8]',note='pending' WHERE id=1",
    );
    assert_eq!(
        sql(
            &mut a,
            "SELECT l2_distance(embedding,'[0,0]') FROM items WHERE id=1"
        )
        .rows[0][0],
        Cell::Float(10.0)
    );
    assert_eq!(
        sql(&mut b, "SELECT note FROM items WHERE id=1").rows[0][0],
        Cell::Null
    );
    assert_eq!(
        b.execute("INSERT INTO items VALUES(4,1,NULL,'[0,0]')", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT note FROM items WHERE id=1").rows[0][0],
        Cell::Null
    );
    sql(&mut a, "BEGIN");
    let duplicate = a
        .execute(
            "INSERT INTO items VALUES(4,1,NULL,'[1,2]'),(2,1,NULL,'[2,2]')",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(duplicate.code, 1062);
    assert_eq!(duplicate.state, "23000");
    assert_eq!(duplicate.message, "Duplicate entry '2' for key 'id'");
    assert!(
        sql(&mut a, "SELECT id FROM items WHERE id=4")
            .rows
            .is_empty()
    );
    sql(&mut a, "DELETE FROM items WHERE id=2");
    sql(&mut a, "COMMIT");
    assert!(
        sql(&mut b, "SELECT id FROM items WHERE id=2")
            .rows
            .is_empty()
    );
    drop(a);
    drop(b);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "USE app");
    assert_eq!(
        sql(&mut s, "SELECT id FROM items ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
}

#[test]
fn duplicate_primary_keys_report_value_and_preserve_statement_atomicity() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE entries(k BIGINT PRIMARY KEY, v INT)");
    s.execute(
        "INSERT INTO entries VALUES(?,?)",
        &[Cell::Int(i64::MIN), Cell::Int(10)],
        false,
    )
    .unwrap();
    sql(&mut s, "BEGIN");
    for (statement, value) in [
        ("INSERT INTO entries VALUES(5,1),(5,2)", "5"),
        (
            "INSERT INTO entries VALUES(6,1),(-9223372036854775808,2)",
            "-9223372036854775808",
        ),
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1062, "23000"));
        assert_eq!(
            error.message,
            format!("Duplicate entry '{value}' for key 'k'")
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT k FROM entries ORDER BY k").rows,
        vec![vec![Cell::Int(i64::MIN)]]
    );
    sql(&mut s, "COMMIT");
}

#[test]
fn rejected_features_nulls_and_exact_integer_parameters() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id BIGINT PRIMARY KEY, value INT, embedding VECF32(2))",
    );
    let p = s.execute("INSERT INTO t VALUES(?,?,?)", &[], true).unwrap();
    assert_eq!(p.parameters, 3);
    let minimum = i64::MIN;
    s.execute(
        "INSERT INTO t VALUES(?,?,?)",
        &[Cell::Int(minimum), Cell::Null, Cell::Text("[1,2]".into())],
        false,
    )
    .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE value IS NULL").rows,
        vec![vec![Cell::Int(minimum)]]
    );
    assert!(
        sql(&mut s, "SELECT id FROM t WHERE value=NULL")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut s, "SELECT NULL AND FALSE,NULL OR TRUE,NOT NULL").rows,
        vec![vec![Cell::Int(0), Cell::Int(1), Cell::Null]]
    );
    for text in [
        "CREATE TABLE x(id TEXT PRIMARY KEY)",
        "SELECT id FROM t GROUP BY id WITH ROLLUP",
        "SELECT unknown_function(id) FROM t",
        "SELECT 1; SELECT 2",
        "SET @@global.autocommit=0",
    ] {
        assert!(
            s.execute(text, &[], false).is_err(),
            "silently accepted {text}"
        );
    }
    let overflow = s
        .execute("INSERT INTO t VALUES(2,2147483648,'[0,0]')", &[], false)
        .unwrap_err();
    assert_eq!((overflow.code, overflow.state), (1690, "22001"));
    assert!(
        s.execute("INSERT INTO t VALUES(2,1,'[1]')", &[], false)
            .is_err()
    );
    assert!(
        s.execute("INSERT INTO t VALUES(2,1,'[1e40,0]')", &[], false)
            .is_err()
    );
    assert!(sql(&mut s, "SELECT id FROM t LIMIT 0").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE id=-9223372036854775808").rows[0][0],
        Cell::Int(minimum)
    );
}

#[test]
fn closing_uncommitted_session_rolls_back_and_releases_writer() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO t VALUES(1)");
    drop(s);
    let mut s = f.session();
    assert!(sql(&mut s, "SELECT * FROM t").rows.is_empty());
    sql(&mut s, "INSERT INTO t VALUES(2)");
    assert!(
        Engine::open(&f.path).is_err(),
        "data directory allowed two engine owners"
    );
    s.cancel.store(true, Ordering::Release);
    assert_eq!(
        s.execute("SELECT * FROM t", &[], false).unwrap_err().code,
        1317
    );
}

#[test]
fn unknown_format_and_contradictory_defaults_are_rejected() {
    let mut f = Fixture::new();
    let mut s = f.session();
    assert!(
        s.execute(
            "CREATE TABLE t(id BIGINT PRIMARY KEY DEFAULT NULL)",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut s, "CREATE TABLE t(id BIGINT PRIMARY KEY, v VECF32(2))");
    sql(&mut s, "INSERT INTO t VALUES(1,'[0,0]')");
    assert!(
        sql(&mut s, "SELECT l2_distance(v,'[0]') FROM t LIMIT 0")
            .rows
            .is_empty()
    );
    drop(s);
    f.engine.take();
    {
        let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("version", 99)
            .unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(Engine::open(&f.path).err().unwrap().code, 1235);
}

#[test]
fn jdbc_system_variables_are_typed() {
    let f = Fixture::new();
    let mut s = f.session();
    let reply = sql(
        &mut s,
        "SELECT @@session.auto_increment_increment, @@max_allowed_packet, @@performance_schema, @@global.performance_schema",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(4 * 1024 * 1024),
            Cell::Int(0),
            Cell::Int(0),
        ]]
    );
    assert_eq!(
        sql(&mut s, "SELECT @@character_set_results, @@sql_mode").rows,
        vec![vec![
            Cell::Text("utf8mb4".into()),
            Cell::Text("ERROR_FOR_DIVISION_BY_ZERO,STRICT_TRANS_TABLES".into())
        ]]
    );
    for statement in [
        "SET NAMES utf8mb4",
        "SET NAMES 'utf8mb4';",
        "SET NAMES utf8mb4 COLLATE utf8mb4_bin",
        "SET NAMES DEFAULT",
    ] {
        sql(&mut s, statement);
    }
    for statement in [
        "SET character_set_results = NULL",
        "SET SESSION character_set_results = NULL",
        "SET @@session.character_set_results = NULL",
    ] {
        sql(&mut s, statement);
        assert_eq!(
            sql(&mut s, "SELECT @@character_set_results").rows,
            vec![vec![Cell::Text(String::new())]]
        );
    }
    sql(&mut s, "SET NAMES utf8mb4");
    assert_eq!(
        sql(&mut s, "SELECT @@character_set_results").rows,
        vec![vec![Cell::Text("utf8mb4".into())]]
    );
    sql(&mut s, "SET character_set_results = NULL");
    sql(&mut s, "SET character_set_results = DEFAULT");
    assert_eq!(
        sql(&mut s, "SELECT @@character_set_results").rows,
        vec![vec![Cell::Text("utf8mb4".into())]]
    );
    for statement in [
        "SET GLOBAL character_set_results = NULL",
        "SET character_set_results = latin1",
        "SET character_set_results = 1",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1235,
            "silently accepted {statement}"
        );
    }
    assert_eq!(
        sql(
            &mut s,
            "SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection",
        )
        .rows,
        vec![vec![
            Cell::Text("utf8mb4".into()),
            Cell::Text("utf8mb4".into()),
            Cell::Text("utf8mb4".into()),
            Cell::Text("utf8mb4_bin".into()),
        ]]
    );
    for statement in [
        "SET NAMES utf8",
        "SET NAMES utf8mb4 COLLATE utf8mb4_general_ci",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1235,
            "silently accepted {statement}"
        );
    }
    assert_eq!(
        s.execute("SELECT @@unknown_variable", &[], false)
            .unwrap_err()
            .code,
        1193
    );
    assert!(
        s.execute("SELECT @@global.max_allowed_packet.extra", &[], false)
            .is_err()
    );
    sql(&mut s, "SET sql_mode=''");
    assert_eq!(
        sql(&mut s, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(String::new())]]
    );
}

#[test]
fn database_drop_removes_catalog_and_rows_durably() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE DATABASE gone");
    sql(&mut s, "CREATE DATABASE kept");
    sql(
        &mut s,
        "CREATE TABLE gone.items(id INT PRIMARY KEY, v VECF32(2))",
    );
    sql(&mut s, "CREATE TABLE kept.items(id INT PRIMARY KEY)");
    sql(&mut s, "INSERT INTO gone.items VALUES(1,'[3,4]')");
    sql(&mut s, "INSERT INTO kept.items VALUES(2)");
    sql(&mut s, "USE gone");
    sql(&mut s, "BEGIN");
    sql(&mut s, "DROP DATABASE gone");
    assert!(s.execute("USE gone", &[], false).is_err());
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "USE gone");
    assert_eq!(
        sql(&mut s, "SELECT id FROM items").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "DROP DATABASE gone");
    assert_eq!(
        sql(&mut s, "SELECT DATABASE()").rows,
        vec![vec![Cell::Text(String::new())]]
    );
    assert_eq!(
        s.execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap_err()
            .code,
        1046
    );
    assert_eq!(
        s.execute("DROP DATABASE gone", &[], false)
            .unwrap_err()
            .code,
        1008
    );
    sql(&mut s, "DROP DATABASE IF EXISTS gone");
    sql(&mut s, "CREATE DATABASE gone");
    sql(
        &mut s,
        "CREATE TABLE gone.items(id INT PRIMARY KEY, v VECF32(2))",
    );
    assert!(sql(&mut s, "SELECT * FROM gone.items").rows.is_empty());
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert!(sql(&mut s, "SELECT * FROM gone.items").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT id FROM kept.items").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn tables_without_primary_keys_preserve_duplicates_and_rollback() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE events(v INT, embedding VECF32(2))");
    sql(
        &mut s,
        "INSERT INTO events VALUES(1,'[3,4]'),(1,'[3,4]'),(NULL,NULL)",
    );
    let result = sql(&mut s, "SELECT * FROM events WHERE v=1");
    assert_eq!(result.columns.len(), 2, "hidden identity leaked");
    assert_eq!(result.rows.len(), 2);
    assert_eq!(sql(&mut s, "UPDATE events SET v=2 WHERE v=1").affected, 2);
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO events VALUES(3,'[0,0]')");
    sql(&mut s, "ROLLBACK");
    assert!(
        sql(&mut s, "SELECT * FROM events WHERE v=3")
            .rows
            .is_empty()
    );
    assert!(
        s.execute("INSERT INTO events VALUES(4,'[0,0]'),(5,'[0]')", &[], false)
            .is_err()
    );
    assert!(
        sql(&mut s, "SELECT * FROM events WHERE v=4")
            .rows
            .is_empty()
    );
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "INSERT INTO events VALUES(2,'[3,4]')");
    assert_eq!(sql(&mut s, "SELECT v FROM events WHERE v=2").rows.len(), 3);
    assert_eq!(sql(&mut s, "DELETE FROM events WHERE v=2").affected, 3);
    sql(&mut s, "INSERT INTO events VALUES(6,'[0,0]'),(6,'[0,0]')");
    assert_eq!(sql(&mut s, "SELECT v FROM events").rows.len(), 3);
}

#[test]
fn f64_vectors_preserve_precision_parameters_and_transaction_boundaries() {
    let mut f = Fixture::new();
    let mut s = f.session();
    let mut reader = f.session();
    sql(
        &mut s,
        "CREATE TABLE precise(id INT PRIMARY KEY, a VECF32(2), b VECF64(2))",
    );
    sql(
        &mut s,
        "INSERT INTO precise VALUES(1,'[16777217,0]','[16777217,0]'),(2,NULL,NULL)",
    );
    assert_eq!(
        sql(&mut s, "SELECT a,b,l2_distance(a,b),l2_distance(b,'[16777216,0]'),vector_dims(b) FROM precise WHERE id=1").rows,
        vec![vec![Cell::Vector(vec![16777216.0, 0.0]), Cell::Vector64(vec![16777217.0, 0.0]), Cell::Float(1.0), Cell::Float(1.0), Cell::Int(2)]]
    );
    let reply = s
        .execute(
            "SELECT l2_distance(?,?),vector_dims(?)",
            &[
                Cell::Vector64(vec![16777217.0, 0.0]),
                Cell::Vector64(vec![16777216.0, 0.0]),
                Cell::Vector64(vec![1.0, 2.0]),
            ],
            false,
        )
        .unwrap();
    assert_eq!(reply.rows, vec![vec![Cell::Float(1.0), Cell::Int(2)]]);
    s.execute(
        "INSERT INTO precise VALUES(?,?,?)",
        &[
            Cell::Int(3),
            Cell::Vector(vec![1.0, 2.0]),
            Cell::Vector64(vec![16777219.0, 0.0]),
        ],
        false,
    )
    .unwrap();
    assert_eq!(
        sql(
            &mut s,
            "SELECT l2_distance_sq(b,'[16777214,4]') FROM precise WHERE id=1"
        )
        .rows,
        vec![vec![Cell::Float(25.0)]]
    );
    let nulls = sql(
        &mut s,
        "SELECT l2_distance(b,'[0,0]'),l2_distance_sq(b,NULL),vector_dims(b),CAST(NULL AS VECF64(2)) FROM precise WHERE id=2",
    );
    assert_eq!(nulls.rows, vec![vec![Cell::Null; 4]]);
    assert_eq!(
        nulls
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["float", "float", "int", "vector"]
    );
    assert_eq!(nulls.columns[3].dimension, Some(2));
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE precise SET b='[16777220,4]' WHERE id=1");
    assert_eq!(
        sql(
            &mut reader,
            "SELECT l2_distance(b,'[16777217,0]') FROM precise WHERE id=1"
        )
        .rows,
        vec![vec![Cell::Float(0.0)]]
    );
    assert!(
        s.execute("UPDATE precise SET b='[1,2,3]'", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM precise WHERE id=1").rows,
        vec![vec![Cell::Vector64(vec![16777220.0, 4.0])]]
    );
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "BEGIN");
    assert!(
        s.execute(
            "INSERT INTO precise VALUES(4,NULL,'[1,2]'),(5,NULL,'[1]')",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        sql(&mut s, "SELECT id FROM precise WHERE id=4")
            .rows
            .is_empty()
    );
    sql(&mut s, "UPDATE precise SET b='[16777220,4]' WHERE id=1");
    sql(&mut s, "COMMIT");
    drop(s);
    drop(reader);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(
            &mut s,
            "SELECT l2_distance(b,'[16777217,0]') FROM precise WHERE id=1"
        )
        .rows,
        vec![vec![Cell::Float(5.0)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM precise WHERE id=3").rows,
        vec![vec![Cell::Vector64(vec![16777219.0, 0.0])]]
    );
}

#[test]
fn vector_cast_limits_errors_and_storage_reader_version() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE legacy(id INT PRIMARY KEY, v VECF32(2))",
    );
    sql(&mut s, "INSERT INTO legacy VALUES(1,'[3,4]')");
    for text in [
        "CREATE TABLE invalid(v VECF64(0))",
        "CREATE TABLE invalid(v VECF64(4097))",
        "CREATE TABLE invalid(v VECF64(2), id DECIMAL(3,4))",
        "SELECT CAST('[1]' AS VECF64(2))",
        "SELECT CAST('[]' AS VECF64(1))",
        "SELECT CAST('[1e309]' AS VECF64(1))",
        "SELECT CAST('[null]' AS VECF64(1))",
        "SELECT CAST('[1e40]' AS VECF32(1))",
        "SELECT TRY_CAST('[1]' AS VECF64(1))",
        "SELECT CAST(NULL AS VECF64(0))",
        "SELECT CAST(CAST('[1]' AS VECF32(1)) AS TEXT)",
        "SELECT vector_dims()",
        "SELECT vector_dims(1)",
        "SELECT l2_distance_sq('[1]','[1,2]')",
    ] {
        assert!(
            s.execute(text, &[], false).is_err(),
            "silently accepted {text}"
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT CAST('[1]' AS TEXT)").rows,
        vec![vec![Cell::Text("[1]".into())]]
    );
    assert_eq!(
        s.execute(
            "SELECT l2_distance_sq(CAST('[1e200]' AS VECF64(1)), '[0]')",
            &[],
            false
        )
        .unwrap_err()
        .state,
        "22003"
    );
    let dims = sql(
        &mut s,
        "SELECT vector_dims(CAST('[1,2]' AS VECF64(2))) LIMIT 0",
    );
    assert!(dims.rows.is_empty());
    assert_eq!(dims.columns[0].kind, "int");
    drop(s);
    f.engine.take();
    let version = || {
        let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        let table = tx
            .open_table(redb::TableDefinition::<&str, u64>::new("format"))
            .unwrap();
        table.get("version").unwrap().unwrap().value()
    };
    assert_eq!(version(), 67, "failed DDL upgraded storage");
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT v FROM legacy").rows,
        vec![vec![Cell::Vector(vec![3.0, 4.0])]]
    );
    sql(&mut s, "CREATE TABLE upgraded(v VECF64(2))");
    sql(&mut s, "DROP TABLE upgraded");
    drop(s);
    f.engine.take();
    assert_eq!(version(), 67, "reader requirement was downgraded");
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT id FROM legacy").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    f.engine.take();
    assert_eq!(version(), 67, "reopening downgraded storage");
}

#[test]
fn f64_vector_elements_roundtrip_bit_exactly_across_storage() {
    let mut values = vec![
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        -0.0,
        1.0000000000000002,
    ];
    let mut bits = 42_u64;
    for _ in 0..1024 {
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        let value = f64::from_bits(bits);
        if value.is_finite() {
            values.push(value);
        }
    }
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        &format!("CREATE TABLE exact(v VECF64({}))", values.len()),
    );
    s.execute(
        "INSERT INTO exact VALUES(?)",
        &[Cell::Vector64(values.clone())],
        false,
    )
    .unwrap();
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let Cell::Vector64(actual) = sql(&mut f.session(), "SELECT v FROM exact")
        .rows
        .remove(0)
        .remove(0)
    else {
        panic!("f64 vector type lost after restart");
    };
    assert_eq!(actual.len(), values.len());
    for (index, (actual, expected)) in actual.iter().zip(values).enumerate() {
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "element {index}: {actual:?} != {expected:?}"
        );
    }
}

#[test]
fn auto_increment_is_autonomous_session_local_and_durable() {
    let mut f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE generated(id INT PRIMARY KEY AUTO_INCREMENT,note TEXT,v VECF64(2))",
    );
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 1);
    assert_eq!(
        sql(&mut a, "INSERT INTO generated(note) VALUES('a'),('b')").insert_id,
        3
    );
    assert_eq!(
        sql(&mut a, "INSERT INTO generated(id) VALUES(50)").insert_id,
        0
    );
    assert_eq!(
        sql(&mut a, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(3)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(0)]]
    );
    assert_eq!(
        sql(&mut a, "INSERT INTO generated VALUES(NULL,NULL,NULL)").insert_id,
        51
    );
    assert_eq!(
        sql(
            &mut a,
            "INSERT INTO generated(id) VALUES(NULL),(-1),(100),(0)"
        )
        .insert_id,
        101
    );
    assert_eq!(
        a.execute("INSERT INTO generated(id) VALUES(NULL),(1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM generated WHERE id=102")
            .rows
            .len(),
        0
    );
    assert_eq!(
        sql(&mut a, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(101)]]
    );
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 103);
    // The point-lookup optimization must use the current session's function value.
    assert_eq!(
        sql(&mut a, "SELECT id FROM generated WHERE id=last_insert_id()").rows,
        vec![vec![Cell::Int(103)]]
    );
    sql(&mut a, "BEGIN");
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 104);
    assert_eq!(
        b.execute("INSERT INTO generated VALUES()", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(104)]]
    );
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 105);
    sql(&mut a, "BEGIN");
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 106);
    drop(a);
    assert_eq!(sql(&mut b, "INSERT INTO generated VALUES()").insert_id, 107);
    assert_eq!(
        sql(&mut b, "UPDATE generated SET id=200 WHERE id=107").affected,
        1
    );
    sql(&mut b, "DELETE FROM generated");
    assert_eq!(sql(&mut b, "INSERT INTO generated VALUES()").insert_id, 201);
    drop(b);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut a = f.session();
    assert_eq!(
        sql(&mut a, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(0)]]
    );
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 202);
    sql(&mut a, "DROP TABLE generated");
    sql(
        &mut a,
        "CREATE TABLE generated(id INT AUTO_INCREMENT) AUTO_INCREMENT=10",
    );
    assert_eq!(sql(&mut a, "INSERT INTO generated VALUES()").insert_id, 10);
}

#[test]
fn auto_increment_multiple_columns_mixed_values_and_boundaries() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE mixed(id INT AUTO_INCREMENT)");
    assert_eq!(
        sql(&mut s, "INSERT INTO mixed VALUES(-1),(NULL),(100),(NULL)").insert_id,
        102
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM mixed ORDER BY id").rows,
        vec![
            vec![Cell::Int(-1)],
            vec![Cell::Int(100)],
            vec![Cell::Int(101)],
            vec![Cell::Int(102)]
        ]
    );
    assert_eq!(sql(&mut s, "INSERT INTO mixed VALUES(-2)").insert_id, 0);
    assert_eq!(sql(&mut s, "INSERT INTO mixed VALUES()").insert_id, 103);
    sql(
        &mut s,
        "CREATE TABLE multiples(a INT AUTO_INCREMENT,b BIGINT AUTO_INCREMENT,n TEXT) AUTO_INCREMENT=0",
    );
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO multiples(a,b) VALUES(NULL,20),(NULL,NULL)"
        )
        .insert_id,
        21
    );
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM multiples ORDER BY a").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(20)],
            vec![Cell::Int(2), Cell::Int(21)]
        ]
    );
    assert_eq!(
        sql(&mut s, "INSERT INTO multiples(a,b) VALUES(NULL,2)").insert_id,
        0
    );
    assert_eq!(
        sql(&mut s, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(21)]]
    );
    assert!(
        s.execute("INSERT INTO multiples(a) VALUES()", &[], false)
            .is_err()
    );
    assert!(
        s.execute("CREATE TABLE bad(a DOUBLE AUTO_INCREMENT)", &[], false)
            .is_err()
    );
    assert!(
        s.execute("CREATE TABLE bad(a INT) AUTO_INCREMENT=10", &[], false)
            .is_err()
    );
    sql(
        &mut s,
        "CREATE TABLE bad(a INT AUTO_INCREMENT) AUTO_INCREMENT=2147483648",
    );
    assert_eq!(
        s.execute("INSERT INTO bad VALUES()", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    assert!(s.execute("SELECT last_insert_id(7)", &[], false).is_err());
    assert_eq!(sql(&mut s, "UPDATE multiples SET b=99").affected, 3);
    assert_eq!(
        sql(&mut s, "INSERT INTO multiples(a,b) VALUES(NULL,NULL)").insert_id,
        100
    );
    sql(
        &mut s,
        "CREATE TABLE boundary(id INT PRIMARY KEY AUTO_INCREMENT) AUTO_INCREMENT=2147483647",
    );
    assert_eq!(
        sql(&mut s, "INSERT INTO boundary VALUES()").insert_id,
        i32::MAX as u64
    );
    assert_eq!(
        s.execute("INSERT INTO boundary VALUES()", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    sql(
        &mut s,
        "CREATE TABLE wide(id BIGINT PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(&mut s, "INSERT INTO wide VALUES(9223372036854775807)");
    assert_eq!(
        s.execute("INSERT INTO wide VALUES()", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    sql(&mut s, "INSERT INTO wide VALUES(-9223372036854775808)");
    sql(&mut s, "CREATE DATABASE gone");
    sql(&mut s, "CREATE TABLE gone.t(id INT AUTO_INCREMENT)");
    sql(&mut s, "INSERT INTO gone.t VALUES()");
    sql(&mut s, "DROP DATABASE gone");
    sql(&mut s, "CREATE DATABASE gone");
    sql(&mut s, "CREATE TABLE gone.t(id INT AUTO_INCREMENT)");
    assert_eq!(sql(&mut s, "INSERT INTO gone.t VALUES()").insert_id, 1);
}

#[test]
#[cfg(not(feature = "rocks-sql"))]
fn sequence_store_format_identity_and_missing_file_fail_closed() {
    use redb::TableDefinition;
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE generated(id INT AUTO_INCREMENT)");
    sql(&mut s, "INSERT INTO generated VALUES()");
    // Creating f64 afterwards must never lower the creation-metadata format.
    sql(&mut s, "CREATE TABLE vector64(v VECF64(1))");
    drop(s);
    f.engine.take();
    let main = redb::Database::open(f.path.join("mors.redb")).unwrap();
    let tx = main.begin_read().unwrap();
    assert_eq!(
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        67
    );
    drop(tx);
    drop(main);
    let sidecar = f.path.join("sequences.redb");
    let saved = f.path.join("saved.redb");
    std::fs::rename(&sidecar, &saved).unwrap();
    assert!(
        Engine::open(&f.path).is_err(),
        "missing counter file must not reset numbers"
    );
    assert!(!sidecar.exists());
    let mut other = Fixture::new();
    let mut s = other.session();
    sql(&mut s, "CREATE TABLE generated(id INT AUTO_INCREMENT)");
    drop(s);
    other.engine.take();
    std::fs::copy(other.path.join("sequences.redb"), &sidecar).unwrap();
    assert!(
        Engine::open(&f.path).is_err(),
        "wrong counter identity must be rejected"
    );
    std::fs::copy(&saved, &sidecar).unwrap();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(sql(&mut s, "INSERT INTO generated VALUES()").insert_id, 2);
    drop(s);
    f.engine.take();
    let counters = redb::Database::open(&sidecar).unwrap();
    let tx = counters.begin_write().unwrap();
    tx.open_table(TableDefinition::<&str, u64>::new("meta_v1"))
        .unwrap()
        .insert("version", 999)
        .unwrap();
    tx.commit().unwrap();
    drop(counters);
    assert!(
        Engine::open(&f.path).is_err(),
        "unknown counter format must be rejected"
    );
    std::fs::copy(&saved, &sidecar).unwrap();
    use std::io::{Seek, SeekFrom, Write};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&sidecar)
        .unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(b"damaged!").unwrap();
    drop(file);
    assert!(
        Engine::open(&f.path).is_err(),
        "damaged counter header must be rejected"
    );
}

#[test]
#[cfg(feature = "rocks-sql")]
fn sequence_store_format_identity_and_missing_file_fail_closed() {
    use std::io::{Seek, SeekFrom, Write};

    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE generated(id INT AUTO_INCREMENT)");
    sql(&mut s, "INSERT INTO generated VALUES()");
    sql(&mut s, "CREATE TABLE vector64(v VECF64(1))");
    drop(s);
    f.engine.take();
    {
        let db = physical::open(&f.path);
        assert_eq!(
            db.get(physical::key("format", b"version"))
                .unwrap()
                .unwrap(),
            67u64.to_le_bytes()
        );
    }
    let sidecar = f.path.join("sequences.rocks");
    let saved = f.path.join("saved-sequences.rocks");
    std::fs::rename(&sidecar, &saved).unwrap();
    assert!(
        Engine::open(&f.path).is_err(),
        "missing counter file must not reset numbers"
    );
    assert!(!sidecar.exists());
    let mut other = Fixture::new();
    let mut s = other.session();
    sql(&mut s, "CREATE TABLE generated(id INT AUTO_INCREMENT)");
    drop(s);
    other.engine.take();
    let other_sidecar = other.path.join("sequences.rocks");
    std::fs::rename(&other_sidecar, &sidecar).unwrap();
    assert!(
        Engine::open(&f.path).is_err(),
        "wrong counter identity must be rejected"
    );
    std::fs::rename(&sidecar, &other_sidecar).unwrap();
    std::fs::rename(&saved, &sidecar).unwrap();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(sql(&mut s, "INSERT INTO generated VALUES()").insert_id, 2);
    drop(s);
    f.engine.take();
    let key = physical::key("meta_v1", b"version");
    let version;
    {
        let db = rocksdb::DB::open(&rocksdb::Options::default(), &sidecar).unwrap();
        version = db.get(&key).unwrap().unwrap();
        db.put(&key, 999u64.to_le_bytes()).unwrap();
    }
    assert!(
        Engine::open(&f.path).is_err(),
        "unknown counter format must be rejected"
    );
    {
        let db = rocksdb::DB::open(&rocksdb::Options::default(), &sidecar).unwrap();
        db.put(&key, version).unwrap();
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(sidecar.join("CURRENT"))
        .unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(b"damaged!").unwrap();
    drop(file);
    assert!(
        Engine::open(&f.path).is_err(),
        "damaged counter header must be rejected"
    );
}
