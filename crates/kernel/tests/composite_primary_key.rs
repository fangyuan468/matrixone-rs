mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableTable, TableDefinition};

#[test]
fn varchar_and_composite_primary_keys_share_write_and_catalog_semantics() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE v(id VARCHAR(20) PRIMARY KEY,u INT UNIQUE)",
    );
    sql(&mut s, "INSERT INTO v VALUES('a',10),('b',20)");
    assert_eq!(
        s.execute("INSERT INTO v VALUES('a',30)", &[], false)
            .unwrap_err()
            .message,
        "Duplicate entry 'a' for key 'id'"
    );
    assert_eq!(
        s.execute("UPDATE v SET id='b' WHERE id='a'", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "UPDATE v SET id='c' WHERE id='a'");

    sql(&mut s, "CREATE TABLE single_float(id DOUBLE PRIMARY KEY)");
    sql(&mut s, "INSERT INTO single_float VALUES(1.5),(2.5)");
    assert_eq!(
        s.execute("INSERT INTO single_float VALUES(1.5)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(
        &mut s,
        "CREATE TABLE typed(f DOUBLE,d DECIMAL(8,2),c CHAR(4),PRIMARY KEY(f,d,c))",
    );
    sql(
        &mut s,
        "INSERT INTO typed VALUES(1.5,2.50,'x'),(2.5,3.50,'y')",
    );
    assert_eq!(
        s.execute("INSERT INTO typed VALUES(1.5,2.50,'x')", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(
        &mut s,
        "CREATE TABLE pair(a INT,b VARCHAR(20),CONSTRAINT pair_pk PRIMARY KEY(a,b),KEY kb(b))",
    );
    sql(&mut s, "INSERT INTO pair VALUES(1,'23'),(12,'3')");
    let duplicate = s
        .execute("INSERT INTO pair VALUES(1,'23')", &[], false)
        .unwrap_err();
    assert_eq!(duplicate.code, 1062);
    assert_eq!(
        duplicate.message,
        "Duplicate entry '(1,23)' for key '(a,b)'"
    );
    assert_eq!(
        s.execute("INSERT INTO pair VALUES(2,NULL)", &[], false)
            .unwrap_err()
            .code,
        3819
    );
    sql(&mut s, "UPDATE pair SET a=a+10,b=CONCAT(b,'x')");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM pair ORDER BY a,b").rows,
        vec![
            vec![Cell::Int(11), Cell::Text("23x".into())],
            vec![Cell::Int(22), Cell::Text("3x".into())],
        ]
    );

    let describe = sql(&mut s, "DESCRIBE pair");
    assert_eq!(describe.rows[0][2], Cell::Text("NO".into()));
    assert_eq!(describe.rows[0][3], Cell::Text("PRI".into()));
    assert_eq!(describe.rows[1][2], Cell::Text("NO".into()));
    assert_eq!(describe.rows[1][3], Cell::Text("PRI".into()));
    let show_create = sql(&mut s, "SHOW CREATE TABLE pair");
    let Cell::Text(ddl) = &show_create.rows[0][1] else {
        panic!("expected CREATE TABLE text")
    };
    assert!(ddl.contains("`a` int NOT NULL"));
    assert!(ddl.contains("`b` varchar(20) NOT NULL"));
    assert!(ddl.contains("PRIMARY KEY (`a`,`b`)"));
    let primary = sql(&mut s, "SHOW INDEX FROM pair")
        .rows
        .into_iter()
        .filter(|row| row[2] == Cell::Text("PRIMARY".into()))
        .collect::<Vec<_>>();
    assert_eq!(primary.len(), 2);
    assert_eq!(primary[0][3], Cell::Int(1));
    assert_eq!(primary[0][4], Cell::Text("a".into()));
    assert_eq!(primary[1][3], Cell::Int(2));
    assert_eq!(primary[1][4], Cell::Text("b".into()));

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT id,u FROM v ORDER BY id").rows,
        vec![
            vec![Cell::Text("b".into()), Cell::Int(20)],
            vec![Cell::Text("c".into()), Cell::Int(10)],
        ]
    );
    assert_eq!(
        s.execute("INSERT INTO v VALUES('d',10)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("INSERT INTO pair VALUES(11,'23x')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn alter_add_primary_key_rekeys_existing_rows_and_preserves_indexes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(id VARCHAR(20),u INT,KEY ku(u))");
    sql(&mut s, "INSERT INTO t VALUES('a',10),('b',20)");
    sql(&mut s, "ALTER TABLE t ADD CONSTRAINT PRIMARY KEY(id)");
    let multiple = s
        .execute("ALTER TABLE t ADD CONSTRAINT PRIMARY KEY(u)", &[], false)
        .unwrap_err();
    assert_eq!(multiple.code, 1068);
    assert_eq!(multiple.message, "Multiple primary key defined");
    sql(&mut s, "ALTER TABLE t ADD KEY ku2(u)");
    sql(&mut s, "UPDATE t SET id='c',u=30 WHERE id='a'");
    assert_eq!(
        sql(&mut s, "SELECT id,u FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Text("b".into()), Cell::Int(20)],
            vec![Cell::Text("c".into()), Cell::Int(30)],
        ]
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES('c',40)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(&mut s, "CREATE TABLE duplicate_rows(id VARCHAR(20),u INT)");
    sql(&mut s, "INSERT INTO duplicate_rows VALUES('x',1),('x',2)");
    assert_eq!(
        s.execute("ALTER TABLE duplicate_rows ADD PRIMARY KEY(id)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO duplicate_rows VALUES('y',3)");
    sql(&mut s, "DELETE FROM duplicate_rows WHERE u=2");
    sql(&mut s, "ALTER TABLE duplicate_rows ADD PRIMARY KEY(id,u)");

    sql(&mut s, "CREATE TABLE null_rows(id VARCHAR(20),u INT)");
    sql(&mut s, "INSERT INTO null_rows VALUES(NULL,1)");
    assert_eq!(
        s.execute("ALTER TABLE null_rows ADD PRIMARY KEY(id)", &[], false)
            .unwrap_err()
            .code,
        3819
    );
    sql(&mut s, "UPDATE null_rows SET id='x'");
    sql(&mut s, "ALTER TABLE null_rows ADD PRIMARY KEY(id)");
}

#[test]
fn alter_drop_add_primary_key_replaces_rows_indexes_and_catalog_atomically() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id VARCHAR(20) PRIMARY KEY,id2 VARCHAR(20),u INT,KEY ku(u))",
    );
    sql(&mut s, "INSERT INTO t VALUES('a','a',10),('b','b',20)");
    sql(
        &mut s,
        "ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY(id,id2)",
    );

    let primary = sql(&mut s, "SHOW INDEX FROM t")
        .rows
        .into_iter()
        .filter(|row| row[2] == Cell::Text("PRIMARY".into()))
        .map(|row| (row[3].clone(), row[4].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        primary,
        vec![
            (Cell::Int(1), Cell::Text("id".into())),
            (Cell::Int(2), Cell::Text("id2".into())),
        ]
    );
    let show_create = sql(&mut s, "SHOW CREATE TABLE t");
    let Cell::Text(ddl) = &show_create.rows[0][1] else {
        panic!("expected CREATE TABLE text")
    };
    assert!(ddl.contains("`id2` varchar(20) NOT NULL"));
    assert!(ddl.contains("PRIMARY KEY (`id`,`id2`)"));
    assert_eq!(
        sql(
            &mut s,
            "SELECT column_name FROM mo_catalog.mo_indexes WHERE name='ku' ORDER BY ordinal_position",
        )
        .rows,
        vec![
            vec![Cell::Text("u".into())],
            vec![Cell::Text("__mo_alias___mo_cpkey_col".into())],
        ]
    );

    sql(&mut s, "INSERT INTO t VALUES('a','a2',30)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES('a','a2',40)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES('c',NULL,50)", &[], false)
            .unwrap_err()
            .code,
        3819
    );
    sql(&mut s, "UPDATE t SET id2='b2' WHERE id='b'");
    assert_eq!(
        sql(&mut s, "SELECT id,id2,u FROM t ORDER BY u").rows,
        vec![
            vec![
                Cell::Text("a".into()),
                Cell::Text("a".into()),
                Cell::Int(10),
            ],
            vec![
                Cell::Text("b".into()),
                Cell::Text("b2".into()),
                Cell::Int(20),
            ],
            vec![
                Cell::Text("a".into()),
                Cell::Text("a2".into()),
                Cell::Int(30),
            ],
        ]
    );

    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY(u)");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        s.execute("INSERT INTO t VALUES('a','a2',40)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        s.execute("INSERT INTO t VALUES('b','b2',60)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(
        &mut s,
        "CREATE TABLE rejected(old INT PRIMARY KEY,k INT,n INT,KEY kn(n))",
    );
    sql(&mut s, "INSERT INTO rejected VALUES(1,7,100),(2,7,200)");
    assert_eq!(
        s.execute(
            "ALTER TABLE rejected DROP PRIMARY KEY, ADD PRIMARY KEY(k)",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
    sql(&mut s, "INSERT INTO rejected VALUES(3,8,300)");
    assert_eq!(
        s.execute("INSERT INTO rejected VALUES(3,9,400)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(
        &mut s,
        "CREATE TABLE null_replacement(old INT PRIMARY KEY,k INT)",
    );
    sql(&mut s, "INSERT INTO null_replacement VALUES(1,NULL)");
    assert_eq!(
        s.execute(
            "ALTER TABLE null_replacement DROP PRIMARY KEY, ADD PRIMARY KEY(k)",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        3819
    );
    sql(&mut s, "CREATE TABLE no_primary(k INT)");
    assert_eq!(
        s.execute(
            "ALTER TABLE no_primary DROP PRIMARY KEY, ADD PRIMARY KEY(k)",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1091
    );
    for statement in [
        "ALTER TABLE t ADD PRIMARY KEY(u), DROP PRIMARY KEY",
        "ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY(u), ADD KEY extra(u)",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn alter_drop_primary_rekeys_rows_and_switches_catalog_to_fake_primary() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE drop_single(id INT PRIMARY KEY,u INT UNIQUE,n INT,KEY kn(n))",
    );
    sql(
        &mut s,
        "INSERT INTO drop_single VALUES(1,10,100),(2,20,200)",
    );

    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE drop_single DROP PRIMARY KEY");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        s.execute("INSERT INTO drop_single VALUES(1,30,300)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(&mut s, "ALTER TABLE drop_single DROP PRIMARY KEY");
    assert_eq!(
        sql(
            &mut s,
            "SELECT column_name,column_key,is_nullable FROM information_schema.columns WHERE table_name='drop_single' ORDER BY ordinal_position",
        )
        .rows,
        vec![
            vec![Cell::Text("id".into()), Cell::Text(String::new()), Cell::Text("NO".into())],
            vec![Cell::Text("u".into()), Cell::Text("UNI".into()), Cell::Text("YES".into())],
            vec![Cell::Text("n".into()), Cell::Text(String::new()), Cell::Text("YES".into())],
            vec![Cell::Text("__mo_fake_pk_col".into()), Cell::Text("PRI".into()), Cell::Text("NO".into())],
        ]
    );
    let show_create = sql(&mut s, "SHOW CREATE TABLE drop_single");
    let Cell::Text(ddl) = &show_create.rows[0][1] else {
        panic!("expected CREATE TABLE text")
    };
    assert!(ddl.contains("`id` int NOT NULL"));
    assert!(!ddl.contains("PRIMARY KEY"));
    assert!(
        sql(&mut s, "SHOW INDEX FROM drop_single")
            .rows
            .iter()
            .all(|row| row[2] != Cell::Text("PRIMARY".into()))
    );

    sql(&mut s, "INSERT INTO drop_single VALUES(1,30,300)");
    sql(&mut s, "UPDATE drop_single SET id=1 WHERE n=200");
    assert_eq!(
        s.execute("INSERT INTO drop_single VALUES(1,20,400)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM drop_single WHERE n=300").rows,
        vec![vec![Cell::Int(1)]]
    );

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "INSERT INTO drop_single VALUES(3,40,400)");
    assert_eq!(
        sql(&mut s, "SELECT id,n FROM drop_single ORDER BY n").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(100)],
            vec![Cell::Int(1), Cell::Int(200)],
            vec![Cell::Int(1), Cell::Int(300)],
            vec![Cell::Int(3), Cell::Int(400)],
        ]
    );

    sql(&mut s, "CREATE TABLE no_primary(id INT)");
    assert_eq!(
        s.execute("ALTER TABLE no_primary DROP PRIMARY KEY", &[], false)
            .unwrap_err()
            .code,
        1091
    );
}

#[test]
fn alter_drop_composite_primary_supports_prepare_and_atomic_readd() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE drop_pair(a INT,b INT,n INT,PRIMARY KEY(a,b),KEY kn(n))",
    );
    sql(&mut s, "INSERT INTO drop_pair VALUES(1,1,10),(1,2,20)");
    sql(
        &mut s,
        "PREPARE drop_pair_pk FROM 'ALTER TABLE drop_pair DROP PRIMARY KEY'",
    );
    sql(&mut s, "EXECUTE drop_pair_pk");

    assert_eq!(
        sql(
            &mut s,
            "SELECT column_name,column_key FROM information_schema.columns WHERE table_name='drop_pair' ORDER BY ordinal_position",
        )
        .rows,
        vec![
            vec![Cell::Text("a".into()), Cell::Text(String::new())],
            vec![Cell::Text("b".into()), Cell::Text(String::new())],
            vec![Cell::Text("n".into()), Cell::Text(String::new())],
            vec![Cell::Text("__mo_fake_pk_col".into()), Cell::Text("PRI".into())],
        ]
    );
    sql(&mut s, "INSERT INTO drop_pair VALUES(1,1,30)");
    sql(&mut s, "UPDATE drop_pair SET b=1 WHERE n=20");
    assert_eq!(
        s.execute("ALTER TABLE drop_pair ADD PRIMARY KEY(a,b)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO drop_pair VALUES(1,1,40)");

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "DELETE FROM drop_pair WHERE n>=20");
    sql(&mut s, "ALTER TABLE drop_pair ADD PRIMARY KEY(a,b)");
    assert_eq!(
        s.execute("INSERT INTO drop_pair VALUES(1,1,50)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let version = physical::format_version(&fixture.path);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    version
}

#[test]
fn extended_primary_format_is_monotonic_and_rejects_old_readers() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE legacy(id INT PRIMARY KEY)");
    drop(s);
    assert_eq!(version(&mut fixture), 67);
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE extended(id VARCHAR(20),n INT,PRIMARY KEY(id,n))",
    );
    sql(&mut s, "INSERT INTO extended VALUES('x',1)");
    drop(s);
    assert_eq!(version(&mut fixture), 67);

    fixture.engine.take();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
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
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("version", 64)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    #[cfg(feature = "rocks-sql")]
    physical::downgrade_v67_metadata(&fixture.path, 64);
    let error = match Engine::open(&fixture.path) {
        Ok(_) => panic!("v64 extended primary key unexpectedly opened"),
        Err(error) => error,
    };
    assert!(
        error
            .message
            .contains("primary key requires storage format v65"),
        "{error:?}"
    );

    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("version", 65)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        db.put(physical::key("format", b"version"), 65u64.to_le_bytes())
            .unwrap();
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT id,n FROM extended").rows,
        vec![vec![Cell::Text("x".into()), Cell::Int(1)]]
    );
}
