mod common;
use common::{Fixture, sql};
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
    assert!(
        s.execute(
            "CREATE VIEW regex_view AS SELECT REGEXP_SUBSTR(v,'a') FROM regex_rows",
            &[],
            false
        )
        .is_err()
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
