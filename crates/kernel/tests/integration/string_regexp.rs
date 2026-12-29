use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn regexp_flags_classes_and_order_follow_pinned_go() {
    let f = Fixture::new();
    let mut s = f.session();
    let cases = [
        ("Cat", "cat", "", 0),
        ("Cat", "cat", "i", 1),
        ("Cat", "cat", "ic", 0),
        ("CAT", "cat", "ci", 1),
        ("\n", ".", "n", 1),
        ("abc\ndef", "^def", "m", 1),
        ("\u{b}", r"\s", "", 0),
        ("１２", r"\d", "", 0),
        ("中", r"\w", "", 0),
        ("éa", r"\ba", "", 1),
        ("ab", r"a|ab", "", 1),
        ("1", r"[^\d]", "", 0),
        ("中", r"[\D]", "", 1),
    ];
    for (v, p, flag, expected) in cases {
        assert_eq!(
            s.execute(
                "SELECT REGEXP_LIKE(?,?,?)",
                &[text(v), text(p), text(flag)],
                false
            )
            .unwrap()
            .rows,
            vec![vec![Cell::Int(expected)]],
            "{v:?} {p:?} {flag}"
        );
    }
    let r = sql(
        &mut s,
        "SELECT REGEXP_LIKE(TRUE,'1'),REGEXP_LIKE(12.50,'12[.]50'),REGEXP_SUBSTR('ab','a|ab'),REGEXP_SUBSTR('ab','ab|a')",
    );
    assert_eq!(
        r.rows,
        vec![vec![Cell::Int(1), Cell::Int(1), text("a"), text("ab")]]
    );
    assert_eq!(r.columns[0].kind, "boolean");
    assert_eq!(r.columns[2].kind, "varchar");
    // VARCHAR width uses the existing gateway default.
    assert_eq!(r.columns[2].length, None);
}

#[test]
fn regexp_substr_preserves_byte_offsets_and_empty_match_iteration() {
    let f = Fixture::new();
    let mut s = f.session();
    assert_eq!(sql(&mut s,"SELECT REGEXP_SUBSTR('é中a','.',3),REGEXP_SUBSTR('abc','a*',1,2),REGEXP_SUBSTR('aaa','a*',1,2),REGEXP_SUBSTR('abc','z'),REGEXP_SUBSTR('abc','',0,-1)").rows,vec![vec![text("中"),text(""),Cell::Null,Cell::Null,Cell::Null]]);
    for (p, o, expected) in [
        (
            0,
            1,
            "invalid input: regexp_substr: Index out of bounds in regular expression search. Search start position: 0, Search string length: 3",
        ),
        (
            1,
            0,
            "invalid input: regexp_substr have Index out of bounds in regular expression search, return occurrence 0",
        ),
    ] {
        assert_eq!(
            s.execute(
                "SELECT REGEXP_SUBSTR('abc','.',?,?)",
                &[Cell::Int(p), Cell::Int(o)],
                false
            )
            .unwrap_err()
            .message,
            expected
        );
    }
    assert!(
        s.execute("SELECT REGEXP_SUBSTR('é中a','.',2)", &[], false)
            .unwrap_err()
            .message
            .contains("UTF-8")
    );
    assert_eq!(sql(&mut s,"SELECT REGEXP_LIKE(NULL,'*','x'),REGEXP_SUBSTR(NULL,'*',0),REGEXP_SUBSTR('abc','*',NULL),REGEXP_LIKE('abc','*',NULL)").rows,vec![vec![Cell::Null;4]]);
}

#[test]
fn regexp_errors_unsupported_syntax_and_conversion_are_explicit() {
    let f = Fixture::new();
    let mut s = f.session();
    for p in ["*", "+", "?"] {
        assert_eq!(
            s.execute("SELECT REGEXP_LIKE('abc',?)", &[text(p)], false)
                .unwrap_err()
                .message,
            format!("error parsing regexp: missing argument to repetition operator: `{p}`")
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT REGEXP_LIKE('abc','x','c')").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        s.execute("SELECT REGEXP_LIKE('abc','.','x')", &[], false)
            .unwrap_err()
            .message,
        "invalid input: regexp_like got invalid match_type input!"
    );
    for p in [
        r"\pL", r"\u0061", "[a&&b]", "(?x)a", "a{1001}", "a**", r"\1", "a{01}",
    ] {
        assert_eq!(
            s.execute("SELECT REGEXP_LIKE('abc',?)", &[text(p)], false)
                .unwrap_err()
                .code,
            1235,
            "{p}"
        );
    }
    assert_eq!(
        s.execute(
            "SELECT REGEXP_LIKE(?,'.')",
            &[Cell::Binary(vec![255])],
            false
        )
        .unwrap_err()
        .code,
        1235
    );
    assert_eq!(
        s.execute("SELECT REGEXP_LIKE('é','É','i')", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    assert_eq!(
        s.execute("SELECT REGEXP_SUBSTR('abc','.',TRUE)", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    assert!(
        s.execute("SELECT REGEXP_SUBSTR('abc','.', 'bad')", &[], false)
            .unwrap_err()
            .message
            .contains("cast to int")
    );
    assert_eq!(
        s.execute(
            "SELECT REGEXP_SUBSTR('abc','*'),REGEXP_SUBSTR('abc','.', 'bad')",
            &[],
            false
        )
        .unwrap_err()
        .message,
        "error parsing regexp: missing argument to repetition operator: `*`"
    );
}

#[test]
fn regexp_dml_atomicity_binding_and_statement_cache_lifetime() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE regex_rows(id INT,v VARCHAR(30),p VARCHAR(30))",
    );
    sql(
        &mut s,
        "INSERT INTO regex_rows VALUES(1,'abc','a'),(2,'abc','*')",
    );
    assert!(
        s.execute("UPDATE regex_rows SET v=REGEXP_SUBSTR(v,p)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM regex_rows ORDER BY id").rows,
        vec![vec![text("abc")], vec![text("abc")]]
    );
    sql(
        &mut s,
        "UPDATE regex_rows SET v=REGEXP_SUBSTR(v,p) WHERE id=1",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT v FROM regex_rows WHERE REGEXP_LIKE(v,'^a$')"
        )
        .rows,
        vec![vec![text("a")]]
    );
    assert!(
        s.execute(
            "SELECT REGEXP_LIKE(missing,'a') FROM regex_rows WHERE FALSE",
            &[],
            false
        )
        .is_err()
    );
    crate::common::check_view(
        &mut s,
        "CREATE VIEW regex_view AS SELECT REGEXP_SUBSTR(v,'a') FROM regex_rows",
    );
    assert!(s.execute("SELECT REGEXP_LIKE('a')", &[], false).is_err());
    // Statement budget is reset even after a resource error.
    assert_eq!(
        s.execute(
            "SELECT REGEXP_LIKE(?,?)",
            &[text(&"a".repeat(8192)), text(&"a".repeat(4096))],
            false
        )
        .unwrap_err()
        .code,
        1037
    );
    assert_eq!(
        s.execute(
            "SELECT REGEXP_LIKE('a',?)",
            &[text(&"a".repeat(4097))],
            false
        )
        .unwrap_err()
        .code,
        1037
    );
    assert_eq!(
        sql(&mut s, "SELECT REGEXP_LIKE('abc','a')").rows,
        vec![vec![Cell::Int(1)]]
    );
    s.cancel.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        s.execute("SELECT REGEXP_LIKE('a','a')", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    s.cancel.store(false, std::sync::atomic::Ordering::Release);
}

#[test]
fn regexp_instr_uses_byte_positions_and_int8_return_option() {
    let f = Fixture::new();
    let mut s = f.session();
    let r = sql(
        &mut s,
        "SELECT REGEXP_INSTR('é中a','.',3,1,0),REGEXP_INSTR('é中a','.',3,1,1),REGEXP_INSTR('abc','z'),REGEXP_INSTR('abc','',1,2),REGEXP_INSTR('aaa','a*',1,2),REGEXP_INSTR('ba','^a',2)",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Int(3),
            Cell::Int(6),
            Cell::Int(0),
            Cell::Int(2),
            Cell::Int(0),
            Cell::Int(2)
        ]]
    );
    assert_eq!(r.columns[0].kind, "int");
    for option in [Cell::Int(128), text("128")] {
        assert!(
            s.execute("SELECT REGEXP_INSTR('a','a',1,1,?)", &[option], false)
                .unwrap_err()
                .message
                .contains("int8")
        );
    }
    for q in [
        "SELECT REGEXP_INSTR('a','a',1,1,-1)",
        "SELECT REGEXP_INSTR('a','z',1,1,-1)",
        "SELECT REGEXP_INSTR('é','.',2)",
    ] {
        assert_eq!(s.execute(q, &[], false).unwrap_err().code, 1235);
    }
}

#[test]
fn regexp_replace_preserves_pinned_interval_and_literal_semantics() {
    let f = Fixture::new();
    let mut s = f.session();
    for (value, pattern, replacement, pos, occurrence, expected) in [
        ("a a", "a", "R", 3, 0, "R R"),
        ("a a", "a", "R", 3, 1, "a R"),
        ("aba", "^a", "R", 2, 0, "aba"),
        ("za", "\\Ba", "R", 1, 1, "za"),
        ("a a", "a", "$1\\", 1, 0, "$1\\ $1\\"),
        ("abc", "", "R", 1, 0, "RaRbRcR"),
        ("aaa", "a*", "R", 1, 0, "R"),
        ("éa", ".", "R", 2, 1, "éR"),
        ("a a", "a", "R", 1, 4, "a a"),
    ] {
        assert_eq!(
            s.execute(
                "SELECT REGEXP_REPLACE(?,?,?,?,?)",
                &[
                    text(value),
                    text(pattern),
                    text(replacement),
                    Cell::Int(pos),
                    Cell::Int(occurrence)
                ],
                false
            )
            .unwrap()
            .rows,
            vec![vec![text(expected)]],
            "{value:?} {pattern:?} {pos} {occurrence}"
        );
    }
    assert_eq!(sql(&mut s,"SELECT REGEXP_REPLACE(NULL,'*','x',0,-1),REGEXP_REPLACE('a','*',NULL),REGEXP_INSTR('a','*',NULL),REGEXP_INSTR('a','*',1,1,NULL)").rows,vec![vec![Cell::Null;4]]);
}

#[test]
fn regexp_instr_replace_reject_invalid_arguments_and_bind_before_execution() {
    let f = Fixture::new();
    let mut s = f.session();
    for (q, expected) in [
        (
            "SELECT REGEXP_INSTR('a','*')",
            "invalid argument regexp_instr have invalid regexp pattern arg, bad value [*]",
        ),
        (
            "SELECT REGEXP_REPLACE('a','*','x')",
            "invalid argument regexp_replace have invalid regexp pattern arg, bad value [*]",
        ),
        (
            "SELECT REGEXP_REPLACE('','a','x')",
            "invalid input: regexp_replace: Index out of bounds in regular expression search. Search start position: 1, Search string length: 0",
        ),
        (
            "SELECT REGEXP_INSTR('a','a',1,0)",
            "invalid input: regexp_instr have Index out of bounds in regular expression search, return occurrence 0",
        ),
        (
            "SELECT REGEXP_REPLACE('a','a','x',1,-1)",
            "invalid input: regexp_replace have Index out of bounds in regular expression search, return occurrence -1",
        ),
        (
            "SELECT REGEXP_INSTR('a','a',1,1,2)",
            "invalid input: regexp_instr have Index out of bounds in regular expression search, return option 2",
        ),
    ] {
        assert_eq!(s.execute(q, &[], false).unwrap_err().message, expected);
    }
    for q in [
        "SELECT REGEXP_INSTR('a','a',TRUE)",
        "SELECT REGEXP_INSTR('a','a',1,1,TRUE)",
        "SELECT REGEXP_REPLACE('a','a','x',TRUE)",
        "SELECT REGEXP_REPLACE('a','\\\\pL','x')",
    ] {
        assert_eq!(s.execute(q, &[], false).unwrap_err().code, 1235, "{q}");
    }
    sql(
        &mut s,
        "CREATE TABLE regex_edits(id INT,v VARCHAR(40),p VARCHAR(40))",
    );
    sql(
        &mut s,
        "INSERT INTO regex_edits VALUES(1,'abc','a'),(2,'abc','*')",
    );
    assert!(
        s.execute(
            "UPDATE regex_edits SET v=REGEXP_REPLACE(v,p,'X')",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM regex_edits ORDER BY id").rows,
        vec![vec![text("abc")], vec![text("abc")]]
    );
    crate::common::check_view_row_error(
        &mut s,
        "CREATE VIEW regex_edit_view AS SELECT REGEXP_REPLACE(v,p,'X') FROM regex_edits",
        20203,
        "HY000",
        "invalid argument regexp_replace have invalid regexp pattern arg, bad value [*]",
    );
    for q in [
        "SELECT REGEXP_INSTR(missing,'a') FROM regex_edits WHERE FALSE",
        "SELECT REGEXP_REPLACE('a','a')",
        "SELECT REGEXP_INSTR('a','a',1,1,0,'c')",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn regexp_replace_bounds_output_work_and_cancellation() {
    let f = Fixture::new();
    let mut s = f.session();
    let max = 4 * 1024 * 1024;
    assert_eq!(
        s.execute(
            "SELECT OCTET_LENGTH(REGEXP_REPLACE('aa','a',?))",
            &[text(&"R".repeat(max / 2))],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Int(max as i64)]]
    );
    assert_eq!(
        s.execute(
            "SELECT REGEXP_REPLACE('aa','a',?)",
            &[text(&"R".repeat(max / 2 + 1))],
            false
        )
        .unwrap_err()
        .code,
        1037
    );
    // A stream of empty matches must consume the cumulative search budget.
    assert_eq!(
        s.execute(
            "SELECT REGEXP_REPLACE(?,'','x')",
            &[text(&"a".repeat(8192))],
            false
        )
        .unwrap_err()
        .code,
        1037
    );
    assert_eq!(
        sql(&mut s, "SELECT REGEXP_REPLACE('a','a','R')").rows,
        vec![vec![text("R")]]
    );
    s.cancel.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        s.execute("SELECT REGEXP_INSTR('a','a')", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    s.cancel.store(false, std::sync::atomic::Ordering::Release);
}

#[test]
fn regexp_predicate_preserves_nulls_negation_and_guarded_join_keys() {
    let f = Fixture::new();
    let mut s = f.session();
    let result = s
        .execute(
            "SELECT ? REGEXP ?, 'Acorn' NOT RLIKE 'Corn', NULL NOT REGEXP '[', \
             REG_MATCH('abc','bc'), NOT_REG_MATCH('abc','bc')",
            &[text("中文"), text("中")],
            false,
        )
        .unwrap();
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(1),
            Cell::Null,
            Cell::Int(1),
            Cell::Int(0)
        ]]
    );

    sql(
        &mut s,
        "CREATE TABLE labels (id INT PRIMARY KEY, label VARCHAR(32))",
    );
    sql(&mut s, "CREATE TABLE numbers (id BIGINT PRIMARY KEY)");
    sql(
        &mut s,
        "INSERT INTO labels VALUES (1,'12'),(2,'012'),(3,'x'),(4,NULL),(5,'9223372036854775808')",
    );
    sql(&mut s, "INSERT INTO numbers VALUES (12)");
    let rows = sql(
        &mut s,
        "SELECT labels.id,numbers.id FROM labels LEFT JOIN numbers ON numbers.id = \
         CAST(CASE WHEN labels.label REGEXP '^[1-9][0-9]{0,18}$' AND \
         (LENGTH(labels.label)<19 OR labels.label<='9223372036854775807') \
         THEN labels.label END AS SIGNED) ORDER BY labels.id",
    )
    .rows;
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0][1], Cell::Int(12));
    assert!(rows[1..].iter().all(|r| r[1] == Cell::Null));
}
