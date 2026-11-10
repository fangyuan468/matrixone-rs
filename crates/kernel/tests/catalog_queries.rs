mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn describe_and_show_create_read_the_catalog_and_roundtrip_supported_schema() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE DATABASE catalog_db");
    sql(&mut s, "USE catalog_db");
    sql(
        &mut s,
        "CREATE TABLE items(id BIGINT PRIMARY KEY AUTO_INCREMENT, qty INT, name VARCHAR(3) NOT NULL, v VECF32(2), precise VECF64(2), amount DOUBLE, note TEXT, seq BIGINT AUTO_INCREMENT)",
    );

    let describe = sql(&mut s, "DESC items");
    assert!(describe.columns.iter().all(|c| c.kind == "catalog"));
    assert_eq!(
        describe
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        [
            "Field", "Type", "Null", "Key", "Default", "Extra", "Comment"
        ]
    );
    assert_eq!(
        describe.rows,
        vec![
            vec![
                text("id"),
                text("BIGINT(64)"),
                text("NO"),
                text("PRI"),
                Cell::Null,
                text("auto_increment"),
                text("")
            ],
            vec![
                text("qty"),
                text("INT(32)"),
                text("YES"),
                text(""),
                Cell::Null,
                text(""),
                text("")
            ],
            vec![
                text("name"),
                text("VARCHAR(3)"),
                text("NO"),
                text(""),
                Cell::Null,
                text(""),
                text("")
            ],
            vec![
                text("v"),
                text("VECF32(2)"),
                text("YES"),
                text(""),
                Cell::Null,
                text(""),
                text("")
            ],
            vec![
                text("precise"),
                text("VECF64(2)"),
                text("YES"),
                text(""),
                Cell::Null,
                text(""),
                text("")
            ],
            vec![
                text("amount"),
                text("DOUBLE(0)"),
                text("YES"),
                text(""),
                Cell::Null,
                text(""),
                text("")
            ],
            vec![
                text("note"),
                text("TEXT(0)"),
                text("YES"),
                text(""),
                Cell::Null,
                text(""),
                text("")
            ],
            vec![
                text("seq"),
                text("BIGINT(64)"),
                text("NO"),
                text(""),
                Cell::Null,
                text("auto_increment"),
                text("")
            ],
        ]
    );
    for statement in [
        "DESCRIBE catalog_db.items",
        "EXPLAIN items",
        "SHOW COLUMNS FROM items",
        "SHOW FIELDS IN catalog_db.items",
        "SHOW COLUMNS FROM items FROM catalog_db",
    ] {
        assert_eq!(sql(&mut s, statement).rows, describe.rows, "{statement}");
    }
    let full = sql(&mut s, "SHOW FULL COLUMNS FROM items");
    assert_eq!(full.columns[2].kind, "catalog_collation");
    assert_eq!(
        full.columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        [
            "Field",
            "Type",
            "Collation",
            "Null",
            "Key",
            "Default",
            "Extra",
            "Privileges",
            "Comment"
        ]
    );
    assert_eq!(full.rows[0][2], Cell::Null);
    assert_eq!(full.rows[0][7], text("select,insert,update,references"));

    let shown = sql(&mut s, "SHOW CREATE TABLE catalog_db.items");
    assert!(shown.columns.iter().all(|c| c.kind == "varchar"));
    let ddl = "CREATE TABLE `items` (\n  `id` bigint NOT NULL AUTO_INCREMENT,\n  `qty` int DEFAULT NULL,\n  `name` varchar(3) NOT NULL,\n  `v` vecf32(2) DEFAULT NULL,\n  `precise` vecf64(2) DEFAULT NULL,\n  `amount` double DEFAULT NULL,\n  `note` text DEFAULT NULL,\n  `seq` bigint NOT NULL AUTO_INCREMENT,\n  PRIMARY KEY (`id`)\n)";
    assert_eq!(shown.rows, vec![vec![text("items"), text(ddl)]]);
    let prepared = s.execute("SHOW COLUMNS FROM items", &[], true).unwrap();
    assert_eq!(prepared.columns.len(), 7);
    assert!(prepared.columns.iter().all(|c| c.kind == "catalog"));
    assert!(prepared.rows.is_empty());
    for statement in ["DESC items", "DESCRIBE items", "EXPLAIN items"] {
        let error = s.execute(statement, &[], true).unwrap_err();
        assert_eq!((error.code, error.state), (1064, "42000"));
    }
    for statement in [
        "SHOW COLUMNS FROM items LIKE 'i%'",
        "SHOW COLUMNS FROM items WHERE `Field` = 'id'",
        "SHOW EXTENDED COLUMNS FROM items",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    assert_eq!(
        s.execute("DESC missing", &[], false).unwrap_err().code,
        1146
    );
    assert_eq!(
        s.execute("SHOW CREATE TABLE nonexistent.items", &[], false)
            .unwrap_err()
            .code,
        1049
    );

    sql(&mut s, "BEGIN");
    assert_eq!(sql(&mut s, "SHOW CREATE TABLE items").rows, shown.rows);
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "CREATE DATABASE copy_db");
    sql(&mut s, "USE copy_db");
    sql(&mut s, ddl);
    assert_eq!(sql(&mut s, "DESC items").rows, describe.rows);
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SHOW CREATE TABLE catalog_db.items").rows,
        shown.rows
    );
    assert_eq!(sql(&mut s, "DESC copy_db.items").rows, describe.rows);
}
