use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Reply};

fn ids(reply: Reply) -> Vec<i64> {
    reply
        .rows
        .into_iter()
        .map(|row| match row[0] {
            Cell::Int(value) => value,
            ref other => panic!("expected BIGINT id, got {other:?}"),
        })
        .collect()
}

#[test]
fn joined_fulltext_uses_source_corpus_and_safe_leaf_candidates() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for name in ["docs", "docs_scan"] {
        sql(
            &mut s,
            &format!(
                "CREATE TABLE {name}(id INT PRIMARY KEY, body TEXT, category INT{})",
                if name == "docs_scan" {
                    ", FULLTEXT INDEX ft(body)"
                } else {
                    ""
                }
            ),
        );
        sql(
            &mut s,
            &format!(
                "INSERT INTO {name} VALUES (1,'red blue red',1),(2,'red green',2),(3,'blue green',1),(4,NULL,1),(5,'yellow',2)"
            ),
        );
    }
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
    sql(
        &mut s,
        "CREATE TABLE replies(id INT PRIMARY KEY, doc_id INT, body TEXT)",
    );
    sql(
        &mut s,
        "INSERT INTO replies VALUES (10,1,'green red'),(11,1,'blue'),(12,2,'yellow'),(13,99,'red'),(14,4,NULL)",
    );
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON replies(body)");
    let predicates = [
        "MATCH(d.body) AGAINST('red blue' IN BOOLEAN MODE)",
        "MATCH(d.body) AGAINST('+red -blue' IN BOOLEAN MODE)",
        "MATCH(d.body) AGAINST('\"red blue\"' IN BOOLEAN MODE)",
        "(MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) OR MATCH(d.body) AGAINST('blue' IN BOOLEAN MODE)) AND d.category=1",
        "MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) OR r.id=12",
        "MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) AND MATCH(r.body) AGAINST('green' IN BOOLEAN MODE)",
        "MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) OR MATCH(r.body) AGAINST('blue' IN BOOLEAN MODE)",
        "NOT MATCH(r.body) AGAINST('red' IN BOOLEAN MODE)",
    ];
    let compare = |s: &mut mors_kernel::engine::Session| {
        for join in ["JOIN", "LEFT JOIN", "RIGHT JOIN"] {
            for predicate in predicates {
                let query = |table| {
                    format!(
                        "SELECT d.id,r.id FROM {table} d {join} replies r ON d.id=r.doc_id WHERE {predicate} ORDER BY d.id,r.id"
                    )
                };
                assert_eq!(
                    sql(s, &query("docs")).rows,
                    sql(s, &query("docs_scan")).rows,
                    "{join} {predicate}"
                );
            }
        }
    };
    compare(&mut s);
    let score = sql(
        &mut s,
        "SELECT id,MATCH(body) AGAINST('red' IN BOOLEAN MODE) AS score FROM docs WHERE MATCH(body) AGAINST('red' IN BOOLEAN MODE) ORDER BY id",
    );
    let joined = sql(
        &mut s,
        "SELECT d.id,MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) AS score FROM docs d JOIN replies r ON d.id=r.doc_id WHERE MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) ORDER BY d.id,r.id",
    );
    assert_eq!(
        joined.rows,
        vec![
            score.rows[0].clone(),
            score.rows[0].clone(),
            score.rows[1].clone()
        ]
    );
    assert!(s.execute("SELECT d.id FROM docs d JOIN replies r ON d.id=r.doc_id WHERE MATCH(body) AGAINST('red')", &[], false).is_err());
    assert!(s.execute("SELECT d.id FROM docs d JOIN replies r ON d.id=r.doc_id WHERE MATCH(missing.body) AGAINST('red')", &[], false).is_err());
    assert!(s.execute("SELECT d.id FROM docs d JOIN replies r ON d.id=r.doc_id WHERE MATCH(d.body) AGAINST('red') > 0.5", &[], false).is_err());
    assert!(s.execute("SELECT d.id FROM docs d LEFT JOIN replies r ON d.id=r.doc_id AND MATCH(r.body) AGAINST('red') > 0.5", &[], false).is_err());
    assert!(s.execute("SELECT d.id FROM docs d JOIN replies r ON d.id=r.doc_id WHERE MATCH(`__mors_fulltext_qualified_v1:[\"d\",\"body\"]`) AGAINST('red')", &[], false).is_err());
    assert!(s.execute("SELECT d.id FROM (docs d JOIN replies r ON d.id=r.doc_id AND MATCH(d.body) AGAINST('red')) JOIN docs_scan x ON d.id=x.id", &[], false).is_err());
    for join in ["JOIN", "LEFT JOIN", "RIGHT JOIN"] {
        for predicate in [
            "MATCH(d.body) AGAINST('red' IN BOOLEAN MODE)",
            "MATCH(r.body) AGAINST('red' IN BOOLEAN MODE)",
            "MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) AND MATCH(r.body) AGAINST('green' IN BOOLEAN MODE)",
            "MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) OR MATCH(r.body) AGAINST('blue' IN BOOLEAN MODE)",
        ] {
            let query = |table| {
                format!(
                    "SELECT d.id,r.id FROM {table} d {join} replies r ON d.id=r.doc_id AND ({predicate}) ORDER BY d.id,r.id"
                )
            };
            assert_eq!(
                sql(&mut s, &query("docs")).rows,
                sql(&mut s, &query("docs_scan")).rows,
                "{join} {predicate}"
            );
        }
    }
    let left = sql(
        &mut s,
        "SELECT d.id,r.id FROM docs d LEFT JOIN replies r ON d.id=r.doc_id AND MATCH(r.body) AGAINST('red' IN BOOLEAN MODE) ORDER BY d.id",
    );
    assert_eq!(
        left.rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Null],
            vec![Cell::Int(3), Cell::Null],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null]
        ]
    );
    let preserved = sql(
        &mut s,
        "SELECT d.id,r.id FROM docs d LEFT JOIN replies r ON d.id=r.doc_id AND MATCH(d.body) AGAINST('red' IN BOOLEAN MODE) ORDER BY d.id,r.id",
    );
    assert_eq!(preserved.rows.len(), 6);
    assert!(preserved.rows.contains(&vec![Cell::Int(3), Cell::Null]));
    assert!(s.execute("SELECT d.id FROM docs d JOIN replies r ON d.id=r.doc_id WHERE MATCH(d.body,r.body) AGAINST('red')", &[], false).is_err());
    sql(&mut s, "BEGIN");
    for table in ["docs", "docs_scan"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='red blue' WHERE id=2"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=1"));
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES (6,'red blue',1)"),
        );
    }
    compare(&mut s);
    sql(&mut s, "ROLLBACK");
    compare(&mut s);
}

#[test]
fn boolean_postings_match_scan_for_phrases_combinations_and_rollback() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE indexed(id INT PRIMARY KEY, body TEXT, category INT)",
    );
    // Inline indexes lack a posting completion marker and use the scan path.
    sql(
        &mut s,
        "CREATE TABLE scanned(id INT PRIMARY KEY, body TEXT, category INT, FULLTEXT INDEX ft(body))",
    );
    for table in ["indexed", "scanned"] {
        sql(
            &mut s,
            &format!(
                "INSERT INTO {table} VALUES (1,'red blue red',1),(2,'red green',2),(3,'blue green',1),(4,'red blue',NULL),(5,NULL,1),(6,'yellow',2),(7,'reddish blue',1)"
            ),
        );
    }
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON indexed(body)");
    let predicates = [
        "MATCH(body) AGAINST('red blue' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('+red +blue' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('+red -blue' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('+red blue' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('re* -green' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('\"red blue\"' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('+(red blue) -green' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('red' IN BOOLEAN MODE) AND (category=1 OR category IS NULL)",
        "MATCH(body) AGAINST('red' IN BOOLEAN MODE) OR category=2",
        "MATCH(body) AGAINST('red' IN BOOLEAN MODE) OR MATCH(body) AGAINST('green' IN BOOLEAN MODE)",
        "(MATCH(body) AGAINST('red' IN BOOLEAN MODE) OR MATCH(body) AGAINST('green' IN BOOLEAN MODE)) AND category=1",
        "NOT MATCH(body) AGAINST('red' IN BOOLEAN MODE)",
        "MATCH(body) AGAINST('red' IN BOOLEAN MODE) AND MATCH(body) AGAINST('blue' IN BOOLEAN MODE)",
    ];
    let compare = |s: &mut mors_kernel::engine::Session| {
        for predicate in predicates {
            let query = |table| {
                format!(
                    "SELECT id,MATCH(body) AGAINST('red blue' IN BOOLEAN MODE) AS score FROM {table} WHERE {predicate} ORDER BY id"
                )
            };
            assert_eq!(
                sql(s, &query("indexed")).rows,
                sql(s, &query("scanned")).rows,
                "{predicate}"
            );
        }
    };
    compare(&mut s);
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM indexed WHERE MATCH(body) AGAINST('red blue' IN BOOLEAN MODE) ORDER BY id"
        )),
        vec![1, 2, 3, 4, 7]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM indexed WHERE MATCH(body) AGAINST('+red -blue' IN BOOLEAN MODE) ORDER BY id"
        )),
        vec![2]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM indexed WHERE MATCH(body) AGAINST('\"red blue\"' IN BOOLEAN MODE) ORDER BY id"
        )),
        vec![1, 4]
    );
    sql(&mut s, "BEGIN");
    for table in ["indexed", "scanned"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='red blue' WHERE id=2"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=1"));
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES (8,'red blue',1)"),
        );
    }
    compare(&mut s);
    sql(&mut s, "ROLLBACK");
    compare(&mut s);
}

#[test]
fn relational_membership_preserves_results_and_session_transactions() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let mut other = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, body TEXT, category INT)",
    );
    sql(
        &mut s,
        "INSERT INTO docs VALUES (1,'red blue',1),(2,'red blue',2),(3,'red blue',NULL),(4,'blue',1)",
    );
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
    let query = "SELECT id,MATCH(body) AGAINST('red blue') AS score FROM docs WHERE MATCH(body) AGAINST('red blue') AND category=1 ORDER BY id";
    let baseline = sql(&mut s, query).rows;
    assert_eq!(baseline.len(), 1);
    sql(&mut s, "SET fulltext_bloom_filter_pushdown=ON");
    assert_eq!(
        sql(&mut s, "SELECT @@fulltext_bloom_filter_pushdown").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut other, "SELECT @@fulltext_bloom_filter_pushdown").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(sql(&mut s, query).rows, baseline);
    assert!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red') AND category=99"
        )
        .rows
        .is_empty()
    );
    assert!(
        s.execute("SET fulltext_bloom_filter_pushdown=2", &[], false)
            .is_err()
    );
    assert!(
        s.execute("SET GLOBAL fulltext_bloom_filter_pushdown=1", &[], false)
            .is_err()
    );
    assert!(
        s.execute("SELECT @@global.fulltext_bloom_filter_pushdown", &[], false)
            .is_err()
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE docs SET category=1 WHERE id=2");
    sql(&mut s, "DELETE FROM docs WHERE id=1");
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red blue') AND category=1"
        )),
        vec![2]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, query).rows, baseline);
    sql(&mut s, "SET fulltext_bloom_filter_pushdown=DEFAULT");
    assert_eq!(
        sql(&mut s, "SELECT @@fulltext_bloom_filter_pushdown").rows,
        vec![vec![Cell::Int(0)]]
    );
}

fn seed_english_and_cjk(s: &mut mors_kernel::engine::Session) {
    sql(
        s,
        "CREATE TABLE src(id BIGINT PRIMARY KEY, body VARCHAR, title TEXT)",
    );
    sql(
        s,
        "INSERT INTO src VALUES\
         (0,'color is red','t1'),(1,'car is yellow','crazy car'),\
         (2,'sky is blue','no limit'),(3,'blue is not red','colorful'),\
         (4,'遠東兒童中文','遠東兒童中文'),(5,'彩圖及照片','遠東兒童中文'),\
         (6,'教學指引','中文短篇小說'),(7,'59個簡單的英文和中文短篇小說','適合初學者'),\
         (8,NULL,'NOT INCLUDED'),(9,'NOT INCLUDED BODY',NULL),(10,NULL,NULL)",
    );
}

#[test]
fn default_and_ngram_match_scores_ordering_and_catalog() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    seed_english_and_cjk(&mut s);
    sql(&mut s, "SET experimental_fulltext_index=1");
    sql(&mut s, "SET ft_relevancy_algorithm='TF-IDF'");
    assert_eq!(
        sql(&mut s, "SELECT @@ft_relevancy_algorithm").rows,
        vec![vec![Cell::Text("TF-IDF".into())]]
    );

    sql(&mut s, "CREATE FULLTEXT INDEX ftidx ON src(body,title)");
    assert!(
        s.execute(
            "CREATE FULLTEXT INDEX duplicate_ft ON src(title,body)",
            &[],
            false
        )
        .unwrap_err()
        .message
        .contains("same column")
    );
    assert!(
        s.execute(
            "SELECT * FROM src WHERE MATCH(body) AGAINST('red')",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        s.execute(
            "SELECT * FROM src WHERE MATCH(body,title) AGAINST('+]]]')",
            &[],
            false,
        )
        .is_err()
    );
    sql(&mut s, "ALTER TABLE src ADD FULLTEXT INDEX body_ft(body)");

    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('red')"
        )),
        vec![0, 3]
    );
    let projected = sql(
        &mut s,
        "SELECT id,MATCH(body,title) AGAINST('is red' IN NATURAL LANGUAGE MODE) AS score FROM src",
    );
    assert_eq!(projected.rows.len(), 1);
    assert_eq!(projected.rows[0][0], Cell::Int(0));
    assert_eq!(projected.rows[0][1], Cell::Float(f64::from(1.6311431f32)));
    let body_only = sql(
        &mut s,
        "SELECT id,MATCH(body) AGAINST('red') AS score FROM src",
    );
    assert_eq!(body_only.rows.len(), 2);
    assert_eq!(body_only.rows[0][0], Cell::Int(0));
    assert_eq!(body_only.rows[1][0], Cell::Int(3));
    for row in body_only.rows {
        assert_eq!(row[1], Cell::Float(f64::from(0.42668658f32)));
    }
    let headings = sql(
        &mut s,
        "SELECT MATCH(body,title) AGAINST('red'), MATCH(body,title) AGAINST('re*' IN BOOLEAN MODE) FROM src",
    );
    assert_eq!(
        headings.columns[0].name,
        "MATCH (body, title) AGAINST (red)"
    );
    assert_eq!(
        headings.columns[1].name,
        "MATCH (body, title) AGAINST (re* IN BOOLEAN MODE)"
    );

    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('+red blue' IN BOOLEAN MODE)"
        )),
        vec![3, 0]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('re*' IN BOOLEAN MODE)"
        )),
        vec![0, 3]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('+red -blue' IN BOOLEAN MODE)"
        )),
        vec![0]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('+red +blue' IN BOOLEAN MODE)"
        )),
        vec![3]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('\"is not red\"' IN BOOLEAN MODE)"
        )),
        vec![3]
    );
    assert!(
        sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('\"is  not red\"' IN BOOLEAN MODE)"
        )
        .rows
        .is_empty()
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT count(*) FROM src WHERE MATCH(title,body) AGAINST('red')"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM src WHERE MATCH(body,title) AGAINST('遠東')"
        )),
        vec![4, 5]
    );

    let create = sql(&mut s, "SHOW CREATE TABLE src");
    let Cell::Text(ddl) = &create.rows[0][1] else {
        panic!("missing DDL")
    };
    assert!(ddl.contains(" FULLTEXT `ftidx`(`body`,`title`)"), "{ddl}");
    assert!(ddl.contains(" FULLTEXT `body_ft`(`body`)"), "{ddl}");
    sql(&mut s, "DROP INDEX body_ft ON src");
    assert!(
        s.execute(
            "SELECT * FROM src WHERE MATCH(body) AGAINST('red')",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn fulltext_follows_transaction_rows_and_restart_without_btree_entries() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, body TEXT, n INT, FULLTEXT INDEX ft(body) WITH PARSER ngram)",
    );
    sql(&mut s, "CREATE INDEX n_idx ON t(n)");
    sql(&mut s, "INSERT INTO t VALUES(1,'red',10),(2,'blue',20)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET body='brown' WHERE id=1");
    sql(&mut s, "INSERT INTO t VALUES(3,'red',30)");
    sql(&mut s, "DELETE FROM t WHERE id=2");
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('red')"
        )),
        vec![3]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('brown')"
        )),
        vec![1]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('red')"
        )),
        vec![1]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('blue')"
        )),
        vec![2]
    );

    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('red')"
        )),
        vec![1]
    );
    sql(&mut s, "INSERT INTO t VALUES(3,'red',30)");
    assert_eq!(
        sql(&mut s, "SELECT n FROM t WHERE n=30").rows,
        vec![vec![Cell::Int(30)]]
    );
    sql(&mut s, "DROP INDEX ft ON t");
    assert!(
        s.execute(
            "SELECT * FROM t WHERE MATCH(body) AGAINST('red')",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn scalar_match_where_uses_scores_and_boolean_positions_use_membership() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE docs(id INT PRIMARY KEY, body TEXT)");
    sql(
        &mut s,
        "INSERT INTO docs VALUES (1,'red red red'),(2,'red'),(3,'blue'),(4,'green'),(5,NULL)",
    );
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
    let projected = sql(
        &mut s,
        "SELECT id,MATCH(body) AGAINST('red') AS score FROM docs ORDER BY id",
    );
    assert_eq!(projected.rows.len(), 2);
    let (Cell::Float(high), Cell::Float(low)) = (&projected.rows[0][1], &projected.rows[1][1])
    else {
        panic!("missing scores: {:?}", projected.rows)
    };
    assert!(*high > 0.15 && *low < 0.15);
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red') > 0.15 ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red') < 0.15 ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red') ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    for (predicate, expected) in [
        ("MATCH(body) AGAINST('red') IS NULL", vec![3, 4, 5]),
        ("MATCH(body) AGAINST('red') BETWEEN 0.1 AND 0.3", vec![1]),
        ("MATCH(body) AGAINST('red') + 1 > 1.15", vec![1]),
        ("MATCH(body) AGAINST('red') > 0.15 OR id=3", vec![1, 3]),
        (
            "MATCH(body) AGAINST('red') AND MATCH(body) AGAINST('red') < 0.15",
            vec![2],
        ),
        ("NOT MATCH(body) AGAINST('red')", vec![3, 4, 5]),
    ] {
        assert_eq!(
            ids(sql(
                &mut s,
                &format!("SELECT id FROM docs WHERE {predicate} ORDER BY id")
            )),
            expected,
            "{predicate}"
        );
    }
    assert_eq!(
        ids(s
            .execute(
                "SELECT id FROM docs WHERE MATCH(body) AGAINST(?) > ? ORDER BY id",
                &[Cell::Text("red".into()), Cell::Float(0.15)],
                false
            )
            .unwrap()),
        vec![1]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT COUNT(*) FROM docs WHERE MATCH(body) AGAINST('red') > 0.15"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut s,
        "CREATE TABLE docs_scan(id INT PRIMARY KEY, body TEXT, FULLTEXT INDEX ft(body))",
    );
    sql(&mut s, "INSERT INTO docs_scan SELECT * FROM docs");
    let compare = |s: &mut mors_kernel::engine::Session| {
        for predicate in [
            "MATCH(body) AGAINST('red') > 0.15",
            "MATCH(body) AGAINST('red') IS NULL",
            "MATCH(body) AGAINST('red') OR id=3",
            "MATCH(body) AGAINST('red') AND MATCH(body) AGAINST('red') < 0.15",
            "NOT MATCH(body) AGAINST('red')",
            "MATCH(body) AGAINST('red') OR MATCH(body) AGAINST('blue')",
        ] {
            let q = |table| format!("SELECT id FROM {table} WHERE {predicate} ORDER BY id");
            assert_eq!(
                sql(s, &q("docs")).rows,
                sql(s, &q("docs_scan")).rows,
                "{predicate}"
            );
        }
    };
    compare(&mut s);
    sql(&mut s, "BEGIN");
    for table in ["docs", "docs_scan"] {
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=1"));
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='red red' WHERE id=3"),
        );
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES(6,'red red red red')"),
        );
    }
    compare(&mut s);
    sql(&mut s, "ROLLBACK");
    compare(&mut s);
    s.cancel.store(true, std::sync::atomic::Ordering::Release);
    let error = s
        .execute(
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red') > 0.15",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    s.cancel.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red') > 0.15"
        )),
        vec![1]
    );
}

#[test]
fn json_fulltext_indexes_search_values_in_the_transaction_view() {
    let mut fixture = Fixture::new();
    assert!(fixture.path.join("mors.rocks").is_dir());
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE products(id INT PRIMARY KEY, details JSON)",
    );
    sql(
        &mut s,
        r#"INSERT INTO products VALUES
        (1,'{"brand":"Apple","nested":["red apple",1200,true]}'),
        (2,'{"brand":"Dell","nested":{"note":"green apple"}}'),
        (3,'{"Apple":"pear"}'),(4,NULL),(5,'[false,null]')"#,
    );
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX ft ON products(details) WITH PARSER json",
    );
    let search = |s: &mut mors_kernel::engine::Session, pattern: &str| {
        ids(sql(
            s,
            &format!(
                "SELECT id FROM products WHERE MATCH(details) AGAINST('{pattern}' IN BOOLEAN MODE) ORDER BY id"
            ),
        ))
    };
    assert_eq!(search(&mut s, "apple"), vec![1, 2]);
    assert_eq!(search(&mut s, "+apple -green"), vec![1]);
    assert_eq!(search(&mut s, "1200"), vec![1]);
    assert_eq!(search(&mut s, "pear"), vec![3]);
    assert_eq!(search(&mut s, "nonexistent"), Vec::<i64>::new());
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        r#"UPDATE products SET details='{"brand":"red apple"}' WHERE id=2"#,
    );
    sql(&mut s, "DELETE FROM products WHERE id=1");
    sql(
        &mut s,
        r#"INSERT INTO products VALUES (6,'{"brand":"red apple"}')"#,
    );
    assert_eq!(search(&mut s, "+apple -green"), vec![2, 6]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(search(&mut s, "+apple -green"), vec![1]);
    let create = sql(&mut s, "SHOW CREATE TABLE products");
    assert!(format!("{:?}", create.rows).contains("PARSER json"));
    assert!(
        s.execute(
            "CREATE FULLTEXT INDEX bad ON products(details,id) WITH PARSER json",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut s, "DROP INDEX ft ON products");
    assert!(
        s.execute(
            "SELECT id FROM products WHERE MATCH(details) AGAINST('apple')",
            &[],
            false
        )
        .is_err()
    );
    sql(
        &mut s,
        "ALTER TABLE products ADD FULLTEXT INDEX ft(details) WITH PARSER json",
    );
    assert_eq!(search(&mut s, "apple"), vec![1, 2]);
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(search(&mut s, "apple"), vec![1, 2]);
    assert_eq!(search(&mut s, "+apple -green"), vec![1]);
}

#[test]
fn json_value_index_uses_whole_values_and_tracks_transactions() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    for (table, kind) in [("jdocs", "JSON"), ("tdocs", "TEXT")] {
        sql(
            &mut s,
            &format!("CREATE TABLE {table}(id INT PRIMARY KEY, body {kind})"),
        );
        sql(
            &mut s,
            &format!(
                r#"INSERT INTO {table} VALUES
            (1,'{{"key":"red blue","n":12,"other":["",""]}}'),
            (2,'["red","blue"]'),(3,'{{"red blue":"green"}}'),(4,NULL),(5,'[false,null]')"#
            ),
        );
        sql(
            &mut s,
            &format!("CREATE FULLTEXT INDEX ft ON {table}(body) WITH PARSER json_value"),
        );
    }
    let search = |s: &mut mors_kernel::engine::Session, table: &str, value: &str| {
        ids(sql(
            s,
            &format!(
                "SELECT id FROM {table} WHERE MATCH(body) AGAINST('{value}' IN BOOLEAN MODE) ORDER BY id"
            ),
        ))
    };
    for table in ["jdocs", "tdocs"] {
        assert_eq!(search(&mut s, table, "red"), vec![2]);
        assert_eq!(search(&mut s, table, "+red +blue"), vec![2]);
        assert_eq!(search(&mut s, table, "12"), vec![1]);
        assert_eq!(search(&mut s, table, "green"), vec![3]);
        sql(&mut s, "BEGIN");
        sql(
            &mut s,
            &format!(r#"UPDATE {table} SET body='["red"]' WHERE id=1"#),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=2"));
        assert_eq!(search(&mut s, table, "red"), vec![1]);
        sql(&mut s, "ROLLBACK");
        assert_eq!(search(&mut s, table, "red"), vec![2]);
    }
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    for table in ["jdocs", "tdocs"] {
        assert_eq!(search(&mut s, table, "red"), vec![2]);
    }
}

#[test]
fn json_value_boolean_scores_repeated_values_as_occurrences() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE docs(id INT PRIMARY KEY, body JSON)");
    sql(
        &mut s,
        r#"INSERT INTO docs VALUES (1,'["red"]'),(2,'["red","red"]'),(3,'["blue"]')"#,
    );
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX ft ON docs(body) WITH PARSER json_value",
    );
    sql(&mut s, "SET ft_relevancy_algorithm='TF-IDF'");
    let scores = sql(&mut s, "SELECT id,MATCH(body) AGAINST('red' IN BOOLEAN MODE) FROM docs WHERE MATCH(body) AGAINST('red' IN BOOLEAN MODE) ORDER BY id").rows;
    assert_eq!(scores.len(), 2);
    let (Cell::Float(one), Cell::Float(two)) = (&scores[0][1], &scores[1][1]) else {
        panic!("expected scores")
    };
    assert!(*one > 0.0);
    assert!((two - 2.0 * one).abs() < 1e-6);
}

#[test]
fn multi_column_json_value_boolean_index_and_position_guard() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, a JSON, b TEXT)",
    );
    sql(
        &mut s,
        r#"INSERT INTO docs VALUES (1,'["red"]','["blue"]'),(2,'["red"]','["green"]'),(3,NULL,'invalid json'),(4,'[]','["blue"]')"#,
    );
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX ft ON docs(a,b) WITH PARSER json_value",
    );
    let query =
        "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('+red +blue' IN BOOLEAN MODE) ORDER BY id";
    assert_eq!(ids(sql(&mut s, query)), vec![1]);
    assert!(
        s.execute(
            "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('red blue')",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        s.execute(
            "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('\"red blue\"' IN BOOLEAN MODE)",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, r#"UPDATE docs SET b='["blue"]' WHERE id=2"#);
    assert_eq!(ids(sql(&mut s, query)), vec![1, 2]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(ids(sql(&mut s, query)), vec![1]);
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(ids(sql(&mut s, query)), vec![1]);
}

#[test]
fn json_value_boolean_whole_values_cover_unicode_and_punctuation() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, a TEXT, b TEXT)",
    );
    sql(
        &mut s,
        r#"INSERT INTO docs VALUES (1,'["中文學習教材"]','["兒童中文"]'),(2,'["red..blue--brown@@yellow::orange"]','["兒童中文"]'),(3,'["red"]','["winter"]')"#,
    );
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX ft ON docs(a,b) WITH PARSER json_value",
    );
    for (pattern, expected) in [
        ("中文學習教材", vec![1]),
        ("+red..blue--brown@@yellow::orange +兒童中文", vec![2]),
        ("+red +winter", vec![3]),
    ] {
        assert_eq!(
            ids(sql(
                &mut s,
                &format!(
                    "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('{pattern}' IN BOOLEAN MODE) ORDER BY id"
                )
            )),
            expected,
            "{pattern}"
        );
    }
}

#[test]
fn inline_json_value_index_follows_writes_and_reopen() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, body JSON, FULLTEXT INDEX ft(body) WITH PARSER json_value)",
    );
    sql(
        &mut s,
        r#"INSERT INTO docs VALUES (1,'["red"]'),(2,'["blue"]')"#,
    );
    let query = "SELECT id FROM docs WHERE MATCH(body) AGAINST('red' IN BOOLEAN MODE) ORDER BY id";
    assert_eq!(ids(sql(&mut s, query)), vec![1]);
    sql(&mut s, "BEGIN");
    sql(&mut s, r#"UPDATE docs SET body='["red"]' WHERE id=2"#);
    assert_eq!(ids(sql(&mut s, query)), vec![1, 2]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(ids(sql(&mut s, query)), vec![1]);
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(ids(sql(&mut s, query)), vec![1]);
}

#[test]
fn indexed_corpus_statistics_equal_scan_for_scores_and_rollback() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for table in ["indexed", "scanned"] {
        let inline = if table == "scanned" {
            ", FULLTEXT INDEX ft(body)"
        } else {
            ""
        };
        sql(
            &mut s,
            &format!("CREATE TABLE {table}(id INT PRIMARY KEY, body TEXT{inline})"),
        );
        sql(
            &mut s,
            &format!(
                "INSERT INTO {table} VALUES (1,'red blue red'),(2,'red green'),(3,'blue green'),(4,NULL),(5,''),(6,'...')"
            ),
        );
    }
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON indexed(body)");
    let compare = |s: &mut mors_kernel::engine::Session| {
        for algorithm in ["TF-IDF", "BM25"] {
            sql(s, &format!("SET ft_relevancy_algorithm='{algorithm}'"));
            for pattern in ["red", "red blue", "+red -blue", "\"red blue\""] {
                let query = |table| {
                    format!(
                        "SELECT id,MATCH(body) AGAINST('{pattern}' IN BOOLEAN MODE) FROM {table} WHERE MATCH(body) AGAINST('{pattern}' IN BOOLEAN MODE) ORDER BY id"
                    )
                };
                assert_eq!(
                    sql(s, &query("indexed")).rows,
                    sql(s, &query("scanned")).rows,
                    "{algorithm} {pattern}"
                );
            }
        }
    };
    compare(&mut s);
    sql(&mut s, "BEGIN");
    for table in ["indexed", "scanned"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='red red green' WHERE id=3"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=1"));
    }
    compare(&mut s);
    sql(&mut s, "ROLLBACK");
    compare(&mut s);
}

#[test]
fn rocks_indexed_scoring_does_not_decode_unmatched_base_rows() {
    use rocksdb::{IteratorMode, Options, TransactionDB, TransactionDBOptions};

    for parser in ["", " WITH PARSER json_value"] {
        let mut fixture = Fixture::new();
        let mut s = fixture.session();
        sql(&mut s, "CREATE TABLE docs(id INT PRIMARY KEY, body TEXT)");
        sql(
            &mut s,
            r#"INSERT INTO docs VALUES (1,'["red"]'),(2,'["blue"]')"#,
        );
        sql(
            &mut s,
            &format!("CREATE FULLTEXT INDEX ft ON docs(body){parser}"),
        );
        drop(s);
        drop(fixture.engine.take());
        let open = || -> TransactionDB {
            TransactionDB::open(
                &Options::default(),
                &TransactionDBOptions::default(),
                fixture.path.join("mors.rocks"),
            )
            .unwrap()
        };
        let db = open();
        let keys = db
            .iterator(IteratorMode::Start)
            .filter_map(|entry| {
                let (key, value) = entry.unwrap();
                (key.starts_with(b"\x05column/")
                    && value.windows(4).any(|window| window == b"blue"))
                .then(|| key.to_vec())
            })
            .collect::<Vec<_>>();
        assert!(
            !keys.is_empty(),
            "column payload for the unmatched blue row was not found"
        );
        for key in &keys {
            db.put(key, b"invalid row").unwrap();
        }
        drop(db);
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        let mut s = fixture.session();
        let query = "SELECT id FROM docs WHERE MATCH(body) AGAINST('red' IN BOOLEAN MODE)";
        assert_eq!(ids(sql(&mut s, query)), vec![1]);
        drop(s);
        drop(fixture.engine.take());
        let db = open();
        let marker = db
            .iterator(IteratorMode::Start)
            .find_map(|entry| {
                let (key, _) = entry.unwrap();
                (key.starts_with(b"\x01fulltext_postings_v1\0") && key.ends_with(b"!"))
                    .then_some(key)
            })
            .unwrap();
        db.delete(marker).unwrap();
        drop(db);
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        let mut s = fixture.session();
        assert!(s.execute(query, &[], false).is_err());
    }
}

#[test]
fn fulltext_zero_scores_still_match_and_ddl_rejects_unsupported_shapes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE zero_score(id INT PRIMARY KEY, body TEXT, FULLTEXT(body))",
    );
    sql(&mut s, "INSERT INTO zero_score VALUES(1,'red'),(2,'red')");
    let reply = sql(
        &mut s,
        "SELECT id,MATCH(body) AGAINST('red') AS score FROM zero_score",
    );
    assert_eq!(reply.rows.len(), 2);
    for row in reply.rows {
        assert_eq!(row[1], Cell::Float(0.0));
    }
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM zero_score WHERE MATCH(body) AGAINST('red') ORDER BY id"
        )),
        vec![1, 2]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM zero_score WHERE MATCH(body) AGAINST('red') = 0 ORDER BY id"
        )),
        vec![1, 2]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM zero_score WHERE MATCH(body) AGAINST('red') IN (0,1) ORDER BY id"
        )),
        vec![1, 2]
    );
    assert!(
        ids(sql(
            &mut s,
            "SELECT id FROM zero_score WHERE NOT MATCH(body) AGAINST('red')"
        ))
        .is_empty()
    );
    let create = sql(&mut s, "SHOW CREATE TABLE zero_score");
    let Cell::Text(ddl) = &create.rows[0][1] else {
        panic!("missing DDL")
    };
    assert!(ddl.contains(" FULLTEXT (`body`)"), "{ddl}");

    sql(&mut s, "CREATE TABLE no_primary(body TEXT)");
    assert!(
        s.execute("CREATE FULLTEXT INDEX ft ON no_primary(body)", &[], false)
            .is_err()
    );
    sql(
        &mut s,
        "CREATE TABLE wrong_type(id INT PRIMARY KEY, body JSON)",
    );
    assert!(
        s.execute("CREATE FULLTEXT INDEX ft ON wrong_type(body)", &[], false)
            .is_err()
    );
    sql(
        &mut s,
        "CREATE TABLE wrong_parser(id INT PRIMARY KEY, body TEXT)",
    );
    sql(&mut s, "INSERT INTO wrong_parser VALUES (1,'invalid json')");
    assert!(
        s.execute(
            "CREATE FULLTEXT INDEX ft ON wrong_parser(body) WITH PARSER json",
            &[],
            false,
        )
        .is_err()
    );
}

#[test]
fn alter_add_unnamed_fulltext_commits_generated_index() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE posts(post_id INT AUTO_INCREMENT PRIMARY KEY,title VARCHAR(255),content TEXT)",
    );
    sql(&mut s, "ALTER TABLE posts ADD FULLTEXT(content)");
    sql(
        &mut s,
        "INSERT INTO posts(title,content) VALUES('MO search','full text search')",
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT post_id FROM posts WHERE MATCH(content) AGAINST('search')"
        )),
        vec![1]
    );
    let create = sql(&mut s, "SHOW CREATE TABLE posts");
    let Cell::Text(ddl) = &create.rows[0][1] else {
        panic!("missing DDL")
    };
    assert!(ddl.contains(" FULLTEXT (`content`)"), "{ddl}");
    sql(&mut s, "DROP TABLE posts");
}

#[test]
fn bm25_is_session_scoped_and_changes_relevancy() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "SET ft_relevancy_algorithm='BM25'");
    assert_eq!(
        sql(&mut s, "SELECT @@ft_relevancy_algorithm").rows,
        vec![vec![Cell::Text("BM25".into())]]
    );
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, body TEXT, FULLTEXT INDEX ft(body))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,'red'),(2,'red red red red'),(3,'blue'),(4,'green')",
    );
    let bm25 = sql(
        &mut s,
        "SELECT id,MATCH(body) AGAINST('red') AS score FROM t ORDER BY id",
    );
    assert_eq!(bm25.rows.len(), 2);
    assert_eq!(bm25.rows[0][1], Cell::Float(f64::from(0.112_271_406_f32)));
    assert_eq!(bm25.rows[1][1], Cell::Float(f64::from(0.130_454_18_f32)));
    sql(&mut s, "SET ft_relevancy_algorithm=DEFAULT");
    let tfidf = sql(
        &mut s,
        "SELECT id,MATCH(body) AGAINST('red') AS score FROM t ORDER BY id",
    );
    assert_eq!(tfidf.rows.len(), 2);
    assert_ne!(bm25.rows[0][1], tfidf.rows[0][1]);
    assert_eq!(tfidf.rows[0][1], Cell::Float(f64::from(0.09061906f32)));
}

#[test]
fn parameterized_match_reuses_literal_semantics_in_projection_and_filter() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE document_vectors(\
         id BIGINT PRIMARY KEY, file_id TEXT, content TEXT, `level` TEXT, disabled INT,\
         FULLTEXT INDEX content_ft(content))",
    );
    sql(
        &mut s,
        "INSERT INTO document_vectors VALUES\
         (1,'file-1','migration proof','chunk',0),\
         (2,'file-1','unrelated content','chunk',0)",
    );

    // semantic_model_source_document.go uses the same keyword parameter in the
    // projected score and the filter, followed by the ordinary GORM parameters.
    const MOI_QUERY: &str = "SELECT *, MATCH(content) AGAINST(? IN NATURAL LANGUAGE MODE) AS retrieval_score FROM `document_vectors` WHERE COALESCE(disabled, 0) = 0 AND file_id IN (?) AND `level` = ? AND MATCH(content) AGAINST(? IN NATURAL LANGUAGE MODE) ORDER BY retrieval_score DESC LIMIT ?";
    const LITERAL_QUERY: &str = "SELECT *, MATCH(content) AGAINST('migration proof' IN NATURAL LANGUAGE MODE) AS retrieval_score FROM `document_vectors` WHERE COALESCE(disabled, 0) = 0 AND file_id IN ('file-1') AND `level` = 'chunk' AND MATCH(content) AGAINST('migration proof' IN NATURAL LANGUAGE MODE) ORDER BY retrieval_score DESC LIMIT 5";
    let prepared = s.execute(MOI_QUERY, &[], true).unwrap();
    assert_eq!(prepared.parameters, 5);
    assert!(prepared.rows.is_empty());
    let unaliased = s
        .execute(
            "SELECT MATCH(content) AGAINST(?) FROM document_vectors",
            &[],
            true,
        )
        .unwrap();
    assert_eq!(unaliased.parameters, 1);
    assert_eq!(unaliased.columns[0].name, "MATCH (content) AGAINST (?)");
    let parameters = [
        Cell::Text("migration proof".into()),
        Cell::Text("file-1".into()),
        Cell::Text("chunk".into()),
        Cell::Text("migration proof".into()),
        Cell::Int(5),
    ];
    assert_eq!(
        s.execute(MOI_QUERY, &parameters, false).unwrap().rows,
        sql(&mut s, LITERAL_QUERY).rows
    );

    sql(&mut s, &format!("PREPARE retrieve FROM '{MOI_QUERY}'"));
    sql(
        &mut s,
        "SET @keyword='migration proof', @file='file-1', @level='chunk', @count=5",
    );
    assert_eq!(
        sql(
            &mut s,
            "EXECUTE retrieve USING @keyword,@file,@level,@keyword,@count"
        )
        .rows,
        sql(&mut s, LITERAL_QUERY).rows
    );

    sql(
        &mut s,
        "PREPARE search_match FROM 'SELECT id FROM document_vectors WHERE MATCH(content) AGAINST(?)'",
    );
    for (parameter, assignment, literal) in [
        (Cell::Text(String::new()), "SET @search=''", "''"),
        (Cell::Null, "SET @search=NULL", "NULL"),
        (Cell::Int(7), "SET @search=7", "7"),
    ] {
        let statement =
            format!("SELECT id FROM document_vectors WHERE MATCH(content) AGAINST({literal})");
        let expected = s.execute(&statement, &[], false).unwrap_err();
        let actual = s
            .execute(
                "SELECT id FROM document_vectors WHERE MATCH(content) AGAINST(?)",
                &[parameter],
                false,
            )
            .unwrap_err();
        assert_eq!(
            (actual.code, actual.state, actual.message.as_str()),
            (expected.code, expected.state, expected.message.as_str())
        );
        sql(&mut s, assignment);
        let actual = s
            .execute("EXECUTE search_match USING @search", &[], false)
            .unwrap_err();
        assert_eq!(
            (actual.code, actual.state, actual.message.as_str()),
            (expected.code, expected.state, expected.message.as_str())
        );
    }
}

#[test]
fn default_postings_follow_sql_transactions_and_restart_like_scan() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE indexed_docs(id INT PRIMARY KEY, body TEXT)",
    );
    sql(
        &mut s,
        "CREATE TABLE scanned_docs(id INT PRIMARY KEY, body TEXT, FULLTEXT INDEX ft(body))",
    );
    for table in ["indexed_docs", "scanned_docs"] {
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES(1,'red blue'),(2,'blue'),(3,'red red'),(4,NULL)"),
        );
    }
    // Both definitions and rows have been committed before v80 is introduced.
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM scanned_docs WHERE MATCH(body) AGAINST('red') ORDER BY id"
        )),
        vec![1, 3]
    );
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON indexed_docs(body)");
    fn compare(s: &mut mors_kernel::engine::Session, word: &str) -> Vec<Vec<Cell>> {
        let query = |table: &str| {
            format!(
                "SELECT id,MATCH(body) AGAINST('{word}') AS score FROM {table} WHERE MATCH(body) AGAINST('{word}') ORDER BY id"
            )
        };
        let indexed = sql(s, &query("indexed_docs")).rows;
        assert_eq!(indexed, sql(s, &query("scanned_docs")).rows);
        indexed
    }
    assert_eq!(compare(&mut s, "red").len(), 2);
    sql(&mut s, "BEGIN");
    for table in ["indexed_docs", "scanned_docs"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='green' WHERE id=1"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=3"));
        sql(&mut s, &format!("INSERT INTO {table} VALUES(5,'red')"));
    }
    assert_eq!(compare(&mut s, "red").len(), 1);
    assert_eq!(compare(&mut s, "green").len(), 1);
    sql(&mut s, "ROLLBACK");
    assert_eq!(compare(&mut s, "red").len(), 2);
    for table in ["indexed_docs", "scanned_docs"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='green' WHERE id=1"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=3"));
        sql(&mut s, &format!("INSERT INTO {table} VALUES(5,'red')"));
    }
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(compare(&mut s, "red").len(), 1);
    assert_eq!(compare(&mut s, "green").len(), 1);
    for table in ["indexed_docs", "scanned_docs"] {
        sql(&mut s, &format!("UPDATE {table} SET id=6 WHERE id=5"));
    }
    assert_eq!(compare(&mut s, "red")[0][0], Cell::Int(6));
    sql(&mut s, "CREATE TABLE copied_docs CLONE indexed_docs");
    sql(&mut s, "UPDATE copied_docs SET body='blue' WHERE id=6");
    assert!(
        sql(
            &mut s,
            "SELECT id FROM copied_docs WHERE MATCH(body) AGAINST('red')"
        )
        .rows
        .is_empty()
    );
    assert_eq!(compare(&mut s, "red")[0][0], Cell::Int(6));
    sql(&mut s, "ALTER TABLE indexed_docs ADD COLUMN extra INT");
    assert_eq!(compare(&mut s, "red").len(), 1);
    sql(&mut s, "TRUNCATE TABLE indexed_docs");
    sql(&mut s, "INSERT INTO indexed_docs(id,body) VALUES(7,'red')");
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM indexed_docs WHERE MATCH(body) AGAINST('red')"
        )),
        vec![7]
    );
}

#[test]
fn natural_phrase_with_relational_predicates_matches_scan_across_rollback() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE indexed_docs(id INT PRIMARY KEY, body TEXT)",
    );
    sql(
        &mut s,
        "CREATE TABLE scanned_docs(id INT PRIMARY KEY, body TEXT, FULLTEXT INDEX ft(body))",
    );
    for table in ["indexed_docs", "scanned_docs"] {
        sql(
            &mut s,
            &format!(
                "INSERT INTO {table} VALUES (1,'red blue'),(2,'red green'),(3,'blue red'),(4,NULL)"
            ),
        );
    }
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON indexed_docs(body)");
    fn compare(s: &mut mors_kernel::engine::Session, predicate: &str) -> Vec<Vec<Cell>> {
        let query = |table: &str| format!("SELECT id FROM {table} WHERE {predicate} ORDER BY id");
        let rows = sql(s, &query("indexed_docs")).rows;
        assert_eq!(rows, sql(s, &query("scanned_docs")).rows);
        rows
    }
    for predicate in [
        "MATCH(body) AGAINST('red blue')",
        "MATCH(body) AGAINST('red blue') AND id > 1",
        "id > 1 AND MATCH(body) AGAINST('red blue')",
        "MATCH(body) AGAINST('red blue') OR id = 2",
        "MATCH(body) AGAINST('re blue') AND id < 4",
    ] {
        compare(&mut s, predicate);
    }
    sql(&mut s, "BEGIN");
    for table in ["indexed_docs", "scanned_docs"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET body='red blue' WHERE id=2"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=1"));
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES (5,'red blue')"),
        );
    }
    let predicate = "MATCH(body) AGAINST('red blue') AND id > 1";
    assert_eq!(
        compare(&mut s, predicate),
        vec![vec![Cell::Int(2)], vec![Cell::Int(5)]]
    );
    sql(&mut s, "ROLLBACK");
    assert!(compare(&mut s, predicate).is_empty());
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        compare(&mut s, "MATCH(body) AGAINST('red blue')"),
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn committed_postings_drive_candidates_and_missing_marker_scans_legacy() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE docs(id INT PRIMARY KEY, body TEXT)");
    sql(&mut s, "INSERT INTO docs VALUES(1,'red blue'),(2,'blue')");
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
    drop(s);
    drop(fixture.engine.take());
    let marker = {
        let db = crate::common::physical::open(&fixture.path);
        let entries = crate::common::physical::keys_in(&db, "fulltext_postings_v1");
        let marker = entries
            .iter()
            .find(|key| key.ends_with('!'))
            .unwrap()
            .clone();
        let red = entries
            .iter()
            .find(|key| key.contains("/w/726564/"))
            .unwrap();
        db.delete(crate::common::physical::key(
            "fulltext_postings_v1",
            red.as_bytes(),
        ))
        .unwrap();
        marker
    };
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert!(
        sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red')"
        )
        .rows
        .is_empty()
    );
    // The missing posting is deliberate: it makes the selected access path
    // observable, while OR must retain the full scan to include id=1.
    for predicate in [
        "MATCH(body) AGAINST('red blue')",
        "id = 1 AND MATCH(body) AGAINST('red blue')",
    ] {
        assert!(
            sql(&mut s, &format!("SELECT id FROM docs WHERE {predicate}"))
                .rows
                .is_empty()
        );
    }
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red blue') OR id = 1"
        )),
        vec![1]
    );
    drop(s);
    drop(fixture.engine.take());
    crate::common::physical::open(&fixture.path)
        .delete(crate::common::physical::key(
            "fulltext_postings_v1",
            marker.as_bytes(),
        ))
        .unwrap();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('red')"
        )),
        vec![1]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE id = 1 AND MATCH(body) AGAINST('red blue')"
        )),
        vec![1]
    );
}

#[test]
fn fulltext_format_gate_rejects_missing_posting_table() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE docs(id INT PRIMARY KEY, body TEXT)");
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
    drop(s);
    drop(fixture.engine.take());
    {
        assert_eq!(crate::common::physical::format_version(&fixture.path), 91);
        crate::common::physical::delete_table(
            &crate::common::physical::open(&fixture.path),
            "fulltext_postings_v1",
        );
    }
    let error = match Engine::open(&fixture.path) {
        Ok(_) => panic!("v80 without posting table must fail closed"),
        Err(error) => error,
    };
    assert!(
        error
            .message
            .contains("missing or unexpected fulltext posting metadata")
    );
}

#[test]
fn fulltext_index_binding_errors_use_mo_diagnostics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE documents (id INT PRIMARY KEY, title TEXT, content VARCHAR(128))",
    );
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX pair_docs ON documents(title, content)",
    );
    for (statement, message) in [
        (
            "CREATE FULLTEXT INDEX reversed ON documents(content, title)",
            "not supported: Fulltext index are not allowed to use the same column",
        ),
        (
            "SELECT id FROM documents WHERE MATCH(content) AGAINST('term')",
            "not supported: MATCH() AGAINST() function cannot be replaced by FULLTEXT INDEX and full table scan with fulltext search is not supported yet.",
        ),
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (20105, "HY000", message)
        );
    }
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX single_content ON documents(content)",
    );
    sql(
        &mut s,
        "INSERT INTO documents VALUES (1,'title','term'),(2,'two','other')",
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM documents WHERE MATCH(content) AGAINST('term')"
        )),
        vec![1]
    );
}

#[test]
fn json_index_uses_binary_column_offsets_and_skips_sql_nulls() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, a JSON, b JSON)",
    );
    sql(
        &mut s,
        r#"INSERT INTO docs VALUES
        (1,'"red"','"blue"'),(2,'["red"]','"blue"'),
        (3,'{"k":"red blue"}',NULL),(4,NULL,'["red blue"]'),
        (5,'[null,true]','"red blue"'),(6,'"red"','"green"')"#,
    );
    sql(
        &mut s,
        "CREATE FULLTEXT INDEX ft ON docs(a,b) WITH PARSER json",
    );
    let both =
        "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('+red +blue' IN BOOLEAN MODE) ORDER BY id";
    let phrase = r#"SELECT id FROM docs WHERE MATCH(a,b) AGAINST('"red  blue"' IN BOOLEAN MODE) ORDER BY id"#;
    assert_eq!(ids(sql(&mut s, both)), vec![1, 2, 5]);
    assert_eq!(ids(sql(&mut s, phrase)), vec![1]);
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('red blue') ORDER BY id"
        )),
        vec![5]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, r#"UPDATE docs SET b='"blue"' WHERE id=6"#);
    sql(&mut s, "DELETE FROM docs WHERE id=1");
    assert_eq!(ids(sql(&mut s, phrase)), vec![6]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(ids(sql(&mut s, phrase)), vec![1]);
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(ids(sql(&mut s, both)), vec![1, 2, 5]);
    assert_eq!(ids(sql(&mut s, phrase)), vec![1]);
}

#[test]
fn json_text_index_validates_backfill_and_atomic_writes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, a TEXT, b JSON)",
    );
    sql(
        &mut s,
        r#"INSERT INTO docs VALUES (1,' "red" ','"blue"'),(2,'bad',NULL),(3,'broken','true')"#,
    );
    let create = "CREATE FULLTEXT INDEX ft ON docs(a,b) WITH PARSER json";
    assert!(s.execute(create, &[], false).is_err());
    sql(&mut s, "DELETE FROM docs WHERE id=3");
    sql(&mut s, create);
    let phrase = r#"SELECT id FROM docs WHERE MATCH(a,b) AGAINST('"red    blue"' IN BOOLEAN MODE) ORDER BY id"#;
    assert_eq!(ids(sql(&mut s, phrase)), vec![1]);
    assert!(
        s.execute("UPDATE docs SET b='true' WHERE id=2", &[], false)
            .is_err()
    );
    assert!(
        s.execute(
            r#"INSERT INTO docs VALUES (3,'[]','[]'),(4,'broken','[]')"#,
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        ids(sql(&mut s, "SELECT id FROM docs ORDER BY id")),
        vec![1, 2]
    );
    sql(&mut s, "BEGIN");
    assert!(
        s.execute("UPDATE docs SET a='bad' WHERE id=1", &[], false)
            .is_err()
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(ids(sql(&mut s, phrase)), vec![1]);
    sql(
        &mut s,
        "CREATE TABLE inline_docs(id INT PRIMARY KEY, body VARCHAR(80), FULLTEXT(body) WITH PARSER json)",
    );
    assert!(
        s.execute("INSERT INTO inline_docs VALUES (1,'{')", &[], false)
            .is_err()
    );
    sql(
        &mut s,
        r#"INSERT INTO inline_docs VALUES (1,'{"a":"orange apple"}')"#,
    );
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(ids(sql(&mut s, phrase)), vec![1]);
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM inline_docs WHERE MATCH(body) AGAINST('orange')"
        )),
        vec![1]
    );
}

#[test]
fn compressed_postings_track_replacements_deletes_and_restart() {
    use mors_kernel::engine::TransactionIsolation::Snapshot;
    let mut f = Fixture::new_with_isolation(Snapshot);
    let mut s = f.session();
    let count = "SELECT COUNT(*) FROM docs WHERE MATCH(body) AGAINST('red blue')";
    let rows = |n| vec![vec![Cell::Int(n)]];
    sql(
        &mut s,
        "CREATE TABLE docs(id INT PRIMARY KEY, body VARCHAR(100))",
    );
    sql(
        &mut s,
        "INSERT INTO docs SELECT result,'red blue red' FROM generate_series(1,12000) g",
    );
    sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
    assert_eq!(sql(&mut s, count).rows, rows(12000));
    drop(s);
    drop(f.engine.take());
    {
        let db = crate::common::physical::open(&f.path);
        let entries = crate::common::physical::keys_in(&db, "fulltext_postings_v1");
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().any(|k| k.contains("/w/726564/-/")));
    }
    f.engine = Some(Engine::open_service(&f.path, Snapshot, false).unwrap());
    let mut s = f.session();
    let mut other = f.session();
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE docs SET body='green' WHERE id=1");
    assert_eq!(sql(&mut s, count).rows, rows(11999));
    assert_eq!(sql(&mut other, count).rows, rows(12000));
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "BEGIN");
    sql(&mut other, "SET lock_wait_timeout=1");
    sql(&mut s, "DELETE FROM docs WHERE id=1");
    assert_eq!(
        other
            .execute("UPDATE docs SET body=NULL WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut s, "COMMIT");
    sql(&mut other, "UPDATE docs SET body=NULL WHERE id=12000");
    sql(
        &mut s,
        "INSERT INTO docs VALUES(1,'green'),(12001,'red blue')",
    );
    sql(&mut s, "UPDATE docs SET body='red blue' WHERE id=1");
    sql(&mut s, "UPDATE docs SET body='other' WHERE id=1");
    assert_eq!(sql(&mut s, count).rows, rows(11999));
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM docs WHERE MATCH(body) AGAINST('other')"
        )),
        vec![1]
    );
    drop((s, other));
    drop(f.engine.take());
    f.engine = Some(Engine::open_service(&f.path, Snapshot, false).unwrap());
    let mut s = f.session();
    assert_eq!(sql(&mut s, count).rows, rows(11999));
    assert_eq!(
        sql(
            &mut s,
            "SELECT COUNT(*) FROM docs WHERE MATCH(body) AGAINST('red') AND id <= 10"
        )
        .rows,
        rows(9)
    );
    sql(&mut s, "TRUNCATE TABLE docs");
    sql(&mut s, "INSERT INTO docs VALUES(2,'red blue')");
    assert_eq!(sql(&mut s, count).rows, rows(1));
    sql(&mut s, "DROP INDEX ft ON docs");
    assert!(s.execute(count, &[], false).is_err());
}

#[test]
fn compressed_postings_require_complete_identical_visible_documents() {
    use mors_kernel::engine::TransactionIsolation::Snapshot;
    for change in [
        "DELETE FROM docs WHERE id=45",
        "UPDATE docs SET body='green' WHERE id=45",
        "UPDATE docs SET body=NULL WHERE id=45",
    ] {
        let mut f = Fixture::new_with_isolation(Snapshot);
        let mut s = f.session();
        sql(
            &mut s,
            "CREATE TABLE docs(id INT PRIMARY KEY,body VARCHAR(32))",
        );
        sql(
            &mut s,
            "INSERT INTO docs SELECT result,'red' FROM generate_series(1,12000) g",
        );
        sql(&mut s, change);
        sql(&mut s, "CREATE FULLTEXT INDEX ft ON docs(body)");
        assert_eq!(
            sql(
                &mut s,
                "SELECT COUNT(*) FROM docs WHERE MATCH(body) AGAINST('red')"
            )
            .rows,
            vec![vec![Cell::Int(11999)]]
        );
        drop(s);
        drop(f.engine.take());
        let db = crate::common::physical::open(&f.path);
        let entries = crate::common::physical::keys_in(&db, "fulltext_postings_v1");
        assert_eq!(
            entries.iter().filter(|k| k.contains("/w/726564/")).count(),
            11999
        );
        assert!(!entries.iter().any(|k| k.contains("/-/")));
    }
}

#[test]
fn fulltext_distinct_preserves_first_hidden_score_before_sorting() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT idx(body))",
    );
    sql(
        &mut s,
        "INSERT INTO ft VALUES (1,'one two two two'),(2,'one one one one two'),(3,'two'),(4,'three'),(5,NULL),(6,'one one two two')",
    );
    for (query, want) in [
        (
            "SELECT id FROM ft WHERE MATCH(body) AGAINST('one') LIMIT 1",
            vec![2],
        ),
        (
            "SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') LIMIT 1",
            vec![2],
        ),
        (
            "SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') LIMIT 1 OFFSET 1",
            vec![6],
        ),
        (
            "SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') ORDER BY id LIMIT 1",
            vec![1],
        ),
        // Ranking by the projected term would give the reverse order.
        (
            "SELECT DISTINCT id, MATCH(body) AGAINST('two') AS score FROM ft WHERE MATCH(body) AGAINST('one')",
            vec![2, 6, 1],
        ),
        // IDs 1 and 2 both project to 1. Retain id 1's score, even
        // though id 2 scores higher than all other rows.
        (
            "SELECT DISTINCT CASE WHEN id<=2 THEN 1 ELSE 0 END AS bucket FROM ft WHERE MATCH(body) AGAINST('one')",
            vec![0, 1],
        ),
    ] {
        assert_eq!(ids(sql(&mut s, query)), want, "{query}");
    }

    let invalid = "SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') ORDER BY body";
    for prepare in [false, true] {
        let err = s.execute(invalid, &[], prepare).unwrap_err();
        assert_eq!((err.code, err.state), (1149, "42000"));
    }
}

#[test]
fn fulltext_view_and_derived_preserve_nullable_scores() {
    let mut fixture = Fixture::new();
    let projection = "SELECT id, MATCH(body) AGAINST('one') AS score FROM ft";
    let view_query = "SELECT id,score FROM scored ORDER BY id";
    let null_query = "SELECT id FROM scored WHERE score IS NULL ORDER BY id";
    let expected = {
        let mut s = fixture.session();
        sql(
            &mut s,
            "CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT idx(body))",
        );
        sql(
            &mut s,
            "INSERT INTO ft VALUES (1,'one two two two'),(2,'one one one one two'),(3,'two'),(4,'three'),(5,NULL),(6,'one one two two')",
        );
        let direct = sql(&mut s, &format!("{projection} ORDER BY id"));
        assert_eq!(direct.columns[1].kind, "float32");
        assert_eq!(
            direct
                .rows
                .iter()
                .map(|row| row[0].clone())
                .collect::<Vec<_>>(),
            [1, 2, 6].map(Cell::Int)
        );
        sql(&mut s, &format!("CREATE TABLE copied AS {projection}"));
        let copy = sql(&mut s, "SELECT id,score FROM copied ORDER BY id");
        assert_eq!(copy.columns[1].kind, "float32");
        assert_eq!(copy.rows, direct.rows);

        sql(&mut s, &format!("CREATE VIEW scored AS {projection}"));
        let scored = sql(&mut s, view_query);
        assert_eq!(scored.columns[1].kind, "float32");
        let mut expected = direct.rows;
        for id in 3..=5 {
            expected.insert((id - 1) as usize, vec![Cell::Int(id), Cell::Null]);
        }
        assert_eq!(scored.rows, expected);
        assert_eq!(ids(sql(&mut s, "SELECT COUNT(*) FROM scored")), [6]);
        assert_eq!(ids(sql(&mut s, null_query)), [3, 4, 5]);

        sql(
            &mut s,
            "CREATE VIEW nested_scored AS SELECT id,score FROM scored",
        );
        for query in [
            "SELECT id,score FROM nested_scored ORDER BY id".to_string(),
            format!("SELECT id,score FROM ({projection}) d ORDER BY id"),
        ] {
            let reply = sql(&mut s, &query);
            assert_eq!(reply.rows, expected, "{query}");
            assert_eq!(reply.columns[1].kind, "float32", "{query}");
        }
        sql(
            &mut s,
            &format!("CREATE VIEW limited_scored AS {projection} LIMIT 2"),
        );
        assert_eq!(
            ids(sql(&mut s, "SELECT id FROM limited_scored ORDER BY id")),
            [1, 2]
        );
        assert_eq!(
            ids(sql(
                &mut s,
                &format!("SELECT id FROM ({projection} LIMIT 2) d ORDER BY id")
            )),
            [1, 2]
        );

        sql(
            &mut s,
            &format!(
                "CREATE VIEW filtered_scored AS {projection} WHERE MATCH(body) AGAINST('one')"
            ),
        );
        assert_eq!(
            ids(sql(&mut s, "SELECT id FROM filtered_scored ORDER BY id")),
            [1, 2, 6]
        );
        sql(&mut s, "BEGIN");
        sql(&mut s, "INSERT INTO ft VALUES (7,'two')");
        assert_eq!(ids(sql(&mut s, null_query)), [3, 4, 5, 7]);
        sql(&mut s, "ROLLBACK");
        expected
    };

    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, view_query).rows, expected);
    assert_eq!(ids(sql(&mut s, null_query)), [3, 4, 5]);
}

#[test]
fn fulltext_set_branches_preserve_nullable_scores_and_explicit_order() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT idx(body))",
    );
    sql(
        &mut s,
        "INSERT INTO ft VALUES (1,'one two two two'),(2,'one one one one two'),(3,'two'),(4,'three'),(5,NULL),(6,'one one two two')",
    );
    let projection = "SELECT id, MATCH(body) AGAINST('one') AS score FROM ft";
    let union = "UNION ALL SELECT 10,0";
    let scored = sql(&mut s, &format!("{projection} ORDER BY id")).rows;
    let unmatched = |id| vec![Cell::Int(id), Cell::Null];
    let constant = vec![Cell::Int(10), Cell::Float(0.0)];
    let cases = [
        (
            format!("{projection} {union} ORDER BY id"),
            "float",
            vec![
                scored[0].clone(),
                scored[1].clone(),
                unmatched(3),
                unmatched(4),
                unmatched(5),
                scored[2].clone(),
                constant.clone(),
            ],
        ),
        (
            format!("{projection} INTERSECT SELECT 3,NULL"),
            "float32",
            vec![unmatched(3)],
        ),
        (
            format!("{projection} EXCEPT SELECT 3,NULL ORDER BY id"),
            "float32",
            vec![
                scored[0].clone(),
                scored[1].clone(),
                unmatched(4),
                unmatched(5),
                scored[2].clone(),
            ],
        ),
        (
            format!("({projection} ORDER BY id DESC LIMIT 1) {union} ORDER BY id DESC"),
            "float",
            vec![constant.clone(), scored[2].clone()],
        ),
        (
            format!("({projection} LIMIT 1) {union} ORDER BY id"),
            "float",
            vec![scored[0].clone(), constant.clone()],
        ),
        (
            format!("({projection} ORDER BY score DESC LIMIT 1) {union} ORDER BY id"),
            "float",
            vec![scored[1].clone(), constant],
        ),
    ];
    for (query, kind, expected) in cases {
        let reply = sql(&mut s, &query);
        assert_eq!(reply.columns[1].kind, kind, "{query}");
        assert_eq!(reply.rows, expected, "{query}");
    }
    let expected = vec![
        scored[0].clone(),
        vec![Cell::Int(10), Cell::Float(16_777_216.0)],
        vec![Cell::Int(10), Cell::Float(16_777_217.0)],
    ];
    for query in [
        format!(
            "{projection} WHERE id=1 UNION SELECT 10,16777217 UNION SELECT 10,16777216 ORDER BY id,score"
        ),
        format!(
            "SELECT 10 AS id,16777217 AS score UNION {projection} WHERE id=1 UNION SELECT 10,16777216 ORDER BY id,score"
        ),
    ] {
        let prepared = s.execute(&query, &[], true).unwrap();
        let reply = sql(&mut s, &query);
        assert_eq!(prepared.columns[1].kind, "float", "{query}");
        assert_eq!(reply.columns[1].kind, "float", "{query}");
        assert_eq!(reply.rows, expected, "{query}");
    }
}

#[test]
fn fulltext_case_binds_score_and_distinguishes_zero_from_null() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT idx(body))",
    );
    sql(
        &mut s,
        "INSERT INTO ft VALUES (1,'all all'),(2,'all'),(3,NULL)",
    );

    let invalid = "SELECT id, CASE WHEN (MATCH(body) AGAINST('all')) THEN 'y' ELSE 'n' END FROM ft";
    for prepare in [false, true] {
        let err = s.execute(invalid, &[], prepare).unwrap_err();
        assert_eq!((err.code, err.state), (20203, "HY000"));
        assert_eq!(ids(sql(&mut s, "SELECT 42")), [42]);
    }

    let query = "SELECT id,CASE WHEN MATCH(body) AGAINST('all') >= 0 THEN 'y' ELSE 'n' END FROM ft ORDER BY id";
    assert_eq!(
        sql(&mut s, query).rows,
        vec![
            vec![Cell::Int(1), Cell::Text("y".into())],
            vec![Cell::Int(2), Cell::Text("y".into())],
            vec![Cell::Int(3), Cell::Text("n".into())],
        ]
    );
    let score = sql(&mut s, "SELECT MATCH(body) AGAINST('all') AS score FROM ft");
    assert_eq!(score.rows, vec![vec![Cell::Float(0.0)]; 2]);
}
