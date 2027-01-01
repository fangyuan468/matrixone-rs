use super::*;

#[test]
fn parenthesized_in_set_builds_subquery_and_rejects_trailing_items() {
    for (operator, expected) in [
        ("INTERSECT", SetOperator::Intersect),
        ("EXCEPT", SetOperator::Except),
        ("MINUS", SetOperator::Except),
    ] {
        let sql = format!("SELECT 1 WHERE 1 NOT IN ((SELECT 1) {operator} SELECT 2)");
        let Statement::Query(query) = parse(&sql).unwrap() else {
            panic!("expected query: {sql}");
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            panic!("expected SELECT: {sql}");
        };
        let Some(Expr::InSubquery {
            negated: true,
            subquery,
            ..
        }) = &select.selection
        else {
            panic!("expected NOT IN subquery: {sql}");
        };
        assert!(
            matches!(subquery.body.as_ref(), SetExpr::SetOperation { op, .. } if *op == expected)
        );
        let canonical = query.to_string();
        assert!(!canonical.contains(dialect::PARENTHESIZED_IN_SET_MARKER));
        assert_eq!(
            parse::parse_with_dialect(&canonical, true)
                .unwrap()
                .to_string(),
            canonical
        );
    }
    let sql = "SELECT 1 WHERE 1 IN ((SELECT 1) EXCEPT (SELECT 2),3)";
    let error = parse(sql).unwrap_err();
    assert_eq!((error.code, error.state), (1064, "HY000"));
}

#[cfg(test)]
#[test]
fn view_dual_matches_select_without_losing_qualified_sources() {
    for (table, count) in [("dual", 0), ("db.dual", 1)] {
        let select = format!("SELECT 1 AS n FROM {table}");
        let Command::Select(expected, 0, _) = compile(&select, &[], false).unwrap() else {
            panic!("expected SELECT");
        };
        let Command::CreateView(_, query, source) =
            compile(&format!("CREATE VIEW v AS {select}"), &[], false).unwrap()
        else {
            panic!("expected CREATE VIEW");
        };
        assert_eq!(query, expected);
        assert_eq!(crate::views::parse_query(&source, false).unwrap(), query);
        assert_eq!(sources(&query).unwrap().len(), count);
    }
}

#[cfg(test)]
#[test]
fn index_option_extraction_tracks_secondary_constraints() {
    let options = parse_details(
        "CREATE TABLE d.t(id INT PRIMARY KEY, value INT, note VARCHAR(10), UNIQUE KEY u(value) COMMENT 'unique', KEY n(note) USING BTREE COMMENT 'ordinary')",
        false,
    )
    .unwrap().index_options;
    assert_eq!(options.len(), 2);
    assert_eq!(options[0].comment, "unique");
    assert_eq!(options[0].algorithm, "");
    assert_eq!(options[1].comment, "ordinary");
    assert_eq!(options[1].algorithm, "BTREE");

    let options = parse_details(
        "CREATE INDEX i USING BTREE ON d.t(value) COMMENT 'created'",
        false,
    )
    .unwrap()
    .index_options;
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].comment, "created");
    assert_eq!(options[0].algorithm, "BTREE");
}

#[cfg(test)]
mod snapshot_source_tests {
    use super::*;

    fn prepared_sources(sql: &str) -> Vec<(String, String)> {
        let Command::Select(query, _, _) = compile(sql, &[], true).unwrap() else {
            panic!("expected SELECT");
        };
        struct Sources(Vec<(String, String)>);
        impl Visitor for Sources {
            type Break = ();
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
                if let TableFactor::Table {
                    name,
                    version:
                        Some(TableVersion::ForSystemTimeAsOf(Expr::Value(Value::SingleQuotedString(
                            snapshot,
                        )))),
                    ..
                } = factor
                {
                    self.0.push((name.to_string(), snapshot.clone()));
                }
                ControlFlow::Continue(())
            }
        }
        let mut sources = Sources(Vec::new());
        let _ = query.visit(&mut sources);
        sources.0
    }

    #[test]
    fn snapshot_source_markers_follow_syntax_occurrences() {
        assert_eq!(
            prepared_sources(
                "SELECT (SELECT max(id) FROM d.t {snapshot='before'})                  FROM d.t {snapshot='after'} AS a JOIN d.t AS live ON a.id=live.id"
            ),
            [
                ("d.t".into(), "before".into()),
                ("d.t".into(), "after".into()),
            ]
        );
        assert_eq!(
            prepared_sources(
                "WITH q AS (SELECT id FROM d.t {snapshot='left'})                  SELECT id FROM q UNION ALL SELECT id FROM d.t {snapshot='right'}"
            ),
            [
                ("d.t".into(), "left".into()),
                ("d.t".into(), "right".into()),
            ]
        );
        let Command::Select(_, parameters, _) = compile(
            "SELECT ? FROM d.t {snapshot='s'} WHERE id=?",
            &[Cell::Int(13), Cell::Int(27)],
            false,
        )
        .unwrap() else {
            panic!("expected SELECT");
        };
        assert_eq!(parameters, 2);
    }

    #[test]
    fn snapshot_source_rejects_misplaced_and_unsupported_hints() {
        for sql in [
            "SELECT t {snapshot='s'} FROM t",
            "SELECT * FROM t AS alias {snapshot='s'}",
            "SELECT * FROM d {snapshot='s'}.t",
            "SELECT * FROM t {snapshot='s'} {snapshot='other'}",
            "SELECT * FROM t {snapshot=?}",
            "SELECT * FROM t {snapshot='s'} FOR UPDATE",
            "SELECT * FROM t FOR SYSTEM_TIME AS OF 's'",
            "SELECT * FROM t {snapshot='s'}, u FOR SYSTEM_TIME AS OF 's'",
            "WITH q AS (SELECT * FROM t) SELECT * FROM q {snapshot='s'}",
            "WITH q AS (SELECT * FROM t {snapshot='s'}) UPDATE t SET id=7",
            "DELETE FROM t {snapshot='s'}",
            "CREATE VIEW v AS SELECT * FROM t {snapshot='s'}",
            "CREATE TABLE copied AS SELECT * FROM t {snapshot='s'}",
        ] {
            assert!(compile(sql, &[], true).is_err(), "{sql}");
        }
    }
}

#[cfg(test)]
mod w4_p1d1_tests {
    use super::*;

    fn capture(sql: &str, params: &[Cell]) -> ReadSelectCtes {
        let (command, ctes) = compile_with_ctes(sql, params, false).unwrap();
        assert!(matches!(command, Command::Select(..)));
        ctes.expect("live SELECT should retain CTE identities")
    }

    #[test]
    fn w4_p1f3_reference_positions_come_from_original_scopes() {
        let ctes = capture(
            "WITH a AS (SELECT 1 AS n), b AS (SELECT 1 AS n) SELECT a.n FROM a JOIN b ON a.n=b.n WHERE a.n=(SELECT MAX(n) FROM a)",
            &[],
        );
        assert_eq!(ctes.references.len(), 3);
        let root = ctes.references[0].select_position.unwrap();
        assert_eq!(ctes.references[0].source_index, 0);
        assert_eq!(ctes.references[1].select_position, Some(root));
        assert_eq!(ctes.references[1].source_index, 1);
        assert_ne!(ctes.references[0].id, ctes.references[1].id);
        assert_ne!(ctes.references[2].select_position, Some(root));
        assert!(ctes.references[2].select_position.is_some());
        assert_eq!(ctes.references[2].source_index, 0);
        assert_eq!(ctes.references[0].id, ctes.references[2].id);
    }

    #[test]
    fn w4_p1d1_same_declaration_and_distinct_declarations() {
        let ctes = capture(
            "WITH a AS (SELECT 1 AS n), b AS (SELECT 1 AS n) SELECT a.n FROM a, a x, b",
            &[],
        );
        assert_eq!(ctes.declarations.len(), 2);
        assert_ne!(ctes.declarations[0].id, ctes.declarations[1].id);
        assert_eq!(ctes.references.len(), 3);
        assert_eq!(ctes.references[0].id, ctes.declarations[0].id);
        assert_eq!(ctes.references[1].id, ctes.declarations[0].id);
        assert_eq!(ctes.references[2].id, ctes.declarations[1].id);
        assert_eq!(
            ctes.references.iter().map(|r| r.factor).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn w4_p1d1_declaration_order_and_qualified_physical_name() {
        let ctes = capture(
            "WITH a AS (SELECT * FROM b), b AS (SELECT 1 AS n), c AS (SELECT * FROM b) SELECT * FROM c, d.b",
            &[],
        );
        assert!(ctes.declarations[0].references.is_empty());
        assert_eq!(ctes.declarations[2].references.len(), 1);
        assert_eq!(
            ctes.declarations[2].references[0].id,
            ctes.declarations[1].id
        );
        assert_eq!(ctes.references.len(), 1);
        assert_eq!(ctes.references[0].id, ctes.declarations[2].id);
        assert_eq!(ctes.references[0].factor, 0);
    }

    #[test]
    fn w4_p1d1_dual_references_index_original_factors() {
        struct Factors(Vec<String>);
        impl Visitor for Factors {
            type Break = ();
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
                self.0.push(factor.to_string());
                ControlFlow::Continue(())
            }
        }
        let direct = capture("WITH `dual` AS (SELECT 1 AS n) SELECT n FROM `dual`", &[]);
        let mut direct_factors = Factors(Vec::new());
        let _ = direct.root.visit(&mut direct_factors);
        assert_eq!(direct_factors.0[direct.references[0].factor], "`dual`");
        assert_eq!(direct.references[0].id, direct.declarations[0].id);
        let ctes = capture(
            "WITH `dual` AS (SELECT 1 AS n FROM DUAL), b AS (SELECT n FROM `dual`) SELECT n FROM b WHERE n=(SELECT n FROM `dual`)",
            &[],
        );
        let mut root = Factors(Vec::new());
        let _ = ctes.root.visit(&mut root);
        for reference in &ctes.references {
            let name = &root.0[reference.factor];
            assert_eq!(
                name.trim_matches('`').to_ascii_lowercase(),
                if reference.id.ordinal == 0 {
                    "dual"
                } else {
                    "b"
                }
            );
        }
        let declaration = &ctes.declarations[1];
        let mut factors = Factors(Vec::new());
        let _ = declaration.query.visit(&mut factors);
        assert_eq!(factors.0[declaration.references[0].factor], "`dual`");
        assert_eq!(declaration.references[0].id, ctes.declarations[0].id);
        assert!(
            !ctes.declarations[0]
                .input
                .to_string()
                .to_ascii_uppercase()
                .contains("FROM DUAL")
        );
        assert!(
            ctes.declarations[0]
                .query
                .to_string()
                .to_ascii_uppercase()
                .contains("FROM DUAL")
        );
    }

    #[test]
    fn w4_p1d1_parameter_binding_and_existing_rejections() {
        let query = "WITH a AS (SELECT ? AS n) SELECT n FROM a WHERE n > ?";
        let statement = parse_details(query, false).unwrap().statement;
        assert!(
            validate_cte_parameter_order(&statement, false)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            validate_cte_parameter_order(&statement, true)
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        let ctes = capture(query, &[Cell::Int(9), Cell::Int(3)]);
        assert!(ctes.declarations[0].input.to_string().contains('9'));
        assert!(ctes.root.to_string().contains('3'));
        assert!(compile_with_ctes(query, &[Cell::Int(9)], false).is_err());
        for sql in [
            "WITH a AS (SELECT ? AS n) SELECT 1",
            "WITH a AS (SELECT ? AS n) SELECT a.n FROM a, a b",
            "WITH a AS (SELECT ? AS n), b AS (SELECT ? AS n) SELECT b.n FROM b, a",
        ] {
            let old = compile(sql, &[], true).err().expect("legacy rejection");
            let new = compile_with_ctes(sql, &[], true)
                .err()
                .expect("same rejection");
            assert_eq!(
                (old.code, old.state, old.message),
                (new.code, new.state, new.message),
                "{sql}"
            );
        }
        assert!(compile_with_ctes(query, &[], true).unwrap().1.is_none());
    }

    #[test]
    fn w4_p1d1_chained_parameters_keep_original_positions() {
        let ctes = capture(
            "WITH a AS (SELECT ? AS n), b AS (SELECT n FROM a WHERE n > ?) SELECT n FROM b WHERE n < ?",
            &[Cell::Int(9), Cell::Int(3), Cell::Int(12)],
        );
        assert_eq!(
            ctes.declarations[1].references[0].id,
            ctes.declarations[0].id
        );
        let input = ctes.declarations[1].input.to_string();
        assert!(input.contains('9'), "{input}");
        assert!(input.contains('3'), "{input}");
        assert!(!input.contains("12"), "{input}");
        assert!(ctes.root.to_string().contains("12"));
    }

    #[test]
    fn w4_p1d1_subquery_references_and_nested_scope_fallback() {
        let ctes = capture(
            "WITH a AS (SELECT 1 AS n) SELECT n FROM a WHERE n = (SELECT MAX(n) FROM a)",
            &[],
        );
        assert_eq!(ctes.references.len(), 2);
        assert!(
            ctes.references
                .iter()
                .all(|reference| reference.id == ctes.declarations[0].id)
        );
        let nested =
            "WITH a AS (SELECT 1 AS n) SELECT * FROM (WITH a AS (SELECT 2 AS n) SELECT * FROM a) q";
        assert!(compile_with_ctes(nested, &[], false).is_err());
    }
}

#[cfg(test)]
mod nested_select_tests {
    use super::*;

    #[test]
    fn nested_derived_shapes_bind_without_reentering_ddl_classification() {
        let mut inner = "SELECT id FROM t WHERE id > ?".to_owned();
        for i in 0..8 {
            inner = format!("SELECT id FROM ({inner}) d{i}");
        }
        let text = format!("SELECT l.id FROM ({inner}) l JOIN (SELECT id FROM t) r ON l.id=r.id");
        assert!(matches!(
            compile(&text, &[], true).unwrap(),
            Command::Select(_, 1, _)
        ));
        assert!(matches!(
            compile(&text, &[Cell::Int(1)], false).unwrap(),
            Command::Select(_, 1, _)
        ));
        let invalid = text.replace(
            "SELECT id FROM t WHERE",
            "SELECT DISTINCT ON (id) id FROM t WHERE",
        );
        assert!(compile(&invalid, &[], true).is_err());
    }
}

#[test]
fn rank_options_are_query_metadata_and_never_limit_by_identifiers() {
    for (option, expected) in [
        ("'mode=pre'", RankMode::Pre),
        ("'mode=post'", RankMode::Post),
        ("'mode=force'", RankMode::Force),
        ("'fudge_factor=3.0'", RankMode::Default),
    ] {
        let sql = format!(
            "SELECT `__mors_rank_mode_post` FROM t WHERE id=? ORDER BY id LIMIT 2 BY RANK WITH OPTION {option};"
        );
        for prepare in [false, true] {
            let args = [Cell::Int(1)];
            let Command::Select(query, 1, meta) =
                compile(&sql, if prepare { &[] } else { &args }, prepare).unwrap()
            else {
                panic!("lost SELECT metadata")
            };
            assert_eq!(meta.rank(&query), Some(expected));
            assert!(query.limit_by.is_empty());
            assert_eq!(query.to_string().matches("__mors_rank_mode_").count(), 1);
        }
    }
    for sql in [
        "SELECT __mors_rank_mode_pre FROM t LIMIT 1",
        "SELECT 'BY RANK WITH OPTION' FROM t LIMIT 1",
        "SELECT id FROM (SELECT `__mors_rank_mode_force` AS id FROM t) d LIMIT 2",
    ] {
        let Command::Select(q, 0, meta) = compile(sql, &[], false).unwrap() else {
            panic!()
        };
        assert_eq!(meta.rank(&q), None);
        assert!(q.limit_by.is_empty());
    }
    for sql in [
        "SELECT id FROM t LIMIT 1 BY __mors_rank_mode_pre",
        "SELECT id FROM t LIMIT 1 BY `__mors_rank_mode_post` BY RANK WITH OPTION 'mode=force'",
        "SELECT (SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=pre')",
        "SELECT id FROM (SELECT id FROM t BY RANK WITH OPTION 'mode=pre') d LIMIT 1",
        "(SELECT id FROM t LIMIT 1 BY RANK WITH OPTION) UNION ALL SELECT 1",
        "(SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=bad') UNION ALL SELECT 1",
        "(SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=pre',) UNION ALL SELECT 1",
        "(SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=pre' AND id=2) UNION SELECT 1",
        "SELECT id FROM t UNION SELECT id FROM t LIMIT 2 BY RANK WITH OPTION 'mode=pre'",
        "INSERT INTO out_table SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=post'",
        "SELECT id FROM t WHERE id=2 BY RANK WITH OPTION 'mode=post'; SELECT 1",
        "SELECT id FROM (SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=pre') d FOR UPDATE",
        "SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=pre' BY RANK WITH OPTION 'mode=post'",
        "SELECT id FROM t LIMIT 1 BY RANK WITH OPTION 'mode=invalid'",
    ] {
        for prepare in [false, true] {
            assert!(compile(sql, &[], prepare).is_err(), "{sql}");
        }
    }
}

#[test]
fn rank_modes_are_bound_to_select_locations_through_cte_and_set_lowering() {
    use sqlparser::ast::{Query, Visit, Visitor};
    use std::ops::ControlFlow;
    struct Capture<'a>(&'a ParsedQueryMeta, Vec<RankMode>, Vec<Query>);
    impl Visitor for Capture<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            assert!(query.limit_by.is_empty());
            if let Some(mode) = self.0.rank(query) {
                self.1.push(mode);
                self.2.push(query.clone());
            }
            ControlFlow::Continue(())
        }
    }
    let sql = "WITH a AS (SELECT id FROM t ORDER BY id LIMIT 3 BY RANK WITH OPTION 'mode=post'),
                    b AS (SELECT id FROM t ORDER BY id LIMIT 3 BY RANK WITH OPTION 'mode=force')
               SELECT * FROM a UNION ALL SELECT * FROM b UNION ALL SELECT * FROM a
               UNION ALL (SELECT id FROM t ORDER BY id LIMIT 3 BY /* BY RANK WITH OPTION */ RANK WITH OPTION 'mode=pre','fudge_factor=4')
               ORDER BY id LIMIT 2";
    for prepare in [false, true] {
        let Command::Select(query, 0, meta) = compile(sql, &[], prepare).unwrap() else {
            panic!()
        };
        let mut seen = Capture(&meta, Vec::new(), Vec::new());
        let _ = query.visit(&mut seen);
        assert_eq!(
            seen.1,
            [
                RankMode::Post,
                RankMode::Force,
                RankMode::Post,
                RankMode::Pre
            ]
        );
        assert_eq!(seen.2[0], seen.2[1]);
        assert!(!meta.same_plan(&seen.2[0], &seen.2[1]));
        assert!(meta.same_plan(&seen.2[0], &seen.2[2]));
        assert!(meta.rank(&query).is_none());
    }
}
