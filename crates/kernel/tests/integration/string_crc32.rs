use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn crc32_hashes_bytes_with_uint32_metadata_and_strict_types() {
    let f = Fixture::new();
    let mut s = f.session();
    let r = sql(
        &mut s,
        "SELECT CRC32('123456789') AS checksum,CRC32(''),CRC32(NULL),CRC32(X'ff000180'),CRC32('你好世界')",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Int(3421780262),
            Cell::Int(0),
            Cell::Null,
            Cell::Int(199388044),
            Cell::Int(2943555529)
        ]]
    );
    assert!(
        r.columns.iter().all(|c| c.kind == "uint32"),
        "{:?}",
        r.columns
    );
    assert_eq!(r.columns[0].name, "checksum");
    let q = "SELECT CRC32(?)";
    assert_eq!(s.execute(q, &[], true).unwrap().parameters, 1);
    assert_eq!(
        s.execute(q, &[text("123456789")], false).unwrap().rows,
        vec![vec![Cell::Int(3421780262)]]
    );
    crate::common::check_view(&mut s, "CREATE VIEW v AS SELECT CRC32('a')");
    for q in [
        "SELECT CRC32()",
        "SELECT CRC32('a','b')",
        "SELECT CRC32(123)",
        "SELECT CRC32(TRUE)",
        "SELECT CRC32(1.5)",
        "SELECT CRC32(CAST('[1,2]' AS VECF32(2)))",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn crc32_json_uses_bytejson_and_rejects_lost_numeric_provenance() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE crc_json(id INT,j JSON)");
    sql(
        &mut s,
        r#"INSERT INTO crc_json VALUES(1,'{"t1":"a"}'),(2,'{"t1":"b"}'),(3,'{"t1":"c"}'),(4,'null'),(5,NULL)"#,
    );
    assert_eq!(
        sql(&mut s, "SELECT CRC32(j) FROM crc_json ORDER BY id").rows,
        vec![
            vec![Cell::Int(3719146973)],
            vec![Cell::Int(1151663207)],
            vec![Cell::Int(866372849)],
            vec![Cell::Int(1387456365)],
            vec![Cell::Null]
        ]
    );
    sql(&mut s, "INSERT INTO crc_json VALUES(6,'1e2')");
    assert!(
        s.execute("SELECT CRC32(j) FROM crc_json", &[], false)
            .unwrap_err()
            .message
            .contains("numeric JSON")
    );
    for q in [
        "SELECT MD5(j) FROM crc_json",
        "SELECT SUBSTRING(j,1) FROM crc_json",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn crc32_composes_in_dml_and_failed_json_update_is_atomic() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE crc_dml(id INT PRIMARY KEY,s TEXT,j JSON)",
    );
    sql(
        &mut s,
        r#"INSERT INTO crc_dml VALUES(1,'123456789','{"t1":"a"}'),(2,'','2')"#,
    );
    sql(
        &mut s,
        "ALTER TABLE crc_dml ADD COLUMN checksum INT UNSIGNED",
    );
    sql(&mut s, "UPDATE crc_dml SET checksum=CRC32(s)");
    assert_eq!(
        sql(&mut s, "SELECT checksum FROM crc_dml ORDER BY id").rows,
        vec![vec![Cell::Int(3421780262)], vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT SUM(CRC32(s)) FROM crc_dml").rows,
        vec![vec![Cell::UInt(3421780262)]]
    );
    assert!(
        s.execute("UPDATE crc_dml SET checksum=CRC32(j)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT checksum FROM crc_dml ORDER BY id").rows,
        vec![vec![Cell::Int(3421780262)], vec![Cell::Int(0)]]
    );
}

#[test]
fn user_text_reads_are_session_local_dynamic_and_set_is_atomic() {
    let f = Fixture::new();
    let mut s = f.session();
    let mut other = f.session();
    sql(&mut s, "SET @A='123456789',@b=CONCAT(@a,'!')");
    assert_eq!(
        sql(&mut s, "SELECT @a,@b,@missing,CRC32(@A)").rows,
        vec![vec![
            text("123456789"),
            text("123456789!"),
            Cell::Null,
            Cell::Int(3421780262)
        ]]
    );
    let r = sql(&mut s, "SELECT @A");
    assert_eq!(r.columns[0].name, "@A");
    assert_eq!(r.columns[0].kind, "text");
    assert_eq!(sql(&mut other, "SELECT @a").rows, vec![vec![Cell::Null]]);
    sql(&mut s, "PREPARE c FROM 'SELECT CRC32(@a)'");
    sql(&mut s, "SET @a=''");
    assert_eq!(sql(&mut s, "EXECUTE c").rows, vec![vec![Cell::Int(0)]]);
    sql(&mut s, "BEGIN");
    sql(&mut s, "SET @a='x'");
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT @a").rows, vec![vec![text("x")]]);
    assert!(
        s.execute("SET @a='changed',@b=CRC32(1)", &[], false)
            .is_err()
    );
    assert_eq!(sql(&mut s, "SELECT @a").rows, vec![vec![text("x")]]);
    sql(&mut s, "SET @a=NULL");
    assert_eq!(sql(&mut s, "EXECUTE c").rows, vec![vec![Cell::Null]]);
    // EXECUTE USING retains the original value while ordinary reads use text.
    sql(&mut s, "SET @n=42");
    sql(&mut s, "PREPARE n FROM 'SELECT ?+1'");
    assert_eq!(
        sql(&mut s, "EXECUTE n USING @n").rows,
        vec![vec![Cell::Int(43)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT @n,CRC32(@n)").rows,
        vec![vec![text("42"), Cell::Int(841265288)]]
    );
    sql(&mut s, "CREATE TABLE empty_vars(n INT)");
    assert!(
        sql(&mut s, "SELECT CRC32(@n) FROM empty_vars")
            .rows
            .is_empty()
    );
    assert!(
        sql(&mut s, "SELECT @n FROM empty_vars WHERE FALSE")
            .rows
            .is_empty()
    );
    for q in [
        "CREATE VIEW v AS SELECT @a",
        "CREATE TABLE bad(n TEXT DEFAULT @a)",
        "CREATE TABLE bad(n TEXT,CHECK(n=@a))",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
    // Quoted identifiers remain column references, never session reads.
    assert!(
        s.execute("SELECT `@a`", &[], false)
            .unwrap_err()
            .message
            .contains("column @a")
    );
    assert_eq!(
        sql(&mut s, "SELECT @@block_encryption_mode").rows,
        vec![vec![text("aes-128-ecb")]]
    );
}

#[test]
fn user_reads_compose_in_live_dml_and_subqueries() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "SET @a='123456789'");
    sql(&mut s, "CREATE TABLE vars_dml(s TEXT)");
    sql(&mut s, "INSERT INTO vars_dml VALUES(@a)");
    assert_eq!(
        sql(&mut s, "SELECT CRC32(s) FROM vars_dml WHERE s=@a").rows,
        vec![vec![Cell::Int(3421780262)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT (SELECT CRC32(@a))").rows,
        vec![vec![Cell::Int(3421780262)]]
    );
    sql(&mut s, "SET @a=''");
    sql(&mut s, "UPDATE vars_dml SET s=@a");
    assert_eq!(
        sql(&mut s, "SELECT CRC32(s) FROM vars_dml").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut s, "DELETE FROM vars_dml WHERE s=@a");
    assert!(sql(&mut s, "SELECT s FROM vars_dml").rows.is_empty());
}
