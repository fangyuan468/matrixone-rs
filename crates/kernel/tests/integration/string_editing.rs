use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn quote_escapes_controls_and_each_invalid_utf8_byte_like_fixed_mo() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT QUOTE('Don''t'),QUOTE(X'615c620a0d09001a'),QUOTE(X'e4b8ff'),QUOTE('中文🙂'),QUOTE(''),QUOTE(NULL),QUOTE(18446744073709551615),QUOTE(CAST(1.20 AS DECIMAL(10,2)))").rows,
        vec![vec![text("'Don''t'"), text("'a\\\\b\\n\\r\\t\\0\\Z'"), text("'���'"), text("'中文🙂'"), text("''"), Cell::Null, text("'18446744073709551615'"), text("'1.20'")]]
    );
}

#[test]
fn strcmp_compares_bytes_with_int8_result_and_binary_literal_uses_existing_cast() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT STRCMP('Apple','apple'),STRCMP('a ','a'),STRCMP('',''),STRCMP(10,2),STRCMP(X'ff',X'fe'),STRCMP(BINARY 'a',BINARY 'A'),STRCMP(NULL,'a'),BINARY '你好'",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(-1),
            Cell::Int(1),
            Cell::Int(0),
            Cell::Int(-1),
            Cell::Int(1),
            Cell::Int(1),
            Cell::Null,
            Cell::Binary("你好".as_bytes().into())
        ]]
    );
    assert!(result.columns[..7].iter().all(|c| c.kind == "int8"));
    assert_eq!(result.columns[7].name, "BINARY(你好)");
    let literal = format!(
        "SELECT HEX(BINARY '{}'),HEX(BINARY('{}'))",
        "你".repeat(100),
        "你".repeat(100)
    );
    let result = sql(&mut s, &literal);
    assert_eq!(result.rows[0][0], result.rows[0][1]);
    assert_eq!(result.rows[0][0], text(&"E4BDA0".repeat(85)));
}

#[test]
fn insert_replaces_character_ranges_and_clamps_extreme_lengths_without_overflow() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT INSERT('Hello World',7,5,'MySQL'),INSERT('你好世界',2,2,'🙂'),INSERT('abc',4,1,'Z'),INSERT('abc',0,1,'Z'),INSERT('abc',2,-1,'Z'),INSERT('abc',2,0,'Z'),INSERT('abc',2,9223372036854775807,'Z'),INSERT('',1,0,'Z'),INSERT(X'ffe4b8',2,1,X'ff'),INSERT(X'ffe4b8',0,1,'Z'),INSERT('abcd',1.5,1.5,'X'),INSERT(NULL,1,1,'a'),INSERT('a',NULL,1,'b'),INSERT('a',1,NULL,'b'),INSERT('a',1,1,NULL)").rows,
        vec![vec![text("Hello MySQL"),text("你🙂界"),text("abc"),text("abc"),text("aZbc"),text("aZbc"),text("aZ"),text(""),Cell::Binary(vec![0xef,0xbf,0xbd,0xff,0xef,0xbf,0xbd]),Cell::Binary(vec![0xff,0xe4,0xb8]),text("aXd"),Cell::Null,Cell::Null,Cell::Null,Cell::Null]]);
    for query in [
        "SELECT INSERT(NULL,'bad',1,'a')",
        "SELECT INSERT('a',18446744073709551615,1,'b')",
        "SELECT INSERT('a',1e50,1,'b')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn editing_composes_in_dml_preparation_and_aggregates_with_atomic_budget_failure() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE edits(id INT PRIMARY KEY,s VARCHAR(32))",
    );
    sql(
        &mut s,
        "INSERT INTO edits VALUES(1,INSERT('a.b',2,1,'/')),(2,QUOTE('x'))",
    );
    assert_eq!(
        sql(&mut s, "SELECT MAX(STRCMP(s,'a')),QUOTE(MIN(s)) FROM edits").rows,
        vec![vec![Cell::Int(1), text("'''x'''")]]
    );
    let query = "SELECT INSERT(s,?,?,?),STRCMP(s,?),QUOTE(?) FROM edits WHERE id=?";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 6);
    assert_eq!(
        s.execute(
            query,
            &[
                Cell::Int(2),
                Cell::Int(1),
                text("!"),
                text("a/b"),
                text("'"),
                Cell::Int(1)
            ],
            false
        )
        .unwrap()
        .rows,
        vec![vec![text("a!b"), Cell::Int(0), text("''''")]]
    );
    let before = sql(&mut s, "SELECT s FROM edits ORDER BY id").rows;
    // The second row fails its numeric conversion; the first change rolls back.
    assert!(
        s.execute(
            "UPDATE edits SET s=INSERT(s,1,CAST(IF(id=1,'1','bad') AS SIGNED),'X')",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(sql(&mut s, "SELECT s FROM edits ORDER BY id").rows, before);
    for ddl in [
        "CREATE VIEW qv AS SELECT QUOTE(s) FROM edits",
        "CREATE VIEW sv AS SELECT STRCMP(s,'a') FROM edits",
        "CREATE VIEW iv AS SELECT INSERT(s,1,1,'b') FROM edits",
        "CREATE VIEW bv AS SELECT BINARY 'a'",
    ] {
        crate::common::check_view(&mut s, ddl);
    }
    for query in [
        "SELECT QUOTE()",
        "SELECT STRCMP('a')",
        "SELECT INSERT('a',1,1)",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
    // Use bound parameters to reach the result budget without huge SQL input.
    assert_eq!(
        s.execute(
            "SELECT QUOTE(?)",
            &[text(&"'".repeat(2 * 1024 * 1024))],
            false
        )
        .unwrap_err()
        .message,
        "string expression exceeds 4 MiB"
    );
    assert_eq!(
        s.execute(
            "SELECT INSERT(?,1,0,?)",
            &[
                text(&"a".repeat(3 * 1024 * 1024)),
                text(&"b".repeat(2 * 1024 * 1024))
            ],
            false
        )
        .unwrap_err()
        .message,
        "string expression exceeds 4 MiB"
    );
}
