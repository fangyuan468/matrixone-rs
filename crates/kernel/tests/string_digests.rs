mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn digest_vectors_alias_families_nulls_and_varchar_type() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let r = sql(
        &mut s,
        "SELECT MD5('abc'),SHA('abc'),SHA1('abc'),SHA2('abc',224),SHA2('abc',256),SHA2('abc',384),SHA2('abc',512),SHA2('abc',0),MD5(''),MD5(NULL),SHA1(NULL),SHA2(NULL,256),SHA2('abc',NULL),SHA2('abc',128),SHA2('abc',-1)",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text("900150983cd24fb0d6963f7d28e17f72"),
            text("a9993e364706816aba3e25717850c26c9cd0d89d"),
            text("a9993e364706816aba3e25717850c26c9cd0d89d"),
            text("23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"),
            text("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            text(
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
            ),
            text(
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
            ),
            text("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            text("d41d8cd98f00b204e9800998ecf8427e"),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
        ]]
    );
    assert!(r.columns.iter().all(|c| c.kind == "varchar"));
}

#[test]
fn digests_use_typed_display_bytes_and_checked_sha2_length_conversion() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    // Compare independently specified conversion bytes, including literal scale.
    for (value, bytes) in [
        ("0.000000", "0.000000"),
        ("CAST(1.20 AS DECIMAL(10,2))", "1.20"),
        ("18446744073709551615", "18446744073709551615"),
        ("CAST(1.25 AS FLOAT)", "1.25"),
        ("TRUE", "1"),
        ("DATE '2024-01-02'", "2024-01-02"),
        (
            "CAST('2024-01-02 03:04:05.120' AS DATETIME(3))",
            "2024-01-02 03:04:05.120",
        ),
    ] {
        assert_eq!(
            sql(
                &mut s,
                &format!("SELECT MD5({value}),SHA1({value}),SHA2({value},256)")
            )
            .rows,
            sql(
                &mut s,
                &format!("SELECT MD5('{bytes}'),SHA1('{bytes}'),SHA2('{bytes}',256)")
            )
            .rows,
            "{value}"
        );
    }
    let expected = sql(&mut s, "SELECT SHA2('abc',256)").rows;
    for bits in [
        "' 256 '",
        "255.5",
        "CAST(255.5 AS DOUBLE)",
        "CAST(255.5 AS DECIMAL(10,1))",
    ] {
        assert_eq!(
            sql(&mut s, &format!("SELECT SHA2('abc',{bits})")).rows,
            expected,
            "{bits}"
        );
    }
    for query in [
        "SELECT MD5()",
        "SELECT SHA1('a','b')",
        "SELECT SHA2('a')",
        "SELECT SHA2('a',TRUE)",
        "SELECT SHA2('a',1=1)",
        "SELECT SHA2('a',DATE '2024-01-01')",
        "SELECT SHA2('a','256.0')",
        "SELECT SHA2('a',18446744073709551615)",
        "SELECT SHA2('a',1e50)",
        "SELECT SHA2('a',BINARY '256')",
        "SELECT SHA2(NULL,'bad')",
        "SELECT MD5(CAST('{}' AS JSON))",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn digest_binary_prepared_dml_and_aggregate_paths_preserve_atomicity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE digests(id INT PRIMARY KEY,b BLOB,n INT,h VARCHAR(128))",
    );
    sql(
        &mut s,
        "INSERT INTO digests VALUES(1,X'00ff80',256,MD5('abc')),(2,NULL,224,NULL)",
    );
    let q = "SELECT MD5(b),SHA1(b),SHA2(b,?),h FROM digests WHERE id=?";
    assert_eq!(s.execute(q, &[], true).unwrap().parameters, 2);
    let r = s
        .execute(q, &[Cell::Int(256), Cell::Int(1)], false)
        .unwrap();
    assert_eq!(r.rows[0][0], text("4fd64cb80c3f86e1e9d0f559af8b370f"));
    assert_ne!(r.rows[0][0], sql(&mut s, "SELECT MD5('')").rows[0][0]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT MAX(MD5(b)) FROM digests WHERE SHA2(b,n) IS NOT NULL"
        )
        .rows,
        vec![vec![r.rows[0][0].clone()]]
    );
    let before = sql(&mut s, "SELECT h FROM digests ORDER BY id").rows;
    assert!(
        s.execute(
            "UPDATE digests SET h=SHA2(b,IF(id=1,'256','bad'))",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT h FROM digests ORDER BY id").rows,
        before
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE digests SET h=SHA1(b)");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT h FROM digests ORDER BY id").rows,
        before
    );
    for function in ["MD5(b)", "SHA(b)", "SHA1(b)", "SHA2(b,n)"] {
        assert!(
            s.execute(
                &format!("CREATE VIEW digest_view AS SELECT {function} FROM digests"),
                &[],
                false
            )
            .is_err()
        );
    }
}

#[test]
fn digest_budget_accepts_boundary_and_rejects_larger_input() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let value = Cell::Binary(vec![b'a'; 4 * 1024 * 1024]);
    assert_eq!(
        s.execute("SELECT MD5(?)", &[value], false).unwrap().rows,
        vec![vec![text("bdbcf02ee0aa977795a79d25fcfdccb1")]]
    );
    let value = Cell::Binary(vec![b'a'; 4 * 1024 * 1024 + 1]);
    assert_eq!(
        s.execute("SELECT SHA2(?,256)", &[value], false)
            .unwrap_err()
            .message,
        "digest input exceeds 4 MiB"
    );
}
