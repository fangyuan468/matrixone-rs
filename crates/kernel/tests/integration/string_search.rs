use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn string_search_preserves_bytes_and_fixed_unicode_positions() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT REPLACE('aaaaa','aa','b'),REPLACE('AbA','a','x'),REPLACE('你好吗','好','好好'),REPLACE('a','','x'),REPLACE(X'00ff00',X'00',X'fe'),INSTR('你Ab好','aB'),INSTR('ABC','K'),INSTR('KABC','k'),INSTR('İx','i'),INSTR('ᾀx','ᾈ'),INSTR(X'ffff','�'),LOCATE('ſ','S'),LOCATE('ß','SS'),LOCATE('','你',4),LOCATE('你','好你',2),LOCATE('a','abc',-9223372036854775808)").rows,
        vec![vec![text("bba"),text("AbA"),text("你好好吗"),text("a"),Cell::Binary(vec![254,255,254]),Cell::Int(2),Cell::Int(0),Cell::Int(1),Cell::Int(1),Cell::Int(1),Cell::Int(1),Cell::Int(1),Cell::Int(0),Cell::Int(4),Cell::Int(2),Cell::Int(0)]]);
    assert_eq!(sql(&mut s, "SELECT FIND_IN_SET('',''),FINDINSET('a','a,a'),FIND_IN_SET('A','a,A'),FIND_IN_SET('a,b','a,b'),EMPTY(''),EMPTY(X'00'),STARTSWITH(X'ff00',X'ff'),ENDSWITH('你好','好'),STARTSWITH('Ab','a'),EMPTY(NULL),LOCATE(NULL,'a'),REPLACE('a',NULL,'b')").rows,
        vec![vec![Cell::UInt(1),Cell::UInt(1),Cell::UInt(2),Cell::UInt(0),Cell::Int(1),Cell::Int(0),Cell::Int(1),Cell::Int(1),Cell::Int(0),Cell::Null,Cell::Null,Cell::Null]]);
    let result = sql(
        &mut s,
        "SELECT INSTR('a','a'),LOCATE('a','a'),FIND_IN_SET('a','a'),EMPTY(''),STARTSWITH('a',''),BIN(2)",
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["int", "int", "uint64", "boolean", "boolean", "varchar"]
    );
}

#[test]
fn string_search_counts_follow_overloads_and_bin_uses_checked_truncation() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s,"SELECT SUBSTRING_INDEX('ababa','aba',-1),SUBSTRING_INDEX('a.b.c','.',1.9),SUBSTRING_INDEX('a.b.c','.',-1.9),SUBSTRING_INDEX('a.b.c','.',18446744073709551615),SUBSTRING_INDEX('a.b.c','.',-9223372036854775808),SUBSTRING_INDEX('a.b','.',0.9),SUBSTRING_INDEX('a.b','',2),SUBSTRING_INDEX(X'00ff00',X'ff',-1),SUBSTRING_INDEX('a.b.c','.','2'),SUBSTRING_INDEX('a.b.c','.',0b10),LOCATE('a','aba',1.5)").rows,
        vec![vec![text("ba"),text("a"),text("c"),text("a.b.c"),text("a.b.c"),text(""),text(""),text("\0"),text("a.b"),text("a.b"),Cell::Int(3)]]);
    assert_eq!(sql(&mut s,"SELECT BIN(0),BIN(-1),BIN(18446744073709551615),BIN(1.9),BIN(-1.9),BIN('12'),BIN(0b1111),BIN(NULL)").rows,
        vec![vec![text("0"),text(&"1".repeat(64)),text(&"1".repeat(64)),text("1"),text(&"1".repeat(64)),text("1100"),text("1111"),Cell::Null]]);
    for query in [
        "SELECT BIN('1.5')",
        "SELECT BIN('你好')",
        "SELECT BIN(1e50)",
        "SELECT BIN(CAST(9223372036854775808 AS DOUBLE))",
        "SELECT BIN(TRUE)",
        "SELECT BIN(BINARY('12'))",
        "SELECT SUBSTRING_INDEX('a.b','.','1.5')",
        "SELECT LOCATE('a','a',18446744073709551615)",
        "SELECT LOCATE(NULL,'a','bad')",
        "SET @s=SUBSTRING_INDEX('a','.','bad')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
    sql(
        &mut s,
        "CREATE TABLE typed(n DECIMAL(12,4),d DATETIME(3),u BIGINT UNSIGNED)",
    );
    sql(
        &mut s,
        "INSERT INTO typed VALUES(1.9,'2024-02-29 01:02:03.123',18446744073709551615)",
    );
    assert_eq!(sql(&mut s,"SELECT BIN(n),SUBSTRING_INDEX('a.b.c','.',n),REPLACE(n,'9','0'),INSTR(d,'02-29'),SUBSTRING_INDEX('a.b','.',u) FROM typed").rows,
        vec![vec![text("1"),text("a"),text("1.0000"),Cell::Int(6),text("a.b")]]);
}

#[test]
fn string_search_runs_in_writes_aggregates_and_prepared_queries_with_atomic_failure() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE search_values(id INT PRIMARY KEY,s VARCHAR(16),n INT)",
    );
    sql(
        &mut s,
        "INSERT INTO search_values VALUES(1,'a.b',2),(2,NULL,1),(3,'c.d',1)",
    );
    sql(
        &mut s,
        "UPDATE search_values SET s=REPLACE(s,'.','/') WHERE INSTR(s,'.')=2",
    );
    assert_eq!(sql(&mut s,"SELECT SUBSTRING_INDEX(GROUP_CONCAT(s),',',1),SUM(INSTR(s,'/')),MAX(FIND_IN_SET(s,'a/b,c/d')) FROM search_values").rows,
        vec![vec![text("a/b"),Cell::Int(4),Cell::UInt(2)]]);
    let query = "SELECT REPLACE(s,?,?),LOCATE(?,s),EMPTY(s),SUBSTRING_INDEX(s,'/',n) FROM search_values WHERE id=?";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 4);
    assert_eq!(
        s.execute(
            query,
            &[text("/"), text("!"), text("B"), Cell::Int(1)],
            false
        )
        .unwrap()
        .rows,
        vec![vec![text("a!b"), Cell::Int(3), Cell::Int(0), text("a/b")]]
    );
    assert!(
        s.execute(
            "UPDATE search_values SET n=BIN(REPLACE(s,'/',''))",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT n FROM search_values ORDER BY id").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    crate::common::check_view(
        &mut s,
        "CREATE VIEW sv AS SELECT REPLACE(s,'/','.') FROM search_values",
    );
    for query in [
        "SELECT REPLACE('a','b')",
        "SELECT INSTR('a')",
        "SELECT LOCATE('a','b',1,2)",
        "SELECT SUBSTRING_INDEX('a','b')",
        "SELECT EMPTY('a','b')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn string_search_rejects_growth_before_allocation_and_preserves_null_errors() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let oversized = "SELECT REPLACE(REPEAT('a',65535),'a',REPEAT('b',65535))";
    assert!(s.execute(oversized, &[], false).is_err());
    assert_eq!(
        sql(&mut s, "SELECT LENGTH(REPLACE(REPEAT('a',65535),'a',''))").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(sql(&mut s,"SELECT REPLACE(NULL,'a','b'),SUBSTRING_INDEX('a','.',NULL),LOCATE('','你',5),INSTR('',''),SUBSTRING_INDEX('a.b.c','.',1e50)").rows,
        vec![vec![Cell::Null,Cell::Null,Cell::Int(0),Cell::Int(1),text("a.b.c")]]);
}

#[test]
fn string_search_common_calendar_and_numeric_dependencies_are_checked() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s,"SELECT DATE_FORMAT(REPLACE('2024-02-29','2024','2124'),'%m-%d-%Y'),DATE_FORMAT('2024-02-29 13:04:05.123456','%b %M %c %D %e %j %f %k %h %I %i %l %p %r %S %T %a %W %w %y %% %q %'),SUBSTRING_INDEX('a.b.c','.',ABS(-2)),ABS(CAST('-1.5' AS DOUBLE)),ABS(18446744073709551615),18446744073709551615 % 2,MOD(18446744073709551615,2),CHAR_LENGTH('a') % 0").rows,
        vec![vec![text("02-29-2124"),text("Feb February 2 29th 29 060 123456 13 01 01 04 1 PM 01:04:05 PM 05 13:04:05 Thu Thursday 4 24 % q "),text("a.b"),Cell::Float(1.5),Cell::UInt(u64::MAX),Cell::Decimal("1".into()),Cell::Decimal("1".into()),Cell::Null]]);
    assert_eq!(sql(&mut s,"SELECT 18446744073709551615 % -1,-5 % 18446744073709551615,MOD(-5,18446744073709551615),18446744073709551615 % CAST(2 AS UNSIGNED),SUBSTRING_INDEX('a.b.c','.',18446744073709551615 % 2)").rows,
        vec![vec![Cell::Decimal("0".into()),Cell::Decimal("-5".into()),Cell::Decimal("-5".into()),Cell::UInt(1),text("a")]]);
    assert_eq!(
        sql(&mut s, "SELECT ABS(1.2)").rows,
        vec![vec![Cell::Decimal("1.2".into())]]
    );
    assert_eq!(
        sql(&mut s, "SELECT DATE_FORMAT('2024-02-29','%V')").rows,
        vec![vec![text("08")]]
    );
    for ddl in [
        "CREATE VIEW av AS SELECT ABS(1) AS n",
        "CREATE VIEW dv AS SELECT DATE_FORMAT('2024-02-29','%Y') AS n",
    ] {
        crate::common::check_view(&mut s, ddl);
    }
    for query in [
        "SELECT ABS(-9223372036854775808)",
        "SELECT DATE_FORMAT('bad','%Y')",
        "SELECT 18446744073709551615 % CAST(-1 AS INT)",
        "SELECT 18446744073709551615 / CAST(1 AS SIGNED)",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
    sql(
        &mut s,
        "CREATE TABLE search_zero(id INT PRIMARY KEY,n BIGINT UNSIGNED)",
    );
    sql(&mut s, "INSERT INTO search_zero VALUES(1,10),(2,20)");
    assert_eq!(
        s.execute("UPDATE search_zero SET n=n % CAST(id-2 AS INT)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    assert_eq!(
        s.execute("UPDATE search_zero SET n=n % CAST(2-id AS INT)", &[], false)
            .unwrap_err()
            .code,
        1365
    );
    assert_eq!(
        sql(&mut s, "SELECT n FROM search_zero ORDER BY id").rows,
        vec![vec![Cell::UInt(10)], vec![Cell::UInt(20)]]
    );
    sql(&mut s, "SET time_zone='+08:00'");
    sql(&mut s, "CREATE TABLE search_date(t TIMESTAMP(6))");
    sql(
        &mut s,
        "INSERT INTO search_date VALUES('2024-02-29 01:02:03.123456')",
    );
    sql(&mut s, "SET time_zone='+00:00'");
    assert_eq!(
        sql(
            &mut s,
            "SELECT DATE_FORMAT(t,'%Y-%m-%d %T.%f') FROM search_date"
        )
        .rows,
        vec![vec![text("2024-02-28 17:02:03.123456")]]
    );
}

#[test]
fn isnull_composes_with_string_inputs_and_rejects_invalid_children() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT ISNULL(LOCATE('a',NULL)),ISNULL(LOCATE('a','a')),ISNULL(X'00'),ISNULL(0),ISNULL(''),IF(ISNULL(NULL),1,0),COUNT(ISNULL(NULL))",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(0),
            Cell::Int(0),
            Cell::Int(0),
            Cell::Int(0),
            Cell::Int(1),
            Cell::Int(1)
        ]]
    );
    assert_eq!(result.columns[0].kind, "boolean");
    assert_eq!(result.columns[0].name, "ISNULL(LOCATE(a, null))");
    sql(&mut s, "CREATE TABLE null_typed(j JSON,v VECF32(2))");
    sql(
        &mut s,
        "INSERT INTO null_typed VALUES('null','[1,2]'),(NULL,NULL)",
    );
    assert_eq!(
        sql(&mut s, "SELECT ISNULL(j),ISNULL(v) FROM null_typed").rows,
        vec![
            vec![Cell::Int(0), Cell::Int(0)],
            vec![Cell::Int(1), Cell::Int(1)]
        ]
    );
    sql(&mut s, "CREATE TABLE null_join(id INT)");
    for prepare in [false, true] {
        let error = s
            .execute(
                "SELECT * FROM null_join a JOIN null_join b ON missing",
                &[],
                prepare,
            )
            .unwrap_err();
        assert_eq!(error.code, 20301);
        assert_eq!(
            error.message,
            "invalid input: column missing does not exist"
        );
    }
    sql(&mut s, "SET @n=ISNULL(ABS(1.2))");
    crate::common::check_view(&mut s, "CREATE VIEW null_view AS SELECT ISNULL(1)");
    for query in [
        "SELECT ISNULL()",
        "SELECT ISNULL(1,2)",
        "SELECT ISNULL(missing)",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}
