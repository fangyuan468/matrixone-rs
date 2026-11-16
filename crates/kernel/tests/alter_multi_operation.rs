mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn ordered_add_and_rename_share_rows_indexes_and_wildcard_views() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,value INT,note VARCHAR(20),UNIQUE KEY u_value_note(value,note))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,10,'a'),(2,20,'b')");
    sql(&mut s, "CREATE VIEW v AS SELECT id AS extra,* FROM t");
    sql(&mut s, "CREATE VIEW v2 AS SELECT * FROM v");

    sql(
        &mut s,
        "ALTER TABLE t ADD COLUMN added INT DEFAULT 7 COMMENT 'added' AFTER value, RENAME COLUMN note TO label, ADD COLUMN trailing INT DEFAULT 8 AFTER label, ADD COLUMN leading VARCHAR(12) DEFAULT 'x' FIRST",
    );

    let expected = vec![
        vec![
            Cell::Text("x".into()),
            Cell::Int(1),
            Cell::Int(10),
            Cell::Int(7),
            Cell::Text("a".into()),
            Cell::Int(8),
        ],
        vec![
            Cell::Text("x".into()),
            Cell::Int(2),
            Cell::Int(20),
            Cell::Int(7),
            Cell::Text("b".into()),
            Cell::Int(8),
        ],
    ];
    let projection = "SELECT leading,id,value,added,label,trailing FROM";
    assert_eq!(
        sql(&mut s, &format!("{projection} t ORDER BY id")).rows,
        expected
    );
    assert_eq!(
        sql(&mut s, &format!("{projection} v2 ORDER BY id")).rows,
        expected
    );
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM t").rows[3][6],
        Cell::Text("added".into())
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES('z',3,10,70,'a',80)", &[], false,)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn ordered_primary_and_column_drop_rekey_only_the_final_rows() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(old INT PRIMARY KEY,k INT,payload INT,KEY kk(k))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,10,100),(2,20,200)");
    sql(&mut s, "CREATE VIEW v AS SELECT * FROM t");
    sql(&mut s, "CREATE VIEW v2 AS SELECT * FROM v");

    sql(
        &mut s,
        "ALTER TABLE t RENAME COLUMN k TO renamed, ADD COLUMN copy INT DEFAULT 9 AFTER renamed, DROP PRIMARY KEY, DROP COLUMN old, ADD PRIMARY KEY(renamed,copy)",
    );

    let expected = vec![
        vec![Cell::Int(10), Cell::Int(9), Cell::Int(100)],
        vec![Cell::Int(20), Cell::Int(9), Cell::Int(200)],
    ];
    assert_eq!(
        sql(&mut s, "SELECT * FROM t ORDER BY renamed").rows,
        expected
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM v2 ORDER BY renamed").rows,
        expected
    );
    let primary = sql(&mut s, "SHOW INDEX FROM t")
        .rows
        .into_iter()
        .filter(|row| row[2] == Cell::Text("PRIMARY".into()))
        .map(|row| row[4].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        primary,
        vec![Cell::Text("renamed".into()), Cell::Text("copy".into())]
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES(10,9,300)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM v").rows[0][2],
        Cell::Text("NO".into())
    );

    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        s.execute("INSERT INTO t VALUES(10,9,400)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO t VALUES(30,9,300)");
}

#[test]
fn late_validation_failure_leaves_an_explicit_transaction_unchanged() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,k INT,n INT,UNIQUE KEY un(n))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,7,100),(2,7,200)");
    sql(&mut s, "CREATE VIEW v AS SELECT * FROM t");
    sql(&mut s, "BEGIN");

    assert_eq!(
        s.execute(
            "ALTER TABLE t ADD COLUMN added INT DEFAULT 9, RENAME COLUMN k TO renamed, DROP PRIMARY KEY, ADD PRIMARY KEY(renamed)",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(7), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(7), Cell::Int(200)],
        ]
    );
    assert_eq!(sql(&mut s, "SELECT * FROM v ORDER BY id").rows.len(), 2);
    assert_eq!(
        s.execute(
            "ALTER TABLE t ADD COLUMN other INT, DROP COLUMN missing",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1091
    );
    sql(&mut s, "INSERT INTO t VALUES(3,8,300)");
    sql(&mut s, "COMMIT");

    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM t").rows[0][0],
        Cell::Int(3)
    );
    let fields = sql(&mut s, "SHOW COLUMNS FROM t")
        .rows
        .into_iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        vec![
            Cell::Text("id".into()),
            Cell::Text("k".into()),
            Cell::Text("n".into()),
        ]
    );
}

#[test]
fn dependent_view_conflict_rejects_the_whole_statement() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(a INT,b INT)");
    sql(&mut s, "INSERT INTO t VALUES(1,2)");
    sql(&mut s, "CREATE VIEW v AS SELECT a AS added,* FROM t");
    sql(&mut s, "BEGIN");
    assert_eq!(
        s.execute(
            "ALTER TABLE t RENAME COLUMN b TO renamed, ADD COLUMN added INT",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1235
    );
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(2)]]
    );
    assert_eq!(sql(&mut s, "SELECT a,b FROM v").rows.len(), 1);
    sql(&mut s, "ROLLBACK");
}
