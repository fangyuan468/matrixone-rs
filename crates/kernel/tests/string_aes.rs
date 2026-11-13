mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn aes_matches_pinned_vectors_and_keeps_blob_results() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let r = sql(
        &mut s,
        "SELECT HEX(AES_ENCRYPT('','')),AES_DECRYPT(X'0143db63ee66b0cdff9f69917680151e',''),AES_ENCRYPT(NULL,'k'),AES_DECRYPT(X'00','k'),AES_DECRYPT(X'','k')",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text("0143DB63EE66B0CDFF9F69917680151E"),
            Cell::Binary(vec![]),
            Cell::Null,
            Cell::Null,
            Cell::Null
        ]]
    );
    assert!(r.columns[1..].iter().all(|c| c.kind == "blob"));
    assert_eq!(
        sql(
            &mut s,
            "SELECT HEX(AES_ENCRYPT('MatrixOne数据库',X'000102030405060708090a0b0c0d0e0f10'))"
        )
        .rows,
        vec![vec![text(
            "128B2F92D46DA5FD8B779BF1025AE90910D8DAD0AFFAD9C4021B078F90E62196"
        )]]
    );
    sql(&mut s, "SET block_encryption_mode='aes-256-cbc'");
    assert_eq!(sql(&mut s, "SELECT HEX(AES_ENCRYPT('Hello World',X'000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20',X'000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f'))").rows, vec![vec![text("AE95F4F099F92525D69A8CCECDA83989")]]);
    // Fixed MO unpadding accepts 32 trailing 0x20 bytes, not just one block.
    assert_eq!(sql(&mut s, "SELECT AES_DECRYPT(X'6afef6729066f07e532bbcf7d150387d8fbe128bbcb569f067d3496238872805','k',X'00000000000000000000000000000000')").rows, vec![vec![Cell::Binary(vec![])]]);
    sql(&mut s, "SET block_encryption_mode=DEFAULT");
    assert_eq!(sql(&mut s, "SELECT AES_DECRYPT(X'f669569689f94f451fc06fcc2e56a83ff669569689f94f451fc06fcc2e56a83f','k')").rows, vec![vec![Cell::Binary(vec![])]]);
}

#[test]
fn aes_converts_typed_values_preserves_raw_bytes_and_null_rules() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (expr, expected) in [
        ("TRUE", "1"),
        ("18446744073709551615", "18446744073709551615"),
        ("CAST(1.20 AS DECIMAL(10,2))", "1.20"),
        ("DATE '2024-01-02'", "2024-01-02"),
    ] {
        assert_eq!(
            sql(
                &mut s,
                &format!("SELECT AES_DECRYPT(AES_ENCRYPT({expr},123),123)")
            )
            .rows,
            vec![vec![Cell::Binary(expected.as_bytes().to_vec())]]
        );
    }
    assert_eq!(sql(&mut s, "SELECT AES_ENCRYPT('x',NULL),AES_DECRYPT(NULL,'k'),AES_ENCRYPT('x','k',NULL)=AES_ENCRYPT('x','k'),AES_ENCRYPT('x','k','')=AES_ENCRYPT('x','k'),AES_DECRYPT(AES_ENCRYPT('text','key1'),'key2')").rows, vec![vec![Cell::Null,Cell::Null,Cell::Int(1),Cell::Int(1),Cell::Null]]);
    let query = "SELECT AES_DECRYPT(AES_ENCRYPT(?,?),?)";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    let raw = vec![0, 255, 192, 128, 13, 10];
    let key = Cell::Binary(vec![0, 255, 128]);
    assert_eq!(
        s.execute(query, &[Cell::Binary(raw.clone()), key.clone(), key], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Binary(raw)]]
    );
    for q in [
        "SELECT AES_ENCRYPT('x')",
        "SELECT AES_DECRYPT('x','k','iv','extra')",
        "SELECT AES_ENCRYPT(CAST('{}' AS JSON),'k')",
        "SELECT AES_DECRYPT('x',CAST('{}' AS JSON))",
        "SELECT AES_ENCRYPT('x','k',CAST('{}' AS JSON))",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn aes_session_modes_are_isolated_and_rebound_on_execute() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let mut other = fixture.session();
    let query = "SELECT AES_DECRYPT(AES_ENCRYPT('x','k','0123456789abcdef'),'k','0123456789abcdef'),AES_ENCRYPT('x','k')";
    assert_eq!(s.execute(query, &[], true).unwrap().columns[0].kind, "blob");
    sql(&mut s, "SET @@session.block_encryption_mode='AES-256-CBC'");
    assert_eq!(sql(&mut s, query).rows[0][1], Cell::Null);
    assert_ne!(sql(&mut other, query).rows[0][1], Cell::Null);
    assert_eq!(
        sql(
            &mut s,
            "SELECT @@block_encryption_mode,@@session.block_encryption_mode"
        )
        .rows,
        vec![vec![text("AES-256-CBC"), text("AES-256-CBC")]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT AES_ENCRYPT('x','k'),AES_ENCRYPT('x','k',NULL),AES_DECRYPT(X'00','k','short')"
        )
        .rows,
        vec![vec![Cell::Null; 3]]
    );
    for q in [
        "SET GLOBAL block_encryption_mode='aes-128-ecb'",
        "SET @@global.block_encryption_mode='aes-128-ecb'",
        "SELECT @@global.block_encryption_mode",
        "SET block_encryption_mode=1",
        "SET block_encryption_mode=NULL",
        "SET block_encryption_mode=CONCAT('aes-','128-ecb')",
        "SET block_encryption_mode='x',time_zone='UTC'",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
    assert!(
        s.execute("SET block_encryption_mode=?", &[text("aes-128-ecb")], false)
            .is_err()
    );
    assert!(
        s.execute("SET block_encryption_mode='x'", &[], true)
            .is_err()
    );
    for mode in ["aes-192-cbc", "invalid", " aes-128-ecb"] {
        sql(
            &mut s,
            &format!("SET SESSION block_encryption_mode='{mode}'"),
        );
        assert_eq!(sql(&mut s, query).rows, vec![vec![Cell::Null; 2]]);
    }
    sql(&mut s, "SET LOCAL block_encryption_mode=''");
    assert_ne!(sql(&mut s, query).rows[0][1], Cell::Null);
    sql(&mut s, "SET @@block_encryption_mode=DEFAULT");
    assert_eq!(
        sql(&mut s, "SELECT @@block_encryption_mode").rows,
        vec![vec![text("aes-128-ecb")]]
    );
}

#[test]
fn aes_dml_failure_is_atomic_and_new_persistent_views_are_rejected() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE cipher(id INT,b BLOB,v VARCHAR(5))");
    sql(
        &mut s,
        "INSERT INTO cipher VALUES(1,AES_ENCRYPT('Hello','k'),'old'),(2,AES_ENCRYPT('World!','k'),'old')",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM cipher WHERE AES_DECRYPT(b,'k')='Hello'"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        s.execute("UPDATE cipher SET v=AES_DECRYPT(b,'k')", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM cipher ORDER BY id").rows,
        vec![vec![text("old")]; 2]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE cipher SET b=AES_ENCRYPT('new','k')");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT AES_DECRYPT(b,'k') FROM cipher ORDER BY id").rows,
        vec![
            vec![Cell::Binary(b"Hello".to_vec())],
            vec![Cell::Binary(b"World!".to_vec())]
        ]
    );
    for name in ["AES_ENCRYPT", "AES_DECRYPT"] {
        assert!(
            s.execute(
                &format!("CREATE VIEW cv AS SELECT {name}(b,'k') FROM cipher"),
                &[],
                false
            )
            .is_err()
        );
    }
}

#[test]
fn aes_bounds_padding_input_key_iv_and_cancellation() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let limit = 4 * 1024 * 1024;
    let bytes = vec![0u8; limit - 16];
    let r = s
        .execute(
            "SELECT LENGTH(AES_ENCRYPT(?,?)),MD5(AES_DECRYPT(AES_ENCRYPT(?,?),?))",
            &[
                Cell::Binary(bytes.clone()),
                text("k"),
                Cell::Binary(bytes.clone()),
                text("k"),
                text("k"),
            ],
            false,
        )
        .unwrap();
    assert_eq!(r.rows[0][0], Cell::Int(limit as i64));
    let expected = s
        .execute("SELECT MD5(?)", &[Cell::Binary(bytes)], false)
        .unwrap();
    assert_eq!(r.rows[0][1], expected.rows[0][0]);
    for name in ["AES_ENCRYPT", "AES_DECRYPT"] {
        for args in [
            [Cell::Binary(vec![0; limit + 1]), text("k"), text("")],
            [text("x"), Cell::Binary(vec![0; limit + 1]), text("")],
            [text("x"), text("k"), Cell::Binary(vec![0; limit + 1])],
        ] {
            assert_eq!(
                s.execute(&format!("SELECT {name}(?,?,?)"), &args, false)
                    .unwrap_err()
                    .message,
                "AES input, key or IV exceeds 4 MiB"
            );
        }
    }
    assert_eq!(
        s.execute(
            "SELECT LENGTH(AES_ENCRYPT(?,'k'))",
            &[Cell::Binary(vec![0; limit])],
            false
        )
        .unwrap_err()
        .message,
        "AES output exceeds 4 MiB"
    );
    s.cancel.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        s.execute("SELECT AES_ENCRYPT('x','k')", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    s.cancel.store(false, std::sync::atomic::Ordering::Release);
    assert!(s.execute("SELECT AES_ENCRYPT('x','k')", &[], false).is_ok());
}
