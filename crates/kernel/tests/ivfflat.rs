mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata};

fn ids(reply: mors_kernel::engine::Reply) -> Vec<i64> {
    reply
        .rows
        .into_iter()
        .map(|row| match row[0] {
            Cell::Int(id) => id,
            ref value => panic!("unexpected id: {value:?}"),
        })
        .collect()
}

fn nearest(session: &mut Session, table: &str, vector: &str, limit: usize) -> Vec<i64> {
    ids(sql(
        session,
        &format!(
            "SELECT id,l2_distance(embedding,'{vector}') AS distance FROM {table} ORDER BY distance ASC LIMIT {limit}"
        ),
    ))
}

#[test]
fn nonempty_backfill_search_catalog_and_restart_use_persistent_entries() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE vectors(id INT PRIMARY KEY,tenant INT,embedding VECF32(3))",
    );
    sql(
        &mut session,
        "INSERT INTO vectors VALUES\
         (1,1,'[0,0,0]'),(2,1,'[0.1,0,0]'),(3,2,'[10,10,10]'),\
         (4,2,'[10.1,10,10]'),(5,1,NULL)",
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON vectors(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    assert_eq!(nearest(&mut session, "vectors", "[0,0,0]", 2), [1, 2]);
    sql(&mut session, "ROLLBACK");
    assert!(
        sql(&mut session, "SHOW INDEX FROM vectors")
            .rows
            .iter()
            .all(|row| row[2] != Cell::Text("embedding_ivf".into()))
    );
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON vectors(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(nearest(&mut session, "vectors", "[0,0,0]", 2), [1, 2]);
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM vectors WHERE tenant=2 ORDER BY l2_distance(embedding,'[0,0,0]') LIMIT 1"
        )),
        [3]
    );
    assert_eq!(nearest(&mut session, "vectors", "[0,0,0]", 10).len(), 4);
    let catalog = sql(
        &mut session,
        "SELECT algo_table_type,algo_params FROM mo_catalog.mo_indexes WHERE name='embedding_ivf' ORDER BY algo_table_type",
    );
    assert_eq!(catalog.rows.len(), 3);
    assert!(catalog.rows.iter().all(|row| {
        row[1] == Cell::Text("{\"lists\":\"2\",\"op_type\":\"vector_l2_ops\"}".into())
    }));
    assert_eq!(
        sql(
            &mut session,
            "SELECT index_type,expression FROM information_schema.statistics WHERE table_name='vectors' AND index_name='embedding_ivf'"
        )
        .rows,
        vec![vec![
            Cell::Text("ivfflat".into()),
            Cell::Text("{\"lists\":\"2\",\"op_type\":\"vector_l2_ops\"}".into()),
        ]]
    );
    let show = sql(&mut session, "SHOW INDEX FROM vectors");
    assert_eq!(show.rows[0][13], catalog.rows[0][1]);
    let ddl = sql(&mut session, "SHOW CREATE TABLE vectors");
    let Cell::Text(ddl) = &ddl.rows[0][1] else {
        panic!("unexpected DDL")
    };
    assert!(ddl.contains(
        "KEY `embedding_ivf` USING ivfflat (`embedding`) lists = 2  op_type 'vector_l2_ops'"
    ));

    sql(
        &mut session,
        "UPDATE vectors SET embedding='[9,9,9]' WHERE id=1",
    );
    sql(&mut session, "DELETE FROM vectors WHERE id=2");
    sql(&mut session, "INSERT INTO vectors VALUES(6,1,'[0.2,0,0]')");
    assert_eq!(nearest(&mut session, "vectors", "[0,0,0]", 2), [6, 1]);
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(nearest(&mut session, "vectors", "[0,0,0]", 2), [6, 1]);
    sql(&mut session, "DROP INDEX embedding_ivf ON vectors");
    assert!(
        sql(
            &mut session,
            "SELECT id FROM mo_catalog.mo_indexes WHERE name='embedding_ivf'"
        )
        .rows
        .is_empty()
    );
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let read = db.begin_read().unwrap();
    for table in ["ivfflat_entries_v1", "ivfflat_centroids_v1"] {
        assert_eq!(
            read.open_table(redb::TableDefinition::<&str, &[u8]>::new(table))
                .unwrap()
                .len()
                .unwrap(),
            0
        );
    }
}

#[test]
fn empty_index_tracks_uncommitted_rows_and_rolls_back_with_its_table() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE TABLE inmem(id INT PRIMARY KEY,embedding VECF32(4))",
    );
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON inmem(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    sql(
        &mut session,
        "INSERT INTO inmem SELECT result,'[0.1,0.2,0.3,0.4]' FROM generate_series(1,5) g",
    );
    let rows = sql(
        &mut session,
        "SELECT id,l2_distance(embedding,'[0.5,0.5,0.5,0.5]') AS distance FROM inmem ORDER BY distance ASC LIMIT 5",
    )
    .rows;
    assert_eq!(
        rows,
        [2, 3, 4, 5, 1]
            .into_iter()
            .map(|id| vec![Cell::Int(id), Cell::Float(0.5477225411817617)])
            .collect::<Vec<_>>()
    );
    sql(&mut session, "ROLLBACK");
    assert!(session.execute("SELECT * FROM inmem", &[], false).is_err());

    sql(
        &mut session,
        "CREATE TABLE inmem(id INT PRIMARY KEY,embedding VECF32(4))",
    );
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON inmem(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT INTO inmem VALUES(1,'[1,1,1,1]'),(2,'[2,2,2,2]')",
    );
    sql(&mut session, "ROLLBACK");
    assert!(nearest(&mut session, "inmem", "[0,0,0,0]", 5).is_empty());
}

#[test]
fn official_large_committed_and_uncommitted_searches_preserve_top_n() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE committed(id INT PRIMARY KEY,embedding VECF32(4) DEFAULT NULL)",
    );
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON committed(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    for offset in (0..12_000).step_by(500) {
        sql(
            &mut session,
            &format!(
                "INSERT INTO committed SELECT result+{offset},'[0.1,0.2,0.3,0.4]' FROM generate_series(1,500) g"
            ),
        );
    }
    sql(
        &mut session,
        "INSERT INTO committed VALUES\
         (12501,'[0.5,0.5,0.5,0.5]'),(12502,'[0.5,0.5,0.5,0.5]'),(12503,'[0.5,0.5,0.5,0.5]')",
    );
    let rows = sql(
        &mut session,
        "SELECT id,l2_distance(embedding,'[0.5,0.5,0.5,0.5]') AS dist FROM committed ORDER BY dist ASC LIMIT 3",
    )
    .rows;
    assert_eq!(
        rows,
        [12502, 12503, 12501]
            .into_iter()
            .map(|id| vec![Cell::Int(id), Cell::Float(0.0)])
            .collect::<Vec<_>>()
    );

    sql(
        &mut session,
        "CREATE TABLE inmem_large(id INT PRIMARY KEY,embedding VECF32(4) DEFAULT NULL)",
    );
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON inmem_large(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT INTO inmem_large SELECT result,'[0.1,0.2,0.3,0.4]' FROM generate_series(1,7000) g",
    );
    sql(
        &mut session,
        "INSERT INTO inmem_large SELECT result+7000,'[0.1,0.2,0.3,0.4]' FROM generate_series(1,5000) g",
    );
    let rows = sql(
        &mut session,
        "SELECT id,l2_distance(embedding,'[0.5,0.5,0.5,0.5]') AS dist FROM inmem_large ORDER BY dist ASC LIMIT 5",
    )
    .rows;
    assert_eq!(
        rows,
        [2, 3, 4, 5, 1]
            .into_iter()
            .map(|id| vec![Cell::Int(id), Cell::Float(0.5477225411817617)])
            .collect::<Vec<_>>()
    );
    sql(&mut session, "COMMIT");
}

#[test]
fn f64_inner_product_and_cosine_indexes_use_their_declared_metrics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE wide(id INT PRIMARY KEY,embedding VECF64(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l2_ops')",
    );
    sql(
        &mut session,
        "INSERT INTO wide VALUES(1,'[0.1,0.2]'),(2,'[2.5,3.5]')",
    );
    assert_eq!(nearest(&mut session, "wide", "[0.1,0.2]", 1), [1]);
    assert!(
        session
            .execute(
                "SELECT id FROM wide ORDER BY l2_distance(embedding,'[0.1]') LIMIT 1",
                &[],
                false,
            )
            .is_err()
    );

    sql(
        &mut session,
        "CREATE TABLE pairwise(id INT PRIMARY KEY,embedding VECF32(2),other VECF32(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=1)",
    );
    sql(
        &mut session,
        "INSERT INTO pairwise VALUES(1,'[0,0]','[0,0]'),(2,'[2,0]','[0,0]')",
    );
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM pairwise ORDER BY l2_distance(embedding,other) ASC LIMIT 2"
        )),
        [1, 2]
    );

    sql(
        &mut session,
        "CREATE TABLE ips(id INT PRIMARY KEY,embedding VECF32(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=3 OP_TYPE 'vector_ip_ops')",
    );
    sql(
        &mut session,
        "INSERT INTO ips VALUES(1,'[0.5,0.5]'),(2,'[2,2]'),(3,'[1,1]')",
    );
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM ips ORDER BY inner_product(embedding,'[1,1]') ASC LIMIT 2"
        )),
        [2, 3]
    );
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM ips ORDER BY inner_product(embedding,'[1,1]') DESC LIMIT 2"
        )),
        [1, 3]
    );

    sql(
        &mut session,
        "CREATE TABLE cosines(id INT PRIMARY KEY,embedding VECF32(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=3 OP_TYPE 'vector_cosine_ops')",
    );
    sql(
        &mut session,
        "INSERT INTO cosines VALUES(1,'[1,0]'),(2,'[0,1]'),(3,'[1,1]')",
    );
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM cosines ORDER BY cosine_distance(embedding,'[1,0]') ASC LIMIT 1"
        )),
        [1]
    );

    sql(
        &mut session,
        "CREATE TABLE l1_only(id INT PRIMARY KEY,embedding VECF32(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l1_ops')",
    );
    sql(&mut session, "INSERT INTO l1_only VALUES(1,'[0,0]')");
    assert_eq!(nearest(&mut session, "l1_only", "[0,0]", 1), [1]);
}

#[test]
fn storage_format_rejects_missing_downgraded_and_corrupt_ivfflat_metadata() {
    for corruption in ["missing", "downgraded", "centroids", "entry"] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY,embedding VECF32(2))",
        );
        sql(&mut session, "INSERT INTO t VALUES(1,'[1,2]')");
        sql(
            &mut session,
            "CREATE INDEX embedding_ivf USING ivfflat ON t(embedding) LISTS=1",
        );
        drop(session);
        fixture.engine.take();
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        match corruption {
            "missing" => {
                tx.delete_table(redb::TableDefinition::<&str, &[u8]>::new(
                    "ivfflat_entries_v1",
                ))
                .unwrap();
            }
            "downgraded" => {
                tx.open_table(redb::TableDefinition::<&str, u64>::new("format"))
                    .unwrap()
                    .insert("version", 68)
                    .unwrap();
            }
            "centroids" | "entry" => {
                let name = if corruption == "centroids" {
                    "ivfflat_centroids_v1"
                } else {
                    "ivfflat_entries_v1"
                };
                let mut table = tx
                    .open_table(redb::TableDefinition::<&str, &[u8]>::new(name))
                    .unwrap();
                let key = table
                    .iter()
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .0
                    .value()
                    .to_owned();
                table.insert(key.as_str(), &[0u8, 1, 2][..]).unwrap();
            }
            _ => unreachable!(),
        }
        tx.commit().unwrap();
        drop(db);
        let error = match Engine::open(&fixture.path) {
            Ok(_) => panic!("corrupt IVFFLAT storage opened: {corruption}"),
            Err(error) => error,
        };
        assert_eq!(error.code, 1105, "{corruption}: {error:?}");
    }

    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    assert!(
        session
            .execute(
                "CREATE TABLE invalid(id INT PRIMARY KEY,v VECF32(2),KEY i USING ivfflat(v) LISTS=0)",
                &[],
                false,
            )
            .is_err()
    );
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let read = db.begin_read().unwrap();
    assert_eq!(
        read.open_table(redb::TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        1
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v68 reader"]
fn v68_reader_refuses_ivfflat_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,embedding VECF32(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=1)",
    );
    drop(session);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            fixture.path.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
            "--user",
            "fixture",
        ])
        .env("MORS_PASSWORD", "synthetic-test-only")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
}

#[test]
fn like_truncate_reshape_and_validation_keep_index_invariants() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE source(id INT PRIMARY KEY,embedding VECF32(2),KEY embedding_ivf USING ivfflat (embedding) LISTS=2 OP_TYPE 'vector_l2_ops')",
    );
    sql(
        &mut session,
        "INSERT INTO source VALUES(1,'[0,0]'),(2,'[1,1]'),(3,'[9,9]')",
    );
    sql(&mut session, "CREATE TABLE copied LIKE source");
    assert_eq!(
        nearest(&mut session, "copied", "[0,0]", 2),
        Vec::<i64>::new()
    );
    sql(&mut session, "INSERT INTO copied VALUES(8,'[0,0]')");
    assert_eq!(nearest(&mut session, "copied", "[0,0]", 1), [8]);
    assert_eq!(nearest(&mut session, "source", "[0,0]", 1), [1]);
    sql(&mut session, "TRUNCATE TABLE copied");
    assert!(nearest(&mut session, "copied", "[0,0]", 1).is_empty());
    sql(&mut session, "INSERT INTO copied VALUES(9,'[2,2]')");
    assert_eq!(nearest(&mut session, "copied", "[0,0]", 1), [9]);
    sql(
        &mut session,
        "ALTER TABLE source ADD COLUMN label VARCHAR(10)",
    );
    sql(&mut session, "UPDATE source SET label='near' WHERE id=1");
    assert_eq!(nearest(&mut session, "source", "[0,0]", 1), [1]);
    sql(&mut session, "ALTER TABLE source DROP COLUMN embedding");
    assert!(
        sql(&mut session, "SHOW INDEX FROM source")
            .rows
            .iter()
            .all(|row| row[2] != Cell::Text("embedding_ivf".into()))
    );

    for statement in [
        "CREATE TABLE invalid_1(id INT PRIMARY KEY,v VECF32(2),KEY i USING ivfflat(v) LISTS=0)",
        "CREATE TABLE invalid_2(id INT PRIMARY KEY,v VECF32(2),KEY i USING ivfflat(v) OP_TYPE 'vector_inner_product')",
        "CREATE TABLE invalid_3(id INT PRIMARY KEY,v INT,KEY i USING ivfflat(v))",
        "CREATE TABLE invalid_4(id INT PRIMARY KEY,v VECF32(2),KEY i USING ivfflat(v,v))",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
}
