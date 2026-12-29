use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

const UUID: &str = "6ccd780c-baba-1026-9564-5b8c656024db";

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn uuid_codecs_enforce_pinned_grammar_without_version_restrictions() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for value in [
        UUID,
        "6CCD780CBABA102695645B8C656024DB",
        "{6CCD780C-BABA-1026-9564-5B8C656024DB}",
        "00000000-0000-0000-0000-000000000000",
        "ffffffff-ffff-ffff-ffff-ffffffffffff",
    ] {
        let r = s
            .execute("SELECT IS_UUID(?)", &[text(value)], false)
            .unwrap();
        assert_eq!(r.rows, vec![vec![Cell::Int(1)]], "{value}");
        assert_eq!(r.columns[0].kind, "boolean");
    }
    for value in [
        format!("urn:uuid:{UUID}"),
        format!(" {UUID}"),
        format!("{UUID} "),
        "{6ccd780cbaba102695645b8c656024db}".into(),
        "6ccd780c_baba-1026-9564-5b8c656024db".into(),
        "6ccd780c-baba-1026-9564-5b8c656024dz".into(),
        "😀".repeat(8),
        String::new(),
    ] {
        assert_eq!(
            s.execute("SELECT IS_UUID(?)", &[text(&value)], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(0)]],
            "{value}"
        );
    }
    assert_eq!(
        s.execute("SELECT IS_UUID(?)", &[Cell::Binary(vec![255; 36])], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn uuid_codecs_preserve_bytes_swap_and_declared_return_types() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let r = sql(
        &mut s,
        &format!(
            "SELECT UUID_TO_BIN('{UUID}'),BIN_TO_UUID(UUID_TO_BIN('{UUID}')),HEX(UUID_TO_BIN('{UUID}',TRUE)),BIN_TO_UUID(UUID_TO_BIN('{UUID}',TRUE),TRUE),BIN_TO_UUID(X'00ff008000ff008000ff008000ff0080')"
        ),
    );
    assert_eq!(r.columns[0].kind, "binary");
    assert_eq!(r.columns[0].length, Some(65535));
    assert_eq!(r.columns[1].kind, "varchar");
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Binary(vec![
                0x6c, 0xcd, 0x78, 0x0c, 0xba, 0xba, 0x10, 0x26, 0x95, 0x64, 0x5b, 0x8c, 0x65, 0x60,
                0x24, 0xdb
            ]),
            text(UUID),
            text("1026BABA6CCD780C95645B8C656024DB"),
            text(UUID),
            text("00ff0080-00ff-0080-00ff-008000ff0080")
        ]]
    );
}

#[test]
fn uuid_codecs_use_nonzero_flags_and_null_precedence() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for flag in [
        "0.4",
        "-0.4",
        "CAST(0.00000000000000000000000000000000000001 AS DECIMAL(38,38))",
        "TRUE",
        "18446744073709551615",
        "' 0.4 '",
        "'NaN'",
        "'-Infinity'",
        "X'312e30'",
    ] {
        assert_eq!(
            sql(&mut s, &format!("SELECT HEX(UUID_TO_BIN('{UUID}',{flag}))")).rows,
            vec![vec![text("1026BABA6CCD780C95645B8C656024DB")]],
            "{flag}"
        );
    }
    for flag in ["0", "-0.0", "FALSE", "'1e-9999'", "'\u{0085}0\u{3000}'"] {
        assert_eq!(
            sql(&mut s, &format!("SELECT HEX(UUID_TO_BIN('{UUID}',{flag}))")).rows,
            vec![vec![text("6CCD780CBABA102695645B8C656024DB")]],
            "{flag}"
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT IS_UUID(NULL),UUID_TO_BIN(NULL,'abc'),BIN_TO_UUID(NULL,'abc'),UUID_TO_BIN('bad',NULL),BIN_TO_UUID(X'00',NULL)").rows,
        vec![vec![Cell::Null; 5]]
    );
    for flag in ["1abc", "", "true", "+NaN", "--Inf", "1e9999"] {
        let error = s
            .execute("SELECT UUID_TO_BIN(?,?)", &[text(UUID), text(flag)], false)
            .unwrap_err();
        assert_eq!(error.code, 20301);
        assert_eq!(
            error.message,
            format!("invalid input: '{flag}' cannot be converted into boolean value")
        );
    }
    for flag in ["0x1p0", "1_0"] {
        assert!(
            s.execute("SELECT UUID_TO_BIN(?,?)", &[text(UUID), text(flag)], false)
                .unwrap_err()
                .message
                .contains("not implemented")
        );
    }
}

#[test]
fn uuid_codecs_dml_is_atomic_and_composes_with_filters_and_prepare() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE uuid_values(id INT,u VARCHAR(50),b VARBINARY(16),flag DECIMAL(4,2))",
    );
    sql(
        &mut s,
        &format!("INSERT INTO uuid_values VALUES(1,'{UUID}',NULL,0.4),(2,'bad',NULL,0)"),
    );
    assert!(
        s.execute("UPDATE uuid_values SET b=UUID_TO_BIN(u,flag)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM uuid_values ORDER BY id").rows,
        vec![vec![Cell::Null]; 2]
    );
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "UPDATE uuid_values SET b=UUID_TO_BIN(u,flag) WHERE IS_UUID(u)",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT BIN_TO_UUID(b,flag) FROM uuid_values WHERE IS_UUID(u)"
        )
        .rows,
        vec![vec![text(UUID)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT b FROM uuid_values ORDER BY id").rows,
        vec![vec![Cell::Null]; 2]
    );
    let query = "SELECT BIN_TO_UUID(UUID_TO_BIN(?,?),?)";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    assert_eq!(
        s.execute(
            query,
            &[text(UUID), Cell::Float(-0.4), Cell::Float(0.4)],
            false
        )
        .unwrap()
        .rows,
        vec![vec![text(UUID)]]
    );
    crate::common::check_view_row_error(
        &mut s,
        "CREATE VIEW uuid_view AS SELECT UUID_TO_BIN(u) FROM uuid_values",
        20203,
        "HY000",
        "invalid argument uuid_to_bin, bad value bad",
    );
    for query in [
        "SELECT IS_UUID()",
        "SELECT UUID_TO_BIN('bad',0,1)",
        "SELECT BIN_TO_UUID()",
        "SELECT IS_UUID(CAST('{}' AS JSON))",
        "SELECT UUID_TO_BIN('bad',DATE '2024-01-01')",
        "SELECT IS_UUID(missing) FROM uuid_values WHERE FALSE",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn uuid_codecs_reject_bad_lengths_with_pinned_errors_and_bound_inputs() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for n in [0, 1, 15, 17, 1024] {
        let e = s
            .execute("SELECT BIN_TO_UUID(?)", &[Cell::Binary(vec![0; n])], false)
            .unwrap_err();
        assert_eq!(e.code, 20203);
        assert_eq!(
            e.message,
            format!("invalid argument bin_to_uuid, bad value {n}")
        );
    }
    let e = s
        .execute("SELECT UUID_TO_BIN('bad')", &[], false)
        .unwrap_err();
    assert_eq!(e.message, "invalid argument uuid_to_bin, bad value bad");
    let e = s
        .execute(
            "SELECT IS_UUID(?)",
            &[Cell::Binary(vec![0; 4 * 1024 * 1024 + 1])],
            false,
        )
        .unwrap_err();
    assert_eq!(e.message, "UUID input exceeds 4 MiB");
}
