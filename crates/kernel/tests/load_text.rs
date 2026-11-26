mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn local_stream_uses_client_bytes_and_rejects_interruption() {
    use std::io::{self, Read};
    struct Interrupted(bool);
    impl Read for Interrupted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::other("disconnected"));
            }
            self.0 = true;
            let bytes = b"3,partial\n";
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE local_t(id INT PRIMARY KEY, value TEXT)",
    );
    let statement = "LOAD DATA LOCAL INFILE '/does-not-exist/client.csv' INTO TABLE local_t FIELDS TERMINATED BY ',' ENCLOSED BY '\"' ESCAPED BY '\\\\'";
    assert_eq!(
        session.local_infile(statement).unwrap().as_deref(),
        Some("/does-not-exist/client.csv")
    );
    assert!(session.execute(statement, &[], false).is_err());
    sql(&mut session, "BEGIN");
    assert_eq!(
        session
            .execute_local(statement, Box::new(io::Cursor::new(b"1,one\n2,two\n")))
            .unwrap()
            .affected,
        2
    );
    sql(&mut session, "ROLLBACK");
    assert!(
        session
            .execute_local(statement, Box::new(Interrupted(false)))
            .is_err()
    );
    assert!(
        session
            .execute_local(statement, Box::new(io::Cursor::new(b"4,\"unfinished")))
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM local_t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert!(session.local_infile("LOAD DATA LOCAL INFILE {'filepath'='client.parq','format'='parquet'} INTO TABLE local_t").is_err());
}

#[test]
fn local_non_strict_field_count_and_server_strict_mode() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE count_t(a INT, b INT)");
    sql(&mut session, "SET sql_mode='STRICT_TRANS_TABLES'");
    let path = fixture.path.join("count.csv");
    std::fs::write(&path, "1\n2,3,4\n").unwrap();
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE count_t FIELDS TERMINATED BY ','",
        path.display()
    );
    assert!(session.execute(&statement, &[], false).is_err());
    let local = statement.replacen("DATA INFILE", "DATA LOCAL INFILE", 1);
    assert_eq!(
        session
            .execute_local(&local, Box::new(std::io::Cursor::new(b"1\n2,3,4\n")))
            .unwrap()
            .affected,
        2
    );
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM count_t ORDER BY a").rows,
        vec![
            vec![Cell::Int(1), Cell::Null],
            vec![Cell::Int(2), Cell::Int(3)]
        ]
    );
}

#[test]
fn local_variable_columns_follow_input_order_and_failed_load_preserves_session() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE variable_t(id INT PRIMARY KEY, value TEXT)",
    );
    let statement = "LOAD DATA LOCAL INFILE 'client.csv' INTO TABLE variable_t FIELDS TERMINATED BY ',' (@left,id,value,@right)";
    assert!(
        session
            .local_infile(
                "LOAD DATA LOCAL INFILE 'client.csv' INTO TABLE variable_t (@@invalid,id)"
            )
            .is_err()
    );
    sql(&mut session, "BEGIN");
    session
        .execute_local(
            statement,
            Box::new(std::io::Cursor::new(b"first,1,one,x\nlast,2,two,y\n")),
        )
        .unwrap();
    assert_eq!(
        sql(&mut session, "SELECT @left, @right").rows,
        vec![vec![Cell::Text("last".into()), Cell::Text("y".into())]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM variable_t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT @left").rows,
        vec![vec![Cell::Text("last".into())]]
    );
    assert!(
        session
            .execute_local(
                statement,
                Box::new(std::io::Cursor::new(b"changed,1,one,x\nchanged,1,two,y\n"))
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT @left").rows,
        vec![vec![Cell::Text("last".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM variable_t").rows,
        vec![vec![Cell::Int(0)]]
    );
}

fn load(path: &std::path::Path, table: &str) -> String {
    format!(
        "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n' PARALLEL 'true';",
        path.display()
    )
}

#[test]
fn ordinary_double_text_load_respects_mapping_and_transactions() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("doubles.csv");
    std::fs::write(
        &input,
        "a,1.3,1.3,1.3\nb,-2.5e1,2.5,2.5\nc,\\N,\\N,\\N\nd,\" +1.25e-2 \",1,1\n",
    )
    .unwrap();
    for (table, parallel, transaction) in [
        ("d_serial", false, false),
        ("d_parallel", true, false),
        ("d_tx_serial", false, true),
        ("d_tx_parallel", true, true),
    ] {
        sql(
            &mut session,
            &format!(
                "CREATE TABLE {table}(id INT DEFAULT 9, d DOUBLE, f FLOAT, n DECIMAL(9,2), label VARCHAR(20))"
            ),
        );
        let statement = format!(
            "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY ',' (label,d,f,n) PARALLEL '{parallel}'",
            input.display()
        );
        if transaction {
            sql(&mut session, "BEGIN");
        }
        assert_eq!(sql(&mut session, &statement).affected, 4);
        let rows = sql(
            &mut session,
            &format!("SELECT id,d,label FROM {table} ORDER BY label"),
        )
        .rows;
        assert_eq!(
            rows,
            vec![
                vec![Cell::Int(9), Cell::Float(1.3), Cell::Text("a".into())],
                vec![Cell::Int(9), Cell::Float(-25.0), Cell::Text("b".into())],
                vec![Cell::Int(9), Cell::Null, Cell::Text("c".into())],
                vec![Cell::Int(9), Cell::Float(0.0125), Cell::Text("d".into())],
            ]
        );
        if transaction {
            sql(&mut session, "ROLLBACK");
            assert_eq!(
                sql(&mut session, &format!("SELECT count(*) FROM {table}")).rows,
                vec![vec![Cell::Int(0)]]
            );
        }
    }
}

#[test]
fn ordinary_double_text_load_rejects_invalid_values_atomically() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("invalid-double.csv");
    sql(
        &mut session,
        "CREATE TABLE d_errors(id INT PRIMARY KEY, d DOUBLE NOT NULL)",
    );
    for parallel in [false, true] {
        let statement = format!(
            "LOAD DATA INFILE '{}' INTO TABLE d_errors FIELDS TERMINATED BY ',' PARALLEL '{parallel}'",
            input.display()
        );
        for invalid in [
            "1.2tail", "NaN", "Inf", "1e9999", "1e-9999", "0x1p0", "1_0", "\\N",
        ] {
            let mut data = String::new();
            for id in 1..=5000 {
                data.push_str(&format!("{id},1.3\n"));
            }
            data.push_str(&format!("5001,{invalid}\n"));
            std::fs::write(&input, data).unwrap();
            assert!(
                session.execute(&statement, &[], false).is_err(),
                "accepted {invalid}"
            );
            assert_eq!(
                sql(&mut session, "SELECT count(*) FROM d_errors").rows,
                vec![vec![Cell::Int(0)]]
            );
        }
        std::fs::write(&input, "1,1.3\n1,2.5\n").unwrap();
        assert!(session.execute(&statement, &[], false).is_err());
        assert_eq!(
            sql(&mut session, "SELECT count(*) FROM d_errors").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
}

#[test]
fn ordinary_double_text_load_preserves_authorization_and_other_types() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = engine.session();
    let input = fixture.path.join("double-auth.csv");
    std::fs::write(&input, "1.3,1.3,1.3,1.3\n").unwrap();
    sql(
        &mut session,
        "CREATE TABLE d_auth(d DOUBLE, f FLOAT, n DECIMAL(9,2), fixed DOUBLE(6,2))",
    );
    sql(&mut session, "CREATE ROLE d_loader");
    sql(
        &mut session,
        "CREATE USER d_user IDENTIFIED BY 'synthetic' DEFAULT ROLE d_loader",
    );
    let mut user = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "d_user", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE d_auth FIELDS TERMINATED BY ','",
        input.display()
    );
    assert!(user.execute(&statement, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM d_auth").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut session,
        "GRANT INSERT ON TABLE default.d_auth TO d_loader",
    );
    assert_eq!(sql(&mut user, &statement).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT d,f,n,fixed FROM d_auth").rows,
        vec![vec![
            Cell::Float(1.3),
            Cell::Float(1.3_f32 as f64),
            Cell::Decimal("1.30".into()),
            Cell::Float(1.3)
        ]]
    );
}

#[test]
fn ordinary_double_text_load_crosses_record_buffer_and_transaction_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("double-buffer.csv");
    sql(
        &mut session,
        "CREATE TABLE d_buffer(id INT PRIMARY KEY, label TEXT, d DOUBLE NOT NULL)",
    );
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE d_buffer FIELDS TERMINATED BY ',' PARALLEL 'true'",
        input.display()
    );
    let label = "x".repeat(8190);
    std::fs::write(&input, format!("1,{label},-2.5e1\n")).unwrap();
    sql(&mut session, "BEGIN");
    assert_eq!(sql(&mut session, &statement).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT d FROM d_buffer").rows,
        vec![vec![Cell::Float(-25.0)]]
    );
    std::fs::write(&input, "2,ok,2.0\n3,bad,3.0tail\n").unwrap();
    assert!(session.execute(&statement, &[], false).is_err());
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM d_buffer").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn nonstrict_text_load_handles_missing_and_extra_fields() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("nonstrict.csv");
    std::fs::write(&input, "a,\nb,5\nc,\\N,9,extra\nd,\"\",\n").unwrap();
    for (table, parallel, transaction) in [
        ("ns_serial", false, false),
        ("ns_parallel", true, false),
        ("ns_tx_serial", false, true),
        ("ns_tx_parallel", true, true),
    ] {
        sql(
            &mut session,
            &format!(
                "CREATE TABLE {table}(id INT DEFAULT 9, label VARCHAR(20), value INT, other INT)"
            ),
        );
        let statement = format!(
            "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY ',' (label,value,other) PARALLEL '{parallel}'",
            input.display()
        );
        assert_eq!(
            session.execute(&statement, &[], false).unwrap_err().code,
            1136
        );
        sql(&mut session, "SET SESSION sql_mode=''");
        if transaction {
            sql(&mut session, "BEGIN");
        }
        assert_eq!(sql(&mut session, &statement).affected, 4);
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id,label,value,other FROM {table} ORDER BY label")
            )
            .rows,
            vec![
                vec![
                    Cell::Int(9),
                    Cell::Text("a".into()),
                    if parallel { Cell::Int(0) } else { Cell::Null },
                    Cell::Null
                ],
                vec![
                    Cell::Int(9),
                    Cell::Text("b".into()),
                    Cell::Int(5),
                    Cell::Null
                ],
                vec![
                    Cell::Int(9),
                    Cell::Text("c".into()),
                    Cell::Null,
                    Cell::Int(9)
                ],
                vec![
                    Cell::Int(9),
                    Cell::Text("d".into()),
                    if parallel { Cell::Int(0) } else { Cell::Null },
                    if parallel { Cell::Int(0) } else { Cell::Null }
                ],
            ]
        );
        if transaction {
            sql(&mut session, "ROLLBACK");
        }
        sql(&mut session, "SET SESSION sql_mode='STRICT_TRANS_TABLES'");
    }
    std::fs::write(&input, "x,1,2,extra\n").unwrap();
    let strict_extra = format!(
        "LOAD DATA INFILE '{}' INTO TABLE ns_serial FIELDS TERMINATED BY ',' (label,value,other)",
        input.display()
    );
    assert_eq!(
        session.execute(&strict_extra, &[], false).unwrap_err().code,
        1136
    );
    sql(&mut session, "SET SESSION sql_mode=''");
    std::fs::write(&input, "x,1,2,\"unterminated\n").unwrap();
    assert!(session.execute(&strict_extra, &[], false).is_err());
}

#[test]
fn nonstrict_text_load_keeps_constraints_and_atomicity() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = engine.session();
    let input = fixture.path.join("nonstrict-errors.csv");
    sql(
        &mut session,
        "CREATE TABLE ns_required(id INT PRIMARY KEY, value INT NOT NULL)",
    );
    sql(
        &mut session,
        "SET SESSION sql_mode='ERROR_FOR_DIVISION_BY_ZERO'",
    );
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE ns_required FIELDS TERMINATED BY ',' PARALLEL 'true'",
        input.display()
    );
    std::fs::write(&input, "1\n").unwrap();
    assert!(session.execute(&statement, &[], false).is_err());
    let mut content = String::new();
    for id in 1..=1100 {
        content.push_str(&format!("{id},1,ignored\n"));
    }
    content.push_str("1101,bad,ignored\n");
    std::fs::write(&input, &content).unwrap();
    assert!(session.execute(&statement, &[], false).is_err());
    content = content.replace("1101,bad,ignored", "1,2,ignored");
    std::fs::write(&input, content).unwrap();
    assert!(session.execute(&statement, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM ns_required").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert!(
        session
            .execute("SET SESSION sql_mode='STRICT_ALL_TABLES'", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                &format!(
                    "LOAD DATA LOCAL INFILE '{}' INTO TABLE ns_required",
                    input.display()
                ),
                &[],
                false
            )
            .is_err()
    );
    assert!(
        session
            .execute(&format!("{statement} STRICT 'false'"), &[], false)
            .is_err()
    );
    sql(&mut session, "CREATE ROLE ns_loader");
    sql(
        &mut session,
        "CREATE USER ns_user IDENTIFIED BY 'synthetic' DEFAULT ROLE ns_loader",
    );
    let mut user = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "ns_user", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    sql(&mut user, "SET SESSION sql_mode=''");
    std::fs::write(&input, "1,2,extra\n").unwrap();
    assert!(user.execute(&statement, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM ns_required").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut session,
        "GRANT INSERT ON TABLE default.ns_required TO ns_loader",
    );
    assert_eq!(sql(&mut user, &statement).affected, 1);
}

#[test]
fn text_load_accepts_column_list_after_format_clauses() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("mapped.csv");
    std::fs::write(&input, "header,header\n alpha ,\n beta ,7\n").unwrap();
    for (table, parallel) in [("serial_mapping", false), ("parallel_mapping", true)] {
        sql(
            &mut session,
            &format!("CREATE TABLE {table}(id INT DEFAULT 9, value INT, label VARCHAR(20))"),
        );
        let statement = format!(
            "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY ',' LINES TERMINATED BY '\\n' IGNORE 1 LINES (label,value) PARALLEL '{parallel}'",
            input.display()
        );
        assert_eq!(sql(&mut session, &statement).affected, 2);
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id,value,label FROM {table} ORDER BY label")
            )
            .rows,
            vec![
                vec![
                    Cell::Int(9),
                    if parallel { Cell::Int(0) } else { Cell::Null },
                    Cell::Text(" alpha ".into())
                ],
                vec![Cell::Int(9), Cell::Int(7), Cell::Text(" beta ".into())]
            ]
        );
    }
    let prefix = format!(
        "LOAD DATA INFILE '{}' INTO TABLE serial_mapping",
        input.display()
    );
    for suffix in [
        "(id) FIELDS TERMINATED BY ',' (value)",
        "FIELDS TERMINATED BY ',' ()",
        "FIELDS TERMINATED BY ',' (value) SET value=NULLIF(value,'')",
        "FIELDS TERMINATED BY ',' (missing)",
        "FIELDS TERMINATED BY ',' (value,value)",
    ] {
        assert!(
            session
                .execute(&format!("{prefix} {suffix}"), &[], false)
                .is_err()
        );
    }
    let variable = session
        .execute(
            &format!("{prefix} FIELDS TERMINATED BY ',' (label,@value)"),
            &[],
            false,
        )
        .unwrap_err();
    assert!(
        variable
            .message
            .contains("variable columns are not implemented")
    );
    sql(
        &mut session,
        "CREATE TABLE mapped_required(id INT NOT NULL, value INT NOT NULL)",
    );
    std::fs::write(&input, "1,\n").unwrap();
    let required = format!(
        "LOAD DATA INFILE '{}' INTO TABLE mapped_required FIELDS TERMINATED BY ',' (id,value)",
        input.display()
    );
    assert!(session.execute(&required, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM mapped_required").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut session, "BEGIN");
    assert_eq!(
        sql(&mut session, &format!("{required} PARALLEL 'true'")).affected,
        1
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM mapped_required").rows,
        vec![vec![Cell::Int(0)]]
    );
    let mut content = String::new();
    for id in 0..1100 {
        content.push_str(&format!("{id},1\n"));
    }
    content.push_str("1100,invalid\n");
    std::fs::write(&input, content).unwrap();
    assert!(
        session
            .execute(&format!("{required} PARALLEL 'true'"), &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM mapped_required").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn text_load_tail_column_list_requires_insert_privilege() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE mapped_loader",
        "CREATE USER mapped_user IDENTIFIED BY 'synthetic' DEFAULT ROLE mapped_loader",
        "CREATE TABLE mapped_secure(id INT, value INT DEFAULT 7)",
    ] {
        sql(&mut admin, statement);
    }
    let mut user = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "mapped_user", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    let input = fixture.path.join("mapped-secure.csv");
    std::fs::write(&input, "3\n").unwrap();
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE mapped_secure FIELDS TERMINATED BY ',' (id)",
        input.display()
    );
    assert!(user.execute(&statement, &[], false).is_err());
    assert_eq!(
        sql(&mut admin, "SELECT count(*) FROM mapped_secure").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut admin,
        "GRANT INSERT ON TABLE default.mapped_secure TO mapped_loader",
    );
    assert_eq!(sql(&mut user, &statement).affected, 1);
    assert_eq!(
        sql(&mut admin, "SELECT id,value FROM mapped_secure").rows,
        vec![vec![Cell::Int(3), Cell::Int(7)]]
    );
}

#[test]
fn outfile_is_rejected_without_filesystem_side_effects() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE outfile_source(id INT)",
        "INSERT INTO outfile_source VALUES (1)",
        "CREATE TABLE outfile_denied(id INT)",
        "CREATE ROLE outfile_reader",
        "CREATE USER outfile_user IDENTIFIED BY 'synthetic' DEFAULT ROLE outfile_reader",
        "GRANT SELECT ON TABLE default.outfile_source TO outfile_reader",
        "CREATE ACCOUNT outfile_tenant ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    ] {
        sql(&mut admin, statement);
    }
    let mut reader = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "outfile_user", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    assert_eq!(
        sql(&mut reader, "SELECT id FROM outfile_source").rows.len(),
        1
    );
    let tenant = engine
        .internal_account_admin("outfile_tenant", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut tenant_admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut tenant_admin, "CREATE TABLE outfile_source(id INT)");
    sql(&mut tenant_admin, "INSERT INTO outfile_source VALUES (2)");

    let dir = fixture.path.join("out");
    std::fs::create_dir(&dir).unwrap();
    let existing = dir.join("existing.csv");
    std::fs::write(&existing, b"sentinel").unwrap();
    let fresh = dir.join("fresh.csv");
    let traversed = dir.join("..").join("traversed.csv");
    let mut paths = vec![fresh.clone(), existing.clone(), traversed];
    #[cfg(unix)]
    {
        let link = dir.join("link");
        std::os::unix::fs::symlink(&fixture.path, &link).unwrap();
        paths.push(link.join("linked.csv"));
        let file_link = dir.join("existing-link.csv");
        std::os::unix::fs::symlink(&existing, &file_link).unwrap();
        paths.push(file_link);
    }
    for session in [&mut admin, &mut reader, &mut tenant_admin] {
        for path in &paths {
            for prepare in [false, true] {
                let statement = format!(
                    "SELECT id FROM outfile_source INTO OUTFILE '{}'",
                    path.display()
                );
                assert!(session.execute(&statement, &[], prepare).is_err());
            }
        }
    }
    assert!(
        reader
            .execute("SELECT id FROM outfile_denied", &[], false)
            .is_err()
    );
    let denied = dir.join("denied.csv");
    assert!(
        reader
            .execute(
                &format!(
                    "SELECT id FROM outfile_denied INTO OUTFILE '{}'",
                    denied.display()
                ),
                &[],
                false,
            )
            .is_err()
    );
    assert!(!denied.exists());
    assert_eq!(std::fs::read(&existing).unwrap(), b"sentinel");
    assert!(!fresh.exists());
    assert!(!fixture.path.join("traversed.csv").exists());
    #[cfg(unix)]
    assert!(!fixture.path.join("linked.csv").exists());
}

#[test]
fn numeric_empty_fields_follow_requested_parallel_mode() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("numeric.csv");
    std::fs::write(
        &input,
        "1, ,\"\",  ,,,,\"  \",\n2,\\N,\\N,\\N,\\N,\\N,\\N,\"\",\\N\n",
    )
    .unwrap();
    for (table, parallel) in [("serial_numbers", false), ("parallel_numbers", true)] {
        sql(
            &mut session,
            &format!(
                "CREATE TABLE {table}(id INT PRIMARY KEY, b BOOL, i INT, u BIGINT UNSIGNED, f FLOAT, g DOUBLE, d DECIMAL(9,2), t VARCHAR(40), day DATE)"
            ),
        );
        let statement = format!(
            "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY ',' PARALLEL '{}'",
            input.display(),
            parallel
        );
        assert_eq!(sql(&mut session, &statement).affected, 2);
        let rows = sql(
            &mut session,
            &format!("SELECT b,i,u,f,g,d,t,day FROM {table} ORDER BY id"),
        )
        .rows;
        let expected_numeric = if parallel {
            vec![
                Cell::Int(0),
                Cell::Int(0),
                Cell::UInt(0),
                Cell::Float(0.0),
                Cell::Float(0.0),
                Cell::Decimal("0.00".into()),
            ]
        } else {
            vec![Cell::Null; 6]
        };
        assert_eq!(&rows[0][..6], expected_numeric);
        assert_eq!(&rows[0][6..], &[Cell::Text("  ".into()), Cell::Null]);
        assert_eq!(
            rows[1],
            vec![
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Text("".into()),
                Cell::Null
            ]
        );
    }
}

#[test]
fn numeric_load_preserves_constraints_transactions_and_late_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let input = fixture.path.join("numeric-constraints.csv");
    sql(
        &mut session,
        "CREATE TABLE required_numbers(id INT PRIMARY KEY, value INT NOT NULL)",
    );
    std::fs::write(&input, "1,\n").unwrap();
    let statement = |parallel| {
        format!(
            "LOAD DATA INFILE '{}' INTO TABLE required_numbers FIELDS TERMINATED BY ',' PARALLEL '{}'",
            input.display(),
            parallel
        )
    };
    assert!(session.execute(&statement(false), &[], false).is_err());
    sql(&mut session, "BEGIN");
    assert_eq!(sql(&mut session, &statement(true)).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT value FROM required_numbers").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM required_numbers").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert!(
        session
            .execute("INSERT INTO required_numbers VALUES (2, '')", &[], false)
            .is_err()
    );
    let mapped_null = format!(
        "LOAD DATA INFILE '{}' INTO TABLE required_numbers FIELDS TERMINATED BY ',' SET value=NULLIF(value,'')",
        input.display()
    );
    assert!(session.execute(&mapped_null, &[], false).is_err());
    std::fs::write(&input, "1\n").unwrap();
    assert_eq!(
        session
            .execute(&statement(true), &[], false)
            .unwrap_err()
            .code,
        1136
    );

    sql(
        &mut session,
        "CREATE TABLE late_numbers(id INT PRIMARY KEY, value INT)",
    );
    let mut content = String::new();
    for id in 1..=1_100 {
        content.push_str(&format!("{id},\n"));
    }
    content.push_str("1101,not-an-integer\n");
    std::fs::write(&input, content).unwrap();
    let late = format!(
        "LOAD DATA INFILE '{}' INTO TABLE late_numbers FIELDS TERMINATED BY ',' PARALLEL 'true'",
        input.display()
    );
    assert!(session.execute(&late, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM late_numbers").rows,
        vec![vec![Cell::Int(0)]]
    );

    sql(
        &mut session,
        "CREATE TABLE mapped_numbers(id INT DEFAULT 7, value INT, label VARCHAR(20))",
    );
    std::fs::write(&input, "  ,\n").unwrap();
    let mapped = format!(
        "LOAD DATA INFILE '{}' INTO TABLE mapped_numbers (label,value) FIELDS TERMINATED BY ',' PARALLEL 'true'",
        input.display()
    );
    assert_eq!(sql(&mut session, &mapped).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT id,value,label FROM mapped_numbers").rows,
        vec![vec![Cell::Int(7), Cell::Int(0), Cell::Text("  ".into())]]
    );
}

#[test]
fn csv_logical_records_skip_header_and_preserve_fields() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE csv_rows(id INT PRIMARY KEY, value TEXT, extra TEXT)",
    );
    let input = fixture.path.join("records.csv");
    std::fs::write(&input, "\"header\ncontinued\",ignored,ignored\n1,\"inside,comma\",\"double \"\"quote\"\"\"\r\n2,\"line\nnext\",\\N\n3,\"\",NULL\n4,\\\\N,\"NULL\"\n5,\"a \" quote\",\"\\N\"\r").unwrap();
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE csv_rows FIELDS TERMINATED BY ',' IGNORE 1 LINES",
        input.display()
    );
    assert_eq!(sql(&mut session, &statement).affected, 5);
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,value,extra FROM csv_rows ORDER BY id"
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Text("inside,comma".into()),
                Cell::Text("double \"quote\"".into())
            ],
            vec![Cell::Int(2), Cell::Text("line\nnext".into()), Cell::Null],
            vec![Cell::Int(3), Cell::Text("".into()), Cell::Null],
            vec![
                Cell::Int(4),
                Cell::Text("\\N".into()),
                Cell::Text("NULL".into())
            ],
            vec![Cell::Int(5), Cell::Text("a \" quote".into()), Cell::Null],
        ]
    );
}

#[test]
fn csv_late_unterminated_record_rolls_back_and_buffer_boundaries_work() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE csv_atomic(id INT PRIMARY KEY, value TEXT)",
    );
    let input = fixture.path.join("atomic.csv");
    // The doubled quote straddles BufReader's default 8192-byte boundary.
    let large = "x".repeat(8_188);
    let mut contents = format!("1,\"{large}\"\"quoted\ncontinued\"\n");
    for id in 2..=1_100 {
        contents.push_str(&format!("{id},ok\n"));
    }
    std::fs::write(&input, format!("{contents}1101,\"unfinished\n")).unwrap();
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE csv_atomic FIELDS TERMINATED BY ','",
        input.display()
    );
    assert!(session.execute(&statement, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM csv_atomic").rows,
        vec![vec![Cell::Int(0)]]
    );
    std::fs::write(&input, contents).unwrap();
    assert_eq!(sql(&mut session, &statement).affected, 1_100);
    assert_eq!(
        sql(&mut session, "SELECT value FROM csv_atomic WHERE id=1").rows,
        vec![vec![Cell::Text(format!("{large}\"quoted\ncontinued"))]]
    );
}

#[test]
fn csv_oversized_quoted_record_is_rejected_atomically() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE csv_limit(id INT PRIMARY KEY, value TEXT)",
    );
    let input = fixture.path.join("oversized.csv");
    let mut file = std::io::BufWriter::new(std::fs::File::create(&input).unwrap());
    use std::io::{Read, Write};
    write!(file, "1,ok\n2,\"").unwrap();
    std::io::copy(
        &mut std::io::repeat(b'x').take(16 * 1024 * 1024 + 1),
        &mut file,
    )
    .unwrap();
    writeln!(file, "\"").unwrap();
    drop(file);
    let statement = format!(
        "LOAD DATA INFILE '{}' INTO TABLE csv_limit FIELDS TERMINATED BY ','",
        input.display()
    );
    assert!(session.execute(&statement, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM csv_limit").rows,
        vec![vec![Cell::Int(0)]]
    );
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
