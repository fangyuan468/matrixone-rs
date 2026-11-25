mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn bytes(value: &[u8]) -> Cell {
    Cell::Binary(value.to_vec())
}

#[test]
fn bit_literals_preserve_width_bytes_and_numeric_context() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT HEX(b'1101100'),HEX(0b1101100),HEX(B'000000001'),HEX(0b000000001),OCTET_LENGTH(b''),REPEAT(b'1111111100000000',2),CAST(b'11111111' AS SIGNED),CAST(b'1111111111111111111111111111111111111111111111111111111111111111' AS UNSIGNED),1 IN (b'1',b'10'),b'101' ^ 3",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("6C".into()),
            Cell::Text("6C".into()),
            Cell::Text("0001".into()),
            Cell::Text("0001".into()),
            Cell::Int(0),
            bytes(&[255, 0, 255, 0]),
            Cell::Int(255),
            Cell::UInt(u64::MAX),
            Cell::Int(1),
            Cell::Int(6)
        ]]
    );
    assert_eq!(result.columns[0].name, "HEX(0b1101100)");
    sql(&mut s, "CREATE TABLE bits(b VARBINARY(8))");
    sql(
        &mut s,
        "INSERT INTO bits VALUES(b'1111111100000000'),(0b000000001)",
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM bits ORDER BY b").rows,
        vec![vec![bytes(&[0, 1])], vec![bytes(&[255, 0])]]
    );
    for statement in [
        "SELECT b'102'",
        "SELECT 0b102",
        "SELECT b'1 0'",
        "SELECT CAST(b'' AS SIGNED)",
        "SELECT CAST(b'1111111111111111111111111111111111111111111111111111111111111111' AS SIGNED)",
        "CREATE VIEW bit_view AS SELECT b'1' AS b",
        "CREATE VIEW bit_view AS SELECT 0b1 AS b",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn introduced_binary_literals_preserve_bytes_and_numeric_positions() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        r#"SELECT HEX(_binary 'a\0b'),HEX(_binary "c\nd"),HEX(_BINARY X'00ff80'),OCTET_LENGTH(_binary '客'),_binary '2'+1"#,
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("610062".into()),
            Cell::Text("630A64".into()),
            Cell::Text("00FF80".into()),
            Cell::Int(3),
            Cell::Int(51),
        ]]
    );
    sql(&mut s, "CREATE TABLE introduced(n INT,b BLOB)");
    sql(
        &mut s,
        r"INSERT INTO introduced SELECT _binary X'03',_binary 'first'",
    );
    sql(
        &mut s,
        r#"UPDATE introduced SET b=_binary 'a\0\n\r\Z\'\"\\b' WHERE n=3"#,
    );
    assert_eq!(
        sql(&mut s, "SELECT n,b FROM introduced").rows,
        vec![vec![
            Cell::Int(3),
            bytes(&[b'a', 0, b'\n', b'\r', 0x1a, b'\'', b'"', b'\\', b'b'])
        ]]
    );
    for statement in [
        "SELECT _utf8mb4 'text'",
        "SELECT _binary X'0'",
        "SELECT _binary B'1'",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn byte_literals_convert_only_in_numeric_positions() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(
        sql(
            &mut s,
            "SELECT REPEAT('a',0b10),LPAD('a',b'11','x'),RPAD('a',X'03','x'),SPACE((b'10')),SUBSTRING('abcd',0b10,b'10'),LEFT('abcd',b'10'),RIGHT('abcd',X'02'),SPLIT_PART('a,b,c',',',b'10'),OCT(b'1010'),HEX(b'1010'),LENGTH(b'000000001')",
        ).rows,
        vec![vec![
            Cell::Text("aa".into()), Cell::Text("xxa".into()), Cell::Text("axx".into()),
            Cell::Text("  ".into()), Cell::Text("bc".into()), Cell::Text("ab".into()),
            Cell::Text("cd".into()), Cell::Text("b".into()), Cell::Decimal("12".into()),
            Cell::Text("0A".into()), Cell::Int(2),
        ]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT HEX(b'000000001'+X'ff'),HEX(b''+'a'),HEX('a'+b'1')"
        )
        .rows,
        vec![vec![
            Cell::Text("0001FF".into()),
            Cell::Text("61".into()),
            Cell::Text("6101".into())
        ]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT 0b10+3,b'11'*2,X'09'-1,0b100/2,0b101 DIV 2,0b101%2,-b'11',+b'11'"
        )
        .rows,
        vec![vec![
            Cell::Int(5),
            Cell::Int(6),
            Cell::Int(8),
            Cell::Float(2.0),
            Cell::Int(2),
            Cell::Int(1),
            Cell::Int(-3),
            Cell::Int(3)
        ]]
    );
    sql(
        &mut s,
        "CREATE TABLE numbers(n TINYINT DEFAULT 0b11,u BIGINT UNSIGNED DEFAULT b'101')",
    );
    sql(&mut s, "INSERT INTO numbers(n) VALUES(0b10)");
    sql(&mut s, "INSERT INTO numbers(u) VALUES(6)");
    sql(&mut s, "INSERT INTO numbers SELECT b'11',X'ff'");
    sql(&mut s, "UPDATE numbers SET n=b'100' WHERE u=5");
    assert_eq!(
        sql(&mut s, "SELECT n,u FROM numbers ORDER BY u").rows,
        vec![
            vec![Cell::Int(4), Cell::UInt(5)],
            vec![Cell::Int(3), Cell::UInt(6)],
            vec![Cell::Int(3), Cell::UInt(255)]
        ]
    );
    assert!(
        s.execute(
            "INSERT INTO numbers VALUES(1,1),(b'11111111',2)",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM numbers").rows,
        vec![vec![Cell::Int(3)]]
    );
    sql(&mut s, "CREATE TABLE raw_bytes(b VARBINARY(8))");
    sql(&mut s, "INSERT INTO raw_bytes VALUES(b'10')");
    for statement in [
        "SELECT REPEAT('a',b) FROM raw_bytes",
        "SELECT OCT(b) FROM raw_bytes",
        "SELECT b+1 FROM raw_bytes",
        "INSERT INTO numbers SELECT b,1 FROM raw_bytes",
        "SELECT REPEAT('a',b'') FROM raw_bytes WHERE 1=0",
        "SET @bad=SPACE(b'')",
        "CREATE VIEW bit_math AS SELECT X'02'+1 AS n",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "INSERT INTO numbers(u) VALUES(7)");
    assert_eq!(
        sql(&mut s, "SELECT n FROM numbers WHERE u=7").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn temporal_literals_share_functions_conversion_precision_and_session_zone() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "SET time_zone='+08:00'");
    let result = sql(
        &mut s,
        "SELECT CAST(DATE '2024-02-29' AS BINARY(10)),CAST(TIMESTAMP \"2024-02-29 12:34:56\" AS BINARY(6)),CAST(TIME '12:34:56.123456' AS BINARY(8)),REPEAT(DATE('2024-02-29 23:59:59'),2),TIMESTAMP '2024-02-29 12:34:56',TIME(123456),DATE(NULL)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            bytes(b"2024-02-29"),
            bytes(b"2024-0"),
            bytes(b"12:34:56"),
            Cell::Text("2024-02-292024-02-29".into()),
            Cell::Timestamp("2024-02-29 12:34:56.000000".into()),
            Cell::Time(45_296_000_000),
            Cell::Null
        ]]
    );
    assert_eq!(
        result.columns[0].name,
        "cast(date(2024-02-29) as binary(10))"
    );
    assert_eq!(
        s.execute(
            "SELECT CAST(TIMESTAMP(?) AS BINARY(19))",
            &[Cell::Text("2024-02-29 12:34:56".into())],
            false
        )
        .unwrap()
        .rows,
        vec![vec![bytes(b"2024-02-29 12:34:56")]]
    );
    sql(&mut s, "CREATE TABLE temporal_bytes(b BINARY(19))");
    sql(
        &mut s,
        "INSERT INTO temporal_bytes VALUES(TIMESTAMP '2024-02-29 12:34:56')",
    );
    assert!(
        s.execute(
            "INSERT INTO temporal_bytes VALUES(TIMESTAMP '2024-03-01'),(TIMESTAMP '2023-02-29')",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM temporal_bytes").rows,
        vec![vec![bytes(b"2024-02-29 12:34:56")]]
    );
    sql(&mut s, "CREATE TABLE instants(ts TIMESTAMP(6))");
    sql(
        &mut s,
        "INSERT INTO instants VALUES(TIMESTAMP '2024-02-29 12:34:56.123456')",
    );
    sql(&mut s, "SET time_zone='+00:00'");
    assert_eq!(
        sql(&mut s, "SELECT ts FROM instants").rows,
        vec![vec![Cell::Timestamp("2024-02-29 04:34:56.123456".into())]]
    );
    for statement in [
        "SELECT DATE '2023-02-29'",
        "SELECT TIME '12:99:00'",
        "SELECT TIMESTAMP 'bad'",
        "SELECT DATE()",
        "SELECT TIME('12:34:56','extra')",
        "SET @bad=TIMESTAMP(1)",
        "CREATE VIEW tv AS SELECT DATE '2024-02-29' AS d",
        "CREATE VIEW tv AS SELECT TIMESTAMP('2024-02-29') AS t",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    physical::format_version(&fixture.path)
}

#[test]
fn binary_columns_preserve_bytes_defaults_indexes_and_restart() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,b BINARY(2) UNIQUE,v VARBINARY(4),z BLOB DEFAULT X'00ff')",
    );
    sql(
        &mut s,
        "INSERT INTO t(id,b,v) VALUES(1,'6',X'ff0080'),(2,'时',X''),(3,NULL,NULL)",
    );
    let expected = vec![
        vec![bytes(b"6\0"), bytes(&[255, 0, 128]), bytes(&[0, 255])],
        vec![bytes("时".as_bytes()), bytes(b""), bytes(&[0, 255])],
        vec![Cell::Null, Cell::Null, bytes(&[0, 255])],
    ];
    assert_eq!(
        sql(&mut s, "SELECT b,v,z FROM t ORDER BY id").rows,
        expected
    );
    assert_eq!(sql(&mut s, "SELECT id FROM t WHERE b='6'").rows.len(), 0);
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE b=X'3600'").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT b,COUNT(*) FROM t GROUP BY b ORDER BY b")
            .rows
            .len(),
        3
    );
    assert_eq!(
        sql(&mut s, "SELECT MIN(b),MAX(b) FROM t").rows,
        vec![vec![bytes(b"6\0"), bytes("时".as_bytes())]]
    );
    for statement in [
        "INSERT INTO t VALUES(4,'6',NULL,NULL)",
        "INSERT INTO t VALUES(4,'ab',NULL,NULL),(5,'abc',NULL,NULL)",
        "UPDATE t SET b='toolong' WHERE id=1",
        "CREATE INDEX bad ON t(z)",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut s, "CREATE TABLE binary_primary(b BINARY PRIMARY KEY)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET b='ab',v=X'ff' WHERE id=1");
    sql(&mut s, "ROLLBACK");
    sql(
        &mut s,
        "ALTER TABLE t ADD COLUMN extra BINARY(3) DEFAULT X'ff' FIRST",
    );
    sql(&mut s, "CREATE VIEW bv AS SELECT b,v,z FROM t");
    assert_eq!(
        sql(&mut s, "SELECT extra FROM t WHERE id=1").rows,
        vec![vec![bytes(&[255, 0, 0])]]
    );
    drop(s);
    assert_eq!(version(&mut fixture), 67);
    let engine = Engine::open(&fixture.path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT b,v,z FROM bv ORDER BY b").rows,
        vec![
            expected[2].clone(),
            expected[0].clone(),
            expected[1].clone()
        ]
    );
    assert_eq!(
        s.execute("INSERT INTO t(id,b) VALUES(4,'6')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT b,v,z FROM t ORDER BY id").rows,
        expected
    );
}

#[test]
fn string_casts_and_binary_functions_use_typed_conversion_and_byte_boundaries() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT CAST('时' AS BINARY(2)),CAST('a' AS BINARY(3)),CAST('时' AS VARBINARY(1)),CAST('abc' AS BINARY),CAST(X'ff00' AS TEXT)").rows,
        vec![vec![bytes(&[0xe6,0x97]),bytes(b"a\0\0"),bytes("时".as_bytes()),bytes(b"abc"),bytes(&[255,0])]]);
    assert_eq!(sql(&mut s, "SELECT REPEAT(X'ff00',2),CONCAT(X'ff','a'),TRIM(X'00' FROM X'00ff00'),SPLIT_PART(X'ff00ff',X'00',2),CHAR_LENGTH(X'e697'),OCTET_LENGTH(X'e697'),RPAD(X'e697',3,'x')").rows,
        vec![vec![bytes(&[255,0,255,0]),bytes(&[255,b'a']),bytes(&[255]),bytes(&[255]),Cell::UInt(2),Cell::Int(2),Cell::Text("��x".into())]]);
    assert_eq!(sql(&mut s,"SELECT CAST(1.2300 AS TEXT),BINARY(1.2300),BINARY(CAST('01:02:03.120' AS TIME(3))),OCTET_LENGTH(BINARY(REPEAT('你',100)))").rows,
        vec![vec![Cell::Text("1.2300".into()),bytes(b"1.2300"),bytes(b"01:02:03.120"),Cell::Int(255)]]);
    sql(&mut s, "CREATE TABLE t(v VARBINARY(2))");
    sql(&mut s, "INSERT INTO t VALUES(X'ff'),(X'00'),(NULL)");
    assert_eq!(
        sql(
            &mut s,
            "SELECT GROUP_CONCAT(v SEPARATOR ':'),REPEAT(GROUP_CONCAT(v),2) FROM t"
        )
        .rows,
        vec![vec![
            bytes(&[255, b':', 0]),
            bytes(&[255, b',', 0, 255, b',', 0])
        ]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT COALESCE(NULL,v),IFNULL(v,NULL) FROM t WHERE v=X'ff'"
        )
        .rows,
        vec![vec![bytes(&[255]), bytes(&[255])]]
    );
    assert_eq!(
        sql(&mut s, "SELECT CAST(0.1+0.2 AS TEXT),BINARY(0.1+0.2)").rows,
        vec![vec![Cell::Text("0.3".into()), bytes(b"0.3")]]
    );
    sql(&mut s, "SET @b=BINARY(0.1+0.2)");
    sql(
        &mut s,
        "PREPARE echo_b FROM 'SELECT CAST(? AS VARBINARY(8))'",
    );
    assert_eq!(
        sql(&mut s, "EXECUTE echo_b USING @b").rows,
        vec![vec![bytes(b"0.3")]]
    );
    for statement in [
        "CREATE VIEW bad AS SELECT CAST(v AS TEXT) FROM t",
        "CREATE VIEW bad AS SELECT CAST('x' AS CHAR(2)) FROM t",
        "SELECT CAST('too long' AS CHAR(2))",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn binary_insert_select_preserves_source_precision_and_failed_batch_atomicity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE source(id INT PRIMARY KEY,f FLOAT,d DATETIME(3),n DECIMAL(10,3))",
    );
    sql(
        &mut s,
        "INSERT INTO source VALUES(1,1.25,'2024-02-29 12:34:56.123',1.230)",
    );
    sql(
        &mut s,
        "CREATE TABLE sink(f VARBINARY(32),d BINARY(24),n BLOB)",
    );
    sql(&mut s, "INSERT INTO sink SELECT f,d,n FROM source");
    assert_eq!(
        sql(&mut s, "SELECT * FROM sink").rows,
        vec![vec![
            bytes(b"1.25"),
            bytes(b"2024-02-29 12:34:56.123\0"),
            bytes(b"1.230")
        ]]
    );
    sql(&mut s, "CREATE TABLE tiny(v BINARY(1))");
    assert!(
        s.execute("INSERT INTO tiny SELECT n FROM source", &[], false)
            .is_err()
    );
    assert!(
        s.execute(
            "INSERT INTO tiny SELECT CAST('[1]' AS VECF32(1)) FROM source WHERE id=0",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM tiny").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn unsigned_string_lengths_assign_to_checked_integer_columns() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,n TINYINT,b BLOB)",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,CHAR_LENGTH('你'),'abc')");
    sql(&mut s, "INSERT INTO t SELECT 2,CHAR_LENGTH('你好'),X'00ff'");
    sql(&mut s, "UPDATE t SET n=CHAR_LENGTH('abc') WHERE id=1");
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(3), bytes(b"abc")],
        vec![Cell::Int(2), Cell::Int(2), bytes(&[0, 255])],
    ];
    for statement in [
        "INSERT INTO t VALUES(3,CHAR_LENGTH('a'),'ok'),(4,CAST(128 AS UNSIGNED),'bad')",
        "UPDATE t SET n=CAST(18446744073709551615 AS UNSIGNED)",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1690,
            "{statement}"
        );
        assert_eq!(sql(&mut s, "SELECT * FROM t ORDER BY id").rows, expected);
    }
    sql(
        &mut s,
        "CREATE TABLE widths(i INT,b BIGINT,u TINYINT UNSIGNED)",
    );
    sql(
        &mut s,
        "INSERT INTO widths SELECT CHAR_LENGTH('你好'),CAST(9223372036854775807 AS UNSIGNED),CAST(255 AS UNSIGNED)",
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM widths").rows,
        vec![vec![Cell::Int(2), Cell::Int(i64::MAX), Cell::Int(255)]]
    );
    for statement in [
        "INSERT INTO widths SELECT CAST(2147483648 AS UNSIGNED),0,0",
        "INSERT INTO widths SELECT 0,CAST(9223372036854775808 AS UNSIGNED),0",
        "INSERT INTO widths SELECT 0,0,CAST(256 AS UNSIGNED)",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1690,
            "{statement}"
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM widths").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn unsigned_length_arithmetic_checks_range_nulls_grouping_and_failed_writes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT CHAR_LENGTH('你好')+CHAR_LENGTH('再见'),CHAR_LENGTH('你好')*CHAR_LENGTH('ab'),CHAR_LENGTH('你好')-CHAR_LENGTH('a'),CHAR_LENGTH(NULL)+CHAR_LENGTH('a'),CHAR_LENGTH('你好')+CAST(3 AS INT)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::UInt(4),
            Cell::UInt(4),
            Cell::UInt(1),
            Cell::Null,
            Cell::UInt(5)
        ]]
    );
    assert_eq!(result.columns[0].kind, "uint64");
    sql(
        &mut s,
        "CREATE TABLE lengths(id INT PRIMARY KEY,u BIGINT UNSIGNED)",
    );
    sql(
        &mut s,
        "INSERT INTO lengths SELECT 1,CHAR_LENGTH('你好')+CHAR_LENGTH('a')",
    );
    sql(&mut s, "INSERT INTO lengths VALUES(2,18446744073709551615)");
    assert_eq!(
        sql(
            &mut s,
            "SELECT CHAR_LENGTH('a')+SUM(u) FROM lengths WHERE id=1"
        )
        .rows,
        vec![vec![Cell::UInt(4)]]
    );
    assert_eq!(
        s.execute(
            "SELECT CHAR_LENGTH(?)+CHAR_LENGTH(?)",
            &[Cell::Text("你好".into()), Cell::Text("ab".into())],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::UInt(4)]]
    );
    for statement in [
        "SELECT CAST(18446744073709551615 AS UNSIGNED)+CHAR_LENGTH('a')",
        "SELECT CHAR_LENGTH('a')-CHAR_LENGTH('ab')",
        "SELECT CAST(18446744073709551615 AS UNSIGNED)*CHAR_LENGTH('ab')",
        "SELECT CHAR_LENGTH('a')+CAST(-1 AS INT)",
        "UPDATE lengths SET u=u+CHAR_LENGTH('a')",
        "INSERT INTO lengths VALUES(3,CHAR_LENGTH('a')),(4,CHAR_LENGTH('')-CHAR_LENGTH('a'))",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1690,
            "{statement}"
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT u FROM lengths ORDER BY id").rows,
        vec![vec![Cell::UInt(3)], vec![Cell::UInt(u64::MAX)]]
    );
    for statement in [
        "SELECT CHAR_LENGTH('a')+1", // MO requires DECIMAL128 for BIGINT mixing.
        "SELECT CHAR_LENGTH('a')/CHAR_LENGTH('b')",
        "SET @x=CHAR_LENGTH('a')+1",
        "CREATE VIEW length_view AS SELECT u+u AS u FROM lengths",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn binary_hex_and_utf8_like_compose_with_columns_parameters_and_writes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s,"SELECT HEX(X'00ff80'),HEX('你好'),HEX(-1),HEX(CAST(18446744073709551615 AS UNSIGNED)),HEX(2.5),HEX(CAST(2.5 AS DOUBLE)),HEX(NULL)").rows,
        vec![vec![Cell::Text("00FF80".into()),Cell::Text("E4BDA0E5A5BD".into()),Cell::Text("FFFFFFFFFFFFFFFF".into()),Cell::Text("FFFFFFFFFFFFFFFF".into()),Cell::Text("3".into()),Cell::Text("3".into()),Cell::Null]]);
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,b BLOB)");
    sql(
        &mut s,
        r"INSERT INTO t VALUES(1,'ab_def'),(2,'abc\0'),(3,NULL)",
    );
    assert_eq!(
        sql(&mut s, r"SELECT HEX(b) FROM t WHERE b LIKE 'ab\_def'").rows,
        vec![vec![Cell::Text("61625F646566".into())]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM t WHERE b LIKE X'616225' ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        s.execute(
            "SELECT HEX(b) FROM t WHERE b LIKE ?",
            &[bytes(b"ab_def")],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Text("61625F646566".into())]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT X'00' LIKE X'5f',NULL LIKE X'ff',X'416243' ILIKE 'a_c'"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Null, Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "UPDATE t SET b=CONCAT(b,'!') WHERE b NOT LIKE '%def'"
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT HEX(b) FROM t WHERE id=2").rows,
        vec![vec![Cell::Text("6162630021".into())]]
    );
    assert_eq!(
        sql(&mut s, "SELECT HEX(0.1+0.2)").rows,
        vec![vec![Cell::Text("0".into())]]
    );
    sql(&mut s, "SET @h=HEX(0.1+0.2)");
    sql(&mut s, "PREPARE echo_h FROM 'SELECT CAST(? AS VARCHAR(8))'");
    assert_eq!(
        sql(&mut s, "EXECUTE echo_h USING @h").rows,
        vec![vec![Cell::Text("0".into())]]
    );
    for statement in [
        "SELECT X'ff' LIKE '%'",
        "SELECT 'a' LIKE X'ff'",
        "SELECT HEX()",
        "SELECT HEX(1,2)",
        "CREATE VIEW bad AS SELECT HEX(b) FROM t",
        "CREATE VIEW bad AS SELECT b FROM t WHERE b LIKE '%'",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    let parts = std::iter::repeat_n("REPEAT('a',65535)", 33)
        .collect::<Vec<_>>()
        .join(",");
    assert!(
        s.execute(&format!("SELECT HEX(CONCAT({parts}))"), &[], false)
            .is_err()
    );
}

#[test]
fn binary_format_gate_ignores_failed_noop_and_rolled_back_ddl_and_never_decreases() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE existing(id INT)");
    sql(&mut s, "CREATE TABLE IF NOT EXISTS existing(b BLOB)");
    for statement in [
        "CREATE TABLE bad(b BINARY(256))",
        "CREATE TABLE bad(b VARBINARY(65536))",
        "CREATE TABLE bad(b BLOB UNIQUE)",
        "ALTER TABLE existing ADD COLUMN id BINARY",
        "CREATE TABLE bad(b BINARY(1) DEFAULT 'ab')",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut s, "SET autocommit=0");
    sql(&mut s, "ALTER TABLE existing ADD COLUMN b BINARY");
    sql(&mut s, "ROLLBACK");
    drop(s);
    assert_eq!(version(&mut f), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "ALTER TABLE existing ADD COLUMN b VARBINARY(2)");
    sql(&mut s, "CREATE VIEW bv AS SELECT b FROM existing");
    sql(&mut s, "DROP VIEW bv");
    sql(&mut s, "DROP TABLE existing");
    drop(s);
    assert_eq!(version(&mut f), 67);
    assert!(Engine::open(&f.path).is_ok());
}

#[test]
fn binary_schema_with_downgraded_format_is_rejected() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(b BINARY(2))");
    drop(s);
    f.engine.take();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        common::downgrade_v67_metadata(&tx, 60);
        tx.commit().unwrap();
    }
    #[cfg(feature = "rocks-sql")]
    physical::downgrade_v67_metadata(&f.path, 60);
    let error = match Engine::open(&f.path) {
        Ok(_) => panic!("binary schema with v60 format must be rejected"),
        Err(error) => error,
    };
    assert!(
        error
            .message
            .contains("binary schema requires storage format v61"),
        "{error:?}"
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v60 reader"]
fn v60_reader_refuses_binary_columns_and_views() {
    for statement in [
        "CREATE TABLE t(b BINARY(2))",
        "ALTER TABLE existing ADD COLUMN b BLOB",
        "CREATE TABLE t(b VARBINARY(3)); CREATE VIEW bv AS SELECT b FROM t",
    ] {
        let mut f = Fixture::new();
        let mut s = f.session();
        sql(&mut s, "CREATE TABLE existing(id INT)");
        for part in statement.split(';') {
            sql(&mut s, part);
        }
        drop(s);
        assert_eq!(version(&mut f), 67);
        let out = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
            .args([
                "serve",
                "--data",
                f.path.to_str().unwrap(),
                "--listen",
                "127.0.0.1:0",
                "--user",
                "fixture",
            ])
            .env("MORS_PASSWORD", "synthetic-test-only")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported storage format"));
    }
}
