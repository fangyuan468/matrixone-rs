use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};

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
fn distance_range_filters_selected_lists_before_topk() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE ranged(id INT PRIMARY KEY, cohort INT, embedding VECF32(1))",
    );
    let values = (1..=240)
        .map(|id| format!("({id},{},'[{id}]')", i32::from(id > 100)))
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &mut session,
        &format!("INSERT INTO ranged VALUES {values},(241,1,NULL)"),
    );
    let range = "SELECT id FROM ranged WHERE l2_distance(embedding,'[0]') >= 101 AND l2_distance(embedding,'[0]') < 106 ORDER BY l2_distance(embedding,'[0]') LIMIT 5";
    assert_eq!(ids(sql(&mut session, range)), vec![101, 102, 103, 104, 105]);
    sql(
        &mut session,
        "CREATE INDEX ranged_ivf USING ivfflat ON ranged(embedding) LISTS=8",
    );
    sql(&mut session, "SET probe_limit=8");
    assert_eq!(ids(sql(&mut session, range)), vec![101, 102, 103, 104, 105]);
    let combined = "SELECT id FROM ranged WHERE cohort=1 AND l2_distance(embedding,'[0]') > 101 AND l2_distance(embedding,'[0]') <= 106 ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=pre'";
    assert_eq!(
        ids(sql(&mut session, combined)),
        vec![102, 103, 104, 105, 106]
    );
    sql(&mut session, "SET probe_limit=1");
    assert!(ids(sql(&mut session, range)).len() < 5);
    let nested = format!("SELECT * FROM ({range}) d");
    assert!(ids(sql(&mut session, &nested)).len() < 5);
    sql(&mut session, "SET probe_limit=8");
    assert_eq!(
        ids(sql(&mut session, &nested)),
        vec![101, 102, 103, 104, 105]
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "UPDATE ranged SET embedding='[102.5]' WHERE id=1",
    );
    assert_eq!(ids(sql(&mut session, range)), vec![101, 102, 1, 103, 104]);
    assert_eq!(ids(sql(&mut session, &nested)), vec![101, 102, 1, 103, 104]);
    sql(&mut session, "ROLLBACK");
    assert_eq!(ids(sql(&mut session, range)), vec![101, 102, 103, 104, 105]);
    assert_eq!(
        ids(sql(&mut session, &nested)),
        vec![101, 102, 103, 104, 105]
    );
    let disjunction = "SELECT id FROM ranged WHERE l2_distance(embedding,'[0]') > 239 OR id=1 ORDER BY l2_distance(embedding,'[0]') LIMIT 5";
    assert_eq!(ids(sql(&mut session, disjunction)), vec![1, 240]);
}

#[test]
fn distance_range_matches_sql_comparisons_at_both_vector_widths() {
    for width in ["VECF32", "VECF64"] {
        for (function, op_type, threshold) in [
            ("l2_distance", "vector_l2_ops", "1.4142135623730951"),
            ("l2_distance_sq", "vector_l2_ops", "2"),
            ("inner_product", "vector_ip_ops", "-1"),
            ("cosine_distance", "vector_cosine_ops", "0.5"),
        ] {
            let fixture = Fixture::new();
            let mut session = fixture.session();
            sql(
                &mut session,
                &format!("CREATE TABLE vectors(id INT PRIMARY KEY, embedding {width}(2))"),
            );
            sql(
                &mut session,
                "INSERT INTO vectors VALUES (1,'[1,0]'),(2,'[0,1]'),(3,'[1,1]'),(4,'[2,0]'),(5,NULL)",
            );
            let query = format!(
                "SELECT id FROM vectors WHERE {function}(embedding,'[1,0]') <= {threshold} ORDER BY {function}(embedding,'[1,0]') LIMIT 5"
            );
            let expected = ids(sql(&mut session, &query));
            sql(
                &mut session,
                &format!(
                    "CREATE INDEX vec_idx USING ivfflat ON vectors(embedding) LISTS=1 OP_TYPE '{op_type}'"
                ),
            );
            sql(&mut session, "SET probe_limit=1");
            assert_eq!(
                ids(sql(&mut session, &query)),
                expected,
                "{width} {function}"
            );
        }
    }
}

#[test]
fn rank_pre_uses_relational_keys_and_configured_centroid_probes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE ranked(id INT PRIMARY KEY, cohort INT, embedding VECF32(1))",
    );
    let values = (1..=240)
        .map(|id| format!("({id},{},'[{id}]')", i32::from(id > 100)))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut session, &format!("INSERT INTO ranked VALUES {values}"));
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON ranked(embedding) LISTS=8",
    );
    let query = "SELECT id FROM ranked WHERE cohort=1 ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=pre'";
    sql(&mut session, "SET probe_limit=8");
    assert_eq!(ids(sql(&mut session, query)), vec![101, 102, 103, 104, 105]);
    sql(&mut session, "SET probe_limit=1");
    let narrow = ids(sql(&mut session, query));
    assert!(
        narrow.len() < 5,
        "one selected list should not cover the distant cohort: {narrow:?}"
    );
    let small = "SELECT id FROM ranked WHERE id>220 ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=pre'";
    assert_eq!(ids(sql(&mut session, small)), vec![221, 222, 223, 224, 225]);
    let combined = "SELECT id FROM ranked WHERE cohort IN (1,NULL) AND embedding IS NOT NULL AND (id BETWEEN 101 AND 240 OR id=1) ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=pre'";
    assert!(ids(sql(&mut session, combined)).len() < 5);
    sql(&mut session, "SET probe_limit=8");
    assert_eq!(
        ids(sql(&mut session, combined)),
        vec![101, 102, 103, 104, 105]
    );
    let not_filter = "SELECT id FROM ranked WHERE NOT (cohort=0) AND embedding IS NOT NULL ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=pre'";
    assert_eq!(
        ids(sql(&mut session, not_filter)),
        vec![101, 102, 103, 104, 105]
    );
    let null_in = "SELECT id FROM ranked WHERE id NOT IN (101,NULL) ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=pre'";
    assert!(ids(sql(&mut session, null_in)).is_empty());
    sql(&mut session, "SET probe_limit=1");
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE ranked SET cohort=1 WHERE id=1");
    assert_eq!(ids(sql(&mut session, query)).first(), Some(&1));
    sql(&mut session, "ROLLBACK");
    assert_eq!(ids(sql(&mut session, query)), narrow);
    assert!(session.execute("SET probe_limit=0", &[], false).is_err());
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM ranked ORDER BY id LIMIT 2 BY RANK WITH OPTION 'mode=post'"
        )),
        vec![1, 2]
    );
}

#[test]
fn rank_post_filters_after_bounded_ann_and_force_scans() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE ranked_post(id INT PRIMARY KEY, cohort INT, embedding VECF32(1))",
    );
    let values = (1..=240)
        .map(|id| format!("({id},{},'[{id}]')", i32::from(id > 20)))
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &mut session,
        &format!("INSERT INTO ranked_post VALUES {values},(241,1,NULL)"),
    );
    sql(
        &mut session,
        "CREATE INDEX ranked_post_ivf USING ivfflat ON ranked_post(embedding) LISTS=8",
    );
    sql(&mut session, "SET probe_limit=8");
    let base = "SELECT id FROM ranked_post WHERE cohort=1 AND embedding IS NOT NULL ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION ";
    let post = format!("{base}'mode=post'");
    let force = format!("{base}'mode=force'");
    assert_eq!(ids(sql(&mut session, &post)), vec![21, 22, 23, 24, 25]);
    assert_eq!(ids(sql(&mut session, &force)), vec![21, 22, 23, 24, 25]);
    let nulls = "SELECT id FROM ranked_post WHERE embedding IS NULL ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION ";
    assert_eq!(
        ids(sql(&mut session, &format!("{nulls}'mode=post'"))),
        vec![241]
    );
    assert_eq!(
        ids(sql(&mut session, &format!("{nulls}'mode=force'"))),
        vec![241]
    );
    let prepared = "SELECT id FROM ranked_post WHERE cohort=? AND embedding IS NOT NULL ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=post'";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    assert_eq!(
        ids(session.execute(prepared, &[Cell::Int(1)], false).unwrap()),
        vec![21, 22, 23, 24, 25]
    );
    let late = "SELECT id FROM ranked_post WHERE id>100 AND embedding IS NOT NULL ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION ";
    assert!(ids(sql(&mut session, &format!("{late}'mode=post'"))).is_empty());
    assert_eq!(
        ids(sql(&mut session, &format!("{late}'mode=force'"))),
        vec![101, 102, 103, 104, 105]
    );
    assert_eq!(
        ids(sql(
            &mut session,
            &format!("{late}'mode=post','fudge_factor=1000'")
        )),
        Vec::<i64>::new()
    );
    let range = "SELECT id FROM ranked_post WHERE cohort=1 AND l2_distance(embedding,'[0]') >= 100 ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION 'mode=post'";
    assert_eq!(ids(sql(&mut session, range)), vec![100, 101, 102, 103, 104]);
    let bad_dimension = "SELECT id FROM ranked_post WHERE cohort=1 AND embedding IS NOT NULL ORDER BY l2_distance(embedding,'[0,1]') LIMIT 5 BY RANK WITH OPTION 'mode=post'";
    assert!(session.execute(bad_dimension, &[], false).is_err());
    sql(&mut session, "SET probe_limit=1");
    assert!(ids(sql(&mut session, range)).len() < 5);
    sql(&mut session, "SET probe_limit=8");
    let mut old_reader = fixture.session();
    sql(&mut old_reader, "SET probe_limit=8");
    sql(&mut old_reader, "BEGIN");
    assert_eq!(ids(sql(&mut old_reader, &post)), vec![21, 22, 23, 24, 25]);
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE ranked_post SET cohort=1 WHERE id=1");
    sql(&mut session, "DELETE FROM ranked_post WHERE id=21");
    sql(
        &mut session,
        "INSERT INTO ranked_post VALUES (242,1,'[0.5]')",
    );
    assert_eq!(ids(sql(&mut session, &post)), vec![242, 1, 22, 23, 24]);
    assert_eq!(ids(sql(&mut old_reader, &post)), vec![21, 22, 23, 24, 25]);
    sql(&mut session, "ROLLBACK");
    sql(&mut old_reader, "ROLLBACK");
    assert_eq!(ids(sql(&mut session, &post)), vec![21, 22, 23, 24, 25]);
    assert!(
        session
            .execute(&format!("{base}'mode=auto'"), &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(&format!("{base}'mode=post','unknown=1'"), &[], false)
            .is_err()
    );
}

#[test]
fn filtered_search_fills_limit_when_nearest_rows_fail_where() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE filtered(id INT PRIMARY KEY, cohort INT, embedding VECF32(1))",
    );
    let values = (1..=65)
        .map(|id| format!("({id},{},'[{id}]')", i32::from(id > 50)))
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &mut session,
        &format!("INSERT INTO filtered VALUES {values}"),
    );
    let query = "SELECT id FROM filtered WHERE cohort=1
                 ORDER BY l2_distance(embedding,'[0]') LIMIT 10";
    let truth = ids(sql(&mut session, query));
    assert_eq!(truth, (51..=60).collect::<Vec<_>>());
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON filtered(embedding) LISTS=1",
    );
    let observed = ids(sql(&mut session, query));
    eprintln!("expected={truth:?} observed={observed:?}");
    assert_eq!(observed, truth);
    assert_eq!(
        ids(sql(
            &mut session,
            "SELECT id FROM filtered WHERE cohort=1
             ORDER BY l2_distance(embedding,'[0]') LIMIT 10 OFFSET 8"
        )),
        (59..=65).collect::<Vec<_>>()
    );
}

#[test]
fn primary_in_prefilter_preserves_exact_results_and_transaction_visibility() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE selected(id INT PRIMARY KEY, embedding VECF32(1))",
    );
    let values = (1..=65)
        .map(|id| format!("({id},'[{id}]')"))
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &mut session,
        &format!("INSERT INTO selected VALUES {values}"),
    );
    let query = "SELECT v.id FROM selected AS v WHERE v.id IN (51,52,53,54,54,55,56,57,58,59,60,61,62,63,64,65) ORDER BY l2_distance(v.embedding,'[0]') LIMIT 4 OFFSET 2";
    let expected = ids(sql(&mut session, query));
    assert_eq!(expected, [53, 54, 55, 56]);
    sql(
        &mut session,
        "CREATE INDEX selected_ivf USING ivfflat ON selected(embedding) LISTS=2",
    );
    assert_eq!(ids(sql(&mut session, query)), expected);
    let prepared = "SELECT id FROM selected WHERE id IN (?,52,53,54,55,56) ORDER BY l2_distance(embedding,'[0]') LIMIT 2";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    assert_eq!(
        ids(session.execute(prepared, &[Cell::Int(51)], false).unwrap()),
        [51, 52]
    );
    let mut old_reader = fixture.session();
    sql(&mut old_reader, "BEGIN");
    assert_eq!(ids(sql(&mut old_reader, query)), expected);
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "UPDATE selected SET embedding='[0]' WHERE id=65",
    );
    assert_eq!(ids(sql(&mut session, query)), [52, 53, 54, 55]);
    assert_eq!(ids(sql(&mut old_reader, query)), expected);
    sql(&mut session, "ROLLBACK");
    sql(&mut old_reader, "ROLLBACK");
    assert_eq!(ids(sql(&mut session, query)), expected);
    let insufficient = "SELECT id FROM selected WHERE id IN (51,52,999) ORDER BY l2_distance(embedding,'[0]') LIMIT 8";
    assert_eq!(ids(sql(&mut session, insufficient)), [51, 52]);
    let large_list = (1..=257)
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let over_budget = format!(
        "SELECT id FROM selected WHERE id IN ({large_list}) ORDER BY l2_distance(embedding,'[0]') LIMIT 3"
    );
    assert_eq!(ids(sql(&mut session, &over_budget)), [1, 2, 3]);
    sql(
        &mut session,
        "UPDATE selected SET embedding=NULL WHERE id=51",
    );
    let null_rows = ids(sql(&mut session, query));
    sql(&mut session, "DROP INDEX selected_ivf ON selected");
    assert_eq!(ids(sql(&mut session, query)), null_rows);
}

#[test]
fn null_and_mixed_precision_distance_keep_scalar_semantics_with_an_index() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE v(id INT PRIMARY KEY, embedding VECF32(2))",
    );
    sql(&mut session, "INSERT INTO v VALUES(1,'[2,1]'),(2,'[1,2]')");
    let mixed = "SELECT id FROM v
                 ORDER BY l2_distance(embedding, CAST('[1.00000001,1.00000004]' AS VECF64(2))) LIMIT 1";
    let null = "SELECT id, l2_distance(embedding,NULL) AS distance
                FROM v ORDER BY distance LIMIT 2";
    let exact = ids(sql(&mut session, mixed));
    let null_rows = sql(&mut session, null).rows;
    assert_eq!(exact, [2]);
    assert_eq!(null_rows.len(), 2);
    assert!(null_rows.iter().all(|row| row[1] == Cell::Null));
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON v(embedding) LISTS=1",
    );
    assert_eq!(ids(sql(&mut session, mixed)), exact);
    assert_eq!(sql(&mut session, null).rows, null_rows);
}

#[test]
fn rounded_distance_keeps_sql_order_and_nulls_across_probes_and_snapshots() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE app");
    sql(
        &mut session,
        "CREATE TABLE app.v(id INT PRIMARY KEY, embedding VECF32(1))",
    );
    sql(
        &mut session,
        "INSERT INTO app.v VALUES (1,'[1]'),(2,'[10]'),(3,NULL)",
    );
    let query =
        "SELECT id, round(l2_distance(embedding,'[0]'),1) AS d FROM app.v ORDER BY d LIMIT 3";
    let exact = sql(&mut session, query).rows;
    assert_eq!(exact[0], [Cell::Int(3), Cell::Null]);
    assert_eq!(exact.len(), 3);
    sql(
        &mut session,
        "CREATE INDEX vec USING ivfflat ON app.v(embedding) LISTS=2",
    );
    sql(&mut session, "CREATE SNAPSHOT saved FOR TABLE app v");
    for probes in [1, 2] {
        sql(&mut session, &format!("SET probe_limit={probes}"));
        assert_eq!(sql(&mut session, query).rows, exact);
        let filtered = "SELECT id FROM app.v WHERE embedding IS NOT NULL
                        ORDER BY round(l2_distance(embedding,'[0]')) LIMIT 1 OFFSET 1
                        BY RANK WITH OPTION 'mode=post'";
        assert_eq!(ids(sql(&mut session, filtered)), [2]);
        assert_eq!(nearest(&mut session, "app.v", "[0]", 3), &[1, 2][..probes]);
    }
    sql(&mut session, "UPDATE app.v SET embedding='[5]' WHERE id=3");
    let historical = query.replace("app.v", "app.v {snapshot='saved'}");
    assert_eq!(sql(&mut session, &historical).rows, exact);
}

#[test]
fn squared_distance_candidate_ranking_distinguishes_equal_f32_roots() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE v(id INT PRIMARY KEY, embedding VECF32(2))",
    );
    sql(
        &mut session,
        "INSERT INTO v VALUES(1,'[1,0.0003]'),(2,'[1,0]')",
    );
    let query = "SELECT id FROM v ORDER BY l2_distance_sq(embedding,'[0,0]') LIMIT 1";
    assert_eq!(ids(sql(&mut session, query)), [2]);
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON v(embedding) LISTS=1",
    );
    assert_eq!(ids(sql(&mut session, query)), [2]);
}

#[test]
fn indexed_projection_can_read_a_nested_source_in_a_write_transaction() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE v(id INT PRIMARY KEY, embedding VECF32(1), KEY vec USING ivfflat(embedding))",
    );
    sql(
        &mut session,
        "CREATE TABLE notes(id INT PRIMARY KEY, n INT)",
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO v VALUES(1,'[1]'),(2,'[2]')");
    sql(&mut session, "INSERT INTO notes VALUES(1,10),(2,20)");
    let reply = sql(
        &mut session,
        "SELECT id,(SELECT n FROM notes WHERE notes.id=v.id) FROM v
         ORDER BY l2_distance(embedding,'[2]') LIMIT 1",
    );
    assert_eq!(reply.rows, [vec![Cell::Int(2), Cell::Int(20)]]);
    sql(&mut session, "ROLLBACK");
    assert!(nearest(&mut session, "v", "[2]", 1).is_empty());
}

#[test]
fn clustered_entries_follow_row_versions_tenant_scope_and_named_snapshots() {
    let mut fixture = Fixture::new();
    let mut writer = fixture.session();
    sql(&mut writer, "CREATE DATABASE app");
    sql(
        &mut writer,
        "CREATE TABLE app.v(id INT PRIMARY KEY, embedding VECF32(1))",
    );
    sql(
        &mut writer,
        "INSERT INTO app.v VALUES(1,'[1]'),(2,'[100]'),(3,'[2]'),(4,NULL)",
    );
    sql(
        &mut writer,
        "CREATE INDEX v_ivf USING ivfflat ON app.v(embedding) LISTS=2",
    );
    sql(&mut writer, "CREATE SNAPSHOT saved FOR TABLE app v");

    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(42).unwrap();
    let mut tenant = engine.session_for_tenant(42).unwrap();
    sql(&mut tenant, "CREATE DATABASE app");
    sql(
        &mut tenant,
        "CREATE TABLE app.v(id INT PRIMARY KEY, embedding VECF32(1), KEY v_ivf USING ivfflat(embedding))",
    );
    sql(&mut tenant, "INSERT INTO app.v VALUES(99,'[0]')");
    assert_eq!(nearest(&mut tenant, "app.v", "[0]", 2), [99]);

    let mut old_reader = fixture.session();
    sql(&mut old_reader, "BEGIN");
    assert_eq!(nearest(&mut old_reader, "app.v", "[0]", 2), [1, 3]);

    for finish in ["ROLLBACK", "COMMIT"] {
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "UPDATE app.v SET embedding='[101]' WHERE id=1");
        sql(&mut writer, "UPDATE app.v SET embedding=NULL WHERE id=2");
        sql(&mut writer, "DELETE FROM app.v WHERE id=3");
        sql(&mut writer, "UPDATE app.v SET embedding='[4]' WHERE id=4");
        sql(&mut writer, "INSERT INTO app.v VALUES(5,'[0]')");
        assert_eq!(nearest(&mut writer, "app.v", "[0]", 5), [5, 4, 1]);
        assert_eq!(nearest(&mut old_reader, "app.v", "[0]", 2), [1, 3]);
        sql(&mut writer, finish);
        let expected: &[i64] = if finish == "ROLLBACK" {
            &[1, 3]
        } else {
            &[5, 4]
        };
        assert_eq!(nearest(&mut writer, "app.v", "[0]", 2), expected);
    }
    assert_eq!(nearest(&mut old_reader, "app.v", "[0]", 2), [1, 3]);
    assert_eq!(nearest(&mut tenant, "app.v", "[0]", 2), [99]);
    drop((writer, old_reader, tenant));

    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut writer = fixture.session();
    assert_eq!(
        sql(&mut writer, "SELECT id FROM app.v ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(4)],
            vec![Cell::Int(5)],
        ],
        "committed rows missing after reopen"
    );
    assert_eq!(nearest(&mut writer, "app.v", "[0]", 2), [5, 4]);
    assert_eq!(
        nearest(&mut writer, "app.v {snapshot='saved'}", "[0]", 2),
        [1, 3]
    );
    assert_eq!(
        ids(sql(
            &mut writer,
            "SELECT * FROM (SELECT id FROM app.v {snapshot='saved'} ORDER BY l2_distance(embedding,'[0]') LIMIT 2) d",
        )),
        [1, 3]
    );
    sql(&mut writer, "RESTORE TABLE app.v{snapshot=saved}");
    assert_eq!(nearest(&mut writer, "app.v", "[0]", 2), [1, 3]);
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
        vec![vec![Cell::Text("ivfflat".into()), Cell::Null]; 3]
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
    for name in ["ivfflat_entries_v2", "ivfflat_centroids_v1"] {
        assert!(crate::common::physical::table_keys::<&[u8]>(&fixture.path, name).is_empty());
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
            .map(|id| vec![Cell::Int(id), Cell::Float(0.5477225184440613)])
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
            .map(|id| vec![Cell::Int(id), Cell::Float(0.5477225184440613)])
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
    for corruption in ["missing", "downgraded", "centroids", "entry", "locator"] {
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
        corrupt_rocks_index(&fixture.path, corruption);
        let error = match Engine::open(&fixture.path) {
            Ok(_) => panic!("corrupt IVFFLAT storage opened: {corruption}"),
            Err(error) => error,
        };
        let expected = if corruption == "downgraded" {
            1235
        } else {
            1105
        };
        assert_eq!(error.code, expected, "{corruption}: {error:?}");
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
    assert_eq!(
        crate::common::physical::open(&fixture.path)
            .get(crate::common::physical::key("format", b"version"))
            .unwrap()
            .unwrap(),
        91u64.to_le_bytes()
    );
}

#[test]
fn healthy_ivfflat_reopens_and_explicit_verify_checks_metadata() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE healthy_ivf(id INT PRIMARY KEY,embedding VECF32(2),KEY embedding_ivf USING ivfflat(embedding) LISTS=2)",
    );
    sql(
        &mut session,
        "INSERT INTO healthy_ivf VALUES(1,'[0,0]'),(2,'[2,2]'),(3,'[1,1]')",
    );
    assert_eq!(nearest(&mut session, "healthy_ivf", "[0,0]", 2), [1, 3]);
    drop(session);
    fixture.engine.take();

    let started = std::time::Instant::now();
    let report = Engine::verify_storage(&fixture.path).unwrap();
    let verify_elapsed = started.elapsed();
    eprintln!(
        "healthy IVFFLAT explicit verify: {:?}, tables={}, blocks={}, columns={}",
        verify_elapsed, report.tables_checked, report.blocks_checked, report.columns_checked
    );

    let open_started = std::time::Instant::now();
    let reopened = Engine::open(&fixture.path).unwrap();
    let open_elapsed = open_started.elapsed();
    let mut session = reopened.session();
    let query_started = std::time::Instant::now();
    assert_eq!(nearest(&mut session, "healthy_ivf", "[0,0]", 2), [1, 3]);
    eprintln!(
        "healthy IVFFLAT reopen: {:?}, query after reopen: {:?}",
        open_elapsed,
        query_started.elapsed()
    );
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

fn corrupt_rocks_index(path: &std::path::Path, corruption: &str) {
    let db = crate::common::physical::open(path);
    match corruption {
        "missing" => {
            for suffix in crate::common::physical::keys_in(&db, "ivfflat_entries_v2") {
                db.delete(crate::common::physical::key(
                    "ivfflat_entries_v2",
                    suffix.as_bytes(),
                ))
                .unwrap();
            }
            db.delete(b"\0ivfflat_entries_v2").unwrap();
        }
        "downgraded" => db
            .put(
                crate::common::physical::key("format", b"version"),
                68u64.to_le_bytes(),
            )
            .unwrap(),
        "locator" | "centroids" | "entry" => {
            let (name, bytes) = match corruption {
                "locator" => ("ivfflat_locations_v2", 999u64.to_le_bytes().to_vec()),
                "centroids" => ("ivfflat_centroids_v1", vec![0, 1, 2]),
                _ => ("ivfflat_entries_v2", vec![0, 1, 2]),
            };
            let first = crate::common::physical::keys_in(&db, name)
                .into_iter()
                .next()
                .unwrap();
            db.put(crate::common::physical::key(name, first.as_bytes()), bytes)
                .unwrap();
        }
        _ => unreachable!(),
    }
}

#[test]
fn indexed_vector_table_in_query_sources() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for q in [
        "CREATE TABLE vec(id INT PRIMARY KEY, embedding VECF32(2), KEY ke USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l2_ops')",
        "INSERT INTO vec VALUES (1,'[0,0]'),(2,'[3,4]')",
    ] {
        sql(&mut s, q);
    }
    let derived = "SELECT id FROM (SELECT id FROM vec WHERE id=2) d";
    for (q, expected) in [
        ("SELECT id FROM vec WHERE id=2", vec![2]),
        ("SELECT * FROM (SELECT id FROM vec WHERE id=2) x", vec![2]),
        (
            "SELECT id FROM vec WHERE id=2 UNION ALL SELECT 7",
            vec![2, 7],
        ),
        (
            "WITH x AS (SELECT id FROM vec WHERE id=2) SELECT * FROM x",
            vec![2],
        ),
        (
            "SELECT * FROM (SELECT id FROM vec ORDER BY id LIMIT 1) x",
            vec![1],
        ),
        (
            "SELECT * FROM (SELECT id FROM vec ORDER BY l2_distance(embedding,'[0,0]') LIMIT 1) x",
            vec![1],
        ),
    ] {
        let prepared = s.execute(q, &[], true).unwrap();
        assert_eq!(prepared.columns[0].name, "id", "{q}");
        assert!(prepared.rows.is_empty(), "{q}");
        assert_eq!(ids(sql(&mut s, q)), expected, "{q}");
    }
    sql(&mut s, "CREATE VIEW vf AS SELECT id FROM vec WHERE id=2");
    assert_eq!(ids(sql(&mut s, "SELECT * FROM vf")), vec![2]);
    sql(&mut s, "CREATE TABLE result_target (id INT)");
    assert_eq!(
        sql(&mut s, &format!("INSERT INTO result_target {derived}")).affected,
        1
    );
    assert_eq!(ids(sql(&mut s, "SELECT * FROM result_target")), vec![2]);
    sql(&mut s, &format!("PREPARE p FROM '{derived}'"));
    assert_eq!(ids(sql(&mut s, "EXECUTE p")), vec![2]);
    let nearest =
        "SELECT * FROM (SELECT id FROM vec ORDER BY l2_distance(embedding,'[0,0]') LIMIT 3) d";
    let filtered = "SELECT * FROM (SELECT id FROM vec WHERE id<>1 ORDER BY l2_distance(embedding,'[0,0]') LIMIT 2) d";
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO vec VALUES (3,'[1,0]'),(4,NULL)");
    assert_eq!(ids(sql(&mut s, nearest)), vec![1, 3, 2]);
    assert_eq!(ids(sql(&mut s, filtered)), vec![4, 3]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(ids(sql(&mut s, nearest)), vec![1, 2]);
    assert_eq!(ids(sql(&mut s, filtered)), vec![2]);
}
