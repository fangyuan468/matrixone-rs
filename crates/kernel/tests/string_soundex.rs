mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn soundex_follows_fixed_mo_first_letter_and_duplicate_rules() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (value, expected) in [
        ("Hello", "H400"),
        ("World", "W643"),
        ("Test", "T230"),
        ("AEIOU", "A000"),
        ("Hello123", "H400"),
        ("Test!@#", "T230"),
        ("", "0000"),
        ("A", "A000"),
        ("AB", "A100"),
        ("ABC", "A120"),
        ("Smith", "S530"),
        ("Smythe", "S530"),
        ("Robert", "R163"),
        ("Rupert", "R163"),
        ("Pfister", "P123"),
        ("BFPV", "B100"),
        ("BABA", "B100"),
        ("B-H-B", "B100"),
        ("12345", "0000"),
        (" 123apple", "A140"),
    ] {
        let r = s
            .execute("SELECT SOUNDEX(?)", &[text(value)], false)
            .unwrap();
        assert_eq!(r.rows, vec![vec![text(expected)]], "{value}");
        assert_eq!(r.columns[0].kind, "varchar");
    }
    assert_eq!(
        sql(&mut s, "SELECT SOUNDEX(NULL)").rows,
        vec![vec![Cell::Null]]
    );
}

#[test]
fn soundex_uses_simple_unicode_mapping_and_preserves_conversion_boundaries() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT SOUNDEX('ß'),SOUNDEX('ﬃ'),SOUNDEX('ı'),SOUNDEX('ſ'),SOUNDEX('éclair'),SOUNDEX('Kelvin'),SOUNDEX('你好'),SOUNDEX('你好hello'),SOUNDEX(X'ff416263'),SOUNDEX(X'420042'),SOUNDEX(CAST('Smith' AS CHAR(20))),SOUNDEX(CAST('Smith' AS BINARY(5)))").rows,
        vec![vec![text("0000"),text("0000"),text("I000"),text("S000"),text("C460"),text("E415"),text("0000"),text("H400"),text("A120"),text("B100"),text("S530"),text("S530")]]);
    assert_eq!(sql(&mut s, "SELECT SOUNDEX(TRUE),SOUNDEX(FALSE),SOUNDEX(18446744073709551615),SOUNDEX(CAST(1.20 AS DECIMAL(10,2))),SOUNDEX(1e20),SOUNDEX(DATE '2024-01-02'),SOUNDEX(CAST('2024-01-02 03:04:05' AS DATETIME))").rows,
        vec![vec![text("0000"),text("0000"),text("0000"),text("0000"),text("E000"),text("0000"),text("0000")]]);
    for query in [
        "SELECT SOUNDEX()",
        "SELECT SOUNDEX('a','b')",
        "SELECT SOUNDEX(CAST('{}' AS JSON))",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn soundex_composes_in_prepared_predicates_groups_and_atomic_writes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE phonetic(id INT,s VARCHAR(20),h VARCHAR(4))",
    );
    sql(
        &mut s,
        "INSERT INTO phonetic VALUES(1,'Smith',SOUNDEX('Hello')),(2,'World',SOUNDEX('Test')),(3,NULL,NULL)",
    );
    let q = "SELECT SOUNDEX(s) FROM phonetic WHERE SOUNDEX(s)=SOUNDEX(?)";
    assert_eq!(s.execute(q, &[], true).unwrap().parameters, 1);
    assert_eq!(
        s.execute(q, &[text("Smythe")], false).unwrap().rows,
        vec![vec![text("S530")]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT SOUNDEX(s),COUNT(*) FROM phonetic GROUP BY SOUNDEX(s) ORDER BY SOUNDEX(s)"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![text("S530"), Cell::Int(1)],
            vec![text("W643"), Cell::Int(1)]
        ]
    );
    let before = sql(&mut s, "SELECT h FROM phonetic ORDER BY id").rows;
    assert!(
        s.execute(
            "UPDATE phonetic SET h=CONCAT(SOUNDEX(s),IF(id=1,'','x'))",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT h FROM phonetic ORDER BY id").rows,
        before
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE phonetic SET h=SOUNDEX(s)");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT h FROM phonetic ORDER BY id").rows,
        before
    );
    assert!(
        s.execute(
            "CREATE VIEW phonetic_view AS SELECT SOUNDEX(s) FROM phonetic",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn soundex_bounds_full_scan_input_even_when_output_is_constant_size() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(
        s.execute(
            "SELECT SOUNDEX(?)",
            &[Cell::Binary(vec![0; 4 * 1024 * 1024])],
            false
        )
        .unwrap()
        .rows,
        vec![vec![text("0000")]]
    );
    assert_eq!(
        s.execute(
            "SELECT SOUNDEX(?)",
            &[Cell::Binary(vec![b'a'; 4 * 1024 * 1024 + 1])],
            false
        )
        .unwrap_err()
        .message,
        "SOUNDEX input exceeds 4 MiB"
    );
}
