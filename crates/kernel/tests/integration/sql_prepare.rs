use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn prepare_from_session_text_is_a_snapshot_and_failed_replacements_preserve_it() {
    let fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "CREATE DATABASE source_db");
    sql(&mut a, "CREATE DATABASE other_db");
    sql(&mut a, "USE source_db");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut a, "INSERT INTO t VALUES(1)");
    sql(&mut a, "SET @Src='SELECT id FROM t WHERE id=?'");
    sql(&mut a, "PREPARE s FROM @src;");
    sql(&mut a, "SET @src='SELECT 999', @id=1");
    sql(&mut a, "USE other_db");
    assert_eq!(
        sql(&mut a, "EXECUTE s USING @id").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(b.execute("PREPARE s FROM @src", &[], false).is_err());
    assert!(b.execute("EXECUTE s USING @id", &[], false).is_err());

    for assignment in [
        "SET @src=NULL",
        "SET @src=123",
        "SET @src=''",
        "SET @src='SELECT * FROM missing_table'",
    ] {
        sql(&mut a, assignment);
        assert!(
            a.execute("PREPARE s FROM @src", &[], false).is_err(),
            "{assignment}"
        );
        assert_eq!(
            sql(&mut a, "EXECUTE s USING @id").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    sql(&mut a, "SET @src='SELECT 2'");
    for statement in [
        "PREPARE s FROM @missing",
        "PREPARE s FROM @@sql_mode",
        "PREPARE s FROM @src + 1",
        "PREPARE s FROM @src; SELECT 3",
    ] {
        assert!(a.execute(statement, &[], false).is_err(), "{statement}");
        assert_eq!(
            sql(&mut a, "EXECUTE s USING @id").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    sql(&mut a, "PREPARE s FROM @src");
    assert_eq!(sql(&mut a, "EXECUTE s").rows, vec![vec![Cell::Int(2)]]);
}

#[test]
fn prepare_variable_respects_source_and_variable_limits() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    // Embedded NUL receives the same inner SQL treatment as a literal source.
    sql(&mut session, "SET @src='SELECT 1\0garbage'");
    let variable = session.execute("PREPARE v FROM @src", &[], false);
    let literal = session.execute("PREPARE l FROM 'SELECT 1\0garbage'", &[], false);
    assert_eq!(variable.is_ok(), literal.is_ok());
    assert!(variable.is_err());
    let too_large = format!("SET @src='{}'", "x".repeat(65536));
    assert!(session.execute(&too_large, &[], false).is_err());
}

#[test]
fn prepare_variable_uses_existing_authorization_path() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT PRIMARY KEY)",
        "INSERT INTO d.t VALUES(1)",
        "CREATE ROLE reader",
        "CREATE USER reader_user IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "reader_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "SET @src='SELECT id FROM d.t'");
    assert!(user.execute("PREPARE s FROM @src", &[], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO reader");
    sql(&mut user, "PREPARE s FROM @src");
    assert_eq!(sql(&mut user, "EXECUTE s").rows, vec![vec![Cell::Int(1)]]);
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM reader");
    assert!(user.execute("EXECUTE s", &[], false).is_err());
}

#[test]
fn sql_prepared_statements_bind_parameters_and_prepare_database() {
    let fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "CREATE DATABASE db1");
    sql(&mut a, "CREATE DATABASE db2");
    sql(&mut a, "USE db1");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, note TEXT)");
    sql(&mut a, "INSERT INTO t VALUES(1,'first')");
    sql(
        &mut a,
        "PREPARE findrow FROM SELECT note FROM t WHERE id = ?",
    );
    sql(&mut a, "PREPARE addrow FROM 'INSERT INTO t VALUES(?, ?)'");
    sql(&mut a, "USE db2");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, note TEXT)");
    sql(&mut a, "INSERT INTO t VALUES(1,'second')");
    sql(&mut a, "SET @id = 1");
    assert_eq!(
        sql(&mut a, "EXECUTE findrow USING @id").rows,
        vec![vec![Cell::Text("first".into())]]
    );
    assert_eq!(
        sql(&mut a, "SELECT note FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("second".into())]]
    );
    // Parameters are data, never interpolated as SQL; multi-assignment is useful
    // in the upstream PREPARE case and remains local to this session.
    sql(&mut a, "SET @id=2, @note=\"x'); DROP TABLE t; --\"");
    sql(&mut a, "BEGIN");
    sql(&mut a, "EXECUTE addrow USING @id, @note");
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "EXECUTE addrow USING @id, @note");
    assert_eq!(
        sql(&mut a, "EXECUTE findrow USING @id").rows,
        vec![vec![Cell::Text("x'); DROP TABLE t; --".into())]]
    );
    assert!(
        a.execute("EXECUTE addrow USING @id, @note", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut a, "SELECT note FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("second".into())]]
    );
    assert!(
        a.execute("SET @id=3, @note=unknown_column", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut a, "EXECUTE findrow USING @id").rows,
        vec![vec![Cell::Text("x'); DROP TABLE t; --".into())]]
    );
    assert!(a.execute("EXECUTE addrow USING @id", &[], false).is_err());
    assert!(b.execute("EXECUTE findrow USING @id", &[], false).is_err());
    sql(&mut a, "DEALLOCATE PREPARE findrow");
    assert!(a.execute("EXECUTE findrow USING @id", &[], false).is_err());
}

#[test]
fn sql_prepare_failure_rebinding_and_resource_limits() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert!(
        session
            .execute("PREPARE2 bad FROM SELECT 1", &[], false)
            .is_err()
    );
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    sql(&mut session, "PREPARE s FROM 'SELECT id FROM t WHERE id=?'");
    assert!(
        session
            .execute("PREPARE s FROM 'SELECT * FROM missing_table'", &[], false)
            .is_err()
    );
    sql(&mut session, "SET @v=1");
    assert_eq!(
        sql(&mut session, "EXECUTE s USING @v").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        session
            .execute("PREPARE s FROM 'USE default'", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("PREPARE s FROM 'DROP DATABASE default'", &[], false)
            .is_err()
    );
    for i in 0..31 {
        sql(
            &mut session,
            &format!("PREPARE p{i} FROM 'SELECT id FROM t'"),
        );
    }
    assert!(
        session
            .execute("PREPARE overflow FROM 'SELECT id FROM t'", &[], false)
            .is_err()
    );
    sql(&mut session, "DEALLOCATE PREPARE p0");
    sql(&mut session, "PREPARE overflow FROM 'SELECT id FROM t'");
}

#[test]
fn direct_prepare_keeps_multiline_and_quoted_source() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, note TEXT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,'it''s here')");
    sql(
        &mut session,
        "PREPARE `语句` FROM\n SELECT id FROM t WHERE note = 'it''s here'",
    );
    assert_eq!(
        sql(&mut session, "EXECUTE `语句`").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn prepared_limit_offset_bind_at_execute_with_checked_text_conversion() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, score INT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,40),(2,30),(3,20),(4,10)",
    );
    sql(
        &mut session,
        "PREPARE page FROM 'SELECT id FROM t ORDER BY score DESC LIMIT ? OFFSET ?'",
    );
    sql(&mut session, "SET @count='2', @offset=1");
    assert_eq!(
        sql(&mut session, "EXECUTE page USING @count,@offset").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut session, "SET @count=1, @offset=3");
    assert_eq!(
        sql(&mut session, "EXECUTE page USING @count,@offset").rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t ORDER BY id LIMIT '2' OFFSET '1'"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );

    let prepared = session
        .execute("SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 2);
    assert!(prepared.rows.is_empty());
    assert_eq!(
        session
            .execute(
                "SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?",
                &[Cell::UInt(2), Cell::Text("1".into())],
                false,
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );

    for (statement, clause) in [
        ("PREPARE bad FROM 'SELECT id FROM t LIMIT NULL'", "LIMIT"),
        (
            "PREPARE bad FROM 'SELECT id FROM t LIMIT 1 OFFSET NULL'",
            "OFFSET",
        ),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(
            error.message,
            format!("SQL syntax error: {clause} cannot be NULL")
        );
    }
    let error = session
        .execute(
            "PREPARE bad FROM 'CREATE TABLE bad(id INT DEFAULT ?)'",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(
        error.message,
        "parameters in CREATE TABLE are not implemented"
    );
    for (count, offset, clause) in [
        ("NULL", "0", "LIMIT"),
        ("1", "NULL", "OFFSET"),
        ("-1", "0", "LIMIT"),
        ("1", "-1", "OFFSET"),
        ("1.5", "0", "LIMIT"),
    ] {
        sql(
            &mut session,
            &format!("SET @count={count}, @offset={offset}"),
        );
        let error = session
            .execute("EXECUTE page USING @count,@offset", &[], false)
            .unwrap_err();
        assert!(
            error.message == format!("SQL syntax error: {clause} cannot be NULL")
                || error.message
                    == format!("SQL syntax error: {clause} must be a non-negative integer")
        );
    }
    sql(&mut session, "SET @count='not-a-count', @offset=0");
    assert!(
        session
            .execute("EXECUTE page USING @count,@offset", &[], false)
            .is_err()
    );
    sql(&mut session, "SET @count=1, @offset=0");
    assert_eq!(
        sql(&mut session, "EXECUTE page USING @count,@offset").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn prepared_limit_offset_reuse_query_and_write_paths() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, score INT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,50),(2,40),(3,30),(4,20),(5,10)",
    );
    sql(&mut session, "CREATE TABLE u(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO u VALUES(1),(2),(3),(4),(5)");

    sql(
        &mut session,
        "PREPARE join_page FROM 'SELECT t.id FROM t JOIN u ON u.id=t.id ORDER BY t.id LIMIT ? OFFSET ?'",
    );
    sql(&mut session, "SET @count=2, @offset=1");
    assert_eq!(
        sql(&mut session, "EXECUTE join_page USING @count,@offset").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );

    sql(
        &mut session,
        "PREPARE derived_page FROM 'SELECT id FROM (SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?) d ORDER BY id DESC LIMIT ?'",
    );
    sql(&mut session, "SET @inner=4, @offset=1, @outer=2");
    assert_eq!(
        sql(
            &mut session,
            "EXECUTE derived_page USING @inner,@offset,@outer"
        )
        .rows,
        vec![vec![Cell::Int(5)], vec![Cell::Int(4)]]
    );

    sql(
        &mut session,
        "PREPARE union_page FROM 'SELECT id FROM t UNION ALL SELECT id+10 FROM t ORDER BY id LIMIT ? OFFSET ?'",
    );
    sql(&mut session, "SET @count=3, @offset=2");
    assert_eq!(
        sql(&mut session, "EXECUTE union_page USING @count,@offset").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)], vec![Cell::Int(5)]]
    );

    sql(
        &mut session,
        "PREPARE ctas_page FROM 'CREATE TABLE made AS SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?'",
    );
    sql(&mut session, "SET @count=2, @offset=1");
    sql(&mut session, "EXECUTE ctas_page USING @count,@offset");
    assert_eq!(
        sql(&mut session, "SELECT id FROM made ORDER BY id").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );

    sql(&mut session, "CREATE TABLE copied(id INT PRIMARY KEY)");
    sql(
        &mut session,
        "PREPARE insert_page FROM 'INSERT INTO copied SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?'",
    );
    sql(&mut session, "SET @count=2, @offset=2");
    sql(&mut session, "EXECUTE insert_page USING @count,@offset");
    assert_eq!(
        sql(&mut session, "SELECT id FROM copied ORDER BY id").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );

    sql(
        &mut session,
        "PREPARE update_page FROM 'UPDATE t SET score=? ORDER BY id DESC LIMIT ?'",
    );
    sql(&mut session, "SET @score=99, @count='1'");
    assert_eq!(
        sql(&mut session, "EXECUTE update_page USING @score,@count").affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT score FROM t WHERE id=5").rows,
        vec![vec![Cell::Int(99)]]
    );
}

#[test]
fn account_prepare_binds_values_without_executing_or_reparsing_them() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = fixture.session();
    let statement = "CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 3);
    assert!(
        engine
            .internal_account_admin("bound", "admin")
            .unwrap()
            .is_none()
    );
    let values = |name: Cell| {
        vec![
            name,
            Cell::Text("admin".into()),
            Cell::Text("secret".into()),
        ]
    };
    for params in [
        vec![Cell::Text("bound".into())],
        values(Cell::Null),
        values(Cell::Text("bad'); DROP ACCOUNT bound; --".into())),
        vec![
            Cell::Text("bound".into()),
            Cell::Text("admin".into()),
            Cell::Text("".into()),
        ],
        vec![
            Cell::Text("bound".into()),
            Cell::Text("admin".into()),
            Cell::Text("secret".into()),
            Cell::Text("extra".into()),
        ],
    ] {
        assert!(session.execute(statement, &params, false).is_err());
        assert!(
            engine
                .internal_account_admin("bound", "admin")
                .unwrap()
                .is_none()
        );
    }
    session
        .execute(statement, &values(Cell::Text("bound".into())), false)
        .unwrap();
    let tenant = engine
        .internal_account_admin("bound", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    assert!(
        session
            .execute(statement, &values(Cell::Text("bound".into())), false)
            .is_err()
    );
    let mut other = engine.session_for_tenant(tenant).unwrap();
    assert!(other.execute(statement, &[], true).is_err());
    assert!(
        other
            .execute(statement, &values(Cell::Text("illicit".into())), false)
            .is_err()
    );
    assert!(
        other
            .execute(
                "PREPARE s FROM 'CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?'",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        engine
            .internal_account_admin("illicit", "admin")
            .unwrap()
            .is_none()
    );

    sql(
        &mut session,
        "PREPARE s FROM \"CREATE ACCOUNT ? ADMIN_NAME 'admin' IDENTIFIED BY ?\"",
    );
    sql(&mut session, "SET @name='second', @password='secret?'");
    assert!(
        session
            .execute("EXECUTE s USING @name", &[], false)
            .is_err()
    );
    sql(&mut session, "EXECUTE s USING @name, @password");
    assert!(
        engine
            .internal_account_admin("second", "admin")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        session
            .execute(
                "CREATE ACCOUNT quoted ADMIN_NAME '?' IDENTIFIED BY 'secret?'",
                &[],
                true
            )
            .unwrap()
            .parameters,
        0
    );
}

#[test]
fn leading_comments_preserve_account_ddl_dispatch_and_binding() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = fixture.session();
    sql(
        &mut session,
        "/* cloud_nonuser */ CREATE ACCOUNT `literal_account` ADMIN_NAME 'u_ucinteg' IDENTIFIED BY 'synthetic'",
    );
    assert!(
        engine
            .internal_account_admin("literal_account", "u_ucinteg")
            .unwrap()
            .is_some()
    );

    let binary = "/* cloud_nonuser */ CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?";
    assert_eq!(session.execute(binary, &[], true).unwrap().parameters, 3);
    let values = vec![
        Cell::Text("binary_account".into()),
        Cell::Text("binary_admin".into()),
        Cell::Text("synthetic".into()),
    ];
    session.execute(binary, &values, false).unwrap();
    assert!(
        engine
            .internal_account_admin("binary_account", "binary_admin")
            .unwrap()
            .is_some()
    );

    sql(
        &mut session,
        "PREPARE account_ddl FROM '/* cloud_nonuser */ CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?'",
    );
    sql(
        &mut session,
        "SET @account='sql_account',@admin='sql_admin',@password='synthetic'",
    );
    sql(
        &mut session,
        "EXECUTE account_ddl USING @account,@admin,@password",
    );
    assert!(
        engine
            .internal_account_admin("sql_account", "sql_admin")
            .unwrap()
            .is_some()
    );

    let mut tenant = engine.session_for_tenant(1).unwrap();
    assert!(
        tenant
            .execute(
                "/* cloud_nonuser */ CREATE ACCOUNT denied ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        engine
            .internal_account_admin("denied", "admin")
            .unwrap()
            .is_none()
    );
    assert!(
        session
            .execute(
                "CREATE /* hidden */ ACCOUNT hidden ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
                &[],
                false
            )
            .is_err()
    );
}

#[test]
fn set_user_variable_scalar_subquery_uses_session_view() {
    let fixture = Fixture::new_with_isolation(mors_kernel::engine::TransactionIsolation::Snapshot);
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, note VARCHAR(20))",
        "INSERT INTO t VALUES(1,'red'),(2,'blue')",
        "SET @id=1, @v=CONCAT('color:', (SELECT note FROM t WHERE id=@id))",
        "SET @empty=(SELECT note FROM t WHERE id=-1)",
        "SET @literal=(SELECT 'it''s literal' FROM dual)",
    ] {
        sql(&mut writer, statement);
    }
    assert_eq!(
        sql(&mut writer, "SELECT @literal").rows,
        vec![vec![Cell::Text("it's literal".into())]]
    );
    let color = vec![vec![Cell::Text("color:red".into()), Cell::Null]];
    assert_eq!(sql(&mut writer, "SELECT @v, @empty").rows, color);
    assert_eq!(
        writer
            .execute("SET @v=(SELECT note FROM t)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(sql(&mut writer, "SELECT @v, @empty").rows, color);

    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE t SET note='green' WHERE id=1");
    assert!(sql(&mut writer, "SET @v=(SELECT note FROM t WHERE id=1)").in_transaction);
    sql(&mut reader, "SET @v=(SELECT note FROM t WHERE id=1)");
    assert_eq!(
        sql(&mut writer, "SELECT @v").rows,
        vec![vec![Cell::Text("green".into())]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT @v").rows,
        vec![vec![Cell::Text("red".into())]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT note FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("red".into())]]
    );
}

#[test]
fn set_user_variable_scalar_subquery_rechecks_read_privilege() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT PRIMARY KEY, note VARCHAR(20))",
        "INSERT INTO d.t VALUES(1,'allowed')",
        "CREATE ROLE reader",
        "CREATE USER reader_user IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "reader_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET @v='before'");
    let lookup = "SET @v=(SELECT note FROM d.t WHERE id=1)";
    let denied = reader.execute(lookup, &[], false).unwrap_err();
    assert_eq!((denied.code, denied.state), (20101, "HY000"));
    assert_eq!(
        denied.message,
        "internal error: do not have privilege to execute the statement"
    );
    assert_eq!(
        sql(&mut reader, "SELECT @v").rows,
        vec![vec![Cell::Text("before".into())]]
    );

    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO reader");
    sql(&mut reader, lookup);
    assert_eq!(
        sql(&mut reader, "SELECT @v").rows,
        vec![vec![Cell::Text("allowed".into())]]
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM reader");
    let revoked = reader.execute(lookup, &[], false).unwrap_err();
    assert_eq!(revoked.code, denied.code);
    assert_eq!(
        sql(&mut reader, "SELECT @v").rows,
        vec![vec![Cell::Text("allowed".into())]]
    );
}

#[test]
fn set_system_variable_scalar_subqueries_use_existing_conversion() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "SET SESSION wait_timeout=(SELECT 80 FROM dual)",
    );
    sql(&mut session, "SET SESSION interactive_timeout=(SELECT 90)");
    sql(
        &mut session,
        "SET SESSION sql_mode=(SELECT 'STRICT_TRANS_TABLES')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT @@session.wait_timeout, @@session.interactive_timeout, @@session.sql_mode"
        )
        .rows,
        vec![vec![
            Cell::Int(80),
            Cell::Int(90),
            Cell::Text("STRICT_TRANS_TABLES".into())
        ]]
    );
    assert!(
        session
            .execute("SET SESSION wait_timeout=(SELECT 0)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT @@session.wait_timeout").rows,
        vec![vec![Cell::Int(80)]]
    );
}

#[test]
fn set_user_variable_subquery_shares_nested_read_guards() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES (1)");
    sql(&mut session, "SET @v='previous'");
    let query = "(SELECT id FROM t FOR UPDATE)";
    let select = session
        .execute(&format!("SELECT {query}"), &[], false)
        .unwrap_err();
    let assignment = session
        .execute(&format!("SET @v={query}"), &[], false)
        .unwrap_err();
    assert_eq!(
        (assignment.code, assignment.state, assignment.message),
        (select.code, select.state, select.message)
    );
    assert_eq!(
        sql(&mut session, "SELECT @v").rows,
        vec![vec![Cell::Text("previous".into())]]
    );
}

#[test]
fn decimal_subquery_assignment_preserves_scale_and_empty_result() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "SET @x=7");
    sql(&mut s, "SET @x=(SELECT 1.2 WHERE 1=0)");
    assert_eq!(sql(&mut s, "SELECT @x").rows, vec![vec![Cell::Null]]);
    assert_eq!(sql(&mut s, "SELECT 42").rows, vec![vec![Cell::Int(42)]]);
}

#[test]
fn decimal_subquery_precision_boundary() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE amounts(id INT PRIMARY KEY, v DECIMAL(5,2))",
    );
    sql(&mut s, "INSERT INTO amounts VALUES(1,1.20),(2,2.40)");
    for (expr, want) in [
        ("1.0", "1.0"),
        ("-1.2", "-1.2"),
        ("0.0", "0.0"),
        ("1.20", "1.20"),
        ("1.2+1.1", "2.3"),
        ("CAST(1.2 AS DECIMAL(5,2))", "1.20"),
        ("1.2 FROM amounts LIMIT 1", "1.2"),
        ("v FROM amounts WHERE id=1", "1.20"),
        ("99999999999999999.9", "99999999999999999.9"),
        ("999999999999999999.9", "999999999999999999.9"),
        (
            "9999999999999999999999999999999999999.9",
            "9999999999999999999999999999999999999.9",
        ),
        ("0.0000000000000000001", "0.0000000000000000001"),
        ("18446744073709551616", "18446744073709551616"),
        ("7", "7"),
        ("'text'", "text"),
        ("TRUE", "true"),
    ] {
        sql(&mut s, &format!("SET @x=(SELECT {expr})"));
        assert_eq!(
            sql(&mut s, "SELECT @x").rows,
            vec![vec![Cell::Text(want.into())]],
            "{expr}"
        );
    }
    for expr in ["NULL", "1.2 FROM amounts WHERE id=9", "1.2+NULL"] {
        sql(&mut s, &format!("SET @x=7, @x=(SELECT {expr})"));
        assert_eq!(sql(&mut s, "SELECT @x").rows, vec![vec![Cell::Null]]);
    }
    for (expr, want) in [("1e2", 100.0), ("-1e2", -100.0), ("1/2", 0.5)] {
        sql(&mut s, &format!("SET @x=(SELECT {expr})"));
        assert_eq!(
            sql(&mut s, &format!("SELECT (SELECT {expr})")).rows,
            vec![vec![Cell::Float(want)]]
        );
    }
    sql(&mut s, "SET @id=2, @x=(SELECT v FROM amounts WHERE id=@id)");
    for (stmt, code) in [
        ("SET @x=(SELECT 1.2 FROM amounts)", 20101),
        ("SET @x=(SELECT missing FROM amounts)", 20301),
        ("SET @x=(SELECT 1.2,1.3)", 1241),
        (
            "SET @x=(SELECT 999999999999999999999999999999999999999)",
            1264,
        ),
        ("UPDATE amounts SET v=3.40 WHERE v IN (SELECT 'text')", 1235),
    ] {
        assert_eq!(
            s.execute(stmt, &[], false).unwrap_err().code,
            code,
            "{stmt}"
        );
        assert_eq!(
            sql(&mut s, "SELECT @x").rows,
            vec![vec![Cell::Text("2.40".into())]]
        );
    }
    sql(
        &mut s,
        "SET @x=(SELECT 99999999999999999999999999999999999999.9)",
    );
    assert_eq!(
        sql(&mut s, "SELECT @x").rows,
        vec![vec![Cell::Text(format!("1{}", "0".repeat(38)))]]
    );
    assert_eq!(sql(&mut s, "SELECT 42").rows, vec![vec![Cell::Int(42)]]);
}

#[test]
fn decimal_subquery_probes() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE amounts(id INT PRIMARY KEY, v DECIMAL(5,2))",
    );
    sql(&mut s, "INSERT INTO amounts VALUES(1,1.20),(2,2.40)");
    for (expr, want) in [
        ("1.2 IN (SELECT 1.20)", "true"),
        ("1.2 = ANY (SELECT v FROM amounts)", "true"),
        ("1.2 <= ALL (SELECT 1.20)", "true"),
        ("1.2 IN (SELECT 1.2e0)", "true"),
        ("9007199254740992.1 IN (SELECT 9007199254740992.2)", "false"),
    ] {
        sql(&mut s, &format!("SET @x={expr}"));
        assert_eq!(
            sql(&mut s, "SELECT @x").rows,
            vec![vec![Cell::Text(want.into())]],
            "{expr}"
        );
    }
    sql(&mut s, "SET @x=(SELECT 1.20), @y=CONCAT('x',@x)");
    assert_eq!(
        sql(&mut s, "SELECT @y").rows,
        vec![vec![Cell::Text("x1.20".into())]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE amounts SET v=3.40 WHERE v IN (SELECT 1.20)");
    for want in ["3.40", "1.20"] {
        sql(&mut s, "SET @x=(SELECT v FROM amounts WHERE id=1)");
        assert_eq!(
            sql(&mut s, "SELECT @x").rows,
            vec![vec![Cell::Text(want.into())]]
        );
        if want == "3.40" {
            sql(&mut s, "ROLLBACK");
        }
    }
}

#[test]
fn mixed_numeric_update() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE f(id INT PRIMARY KEY,k DOUBLE)");
    sql(&mut s, "INSERT INTO f VALUES(1,1),(2,2)");
    let update = "UPDATE f SET k=5 WHERE k IN (SELECT 1.0)";
    let read = "SELECT id,k FROM f ORDER BY id";
    let rows = |x, y| {
        vec![
            vec![Cell::Int(1), Cell::Float(x)],
            vec![Cell::Int(2), Cell::Float(y)],
        ]
    };
    sql(&mut s, update);
    assert_eq!(sql(&mut s, read).rows, rows(5., 2.));
    sql(&mut s, "UPDATE f SET k=1 WHERE id=1");
    sql(&mut s, "BEGIN");
    sql(&mut s, update);
    assert_eq!(sql(&mut s, read).rows, rows(5., 2.));
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, read).rows, rows(1., 2.));
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE f SET k=9 WHERE id=2");
    assert_eq!(
        s.execute("UPDATE f SET k=8 WHERE k IN (SELECT 'bad')", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    assert_eq!(sql(&mut s, read).rows, rows(1., 9.));
    sql(&mut s, update);
    sql(&mut s, "COMMIT");
    assert_eq!(sql(&mut f.session(), read).rows, rows(5., 9.));
}

#[test]
fn mixed_numeric_set() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "SET @x=7");
    for (name, op) in [("x", "IN"), ("y", "= ANY"), ("z", "= ALL")] {
        sql(&mut s, &format!("SET @{name}=1e0 {op} (SELECT 1.0)"));
        assert_eq!(
            sql(&mut s, &format!("SELECT @{name}")).rows,
            vec![vec![Cell::Text("true".into())]]
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT 1e0 IN (SELECT 1.0)").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn mixed_numeric_truth_table() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE mix(id INT PRIMARY KEY,d DECIMAL(5,2),x DOUBLE,y FLOAT)",
    );
    sql(
        &mut s,
        "INSERT INTO mix VALUES(1,1.20,1.2,1.2),(2,NULL,0,0),(3,-1.20,-1.2,-1.2),(4,1.20,NULL,NULL)",
    );
    let t = Cell::Int(1);
    let n = Cell::Null;
    let z = Cell::Int(0);
    for (expr, want) in [
        ("1e0 IN (SELECT 1.0)", t.clone()),
        ("CAST(1 AS DOUBLE) = ANY (SELECT 1.0)", t.clone()),
        ("1.2 IN (SELECT 1.20)", t.clone()),
        (
            "9007199254740992.1 IN (SELECT 9007199254740992.2)",
            z.clone(),
        ),
        (
            "9007199254740992e0 IN (SELECT 9007199254740992.2)",
            t.clone(),
        ),
        ("0e0 NOT IN (SELECT d FROM mix)", n.clone()),
        ("0e0 <> ALL (SELECT d FROM mix)", n.clone()),
        ("0e0 > ANY (SELECT d FROM mix)", t.clone()),
        ("0e0 < ALL (SELECT d FROM mix)", z.clone()),
        ("0e0 = ANY (SELECT d FROM mix WHERE id<0)", z.clone()),
        ("0e0 <> ALL (SELECT d FROM mix WHERE id<0)", t.clone()),
        ("1 IN (SELECT 1)", t.clone()),
        ("CAST(1.2 AS DECIMAL(5,2)) IN (SELECT 1.2e0)", t.clone()),
    ] {
        assert_eq!(
            sql(&mut s, &format!("SELECT {expr}")).rows,
            vec![vec![want]],
            "{expr}"
        );
    }
    assert_eq!(sql(&mut s,"SELECT x IN (SELECT d FROM mix),y IN (SELECT d FROM mix),d IN (SELECT x FROM mix),x IN (SELECT b.d FROM mix b WHERE b.id=a.id) FROM mix a ORDER BY id").rows,
        vec![vec![t.clone(),n.clone(),t.clone(),t.clone()],vec![n.clone();4],vec![t.clone(),n.clone(),t.clone(),t.clone()],vec![n.clone(),n.clone(),t,n]]);
    sql(&mut s, "BEGIN");
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM mix WHERE x IN (SELECT d FROM mix) ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
    sql(&mut s, "UPDATE mix SET x=5 WHERE x IN (SELECT d FROM mix)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM mix WHERE x=5 ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
    sql(&mut s, "ROLLBACK");
}
