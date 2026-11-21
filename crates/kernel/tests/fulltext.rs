mod common;

use common::{Fixture, sql};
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
