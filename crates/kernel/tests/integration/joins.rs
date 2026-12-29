use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn filtered_small_subtree_retries_when_large_join_build_exceeds_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE retry_dim(id INT PRIMARY KEY,flag INT)",
        "INSERT INTO retry_dim VALUES(0,0),(1,1)",
        "CREATE TABLE retry_supplier(id INT PRIMARY KEY,dim INT)",
        "INSERT INTO retry_supplier SELECT result,result%2 FROM generate_series(0,19,1) g",
        "CREATE TABLE retry_fact(id INT PRIMARY KEY,s INT,payload VARCHAR(1024))",
        "INSERT INTO retry_fact SELECT result,result%20,LPAD('x',1024,'x') FROM generate_series(0,5999,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(LENGTH(f.payload)) FROM retry_fact f,retry_supplier s,retry_dim d \
             WHERE f.s=s.id AND s.dim=d.id AND d.flag=1 AND EXISTS(SELECT 1)",
        )
        .rows,
        vec![vec![Cell::Int(3_072_000)]]
    );
}

#[test]
fn repeated_primary_probes_keep_outer_rows_and_recheck_residuals() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE lookup_probe(id INT,k INT,x INT)",
        "INSERT INTO lookup_probe SELECT result,CASE WHEN result%20=19 THEN 2000 ELSE result%20 END,result%7 FROM generate_series(0,499,1) g",
        "INSERT INTO lookup_probe VALUES(500,NULL,1)",
        "CREATE TABLE lookup_target(id INT PRIMARY KEY)",
        "INSERT INTO lookup_target SELECT result FROM generate_series(0,1499,1) g",
    ] {
        sql(&mut session, statement);
    }
    let rows = sql(
        &mut session,
        "SELECT p.id,p.k,p.x,t.id FROM lookup_probe p LEFT JOIN lookup_target t \
         ON p.k=t.id AND p.x<>t.id WHERE EXISTS(SELECT 1) ORDER BY p.id",
    )
    .rows;
    assert_eq!(rows.len(), 501);
    for (id, row) in rows.iter().enumerate() {
        let expected = if id == 500 || id % 20 == 19 || id % 20 == id % 7 {
            Cell::Null
        } else {
            Cell::Int((id % 20) as i64)
        };
        assert_eq!(row[3], expected, "probe {id}");
    }
}

#[test]
fn joins_bind_and_preserve_outer_rows_duplicates_and_groups() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE l(id INT, a VARCHAR(10))",
        "CREATE TABLE r(id INT, b VARCHAR(10))",
        "CREATE TABLE x(id INT)",
        "INSERT INTO l VALUES(1,'a'),(1,'b'),(2,'c'),(NULL,'n')",
        "INSERT INTO r VALUES(1,'x'),(3,'y'),(NULL,'z')",
        "INSERT INTO x VALUES(1),(2)",
    ] {
        sql(&mut session, statement);
    }
    let reply = sql(
        &mut session,
        "SELECT l.*,r.* FROM l JOIN r ON l.id=r.id ORDER BY l.a",
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["id", "a", "id", "b"]
    );
    assert_eq!(
        reply.rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Text("a".into()),
                Cell::Int(1),
                Cell::Text("x".into())
            ],
            vec![
                Cell::Int(1),
                Cell::Text("b".into()),
                Cell::Int(1),
                Cell::Text("x".into())
            ]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,r.id FROM l LEFT JOIN r ON l.id=r.id ORDER BY l.a"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Null],
            vec![Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,r.id FROM l RIGHT JOIN r ON l.id=r.id ORDER BY r.b,l.a"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Null, Cell::Int(3)],
            vec![Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,r.id FROM l FULL JOIN r ON l.id=r.id ORDER BY l.id,r.id"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Null],
            vec![Cell::Null, Cell::Null],
            vec![Cell::Null, Cell::Int(3)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Null]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,b FROM l,r WHERE l.id=r.id ORDER BY a"
        )
        .rows
        .len(),
        2
    );
    // The tested MO reference binds the table qualifier and ignores the
    // database part of a three-part column or two-part wildcard here.
    assert_eq!(
        sql(
            &mut session,
            "SELECT missing.l.id FROM l JOIN r ON l.id=r.id ORDER BY l.a"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT missing.l.* FROM l JOIN r ON l.id=r.id ORDER BY l.a"
        )
        .rows
        .len(),
        2
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,COUNT(r.id) FROM l LEFT JOIN r ON l.id=r.id GROUP BY l.id ORDER BY l.id"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(0)],
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(0)]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id AS k,COUNT(r.id) AS n FROM l JOIN r ON l.id=r.id GROUP BY l.id HAVING n=2 ORDER BY k+n"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,r.id,x.id FROM l JOIN r ON l.id=r.id JOIN x ON x.id=r.id ORDER BY l.a"
        )
        .rows
        .len(),
        2
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id FROM l LEFT JOIN r ON l.id=r.id WHERE r.b IS NULL ORDER BY l.a"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Null]]
    );
    let text = "SELECT l.id FROM l JOIN r ON l.id=r.id WHERE l.a>?";
    assert_eq!(session.execute(text, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(text, &[Cell::Text("a".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    for invalid in [
        "SELECT id FROM l JOIN r ON l.id=r.id",
        "SELECT l.id FROM l a JOIN r ON a.id=r.id",
        "SELECT a.id FROM l a JOIN r a ON a.id=a.id",
        "SELECT l.id FROM l JOIN r ON x.id=r.id JOIN x ON x.id=r.id",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
    sql(
        &mut session,
        "CREATE VIEW v AS SELECT l.id FROM l JOIN r ON l.id=r.id",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM v ORDER BY id").rows,
        sql(
            &mut session,
            "SELECT l.id FROM l JOIN r ON l.id=r.id ORDER BY l.id",
        )
        .rows
    );
}

#[test]
fn using_and_natural_joins_merge_columns_across_nested_trees() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE u1(id INT, v VARCHAR(4))",
        "CREATE TABLE u2(id INT, v VARCHAR(4))",
        "CREATE TABLE u3(id INT, v VARCHAR(4))",
        "CREATE TABLE other(w INT)",
        "CREATE TABLE narrow(id INT)",
        "CREATE TABLE target(w INT)",
        "INSERT INTO u1 VALUES(1,'a'),(2,'b'),(3,'c')",
        "INSERT INTO u2 VALUES(2,'B'),(3,'C'),(4,'D')",
        "INSERT INTO u3 VALUES(3,'x'),(4,'y'),(5,'z')",
        "INSERT INTO other VALUES(9)",
        "INSERT INTO narrow VALUES(4)",
        "INSERT INTO target VALUES(4)",
    ] {
        sql(&mut session, statement);
    }

    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM u1 FULL JOIN u2 USING(id) ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)],
        ]
    );
    let star = sql(
        &mut session,
        "SELECT * FROM u1 FULL JOIN u2 USING(id) ORDER BY id",
    );
    assert_eq!(
        star.columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        vec!["id", "v", "v"]
    );
    assert_eq!(
        star.rows,
        vec![
            vec![Cell::Int(1), Cell::Text("a".into()), Cell::Null],
            vec![Cell::Int(2), Cell::Text("b".into()), Cell::Text("B".into())],
            vec![Cell::Int(3), Cell::Text("c".into()), Cell::Text("C".into())],
            vec![Cell::Int(4), Cell::Null, Cell::Text("D".into())],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT u1.id,u2.id FROM u1 FULL JOIN u2 USING(id) ORDER BY u1.id,u2.id"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(4)],
            vec![Cell::Int(1), Cell::Null],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(3)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM u1 FULL JOIN u2 USING(id) WHERE id=4"
        )
        .rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,COUNT(*) FROM u1 FULL JOIN u2 USING(id) GROUP BY id ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM (u1 FULL JOIN u2 USING(id)) FULL JOIN u3 USING(id) ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)],
            vec![Cell::Int(5)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM (u1 FULL JOIN u2 USING(id)) INNER JOIN u3 USING(id) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM (u1 FULL JOIN u2 USING(id)) LEFT JOIN u3 USING(id) ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM (u1 FULL JOIN u2 USING(id)) RIGHT JOIN u3 USING(id) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)], vec![Cell::Int(5)],]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM other,(narrow FULL JOIN u1 USING(id) JOIN target ON id=target.w)"
        )
        .rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM (u1 FULL JOIN u2 USING(id)) FULL JOIN u3 USING(id) ORDER BY id"
        )
        .rows
        .last()
        .unwrap(),
        &vec![Cell::Int(5), Cell::Null, Cell::Null, Cell::Text("z".into())]
    );

    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM u1 NATURAL FULL JOIN u2 ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM u1 NATURAL FULL JOIN u2 ORDER BY id,v"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Text("a".into())],
            vec![Cell::Int(2), Cell::Text("B".into())],
            vec![Cell::Int(2), Cell::Text("b".into())],
            vec![Cell::Int(3), Cell::Text("C".into())],
            vec![Cell::Int(3), Cell::Text("c".into())],
            vec![Cell::Int(4), Cell::Text("D".into())],
        ]
    );

    for statement in [
        "CREATE TABLE s1(id INT)",
        "CREATE TABLE s2(id INT)",
        "INSERT INTO s1 VALUES(3),(4),(6)",
        "INSERT INTO s2 VALUES(4),(5),(6)",
    ] {
        sql(&mut session, statement);
    }
    let siblings = sql(
        &mut session,
        "SELECT * FROM (u1 FULL JOIN u2 USING(id)),(s1 FULL JOIN s2 USING(id))",
    );
    assert_eq!(siblings.rows.len(), 16);
    assert!(siblings.rows.iter().any(|row| row
        == &vec![
            Cell::Int(1),
            Cell::Text("a".into()),
            Cell::Null,
            Cell::Int(3)
        ]));
    let mut right_ids = siblings
        .rows
        .iter()
        .map(|row| match row[3] {
            Cell::Int(value) => value,
            _ => panic!("merged sibling id must be an integer"),
        })
        .collect::<Vec<_>>();
    right_ids.sort_unstable();
    assert_eq!(
        right_ids,
        vec![3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6]
    );

    let prepared =
        "SELECT id FROM (u1 FULL JOIN u2 USING(id)) LEFT JOIN u3 USING(id) WHERE id>? ORDER BY id";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Int(3)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(4)]]
    );
    for invalid in [
        "SELECT id FROM other JOIN u1 USING(id)",
        "SELECT id FROM u1 JOIN other USING(id)",
        "SELECT id FROM (u1 JOIN u2 ON true) JOIN u3 USING(id)",
        "SELECT id FROM u1 JOIN (u2 JOIN u3 ON true) USING(id)",
        "SELECT id FROM (u1 JOIN u2 ON true) NATURAL JOIN u3",
        "SELECT * FROM u1 JOIN u2 USING()",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
}

#[test]
fn nested_join_trees_and_mixed_comma_sources_preserve_grouping_and_scope() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT, av VARCHAR(10))",
        "CREATE TABLE b(id INT, bv VARCHAR(10))",
        "CREATE TABLE c(id INT, cv VARCHAR(10))",
        "INSERT INTO a VALUES(1,'a'),(2,'b')",
        "INSERT INTO b VALUES(1,'x'),(3,'y')",
        "INSERT INTO c VALUES(1,'p'),(4,'q')",
    ] {
        sql(&mut session, statement);
    }

    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM (a JOIN b ON a.id=b.id) ORDER BY a.id"
        )
        .rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("a".into()),
            Cell::Int(1),
            Cell::Text("x".into())
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.id,c.id FROM (a LEFT JOIN b ON a.id=b.id) JOIN c ON b.id=c.id ORDER BY a.id"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.id,c.id FROM a LEFT JOIN (b JOIN c ON b.id=c.id) ON a.id=b.id ORDER BY a.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Null, Cell::Null],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.id,c.id FROM a RIGHT JOIN (b LEFT JOIN c ON b.id=c.id) ON a.id=b.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Null, Cell::Int(3), Cell::Null],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.id,c.id FROM (a FULL JOIN b ON a.id=b.id) FULL JOIN c ON a.id=c.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Null, Cell::Null],
            vec![Cell::Null, Cell::Int(3), Cell::Null],
            vec![Cell::Null, Cell::Null, Cell::Int(4)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.id,c.id FROM a,b JOIN c ON b.id=c.id ORDER BY a.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.id,a.id,b.id FROM (SELECT id FROM a WHERE id=2) x,(a JOIN b ON a.id=b.id)"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,g.result FROM (a JOIN generate_series(1,1) g ON a.id=g.result)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );

    let prepared =
        "SELECT a.id,b.id FROM a LEFT JOIN (b JOIN c ON b.id=c.id) ON a.id=b.id WHERE a.id>?";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Int(0)], false)
            .unwrap()
            .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Null],
        ]
    );

    for invalid in [
        "SELECT * FROM a LEFT JOIN (b JOIN c ON b.id=a.id) ON a.id=b.id",
        "SELECT * FROM a,b JOIN c ON a.id=c.id",
        "SELECT * FROM (a JOIN b ON a.id=b.id) AS j",
        "SELECT * FROM (dual JOIN b ON dual.id=b.id)",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
}

#[test]
fn join_checks_every_source_and_rechecks_after_revoke_including_prepare() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.l(id INT)",
        "CREATE TABLE d.r(id INT)",
        "INSERT INTO d.l VALUES(1)",
        "INSERT INTO d.r VALUES(1)",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SELECT ON TABLE d.l TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = fixture
        .engine
        .as_ref()
        .unwrap()
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_user(identity)
        .unwrap();
    let query = "SELECT l.id FROM (d.l l JOIN d.r r ON l.id=r.id) WHERE r.id=?";
    assert!(user.execute(query, &[Cell::Int(1)], false).is_err());
    assert!(user.execute(query, &[], true).is_err());
    // An empty build must not bypass authorization of the probe source.
    assert!(
        user.execute(
            "SELECT r.id FROM d.r r JOIN d.l l ON r.id=l.id WHERE l.id=0",
            &[],
            false,
        )
        .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE d.r TO reader");
    assert_eq!(user.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        user.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        user.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.r FROM reader");
    assert!(user.execute(query, &[Cell::Int(1)], false).is_err());
    assert!(user.execute(query, &[], true).is_err());
}

#[test]
fn join_reads_own_writes_and_rolls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE l(id INT)",
        "CREATE TABLE r(id INT)",
        "INSERT INTO l VALUES(1)",
        "BEGIN",
        "INSERT INTO r VALUES(1)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT l.id FROM l JOIN r ON l.id=r.id").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut session, "ROLLBACK");
    assert!(
        sql(&mut session, "SELECT l.id FROM l JOIN r ON l.id=r.id")
            .rows
            .is_empty()
    );
}

#[test]
fn join_tenants_and_views_remain_isolated() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = fixture.session();
    for (tenant, value) in [("a", 11), ("b", 22)] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {tenant} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let id = engine
            .internal_account_admin(tenant, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut session = engine.session_for_tenant(id).unwrap();
        sql(&mut session, "CREATE TABLE l(id INT)");
        sql(&mut session, "CREATE TABLE r(id INT)");
        sql(&mut session, &format!("INSERT INTO l VALUES({value})"));
        sql(&mut session, &format!("INSERT INTO r VALUES({value})"));
        assert_eq!(
            sql(&mut session, "SELECT l.id,r.id FROM l JOIN r ON l.id=r.id").rows,
            vec![vec![Cell::Int(value), Cell::Int(value)]]
        );
    }
    sql(&mut system, "CREATE TABLE t(id INT)");
    sql(&mut system, "CREATE VIEW v AS SELECT id FROM t");
    let query = "SELECT * FROM t JOIN v ON t.id=v.id";
    for prepare in [false, true] {
        let error = system.execute(query, &[], prepare).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"), "{query}");
        assert_eq!(error.message, "join shape is not implemented", "{query}");
    }
    assert!(
        sql(&mut system, "SELECT * FROM t,mo_catalog.mo_user")
            .rows
            .is_empty()
    );
}

#[test]
fn equi_join_hashes_composite_keys_without_enumerating_the_cartesian_product() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE l(k INT, v INT)",
        "CREATE TABLE r(k INT, v INT)",
        "INSERT INTO l SELECT result,result%7 FROM generate_series(1,1001) g",
        "INSERT INTO r SELECT result,result%7 FROM generate_series(1001,2001) g",
    ] {
        sql(&mut session, statement);
    }
    for (mode, expected) in [
        ("JOIN", 1),
        ("LEFT JOIN", 1001),
        ("RIGHT JOIN", 1001),
        ("FULL JOIN", 2001),
    ] {
        let query = format!("SELECT COUNT(*) FROM l {mode} r ON l.k=r.k AND l.v=r.v");
        assert_eq!(
            sql(&mut session, &query).rows,
            vec![vec![Cell::Int(expected)]],
            "{query}"
        );
    }

    // Residual predicates still run for every same-key candidate.
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.k,r.k FROM l FULL JOIN r ON l.k=r.k AND l.v=1 ORDER BY l.k,r.k"
        )
        .rows
        .len(),
        2002
    );

    for statement in [
        "CREATE TABLE duplicate_l(k INT, v INT)",
        "CREATE TABLE duplicate_r(k INT, v INT)",
        "INSERT INTO duplicate_l VALUES(1,10),(1,11)",
        "INSERT INTO duplicate_r VALUES(1,20),(1,21)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT duplicate_l.v,duplicate_r.v FROM duplicate_l JOIN duplicate_r ON duplicate_l.k=duplicate_r.k ORDER BY duplicate_l.v,duplicate_r.v"
        )
        .rows,
        vec![
            vec![Cell::Int(10), Cell::Int(20)],
            vec![Cell::Int(10), Cell::Int(21)],
            vec![Cell::Int(11), Cell::Int(20)],
            vec![Cell::Int(11), Cell::Int(21)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT duplicate_l.v,duplicate_r.v FROM duplicate_l RIGHT JOIN duplicate_r ON duplicate_l.k=duplicate_r.k ORDER BY duplicate_r.v,duplicate_l.v"
        )
        .rows,
        vec![
            vec![Cell::Int(10), Cell::Int(20)],
            vec![Cell::Int(11), Cell::Int(20)],
            vec![Cell::Int(10), Cell::Int(21)],
            vec![Cell::Int(11), Cell::Int(21)],
        ]
    );

    // Signed/unsigned equality has a compatible value domain but distinct key
    // representations, so it retains the nested-loop fallback.
    for statement in [
        "CREATE TABLE signed_values(v INT)",
        "CREATE TABLE unsigned_values(v BIGINT UNSIGNED)",
        "INSERT INTO signed_values VALUES(1),(-1)",
        "INSERT INTO unsigned_values VALUES(1),(2)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT signed_values.v FROM signed_values JOIN unsigned_values ON signed_values.v=unsigned_values.v"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn join_streams_matches_into_aggregates_top_n_and_early_limit() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE x1(a INT,b INT)",
        "INSERT INTO x1 VALUES(1,1),(2,2),(3,3)",
        "INSERT INTO x1 SELECT 42,result FROM generate_series(1,20000,1) g",
        "INSERT INTO x1 VALUES(10,10),(20,20)",
        "CREATE TABLE x2(a INT,b INT)",
        "INSERT INTO x2 VALUES(1,1),(2,2),(3,3),(42,1),(42,2),(42,3),(42,4),(42,5),(10,10),(20,20)",
    ] {
        sql(&mut session, statement);
    }
    let join = "x2 INNER JOIN x1 ON x1.a=x2.a";
    assert_eq!(
        sql(&mut session, &format!("SELECT COUNT(*) FROM {join}")).rows,
        vec![vec![Cell::Int(100005)]]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT x2.a,COUNT(*) FROM {join} GROUP BY x2.a ORDER BY x2.a"),
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(10), Cell::Int(1)],
            vec![Cell::Int(20), Cell::Int(1)],
            vec![Cell::Int(42), Cell::Int(100000)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT x2.a,x2.b,x1.a,x1.b FROM {join} ORDER BY x1.a,x2.b,x1.b LIMIT 10"),
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(2), Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(3), Cell::Int(3), Cell::Int(3)],
            vec![Cell::Int(10), Cell::Int(10), Cell::Int(10), Cell::Int(10)],
            vec![Cell::Int(20), Cell::Int(20), Cell::Int(20), Cell::Int(20)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(1)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(2)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(3)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(4)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(5)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!(
                "SELECT x2.a,x2.b,x1.a,x1.b FROM {join} ORDER BY x1.a,x2.b,x1.b LIMIT 4 OFFSET 5"
            ),
        )
        .rows,
        vec![
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(1)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(2)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(3)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(4)],
        ]
    );

    sql(&mut session, "CREATE TABLE many_values(v INT)");
    sql(
        &mut session,
        "INSERT INTO many_values SELECT result FROM generate_series(1,1001,1) g",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.v,b.v FROM many_values a CROSS JOIN many_values b LIMIT 1",
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
}

#[test]
fn nested_and_derived_join_probes_stream_into_parent_consumers() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE x1(a INT,b INT)",
        "INSERT INTO x1 VALUES(1,1),(2,2),(3,3)",
        "INSERT INTO x1 SELECT 42,result FROM generate_series(1,6000,1) g",
        "INSERT INTO x1 VALUES(10,10),(20,20)",
        "CREATE TABLE x2(a INT,b INT)",
        "INSERT INTO x2 VALUES(1,1),(2,2),(3,3),(42,1),(42,2),(42,3),(42,4),(42,5),(10,10),(20,20)",
        "CREATE TABLE z(a INT)",
        "INSERT INTO z VALUES(1),(42)",
    ] {
        sql(&mut session, statement);
    }
    let nested = "(x2 INNER JOIN x1 ON x1.a=x2.a) INNER JOIN z ON z.a=x1.a";
    assert_eq!(
        sql(&mut session, &format!("SELECT COUNT(*) FROM {nested}")).rows,
        vec![vec![Cell::Int(30001)]]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT x2.a,x2.b,x1.a,x1.b FROM {nested} LIMIT 1"),
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1), Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT j.a,j.b,j.c,j.d FROM (\
                SELECT x2.a AS a,x2.b AS b,x1.a AS c,x1.b AS d \
                FROM x2 INNER JOIN x1 ON x1.a=x2.a\
            ) j INNER JOIN z ON z.a=j.c \
            ORDER BY j.c,j.b,j.d LIMIT 4 OFFSET 1",
        )
        .rows,
        vec![
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(1)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(2)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(3)],
            vec![Cell::Int(42), Cell::Int(1), Cell::Int(42), Cell::Int(4)],
        ]
    );
}

#[test]
fn comma_where_equijoins_reorder_connected_inner_sources() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(
        &mut session,
        "INSERT INTO t SELECT result FROM generate_series(1,1001,1) g",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM t a,t b,t c WHERE a.id=c.id AND b.id=c.id",
        )
        .rows,
        vec![vec![Cell::Int(1001)]]
    );
}

#[test]
fn filtered_comma_join_preserves_duplicates_and_null_keys() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE selected_keys(id INT PRIMARY KEY, enabled INT)",
        "INSERT INTO selected_keys VALUES(1,1),(2,0),(3,1)",
        "INSERT INTO selected_keys SELECT result,0 FROM generate_series(100,2200,1) g",
        "CREATE TABLE events(id INT PRIMARY KEY, key_id INT, owner_id INT)",
        "INSERT INTO events VALUES(1,1,10),(2,1,10),(3,2,10),(4,NULL,10),(5,3,NULL)",
        "INSERT INTO events SELECT result,result,10 FROM generate_series(100,2200,1) g",
        "CREATE TABLE owners(id INT PRIMARY KEY)",
        "INSERT INTO owners VALUES(10)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM events e, owners o, selected_keys k \
             WHERE e.key_id=k.id AND e.owner_id=o.id AND k.enabled=1",
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn inner_join_filters_stored_leaves_before_building_inputs() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE one_row(v INT)");
    sql(&mut session, "INSERT INTO one_row VALUES(1)");
    sql(
        &mut session,
        "CREATE TABLE wide_rows(id INT, payload VARCHAR(1000))",
    );
    for (first, last) in [(1, 10_000), (10_001, 20_000)] {
        sql(
            &mut session,
            &format!(
                "INSERT INTO wide_rows SELECT result,REPEAT('x',1000) FROM generate_series({first},{last},1) g"
            ),
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM one_row o,wide_rows w WHERE w.id=0",
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );

    sql(&mut session, "CREATE TABLE many_keys(id INT PRIMARY KEY)");
    sql(
        &mut session,
        "INSERT INTO many_keys SELECT result FROM generate_series(1,100001,1) g",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM many_keys m JOIN one_row o ON m.id=o.v",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn primary_key_lookup_joins_avoid_materializing_matching_rows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE one_row(v INT)",
        "INSERT INTO one_row VALUES(1)",
        "CREATE TABLE many_keys(id INT PRIMARY KEY)",
        "INSERT INTO many_keys SELECT result FROM generate_series(1,100001,1) g",
        "CREATE TABLE lookup_filter(id INT PRIMARY KEY,ignored INT,pad INT,amount DECIMAL(12,2))",
        "INSERT INTO lookup_filter SELECT result,-1,CASE WHEN result=1 THEN 999 ELSE 0 END,CAST(12.50 AS DECIMAL(12,2)) FROM generate_series(1,30001,1) g",
        "CREATE TABLE order_head(id INT PRIMARY KEY)",
        "INSERT INTO order_head VALUES(1)",
        "CREATE TABLE order_lines(order_id INT,line_id INT,payload VARCHAR(1000),PRIMARY KEY(order_id,line_id))",
        "INSERT INTO order_lines SELECT 1,result,REPEAT('x',1000) FROM generate_series(1,5001,1) g",
        "CREATE TABLE wide_rows(id INT,payload VARCHAR(30000))",
        "INSERT INTO wide_rows SELECT 1,REPEAT('x',30000) FROM generate_series(1,201,1) g",
        "CREATE TABLE wide_left(id INT,payload VARCHAR(30000))",
        "INSERT INTO wide_left SELECT result,REPEAT('l',30000) FROM generate_series(1,101,1) g",
        "CREATE TABLE wide_right(customer_id INT,payload VARCHAR(30000))",
        "INSERT INTO wide_right SELECT result,REPEAT('r',30000) FROM generate_series(1,201,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT v FROM one_row) o JOIN many_keys m ON o.v=m.id",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(m.amount) FROM (SELECT v FROM one_row) o JOIN lookup_filter m ON o.v=m.id AND m.pad=999",
        )
        .rows,
        vec![vec![Cell::Decimal("12.50".into())]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT id FROM order_head) h JOIN order_lines l ON h.id=l.order_id",
        )
        .rows,
        vec![vec![Cell::Int(5001)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT v FROM one_row) o LEFT JOIN many_keys m ON o.v=m.id",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT v FROM one_row) o JOIN many_keys m ON (o.v=m.id AND m.id>0) OR (o.v=m.id AND m.id<0)",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT id FROM order_head) h WHERE EXISTS(SELECT payload FROM order_lines l WHERE l.order_id=h.id AND l.line_id=5001 ORDER BY l.payload)",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT id FROM order_head) h WHERE EXISTS(SELECT m.id FROM order_lines l JOIN many_keys m ON m.id=l.line_id WHERE l.order_id=h.id AND m.id=5001)",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT v FROM one_row) o JOIN wide_rows w ON o.v=w.id",
        )
        .rows,
        vec![vec![Cell::Int(201)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(LENGTH(r.payload)) FROM wide_left l LEFT JOIN wide_right r ON l.id=r.customer_id",
        )
        .rows,
        vec![vec![Cell::Int(3_030_000)]]
    );

    let wide_columns = (0..60)
        .map(|index| format!(",p{index} INT"))
        .collect::<String>();
    sql(
        &mut session,
        &format!(
            "CREATE TABLE wide_lookup(id INT PRIMARY KEY,payload VARCHAR(4000){wide_columns})"
        ),
    );
    sql(
        &mut session,
        "INSERT INTO wide_lookup(id,payload) SELECT result,REPEAT('w',4000) FROM generate_series(1,30001,1) g",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM many_keys m JOIN wide_lookup w ON m.id=w.id \
             WHERE w.id IN (SELECT v FROM one_row)",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn filtered_primary_lookup_retries_after_wide_build_overflow() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE one_row(v INT)",
        "INSERT INTO one_row VALUES(1)",
        "CREATE TABLE filtered_large(id INT PRIMARY KEY,payload TEXT,allowed INT)",
        "INSERT INTO filtered_large VALUES(2,'ok',1),(3,'no',0)",
        "CREATE TABLE repeated_probe(v INT)",
        "INSERT INTO repeated_probe VALUES(2),(2),(3),(NULL),(4)",
    ] {
        sql(&mut session, statement);
    }
    session
        .execute(
            "INSERT INTO filtered_large VALUES(1,?,1)",
            &[Cell::Text("x".repeat(4_194_304))],
            false,
        )
        .unwrap();
    assert_eq!(
        sql(
            &mut session,
            "SELECT LENGTH(w.payload) FROM (SELECT v FROM one_row) o \
             JOIN filtered_large w ON o.v=w.id AND w.allowed=1",
        )
        .rows,
        vec![vec![Cell::Int(4_194_304)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM repeated_probe p \
             JOIN filtered_large w ON p.v=w.id AND w.allowed=1",
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn unqualified_comma_edges_avoid_disconnected_prefix() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE reorder_part(p_partkey INT PRIMARY KEY)",
        "INSERT INTO reorder_part SELECT result FROM generate_series(1,20000,1) g",
        "CREATE TABLE reorder_supplier(s_suppkey INT PRIMARY KEY)",
        "INSERT INTO reorder_supplier SELECT result FROM generate_series(1,1000,1) g",
        "CREATE TABLE reorder_line(l_orderkey INT,l_linenumber INT,l_partkey INT,l_suppkey INT,l_quantity INT,PRIMARY KEY(l_orderkey,l_linenumber))",
        "INSERT INTO reorder_line SELECT result,1,result%20000+1,result%1000+1,result FROM generate_series(1,30001,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(l_quantity) FROM reorder_part,reorder_supplier,reorder_line \
             WHERE p_partkey=l_partkey AND s_suppkey=l_suppkey",
        )
        .rows,
        vec![vec![Cell::Int(450_045_001)]]
    );
}

#[test]
fn necessary_local_filters_precede_unfiltered_comma_sources() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE filter_supplier(s_suppkey INT PRIMARY KEY,s_nationkey INT)",
        "INSERT INTO filter_supplier SELECT result,result%100 FROM generate_series(1,1000,1) g",
        "CREATE TABLE filter_nation(n_nationkey INT PRIMARY KEY,n_regionkey INT,n_name VARCHAR(10))",
        "INSERT INTO filter_nation SELECT result,CASE WHEN result<=20 THEN 1 ELSE 2 END,CASE result WHEN 1 THEN 'FRANCE' WHEN 2 THEN 'ARGENTINA' ELSE 'OTHER' END FROM generate_series(1,100,1) g",
        "CREATE TABLE filter_region(r_regionkey INT PRIMARY KEY,r_name VARCHAR(10))",
        "INSERT INTO filter_region VALUES(1,'ASIA'),(2,'EUROPE')",
        "CREATE TABLE filter_orders(o_orderkey INT PRIMARY KEY,o_custkey INT,o_payload VARCHAR(5000))",
        "INSERT INTO filter_orders SELECT result,result,REPEAT('o',5000) FROM generate_series(1,10001,1) g",
        "CREATE TABLE filter_customer(c_custkey INT PRIMARY KEY,c_nationkey INT)",
        "INSERT INTO filter_customer SELECT result,(result%1000+1)%100 FROM generate_series(1,10001,1) g",
        "CREATE TABLE filter_line(l_orderkey INT,l_linenumber INT,l_suppkey INT,l_quantity INT,l_payload VARCHAR(14000),PRIMARY KEY(l_orderkey,l_linenumber))",
        "INSERT INTO filter_line SELECT result,1,result%1000+1,result,REPEAT('l',14000) FROM generate_series(1,10001,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(LENGTH(l_payload)) FROM \
             filter_supplier,filter_line,filter_orders,filter_customer,filter_nation n1 \
             WHERE s_suppkey=l_suppkey AND o_orderkey=l_orderkey \
             AND c_custkey=o_custkey AND s_nationkey=n1.n_nationkey \
             AND (n1.n_name='FRANCE' OR n1.n_name='ARGENTINA') AND l_quantity>0",
        )
        .rows,
        vec![vec![Cell::Int(2_814_000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(LENGTH(l_payload)) FROM \
             filter_supplier,filter_line,filter_orders,filter_nation \
             WHERE s_suppkey=l_suppkey AND o_orderkey=l_orderkey \
             AND s_nationkey=n_nationkey AND n_name='FRANCE' \
             AND l_quantity>0 AND o_custkey>0",
        )
        .rows,
        vec![vec![Cell::Int(1_400_000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(LENGTH(l_payload)) FROM \
             filter_customer,filter_orders,filter_supplier,filter_line,filter_nation,filter_region \
             WHERE c_custkey=o_custkey AND o_orderkey=l_orderkey \
             AND s_suppkey=l_suppkey AND c_nationkey=s_nationkey \
             AND s_nationkey=n_nationkey AND n_regionkey=r_regionkey \
             AND r_name='ASIA' AND o_custkey>0",
        )
        .rows,
        vec![vec![Cell::Int(28_014_000)]]
    );
}

#[test]
fn or_branch_necessary_predicates_avoid_cross_product() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE or_part(id INT PRIMARY KEY,brand INT)",
        "INSERT INTO or_part SELECT result,result%3 FROM generate_series(1,30001,1) g",
    ] {
        sql(&mut session, statement);
    }
    sql(
        &mut session,
        "CREATE TABLE or_line(id INT PRIMARY KEY,part_id INT,qty INT,allowed INT,payload VARCHAR(5000))",
    );
    sql(
        &mut session,
        "INSERT INTO or_line SELECT result,result,result%60,result%2,REPEAT('l',5000) FROM generate_series(1,30001,1) g",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(LENGTH(l.payload)) FROM or_line l,or_part p WHERE \
             (p.id=l.part_id AND p.brand=0 AND l.qty BETWEEN 0 AND 2 AND l.allowed=0) OR \
             (p.id=l.part_id AND p.brand=1 AND l.qty BETWEEN 10 AND 12 AND l.allowed=0) OR \
             (p.id=l.part_id AND p.brand=2 AND l.qty BETWEEN 20 AND 22 AND l.allowed=0)",
        )
        .rows,
        vec![vec![Cell::Int(7_500_000)]]
    );
}

#[test]
fn join_enforces_work_budget_even_when_no_pairs_match() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT)");
    let values = std::iter::repeat_n("(1)", 1001)
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut session, &format!("INSERT INTO t VALUES {values}"));
    for query in [
        "SELECT COUNT(*) FROM t a JOIN t b ON a.id<>b.id",
        "SELECT COUNT(*) FROM (SELECT REPEAT('x',30000) AS v FROM t LIMIT 20) a JOIN t b ON a.v IS NOT NULL",
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 1037);
    }
}

#[test]
fn second_sql_definition_cannot_replace_a_view_source_on_reopen() {
    use mors_kernel::engine::Engine;

    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.l(id INT)",
        "CREATE TABLE d.r(id INT)",
        "CREATE VIEW d.v AS SELECT id FROM d.l",
    ] {
        sql(&mut session, statement);
    }
    drop(session);
    fixture.engine.take();
    let alter = |bytes: &[u8]| {
        let mut definition: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        definition["sql"] = "SELECT l.id FROM d.l l JOIN d.r r ON l.id=r.id".into();
        serde_json::to_vec(&definition).unwrap()
    };
    {
        let db = rocksdb::DB::open(
            &rocksdb::Options::default(),
            fixture.path.join("mors.rocks"),
        )
        .unwrap();
        let key = b"\x01view_definitions_v1\0d.v";
        let encoded = alter(&db.get(key).unwrap().unwrap());
        db.put(key, encoded).unwrap();
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
fn external_join_preserves_outer_rows_nulls_duplicates_and_early_stop() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for table in ["external_l", "external_r"] {
        sql(
            &mut session,
            &format!("CREATE TABLE {table}(id INT,payload VARCHAR(30000))"),
        );
        sql(
            &mut session,
            &format!(
                "INSERT INTO {table} SELECT CASE WHEN result%50=0 THEN NULL ELSE result%50 END,\
                 REPEAT('x',30000) FROM generate_series(1,150,1) g"
            ),
        );
    }
    for (mode, expected) in [
        ("JOIN", [441, 441, 441]),
        ("LEFT JOIN", [444, 444, 441]),
        ("RIGHT JOIN", [444, 441, 444]),
        ("FULL JOIN", [447, 444, 444]),
    ] {
        let query = format!(
            "SELECT COUNT(*),COUNT(l.payload),COUNT(r.payload) FROM \
             external_l l {mode} external_r r ON l.id=r.id"
        );
        assert_eq!(
            sql(&mut session, &query).rows,
            vec![expected.into_iter().map(Cell::Int).collect::<Vec<_>>()],
            "{query}"
        );
    }
    let residual = "SELECT COUNT(*),COUNT(l.payload),COUNT(r.payload) FROM \
                    external_l l LEFT JOIN external_r r \
                    ON l.id=r.id AND l.id<>1";
    assert_eq!(
        sql(&mut session, residual).rows,
        vec![vec![Cell::Int(438), Cell::Int(438), Cell::Int(432)]]
    );
    let query = "SELECT COUNT(*),COUNT(l.payload),COUNT(r.payload) FROM \
                 external_l l JOIN external_r r ON l.id=r.id";
    let mut reader = fixture.session();
    sql(&mut reader, "BEGIN");
    let snapshot = sql(&mut reader, query).rows;
    assert_eq!(
        snapshot,
        vec![vec![Cell::Int(441), Cell::Int(441), Cell::Int(441)]]
    );
    sql(
        &mut session,
        "INSERT INTO external_l VALUES(1,REPEAT('y',30000))",
    );
    assert_eq!(sql(&mut reader, query).rows, snapshot);
    sql(&mut reader, "COMMIT");
    assert_eq!(
        sql(&mut reader, query).rows,
        vec![vec![Cell::Int(444), Cell::Int(444), Cell::Int(444)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT LENGTH(l.payload),LENGTH(r.payload) FROM \
             external_l l JOIN external_r r ON l.id=r.id LIMIT 1"
        )
        .rows,
        vec![vec![Cell::Int(30000), Cell::Int(30000)]]
    );
}

#[test]
fn projected_probe_uses_the_compacted_schema_for_hash_key_types() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE facts(a INT,b INT,c INT,d INT,value INT,lookup_id INT)",
        "CREATE TABLE dimension(id INT PRIMARY KEY)",
        "INSERT INTO facts VALUES(0,0,0,0,101,7),(0,0,0,0,102,8),(0,0,0,0,103,9)",
        "INSERT INTO dimension VALUES(7)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT f.value FROM facts f JOIN dimension d ON f.lookup_id=d.id"
        )
        .rows,
        vec![vec![Cell::Int(101)]]
    );
}

#[test]
fn joined_date_comparison_after_skipped_stored_columns() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE projection_gate(id INT PRIMARY KEY)",
        "INSERT INTO projection_gate VALUES(1),(2)",
        "CREATE TABLE projection_fact(k INT,unused INT,s INT,line INT,extra INT,ship DATE,commit_date DATE,receipt_date DATE,PRIMARY KEY(k,line))",
        "INSERT INTO projection_fact VALUES(1,888,1,2,777,'2020-01-01','2020-01-02','2020-01-03'),(2,888,2,3,777,'2020-01-01','2020-01-03','2020-01-02')",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(sql(&mut session, "SELECT f.k FROM projection_fact f,projection_gate g WHERE f.s=g.id AND f.receipt_date>f.commit_date").rows, vec![vec![Cell::Int(1)]]);
}

fn prepare_join(source: &str, key: &str, expected: Option<(u16, &str)>) {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(k INT)");
    sql(&mut s, "INSERT INTO t VALUES(1),(2)");
    sql(&mut s, "CREATE VIEW vt AS SELECT k FROM t");
    let q = format!("SELECT t.k FROM t JOIN {source} b ON b.{key}=t.k");
    let explain = sql(&mut s, &format!("EXPLAIN {q}"));
    assert_eq!(explain.columns[0].name, "TP QUERY PLAN");
    let operator = if source.starts_with("generate_series") {
        "TableFunction"
    } else if source.contains("UNION ALL") {
        "Union(ALL)"
    } else {
        "View"
    };
    assert!(
        explain
            .rows
            .iter()
            .any(|row| matches!(&row[0], Cell::Text(plan) if plan.contains(operator))),
        "{:?}",
        explain.rows
    );
    let prepared = s.execute(&q, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(
        serde_json::to_value(&prepared.columns).unwrap(),
        serde_json::to_value(sql(&mut s, "SELECT t.k FROM t").columns).unwrap()
    );
    assert_eq!(prepared.parameters, 0);
    let result = s.execute(&q, &[], false);
    if let Some(error) = expected {
        let e = result.unwrap_err();
        assert_eq!((e.code, e.state), error);
    } else {
        assert_eq!(result.unwrap().rows, [[Cell::Int(1)], [Cell::Int(2)]]);
    }
}
#[test]
fn prepare_join_union() {
    prepare_join(
        "(SELECT k+9223372036854775807 AS x FROM t UNION ALL SELECT k FROM t)",
        "x",
        Some((1264, "22003")),
    );
}
#[test]
fn prepare_join_view() {
    prepare_join(
        "(SELECT k+9223372036854775807 AS x FROM vt)",
        "x",
        Some((1264, "22003")),
    );
}
#[test]
fn prepare_join_zero_step() {
    prepare_join("generate_series(1,2,0)", "result", Some((20101, "HY000")));
}
#[test]
fn prepare_join_series() {
    prepare_join("generate_series(1,2,1)", "result", None);
}
