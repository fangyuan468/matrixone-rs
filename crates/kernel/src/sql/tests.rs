use super::*;

#[cfg(test)]
#[test]
fn legacy_dual_definitions_retain_their_original_relation() {
    // Older definitions may intentionally refer to a real unqualified table
    // named dual. Changing live syntax must not reinterpret persisted SQL.
    let Command::Select(query, _) = compile_stored("SELECT n FROM dual", false).unwrap() else {
        panic!("expected stored query");
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!();
    };
    assert_eq!(select.from.len(), 1);
    assert_eq!(relation(&select.from[0]).unwrap().to_string(), "dual");
}

#[cfg(test)]
#[test]
fn index_option_extraction_tracks_secondary_constraints() {
    let (_, options, _, _) = parse_details(
        "CREATE TABLE d.t(id INT PRIMARY KEY, value INT, note VARCHAR(10), UNIQUE KEY u(value) COMMENT 'unique', KEY n(note) USING BTREE COMMENT 'ordinary')",
        false,
    )
    .unwrap();
    assert_eq!(options.len(), 2);
    assert_eq!(options[0].comment, "unique");
    assert_eq!(options[0].algorithm, "");
    assert_eq!(options[1].comment, "ordinary");
    assert_eq!(options[1].algorithm, "BTREE");

    let (_, options, _, _) = parse_details(
        "CREATE INDEX i USING BTREE ON d.t(value) COMMENT 'created'",
        false,
    )
    .unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].comment, "created");
    assert_eq!(options[0].algorithm, "BTREE");
}

#[cfg(test)]
mod snapshot_source_tests {
    use super::*;

    fn prepared_sources(sql: &str) -> Vec<(String, String)> {
        let Command::Select(query, _) = compile(sql, &[], true).unwrap() else {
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
        let Command::Select(_, parameters) = compile(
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
        let (statement, _, _, _) = parse_details(query, false).unwrap();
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
            Command::Select(_, 1)
        ));
        assert!(matches!(
            compile(&text, &[Cell::Int(1)], false).unwrap(),
            Command::Select(_, 1)
        ));
        let invalid = text.replace(
            "SELECT id FROM t WHERE",
            "SELECT DISTINCT ON (id) id FROM t WHERE",
        );
        assert!(compile(&invalid, &[], true).is_err());
    }
}
