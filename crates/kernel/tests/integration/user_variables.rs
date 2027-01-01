use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn scalar_reads_use_mo_text_values_and_metadata() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "SET @yes=TRUE,@no=CAST(FALSE AS BOOL),@imin=-9223372036854775808,@imax=9223372036854775807,@umax=18446744073709551615",
    );
    let r = sql(&mut s, "SELECT @yes,@no,@imin,@imax,@umax,@unset");
    assert_eq!(
        r.rows,
        vec![vec![
            text("true"),
            text("false"),
            text("-9223372036854775808"),
            text("9223372036854775807"),
            text("18446744073709551615"),
            Cell::Null,
        ]]
    );
    assert!(r.columns.iter().all(|column| column.kind == "text"));

    sql(
        &mut s,
        "SET @d64=CAST(9223372036854775807 AS DECIMAL),@d128=CAST(-99999999999999999999999999999999999999 AS DECIMAL),@scaled=CAST(12.5 AS DECIMAL(10,3))",
    );
    assert_eq!(
        sql(&mut s, "SELECT @d64,@d128,@scaled").rows,
        vec![vec![
            text("9223372036854775807"),
            text("-99999999999999999999999999999999999999"),
            text("12.500"),
        ]]
    );

    sql(
        &mut s,
        "SET @s='abc',@v=CAST('def' AS VARCHAR(8)),@b=CAST('1001' AS BINARY),@bytes=X'ff000180',@j=JSON_OBJECT('a',1,'b',JSON_ARRAY(2,3))",
    );
    let r = sql(&mut s, "SELECT @s,@v,@b,@bytes,@j");
    assert_eq!(
        r.rows,
        vec![vec![
            text("abc"),
            text("def"),
            Cell::Binary(b"1001".to_vec()),
            Cell::Binary(vec![255, 0, 1, 128]),
            text(r#"{"a": 1, "b": [2, 3]}"#),
        ]]
    );
    assert!(r.columns.iter().all(|column| column.kind == "text"));
}

#[test]
fn temporal_reads_use_mo_scale_and_assignment_zone() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "SET @d=CAST('2024-02-29' AS DATE),@dt=CAST('2024-02-29 12:34:56.123456' AS DATETIME(6)),@t=CAST('-12:34:56.123456' AS TIME(6))",
    );
    assert_eq!(
        sql(&mut s, "SELECT @d,@dt,@t").rows,
        vec![vec![
            text("2024-02-29"),
            text("2024-02-29 12:34:56"),
            text("-12:34:56"),
        ]]
    );

    sql(&mut s, "SET time_zone='+08:00'");
    sql(
        &mut s,
        "SET @ts=CAST('1970-01-01 08:00:01.123456' AS TIMESTAMP(3)),@copy=@ts",
    );
    sql(&mut s, "SET time_zone='UTC'");
    assert_eq!(
        sql(&mut s, "SELECT @ts,@copy").rows,
        vec![vec![
            text("1970-01-01 08:00:01.123"),
            text("1970-01-01 08:00:01.123"),
        ]]
    );
}

#[test]
fn reads_are_dynamic_atomic_and_compose_with_prepare_and_dml() {
    let f = Fixture::new();
    let mut s = f.session();
    let mut other = f.session();
    sql(&mut s, "SET @n=41,@copy=@n,@next=CAST(@n AS SIGNED)+1");
    sql(&mut s, "PREPARE p FROM 'SELECT @n,@next'");
    assert_eq!(
        sql(&mut s, "EXECUTE p").rows,
        vec![vec![text("41"), text("42")]]
    );
    sql(&mut s, "SET @n=7,@next=CAST(@n AS SIGNED)+1");
    assert_eq!(
        sql(&mut s, "EXECUTE p").rows,
        vec![vec![text("7"), text("8")]]
    );
    assert_eq!(sql(&mut other, "SELECT @n").rows, vec![vec![Cell::Null]]);

    sql(
        &mut s,
        "CREATE TABLE user_vars(id INT PRIMARY KEY,n INT,s TEXT)",
    );
    sql(&mut s, "INSERT INTO user_vars VALUES(1,@n,CONCAT('n=',@n))");
    assert_eq!(
        sql(&mut s, "SELECT id,n,s FROM user_vars").rows,
        vec![vec![Cell::Int(1), Cell::Int(7), text("n=7")]]
    );
    sql(&mut s, "UPDATE user_vars SET n=@next,s=@next WHERE id=1");
    assert_eq!(
        sql(&mut s, "SELECT n,s FROM user_vars").rows,
        vec![vec![Cell::Int(8), text("8")]]
    );
    sql(&mut s, "DELETE FROM user_vars WHERE n=8");
    assert!(sql(&mut s, "SELECT * FROM user_vars").rows.is_empty());

    assert!(s.execute("SET @n=99,@bad=CRC32(1)", &[], false).is_err());
    assert_eq!(sql(&mut s, "SELECT @n").rows, vec![vec![text("7")]]);
    sql(&mut s, "BEGIN");
    sql(&mut s, "SET @n=10");
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT @n").rows, vec![vec![text("10")]]);

    sql(&mut s, "PREPARE raw FROM 'SELECT ?+1'");
    assert_eq!(
        sql(&mut s, "EXECUTE raw USING @n").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut s, "CREATE TABLE empty_user_vars(n INT)");
    assert!(
        sql(&mut s, "SELECT @n FROM empty_user_vars")
            .rows
            .is_empty()
    );
}

#[test]
fn unsupported_reads_fail_even_without_rows_and_scope_guards_remain() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "SET @f=1.25,@v=CAST('[1,2]' AS VECF32(2))");
    sql(&mut s, "CREATE TABLE empty_user_vars(n INT)");
    for query in [
        "SELECT @f",
        "SELECT @f FROM empty_user_vars",
        "SELECT @v",
        "SELECT @v FROM empty_user_vars",
        "CREATE VIEW invalid_user_var AS SELECT @f",
        "CREATE TABLE invalid_user_var(n TEXT DEFAULT @f)",
        "CREATE TABLE invalid_user_var(n TEXT,CHECK(n=@f))",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
    sql(&mut s, "PREPARE raw FROM 'SELECT ?+1'");
    assert_eq!(
        sql(&mut s, "EXECUTE raw USING @f").rows,
        vec![vec![Cell::Float(2.25)]]
    );
}

#[test]
fn nested_string_functions_keep_variable_checks_in_assignment_and_limit() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "SET @s='abc',@f=1.25,@result='unchanged'");
    let mut nested = "@s".to_string();
    for _ in 0..20 {
        nested = format!("LENGTH({nested})");
    }
    sql(&mut s, &format!("SET @result={nested}"));
    assert_eq!(sql(&mut s, "SELECT @result").rows, vec![vec![text("1")]]);
    assert_eq!(
        sql(&mut s, &format!("SELECT 1 LIMIT {nested}")).rows,
        vec![vec![Cell::Int(1)]]
    );

    for statement in [
        "SET @result=LENGTH(CONCAT(@f,LENGTH()))",
        "SELECT 1 LIMIT LENGTH(CONCAT(@f,LENGTH()))",
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert!(
            error
                .message
                .contains("user variable reads for this type are not implemented"),
            "{statement}: {error:?}"
        );
    }
    assert_eq!(sql(&mut s, "SELECT @result").rows, vec![vec![text("1")]]);
}

#[test]
fn assignment_budget_counts_the_final_value_once_and_discards_failed_changes() {
    let f = Fixture::new();
    let mut s = f.session();
    let payload = "p".repeat(40_000);
    let spare = "s".repeat(25_000);
    sql(
        &mut s,
        &format!("SET @payload='{payload}',@spare='{spare}'"),
    );

    // The first assignment exceeds the budget by itself. Only the final state counts.
    let large = "x".repeat(50_000);
    sql(
        &mut s,
        &format!("SET @payload='{large}',@payload='short',@copied=@payload"),
    );
    assert_eq!(
        sql(&mut s, "SELECT @payload,@copied,LENGTH(@spare)").rows,
        vec![vec![text("short"), text("short"), Cell::Int(25_000)]]
    );

    let error = s
        .execute(
            &format!("SET @copied='discard',@new='discard',@payload='{large}'"),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(
        sql(&mut s, "SELECT @payload,@copied,@new,LENGTH(@spare)").rows,
        vec![vec![
            text("short"),
            text("short"),
            Cell::Null,
            Cell::Int(25_000)
        ]]
    );
}

#[test]
fn assignment_at_variable_limit_can_overwrite_but_cannot_add_names() {
    let f = Fixture::new();
    let mut s = f.session();
    let assignments = (0..128)
        .map(|index| format!("@v{index}=NULL"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut s, &format!("SET {assignments}"));
    sql(&mut s, "SET @v0='first',@V0='second',@v1=@v0");
    let error = s
        .execute("SET @v0='discard',@v128='discard'", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(
        sql(&mut s, "SELECT @v0,@v1,@v128").rows,
        vec![vec![text("second"), text("second"), Cell::Null]]
    );
}
