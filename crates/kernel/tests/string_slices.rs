mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn slices_preserve_char_and_blob_overloads_through_query_boundaries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE slices(id INT PRIMARY KEY,c CHAR(8),v VARCHAR(8),b VARBINARY(8),z BLOB)",
    );
    sql(
        &mut session,
        "INSERT INTO slices VALUES(1,'你好é😀','你好é😀',X'e4b8adff0080',X'e4b8adff0080'),(2,NULL,NULL,NULL,NULL)",
    );
    let query = "SELECT substring(c,2,2),substr(v,2),mid(b,1,3),substring(z,-2),mid(substring(c,1),2,2) FROM slices ORDER BY id";
    let reply = sql(&mut session, query);
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["char", "varchar", "blob", "blob", "char"]
    );
    assert_eq!(reply.columns[0].length, Some(255));
    assert_eq!(reply.columns[4].length, Some(255));
    assert_eq!(
        reply.rows,
        vec![
            vec![
                Cell::Text("好é".into()),
                Cell::Text("好é😀".into()),
                Cell::Binary("中\u{fffd}\0".as_bytes().to_vec()),
                Cell::Binary("\0\u{fffd}".as_bytes().to_vec()),
                Cell::Text("好é".into())
            ],
            vec![Cell::Null; 5]
        ]
    );
    let empty = sql(
        &mut session,
        &format!("SELECT * FROM ({query}) AS derived WHERE 1=0"),
    );
    assert!(empty.rows.is_empty());
    assert_eq!(
        empty.columns.iter().map(|c| &c.kind).collect::<Vec<_>>(),
        reply.columns.iter().map(|c| &c.kind).collect::<Vec<_>>()
    );
    let grouped = sql(
        &mut session,
        "SELECT substring(c,1,2),COUNT(*) FROM slices GROUP BY substring(c,1,2)",
    );
    assert_eq!(grouped.columns[0].kind, "char");
    assert_eq!(grouped.columns[0].length, Some(255));
    assert_eq!(sql(&mut session,"SELECT HEX(substring(b,1,3)),HEX(substr(z,-2,2)),HEX(mid(BINARY(X'ff00'),1,2)) FROM slices WHERE id=1").rows,vec![vec![Cell::Text("E4B8ADEFBFBD00".into()),Cell::Text("00EFBFBD".into()),Cell::Text("EFBFBD00".into())]]);
}

#[test]
fn slice_positions_use_exact_decimal_and_shared_signed_casts() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE positions(id INT PRIMARY KEY,n DECIMAL(20,1),s VARCHAR(8))",
    );
    sql(
        &mut session,
        "INSERT INTO positions VALUES(1,2.5,'abcdef'),(2,-2.5,'abcdef'),(3,NULL,NULL)",
    );
    assert_eq!(sql(&mut session,"SELECT substring(s,n,1.5),mid(s,n),left(s,CAST('2.5' AS DECIMAL(8,1))),right(s,2.5) FROM positions ORDER BY id").rows,vec![vec![Cell::Text("cd".into()),Cell::Text("cdef".into()),Cell::Text("abc".into()),Cell::Text("def".into())],vec![Cell::Text("de".into()),Cell::Text("def".into()),Cell::Text("abc".into()),Cell::Text("def".into())],vec![Cell::Null;4]]);
    assert_eq!(sql(&mut session,"SELECT substring('abc',-9223372036854775808),substring('abc',2,9223372036854775807),mid('abc','0x2',1),split_part('a.b.c','.',2.5)").rows,vec![vec![Cell::Text("".into()),Cell::Text("bc".into()),Cell::Text("b".into()),Cell::Text("b".into())]]);
    for value in [
        "-18446744073709551615",
        "18446744073709551615",
        "18446744073709551616",
        "-18446744073709551617",
    ] {
        for source in ["'abc'", "NULL"] {
            let error = session
                .execute(&format!("SELECT substring({source},{value},1)"), &[], false)
                .unwrap_err();
            assert_eq!(error.code, 1690);
            assert_eq!(
                error.message,
                format!("data out of range: data type int64, value '{value}'")
            );
        }
    }
    for statement in [
        "SELECT substring(NULL,'bad')",
        "SELECT mid('abc',NULL,'bad')",
        "SELECT substr('abc','2.5')",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20203
        );
    }
    assert_eq!(
        session
            .execute(
                "SELECT mid('abcdef',CAST(? AS DECIMAL(8,1)),2)",
                &[Cell::Text("2.5".into())],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Text("cd".into())]]
    );
}

#[test]
fn slices_keep_failed_writes_atomic_and_reject_persisted_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE slice_target(id INT PRIMARY KEY,s VARCHAR(8),b BLOB)",
    );
    assert_eq!(session.execute("INSERT INTO slice_target VALUES(1,substr('abc',2),substring(BINARY(X'ff'),1)),(2,substr('abc',18446744073709551616),NULL)",&[],false).unwrap_err().code,1690);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM slice_target").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut session,
        "INSERT INTO slice_target VALUES(1,'abc',X'ff00'),(2,'abc',X'ff00')",
    );
    let before = sql(&mut session, "SELECT * FROM slice_target ORDER BY id").rows;
    assert_eq!(session.execute("UPDATE slice_target SET s=mid(s,CASE WHEN id=1 THEN '2' ELSE '18446744073709551615' END)",&[],false).unwrap_err().code,1690);
    assert_eq!(
        sql(&mut session, "SELECT * FROM slice_target ORDER BY id").rows,
        before
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE slice_target SET b=substring(b,1,1)");
    assert_eq!(
        sql(&mut session, "SELECT HEX(b) FROM slice_target ORDER BY id").rows,
        vec![vec![Cell::Text("EFBFBD".into())]; 2]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT * FROM slice_target ORDER BY id").rows,
        before
    );
    assert_eq!(
        session
            .execute(
                "CREATE VIEW slice_view AS SELECT substring(s,1,1) FROM slice_target",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1235
    );
}

#[test]
fn projection_headings_and_missing_expression_columns_follow_common_binding() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE headings(id INT PRIMARY KEY,c CHAR(8))",
    );
    for statement in [
        "SELECT substring(c,missing,1) FROM headings",
        "SELECT c FROM headings WHERE missing=1",
        "SELECT missing FROM headings LIMIT 0",
        "INSERT INTO headings SELECT missing,c FROM headings",
    ] {
        for prepare in [false, true] {
            let error = session.execute(statement, &[], prepare).unwrap_err();
            assert_eq!(error.code, 20301, "{statement}");
            assert_eq!(error.state, "HY000");
            assert_eq!(
                error.message,
                "invalid input: column missing does not exist"
            );
        }
    }
    // DML binds the same expression before PREPARE can register a statement.
    for statement in [
        "UPDATE headings SET c=substring(c,missing,1)",
        "PREPARE invalid_update FROM 'UPDATE headings SET c=substring(c,missing,1)'",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 20301);
        assert_eq!(
            error.message,
            "invalid input: column missing does not exist"
        );
    }
    // DDL target lookups still belong to schema, not expression binding.
    assert_eq!(
        session
            .execute(
                "ALTER TABLE headings RENAME COLUMN missing TO renamed",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1054
    );
    sql(
        &mut session,
        "INSERT INTO headings VALUES(1,'abcdef'),(2,'abcdef'),(3,NULL)",
    );
    for statement in [
        "SELECT DISTINCT (substring(c,2,2)) FROM headings ORDER BY 1",
        "SELECT DISTINCT (((substring(c,2,2)))) FROM headings ORDER BY 1",
    ] {
        for prepare in [false, true] {
            let reply = session.execute(statement, &[], prepare).unwrap();
            assert_eq!(reply.columns[0].name, "substring(c, 2, 2)");
            assert_eq!(reply.columns[0].length, Some(255));
            if !prepare {
                assert_eq!(
                    reply.rows,
                    vec![vec![Cell::Null], vec![Cell::Text("bc".into())]]
                );
            }
        }
    }
    let reply = sql(
        &mut session,
        "SELECT (((c))),(((substring(c,2,2)))) AS `(kept)`,(((1+(2*3)))) FROM headings WHERE id=1",
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["c", "(kept)", "1 + (2 * 3)"]
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Text("abcdef".into()),
            Cell::Text("bc".into()),
            Cell::Int(7)
        ]]
    );
    let derived = sql(
        &mut session,
        "SELECT d.c FROM (SELECT ((c)) FROM headings) d WHERE c IS NOT NULL",
    );
    assert_eq!(derived.columns[0].name, "c");
    assert_eq!(derived.rows, vec![vec![Cell::Text("abcdef".into())]; 2]);
    let qualified = sql(
        &mut session,
        "SELECT ((h.c)),((h.id+1)) FROM headings h WHERE h.id=1",
    );
    assert_eq!(
        qualified
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["h.c", "h.id + 1"]
    );
    let grouped = sql(
        &mut session,
        "SELECT ((substring(c,1,2))),((MAX(id))) FROM headings GROUP BY substring(c,1,2) ORDER BY 1",
    );
    assert_eq!(
        grouped
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["substring(c, 1, 2)", "MAX(id)"]
    );
    assert_eq!(
        grouped.rows,
        vec![
            vec![Cell::Null, Cell::Int(3)],
            vec![Cell::Text("ab".into()), Cell::Int(2)]
        ]
    );
    let joined = sql(
        &mut session,
        "SELECT ((substring(h.c,1,2))),((h.id+1)) FROM headings h JOIN headings j ON h.id=j.id WHERE h.id=1",
    );
    assert_eq!(
        joined
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["substring(h.c, 1, 2)", "h.id + 1"]
    );
    assert_eq!(
        joined.rows,
        vec![vec![Cell::Text("ab".into()), Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM headings").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn substring_overloads_use_source_types_even_without_rows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE slices(t TEXT, z BLOB, b VARBINARY(8))",
    );
    let query = "SELECT substring('你好' FROM 1 FOR 1) AS s, substr((('ab')),1,1), mid((NULL),1,2), mid('',1), substring((''),1,1), mid(t,1,1), substr(t,1), mid(z,1), substring(b,1,2) FROM slices";
    for prepare in [true, false] {
        let reply = session.execute(query, &[], prepare).unwrap();
        assert!(reply.rows.is_empty());
        assert_eq!(reply.columns[0].name, "s");
        assert_eq!(
            reply
                .columns
                .iter()
                .map(|c| (c.kind.as_str(), c.length))
                .collect::<Vec<_>>(),
            [
                ("varchar", None),
                ("varchar", None),
                ("varchar", None),
                ("char", Some(255)),
                ("char", Some(255)),
                ("text", Some(0)),
                ("varchar", None),
                ("blob", Some(0)),
                ("blob", Some(0))
            ]
        );
    }
    sql(
        &mut session,
        "INSERT INTO slices VALUES ('abc','xyz','def')",
    );
    let bytes = sql(
        &mut session,
        "SELECT mid((X'41'),1,1),substring(unhex('41'),1,1)",
    );
    assert_eq!(bytes.columns[0].kind, "varchar");
    assert_eq!(bytes.columns[1].kind, "blob");
    assert_eq!(
        bytes.rows,
        vec![vec![Cell::Text("A".into()), Cell::Binary(vec![65])]]
    );
    let grouped = sql(&mut session, "SELECT mid(z,1,2) FROM slices GROUP BY z");
    assert_eq!(grouped.columns[0].kind, "blob");
    assert_eq!(grouped.columns[0].length, Some(0));
    assert_eq!(grouped.rows, vec![vec![Cell::Binary(b"xy".to_vec())]]);
}
