use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, TransactionIsolation};

fn assert_exhausted(
    session: &mut mors_kernel::engine::Session,
    statement: &str,
    type_name: &str,
    value: &str,
) {
    let error = session.execute(statement, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"), "{statement}");
    assert_eq!(
        error.message,
        format!("data out of range: data type {type_name}, value {value}"),
        "{statement}"
    );
}

#[test]
fn signed_bigint_wide_start_defers_range_check_to_allocation() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id BIGINT AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=9223372036854775806",
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO t VALUES()").insert_id,
        9223372036854775806
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO t VALUES()").insert_id,
        i64::MAX as u64
    );
    assert_exhausted(
        &mut session,
        "INSERT INTO t VALUES()",
        "bigint",
        "9223372036854775808",
    );
    assert_eq!(
        sql(&mut session, "SELECT LAST_INSERT_ID()").rows,
        vec![vec![Cell::UInt(i64::MAX as u64)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(9223372036854775806)],
            vec![Cell::Int(i64::MAX)],
        ]
    );

    sql(&mut session, "BEGIN");
    assert_exhausted(
        &mut session,
        "INSERT INTO t VALUES()",
        "bigint",
        "9223372036854775809",
    );
    sql(&mut session, "ROLLBACK");
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_exhausted(
        &mut session,
        "INSERT INTO t VALUES()",
        "bigint",
        "9223372036854775810",
    );
}

#[test]
fn unsigned_wide_start_and_last_insert_id_use_u64() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE u(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=9223372036854775806",
    );
    sql(
        &mut session,
        "PREPARE generate_id FROM 'INSERT INTO u VALUES()'",
    );
    for expected in [
        9223372036854775806,
        9223372036854775807,
        9223372036854775808,
    ] {
        assert_eq!(sql(&mut session, "EXECUTE generate_id").insert_id, expected);
    }
    sql(
        &mut session,
        "PREPARE read_id FROM 'SELECT LAST_INSERT_ID()'",
    );
    assert_eq!(
        sql(&mut session, "EXECUTE read_id").rows,
        vec![vec![Cell::UInt(9223372036854775808)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM u ORDER BY id").rows,
        vec![
            vec![Cell::UInt(9223372036854775806)],
            vec![Cell::UInt(9223372036854775807)],
            vec![Cell::UInt(9223372036854775808)],
        ]
    );
}

#[test]
fn out_of_range_start_is_accepted_at_create_for_persistent_and_temporary_tables() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE persistent_tiny(id TINYINT AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=254",
    );
    assert_exhausted(
        &mut session,
        "INSERT INTO persistent_tiny VALUES()",
        "tinyint",
        "254",
    );
    assert_exhausted(
        &mut session,
        "INSERT INTO persistent_tiny VALUES()",
        "tinyint",
        "255",
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_exhausted(
        &mut session,
        "INSERT INTO persistent_tiny VALUES()",
        "tinyint",
        "256",
    );
    assert!(
        sql(&mut session, "SELECT id FROM persistent_tiny")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut session, "SELECT LAST_INSERT_ID()").rows,
        vec![vec![Cell::UInt(0)]]
    );

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temporary_tiny(id TINYINT AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=254",
    );
    for value in ["254", "255", "256"] {
        assert_exhausted(
            &mut session,
            "INSERT INTO temporary_tiny VALUES()",
            "tinyint",
            value,
        );
    }
    assert!(
        sql(&mut session, "SELECT id FROM temporary_tiny")
            .rows
            .is_empty()
    );
}

#[test]
fn transactional_create_start_follows_sequence_and_catalog_lifetimes() {
    for isolation in [
        TransactionIsolation::ReadCommitted,
        TransactionIsolation::Snapshot,
    ] {
        let mut fixture = Fixture::new_with_isolation(isolation);
        let mut writer = fixture.session();
        let mut reader = fixture.session();
        for (table, option, first) in [
            ("default_start", "", 1),
            ("session_start", "", 23),
            ("zero_start", "AUTO_INCREMENT=0", 23),
            ("small_start", "AUTO_INCREMENT=3", 3),
            ("wide_start", "AUTO_INCREMENT=4294967296", 4294967296),
        ] {
            if table != "default_start" {
                sql(&mut writer, "SET auto_increment_offset=23");
            }
            let create = format!(
                "CREATE TABLE IF NOT EXISTS {table}(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY) {option}"
            );
            for end in ["ROLLBACK", "COMMIT"] {
                sql(&mut writer, "BEGIN");
                sql(&mut writer, &create);
                let insert = format!("INSERT INTO {table} VALUES()");
                let read = format!("SELECT id FROM {table} ORDER BY id");
                assert_eq!(sql(&mut writer, &insert).insert_id, first);
                sql(
                    &mut writer,
                    &format!(
                        "CREATE TABLE IF NOT EXISTS {table}(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=99"
                    ),
                );
                assert_eq!(sql(&mut writer, &insert).insert_id, first + 1);
                let expected = vec![vec![Cell::UInt(first)], vec![Cell::UInt(first + 1)]];
                assert_eq!(sql(&mut writer, &read).rows, expected);
                let missing = reader.execute(&read, &[], false).unwrap_err();
                assert_eq!((missing.code, missing.state), (1146, "42S02"));
                sql(&mut writer, end);
                if end == "COMMIT" {
                    assert_eq!(sql(&mut reader, &read).rows, expected);
                } else {
                    let missing = reader.execute(&read, &[], false).unwrap_err();
                    assert_eq!((missing.code, missing.state), (1146, "42S02"));
                }
            }
        }

        sql(&mut writer, "BEGIN");
        sql(
            &mut writer,
            "CREATE TABLE narrow(id TINYINT AUTO_INCREMENT PRIMARY KEY, v INT, KEY ix(v)) AUTO_INCREMENT=127",
        );
        assert_exhausted(
            &mut writer,
            "INSERT INTO narrow(v) VALUES(7),(8)",
            "tinyint",
            "128",
        );
        assert!(
            sql(&mut writer, "SELECT id FROM narrow WHERE v=7")
                .rows
                .is_empty()
        );
        assert_eq!(
            sql(&mut writer, "SELECT LAST_INSERT_ID()").rows,
            vec![vec![Cell::UInt(4294967297)]]
        );
        sql(&mut writer, "COMMIT");
        assert!(sql(&mut reader, "SELECT id FROM narrow").rows.is_empty());
        drop(writer);
        drop(reader);
        fixture.engine.take();
        fixture.engine = Some(Engine::open_with_isolation(&fixture.path, isolation).unwrap());
        let mut writer = fixture.session();
        assert_eq!(
            sql(&mut writer, "INSERT INTO wide_start VALUES()").insert_id,
            4294967298
        );
        assert_exhausted(
            &mut writer,
            "INSERT INTO narrow(v) VALUES(9)",
            "tinyint",
            "129",
        );
    }
}
