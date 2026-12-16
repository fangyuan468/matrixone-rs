use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};

#[test]
fn joined_delete_checks_and_reads_column_ctes_in_the_write_view() {
    let fixture = Fixture::new();
    let engine = Engine::open(&fixture.path.join("column-cte")).unwrap();
    let mut s = engine.session();
    let mut observer = engine.session();
    for statement in [
        "CREATE TABLE a(id INT PRIMARY KEY)",
        "CREATE TABLE b(id INT PRIMARY KEY, aid INT)",
        "INSERT INTO a VALUES (1),(3)",
        "INSERT INTO b VALUES (11,1),(12,1)",
    ] {
        sql(&mut s, statement);
    }
    let delete = "WITH src AS (SELECT DISTINCT aid FROM b) DELETE FROM a USING a JOIN src ON a.id=src.aid WHERE a.id=?";
    assert_eq!(s.execute(delete, &[], true).unwrap().parameters, 1);
    assert_eq!(
        s.execute(delete, &[Cell::Int(1)], false).unwrap().affected,
        1
    );
    assert_eq!(ids(&mut observer, "a"), [[Cell::Int(3)]]);

    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO b VALUES (13,3)");
    assert_eq!(
        s.execute(delete, &[Cell::Int(3)], false).unwrap().affected,
        1
    );
    assert!(ids(&mut s, "a").is_empty());
    assert_eq!(ids(&mut observer, "a"), [[Cell::Int(3)]]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(ids(&mut s, "a"), [[Cell::Int(3)]]);
    assert_eq!(ids(&mut s, "b"), [[Cell::Int(11)], [Cell::Int(12)]]);
}

#[test]
fn ordered_delete_selects_physical_rows_before_applying_the_write_set() {
    let fixture = Fixture::new();
    let column = Engine::open(&fixture.path.join("ordered-column")).unwrap();
    for engine in [fixture.engine.as_ref().unwrap(), &column] {
        let mut s = engine.session();
        let mut observer = engine.session();
        for statement in [
            "CREATE TABLE ordered(id INT PRIMARY KEY, k INT, KEY by_k(k))",
            "INSERT INTO ordered VALUES (1,10),(2,20),(3,10),(4,NULL),(5,10)",
            "BEGIN",
        ] {
            sql(&mut s, statement);
        }
        let delete = "DELETE FROM ordered WHERE id>=? ORDER BY ordered.k ASC, id DESC LIMIT ?";
        assert_eq!(s.execute(delete, &[], true).unwrap().parameters, 2);
        assert_eq!(
            s.execute(delete, &[Cell::Int(2), Cell::Int(2)], false)
                .unwrap()
                .affected,
            2
        );
        assert_eq!(
            ids(&mut s, "ordered"),
            [[Cell::Int(1)], [Cell::Int(2)], [Cell::Int(3)]]
        );
        assert_eq!(ids(&mut observer, "ordered").len(), 5);
        assert_eq!(
            sql(&mut s, "SELECT id FROM ordered WHERE k=10 ORDER BY id").rows,
            [[Cell::Int(1)], [Cell::Int(3)]]
        );
        sql(&mut s, "ROLLBACK");
        assert_eq!(ids(&mut s, "ordered").len(), 5);
        assert_eq!(
            sql(&mut s, "DELETE FROM ordered ORDER BY id LIMIT 0").affected,
            0
        );
        for prepare in [true, false] {
            let error = s
                .execute("DELETE FROM ordered ORDER BY missing LIMIT 0", &[], prepare)
                .unwrap_err();
            assert_eq!((error.code, error.state), (20301, "HY000"));
        }
        assert_eq!(
            sql(&mut s, "DELETE FROM ordered ORDER BY 2 DESC, id LIMIT 1").affected,
            1
        );
        assert_eq!(
            ids(&mut observer, "ordered"),
            [
                [Cell::Int(1)],
                [Cell::Int(3)],
                [Cell::Int(4)],
                [Cell::Int(5)]
            ]
        );
        assert_eq!(
            sql(&mut s, "DELETE FROM ordered ORDER BY id DESC").affected,
            4
        );
        assert!(ids(&mut observer, "ordered").is_empty());

        sql(
            &mut s,
            "CREATE TEMPORARY TABLE ordered_temp(id INT PRIMARY KEY, k INT)",
        );
        sql(
            &mut s,
            "INSERT INTO ordered_temp VALUES (1,20),(2,10),(3,NULL)",
        );
        assert_eq!(
            sql(
                &mut s,
                "DELETE FROM ordered_temp ORDER BY k ASC NULLS LAST LIMIT 1"
            )
            .affected,
            1
        );
        assert_eq!(
            ids(&mut s, "ordered_temp"),
            [[Cell::Int(1)], [Cell::Int(3)]]
        );
    }
}

fn ids(s: &mut Session, table: &str) -> Vec<Vec<Cell>> {
    sql(s, &format!("SELECT id FROM {table} ORDER BY id")).rows
}

#[test]
fn joined_delete_deduplicates_targets_and_keeps_outer_and_transaction_semantics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let mut observer = fixture.session();
    for statement in [
        "CREATE DATABASE other_db",
        "CREATE TABLE a(id INT PRIMARY KEY, code INT UNIQUE)",
        "CREATE TABLE other_db.b(id INT PRIMARY KEY, aid INT, KEY by_a(aid))",
        "INSERT INTO a VALUES(1,10),(2,20),(3,30)",
        "INSERT INTO other_db.b VALUES(11,1),(12,1),(13,2),(14,99)",
        "BEGIN",
    ] {
        sql(&mut s, statement);
    }
    let delete = "DELETE x,y FROM a AS x JOIN other_db.b AS y ON x.id=y.aid WHERE x.id=?";
    assert_eq!(s.execute(delete, &[], true).unwrap().parameters, 1);
    assert_eq!(
        s.execute(delete, &[Cell::Int(1)], false).unwrap().affected,
        3
    );
    assert_eq!(ids(&mut s, "a"), [[Cell::Int(2)], [Cell::Int(3)]]);
    assert_eq!(
        ids(&mut observer, "a"),
        [[Cell::Int(1)], [Cell::Int(2)], [Cell::Int(3)]]
    );
    assert_eq!(sql(&mut s, "SELECT id FROM a WHERE code=10").rows.len(), 0);
    assert_eq!(
        sql(&mut s, "SELECT id FROM other_db.b WHERE aid=1")
            .rows
            .len(),
        0
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id FROM other_db.b WHERE aid=1 ORDER BY id").rows,
        [[Cell::Int(11)], [Cell::Int(12)]]
    );
    sql(&mut s, "BEGIN");
    assert_eq!(
        sql(
            &mut s,
            "DELETE FROM a,other_db.b USING a JOIN other_db.b ON a.id=other_db.b.aid WHERE a.id=2"
        )
        .affected,
        2
    );
    sql(&mut s, "COMMIT");
    assert_eq!(
        ids(&mut observer, "other_db.b"),
        [[Cell::Int(11)], [Cell::Int(12)], [Cell::Int(14)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "DELETE x,y FROM a AS x LEFT JOIN other_db.b AS y ON x.id=y.aid WHERE y.id IS NULL"
        )
        .affected,
        1
    );
    assert_eq!(ids(&mut s, "a"), [[Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut s,
            "DELETE x FROM a AS x JOIN other_db.b AS y ON x.id=y.aid"
        )
        .affected,
        1
    );
    assert_eq!(
        ids(&mut s, "other_db.b"),
        [[Cell::Int(11)], [Cell::Int(12)], [Cell::Int(14)]]
    );
}

#[test]
fn joined_delete_merges_duplicate_targets_and_same_table_aliases() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, KEY by_k(k))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,10),(2,10),(3,20)");
    assert_eq!(
        sql(
            &mut s,
            "DELETE x,x,y FROM t x JOIN t y ON x.k=y.k WHERE x.id=1"
        )
        .affected,
        2
    );
    assert!(sql(&mut s, "SELECT id FROM t WHERE k=10").rows.is_empty());
    assert_eq!(ids(&mut s, "t"), [[Cell::Int(3)]]);
    sql(&mut s, "INSERT INTO t VALUES(4,40)");
    sql(&mut s, "CREATE TABLE keep_match(id INT PRIMARY KEY)");
    sql(&mut s, "INSERT INTO keep_match VALUES(4)");
    assert_eq!(
        sql(&mut s, "DELETE x FROM t x JOIN keep_match m ON x.id=m.id").affected,
        1
    );
    assert_eq!(ids(&mut s, "t"), [[Cell::Int(3)]]);
    let error = s
        .execute("DELETE missing FROM t x JOIN t y ON x.id=y.id", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert_eq!(
        error.message,
        "invalid input: missing FROM-clause entry for table 'missing'"
    );
    assert_eq!(ids(&mut s, "t"), [[Cell::Int(3)]]);
}

#[test]
fn joined_delete_validates_all_foreign_key_roots_before_mutating() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT PRIMARY KEY, code INT UNIQUE)",
        "CREATE TABLE p(id INT PRIMARY KEY)",
        "CREATE TABLE c(id INT PRIMARY KEY, pid INT, FOREIGN KEY(pid) REFERENCES p(id))",
        "INSERT INTO a VALUES(1,10)",
        "INSERT INTO p VALUES(1)",
        "INSERT INTO c VALUES(2,1)",
        "BEGIN",
    ] {
        sql(&mut s, statement);
    }
    let error = s
        .execute("DELETE a,p FROM a JOIN p ON a.id=p.id", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1451);
    assert_eq!(
        sql(&mut s, "SELECT id FROM a WHERE code=10").rows,
        [[Cell::Int(1)]]
    );
    assert_eq!(ids(&mut s, "p"), [[Cell::Int(1)]]);
    assert_eq!(
        sql(&mut s, "DELETE p,c FROM p JOIN c ON p.id=c.pid").affected,
        2
    );
    sql(&mut s, "COMMIT");
    assert!(ids(&mut s, "p").is_empty());
    assert!(ids(&mut s, "c").is_empty());
}

#[test]
fn joined_delete_checks_privileges_for_each_target_and_read_source() {
    let fixture = Fixture::new();
    check_joined_delete_privileges(fixture.engine.as_ref().unwrap());
    let column = Engine::open(&fixture.path.join("column-privileges")).unwrap();
    check_joined_delete_privileges(&column);
}

fn check_joined_delete_privileges(engine: &std::sync::Arc<Engine>) {
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE eraser",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE eraser",
        "CREATE TABLE a(id INT PRIMARY KEY)",
        "CREATE TABLE b(id INT PRIMARY KEY)",
        "INSERT INTO a VALUES(1),(2)",
        "INSERT INTO b VALUES(1),(2)",
        "GRANT DELETE ON TABLE default.a TO eraser",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut s = engine.session_for_user(identity).unwrap();
    let single = "DELETE a FROM a JOIN b ON a.id=b.id WHERE a.id=1";
    let multi = "DELETE a,b FROM a JOIN b ON a.id=b.id";
    assert_eq!(s.execute(single, &[], false).unwrap_err().code, 20101);
    sql(&mut admin, "GRANT SELECT ON TABLE default.b TO eraser");
    assert_eq!(s.execute(multi, &[], true).unwrap_err().code, 20101);
    assert_eq!(s.execute(multi, &[], false).unwrap_err().code, 20101);
    assert_eq!(ids(&mut admin, "a"), [[Cell::Int(1)], [Cell::Int(2)]]);
    assert_eq!(sql(&mut s, single).affected, 1);
    sql(&mut admin, "REVOKE SELECT ON TABLE default.b FROM eraser");
    sql(&mut admin, "GRANT DELETE ON TABLE default.b TO eraser");
    assert_eq!(sql(&mut s, multi).affected, 2);
    assert!(ids(&mut admin, "a").is_empty());
    assert_eq!(ids(&mut admin, "b"), [[Cell::Int(1)]]);
    sql(&mut admin, "INSERT INTO a VALUES(1)");
    let cte = "WITH src AS (SELECT id FROM b) DELETE x FROM a AS x JOIN src ON x.id=src.id";
    assert_eq!(s.execute(cte, &[], false).unwrap_err().code, 20101);
    sql(&mut admin, "GRANT SELECT ON TABLE default.b TO eraser");
    assert_eq!(sql(&mut s, cte).affected, 1);
    assert_eq!(ids(&mut admin, "b"), [[Cell::Int(1)]]);
}

#[test]
fn joined_view_delete_definition_database() {
    super::multi_table_update::view_write_case(false, true);
}
#[test]
fn joined_view_delete_durable_source() {
    super::multi_table_update::view_write_case(true, true);
}
