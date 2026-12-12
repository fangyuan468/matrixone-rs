use super::*;
use crate::types::{Field, Kind};

#[test]
fn deferred_numeric_errors_exclude_cancellation_and_fatal_errors() {
    for (code, message) in [
        (1264, "out of range"),
        (1690, "unsigned arithmetic"),
        (20301, "decimal beyond the range"),
        (20301, "decimal overflow"),
    ] {
        assert!(deferred_numeric_error(&Error::new(code, "HY000", message)));
    }
    for (code, message) in [(1317, "cancelled"), (1037, "budget"), (20301, "other")] {
        assert!(!deferred_numeric_error(&Error::new(code, "HY000", message)));
    }
    let mut fatal = Error::new(1690, "HY000", "overflow");
    fatal.fatal = true;
    assert!(!deferred_numeric_error(&fatal));
}

fn schema(names: &[&str]) -> Schema {
    Schema {
        fields: names
            .iter()
            .map(|name| Field {
                origin_name: None,
                name: (*name).into(),
                kind: Kind::Int,
                nullable: true,
                float_display: None,
                auto_increment: false,
                sequence_slot: None,
                default: None,
                on_update: None,
                comment: String::new(),
            })
            .collect(),
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}

fn columns(schema: &Schema, alias: &str) -> Vec<OuterColumn> {
    schema
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| OuterColumn {
            origin: None,
            qualifier: Some(alias.into()),
            name: field.name.clone(),
            storage_name: field.name.clone(),
            index,
            correlation_filter: None,
            join_correlation_filter: None,
        })
        .collect()
}

fn predicate(text: &str) -> Expr {
    let statement = crate::sql::parse(&format!("SELECT * FROM x WHERE {text}")).unwrap();
    let sqlparser::ast::Statement::Query(query) = statement else {
        panic!("expected query")
    };
    let SetExpr::Select(select) = *query.body else {
        panic!("expected select")
    };
    select.selection.unwrap()
}

#[test]
fn direct_parent_with_ancestor_and_local_filter() {
    let local = schema(&["k", "v"]);
    let local_columns = columns(&local, "i");
    let outer = schema(&["k"]);
    let outer_columns = columns(&outer, "p");
    let ancestor = schema(&["v"]);
    let ancestor_columns = columns(&ancestor, "a");
    let outer_flag = Counter::new(false);
    let ancestor_flag = Counter::new(false);
    let ancestor_scope = OuterScope {
        schema: Some(&ancestor),
        columns: &ancestor_columns,
        row: None,
        parent: None,
        correlated: &ancestor_flag,
    };
    let parent = OuterScope {
        schema: Some(&outer),
        columns: &outer_columns,
        row: None,
        parent: Some(&ancestor_scope),
        correlated: &outer_flag,
    };
    let result = bound_correlation(
        &predicate("i.k = p.k AND i.v > 0"),
        &local,
        &local_columns,
        &parent,
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.keys.len(), 1);
    assert_eq!(
        (result.keys[0].inner_slot, result.keys[0].outer_slot),
        (0, 0)
    );
    assert!(result.local_filter.is_some());
    assert!(result.residual.is_none());
    let parse_query = |sql| {
        let sqlparser::ast::Statement::Query(query) = crate::sql::parse(sql).unwrap() else {
            panic!("expected query")
        };
        query
    };
    let closed = parse_query("SELECT SUM(i.v) FROM local_table i WHERE i.k = p.k AND i.v > 0");
    assert!(
        correlation_build_is_closed(&closed, &result, &local, &local_columns, &parent).unwrap()
    );
    let outer_projection = parse_query("SELECT p.k FROM local_table i WHERE i.k = p.k AND i.v > 0");
    assert!(
        !correlation_build_is_closed(&outer_projection, &result, &local, &local_columns, &parent)
            .unwrap()
    );
    let ancestor_projection =
        parse_query("SELECT a.v FROM local_table i WHERE i.k = p.k AND i.v > 0");
    assert!(
        !correlation_build_is_closed(
            &ancestor_projection,
            &result,
            &local,
            &local_columns,
            &parent
        )
        .unwrap()
    );
    let nested_query =
        parse_query("SELECT (SELECT 1) FROM local_table i WHERE i.k = p.k AND i.v > 0");
    assert!(
        !correlation_build_is_closed(&nested_query, &result, &local, &local_columns, &parent)
            .unwrap()
    );
    let residual = bound_correlation(
        &predicate("i.k = p.k AND i.v <> p.k"),
        &local,
        &local_columns,
        &parent,
    )
    .unwrap()
    .unwrap();
    assert!(residual.residual.is_some());
    assert!(
        bound_correlation(
            &predicate("i.k = p.k AND i.v = a.v"),
            &local,
            &local_columns,
            &parent
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn local_alias_shadows_parent_and_ambiguous_local_is_rejected() {
    let local = schema(&["k"]);
    let local_columns = columns(&local, "x");
    let outer = schema(&["k"]);
    let outer_columns = columns(&outer, "x");
    let flag = Counter::new(false);
    let parent = OuterScope {
        schema: Some(&outer),
        columns: &outer_columns,
        row: None,
        parent: None,
        correlated: &flag,
    };
    assert!(
        bound_correlation(&predicate("x.k = x.k"), &local, &local_columns, &parent)
            .unwrap()
            .is_none()
    );
    let ambiguous = schema(&["k", "k"]);
    let ambiguous_columns = columns(&ambiguous, "i");
    assert!(
        bound_correlation(
            &predicate("k = x.k"),
            &ambiguous,
            &ambiguous_columns,
            &parent
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn multi_source_closure_requires_local_inner_join_and_no_remaining_correlation() {
    let local = schema(&["k", "v", "a", "b"]);
    let local_columns: Vec<_> = ["i", "j", "m", "n"]
        .iter()
        .enumerate()
        .map(|(index, alias)| OuterColumn {
            origin: None,
            qualifier: Some((*alias).into()),
            name: local.fields[index].name.clone(),
            storage_name: local.fields[index].name.clone(),
            index,
            correlation_filter: None,
            join_correlation_filter: None,
        })
        .collect();
    let outer = schema(&["k"]);
    let outer_columns = columns(&outer, "p");
    let flag = Counter::new(false);
    let parent = OuterScope {
        schema: Some(&outer),
        columns: &outer_columns,
        row: None,
        parent: None,
        correlated: &flag,
    };
    let parse = |sql| {
        let sqlparser::ast::Statement::Query(query) = crate::sql::parse(sql).unwrap() else {
            panic!("expected query")
        };
        query
    };
    let correlation = bound_correlation(&predicate("i.k = p.k"), &local, &local_columns, &parent)
        .unwrap()
        .unwrap();
    for sql in [
        "SELECT MIN(j.v) FROM one i, two j, three m, four n WHERE i.k = p.k",
        "SELECT MIN(j.v) FROM one i JOIN two j ON i.k = j.v JOIN three m ON m.a = j.v JOIN four n ON n.b = m.a WHERE i.k = p.k",
    ] {
        assert!(
            correlation_build_is_closed(&parse(sql), &correlation, &local, &local_columns, &parent)
                .unwrap(),
            "{sql}"
        );
    }
    for sql in [
        "SELECT MIN(j.v) FROM one i LEFT JOIN two j ON i.k = j.v WHERE i.k = p.k",
        "SELECT MIN(j.v) FROM one i JOIN two j ON j.v = p.k WHERE i.k = p.k",
        "SELECT MIN(j.v) OVER () FROM one i, two j WHERE i.k = p.k",
        "SELECT MIN(j.v) FROM one i, (SELECT 1) j WHERE i.k = p.k",
        "SELECT MIN(j.v) FROM one i, two j WHERE i.k = p.k GROUP BY j.v",
        "SELECT MIN(j.v) FROM one i, two j WHERE i.k = p.k LIMIT 1",
    ] {
        assert!(
            !correlation_build_is_closed(
                &parse(sql),
                &correlation,
                &local,
                &local_columns,
                &parent
            )
            .unwrap(),
            "{sql}"
        );
    }
    let residual = bound_correlation(
        &predicate("i.k = p.k AND j.v > p.k"),
        &local,
        &local_columns,
        &parent,
    )
    .unwrap()
    .unwrap();
    let query = parse("SELECT MIN(j.v) FROM one i, two j WHERE i.k = p.k AND j.v > p.k");
    assert!(
        !correlation_build_is_closed(&query, &residual, &local, &local_columns, &parent).unwrap()
    );
}
