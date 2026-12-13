//! Persisted view definitions and view-only SELECT grants.
use crate::context::EvalContext;
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::schema::{column_ident, ident, table_name};
use crate::sql::relation;
use crate::storage::{CATALOG, FORMAT, View, tenant_key};
use crate::types::*;
use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    Expr, Ident, Query, SelectItem, SetExpr, Visit, Visitor, WildcardAdditionalOptions,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::ControlFlow,
    sync::atomic::AtomicBool,
};

const DEFINITIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("view_definitions_v1");
pub(crate) const BOUND_FORMAT_VERSION: u64 = 82;
pub(crate) const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("view_select_grants_v1");

pub(crate) struct Creator {
    pub role: Option<u64>,
    pub user: Option<u64>,
    pub definer: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Definition {
    pub sql: String,
    pub database: String,
    // The role ID outlives its user, and is never reassigned to a new role.
    pub role: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub invoker: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definer: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bound: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(DEFINITIONS).map_err(storage)?;
    tx.open_table(GRANTS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format.insert("version", version.max(34)).map_err(storage)?;
    Ok(())
}

pub(crate) fn require_invoker_format(tx: &WriteTransaction) -> Result<()> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format.insert("version", version.max(35)).map_err(storage)?;
    Ok(())
}

pub(crate) fn require_metadata_format(tx: &WriteTransaction) -> Result<()> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format.insert("version", version.max(67)).map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_version(tx: &WriteTransaction, version: u64) -> Result<()> {
    let tables = tx
        .list_tables()
        .map_err(storage)?
        .map(|t| t.name().to_owned())
        .collect::<Vec<_>>();
    if [DEFINITIONS.name(), GRANTS.name()]
        .into_iter()
        .any(|name| tables.iter().any(|t| t == name) != (version >= 34))
    {
        return Err(storage("missing or unexpected view object metadata"));
    }
    if version >= 34 {
        for entry in tx
            .open_table(DEFINITIONS)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
        {
            let (_, value) = entry.map_err(storage)?;
            let definition: Definition = serde_json::from_slice(value.value()).map_err(storage)?;
            if definition.bound && version < BOUND_FORMAT_VERSION {
                return Err(storage("bound view requires storage format v82"));
            }
            if version < 67
                && (definition.source.is_some()
                    || definition.creator.is_some()
                    || definition.definer.is_some())
            {
                return Err(storage(
                    "view creation metadata requires storage format v67",
                ));
            }
        }
    }
    Ok(())
}

/// Bind a durable SELECT using the same projection owner as execution.
pub(crate) fn bound_schema(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Schema> {
    let durable = view.without_temporary();
    let (_, mut schema) = if crate::sql::has_derived_source(query) {
        context
            .subqueries
            .ok_or_else(|| Error::unsupported("view binding context required"))?
            .select_view_derived(query, context, true, true, None)?
    } else if crate::sql::is_multi(query) {
        crate::join::select(
            query,
            &durable,
            context,
            cancel,
            true,
            0,
            None,
            &|_| Ok(None),
            None,
        )?
    } else {
        crate::query::select(query, &durable, context, cancel, true, |_| Ok(None))?
    };
    if schema.fields.is_empty() || schema.fields.len() > 64 {
        return Err(Error::unsupported("view requires 1..64 columns"));
    }
    let mut names = HashSet::new();
    for field in &mut schema.fields {
        // SELECT headings can contain punctuation and whitespace. Apply the
        // same length, NUL and case-folding rules as quoted column names.
        let name = column_ident(&Ident::with_quote('`', &field.name))?;
        field.origin_name = (name != field.name).then(|| field.name.clone());
        field.name = name;
        if !names.insert(field.name.clone()) {
            return Err(Error::new(1060, "42S21", "duplicate column"));
        }
        field.default = None;
        field.on_update = None;
        field.auto_increment = false;
        field.sequence_slot = None;
        field.comment.clear();
    }
    schema.view = true;
    Ok(schema)
}

/// Validate the complete single-source chain before a definition is committed.
pub(crate) fn validate_dependencies(
    query: &Query,
    view: &View<'_>,
    database: &str,
    target: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let durable = view.without_temporary();
    if crate::sql::has_derived(query) {
        fn walk(
            query: &Query,
            view: &View<'_>,
            database: &str,
            target: &str,
            stack: &mut HashSet<String>,
            cancel: &AtomicBool,
        ) -> Result<()> {
            check_cancel(cancel)?;
            for source in derived_sources(query)? {
                let name = table_name(relation(&source)?, database)?;
                if name == target || stack.contains(&name) || stack.len() >= 32 {
                    return Err(Error::unsupported("cyclic or excessively nested view"));
                }
                view.schema(&name)?;
                if let Some(definition) = definition(view, &name)? {
                    stack.insert(name.clone());
                    let crate::sql::Command::Select(inner, 0) =
                        crate::sql::compile_stored(&definition.sql, false)
                            .map_err(|_| storage("invalid stored view query"))?
                    else {
                        return Err(storage("invalid stored view query"));
                    };
                    walk(&inner, view, &definition.database, target, stack, cancel)?;
                    stack.remove(&name);
                }
            }
            Ok(())
        }
        return walk(
            query,
            &durable,
            database,
            target,
            &mut HashSet::new(),
            cancel,
        );
    }
    let mut current = query.clone();
    let mut database = database.to_owned();
    let mut seen = HashSet::new();
    loop {
        check_cancel(cancel)?;
        let subqueries = predicate_subqueries(&current)?;
        for inner in &subqueries {
            for source in crate::sql::sources(inner)? {
                let name = table_name(relation(&source)?, &database)?;
                if name == target
                    || durable.virtual_system_table(&name)?.is_some()
                    || durable.schema(&name)?.view
                {
                    return Err(Error::unsupported(
                        "subquery views require ordinary base tables",
                    ));
                }
            }
        }
        let SetExpr::Select(select) = current.body.as_ref() else {
            return Err(Error::unsupported("view query is not implemented"));
        };
        if crate::sql::is_multi(&current) {
            if select.projection.iter().any(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
                )
            }) {
                return Err(Error::unsupported(
                    "wildcard multi-source views are not implemented",
                ));
            }
            for source in crate::sql::sources(&current)? {
                let name = table_name(relation(&source)?, &database)?;
                if name == target || seen.contains(&name) {
                    return Err(Error::unsupported("cyclic view dependency"));
                }
                if durable.schema(&name)?.view
                    || (!subqueries.is_empty() && durable.virtual_system_table(&name)?.is_some())
                {
                    return Err(Error::unsupported(
                        "multi-source views over views are not implemented",
                    ));
                }
            }
            return Ok(());
        }
        let Some(from) = select.from.first() else {
            return Ok(());
        };
        let name = table_name(relation(from)?, &database)?;
        if name == target || !seen.insert(name.clone()) || seen.len() > 32 {
            return Err(Error::unsupported("cyclic or excessively nested view"));
        }
        let source_schema = durable.schema(&name)?;
        if !subqueries.is_empty()
            && (source_schema.view || durable.virtual_system_table(&name)?.is_some())
        {
            return Err(Error::unsupported(
                "subquery views require ordinary base tables",
            ));
        }
        let Some(definition) = definition(&durable, &name)? else {
            return Ok(());
        };
        let crate::sql::Command::Select(inner, 0) =
            crate::sql::compile_stored(&definition.sql, false)
                .map_err(|_| storage("invalid stored view query"))?
        else {
            return Err(storage("invalid stored view query"));
        };
        current = inner;
        database = definition.database;
    }
}

/// Enumerate the actual leaf relations of each query scope after parsing.
pub(crate) fn derived_sources(query: &Query) -> Result<Vec<sqlparser::ast::TableWithJoins>> {
    struct Sources(Vec<sqlparser::ast::TableWithJoins>);
    impl Visitor for Sources {
        type Break = Error;
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Error> {
            if query.with.is_some() {
                return ControlFlow::Break(Error::unsupported(
                    "view query scope is not implemented",
                ));
            }
            fn collect(
                body: &SetExpr,
                output: &mut Vec<sqlparser::ast::TableWithJoins>,
            ) -> Result<()> {
                match body {
                    SetExpr::Select(_) => {
                        let one = crate::sql::bare_query(body.clone());
                        for source in crate::sql::sources(&one)? {
                            if crate::sql::derived_source(&source)?.is_none() {
                                output.push(source);
                                if output.len() > 256 {
                                    return Err(Error::resource("view dependency budget exceeded"));
                                }
                            }
                        }
                    }
                    SetExpr::SetOperation { left, right, .. } => {
                        collect(left, output)?;
                        collect(right, output)?;
                    }
                    // The visitor enters parenthesized query bodies separately.
                    SetExpr::Query(_) => (),
                    _ => return Err(Error::unsupported("view query scope is not implemented")),
                }
                Ok(())
            }
            match collect(query.body.as_ref(), &mut self.0) {
                Ok(()) => ControlFlow::Continue(()),
                Err(error) => ControlFlow::Break(error),
            }
        }
    }
    let mut sources = Sources(Vec::new());
    if let ControlFlow::Break(error) = query.visit(&mut sources) {
        return Err(error);
    }
    Ok(sources.0)
}

/// Collect supported predicate subqueries over durable base tables.
pub(crate) fn predicate_subqueries(query: &Query) -> Result<Vec<Query>> {
    if !crate::query::has_subquery(query) {
        return Ok(Vec::new());
    }
    let mut other = query.clone();
    let SetExpr::Select(select) = other.body.as_mut() else {
        return Err(Error::unsupported("subquery view shape is not implemented"));
    };
    if other.with.is_some() || select.from.is_empty() {
        return Err(Error::unsupported("subquery view shape is not implemented"));
    }
    let selection = select.selection.take();
    let having = select.having.take();
    if crate::query::has_subquery(&other) {
        return Err(Error::unsupported(
            "subqueries in view WHERE or HAVING only",
        ));
    }
    struct Subqueries(Vec<Query>);
    impl Visitor for Subqueries {
        type Break = Error;
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
            match expr {
                Expr::Subquery(query)
                | Expr::Exists {
                    subquery: query, ..
                }
                | Expr::InSubquery {
                    subquery: query, ..
                } => {
                    let SetExpr::Select(_) = query.body.as_ref() else {
                        return ControlFlow::Break(Error::unsupported(
                            "subquery view shape is not implemented",
                        ));
                    };
                    if query.with.is_some() || crate::sql::sources(query).is_err() {
                        return ControlFlow::Break(Error::unsupported(
                            "subquery views require ordinary base tables",
                        ));
                    }
                    self.0.push((**query).clone());
                }
                Expr::AnyOp { .. } | Expr::AllOp { .. } => {
                    return ControlFlow::Break(Error::unsupported(
                        "quantified subquery views are not implemented",
                    ));
                }
                _ => (),
            }
            ControlFlow::Continue(())
        }
    }
    let mut visitor = Subqueries(Vec::new());
    for predicate in [selection, having].into_iter().flatten() {
        if let ControlFlow::Break(error) = predicate.visit(&mut visitor) {
            return Err(error);
        }
    }
    Ok(visitor.0)
}

pub(crate) fn require_bound_format(tx: &WriteTransaction) -> Result<()> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format
        .insert("version", version.max(BOUND_FORMAT_VERSION))
        .map_err(storage)?;
    Ok(())
}

fn version(view: &View<'_>) -> Result<u64> {
    fn get(table: &impl ReadableTable<&'static str, u64>) -> Result<u64> {
        Ok(table
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value()))
    }
    match view {
        View::Read(tx, _, _) => get(&tx.open_table(FORMAT).map_err(storage)?),
        View::Write(tx, _, _) => get(&tx.open_table(FORMAT).map_err(storage)?),
    }
}

pub(crate) fn definition(view: &View<'_>, name: &str) -> Result<Option<Definition>> {
    if view.is_snapshot_relation(name) || view.temporary(name)?.is_some() {
        return Ok(None);
    }
    if version(view)? < 34 {
        return Ok(None);
    }
    fn read(
        table: &impl ReadableTable<&'static str, &'static [u8]>,
        key: &str,
    ) -> Result<Option<Definition>> {
        table
            .get(key)
            .map_err(storage)?
            .map(|value| serde_json::from_slice(value.value()).map_err(storage))
            .transpose()
    }
    let key = view.read_key(name)?;
    let found = match view {
        View::Read(tx, _, _) => read(&tx.open_table(DEFINITIONS).map_err(storage)?, &key)?,
        View::Write(tx, _, _) => read(&tx.open_table(DEFINITIONS).map_err(storage)?, &key)?,
    };
    if found.is_some() && !view.schema(name)?.view {
        return Err(storage("view definition does not match catalog"));
    }
    Ok(found)
}

pub(crate) fn insert(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    definition: &Definition,
) -> Result<()> {
    let value = serde_json::to_vec(definition).map_err(storage)?;
    tx.open_table(DEFINITIONS)
        .map_err(storage)?
        .insert(tenant_key(tenant, name).as_str(), value.as_slice())
        .map_err(storage)?;
    Ok(())
}

pub(crate) enum ColumnChange<'a> {
    Add(&'a Field),
    Modify { from: usize, field: &'a Field },
    Drop,
    Rename(&'a str),
}

/// Stage dependent wildcard schemas for an ordered source-column reshape.
pub(crate) fn altered_column_schemas(
    view: &View<'_>,
    tenant: u64,
    source: &str,
    changes: &[(usize, ColumnChange<'_>)],
    final_source: &Schema,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Vec<u8>)>> {
    if version(view)? < 34 {
        return Ok(Vec::new());
    }
    let View::Write(tx, _, _) = view else {
        return Err(storage("ALTER TABLE requires a write transaction"));
    };
    let definitions = tx.open_table(DEFINITIONS).map_err(storage)?;
    let start = if tenant == 0 {
        "\x02".to_owned()
    } else {
        tenant_key(tenant, "")
    };
    let end = if tenant == 0 {
        "\x7f".to_owned()
    } else {
        format!("\x01{tenant:016x}0")
    };
    let prefix = tenant_key(tenant, "");
    let mut dependencies: HashMap<String, Vec<(String, usize, usize)>> = HashMap::new();
    let mut bytes = 0usize;
    let mut count = 0usize;
    for entry in definitions
        .range(start.as_str()..end.as_str())
        .map_err(storage)?
    {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        count += 1;
        bytes = bytes
            .saturating_add(key.value().len())
            .saturating_add(value.value().len());
        if count > 100_000 || bytes > MAX_SCAN {
            return Err(Error::resource(
                "view dependency scan exceeds local-alpha budget",
            ));
        }
        let name = key
            .value()
            .strip_prefix(&prefix)
            .ok_or_else(|| storage("invalid view tenant"))?;
        let definition: Definition = serde_json::from_slice(value.value()).map_err(storage)?;
        let command = crate::sql::compile_stored(&definition.sql, false)
            .map_err(|_| storage("invalid stored view query"))?;
        let crate::sql::Command::Select(query, 0) = command else {
            return Err(storage("invalid stored view query"));
        };
        if crate::sql::is_multi(&query) {
            if !definition.bound {
                return Err(storage("invalid multi-source stored view query"));
            }
            continue;
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Err(storage("invalid stored view query"));
        };
        let Some(offset) = select
            .projection
            .iter()
            .position(|item| matches!(item, SelectItem::Wildcard(_)))
        else {
            continue;
        };
        let from = select
            .from
            .first()
            .ok_or_else(|| storage("invalid wildcard view"))?;
        let source = table_name(
            relation(from).map_err(|_| storage("invalid stored view relation"))?,
            &definition.database,
        )
        .map_err(|_| storage("invalid stored view source"))?;
        dependencies.entry(source).or_default().push((
            name.to_owned(),
            offset,
            select.projection.len() - 1,
        ));
    }
    drop(definitions);
    let mut queue = VecDeque::from([(source.to_owned(), 0usize)]);
    let mut final_schemas = HashMap::from([(source.to_owned(), final_source.clone())]);
    let mut visited = HashSet::from([source.to_owned()]);
    let mut result = Vec::new();
    while let Some((source, source_offset)) = queue.pop_front() {
        let Some(targets) = dependencies.get(&source) else {
            continue;
        };
        let original = view.schema(&source)?;
        let final_source = final_schemas
            .get(&source)
            .ok_or_else(|| storage("missing altered view schema"))?
            .clone();
        for (name, wildcard_offset, other_columns) in targets {
            check_cancel(cancel)?;
            if !visited.insert(name.clone()) {
                return Err(Error::unsupported(
                    "cyclic view dependency is not implemented",
                ));
            }
            let mut schema = view.schema(name)?;
            if !schema.view
                || schema.fields.len() != original.fields.len() + other_columns
                || *wildcard_offset + original.fields.len() > schema.fields.len()
                || schema.fields[*wildcard_offset..*wildcard_offset + original.fields.len()]
                    .iter()
                    .zip(&original.fields)
                    .any(|(a, b)| a.name != b.name || a.kind != b.kind || a.nullable != b.nullable)
            {
                return Err(Error::unsupported(
                    "view definition no longer matches its source columns",
                ));
            }
            let target_offset = source_offset + wildcard_offset;
            for (position, change) in changes {
                let index = target_offset + position;
                match change {
                    ColumnChange::Add(field) => {
                        if schema.fields.len() >= 64
                            || schema.fields.iter().any(|old| old.name == field.name)
                        {
                            return Err(Error::unsupported(
                                "added column conflicts with a dependent view",
                            ));
                        }
                        let mut view_field = (*field).clone();
                        view_field.auto_increment = false;
                        view_field.sequence_slot = None;
                        view_field.default = None;
                        view_field.comment.clear();
                        schema.fields.insert(index, view_field);
                    }
                    ColumnChange::Modify { from, field } => {
                        let mut view_field = (*field).clone();
                        view_field.auto_increment = false;
                        view_field.sequence_slot = None;
                        view_field.default = None;
                        view_field.on_update = None;
                        view_field.comment.clear();
                        schema.fields.remove(target_offset + from);
                        schema.fields.insert(index, view_field);
                    }
                    ColumnChange::Drop => {
                        schema.fields.remove(index);
                    }
                    ColumnChange::Rename(new_name) => {
                        if schema
                            .fields
                            .iter()
                            .enumerate()
                            .any(|(i, old)| i != index && old.name == *new_name)
                        {
                            return Err(Error::unsupported(
                                "renamed column conflicts with a dependent view",
                            ));
                        }
                        schema.fields[index].name = (*new_name).to_owned();
                        schema.fields[index].origin_name = None;
                    }
                }
            }
            if schema.fields.len() != final_source.fields.len() + other_columns
                || *wildcard_offset + final_source.fields.len() > schema.fields.len()
            {
                return Err(Error::unsupported(
                    "view definition no longer matches its source columns",
                ));
            }
            for (field, source_field) in schema.fields
                [*wildcard_offset..*wildcard_offset + final_source.fields.len()]
                .iter_mut()
                .zip(&final_source.fields)
            {
                if field.name != source_field.name || field.kind != source_field.kind {
                    return Err(Error::unsupported(
                        "view definition no longer matches its source columns",
                    ));
                }
                field.nullable = source_field.nullable;
            }
            let value = serde_json::to_vec(&schema).map_err(storage)?;
            bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
            if bytes > MAX_SCAN {
                return Err(Error::resource(
                    "view dependency update exceeds local-alpha budget",
                ));
            }
            result.push((view.key(name), value));
            final_schemas.insert(name.clone(), schema);
            queue.push_back((name.clone(), target_offset));
        }
    }
    Ok(result)
}

pub(crate) fn ensure_legacy_readable(query: &Query) -> Result<()> {
    struct NewArithmetic;
    impl Visitor for NewArithmetic {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(
                expr,
                Expr::BinaryOp {
                    op: sqlparser::ast::BinaryOperator::MyIntegerDivide
                        | sqlparser::ast::BinaryOperator::Modulo,
                    ..
                }
            ) || matches!(expr, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("mod"))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    if query.visit(&mut NewArithmetic).is_break() {
        return Err(Error::unsupported(
            "stored views using DIV or MOD are not implemented",
        ));
    }
    if !matches!(crate::sql::parse_legacy(&query.to_string()),
        Ok(sqlparser::ast::Statement::Query(parsed)) if parsed.as_ref() == query)
    {
        return Err(Error::unsupported(
            "view definition cannot be read by older versions",
        ));
    }
    Ok(())
}

pub(crate) fn schema(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Schema> {
    schema_inner(query, view, context, cancel, false).map(|(schema, _)| schema)
}

pub(crate) fn schema_for_create(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<(Schema, bool)> {
    schema_inner(query, view, context, cancel, true)
}

fn schema_inner(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    allow_bound: bool,
) -> Result<(Schema, bool)> {
    struct Between;
    impl Visitor for Between {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(
                expr,
                Expr::Between { .. } | Expr::Like { .. } | Expr::ILike { .. }
            ) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    // An older reader cannot execute BETWEEN in a persisted SQL definition.
    if query.visit(&mut Between).is_break() {
        return Err(Error::unsupported(
            "stored views using BETWEEN or LIKE are not implemented",
        ));
    }
    if crate::sql::is_multi(query) {
        return Err(Error::unsupported("multi-source views are not implemented"));
    }
    if crate::numeric_cast::in_query(query) {
        return Err(Error::unsupported(
            "stored views using numeric CAST are not implemented",
        ));
    }
    if crate::string_functions::in_query(query) {
        return Err(Error::unsupported(
            "stored views using string functions are not implemented",
        ));
    }
    if crate::temporal_components::in_query(query) {
        return Err(Error::unsupported(
            "stored views using temporal component functions are not implemented",
        ));
    }
    let conditional = crate::conditional::in_query(query);
    if conditional && !allow_bound {
        return Err(Error::unsupported(
            "stored views using conditional expressions are not implemented",
        ));
    }
    if matches!(query.body.as_ref(), SetExpr::Select(select) if select.distinct.is_some()) {
        return Err(Error::unsupported(
            "stored views using SELECT DISTINCT are not implemented",
        ));
    }
    // Older readers must still understand every persisted view definition.
    struct NewExpressions(bool);
    impl Visitor for NewExpressions {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            let new_function = matches!(expr, Expr::Function(f) if {
                let name = f.name.to_string().to_ascii_lowercase();
                crate::temporal_conversion::supports(&name)
                    || crate::json::Modifier::for_function(&name).is_some()
                    || matches!(name.as_str(), "isnull" | "sleep")
            });
            if new_function
                || matches!(
                    expr,
                    Expr::TypedString { .. }
                        | Expr::Collate { .. }
                        | Expr::Extract { .. }
                        | Expr::IsTrue(_)
                        | Expr::IsFalse(_)
                        | Expr::IsNotTrue(_)
                        | Expr::IsNotFalse(_)
                        | Expr::IsUnknown(_)
                        | Expr::IsNotUnknown(_)
                        | Expr::BinaryOp {
                            op: sqlparser::ast::BinaryOperator::BitwiseAnd
                                | sqlparser::ast::BinaryOperator::BitwiseOr
                                | sqlparser::ast::BinaryOperator::BitwiseXor,
                            ..
                        }
                )
            {
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }
    let mut temporal = NewExpressions(false);
    let _ = query.visit(&mut temporal);
    if temporal.0 {
        return Err(Error::unsupported(
            "stored views using new scalar conversions are not implemented",
        ));
    }
    // A format-gated aggregate view is a separate storage capability.
    if crate::aggregate::needed(query) {
        return Err(Error::unsupported(
            "stored grouped/aggregate views are not implemented",
        ));
    }
    // Reuse the execution binder so unsupported clauses and expressions fail at CREATE.
    crate::query::select(query, view, context, cancel, true, |_| Ok(None))?;
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(Error::unsupported("view query is not implemented"));
    };
    let source = select
        .from
        .first()
        .map(|from| table_name(relation(from)?, context.database))
        .transpose()?;
    let source = source.as_ref().map(|name| view.schema(name)).transpose()?;
    // Older readers cannot execute scalar division or string addition.
    // Existing vector/numeric arithmetic views keep their reader contract.
    struct NewArithmetic<'a> {
        source: Option<&'a Schema>,
        allow_bound_decimal: bool,
        bound_decimal: bool,
    }
    impl Visitor for NewArithmetic<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Ceil { .. } | Expr::Floor { .. })
                || matches!(expr, Expr::Function(f) if crate::scalar_math::supports(&f.name.to_string().to_ascii_lowercase()))
            {
                return ControlFlow::Break(());
            }
            if matches!(expr, Expr::Function(f) if matches!(f.name.to_string().to_ascii_lowercase().as_str(), "abs" | "sqrt"))
                && !matches!(crate::bind::validate_expr(expr, self.source), Ok(kind) if crate::vector_ops::is_vector(&kind))
            {
                return ControlFlow::Break(());
            }
            if matches!(
                expr,
                Expr::BinaryOp {
                    op: sqlparser::ast::BinaryOperator::Plus
                        | sqlparser::ast::BinaryOperator::Minus
                        | sqlparser::ast::BinaryOperator::Multiply
                        | sqlparser::ast::BinaryOperator::Divide,
                    ..
                }
            ) && matches!(
                crate::bind::validate_expr(expr, self.source),
                Ok(Kind::Decimal(..))
            ) {
                if self.allow_bound_decimal {
                    self.bound_decimal = true;
                    return ControlFlow::Continue(());
                }
                return ControlFlow::Break(());
            }
            if matches!(
                expr,
                Expr::BinaryOp {
                    op: sqlparser::ast::BinaryOperator::Plus
                        | sqlparser::ast::BinaryOperator::Minus
                        | sqlparser::ast::BinaryOperator::Multiply,
                    ..
                }
            ) && matches!(
                crate::bind::validate_expr(expr, self.source),
                Ok(Kind::Uint64)
            ) {
                return ControlFlow::Break(());
            }
            if matches!(
                expr,
                Expr::BinaryOp {
                    op: sqlparser::ast::BinaryOperator::Divide,
                    ..
                }
            ) && !matches!(crate::bind::validate_expr(expr, self.source), Ok(kind) if crate::vector_ops::is_vector(&kind))
            {
                return ControlFlow::Break(());
            }
            if let Expr::BinaryOp { left, op, right } = expr
                && matches!(
                    op,
                    sqlparser::ast::BinaryOperator::Eq
                        | sqlparser::ast::BinaryOperator::NotEq
                        | sqlparser::ast::BinaryOperator::Lt
                        | sqlparser::ast::BinaryOperator::LtEq
                        | sqlparser::ast::BinaryOperator::Gt
                        | sqlparser::ast::BinaryOperator::GtEq
                )
                && let (Ok(left), Ok(right)) = (
                    crate::bind::validate_expr(left, self.source),
                    crate::bind::validate_expr(right, self.source),
                )
            {
                let text =
                    |kind: &Kind| matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_));
                // UINT64/text comparison already existed before this stage.
                let integer = |kind: &Kind| kind.is_integer() && *kind != Kind::Uint64;
                if (integer(&left) && text(&right)) || (integer(&right) && text(&left)) {
                    return ControlFlow::Break(());
                }
            }
            if matches!(
                expr,
                Expr::BinaryOp {
                    op: sqlparser::ast::BinaryOperator::Plus,
                    ..
                }
            ) && matches!(
                crate::bind::validate_expr(expr, self.source),
                Ok(Kind::Varchar(_))
            ) {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    let mut arithmetic = NewArithmetic {
        source: source.as_ref(),
        allow_bound_decimal: allow_bound,
        bound_decimal: false,
    };
    if query.visit(&mut arithmetic).is_break() {
        return Err(Error::unsupported(
            "stored views using new arithmetic or integer/text comparisons are not implemented",
        ));
    }
    let mut fields = Vec::new();
    let mut names = HashSet::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(options) if *options == WildcardAdditionalOptions::default() => {
                let source = source.as_ref().ok_or_else(crate::bind::no_tables_used)?;
                for field in &source.fields {
                    if !names.insert(field.name.clone()) {
                        return Err(Error::new(1060, "42S21", "duplicate column"));
                    }
                    fields.push(Field {
                        origin_name: None,
                        name: field.name.clone(),
                        kind: field.kind.clone(),
                        nullable: field.nullable,
                        auto_increment: false,
                        float_display: field.float_display,
                        sequence_slot: None,
                        default: None,
                        on_update: None,
                        comment: String::new(),
                    });
                }
            }
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                let name = match item {
                    SelectItem::ExprWithAlias { alias, .. } => ident(&alias.value)?,
                    _ => match expr {
                        Expr::Identifier(name) => ident(&name.value)?,
                        _ => {
                            return Err(Error::unsupported(
                                "view expressions require a column alias",
                            ));
                        }
                    },
                };
                if !names.insert(name.clone()) {
                    return Err(Error::new(1060, "42S21", "duplicate column"));
                }
                let float_display = match expr {
                    Expr::Identifier(name) => source.as_ref().and_then(|schema| {
                        let index = crate::schema::field_index(schema, &name.value).ok()?;
                        schema.fields[index].float_display
                    }),
                    _ => None,
                };
                fields.push(Field {
                    origin_name: None,
                    name,
                    kind: crate::bind::validate_expr(expr, source.as_ref())?,
                    nullable: true,
                    auto_increment: false,
                    float_display,
                    sequence_slot: None,
                    default: None,
                    on_update: None,
                    comment: String::new(),
                });
            }
            _ => return Err(Error::unsupported("view projection is not implemented")),
        }
    }
    if fields.is_empty() || fields.len() > 64 {
        return Err(Error::unsupported("view requires 1..64 columns"));
    }
    Ok((
        Schema {
            fields,
            id: None,
            database_id: None,
            primary_id: None,
            primary: vec![],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            sequence: None,
            created_time: None,
            comment: String::new(),
            view: true,
        },
        conditional || arithmetic.bound_decimal,
    ))
}

fn grant_key(tenant: u64, scope: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, scope))
}

pub(crate) fn valid_grant(scope: &str, value: u8, version: u64) -> bool {
    let mask = if version >= 44 { 7 } else { 3 };
    value & 1 != 0 && value & !mask == 0 && (scope != "*" || value & 2 == 0)
}

pub(crate) fn set_grant(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    local: bool,
    role: u64,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let version = version(&View::Write(tx, tenant, None))?;
    if with_option && version < 44 {
        return Err(storage("view grant option format is not initialized"));
    }
    let mut grants = tx.open_table(GRANTS).map_err(storage)?;
    let key = grant_key(tenant, scope, role);
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    if old != 0 && !valid_grant(scope, old, version) {
        return Err(storage("invalid view grant marker"));
    }
    if grant {
        let origin = if old != 0 {
            old & 2
        } else {
            u8::from(local) * 2
        };
        grants
            .insert(key.as_str(), 1 | origin | (u8::from(with_option) * 4))
            .map_err(storage)?;
    }
    if !grant && old != 0 && (old & 2 != 0) == local {
        grants.remove(key.as_str()).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn allows(view: &View<'_>, tenant: u64, name: &str, role: u64) -> Result<bool> {
    grant_allows(view, tenant, name, role, false)
}

pub(crate) fn allows_option(view: &View<'_>, tenant: u64, scope: &str, role: u64) -> Result<bool> {
    grant_allows(view, tenant, scope, role, true)
}

fn grant_allows(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    require_option: bool,
) -> Result<bool> {
    let version = version(view)?;
    if version < if require_option { 44 } else { 34 } {
        return Ok(false);
    }
    fn find(
        table: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
        require_option: bool,
        version: u64,
    ) -> Result<bool> {
        let mut scopes = vec![scope.to_owned()];
        if let Some((database, object)) = scope.split_once('.')
            && object != "*"
        {
            scopes.push(format!("{database}.*"));
        }
        if scope != "*" {
            scopes.push("*".to_owned());
        }
        for candidate in scopes {
            if let Some(value) = table
                .get(grant_key(tenant, &candidate, role).as_str())
                .map_err(storage)?
            {
                let value = value.value();
                if !valid_grant(&candidate, value, version) {
                    return Err(storage("invalid view grant marker"));
                }
                if !require_option || value & 4 != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _, _) => find(
            &tx.open_table(GRANTS).map_err(storage)?,
            tenant,
            scope,
            role,
            require_option,
            version,
        ),
        View::Write(tx, _, _) => find(
            &tx.open_table(GRANTS).map_err(storage)?,
            tenant,
            scope,
            role,
            require_option,
            version,
        ),
    }
}

pub(crate) fn remove_object(tx: &WriteTransaction, tenant: u64, name: &str) -> Result<()> {
    tx.open_table(DEFINITIONS)
        .map_err(storage)?
        .remove(tenant_key(tenant, name).as_str())
        .map_err(storage)?;
    let prefix = format!("{}/", tenant_key(tenant, name));
    let end = format!("{}0", tenant_key(tenant, name));
    tx.open_table(GRANTS)
        .map_err(storage)?
        .retain_in(prefix.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_database(tx: &WriteTransaction, tenant: u64, database: &str) -> Result<()> {
    if version(&View::Write(tx, tenant, None))? < 34 {
        return Ok(());
    }
    let start = tenant_key(tenant, &format!("{database}."));
    let end = tenant_key(tenant, &format!("{database}/"));
    tx.open_table(DEFINITIONS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    tx.open_table(GRANTS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    if version(&View::Write(tx, tenant, None))? < 34 {
        return Ok(());
    }
    let start = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    tx.open_table(DEFINITIONS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    tx.open_table(GRANTS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    if version(&View::Write(tx, tenant, None))? < 34 {
        return Ok(());
    }
    let start = if tenant == 0 {
        "\x02".to_owned()
    } else {
        tenant_key(tenant, "")
    };
    let end = if tenant == 0 {
        "\u{10ffff}".to_owned()
    } else {
        format!("\x01{tenant:016x}0")
    };
    let suffix = format!("/{role:016x}");
    tx.open_table(GRANTS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !key.ends_with(&suffix)
        })
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_catalog(
    tx: &WriteTransaction,
    version: u64,
    role_ids: &impl ReadableTable<u64, u64>,
    retired: &impl ReadableTable<u64, u64>,
    tenants: &impl ReadableTable<u64, u8>,
) -> Result<()> {
    fn key_parts(key: &str) -> Result<(u64, &str)> {
        if let Some(rest) = key.strip_prefix('\x01') {
            if rest.len() < 18 || !rest.as_bytes()[..16].is_ascii() || rest.as_bytes()[16] != b'/' {
                return Err(storage("invalid view tenant key"));
            }
            let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
            if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                return Err(storage("invalid view tenant key"));
            }
            Ok((tenant, &rest[17..]))
        } else {
            Ok((0, key))
        }
    }
    fn scope_valid(scope: &str, wildcard: bool) -> bool {
        if wildcard && scope == "*" {
            return true;
        }
        let Some((database, object)) = scope.split_once('.') else {
            return false;
        };
        ident(database).is_ok_and(|v| v == database)
            && ((wildcard && object == "*") || ident(object).is_ok_and(|v| v == object))
    }
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    let definitions = tx.open_table(DEFINITIONS).map_err(storage)?;
    for entry in definitions.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let (tenant, name) = key_parts(key.value())?;
        let definition: Definition = serde_json::from_slice(value.value()).map_err(storage)?;
        let schema: Schema = serde_json::from_slice(
            catalog
                .get(key.value())
                .map_err(storage)?
                .ok_or_else(|| storage("missing view catalog entry"))?
                .value(),
        )
        .map_err(storage)?;
        let valid_role = match definition.role {
            None | Some(u64::MAX) => true,
            Some(0) => false,
            Some(role) => {
                role_ids.get(role).map_err(storage)?.map(|v| v.value()) == Some(tenant)
                    || retired.get(role).map_err(storage)?.map(|v| v.value()) == Some(tenant)
            }
        };
        let mut fields = HashSet::new();
        if !scope_valid(name, false)
            || (definition.invoker && version < 35)
            || !schema.view
            || !schema.primary.is_empty()
            || schema.sequence.is_some()
            || schema.fields.is_empty()
            || schema.fields.len() > 64
            || schema.fields.iter().any(|field| {
                field.auto_increment
                    || !(if definition.bound {
                        column_ident(&Ident::with_quote('`', &field.name))
                    } else {
                        ident(&field.name)
                    })
                    .is_ok_and(|name| name == field.name)
                    || !fields.insert(&field.name)
            })
            || (tenant != 0 && tenants.get(tenant).map_err(storage)?.map(|v| v.value()) != Some(1))
            || View::Write(tx, tenant, None)
                .database_exists(name.split('.').next().unwrap())
                .is_err()
            || (!definition.database.is_empty()
                && !ident(&definition.database).is_ok_and(|v| v == definition.database))
            || !matches!(
                crate::sql::compile_stored(&definition.sql, false),
                Ok(crate::sql::Command::Select(ref query, 0)) if definition.bound || !crate::sql::is_multi(query)
            )
            || !valid_role
        {
            return Err(storage("invalid view definition metadata"));
        }
    }
    for entry in catalog.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        if schema.view && definitions.get(key.value()).map_err(storage)?.is_none() {
            return Err(storage("missing view definition"));
        }
    }
    for entry in tx
        .open_table(GRANTS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, marker) = entry.map_err(storage)?;
        let (tenant, rest) = key_parts(key.value())?;
        let (scope, role) = rest
            .rsplit_once('/')
            .ok_or_else(|| storage("invalid view grant key"))?;
        let role = u64::from_str_radix(role, 16).map_err(storage)?;
        let exact_target_valid = if scope != "*" && !scope.ends_with(".*") {
            catalog
                .get(tenant_key(tenant, scope).as_str())
                .map_err(storage)?
                .map(|value| {
                    serde_json::from_slice::<Schema>(value.value())
                        .map(|schema| schema.view)
                        .map_err(storage)
                })
                .transpose()?
                .unwrap_or(false)
        } else {
            true
        };
        if !scope_valid(scope, true)
            || grant_key(tenant, scope, role) != key.value()
            || !valid_grant(scope, marker.value(), version)
            || (tenant != 0 && tenants.get(tenant).map_err(storage)?.map(|v| v.value()) != Some(1))
            || (scope != "*"
                && View::Write(tx, tenant, None)
                    .database_exists(scope.split('.').next().unwrap())
                    .is_err())
            || !exact_target_valid
            || role == 0
            || (role != u64::MAX
                && role_ids.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant))
        {
            return Err(storage("invalid view grant metadata"));
        }
    }
    Ok(())
}
