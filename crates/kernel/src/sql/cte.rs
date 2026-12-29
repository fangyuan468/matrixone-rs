use super::bind_params::{Bind, BoundParameters, group_parameter_output};
use super::classify::classify;
use super::command::{Command, bare_query, empty_select};
use super::parse::parse_details;
use super::relation::{normalize_dual_sources, select_lock_mode};
use crate::context::GroupBindings;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::HashMap;
use std::ops::ControlFlow;

#[derive(Clone)]
struct CteSource {
    query: Query,
    alias: TableAlias,
    #[cfg(test)]
    id: Option<CteId>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CteId {
    pub(crate) scope: usize,
    pub(crate) ordinal: usize,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct CteReference {
    pub(crate) factor: usize,
    pub(crate) id: CteId,
    pub(crate) select_position: Option<(u64, u64)>,
    pub(crate) source_index: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct CteDeclaration {
    #[cfg(test)]
    pub(crate) id: CteId,
    #[cfg(test)]
    pub(crate) query: Query,
    pub(crate) input: Query,
    pub(crate) alias: TableAlias,
    #[cfg(test)]
    pub(crate) references: Vec<CteReference>,
}

#[derive(Clone, Debug)]
pub(crate) struct ReadSelectCtes {
    #[cfg(test)]
    pub(crate) root: Query,
    #[cfg(test)]
    pub(crate) references: Vec<CteReference>,
    pub(crate) declarations: Vec<CteDeclaration>,
    pub(super) expanded: Option<Query>,
}

impl ReadSelectCtes {
    // An additional bound-input check must not evaluate session variables,
    // volatile functions or dependent subqueries while merely planning.
    pub(crate) fn inputs_safe_to_recheck(&self) -> bool {
        struct Safe;
        impl Visitor for Safe {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                match expr {
                    Expr::Identifier(id) if crate::bind::is_unquoted_variable(id) => {
                        ControlFlow::Break(())
                    }
                    Expr::CompoundIdentifier(ids)
                        if ids.first().is_some_and(crate::bind::is_unquoted_variable) =>
                    {
                        ControlFlow::Break(())
                    }
                    Expr::Function(function)
                        if !["sum", "min", "max", "count", "avg"]
                            .iter()
                            .any(|name| function.name.to_string().eq_ignore_ascii_case(name)) =>
                    {
                        ControlFlow::Break(())
                    }
                    Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                        ControlFlow::Break(())
                    }
                    _ => ControlFlow::Continue(()),
                }
            }
        }
        self.declarations
            .iter()
            .all(|declaration| declaration.input.visit(&mut Safe).is_continue())
    }
}

// Inline a non-recursive CTE as the existing derived-source boundary. CTE
// definitions are expanded in declaration order with only earlier names in
// scope. A freshly inlined definition is already self-contained, so its nested
// queries must not be expanded again in the outer statement's wider scope.
struct ExpandCtes<'a> {
    sources: &'a HashMap<String, CteSource>,
    query_depth: usize,
    inlined_depth: Option<usize>,
    inline_next_query: bool,
    #[cfg(test)]
    factor: usize,
    #[cfg(test)]
    references: Vec<CteReference>,
    #[cfg(test)]
    query_positions: Vec<(Option<(u64, u64)>, usize)>,
    #[cfg(test)]
    record_positions: bool,
}

impl ExpandCtes<'_> {
    fn new(sources: &HashMap<String, CteSource>) -> ExpandCtes<'_> {
        ExpandCtes {
            sources,
            query_depth: 0,
            inlined_depth: None,
            inline_next_query: false,
            #[cfg(test)]
            factor: 0,
            #[cfg(test)]
            references: Vec::new(),
            #[cfg(test)]
            query_positions: Vec::new(),
            #[cfg(test)]
            record_positions: sources.values().any(|source| source.id.is_some()),
        }
    }
}

impl VisitorMut for ExpandCtes<'_> {
    type Break = Error;

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
        #[cfg(test)]
        if self.record_positions {
            let position = match query.body.as_ref() {
                SetExpr::Select(select)
                    if select.from.iter().all(|table| {
                        !matches!(table.relation, TableFactor::NestedJoin { .. })
                            && table.joins.iter().all(|join| {
                                !matches!(join.relation, TableFactor::NestedJoin { .. })
                            })
                    }) =>
                {
                    let start = select.select_token.0.span.start;
                    (start.line != 0 && start.column != 0).then_some((start.line, start.column))
                }
                _ => None,
            };
            self.query_positions.push((position, 0));
        }
        #[cfg(not(test))]
        let _ = query;
        self.query_depth += 1;
        if self.inline_next_query {
            self.inlined_depth = Some(self.query_depth);
            self.inline_next_query = false;
        }
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
        if self.inlined_depth == Some(self.query_depth) {
            self.inlined_depth = None;
        }
        self.query_depth -= 1;
        #[cfg(test)]
        if self.record_positions {
            self.query_positions.pop();
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
        if self.inlined_depth.is_some() {
            return ControlFlow::Continue(());
        }
        #[cfg(test)]
        let factor_index = {
            let idx = self.factor;
            self.factor += 1;
            idx
        };
        #[cfg(test)]
        let (select_position, source_index) =
            if let Some((position, index)) = self.query_positions.last_mut() {
                let result = (*position, *index);
                *index += 1;
                result
            } else {
                (None, 0)
            };
        let TableFactor::Table {
            name,
            alias,
            args,
            with_hints,
            version,
            with_ordinality,
            partitions,
            json_path,
        } = factor
        else {
            return ControlFlow::Continue(());
        };
        let [name] = name.0.as_slice() else {
            return ControlFlow::Continue(());
        };
        let Some(source) = self
            .sources
            .get(&crate::schema::fold_name(&name.value))
            .cloned()
        else {
            return ControlFlow::Continue(());
        };
        if args.is_some()
            || !with_hints.is_empty()
            || version.is_some()
            || *with_ordinality
            || !partitions.is_empty()
            || json_path.is_some()
        {
            return ControlFlow::Break(Error::unsupported(
                "CTE relation options are not implemented",
            ));
        }
        #[cfg(test)]
        if let Some(id) = source.id {
            self.references.push(CteReference {
                factor: factor_index,
                id,
                select_position,
                source_index,
            });
        }
        let alias = match alias {
            Some(alias) => TableAlias {
                name: alias.name.clone(),
                columns: if alias.columns.is_empty() {
                    source.alias.columns.clone()
                } else {
                    alias.columns.clone()
                },
            },
            None => source.alias,
        };
        *factor = TableFactor::Derived {
            lateral: false,
            subquery: Box::new(source.query),
            alias: Some(alias),
        };
        self.inline_next_query = true;
        ControlFlow::Continue(())
    }
}

// MO detects a recursive member in the right SELECT of UNION ALL when
// binding the CTE. An unused declaration is checked before FOR UPDATE is set.
fn binds_direct_recursive_cte(body: &SetExpr, with: &With) -> bool {
    fn references(select: &Select, name: &str) -> usize {
        fn count(source: &TableFactor, name: &str) -> usize {
            match source {
                TableFactor::Table {
                    name: source,
                    args: None,
                    ..
                } if matches!(source.0.as_slice(), [source] if crate::schema::name_eq(&source.value, name)) => {
                    1
                }
                TableFactor::NestedJoin {
                    table_with_joins, ..
                } => count_join(table_with_joins, name),
                _ => 0,
            }
        }
        fn count_join(source: &TableWithJoins, name: &str) -> usize {
            count(&source.relation, name)
                + source
                    .joins
                    .iter()
                    .map(|join| count(&join.relation, name))
                    .sum::<usize>()
        }
        select
            .from
            .iter()
            .map(|source| count_join(source, name))
            .sum()
    }
    let SetExpr::Select(root) = body else {
        return false;
    };
    let [cte] = with.cte_tables.as_slice() else {
        return false;
    };
    let name = &cte.alias.name.value;
    if cte.query.with.is_some() || cte.query.order_by.is_some() || references(root, name) == 0 {
        return false;
    }
    let SetExpr::SetOperation {
        op: SetOperator::Union,
        set_quantifier: SetQuantifier::All,
        left,
        right,
    } = cte.query.body.as_ref()
    else {
        return false;
    };
    matches!(left.as_ref(), SetExpr::Select(anchor) if references(anchor, name) == 0)
        && matches!(right.as_ref(), SetExpr::Select(member)
            if matches!(member.from.as_slice(), [source]
                if matches!(source.relation, TableFactor::Table { args: None, .. })
                    && source.joins.iter().all(|join|
                        matches!(join.join_operator, JoinOperator::Inner(_) | JoinOperator::CrossJoin)
                            && matches!(join.relation, TableFactor::Table { args: None, .. })))
                && references(member, name) == 1)
}

// MatrixOne query_builder.go strips parenthesized selects before binding
// ORDER BY and LIMIT. Keep a UNION operand's clauses local to its branch.
pub(crate) fn flatten_select(query: &mut Query) -> Result<()> {
    while let SetExpr::Query(inner) = query.body.as_mut() {
        if query.with.is_some()
            || !query.locks.is_empty()
            || !query.limit_by.is_empty()
            || query.fetch.is_some()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
            || !inner.locks.is_empty()
        {
            return Err(Error::unsupported(
                "parenthesized query clause is not implemented",
            ));
        }
        if query.order_by.is_some() && inner.order_by.is_some() {
            return Err(Error::new(
                1149,
                "HY000",
                "SQL syntax error: multiple ORDER BY clauses not allowed",
            ));
        }
        if (query.limit.is_some() || query.offset.is_some())
            && (inner.limit.is_some() || inner.offset.is_some())
        {
            return Err(Error::new(
                1149,
                "HY000",
                "SQL syntax error: multiple LIMIT clauses not allowed",
            ));
        }
        let SetExpr::Query(mut next) = *std::mem::replace(
            &mut query.body,
            Box::new(SetExpr::Select(Box::new(empty_select()))),
        ) else {
            unreachable!()
        };
        next.order_by = next.order_by.or(query.order_by.take());
        next.limit = next.limit.or(query.limit.take());
        next.offset = next.offset.or(query.offset.take());
        *query = *next;
    }
    Ok(())
}

fn lower_set_operands(
    body: &mut SetExpr,
    mut checks: Option<&mut Vec<(Query, TableAlias)>>,
    validate: bool,
    depth: usize,
) -> Result<()> {
    if depth >= 8 {
        return Err(Error::resource("more than 8 nested set operations"));
    }
    let SetExpr::SetOperation { left, right, .. } = body else {
        return Ok(());
    };
    for operand in [left, right] {
        match operand.as_mut() {
            SetExpr::Query(branch) => {
                flatten_select(branch)?;
                if branch.with.is_some() {
                    if !matches!(branch.body.as_ref(), SetExpr::Select(_))
                        || branch.with.as_ref().is_some_and(|w| w.recursive)
                    {
                        return Err(Error::unsupported("unsupported UNION branch WITH scope"));
                    }
                    let mut statement = Statement::Query(branch.clone());
                    lower_nonrecursive_with(&mut statement, checks.as_deref_mut(), validate)?;
                    let Statement::Query(expanded) = statement else {
                        unreachable!()
                    };
                    *branch = expanded;
                } else if matches!(branch.body.as_ref(), SetExpr::SetOperation { .. }) {
                    lower_set_operands(
                        &mut branch.body,
                        checks.as_deref_mut(),
                        validate,
                        depth + 1,
                    )?;
                }
            }
            SetExpr::SetOperation { .. } => {
                lower_set_operands(operand, checks.as_deref_mut(), validate, depth + 1)?
            }
            _ => (),
        }
    }
    Ok(())
}

fn lower_nonrecursive_with(
    statement: &mut Statement,
    checks: Option<&mut Vec<(Query, TableAlias)>>,
    validate: bool,
) -> Result<()> {
    lower_nonrecursive_with_capture(statement, checks, validate, None)
}

pub(super) fn lower_nonrecursive_with_capture(
    statement: &mut Statement,
    mut checks: Option<&mut Vec<(Query, TableAlias)>>,
    validate: bool,
    mut captured: Option<&mut Option<ReadSelectCtes>>,
) -> Result<()> {
    // A view's query has the same declaration scope as a top-level SELECT.
    // Keep the CREATE VIEW wrapper for its own shape check and source text;
    // the stored executable query is the lowered, self-contained form.
    if let Statement::CreateView { query, .. } = statement {
        let mut inner = Statement::Query(query.clone());
        lower_nonrecursive_with(&mut inner, checks, validate)?;
        let Statement::Query(lowered) = inner else {
            return Err(Error::unsupported("view query is not implemented"));
        };
        *query = lowered;
        return Ok(());
    }
    let Statement::Query(query) = statement else {
        return Ok(());
    };
    flatten_select(query)?;
    if query.with.is_none() && matches!(query.body.as_ref(), SetExpr::SetOperation { .. }) {
        return lower_set_operands(&mut query.body, checks, validate, 0);
    }
    let write = matches!(query.body.as_ref(), SetExpr::Update(_));
    let delete = matches!(query.body.as_ref(), SetExpr::Update(Statement::Delete(_)));
    let verb = if delete { "DELETE" } else { "UPDATE" };
    let Some(with) = query.with.clone() else {
        return if write {
            Err(Error::unsupported(format!(
                "{verb} query wrapper is not implemented"
            )))
        } else {
            Ok(())
        };
    };
    if write
        && (query.order_by.is_some()
            || query.limit.is_some()
            || !query.limit_by.is_empty()
            || query.offset.is_some()
            || query.fetch.is_some()
            || !query.locks.is_empty()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some())
    {
        return Err(Error::unsupported(format!(
            "WITH {verb} clause is not implemented"
        )));
    }
    if with.recursive {
        if !write
            && matches!(select_lock_mode(query), Ok(Some(LockType::Update)))
            && binds_direct_recursive_cte(&query.body, &with)
        {
            return Err(Error::new(
                20105,
                "HY000",
                "not supported: SELECT ... FOR UPDATE on a recursive CTE",
            ));
        }
        return Err(Error::unsupported(if write {
            format!("recursive CTE {verb} is not implemented")
        } else {
            "recursive CTE is not implemented".into()
        }));
    }

    let capture = captured.is_some() && !write && matches!(query.body.as_ref(), SetExpr::Select(_));
    let mut original_root = capture.then(|| query.as_ref().clone());
    if let Some(root) = &mut original_root {
        root.with = None;
    }
    let mut declarations = Vec::new();
    let mut sources = HashMap::new();
    for (ordinal, cte) in with.cte_tables.iter().enumerate() {
        if cte.from.is_some() || cte.materialized.is_some() {
            return Err(Error::unsupported("CTE option is not implemented"));
        }
        let key = crate::schema::fold_name(&cte.alias.name.value);
        if sources.contains_key(&key) {
            return Err(bad(format!(
                "WITH query name \"{}\" specified more than once",
                cte.alias.name.value
            )));
        }
        let mut query = cte.query.as_ref().clone();
        let mut expand = ExpandCtes::new(&sources);
        if let ControlFlow::Break(error) = VisitMut::visit(&mut query, &mut expand) {
            return Err(error);
        }
        // Validate every declaration, including an unused one, before the WITH
        // wrapper is removed. Catalog binding still occurs when a source runs.
        if validate {
            match classify(Statement::Query(Box::new(query.clone())), 0, true)? {
                Command::Select(..) => (),
                _ => return Err(Error::unsupported("CTE query is not implemented")),
            }
        }
        if let Some(checks) = &mut checks {
            checks.push((query.clone(), cte.alias.clone()));
        }
        #[cfg(test)]
        let id = CteId { scope: 0, ordinal };
        #[cfg(not(test))]
        let _ = ordinal;
        if capture {
            declarations.push(CteDeclaration {
                #[cfg(test)]
                id,
                #[cfg(test)]
                query: cte.query.as_ref().clone(),
                input: query.clone(),
                alias: cte.alias.clone(),
                #[cfg(test)]
                references: expand.references,
            });
        }
        sources.insert(
            key,
            CteSource {
                query,
                alias: cte.alias.clone(),
                #[cfg(test)]
                id: capture.then_some(id),
            },
        );
    }

    if write {
        let SetExpr::Update(dml) = query.body.as_ref() else {
            unreachable!()
        };
        let mut dml = dml.clone();
        if let ControlFlow::Break(error) = VisitMut::visit(&mut dml, &mut ExpandCtes::new(&sources))
        {
            return Err(error);
        }
        *statement = dml;
    } else {
        query.with = None;
        let mut expand = ExpandCtes::new(&sources);
        if let ControlFlow::Break(error) = VisitMut::visit(query, &mut expand) {
            return Err(error);
        }
        if let (Some(output), Some(root)) = (captured.as_mut(), original_root) {
            #[cfg(not(test))]
            let _ = root;
            **output = Some(ReadSelectCtes {
                #[cfg(test)]
                root,
                #[cfg(test)]
                references: expand.references,
                declarations,
                expanded: Some(query.as_ref().clone()),
            });
        }
    }
    Ok(())
}

// Capture only the scope supported by the existing WITH lowering. References
// are collected by the very visitor that chooses and inlines their source.
pub(super) fn capture_read_ctes(root: &Query) -> Result<Option<ReadSelectCtes>> {
    let Some(with) = &root.with else {
        return Ok(None);
    };
    if with.recursive || !matches!(root.body.as_ref(), SetExpr::Select(_)) {
        return Ok(None);
    }
    struct NestedWith(usize, bool);
    impl Visitor for NestedWith {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if self.0 != 0 && query.with.is_some() {
                self.1 = true;
            }
            self.0 += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.0 -= 1;
            ControlFlow::Continue(())
        }
    }
    let mut nested = NestedWith(0, false);
    let _ = root.visit(&mut nested);
    if nested.1 {
        return Ok(None);
    }
    let mut statement = Statement::Query(Box::new(root.clone()));
    let mut captured = None;
    lower_nonrecursive_with_capture(&mut statement, None, true, Some(&mut captured))?;
    Ok(captured)
}

// Inlining can remove, duplicate or reorder placeholders. Until parameters are
// bound to declaration identities, reject only those transformations rather
// than execute a statement with the wrong values or parameter count.
pub(super) fn validate_cte_parameter_order(
    statement: &Statement,
    retain_checks: bool,
) -> Result<Option<Vec<Query>>> {
    let query = match statement {
        Statement::Query(query) | Statement::CreateView { query, .. } => query,
        _ => return Ok(None),
    };
    if query.with.is_none()
        && !matches!(
            query.body.as_ref(),
            SetExpr::Query(_) | SetExpr::SetOperation { .. }
        )
    {
        return Ok(None);
    }
    struct Mark(Vec<String>);
    impl VisitorMut for Mark {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            let value = match expr {
                Expr::Value(Value::Placeholder(value)) => Some(value),
                Expr::MatchAgainst {
                    match_value: Value::Placeholder(value),
                    ..
                } => Some(value),
                _ => None,
            };
            if let Some(value) = value {
                let marker = format!("__mors_cte_parameter_{}", self.0.len());
                *value = marker.clone();
                self.0.push(marker);
            }
            ControlFlow::Continue(())
        }
    }
    struct Read(Vec<String>);
    impl Visitor for Read {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Value(Value::Placeholder(value))
                | Expr::MatchAgainst {
                    match_value: Value::Placeholder(value),
                    ..
                } => self.0.push(value.clone()),
                _ => (),
            }
            ControlFlow::Continue(())
        }
    }
    let mut marked = statement.clone();
    let mut before = Mark(Vec::new());
    let _ = VisitMut::visit(&mut marked, &mut before);
    if before.0.is_empty() {
        return Ok(None);
    }
    let mut checks = Vec::new();
    lower_nonrecursive_with(&mut marked, retain_checks.then_some(&mut checks), false)?;
    let mut after = Read(Vec::new());
    let _ = marked.visit(&mut after);
    if before.0 != after.0 {
        return Err(Error::unsupported(
            "CTE parameter expansion changes parameter order or count",
        ));
    }
    Ok(retain_checks.then(|| checks.into_iter().map(|(query, _)| query).collect()))
}

// The parameter-order check already marked each original placeholder before
// lowering. Bind each checked input by those original positions, including
// earlier declarations inlined into a later declaration.
pub(super) fn bind_captured_ctes(
    mut ctes: ReadSelectCtes,
    mut original: Statement,
    params: &[Cell],
    marked_checks: Option<Vec<Query>>,
) -> Option<ReadSelectCtes> {
    let mut bind = Bind {
        parameter_output: BoundParameters::Values,
        params,
        count: 0,
        prepare: false,
        shape: false,
        cte_check: false,
    };
    // References index the original factors visited by ExpandCtes. Only the
    // expanded binding inputs may be normalized; doing so here erases factors
    // (including a CTE named DUAL) and invalidates those indices.
    if VisitMut::visit(&mut original, &mut bind).is_break() || bind.count != params.len() {
        return None;
    }
    let Statement::Query(mut root) = original else {
        return None;
    };
    let with = root.with.take()?;
    if with.cte_tables.len() != ctes.declarations.len() {
        return None;
    }
    #[cfg(test)]
    {
        ctes.root = *root;
        for (declaration, original) in ctes.declarations.iter_mut().zip(with.cte_tables) {
            declaration.query = *original.query;
        }
    }
    #[cfg(not(test))]
    let _ = (root, with);
    if let Some(checks) = marked_checks {
        if checks.len() != ctes.declarations.len() {
            return None;
        }
        struct Parameters<'a> {
            params: &'a [Cell],
            values: Vec<Cell>,
        }
        impl VisitorMut for Parameters<'_> {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
                let value = match expr {
                    Expr::Value(Value::Placeholder(value))
                    | Expr::MatchAgainst {
                        match_value: Value::Placeholder(value),
                        ..
                    } => value,
                    _ => return ControlFlow::Continue(()),
                };
                let Some(index) = value
                    .strip_prefix("__mors_cte_parameter_")
                    .and_then(|n| n.parse::<usize>().ok())
                else {
                    return ControlFlow::Break(());
                };
                let Some(cell) = self.params.get(index) else {
                    return ControlFlow::Break(());
                };
                self.values.push(cell.clone());
                *value = "?".into();
                ControlFlow::Continue(())
            }
        }
        for (declaration, mut input) in ctes.declarations.iter_mut().zip(checks) {
            let mut selected = Parameters {
                params,
                values: Vec::new(),
            };
            if VisitMut::visit(&mut input, &mut selected).is_break() {
                return None;
            }
            let mut bind = Bind {
                parameter_output: BoundParameters::Values,
                params: &selected.values,
                count: 0,
                prepare: false,
                shape: false,
                cte_check: false,
            };
            if VisitMut::visit(&mut input, &mut bind).is_break()
                || bind.count != selected.values.len()
            {
                return None;
            }
            declaration.input = input;
        }
    }
    for declaration in &mut ctes.declarations {
        let mut input = Statement::Query(Box::new(declaration.input.clone()));
        if normalize_dual_sources(&mut input).is_err() {
            return None;
        }
        let Statement::Query(input) = input else {
            return None;
        };
        declaration.input = *input;
    }
    Some(ctes)
}

// MatrixOne preprocessCte binds every declaration in declaration order, even
// when no outer relation references it (query_builder.go, Apache-2.0). Keep
// these checks separate from the inlined executable tree so their binding runs
// against the same catalog view and security context as the enclosing query.
pub(crate) fn cte_check_input(query: Query, alias: TableAlias) -> Query {
    let mut select = empty_select();
    select
        .projection
        .push(SelectItem::Wildcard(Default::default()));
    select.from.push(TableWithJoins {
        relation: TableFactor::Derived {
            lateral: false,
            subquery: Box::new(query),
            alias: Some(alias),
        },
        joins: Vec::new(),
    });
    bare_query(SetExpr::Select(Box::new(select)))
}

pub(crate) fn cte_check_queries(
    sql: &str,
    mut group_bindings: Option<&mut GroupBindings>,
) -> Result<Vec<Query>> {
    let mut statement = parse_details(sql, false)?.statement;
    let mut checks = Vec::new();
    lower_nonrecursive_with(&mut statement, Some(&mut checks), true)?;
    checks
        .into_iter()
        .map(|(query, alias)| {
            let mut statement = Statement::Query(Box::new(cte_check_input(query, alias)));
            let mut shape = statement.clone();
            let mut shape_bind = Bind {
                parameter_output: BoundParameters::Values,
                params: &[],
                count: 0,
                prepare: true,
                shape: true,
                cte_check: true,
            };
            if let ControlFlow::Break(error) = VisitMut::visit(&mut shape, &mut shape_bind) {
                return Err(error);
            }
            classify(shape, shape_bind.count, true)?;
            normalize_dual_sources(&mut statement)?;
            crate::labels::preserve_parameter_headings(&mut statement);
            let parameter_output = group_parameter_output(
                &mut statement,
                group_bindings.as_deref_mut(),
                &shape_bind,
                true,
            )?;
            let mut bind = Bind {
                parameter_output,
                params: &[],
                count: 0,
                prepare: true,
                shape: false,
                cte_check: true,
            };
            if let ControlFlow::Break(error) = VisitMut::visit(&mut statement, &mut bind) {
                return Err(error);
            }
            match classify(statement, bind.count, false)? {
                Command::Select(query, _, _) => Ok(query),
                _ => Err(Error::unsupported("CTE declaration is not a SELECT")),
            }
        })
        .collect()
}
