use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn comma_join_and_derived_sources_share_the_original_row_projection() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t1(a INT,b INT DEFAULT 289)");
    sql(&mut s, "CREATE TABLE t2(a INT,b INT DEFAULT 333)");
    sql(&mut s, "INSERT INTO t1(a) VALUES(1),(2)");
    sql(&mut s, "INSERT INTO t2(a) VALUES(2),(3)");

    assert_eq!(
        sql(
            &mut s,
            "UPDATE t1,t2 SET t1.a=t2.a+10,t2.a=t1.a+100 WHERE t1.a=1 AND t2.a=2",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t1 ORDER BY a").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t2 ORDER BY a").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(101)]]
    );

    sql(&mut s, "UPDATE t2 SET a=2 WHERE a=101");
    sql(
        &mut s,
        "UPDATE t1 JOIN t2 ON t1.a=t2.a SET t1.b=DEFAULT,t2.a=DEFAULT",
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM t1 WHERE a=2").rows,
        vec![vec![Cell::Int(289)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t2 WHERE a IS NULL").rows,
        vec![vec![Cell::Null, Cell::Int(333)]]
    );

    sql(&mut s, "CREATE TABLE source(id INT,value INT)");
    sql(&mut s, "INSERT INTO source VALUES(2,77)");
    sql(
        &mut s,
        "UPDATE t1 AS target,(SELECT id,value FROM source) AS input SET target.b=input.value WHERE target.a=input.id",
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM t1 WHERE a=2").rows,
        vec![vec![Cell::Int(77)]]
    );

    sql(&mut s, "CREATE TABLE n1(id INT,v INT)");
    sql(&mut s, "CREATE TABLE n2(id INT,w INT)");
    sql(&mut s, "INSERT INTO n1 VALUES(1,10)");
    sql(&mut s, "INSERT INTO n2 VALUES(1,20)");
    assert_eq!(
        sql(
            &mut s,
            "UPDATE n1 NATURAL JOIN n2 SET n1.v=n2.w,n2.w=n1.v+1"
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT v,w FROM n1 JOIN n2 USING(id)").rows,
        vec![vec![Cell::Int(20), Cell::Int(11)]]
    );
}

#[test]
fn moi_framework_guard_updates_zero_target_offsets_from_the_joined_upgrade() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE moi_upgrade(id BIGINT UNSIGNED PRIMARY KEY,to_version_offset INT UNSIGNED)",
    );
    sql(
        &mut s,
        "CREATE TABLE moi_upgrade_tenant(upgrade_id BIGINT UNSIGNED,target_version_offset INT UNSIGNED)",
    );
    sql(
        &mut s,
        "INSERT INTO moi_upgrade VALUES(1,217),(2,0),(3,218)",
    );
    sql(
        &mut s,
        "INSERT INTO moi_upgrade_tenant VALUES(1,0),(2,0),(3,99)",
    );
    let statement = "UPDATE moi_upgrade_tenant t JOIN moi_upgrade u ON t.upgrade_id = u.id SET t.target_version_offset = u.to_version_offset WHERE t.target_version_offset = 0 AND u.to_version_offset > 0";
    assert_eq!(sql(&mut s, statement).affected, 1);
    assert_eq!(sql(&mut s, statement).affected, 0);
    assert_eq!(
        sql(
            &mut s,
            "SELECT target_version_offset FROM moi_upgrade_tenant ORDER BY upgrade_id"
        )
        .rows,
        vec![
            vec![Cell::Int(217)],
            vec![Cell::Int(0)],
            vec![Cell::Int(99)]
        ]
    );
}

#[test]
fn primary_keys_indexes_and_automatic_timestamps_use_the_write_owner() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE left_t(id INT PRIMARY KEY,u INT UNIQUE,v INT,stamp DATETIME ON UPDATE CURRENT_TIMESTAMP)",
    );
    sql(&mut s, "CREATE TABLE right_t(id INT PRIMARY KEY,v INT)");
    sql(
        &mut s,
        "INSERT INTO left_t VALUES(1,10,100,NULL),(2,20,200,NULL)",
    );
    sql(&mut s, "INSERT INTO right_t VALUES(1,7),(2,8)");
    sql(
        &mut s,
        "UPDATE left_t JOIN right_t ON left_t.id=right_t.id SET left_t.id=left_t.id+100,left_t.v=right_t.v,right_t.v=left_t.v+1 WHERE left_t.id=1",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id,u,v,stamp IS NOT NULL FROM left_t ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(200), Cell::Int(0)],
            vec![Cell::Int(101), Cell::Int(10), Cell::Int(7), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM right_t WHERE id=1").rows,
        vec![vec![Cell::Int(101)]]
    );

    let before_left = sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows;
    let before_right = sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows;
    assert_eq!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.id=2,right_t.v=999 WHERE left_t.id=101",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );

    assert!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.u=20,right_t.v=888 WHERE left_t.id=101",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );

    assert!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.v=777,right_t.id=2 WHERE left_t.id=101",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );

    assert!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.v=777,right_t.v='invalid' WHERE left_t.id=101",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );
}

#[test]
fn duplicate_rows_are_written_once_and_prepare_binds_empty_results() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE a(id INT,value INT)");
    sql(&mut s, "CREATE TABLE b(id INT,value INT)");
    sql(&mut s, "INSERT INTO a VALUES(1,5),(1,5)");
    sql(&mut s, "INSERT INTO b VALUES(1,20),(1,30)");
    assert_eq!(
        sql(&mut s, "UPDATE a JOIN b ON a.id=b.id SET a.value=b.value",).affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM a WHERE value=20").rows,
        vec![vec![Cell::Int(2)]]
    );

    sql(
        &mut s,
        "PREPARE change FROM 'UPDATE a JOIN b ON a.id=b.id SET a.value=? WHERE a.id=?'",
    );
    sql(&mut s, "SET @value=55,@id=-1");
    assert_eq!(sql(&mut s, "EXECUTE change USING @value,@id").affected, 0);
    sql(&mut s, "SET @id=1");
    assert_eq!(sql(&mut s, "EXECUTE change USING @value,@id").affected, 2);
    assert_eq!(
        sql(&mut s, "SELECT DISTINCT value FROM a").rows,
        vec![vec![Cell::Int(55)]]
    );
    for statement in [
        "PREPARE invalid FROM 'UPDATE a JOIN b ON a.id=b.id SET a.value=missing'",
        "PREPARE invalid FROM 'UPDATE a JOIN b ON a.id=b.id SET b.missing=1'",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn privileges_cover_every_target_and_read_only_source() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE writer",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE writer",
        "CREATE TABLE a(id INT,value INT)",
        "CREATE TABLE b(id INT,value INT)",
        "INSERT INTO a VALUES(1,1)",
        "INSERT INTO b VALUES(1,10)",
        "GRANT UPDATE ON TABLE default.a TO writer",
        "GRANT SELECT ON TABLE default.b TO writer",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    sql(
        &mut actor,
        "UPDATE a JOIN b ON a.id=b.id SET a.value=b.value",
    );
    assert!(
        actor
            .execute(
                "UPDATE a JOIN b ON a.id=b.id SET a.value=1,b.value=2",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "GRANT UPDATE ON TABLE default.b TO writer");
    sql(
        &mut actor,
        "UPDATE a JOIN b ON a.id=b.id SET a.value=1,b.value=2",
    );

    sql(&mut admin, "CREATE TABLE c(id INT,value INT)");
    sql(&mut admin, "INSERT INTO c VALUES(1,90)");
    assert!(
        actor
            .execute(
                "UPDATE a JOIN (SELECT id,value FROM c) AS input ON a.id=input.id SET a.value=input.value",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE default.c TO writer");
    sql(
        &mut actor,
        "UPDATE a JOIN c ON a.id=c.id SET a.value=c.value",
    );
    assert_eq!(
        sql(&mut admin, "SELECT value FROM a").rows,
        vec![vec![Cell::Int(90)]]
    );

    sql(
        &mut actor,
        "UPDATE a SET value=b.value FROM b WHERE a.id=b.id",
    );
    assert!(
        actor
            .execute(
                "UPDATE a SET b.value=100 FROM b WHERE a.id=b.id",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "CREATE TABLE d(id INT,value INT)");
    sql(&mut admin, "INSERT INTO d VALUES(1,120)");
    assert!(
        actor
            .execute(
                "UPDATE a SET value=d.value FROM d WHERE a.id=d.id",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE default.d TO writer");
    sql(
        &mut actor,
        "UPDATE a SET value=d.value FROM d WHERE a.id=d.id",
    );
    assert_eq!(
        sql(&mut admin, "SELECT value FROM a").rows,
        vec![vec![Cell::Int(120)]]
    );

    sql(&mut admin, "CREATE TABLE e(id INT,value INT)");
    sql(&mut admin, "INSERT INTO e VALUES(1,150)");
    assert!(
        actor
            .execute(
                "WITH input AS (SELECT id,value FROM e) UPDATE a SET value=input.value FROM input WHERE a.id=input.id",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE default.e TO writer");
    sql(
        &mut actor,
        "WITH input AS (SELECT id,value FROM e) UPDATE a SET value=input.value FROM input WHERE a.id=input.id",
    );
    assert_eq!(
        sql(&mut admin, "SELECT value FROM a").rows,
        vec![vec![Cell::Int(150)]]
    );
}

#[test]
fn temporary_targets_are_rejected_before_any_write() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE a(id INT,value INT)");
    sql(&mut s, "CREATE TABLE b(id INT,value INT)");
    sql(&mut s, "CREATE TEMPORARY TABLE a(id INT,value INT)");
    sql(&mut s, "INSERT INTO a VALUES(1,1)");
    sql(&mut s, "INSERT INTO b VALUES(1,2)");
    assert!(
        s.execute(
            "UPDATE a JOIN b ON a.id=b.id SET a.value=b.value,b.value=9",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM b").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn update_from_binds_only_target_assignments_and_read_only_sources() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE dst(id INT PRIMARY KEY,company_id INT,remark VARCHAR(100))",
    );
    sql(
        &mut s,
        "CREATE TABLE company(id INT PRIMARY KEY,remark VARCHAR(100),region_id INT)",
    );
    sql(
        &mut s,
        "CREATE TABLE region(id INT PRIMARY KEY,name VARCHAR(20))",
    );
    sql(
        &mut s,
        "INSERT INTO dst VALUES(1,101,'init'),(2,102,'init'),(3,103,'init')",
    );
    sql(
        &mut s,
        "INSERT INTO company VALUES(101,'BJ',1),(102,'SH',1),(103,'GZ',NULL)",
    );
    sql(&mut s, "INSERT INTO region VALUES(1,'east'),(2,'south')");

    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst SET remark=company.remark FROM company WHERE company.id=dst.company_id",
        )
        .affected,
        3
    );
    assert_eq!(
        sql(&mut s, "SELECT remark FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Text("BJ".into())],
            vec![Cell::Text("SH".into())],
            vec![Cell::Text("GZ".into())],
        ]
    );

    sql(
        &mut s,
        "UPDATE dst t SET remark=COALESCE(r.name,'no-region') FROM company c LEFT JOIN region r ON c.region_id=r.id WHERE c.id=t.company_id",
    );
    assert_eq!(
        sql(&mut s, "SELECT remark FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Text("east".into())],
            vec![Cell::Text("east".into())],
            vec![Cell::Text("no-region".into())],
        ]
    );

    sql(
        &mut s,
        "CREATE VIEW v_company AS SELECT id,remark FROM company",
    );
    sql(
        &mut s,
        "UPDATE dst t SET remark=v.remark FROM v_company v WHERE v.id=t.company_id",
    );
    assert_eq!(
        sql(&mut s, "SELECT remark FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Text("BJ".into())],
            vec![Cell::Text("SH".into())],
            vec![Cell::Text("GZ".into())],
        ]
    );

    sql(
        &mut s,
        "UPDATE dst t SET remark=input.remark FROM (SELECT id,remark FROM company) AS input WHERE input.id=t.company_id",
    );
    sql(
        &mut s,
        "PREPARE change FROM 'UPDATE dst t SET remark=? FROM company c WHERE c.id=t.company_id'",
    );
    sql(&mut s, "SET @value='prepared'");
    assert_eq!(sql(&mut s, "EXECUTE change USING @value").affected, 3);
    assert_eq!(
        sql(&mut s, "SELECT DISTINCT remark FROM dst").rows,
        vec![vec![Cell::Text("prepared".into())]]
    );

    assert!(
        s.execute(
            "UPDATE dst SET company.remark='invalid' FROM company WHERE company.id=dst.company_id",
            &[],
            false,
        )
        .is_err()
    );
    assert!(
        s.execute(
            "UPDATE dst SET remark=company.remark FROM company WHERE company.id=dst.company_id LIMIT 1",
            &[],
            false,
        )
        .is_err()
    );
}

#[test]
fn update_from_self_join_and_duplicate_matches_use_original_rows_once() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE sj(id INT PRIMARY KEY,parent_id INT,v VARCHAR(20))",
    );
    sql(
        &mut s,
        "INSERT INTO sj VALUES(1,NULL,'root'),(2,1,'child2'),(3,1,'child3'),(4,2,'leaf')",
    );
    assert_eq!(
        sql(
            &mut s,
            "UPDATE sj t SET v=p.v FROM sj p WHERE t.parent_id=p.id"
        )
        .affected,
        3
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM sj ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Text("root".into())],
            vec![Cell::Int(2), Cell::Text("root".into())],
            vec![Cell::Int(3), Cell::Text("root".into())],
            vec![Cell::Int(4), Cell::Text("child2".into())],
        ]
    );

    sql(
        &mut s,
        "CREATE TABLE dup_t(id INT PRIMARY KEY,v VARCHAR(20))",
    );
    sql(
        &mut s,
        "CREATE TABLE dup_s(id INT PRIMARY KEY,t_id INT,v VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO dup_t VALUES(1,'a'),(2,'b')");
    sql(
        &mut s,
        "INSERT INTO dup_s VALUES(10,1,'s1-first'),(11,1,'s1-second'),(20,2,'s2')",
    );
    assert_eq!(
        sql(
            &mut s,
            "UPDATE dup_t SET v=s.v FROM dup_s s WHERE s.t_id=dup_t.id",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM dup_t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Text("s1-first".into())],
            vec![Cell::Int(2), Cell::Text("s2".into())],
        ]
    );
}

#[test]
fn update_from_comma_preserves_the_right_join_tree() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE target(id INT PRIMARY KEY,v INT)");
    sql(&mut s, "CREATE TABLE b(id INT PRIMARY KEY)");
    sql(&mut s, "CREATE TABLE c(id INT PRIMARY KEY)");
    sql(&mut s, "CREATE TABLE d(id INT PRIMARY KEY,v INT)");
    sql(&mut s, "INSERT INTO target VALUES(1,0)");
    sql(&mut s, "INSERT INTO b VALUES(1)");
    sql(&mut s, "INSERT INTO d VALUES(1,99)");

    // b CROSS (c LEFT JOIN d) has no rows because c is empty. Flattening this
    // into (b CROSS c) LEFT JOIN d would incorrectly expose d and update target.
    assert_eq!(
        sql(
            &mut s,
            "UPDATE target SET v=d.v FROM b,c LEFT JOIN d ON c.id=d.id WHERE d.id=1",
        )
        .affected,
        0
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM target").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn with_update_binds_nonrecursive_ctes_as_read_only_sources() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t1(a INT,b INT,c INT)");
    sql(&mut s, "CREATE TABLE t2(a INT,b INT,c INT)");
    for table in ["t1", "t2"] {
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES(1,2,3),(4,5,6),(7,8,9)"),
        );
    }

    sql(
        &mut s,
        "WITH t11 AS (SELECT * FROM (SELECT * FROM t1) AS t22) UPDATE t11 JOIN t2 ON t11.a=t2.a SET t2.b=666",
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM t1 ORDER BY a").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(5)], vec![Cell::Int(8)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM t2 ORDER BY a").rows,
        vec![
            vec![Cell::Int(666)],
            vec![Cell::Int(666)],
            vec![Cell::Int(666)],
        ]
    );

    sql(
        &mut s,
        "CREATE TABLE dst(id INT PRIMARY KEY,company_id INT,remark VARCHAR(100))",
    );
    sql(
        &mut s,
        "CREATE TABLE company(id INT PRIMARY KEY,remark VARCHAR(100))",
    );
    sql(
        &mut s,
        "INSERT INTO dst VALUES(1,101,'init'),(2,102,'init'),(3,103,'init')",
    );
    sql(
        &mut s,
        "INSERT INTO company VALUES(101,'BJ'),(102,'SH'),(103,'GZ')",
    );
    assert_eq!(
        sql(
            &mut s,
            "WITH base_cc AS (SELECT id,remark FROM company),named_cc(company_id,province) AS (SELECT id,remark FROM base_cc) UPDATE dst t SET remark=c.province FROM named_cc c WHERE c.company_id=t.company_id",
        )
        .affected,
        3
    );
    assert_eq!(
        sql(&mut s, "SELECT remark FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Text("BJ".into())],
            vec![Cell::Text("SH".into())],
            vec![Cell::Text("GZ".into())],
        ]
    );

    assert!(
        s.execute(
            "WITH cc AS (SELECT id,remark FROM company) UPDATE dst SET remark=(SELECT remark FROM cc WHERE cc.id=dst.company_id)",
            &[],
            false,
        )
        .is_err()
    );
    sql(
        &mut s,
        "PREPARE change FROM 'WITH cc AS (SELECT id,remark FROM company WHERE id=?) UPDATE dst t SET remark=cc.remark FROM cc WHERE cc.id=t.company_id'",
    );
    sql(&mut s, "SET @id=102");
    assert_eq!(sql(&mut s, "EXECUTE change USING @id").affected, 1);
    assert_eq!(
        sql(&mut s, "SELECT remark FROM dst WHERE id=2").rows,
        vec![vec![Cell::Text("SH".into())]]
    );

    for statement in [
        "WITH RECURSIVE cc AS (SELECT id,remark FROM company) UPDATE dst SET remark='invalid' FROM cc WHERE cc.id=dst.company_id",
        "WITH cc AS (SELECT id FROM company),cc AS (SELECT id FROM company) UPDATE dst SET remark='invalid' FROM cc WHERE cc.id=dst.company_id",
        "WITH cc AS (SELECT id,remark FROM company) UPDATE cc SET remark='invalid'",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

pub(super) fn view_write_case(temporary: bool, delete: bool) {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for statement in [
        "CREATE DATABASE origin_db",
        "CREATE TABLE origin_db.src(id INT PRIMARY KEY,v INT)",
        "INSERT INTO origin_db.src VALUES(1,10)",
        "USE origin_db",
        "CREATE VIEW vsrc AS SELECT id,v FROM src",
        "CREATE DATABASE caller_db",
        "USE caller_db",
        "CREATE TABLE src(id INT PRIMARY KEY,v INT)",
        "INSERT INTO src VALUES(1,99)",
        "CREATE TABLE dst(id INT PRIMARY KEY,v INT)",
        "INSERT INTO dst VALUES(1,0)",
    ] {
        sql(&mut s, statement);
    }
    let (source, expected, shadow) = if temporary {
        sql(&mut s, "CREATE VIEW local_v AS SELECT id,v FROM src");
        sql(
            &mut s,
            "CREATE TEMPORARY TABLE src(id INT PRIMARY KEY,v INT)",
        );
        sql(&mut s, "INSERT INTO src VALUES(1,777)");
        ("local_v", 99, 777)
    } else {
        ("origin_db.vsrc", 10, 99)
    };
    let row = |v| [[Cell::Int(1), Cell::Int(v)]];
    assert_eq!(
        sql(&mut s, &format!("SELECT * FROM {source}")).rows,
        row(expected)
    );
    let join = format!("dst JOIN {source} s ON dst.id=s.id");
    sql(&mut s, "BEGIN");
    if delete {
        for (v, count) in [(shadow, 0), (expected, 1)] {
            assert_eq!(
                sql(&mut s, &format!("DELETE dst FROM {join} WHERE s.v={v}")).affected,
                count
            );
            assert_eq!(sql(&mut s, "SELECT * FROM dst").rows.is_empty(), count == 1);
        }
    } else {
        assert_eq!(
            sql(&mut s, &format!("UPDATE {join} SET dst.v=s.v")).affected,
            1
        );
        assert_eq!(sql(&mut s, "SELECT * FROM dst").rows, row(expected));
    }
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT * FROM dst").rows, row(0));
}

#[test]
fn joined_view_update_definition_database() {
    view_write_case(false, false);
}
#[test]
fn joined_view_update_durable_source() {
    view_write_case(true, false);
}
