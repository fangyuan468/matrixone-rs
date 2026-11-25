mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn load(path: &std::path::Path, table: &str) -> String {
    format!(
        "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n' PARALLEL 'true';",
        path.display()
    )
}

#[test]
fn mo_text_load_batches_atomically_and_preserves_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE items(id BIGINT NOT NULL, amount DECIMAL(15,2) NOT NULL, day DATE NOT NULL, name VARCHAR(20), PRIMARY KEY(id))",
    );
    let input = fixture.path.join("items.tbl");
    let mut text = String::new();
    for id in 1..=1_025 {
        text.push_str(&format!("{id}|12.34|1998-12-01|name-{id}|\n"));
    }
    std::fs::write(&input, text).unwrap();
    let reply = sql(&mut session, &load(&input, "items"));
    assert_eq!(reply.affected, 1_025);
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*),sum(id),min(day),max(day) FROM items"
        )
        .rows,
        vec![vec![
            Cell::Int(1_025),
            Cell::Int(525_825),
            Cell::Date("1998-12-01".into()),
            Cell::Date("1998-12-01".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,amount,day,name FROM items WHERE id=1025"
        )
        .rows,
        vec![vec![
            Cell::Int(1_025),
            Cell::Decimal("12.34".into()),
            Cell::Date("1998-12-01".into()),
            Cell::Text("name-1025".into()),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE rejected(id INT PRIMARY KEY, day DATE NOT NULL)",
    );
    let invalid = fixture.path.join("rejected.tbl");
    std::fs::write(&invalid, "1|1998-12-01|\n2|not-a-date|\n").unwrap();
    assert!(
        session
            .execute(&load(&invalid, "rejected"), &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM rejected").rows,
        vec![vec![Cell::Int(0)]]
    );
    std::fs::write(&invalid, "7|1998-12-01|\n").unwrap();
    assert_eq!(sql(&mut session, &load(&invalid, "rejected")).affected, 1);
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_late_load_error_preserves_prior_writes_without_partial_rows() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, value INT)");
    let input = fixture.path.join("late-error.tbl");
    let mut text = String::new();
    for id in 1..=1024 {
        text.push_str(&format!("{id}|{id}|\n"));
    }
    text.push_str("1|999|\n");
    std::fs::write(&input, text).unwrap();
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(2000, 20)");
    assert_eq!(
        writer
            .execute(&load(&input, "t"), &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut writer, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(2000)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t").rows,
        Vec::<Vec<Cell>>::new()
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(2000)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_load_larger_than_materialization_limit_is_private_until_commit() {
    use std::io::Write;
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE large_tx(id INT PRIMARY KEY, payload VARCHAR(900))",
    );
    let input = fixture.path.join("large-tx.tbl");
    let mut file = std::io::BufWriter::new(std::fs::File::create(&input).unwrap());
    let payload = "x".repeat(800);
    for id in 1..=22_000 {
        writeln!(file, "{id}|{payload}|").unwrap();
    }
    drop(file);
    assert!(std::fs::metadata(&input).unwrap().len() > 16 * 1024 * 1024);
    sql(&mut writer, "BEGIN");
    assert_eq!(sql(&mut writer, &load(&input, "large_tx")).affected, 22_000);
    assert_eq!(
        sql(&mut writer, "SELECT count(*) FROM large_tx").rows,
        vec![vec![Cell::Int(22_000)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM large_tx").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM large_tx").rows,
        vec![vec![Cell::Int(22_000)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_staged_load_preserves_existing_snapshot() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut snapshot = fixture.session();
    let mut fresh = fixture.session();
    sql(&mut writer, "CREATE TABLE staged(id INT PRIMARY KEY)");
    let input = fixture.path.join("staged-snapshot.tbl");
    std::fs::write(&input, "1|\n2|\n").unwrap();
    sql(&mut snapshot, "BEGIN");
    assert_eq!(
        sql(&mut snapshot, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, &load(&input, "staged"));
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut snapshot, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut fresh, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut snapshot, "COMMIT");
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_staged_load_failure_and_rollback_preserve_other_writes() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(&mut writer, "CREATE TABLE previous(id INT PRIMARY KEY)");
    sql(
        &mut writer,
        "CREATE TABLE staged(id INT PRIMARY KEY, payload VARCHAR(900))",
    );
    let input = fixture.path.join("staged-error.tbl");
    let mut text = String::new();
    let payload = "x".repeat(800);
    for id in 1..=2000 {
        text.push_str(&format!("{id}|{payload}|\n"));
    }
    text.push_str("1|duplicate|\n");
    std::fs::write(&input, text).unwrap();
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO previous VALUES(1)");
    assert_eq!(
        writer
            .execute(&load(&input, "staged"), &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut writer, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT id FROM previous").rows,
        vec![vec![Cell::Int(1)]]
    );
    std::fs::write(&input, "9|retry|\n").unwrap();
    assert_eq!(sql(&mut writer, &load(&input, "staged")).affected, 1);
    assert_eq!(
        sql(&mut writer, "SELECT id FROM staged").rows,
        vec![vec![Cell::Int(9)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM previous").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_staged_load_then_writes_and_recreates_table() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE staged(id INT PRIMARY KEY, value INT)",
    );
    let input = fixture.path.join("staged-ddl.tbl");
    std::fs::write(&input, "1|10|\n2|20|\n").unwrap();
    sql(&mut writer, "BEGIN");
    sql(&mut writer, &load(&input, "staged"));
    sql(&mut writer, "UPDATE staged SET value=11 WHERE id=1");
    sql(&mut writer, "DELETE FROM staged WHERE id=2");
    sql(&mut writer, "INSERT INTO staged VALUES(3,30)");
    assert_eq!(
        sql(&mut writer, "SELECT id,value FROM staged ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(30)]
        ]
    );
    sql(&mut writer, "DROP TABLE staged");
    sql(
        &mut writer,
        "CREATE TABLE staged(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut writer, "INSERT INTO staged VALUES(4,40)");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT id,value FROM staged").rows,
        vec![vec![Cell::Int(4), Cell::Int(40)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn staged_load_invalidates_column_hints_before_later_writes() {
    for existing_layout in [false, true] {
        let mut fixture = Fixture::new();
        let mut writer = fixture.session();
        let mut reader = fixture.session();
        sql(
            &mut writer,
            "CREATE TABLE staged(id INT PRIMARY KEY, value INT)",
        );
        let input = fixture.path.join("staged-column-hints.tbl");
        let data: String = (1..=64).map(|id| format!("{id}|{id}|\n")).collect();
        std::fs::write(&input, data).unwrap();
        if existing_layout {
            sql(
                &mut writer,
                "CREATE TABLE seed(id INT PRIMARY KEY, value INT)",
            );
            sql(&mut writer, &load(&input, "seed"));
        }
        for commit in [false, true] {
            sql(&mut writer, "BEGIN");
            sql(&mut writer, "INSERT INTO staged VALUES(100,100)");
            sql(&mut writer, "DELETE FROM staged WHERE id=100");
            sql(&mut writer, &load(&input, "staged"));
            sql(&mut writer, "UPDATE staged SET value=1001 WHERE id=1");
            assert_eq!(
                sql(&mut writer, "SELECT sum(value) FROM staged").rows,
                vec![vec![Cell::Int(3080)]]
            );
            assert_eq!(
                sql(&mut reader, "SELECT count(*) FROM staged").rows,
                vec![vec![Cell::Int(0)]]
            );
            sql(&mut writer, if commit { "COMMIT" } else { "ROLLBACK" });
        }
        assert_eq!(
            sql(&mut reader, "SELECT sum(value) FROM staged").rows,
            vec![vec![Cell::Int(3080)]]
        );
        drop(writer);
        drop(reader);
        drop(fixture.engine.take());
        fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
        assert_eq!(
            sql(&mut fixture.session(), "SELECT sum(value) FROM staged").rows,
            vec![vec![Cell::Int(3080)]]
        );
    }
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_multiple_staged_tables_publish_together() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    for table in ["first", "second"] {
        sql(
            &mut writer,
            &format!("CREATE TABLE {table}(id INT PRIMARY KEY)"),
        );
    }
    let input = fixture.path.join("staged-two.tbl");
    std::fs::write(&input, "1|\n2|\n").unwrap();
    sql(&mut writer, "BEGIN");
    sql(&mut writer, &load(&input, "first"));
    sql(&mut writer, &load(&input, "second"));
    for table in ["first", "second"] {
        assert_eq!(
            sql(&mut writer, &format!("SELECT count(*) FROM {table}")).rows,
            vec![vec![Cell::Int(2)]]
        );
        assert_eq!(
            sql(&mut reader, &format!("SELECT count(*) FROM {table}")).rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    sql(&mut writer, "COMMIT");
    for table in ["first", "second"] {
        assert_eq!(
            sql(&mut reader, &format!("SELECT count(*) FROM {table}")).rows,
            vec![vec![Cell::Int(2)]]
        );
    }
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_staged_load_keeps_other_tables_pitr_preimage() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE protected(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut session, "INSERT INTO protected VALUES(1,10)");
    sql(
        &mut session,
        "CREATE PITR history FOR TABLE default protected RANGE 1 'h'",
    );
    sql(&mut session, "CREATE TABLE staged(id INT PRIMARY KEY)");
    let input = fixture.path.join("staged-history.tbl");
    std::fs::write(&input, "2|\n").unwrap();
    let cut = chrono::Utc::now()
        .format("%Y-%m-%d %H:%M:%S%.9f")
        .to_string();
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE protected SET value=11 WHERE id=1");
    sql(&mut session, &load(&input, "staged"));
    sql(&mut session, "COMMIT");
    sql(
        &mut session,
        &format!("RESTORE ACCOUNT sys DATABASE default TABLE protected FROM PITR history '{cut}'"),
    );
    assert_eq!(
        sql(&mut session, "SELECT value FROM protected WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM staged").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_generation_load_exceeds_old_write_set_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE large_load(id INT PRIMARY KEY, payload VARCHAR(900))",
    );
    let path = fixture.path.join("large-load.tbl");
    let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
    use std::io::Write;
    let payload = "x".repeat(800);
    for id in 0..22_000 {
        writeln!(file, "{id}|{payload}|").unwrap();
    }
    drop(file);
    assert!(std::fs::metadata(&path).unwrap().len() > 16 * 1024 * 1024);
    assert_eq!(
        sql(&mut session, &load(&path, "large_load")).affected,
        22_000
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM large_load").rows,
        vec![vec![Cell::Int(22_000)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_generation_load_requires_insert_privilege() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE loader",
        "CREATE USER load_user IDENTIFIED BY 'synthetic' DEFAULT ROLE loader",
        "CREATE TABLE allowed(id INT PRIMARY KEY)",
        "CREATE TABLE denied(id INT PRIMARY KEY)",
    ] {
        sql(&mut admin, statement);
    }
    let mut user = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "load_user", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    let input = fixture.path.join("privilege.tbl");
    std::fs::write(&input, "1|\n").unwrap();
    assert!(user.execute(&load(&input, "allowed"), &[], false).is_err());
    assert_eq!(
        sql(&mut admin, "SELECT count(*) FROM allowed").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut admin,
        "GRANT INSERT ON TABLE default.allowed TO loader",
    );
    assert_eq!(sql(&mut user, &load(&input, "allowed")).affected, 1);
    assert!(user.execute(&load(&input, "denied"), &[], false).is_err());
    assert_eq!(
        sql(&mut admin, "SELECT count(*) FROM denied").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_large_text_load_and_late_error_rolls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE items(id INT PRIMARY KEY, payload VARCHAR(800))",
    );
    let input = fixture.path.join("large.tbl");
    let payload = "x".repeat(700);
    let mut text = String::new();
    for id in 1..=2_000 {
        text.push_str(&format!("{id}|{payload}|\n"));
    }
    std::fs::write(&input, &text).unwrap();
    assert_eq!(sql(&mut session, &load(&input, "items")).affected, 2_000);
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM items").rows,
        vec![vec![Cell::Int(2_000)]]
    );
    sql(
        &mut session,
        "CREATE TABLE rejected(id INT PRIMARY KEY, payload VARCHAR(800))",
    );
    text.push_str("1|duplicate|\n");
    std::fs::write(&input, text).unwrap();
    let error = session
        .execute(&load(&input, "rejected"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM rejected").rows,
        vec![vec![Cell::Int(0)]]
    );
    std::fs::write(&input, "7|retry|\n").unwrap();
    assert_eq!(sql(&mut session, &load(&input, "rejected")).affected, 1);
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_generation_unordered_batches_reject_duplicate_below_prior_maximum() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE unordered(id INT PRIMARY KEY, day DATE)",
    );
    let input = fixture.path.join("unordered.tbl");
    let mut text = String::new();
    for id in (10_000..11_024).chain(0..1_024) {
        text.push_str(&format!("{id}|2020-01-01|\n"));
    }
    std::fs::write(&input, format!("{text}10500|2021-01-01|\n")).unwrap();
    assert_eq!(
        session
            .execute(&load(&input, "unordered"), &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM unordered").rows,
        vec![vec![Cell::Int(0)]]
    );

    text.push_str("20000|2021-01-01|\n");
    std::fs::write(&input, text).unwrap();
    assert_eq!(
        sql(&mut session, &load(&input, "unordered")).affected,
        2_049
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*) FROM unordered WHERE day < date '2021-01-01'"
        )
        .rows,
        vec![vec![Cell::Int(2_048)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn transaction_generation_limit_preserves_prior_writes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE staged(id INT PRIMARY KEY)");
    sql(&mut session, "CREATE TABLE prior(id INT PRIMARY KEY)");
    let input = fixture.path.join("generation-budget.tbl");
    std::fs::write(&input, "1|\n").unwrap();
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO prior VALUES(7)");
    for _ in 0..256 {
        sql(&mut session, &load(&input, "staged"));
        sql(&mut session, "DELETE FROM staged");
    }
    let error = session
        .execute(&load(&input, "staged"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(
        sql(&mut session, "SELECT id FROM prior").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT id FROM prior").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn startup_reclaim_preserves_sql_snapshots_and_clones() {
    let mut fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut old = fixture.session();
    sql(&mut writer, "CREATE DATABASE app");
    sql(&mut writer, "CREATE TABLE app.staged(id INT PRIMARY KEY)");
    let input = fixture.path.join("gc-snapshot.tbl");
    std::fs::write(&input, "1|\n2|\n").unwrap();
    sql(&mut writer, &load(&input, "app.staged"));
    sql(&mut writer, "CREATE SNAPSHOT saved FOR TABLE app staged");
    sql(&mut writer, "CREATE TABLE app.copied CLONE app.staged");
    sql(&mut old, "BEGIN");
    assert_eq!(
        sql(&mut old, "SELECT id FROM app.staged ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut writer, "DELETE FROM app.staged");
    std::fs::write(&input, "3|\n").unwrap();
    sql(&mut writer, &load(&input, "app.staged"));
    assert_eq!(
        sql(&mut old, "SELECT id FROM app.staged ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut old, "COMMIT");
    drop(old);
    drop(writer);
    drop(fixture.engine.take());
    fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM app.staged").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM app.copied ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM app.staged {snapshot='saved'} ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_indexed_text_load_keeps_unique_index_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE indexed(id INT PRIMARY KEY, value INT, UNIQUE KEY unique_value(value))",
    );
    let input = fixture.path.join("indexed.tbl");
    std::fs::write(&input, "1|7|\n2|7|\n").unwrap();
    assert_eq!(
        session
            .execute(&load(&input, "indexed"), &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM indexed").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_generation_composite_and_hidden_keys_survive_writes_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE composite(a INT, b INT, amount DECIMAL(15,2), PRIMARY KEY(a,b))",
    );
    sql(
        &mut session,
        "CREATE TABLE hidden(a INT, amount DECIMAL(15,2))",
    );
    let composite = fixture.path.join("composite.tbl");
    let hidden = fixture.path.join("hidden.tbl");
    let mut c = String::new();
    let mut h = String::new();
    for id in 0..2_050 {
        c.push_str(&format!("{}|{}|12.34|\n", id / 10, id % 10));
        h.push_str(&format!("{id}|12.34|\n"));
    }
    std::fs::write(&composite, c).unwrap();
    std::fs::write(&hidden, h).unwrap();
    assert_eq!(
        sql(&mut session, &load(&composite, "composite")).affected,
        2_050
    );
    assert_eq!(sql(&mut session, &load(&hidden, "hidden")).affected, 2_050);
    sql(
        &mut session,
        "UPDATE composite SET amount=44.20 WHERE a=100 AND b=1",
    );
    sql(&mut session, "DELETE FROM composite WHERE a=101 AND b=1");
    sql(&mut session, "UPDATE hidden SET amount=33.20 WHERE a=1001");
    sql(&mut session, "DELETE FROM hidden WHERE a=1011");
    drop(session);
    drop(fixture.engine.take());
    fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT amount FROM composite WHERE a=100 AND b=1"
        )
        .rows,
        vec![vec![Cell::Decimal("44.20".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM composite").rows,
        vec![vec![Cell::Int(2_049)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT amount FROM hidden WHERE a=1001").rows,
        vec![vec![Cell::Decimal("33.20".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM hidden").rows,
        vec![vec![Cell::Int(2_049)]]
    );
    // A subsequent LOAD of a nonempty table follows the ordinary write path.
    std::fs::write(&hidden, "9000|9.99|\n").unwrap();
    assert_eq!(sql(&mut session, &load(&hidden, "hidden")).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM hidden").rows,
        vec![vec![Cell::Int(2_050)]]
    );
}

#[cfg(all(feature = "rocks-sql", unix))]
#[test]
fn rocks_loading_session_does_not_publish_before_commit() {
    use std::io::Write;

    let fixture = Fixture::new();
    let mut observer = fixture.session();
    sql(
        &mut observer,
        "CREATE TABLE items(id INT PRIMARY KEY, payload VARCHAR(800))",
    );
    let fifo = fixture.path.join("input.fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let engine = fixture.engine.as_ref().unwrap().clone();
    let statement = load(&fifo, "items");
    let worker = std::thread::spawn(move || engine.session().execute(&statement, &[], false));
    let mut input = std::io::BufWriter::new(std::fs::File::create(&fifo).unwrap());
    let payload = "x".repeat(700);
    for id in 1..=8_192 {
        writeln!(input, "{id}|{payload}|").unwrap();
    }
    input.flush().unwrap();
    assert_eq!(
        sql(&mut observer, "SELECT count(*) FROM items").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(input);
    assert_eq!(worker.join().unwrap().unwrap().affected, 8_192);
    assert_eq!(
        sql(&mut observer, "SELECT count(*) FROM items").rows,
        vec![vec![Cell::Int(8_192)]]
    );
}
