mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableDatabase, ReadableTable, TableDefinition};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn unix_timestamp_overloads_timezone_null_and_date_add_diagnostic() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "SET time_zone='+08:00'");
    let result = sql(
        &mut s,
        "SELECT UNIX_TIMESTAMP('2021-03-01 02:03:04'),UNIX_TIMESTAMP('2021-03-01 02:03:04.1234567'),UNIX_TIMESTAMP('2021-02-29'),UNIX_TIMESTAMP(NULL),UNIX_TIMESTAMP(TIMESTAMP '2021-03-01 02:03:04')",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(1614535384),
            Cell::Decimal("1614535384.123457".into()),
            Cell::Null,
            Cell::Null,
            Cell::Int(1614535384),
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| { (column.kind.as_str(), column.length, column.scale,) })
            .collect::<Vec<_>>(),
        vec![
            ("int", None, None),
            ("decimal", Some(38), Some(6)),
            ("int", None, None),
            ("decimal", Some(38), Some(6)),
            ("int", None, None),
        ]
    );
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let now = sql(&mut s, "SELECT UNIX_TIMESTAMP(),UNIX_TIMESTAMP()");
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let (Cell::Int(left), Cell::Int(right)) = (&now.rows[0][0], &now.rows[0][1]) else {
        panic!("UNIX_TIMESTAMP() must return integers")
    };
    assert_eq!(left, right);
    assert!((before..=after).contains(left));

    sql(&mut s, "CREATE TABLE timestamps(v BIGINT)");
    let query = "INSERT INTO timestamps SELECT UNIX_TIMESTAMP(?)";
    s.execute(query, &[], true).unwrap();
    for value in ["2021-02-29", "2021-03-01 02:03:04"] {
        s.execute(query, &[text(value)], false).unwrap();
    }
    assert_eq!(
        sql(&mut s, "SELECT v FROM timestamps").rows,
        vec![vec![Cell::Null], vec![Cell::Int(1614535384)]]
    );
    let before = sql(&mut s, "SELECT v FROM timestamps").rows;
    for name in ["DATE_ADD", "DATE_SUB"] {
        let query = format!("INSERT INTO timestamps VALUES({name}('2008-13-26 23:59:59', NULL))");
        for prepare in [false, true] {
            let error = s.execute(&query, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (1064, "42000"));
            assert_eq!(
                error.message,
                "SQL syntax error: You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'null)' at line 1"
            );
            assert_eq!(sql(&mut s, "SELECT v FROM timestamps").rows, before);
        }
    }
}

#[test]
fn fixed_float_metadata_assignment_views_and_format_gate() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE floats(id INT PRIMARY KEY,f FLOAT(6,2),d DOUBLE(6,2),p FLOAT(24,2),low FLOAT(23,2),m FLOAT(10),z FLOAT(0,0),small FLOAT(5,2),n DECIMAL(6,2))",
    );
    sql(
        &mut s,
        "INSERT INTO floats VALUES(1,12.21,43.43,3.1415,2.345,1.25,1.235,NULL,999.899),(2,3.1415,3.1415,-90.005,-90.005,2.345,2.345,NULL,3.1415)",
    );
    let result = sql(
        &mut s,
        "SELECT f,d,p,low,m,z,f+0 AS computed FROM floats WHERE id=2",
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| { (column.kind.as_str(), column.length, column.scale,) })
            .collect::<Vec<_>>(),
        vec![
            ("float32", Some(6), Some(2)),
            ("float", Some(6), Some(2)),
            ("float", Some(24), Some(2)),
            ("float32", Some(23), Some(2)),
            ("float32", Some(10), None),
            ("float32", Some(0), Some(0)),
            ("float", None, None),
        ]
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Float(f64::from(314.0_f32 / 100.0)),
            Cell::Float(314.0 / 100.0),
            Cell::Float(-90.0),
            Cell::Float(f64::from(-90.0_f32)),
            Cell::Float(f64::from(2.345_f32)),
            Cell::Float(f64::from(2.345_f32)),
            Cell::Float(f64::from(314.0_f32 / 100.0)),
        ]]
    );
    assert_eq!(
        sql(&mut s, "SELECT f,d,n FROM floats WHERE id=1").rows,
        vec![vec![
            Cell::Float(f64::from(12.21_f32)),
            Cell::Float(43.43),
            Cell::Decimal("999.90".into()),
        ]]
    );

    sql(
        &mut s,
        "ALTER TABLE floats ADD COLUMN a DOUBLE(5,2) DEFAULT 1.235",
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM floats WHERE id=1").rows,
        vec![vec![Cell::Float(1.24)]]
    );
    sql(
        &mut s,
        "CREATE VIEW float_view AS SELECT f AS direct,f+0 AS computed FROM floats",
    );
    let view = sql(
        &mut s,
        "SELECT direct,computed FROM float_view WHERE direct=3.14",
    );
    assert_eq!(
        (
            view.columns[0].length,
            view.columns[0].scale,
            view.columns[1].length,
            view.columns[1].scale
        ),
        (Some(6), Some(2), None, None)
    );
    sql(
        &mut s,
        "CREATE TABLE float_copy(f FLOAT(6,2),d DOUBLE(6,2))",
    );
    sql(&mut s, "INSERT INTO float_copy SELECT f,d FROM floats");
    assert_eq!(
        sql(&mut s, "SELECT f,d FROM float_copy").rows,
        sql(&mut s, "SELECT f,d FROM floats").rows
    );
    let show = sql(&mut s, "SHOW CREATE TABLE floats");
    let Cell::Text(show) = &show.rows[0][1] else {
        panic!("SHOW CREATE must return text")
    };
    for declaration in [
        "`f` float(6,2)",
        "`d` double(6,2)",
        "`p` double(24,2)",
        "`low` float(23,2)",
        "`m` float DEFAULT NULL",
        "`z` float DEFAULT NULL",
    ] {
        assert!(show.contains(declaration), "{declaration}: {show}");
    }

    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO floats(id,f) VALUES(3,1.25)");
    let error = s
        .execute("INSERT INTO floats(id,small) VALUES(4,999.995)", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    assert_eq!(
        error.message,
        "data out of range: data type float, value '999.995'"
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM floats ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut s, "ROLLBACK");
    for declaration in ["FLOAT(2,3)", "DOUBLE(6,31)", "FLOAT(256,2)"] {
        let query = format!("CREATE TABLE invalid_float(x {declaration})");
        assert!(s.execute(&query, &[], false).is_err(), "{query}");
    }
    drop(s);

    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        assert_eq!(physical::format_version(&fixture.path), 67);
        physical::downgrade_v67_metadata(&fixture.path, 63);
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let format = TableDefinition::<&str, u64>::new("format");
        let tx = db.begin_read().unwrap();
        assert_eq!(
            tx.open_table(format)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            67
        );
        drop(tx);
        let tx = db.begin_write().unwrap();
        let catalog = TableDefinition::<&str, &[u8]>::new("catalog_v1");
        let entries = tx
            .open_table(catalog)
            .unwrap()
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (key.value().to_owned(), value.value().to_vec())
            })
            .collect::<Vec<_>>();
        let mut table = tx.open_table(catalog).unwrap();
        for (key, value) in entries {
            let mut schema: serde_json::Value = serde_json::from_slice(&value).unwrap();
            schema.as_object_mut().unwrap().remove("created_time");
            table
                .insert(
                    key.as_str(),
                    serde_json::to_vec(&schema).unwrap().as_slice(),
                )
                .unwrap();
        }
        drop(table);
        let definitions = TableDefinition::<&str, &[u8]>::new("view_definitions_v1");
        let entries = tx
            .open_table(definitions)
            .unwrap()
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (key.value().to_owned(), value.value().to_vec())
            })
            .collect::<Vec<_>>();
        let mut table = tx.open_table(definitions).unwrap();
        for (key, value) in entries {
            let mut definition: serde_json::Value = serde_json::from_slice(&value).unwrap();
            let definition = definition.as_object_mut().unwrap();
            definition.remove("source");
            definition.remove("creator");
            definition.remove("definer");
            table
                .insert(
                    key.as_str(),
                    serde_json::to_vec(&definition).unwrap().as_slice(),
                )
                .unwrap();
        }
        drop(table);
        tx.open_table(format)
            .unwrap()
            .insert("version", 63)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(physical::key("format", b"version"), 64u64.to_le_bytes())
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("version", 64)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT f,d FROM floats WHERE id=2").rows,
        vec![vec![
            Cell::Float(f64::from(314.0_f32 / 100.0)),
            Cell::Float(314.0 / 100.0),
        ]]
    );
}

#[test]
fn space_constant_cast_error_is_exact_and_atomic() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE chars(id INT PRIMARY KEY,c CHAR(50))");
    let expected = format!(
        "internal error: Can't cast '{}' from VARCHAR type to CHAR type. Src length 100 is larger than Dest length 50",
        " ".repeat(100)
    );
    let error = s
        .execute(
            "INSERT INTO chars VALUES(1,SPACE(1)),(2,SPACE(100))",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20101, "HY000"));
    assert_eq!(error.message, expected);
    assert!(sql(&mut s, "SELECT * FROM chars").rows.is_empty());
    let error = s
        .execute("INSERT INTO chars SELECT 1,SPACE(100)", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1406, "22001"));
    assert!(sql(&mut s, "SELECT * FROM chars").rows.is_empty());
    let query = "INSERT INTO chars VALUES(?,SPACE(?))";
    s.execute(query, &[], true).unwrap();
    let error = s
        .execute(query, &[Cell::Int(1), Cell::Int(100)], false)
        .unwrap_err();
    assert_eq!(error.message, expected);
    assert!(sql(&mut s, "SELECT * FROM chars").rows.is_empty());
}
