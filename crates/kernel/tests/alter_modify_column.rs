mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn modify_replaces_column_attributes_and_converts_existing_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE attrs(id INT PRIMARY KEY,v VARCHAR(64) NOT NULL DEFAULT 'old' COMMENT 'old-comment',ts TIMESTAMP(6) DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6))",
    );
    sql(&mut session, "INSERT INTO attrs(id) VALUES(1)");
    sql(
        &mut session,
        "ALTER TABLE attrs MODIFY COLUMN v VARCHAR(128)",
    );
    let columns = sql(&mut session, "SHOW COLUMNS FROM attrs").rows;
    assert_eq!(
        columns[1],
        vec![
            text("v"),
            text("VARCHAR(128)"),
            text("YES"),
            text(""),
            Cell::Null,
            text(""),
            text(""),
        ]
    );
    assert_eq!(columns[2][4], text("current_timestamp(6)"));
    assert_eq!(columns[2][5], text("on update current_timestamp(6)"));
    sql(&mut session, "INSERT INTO attrs(id) VALUES(2)");
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM attrs ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), text("old")],
            vec![Cell::Int(2), Cell::Null],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE numbers(id INT PRIMARY KEY,status VARCHAR(32) NOT NULL DEFAULT '2' COMMENT 'old')",
    );
    sql(
        &mut session,
        "INSERT INTO numbers VALUES(1,'10'),(2,'-3'),(3,'004')",
    );
    sql(
        &mut session,
        "ALTER TABLE numbers MODIFY COLUMN status INT NOT NULL COMMENT '状态(数字枚举)'",
    );
    assert_eq!(
        sql(&mut session, "SELECT status FROM numbers ORDER BY id").rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(-3)], vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut session, "SHOW COLUMNS FROM numbers").rows[1][6],
        text("状态(数字枚举)")
    );

    for (create, insert, alter) in [
        (
            "CREATE TABLE nulls(id INT PRIMARY KEY,v VARCHAR(20))",
            "INSERT INTO nulls VALUES(1,NULL)",
            "ALTER TABLE nulls MODIFY COLUMN v VARCHAR(30) NOT NULL COMMENT 'rejected'",
        ),
        (
            "CREATE TABLE widths(id INT PRIMARY KEY,v VARCHAR(20))",
            "INSERT INTO widths VALUES(1,'abcdef')",
            "ALTER TABLE widths MODIFY COLUMN v VARCHAR(3)",
        ),
        (
            "CREATE TABLE bad_numbers(id INT PRIMARY KEY,status VARCHAR(32))",
            "INSERT INTO bad_numbers VALUES(1,'12x')",
            "ALTER TABLE bad_numbers MODIFY COLUMN status INT",
        ),
    ] {
        sql(&mut session, create);
        sql(&mut session, insert);
        let table = create
            .split_whitespace()
            .nth(2)
            .unwrap()
            .split('(')
            .next()
            .unwrap();
        let before_columns = sql(&mut session, &format!("SHOW COLUMNS FROM {table}"));
        let before_rows = sql(&mut session, &format!("SELECT * FROM {table}"));
        assert!(
            session.execute(alter, &[], false).is_err(),
            "{alter} unexpectedly succeeded"
        );
        assert_eq!(
            sql(&mut session, &format!("SHOW COLUMNS FROM {table}")).rows,
            before_columns.rows,
            "{alter} changed the schema"
        );
        assert_eq!(
            sql(&mut session, &format!("SELECT * FROM {table}")).rows,
            before_rows.rows,
            "{alter} changed rows"
        );
    }
}

#[test]
fn modify_rekeys_primary_and_orders_multiple_operations_atomically() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE prim(a INT PRIMARY KEY,b VARCHAR(20),c INT,UNIQUE KEY ub(b))",
    );
    sql(&mut session, "INSERT INTO prim VALUES(1,'x',10),(2,'y',20)");
    sql(&mut session, "CREATE VIEW prim_v AS SELECT * FROM prim");
    sql(&mut session, "CREATE VIEW prim_v2 AS SELECT * FROM prim_v");
    sql(
        &mut session,
        "ALTER TABLE prim MODIFY COLUMN a VARCHAR(20) AFTER b",
    );
    let expected = vec![
        vec![text("x"), text("1"), Cell::Int(10)],
        vec![text("y"), text("2"), Cell::Int(20)],
    ];
    assert_eq!(
        sql(&mut session, "SELECT * FROM prim ORDER BY a").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM prim_v2 ORDER BY a").rows,
        expected
    );
    let primary = sql(&mut session, "SHOW INDEX FROM prim")
        .rows
        .into_iter()
        .filter(|row| row[2] == text("PRIMARY"))
        .collect::<Vec<_>>();
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0][4], text("a"));
    assert_eq!(
        session
            .execute("INSERT INTO prim VALUES('z','1',30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        session
            .execute("INSERT INTO prim VALUES('x','3',30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(
        &mut session,
        "CREATE TABLE multi(id INT PRIMARY KEY,v VARCHAR(20),n INT)",
    );
    sql(&mut session, "INSERT INTO multi VALUES(1,'abcdef',7)");
    let before_columns = sql(&mut session, "SHOW COLUMNS FROM multi").rows;
    sql(&mut session, "BEGIN");
    assert!(
        session
            .execute(
                "ALTER TABLE multi MODIFY COLUMN n BIGINT COMMENT 'new',MODIFY COLUMN v VARCHAR(2)",
                &[],
                false,
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SHOW COLUMNS FROM multi").rows,
        before_columns
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM multi").rows,
        vec![vec![Cell::Int(1), text("abcdef"), Cell::Int(7)]]
    );
    sql(&mut session, "ROLLBACK");
    sql(
        &mut session,
        "ALTER TABLE multi MODIFY COLUMN n BIGINT COMMENT 'new',MODIFY COLUMN v VARCHAR(10) DEFAULT 'ok' AFTER n",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM multi").rows,
        vec![vec![Cell::Int(1), Cell::Int(7), text("abcdef")]]
    );
    assert_eq!(
        sql(&mut session, "SHOW COLUMNS FROM multi").rows[2][4],
        text("ok")
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        session
            .execute("INSERT INTO prim VALUES('z','1',40)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut session, "INSERT INTO prim VALUES('z','3',30)");
    assert_eq!(
        sql(&mut session, "SELECT b,a,c FROM prim_v2 WHERE a='3'").rows,
        vec![vec![text("z"), text("3"), Cell::Int(30)]]
    );
}

#[test]
fn modify_adds_moves_and_removes_auto_increment_without_losing_high_water() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE auto_add(id INT NOT NULL DEFAULT 100 PRIMARY KEY)",
    );
    sql(&mut session, "INSERT INTO auto_add VALUES()");
    sql(&mut session, "INSERT INTO auto_add VALUES(101)");
    sql(
        &mut session,
        "ALTER TABLE auto_add MODIFY COLUMN id INT AUTO_INCREMENT",
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO auto_add VALUES()").insert_id,
        102
    );
    let id = sql(&mut session, "SHOW COLUMNS FROM auto_add")
        .rows
        .remove(0);
    assert_eq!(id[2], text("NO"));
    assert_eq!(id[4], Cell::Null);
    assert_eq!(id[5], text("auto_increment"));

    sql(
        &mut session,
        "CREATE TABLE auto_move(id INT PRIMARY KEY AUTO_INCREMENT,v INT)",
    );
    sql(&mut session, "INSERT INTO auto_move(v) VALUES(10),(20)");
    sql(
        &mut session,
        "ALTER TABLE auto_move MODIFY COLUMN id BIGINT AUTO_INCREMENT AFTER v",
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO auto_move(v) VALUES(30)").insert_id,
        3
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM auto_move ORDER BY id").rows,
        vec![
            vec![Cell::Int(10), Cell::Int(1)],
            vec![Cell::Int(20), Cell::Int(2)],
            vec![Cell::Int(30), Cell::Int(3)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE auto_drop(id INT PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(&mut session, "INSERT INTO auto_drop VALUES(),()");
    sql(&mut session, "ALTER TABLE auto_drop MODIFY COLUMN id INT");
    assert!(
        session
            .execute("INSERT INTO auto_drop VALUES()", &[], false)
            .is_err()
    );
    sql(&mut session, "INSERT INTO auto_drop VALUES(3)");

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "INSERT INTO auto_add VALUES()").insert_id,
        103
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO auto_move(v) VALUES(40)").insert_id,
        4
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM auto_drop ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}

#[test]
fn modify_converts_decimal_boolean_temporal_and_json_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE scalars(id INT PRIMARY KEY,d VARCHAR(20),b VARCHAR(20),dt VARCHAR(30),ts VARCHAR(30),tm VARCHAR(30),j VARCHAR(100))",
    );
    sql(
        &mut session,
        "INSERT INTO scalars VALUES(1,'12.34','1','2026-11-20 01:02:03.1234','2026-11-20 01:02:03.1234','01:02:03.1234','{\"a\":1}')",
    );
    sql(
        &mut session,
        "ALTER TABLE scalars MODIFY COLUMN d DECIMAL(10,2),MODIFY COLUMN b BOOL,MODIFY COLUMN dt DATETIME(3),MODIFY COLUMN ts TIMESTAMP(3),MODIFY COLUMN tm TIME(3),MODIFY COLUMN j JSON",
    );
    assert_eq!(
        sql(&mut session, "SELECT d,b,dt,ts,tm,j FROM scalars").rows,
        vec![vec![
            Cell::Decimal("12.34".into()),
            Cell::Int(1),
            Cell::DateTime("2026-11-20 01:02:03.123000".into()),
            Cell::Timestamp("2026-11-20 01:02:03.123000".into()),
            Cell::Time(3_723_123_000),
            Cell::Json("{\"a\": 1}".into()),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE temporal(id INT PRIMARY KEY,d DATETIME(3),t DATETIME(3))",
    );
    sql(
        &mut session,
        "INSERT INTO temporal VALUES(1,'2026-11-20 01:02:03.123','2026-11-20 01:02:03.123')",
    );
    sql(
        &mut session,
        "ALTER TABLE temporal MODIFY COLUMN d DATE,MODIFY COLUMN t TIMESTAMP(3)",
    );
    assert_eq!(
        sql(&mut session, "SELECT d,t FROM temporal").rows,
        vec![vec![
            Cell::Date("2026-11-20".into()),
            Cell::Timestamp("2026-11-20 01:02:03.123000".into()),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE binary_casts(id INT PRIMARY KEY,d BLOB,f BLOB,j BLOB)",
    );
    sql(
        &mut session,
        "INSERT INTO binary_casts VALUES(1,'328','-103.5','{\"x\":1}')",
    );
    sql(
        &mut session,
        "ALTER TABLE binary_casts MODIFY COLUMN d DOUBLE,MODIFY COLUMN f FLOAT,MODIFY COLUMN j JSON",
    );
    assert_eq!(
        sql(&mut session, "SELECT d,f,j FROM binary_casts").rows,
        vec![vec![
            Cell::Float(328.0),
            Cell::Float(-103.5),
            Cell::Json("{\"x\": 1}".into()),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE rejected_json(id INT PRIMARY KEY,n INT,b VARBINARY(100))",
    );
    sql(
        &mut session,
        "INSERT INTO rejected_json VALUES(1,7,'{\"x\":1}')",
    );
    let before_columns = sql(&mut session, "SHOW COLUMNS FROM rejected_json").rows;
    let before_rows = sql(&mut session, "SELECT * FROM rejected_json").rows;
    for (column, source_type) in [("n", "INT"), ("b", "VARBINARY")] {
        let error = session
            .execute(
                &format!("ALTER TABLE rejected_json MODIFY COLUMN {column} JSON"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!((error.code, error.state), (20105, "HY000"));
        assert_eq!(
            error.message,
            format!(
                "not supported: currently unsupport change from original type {source_type} to JSON"
            )
        );
        assert_eq!(
            sql(&mut session, "SHOW COLUMNS FROM rejected_json").rows,
            before_columns
        );
        assert_eq!(
            sql(&mut session, "SELECT * FROM rejected_json").rows,
            before_rows
        );
    }
}

#[test]
fn modify_vector_precision_and_dimensions_follow_ivfflat_constraints() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE same_dim(id INT PRIMARY KEY,embedding VECF32(2) NOT NULL,KEY ke USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l2_ops')",
    );
    sql(&mut session, "INSERT INTO same_dim VALUES(1,'[1,2]')");
    sql(
        &mut session,
        "ALTER TABLE same_dim MODIFY COLUMN embedding VECF64(2) NOT NULL",
    );
    assert_eq!(
        sql(&mut session, "SELECT embedding FROM same_dim").rows,
        vec![vec![Cell::Vector64(vec![1.0, 2.0])]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM same_dim ORDER BY l2_distance(embedding,'[1,2]') LIMIT 1",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        sql(&mut session, "SHOW INDEX FROM same_dim")
            .rows
            .iter()
            .any(|row| row[2] == text("ke"))
    );

    let error = session
        .execute(
            "ALTER TABLE same_dim MODIFY COLUMN id DOUBLE DEFAULT NULL",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1171, "42000"));
    assert_eq!(
        sql(&mut session, "SELECT id,embedding FROM same_dim").rows,
        vec![vec![Cell::Int(1), Cell::Vector64(vec![1.0, 2.0])]]
    );

    sql(
        &mut session,
        "CREATE TABLE indexed(id INT PRIMARY KEY,embedding VECF32(2),KEY ke USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l2_ops')",
    );
    sql(&mut session, "INSERT INTO indexed VALUES(1,'[1,2]')");
    let before_columns = sql(&mut session, "SHOW COLUMNS FROM indexed").rows;
    let error = session
        .execute(
            "ALTER TABLE indexed MODIFY COLUMN embedding VECF32(3)",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert!(error.message.contains("dimension"), "{error:?}");
    assert_eq!(
        sql(&mut session, "SHOW COLUMNS FROM indexed").rows,
        before_columns
    );
    assert_eq!(
        sql(&mut session, "SELECT embedding FROM indexed").rows,
        vec![vec![Cell::Vector(vec![1.0, 2.0])]]
    );

    sql(&mut session, "DROP INDEX ke ON indexed");
    sql(
        &mut session,
        "ALTER TABLE indexed MODIFY COLUMN embedding VECF32(3)",
    );
    assert_eq!(
        sql(&mut session, "SHOW COLUMNS FROM indexed").rows[1][1],
        text("VECF32(3)")
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT embedding,vector_dims(embedding) FROM indexed"
        )
        .rows,
        vec![vec![Cell::Vector(vec![1.0, 2.0]), Cell::Int(2)]]
    );

    sql(
        &mut session,
        "CREATE TABLE wide(id INT PRIMARY KEY,embedding VECF32(2))",
    );
    sql(&mut session, "INSERT INTO wide VALUES(1,'[1,2]')");
    sql(
        &mut session,
        "ALTER TABLE wide MODIFY COLUMN embedding VECF64(3)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT embedding,vector_dims(embedding) FROM wide"
        )
        .rows,
        vec![vec![Cell::Vector64(vec![1.0, 2.0]), Cell::Int(2)]]
    );
}

#[test]
fn modify_preserves_foreign_key_dependencies_and_restrict_writes() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE foreign01(col1 INT PRIMARY KEY,col2 VARCHAR(20),col3 INT,col4 BIGINT)",
    );
    sql(
        &mut session,
        "CREATE TABLE foreign02(col1 INT,col2 INT,col3 INT PRIMARY KEY,CONSTRAINT `c1` FOREIGN KEY(col1) REFERENCES foreign01(col1))",
    );
    let show = sql(&mut session, "SHOW CREATE TABLE foreign02");
    let Cell::Text(ddl) = &show.rows[0][1] else {
        panic!("SHOW CREATE did not return text")
    };
    assert!(ddl.contains(
        "CONSTRAINT `c1` FOREIGN KEY (`col1`) REFERENCES `foreign01` (`col1`) ON DELETE RESTRICT ON UPDATE RESTRICT"
    ));
    sql(
        &mut session,
        "INSERT INTO foreign01 VALUES(1,'sfhuwe',1,1),(2,'37829901k3d',2,2)",
    );
    sql(&mut session, "INSERT INTO foreign02 VALUES(1,1,1),(2,2,2)");
    let error = session
        .execute("INSERT INTO foreign02 VALUES(3,3,3)", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1452, "23000"));
    assert_eq!(sql(&mut session, "SELECT * FROM foreign02").rows.len(), 2);

    for (statement, code) in [
        ("ALTER TABLE foreign01 MODIFY col1 DECIMAL", 1833),
        ("ALTER TABLE foreign02 MODIFY col1 FLOAT AFTER col3", 1832),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, code, "{statement}: {error:?}");
        assert!(error.message.contains("foreign key constraint 'c1'"));
    }
    sql(&mut session, "ALTER TABLE foreign02 MODIFY col1 INT");
    assert!(
        session
            .execute("CREATE TABLE foreign02_clone CLONE foreign02", &[], false)
            .is_err()
    );
    sql(&mut session, "CREATE TABLE foreign02_like LIKE foreign02");
    sql(&mut session, "INSERT INTO foreign02_like VALUES(3,3,3)");
    let before = sql(&mut session, "SHOW CREATE TABLE foreign02");
    assert!(
        session
            .execute(
                "ALTER TABLE foreign02 MODIFY col2 DOUBLE,MODIFY col1 FLOAT",
                &[],
                false,
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SHOW CREATE TABLE foreign02").rows,
        before.rows
    );
    sql(
        &mut session,
        "ALTER TABLE foreign02 MODIFY col2 DOUBLE AFTER col3",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM foreign02 ORDER BY col1").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Float(1.0)],
            vec![Cell::Int(2), Cell::Int(2), Cell::Float(2.0)],
        ]
    );
    sql(
        &mut session,
        "ALTER TABLE foreign01 MODIFY col2 VARCHAR(100)",
    );
    let error = session
        .execute("UPDATE foreign01 SET col1=3 WHERE col1=1", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1451);
    let error = session
        .execute("DELETE FROM foreign01 WHERE col1=1", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1451);
    assert!(session.execute("DROP TABLE foreign01", &[], false).is_err());

    sql(
        &mut session,
        "CREATE TABLE text_parent(id INT PRIMARY KEY,k VARCHAR(20),note INT,UNIQUE KEY uk_text(k))",
    );
    sql(
        &mut session,
        "CREATE TABLE text_child(id INT PRIMARY KEY,k VARCHAR(20),CONSTRAINT c_text FOREIGN KEY(k) REFERENCES text_parent(k))",
    );
    sql(&mut session, "INSERT INTO text_parent VALUES(1,'abc',0)");
    sql(&mut session, "INSERT INTO text_child VALUES(1,'abc')");
    for (statement, code) in [
        ("ALTER TABLE text_child MODIFY k VARCHAR(19)", 1832),
        ("ALTER TABLE text_child MODIFY k CHAR(25)", 1832),
        ("ALTER TABLE text_parent MODIFY k VARCHAR(25)", 1833),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, code, "{statement}: {error:?}");
    }
    sql(&mut session, "ALTER TABLE text_child MODIFY k VARCHAR(25)");
    assert_eq!(
        sql(&mut session, "SHOW COLUMNS FROM text_child").rows[1][1],
        text("VARCHAR(25)")
    );
    assert_eq!(
        sql(&mut session, "SELECT k FROM text_child").rows,
        vec![vec![text("abc")]]
    );
    assert!(
        session
            .execute("DROP INDEX uk_text ON text_parent", &[], false)
            .is_err()
    );
    sql(&mut session, "ALTER TABLE text_parent MODIFY note BIGINT");

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert!(session.execute("DROP TABLE foreign01", &[], false).is_err());
    sql(&mut session, "DROP TABLE foreign02");
    sql(&mut session, "DROP TABLE foreign01");

    sql(
        &mut session,
        "CREATE TABLE self_ref(id INT PRIMARY KEY,parent_id INT,note INT,FOREIGN KEY(parent_id) REFERENCES self_ref(id))",
    );
    sql(
        &mut session,
        "INSERT INTO self_ref VALUES(1,NULL,0),(2,1,0)",
    );
    assert_eq!(
        session
            .execute("INSERT INTO self_ref VALUES(3,9,0)", &[], false)
            .unwrap_err()
            .code,
        1452
    );
    sql(
        &mut session,
        "ALTER TABLE self_ref MODIFY note BIGINT FIRST",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM self_ref ORDER BY id").rows,
        vec![
            vec![Cell::Int(0), Cell::Int(1), Cell::Null],
            vec![Cell::Int(0), Cell::Int(2), Cell::Int(1)],
        ]
    );
    sql(&mut session, "INSERT INTO self_ref VALUES(0,3,1)");
    assert_eq!(
        session
            .execute("INSERT INTO self_ref VALUES(0,4,9)", &[], false)
            .unwrap_err()
            .code,
        1452
    );

    sql(
        &mut session,
        "CREATE TABLE volume_parent(volume_id BIGINT PRIMARY KEY,note INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE file_parent(file_id VARCHAR(36) PRIMARY KEY,note INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE volume_files(id BIGINT PRIMARY KEY,volume_id BIGINT NOT NULL,file_id VARCHAR(36) NOT NULL,note INT,FOREIGN KEY(file_id) REFERENCES file_parent(file_id),FOREIGN KEY(volume_id) REFERENCES volume_parent(volume_id))",
    );
    sql(&mut session, "ALTER TABLE volume_parent MODIFY note BIGINT");
    sql(&mut session, "ALTER TABLE file_parent MODIFY note BIGINT");
    sql(&mut session, "ALTER TABLE volume_files MODIFY note BIGINT");
    sql(&mut session, "INSERT INTO volume_parent VALUES(1,0)");
    sql(&mut session, "INSERT INTO file_parent VALUES('file-1',0)");
    sql(
        &mut session,
        "INSERT INTO volume_files VALUES(1,1,'file-1',0)",
    );
    for values in ["2,2,'file-1',0", "2,1,'missing',0"] {
        let error = session
            .execute(
                &format!("INSERT INTO volume_files VALUES({values})"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, 1452);
    }

    drop(session);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("format", b"version");
        assert_eq!(db.get(&key).unwrap().unwrap(), 70u64.to_le_bytes());
        db.put(key, 69u64.to_le_bytes()).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        {
            use redb::ReadableTable;
            let mut format = tx
                .open_table(redb::TableDefinition::<&str, u64>::new("format"))
                .unwrap();
            assert_eq!(format.get("version").unwrap().unwrap().value(), 70);
            format.insert("version", 69).unwrap();
        }
        tx.commit().unwrap();
        drop(db);
    }
    let error = match Engine::open(&fixture.path) {
        Err(error) => error,
        Ok(_) => panic!("v69 foreign-key metadata unexpectedly opened"),
    };
    assert!(
        error
            .message
            .contains("invalid persisted foreign-key metadata")
    );
}
