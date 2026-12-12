//! Bounded multi-source SELECT over the caller's transaction snapshot.
use crate::context::{EvalContext, OuterColumn};
use crate::expr::truth;
use crate::schema::table_name;
use crate::storage::{STATS_SCAN_ROWS, ScanStats, View};
use crate::types::*;
use sqlparser::ast::*;
use std::{
    cell::Cell as SharedCell,
    cmp::{Ordering, Reverse},
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    rc::Rc,
    sync::{OnceLock, atomic::AtomicBool},
    time::{Duration, Instant},
};

pub(crate) mod budget;
mod codec;
pub(crate) mod diagnostic;
pub(crate) mod external;
mod fulltext;
pub(crate) mod planner;

const MAX_PAIRS: usize = 1_000_000;
const MAX_PAIR_BYTES: usize = 128 * 1024 * 1024;
const MAX_JOIN_BUILD_BYTES: usize = 128 * 1024 * 1024;
// MO's default non-primary-key IN filter cardinality limit.
const RUNTIME_FILTER_MAX_KEYS: usize = 10_000;
type BatchVisitor<'a> = dyn FnMut(&crate::batch::DataBatch) -> Result<bool> + 'a;
pub(crate) enum ProjectionInput<'a> {
    Batch(&'a crate::batch::DataBatch),
    Row(&'a [Cell]),
}
type ProjectionVisitor<'a> = dyn FnMut(ProjectionInput<'_>) -> Result<bool> + 'a;
type BatchProjectionRequest<'a, 'b> = (&'a Schema, &'a mut ProjectionVisitor<'b>);

#[cfg(test)]
thread_local! {
    // DROP operators, IN operators, unfiltered hash operators, rows reaching probe.
    static RUNTIME_FILTER_TRACE: std::cell::RefCell<(usize, usize, usize, usize)> = const { std::cell::RefCell::new((0, 0, 0, 0)) };
    // Input batches, input rows, rows materialized after the hash lookup.
    pub(crate) static BATCH_PROBE_TRACE: std::cell::RefCell<(usize, usize, usize)> = const { std::cell::RefCell::new((0, 0, 0)) };
    static BATCH_LEAF_FILTER_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BATCH_INTERMEDIATE_TRACE: std::cell::RefCell<(usize, usize)> = const { std::cell::RefCell::new((0, 0)) };
    static BATCH_BUILD_TRACE: std::cell::RefCell<(usize, usize)> = const { std::cell::RefCell::new((0, 0)) };
    static BATCH_JOIN_GROUP_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BATCH_JOIN_GROUP_FALLBACK_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static BATCH_DERIVED_TRACE: std::cell::RefCell<(usize, usize, usize, usize)> = const { std::cell::RefCell::new((0, 0, 0, 0)) };
    pub(crate) static BATCH_DERIVED_FALLBACK_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BATCH_DIRECT_MATCH_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BATCH_PROBE_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static JOIN_ORDER_TRACE: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static HASH_BUILD_TRACE: std::cell::RefCell<Vec<(Vec<String>, Vec<String>)>> = const { std::cell::RefCell::new(Vec::new()) };
    static RUNTIME_BLOCK_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PROBE_NDV_TRACE: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
    static BATCH_SPILL_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_JOIN_BUILD_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static TEST_SPILL_BATCH_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static TEST_COLUMN_PROBE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static TEST_COLUMN_PROBE_WIDE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_COLUMN_PROBE_CANCEL_AFTER: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static TEST_COLUMN_PROBE_SEEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_FORCE_RF_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static CASCADE_CREATED_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CASCADE_FILTER_WIDTH_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EXTERNAL_JOIN_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EXTERNAL_COMPLETED_SIDE_TRACE: std::cell::RefCell<Vec<Option<bool>>> = const { std::cell::RefCell::new(Vec::new()) };
    static BUILD_ATTEMPT_TRACE: std::cell::RefCell<Vec<(usize, usize, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    static NODE_EXECUTION_TRACE: std::cell::RefCell<Vec<(usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    static EXTERNAL_PARTITION_TRACE: std::cell::RefCell<Vec<(usize, usize, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
#[derive(Default)]
struct DirectBoundaryTrace {
    enabled: bool,
    allowance: Option<usize>,
    action: u8,
    force_right_subtree_probe: bool,
    charges: Vec<usize>,
    old_charges: Vec<usize>,
    null_probe_keys: usize,
    directions: Vec<(bool, usize, usize)>,
    delivered: Vec<usize>,
}

#[cfg(test)]
thread_local! {
    static DIRECT_BOUNDARY: std::cell::RefCell<DirectBoundaryTrace> = std::cell::RefCell::new(DirectBoundaryTrace::default());
}

#[cfg(test)]
fn direct_boundary_delivered(rows: usize, cancel: &AtomicBool) -> bool {
    DIRECT_BOUNDARY.with(|slot| {
        let mut trace = slot.borrow_mut();
        if !trace.enabled {
            return true;
        }
        trace.delivered.push(rows);
        if trace.delivered.len() == 1 {
            if trace.action == 1 {
                return false;
            }
            if trace.action == 2 {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        }
        true
    })
}

// Counts rows submitted to the hash lookup, including misses. The stored
// batch path performs lookup before its leaf predicate; the row path receives
// rows after the leaf predicate and any runtime filter.
// Timings are inclusive wall time; materialization measures row conversions and
// joined-row construction, not downstream consumption.
fn join_diag_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("MORS_JOIN_DIAG").is_some_and(|v| v == "1"))
}

struct JoinDiag {
    mode: &'static str,
    build_rows: usize,
    probe_batches: usize,
    probe_rows_in: usize,
    probe_rows_matched: usize,
    materialize: Duration,
    started: Instant,
    used_batch_probe: bool,
    rf_enabled: bool,
}

struct JoinDiagSlot<'a, const ENABLED: bool> {
    diag: std::cell::RefCell<Option<JoinDiag>>,
    observation: Option<&'a diagnostic::Event>,
}

impl<'a, const ENABLED: bool> JoinDiagSlot<'a, ENABLED> {
    fn new(observation: Option<&'a diagnostic::Event>) -> Self {
        Self {
            diag: std::cell::RefCell::new(None),
            observation,
        }
    }
    fn start(&self, mode: Mode, build_rows: usize) {
        if ENABLED {
            *self.diag.borrow_mut() = Some(JoinDiag {
                mode: match mode {
                    Mode::Inner => "inner",
                    Mode::Left => "left",
                    Mode::Right => "right",
                    Mode::Full => "full",
                },
                build_rows,
                probe_batches: 0,
                probe_rows_in: 0,
                probe_rows_matched: 0,
                materialize: Duration::ZERO,
                started: Instant::now(),
                used_batch_probe: false,
                rf_enabled: false,
            });
        }
    }
    fn update(&self, f: impl FnOnce(&mut JoinDiag)) {
        if ENABLED && let Some(diag) = self.diag.borrow_mut().as_mut() {
            f(diag);
        }
    }
    fn materialize<T>(&self, f: impl FnOnce() -> T) -> T {
        let start = if ENABLED {
            self.diag.borrow().as_ref().map(|_| Instant::now())
        } else {
            None
        };
        let result = f();
        if let Some(start) = start {
            self.update(|diag| diag.materialize += start.elapsed());
        }
        result
    }
}

impl<const ENABLED: bool> Drop for JoinDiagSlot<'_, ENABLED> {
    fn drop(&mut self) {
        if ENABLED && let Some(diag) = self.diag.get_mut().take() {
            if let Some(event) = self.observation {
                event.set("hash_probe_rows", diag.probe_rows_in);
                event.set("hash_probe_rows_matched", diag.probe_rows_matched);
                event.set("hash_probe_batches", diag.probe_batches);
                event.set("batch_probe", diag.used_batch_probe);
                event.set("runtime_filter", diag.rf_enabled);
            }
            if !join_diag_enabled() {
                return;
            }
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "{{\"mode\":\"{}\",\"build_rows\":{},\"probe_batches\":{},\"probe_rows_in\":{},\"probe_rows_matched\":{},\"row_materialize_ms\":{},\"total_probe_ms\":{},\"used_batch_probe\":{},\"rf_enabled\":{},\"spilled\":false}}",
                diag.mode,
                diag.build_rows,
                diag.probe_batches,
                diag.probe_rows_in,
                diag.probe_rows_matched,
                diag.materialize.as_secs_f64() * 1000.0,
                diag.started.elapsed().as_secs_f64() * 1000.0,
                diag.used_batch_probe,
                diag.rf_enabled
            );
        }
    }
}

fn join_build_limit() -> Result<usize> {
    let limit = match std::env::var("MORS_JOIN_BUILD_BYTES") {
        Ok(value) => value
            .parse::<usize>()
            .ok()
            .filter(|v| (1..=MAX_JOIN_BUILD_BYTES).contains(v))
            .ok_or_else(|| bad("MORS_JOIN_BUILD_BYTES must be between 1 and 134217728"))?,
        Err(std::env::VarError::NotPresent) => MAX_JOIN_BUILD_BYTES,
        Err(std::env::VarError::NotUnicode(_)) => return Err(bad("invalid MORS_JOIN_BUILD_BYTES")),
    };
    #[cfg(test)]
    {
        Ok(limit.min(TEST_JOIN_BUILD_LIMIT.with(|limit| limit.get())))
    }
    #[cfg(not(test))]
    {
        Ok(limit)
    }
}

fn batch_probe_enabled() -> bool {
    #[cfg(test)]
    {
        BATCH_PROBE_DISABLED.with(|disabled| !disabled.get())
            && !crate::exec_guard::batch_probe_disabled()
    }
    #[cfg(not(test))]
    {
        true
    }
}

fn stored_stats(
    view: &View<'_>,
    context: EvalContext<'_>,
    name: &str,
    cancel: &AtomicBool,
) -> Result<ScanStats> {
    #[cfg(test)]
    if DENY_STATS_READ.with(|deny| deny.get()) {
        return Err(Error::resource("test forbids join statistics sampling"));
    }
    if matches!(view, View::Read(..))
        && let Some((database, table)) = name.split_once('.')
        && let Some(subqueries) = context.subqueries
    {
        return subqueries.relation_stats(database, table);
    }
    view.scan_stats(name, cancel, STATS_SCAN_ROWS)
}

#[cfg(test)]
thread_local! {
    pub(crate) static DENY_STATS_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Source {
    origin: std::rc::Rc<TableFactor>,
    alias: String,
    fields: Vec<Field>,
    primary: Vec<usize>,
    row_key: bool,
    fulltext_schema: Option<Schema>,
    fulltext_candidates: Option<Vec<String>>,
}

impl Source {
    fn visible_fields(&self) -> usize {
        self.fields.len() - usize::from(self.row_key)
    }
}

fn row_key_field() -> Field {
    Field {
        origin_name: None,
        name: "__mors_row_key".into(),
        kind: Kind::Text,
        nullable: true,
        float_display: None,
        auto_increment: false,
        sequence_slot: None,
        default: None,
        on_update: None,
        comment: String::new(),
    }
}

struct Binder<'a> {
    sources: &'a [Source],
    aliases: &'a [String],
    alias_first: bool,
    tree: Option<&'a Node>,
    base: usize,
    end: usize,
}
impl Binder<'_> {
    fn column(&self, qualifier: Option<&Ident>, column: &Ident) -> Result<Option<Expr>> {
        if column.quote_style == Some('[') && column.value == "__mors_update_row_key" {
            let Some(qualifier) = qualifier else {
                return Ok(None);
            };
            let mut offset = 0;
            for source in &self.sources[self.base..self.end] {
                if source.row_key && crate::schema::name_eq(&source.alias, &qualifier.value) {
                    return Ok(Some(Expr::Identifier(Ident::new(format!(
                        "__mors_join_{}",
                        offset + source.fields.len() - 1
                    )))));
                }
                offset += source.fields.len();
            }
            return Err(Error::unsupported(
                "UPDATE target row identity is unavailable",
            ));
        }
        if qualifier.is_none()
            && self.alias_first
            && self
                .aliases
                .iter()
                .any(|a| crate::schema::name_eq(a, &column.value))
        {
            return Ok(None);
        }
        if qualifier.is_none()
            && let Some(tree) = self.tree
        {
            match tree.resolve(&column.value, self.sources) {
                Resolution::Unique(arms) => {
                    return Ok(Some(using_expr(&arms, self.sources, self.base)));
                }
                Resolution::Ambiguous => {
                    return Err(Error::new(
                        20301,
                        "HY000",
                        format!(
                            "invalid input: ambiguous column reference to '{}'",
                            column.value
                        ),
                    ));
                }
                Resolution::Missing => (),
            }
        }
        let mut matches = Vec::new();
        let mut offset = 0;
        let mut seen_source = false;
        for source in &self.sources[self.base..self.end] {
            if qualifier.is_none_or(|q| crate::schema::name_eq(&source.alias, &q.value)) {
                seen_source = true;
                for (i, field) in source
                    .fields
                    .iter()
                    .take(source.visible_fields())
                    .enumerate()
                {
                    if crate::schema::name_eq(&field.name, &column.value) {
                        matches.push(offset + i);
                    }
                }
            }
            offset += source.fields.len();
        }
        if qualifier.is_some() && !seen_source {
            // The expression binder may resolve this qualifier in a parent query.
            return Ok(None);
        }
        if matches.len() > 1 {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: ambiguous column reference to '{}'",
                    column.value
                ),
            ));
        }
        if let Some(index) = matches.first() {
            return Ok(Some(Expr::Identifier(Ident::new(format!(
                "__mors_join_{index}"
            )))));
        }
        if qualifier.is_none() {
            // Preserve SELECT aliases and let the expression binder try outer scopes.
            return Ok(None);
        }
        Err(Error::new(
            20301,
            "HY000",
            format!("invalid input: column '{}' does not exist", column.value),
        ))
    }
    fn bind(&self, expr: &mut Expr) -> Result<()> {
        struct VisitColumns<'a, 'b> {
            binder: &'a Binder<'b>,
            depth: usize,
        }
        impl VisitorMut for VisitColumns<'_, '_> {
            type Break = Error;
            fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
                self.depth += 1;
                ControlFlow::Continue(())
            }
            fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
                self.depth -= 1;
                ControlFlow::Continue(())
            }
            fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
                if self.depth != 0 {
                    return ControlFlow::Continue(());
                }
                let found = match expr {
                    Expr::MatchAgainst { columns, .. } => {
                        for column in columns.iter_mut() {
                            let parts = crate::fulltext::column_parts(column);
                            let qualifier = parts.as_ref().map(|(name, _)| Ident::new(name));
                            let original = parts
                                .as_ref()
                                .map_or_else(|| column.clone(), |(_, name)| Ident::new(name));
                            match self.binder.column(qualifier.as_ref(), &original) {
                                Ok(Some(Expr::Identifier(bound))) => *column = bound,
                                Ok(_) => {
                                    return ControlFlow::Break(Error::unsupported(
                                        "MATCH column cannot be bound to a JOIN source",
                                    ));
                                }
                                Err(error) => return ControlFlow::Break(error),
                            }
                        }
                        return ControlFlow::Continue(());
                    }
                    Expr::Identifier(name)
                        if !(name.quote_style.is_none() && name.value.starts_with('@')) =>
                    {
                        self.binder.column(None, name)
                    }
                    Expr::CompoundIdentifier(parts)
                        if !parts.first().is_some_and(|p| {
                            p.quote_style.is_none() && p.value.starts_with('@')
                        }) =>
                    {
                        if !(2..=3).contains(&parts.len()) {
                            return ControlFlow::Break(Error::unsupported(
                                "qualified column is not implemented",
                            ));
                        }
                        self.binder
                            .column(Some(&parts[parts.len() - 2]), parts.last().unwrap())
                    }
                    _ => return ControlFlow::Continue(()),
                };
                match found {
                    Ok(Some(column)) => *expr = column,
                    Ok(None) => (),
                    Err(error) => return ControlFlow::Break(error),
                }
                ControlFlow::Continue(())
            }
        }
        if let ControlFlow::Break(error) = expr.visit(&mut VisitColumns {
            binder: self,
            depth: 0,
        }) {
            return Err(error);
        }
        Ok(())
    }
}

/// Bind expressions in an inner-join scope using the same name resolution as
/// the row executor. Each returned range identifies one relation instance in
/// the flattened slot domain; repeated references to a table remain distinct.
pub(crate) fn bind_inner_slots(
    inputs: &[(TableFactor, Schema)],
    expressions: &mut [Expr],
) -> Result<Vec<std::ops::Range<usize>>> {
    let mut sources: Vec<Source> = Vec::with_capacity(inputs.len());
    let mut ranges = Vec::with_capacity(inputs.len());
    let mut offset = 0usize;
    for (factor, schema) in inputs {
        let TableFactor::Table { name, alias, .. } = factor else {
            return Err(Error::unsupported(
                "inner graph requires ordinary relations",
            ));
        };
        let alias = alias
            .as_ref()
            .map(|alias| alias.name.value.clone())
            .or_else(|| name.0.last().map(|name| name.value.clone()))
            .ok_or_else(|| Error::unsupported("empty relation name"))?;
        if sources
            .iter()
            .any(|s| crate::schema::name_eq(&s.alias, &alias))
        {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: table '{alias}' specified more than once"),
            ));
        }
        let end = offset
            .checked_add(schema.fields.len())
            .ok_or_else(|| Error::resource("inner graph slot count overflow"))?;
        ranges.push(offset..end);
        offset = end;
        sources.push(Source {
            origin: std::rc::Rc::new(factor.clone()),
            alias,
            fields: schema.fields.clone(),
            primary: schema.primary.clone(),
            row_key: false,
            fulltext_schema: None,
            fulltext_candidates: None,
        });
    }
    let binder = Binder {
        sources: &sources,
        aliases: &[],
        alias_first: false,
        // USING and NATURAL require their merged-column tree and must not be
        // admitted by callers of this fixed inner-graph binder.
        tree: None,
        base: 0,
        end: sources.len(),
    };
    struct FixedColumns<'a, 'b> {
        binder: &'a Binder<'b>,
    }
    impl VisitorMut for FixedColumns<'_, '_> {
        type Break = Error;
        fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
            ControlFlow::Break(Error::unsupported("subquery in fixed inner graph"))
        }
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
            let found = match expr {
                Expr::Identifier(name) if !crate::bind::is_unquoted_variable(name) => {
                    self.binder.column(None, name)
                }
                Expr::CompoundIdentifier(parts)
                    if parts.len() == 2 && !crate::bind::is_unquoted_variable(&parts[0]) =>
                {
                    self.binder
                        .column(Some(&parts[parts.len() - 2]), parts.last().unwrap())
                }
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                    return ControlFlow::Break(Error::unsupported("unbound fixed graph column"));
                }
                _ => return ControlFlow::Continue(()),
            };
            match found {
                Ok(Some(bound)) => {
                    *expr = bound;
                    ControlFlow::Continue(())
                }
                Ok(None) => ControlFlow::Break(Error::unsupported("unbound fixed graph column")),
                Err(error) => ControlFlow::Break(error),
            }
        }
    }
    for expression in expressions {
        if let ControlFlow::Break(error) = expression.visit(&mut FixedColumns { binder: &binder }) {
            return Err(error);
        }
    }
    Ok(ranges)
}

fn schema(sources: &[Source]) -> Schema {
    let mut fields = Vec::new();
    let mut indexes = Vec::new();
    for source in sources {
        let offset = fields.len();
        if let Some(original) = &source.fulltext_schema {
            for index in original.indexes.iter().filter(|index| index.is_fulltext()) {
                let mut index = index.clone();
                for column in &mut index.columns {
                    *column += offset;
                }
                indexes.push(index);
            }
        }
        for field in &source.fields {
            let mut field = field.clone();
            field.name = format!("__mors_join_{}", fields.len());
            fields.push(field);
        }
    }
    Schema {
        fields,
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes,
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}

fn outer_columns(sources: &[Source]) -> Vec<OuterColumn> {
    let mut columns = Vec::new();
    let mut offset = 0usize;
    for source in sources {
        for (field, index) in source
            .fields
            .iter()
            .take(source.visible_fields())
            .zip(offset..)
        {
            columns.push(OuterColumn {
                origin: Some(source.origin.clone()),
                qualifier: Some(source.alias.clone()),
                name: field.name.clone(),
                storage_name: format!("__mors_join_{index}"),
                index,
                correlation_filter: None,
                join_correlation_filter: None,
            });
        }
        offset += source.fields.len();
    }
    columns
}

// Uncorrelated predicate subqueries depend only on the statement snapshot.
// Their first evaluation would otherwise run nested inside per-row leaf or
// probe streams; resolving them before the join starts keeps the subquery
// caches warm and lets derived/CTE bodies referenced from those predicates
// register in the statement's shared-body memo before same-body FROM
// references stream, so both positions replay one execution instead of
// rescanning the base tables twice. Only the statement's own predicate
// expressions are collected — subquery-owned scopes resolve where they
// belong — and correlated subqueries keep their per-row evaluation.
fn prime_predicates(query: &Query, joined: &Schema, context: EvalContext<'_>) -> Result<bool> {
    enum SubqueryUse {
        Rows(Query),
        Exists(Query),
    }
    struct Collect {
        queries: usize,
        uses: Vec<SubqueryUse>,
    }
    impl Visitor for Collect {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.queries += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.queries = self.queries.saturating_sub(1);
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.queries <= 1 {
                match expr {
                    Expr::Subquery(inner) => {
                        self.uses.push(SubqueryUse::Rows(inner.as_ref().clone()));
                    }
                    Expr::InSubquery { subquery, .. } => {
                        self.uses.push(SubqueryUse::Rows(subquery.as_ref().clone()));
                    }
                    Expr::Exists { subquery, .. } => {
                        self.uses
                            .push(SubqueryUse::Exists(subquery.as_ref().clone()));
                    }
                    _ => {}
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut collect = Collect {
        queries: 0,
        uses: Vec::new(),
    };
    let _ = query.visit(&mut collect);
    let Some(executor) = context.subqueries else {
        return Ok(collect.uses.is_empty());
    };
    let mut independent = true;
    for entry in collect.uses {
        match entry {
            SubqueryUse::Rows(inner) => {
                if executor.is_correlated(&inner, context, Some(joined))? {
                    independent = false;
                } else {
                    executor.rows(&inner, context, Some(joined), &[])?;
                }
            }
            SubqueryUse::Exists(inner) => {
                if executor.is_correlated(&inner, context, Some(joined))? {
                    independent = false;
                } else {
                    executor.exists(&inner, context, Some(joined), &[])?;
                }
            }
        }
    }
    Ok(independent)
}
#[derive(Clone, Copy)]
enum Mode {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Clone, Copy)]
struct ColumnRef {
    source: usize,
    field: usize,
}

struct MergedColumn {
    name: String,
    arms: Vec<ColumnRef>,
}

enum Resolution {
    Missing,
    Unique(Vec<ColumnRef>),
    Ambiguous,
}

struct Node {
    cascade_allowed: bool,
    routed_direction_allowed: bool,
    start: usize,
    end: usize,
    width: usize,
    using: Vec<MergedColumn>,
    kind: NodeKind,
}

enum NodeKind {
    Leaf {
        index: usize,
        predicate: Option<Box<Expr>>,
        columns: Option<Vec<usize>>,
        storage_projection: Option<Vec<bool>>,
    },
    Join {
        left: Box<Node>,
        right: Box<Node>,
        mode: Mode,
        condition: Option<Box<Expr>>,
    },
}

impl Node {
    fn resolve(&self, name: &str, sources: &[Source]) -> Resolution {
        if let Some(using) = self
            .using
            .iter()
            .find(|using| crate::schema::name_eq(&using.name, name))
        {
            return Resolution::Unique(using.arms.clone());
        }
        match &self.kind {
            NodeKind::Leaf { index, .. } => {
                let matches = sources[*index]
                    .fields
                    .iter()
                    .take(sources[*index].visible_fields())
                    .enumerate()
                    .filter(|(_, field)| crate::schema::name_eq(&field.name, name))
                    .map(|(field, _)| ColumnRef {
                        source: *index,
                        field,
                    })
                    .collect::<Vec<_>>();
                match matches.len() {
                    0 => Resolution::Missing,
                    1 => Resolution::Unique(matches),
                    _ => Resolution::Ambiguous,
                }
            }
            NodeKind::Join { left, right, .. } => {
                match (left.resolve(name, sources), right.resolve(name, sources)) {
                    (Resolution::Missing, Resolution::Missing) => Resolution::Missing,
                    (Resolution::Unique(arms), Resolution::Missing)
                    | (Resolution::Missing, Resolution::Unique(arms)) => Resolution::Unique(arms),
                    (Resolution::Ambiguous, _)
                    | (_, Resolution::Ambiguous)
                    | (Resolution::Unique(_), Resolution::Unique(_)) => Resolution::Ambiguous,
                }
            }
        }
    }
}

fn bound_column(column: ColumnRef, sources: &[Source], base: usize) -> Expr {
    let index = sources[base..column.source]
        .iter()
        .map(|source| source.fields.len())
        .sum::<usize>()
        + column.field;
    Expr::Identifier(Ident::new(format!("__mors_join_{index}")))
}

fn using_expr(arms: &[ColumnRef], sources: &[Source], base: usize) -> Expr {
    if arms.len() == 1 {
        return bound_column(arms[0], sources, base);
    }
    Expr::Function(Function {
        name: ObjectName(vec![Ident::new("coalesce")]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: arms
                .iter()
                .map(|column| {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(bound_column(
                        *column, sources, base,
                    )))
                })
                .collect(),
            clauses: vec![],
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: vec![],
    })
}

fn natural_columns(left: &Node, right: &Node, sources: &[Source]) -> Vec<String> {
    let mut columns = Vec::new();
    for source in &sources[right.start..right.end] {
        for field in source.fields.iter().take(source.visible_fields()) {
            if sources[left.start..left.end].iter().any(|source| {
                source
                    .fields
                    .iter()
                    .take(source.visible_fields())
                    .any(|left| crate::schema::name_eq(&left.name, &field.name))
            }) {
                columns.push(field.name.clone());
            }
        }
    }
    columns
}

fn using_side(node: &Node, name: &str, side: &str, sources: &[Source]) -> Result<Vec<ColumnRef>> {
    match node.resolve(name, sources) {
        Resolution::Unique(arms) => Ok(arms),
        Resolution::Missing => Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: column '{name}' specified in USING clause does not exist in {side} table"
            ),
        )),
        Resolution::Ambiguous => Err(Error::new(
            20301,
            "HY000",
            format!("invalid input: common column '{name}' appears more than once in {side} table"),
        )),
    }
}

fn using_columns(
    left: &Node,
    right: &Node,
    mode: Mode,
    names: Vec<String>,
    sources: &[Source],
) -> Result<(Vec<MergedColumn>, Option<Expr>)> {
    let base = left.start;
    let mut using = Vec::new();
    let mut condition = None;
    for name in names {
        let left_arms = using_side(left, &name, "left", sources)?;
        let right_arms = using_side(right, &name, "right", sources)?;
        let equality = Expr::BinaryOp {
            left: Box::new(using_expr(&left_arms, sources, base)),
            op: BinaryOperator::Eq,
            right: Box::new(using_expr(&right_arms, sources, base)),
        };
        condition = Some(match condition.take() {
            Some(previous) => Expr::BinaryOp {
                left: Box::new(previous),
                op: BinaryOperator::And,
                right: Box::new(equality),
            },
            None => equality,
        });
        let arms = match mode {
            Mode::Full => left_arms.into_iter().chain(right_arms).collect::<Vec<_>>(),
            Mode::Right => right_arms,
            Mode::Inner | Mode::Left => left_arms,
        };
        using.push(MergedColumn { name, arms });
    }
    Ok((using, condition))
}

fn join_node(
    left: Node,
    right: Node,
    operator: &JoinOperator,
    sources: &[Source],
    context: EvalContext<'_>,
) -> Result<Node> {
    let (mode, constraint) = match operator {
        JoinOperator::CrossJoin => (Mode::Inner, None),
        JoinOperator::Inner(constraint) => (Mode::Inner, Some(constraint)),
        JoinOperator::LeftOuter(constraint) => (Mode::Left, Some(constraint)),
        JoinOperator::RightOuter(constraint) => (Mode::Right, Some(constraint)),
        JoinOperator::FullOuter(constraint) => (Mode::Full, Some(constraint)),
        _ => unreachable!(),
    };
    let start = left.start;
    let end = right.end;
    let (using, mut condition) = match constraint {
        Some(JoinConstraint::Using(columns)) => {
            let names = columns.iter().map(|column| column.value.clone()).collect();
            using_columns(&left, &right, mode, names, sources)?
        }
        Some(JoinConstraint::Natural) => {
            let names = natural_columns(&left, &right, sources);
            using_columns(&left, &right, mode, names, sources)?
        }
        Some(JoinConstraint::On(expr)) => (Vec::new(), Some(expr.clone())),
        Some(JoinConstraint::None) | None => (Vec::new(), None),
    };
    let mut node = Node {
        cascade_allowed: false,
        routed_direction_allowed: false,
        start,
        end,
        width: left.width + right.width,
        using,
        kind: NodeKind::Join {
            left: Box::new(left),
            right: Box::new(right),
            mode,
            condition: None,
        },
    };
    if let Some(expr) = &mut condition {
        if matches!(constraint, Some(JoinConstraint::On(_))) {
            if crate::fulltext::contains(expr) && (start != 0 || end != sources.len()) {
                return Err(Error::unsupported(
                    "MATCH in nested JOIN ON is not implemented",
                ));
            }
            // A nested ON sees only its own left and right subtrees. Its synthetic
            // column offsets are local to the row produced by those subtrees.
            Binder {
                sources,
                aliases: &[],
                alias_first: false,
                tree: Some(&node),
                base: start,
                end,
            }
            .bind(expr)?;
        }
        crate::bind::validate_predicate_in(expr, Some(&schema(&sources[start..end])), context)?;
    }
    let NodeKind::Join {
        condition: slot, ..
    } = &mut node.kind
    else {
        unreachable!()
    };
    *slot = condition.map(Box::new);
    Ok(node)
}

fn source_factor(
    factor: &TableFactor,
    next: &mut usize,
    sources: &[Source],
    context: EvalContext<'_>,
) -> Result<Node> {
    if let TableFactor::NestedJoin {
        table_with_joins,
        alias: None,
    } = factor
    {
        return source_table(table_with_joins, next, sources, context);
    }
    let index = *next;
    *next += 1;
    Ok(Node {
        cascade_allowed: false,
        routed_direction_allowed: false,
        start: index,
        end: index + 1,
        width: sources[index].fields.len(),
        using: Vec::new(),
        kind: NodeKind::Leaf {
            index,
            predicate: None,
            columns: None,
            storage_projection: None,
        },
    })
}

fn source_table(
    table: &TableWithJoins,
    next: &mut usize,
    sources: &[Source],
    context: EvalContext<'_>,
) -> Result<Node> {
    let mut node = source_factor(&table.relation, next, sources, context)?;
    for join in &table.joins {
        let right = source_factor(&join.relation, next, sources, context)?;
        node = join_node(node, right, &join.join_operator, sources, context)?;
    }
    Ok(node)
}

fn source_tree(
    from: &[TableWithJoins],
    sources: &[Source],
    context: EvalContext<'_>,
) -> Result<Node> {
    let mut from = from.iter();
    let mut next = 0;
    let mut node = source_table(from.next().unwrap(), &mut next, sources, context)?;
    for item in from {
        let right = source_table(item, &mut next, sources, context)?;
        node = join_node(node, right, &JoinOperator::CrossJoin, sources, context)?;
    }
    Ok(node)
}

// Validate ON against its original subtree before flattening a restricted
// all-inner chain. Rebinding then happens in the ordinary SELECT owner.
fn normalize_inner_graph(
    query: &mut Query,
    sources: &[Source],
    context: EvalContext<'_>,
) -> Result<()> {
    let global_count = crate::sql::is_global_join_count(query);
    if context.outer.is_some()
        || (crate::aggregate::needed(query) && !global_count)
        || crate::query::has_subquery(query)
        || query.order_by.is_some()
        || query.limit.is_some()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.limit_by.is_empty()
    {
        return Ok(());
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(());
    };
    if select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
    {
        return Ok(());
    }
    let mut from = Vec::new();
    let mut on = Vec::new();
    let mut explicit = false;
    for table in &select.from {
        if !matches!(table.relation, TableFactor::Table { args: None, .. }) {
            return Ok(());
        }
        from.push(TableWithJoins {
            relation: table.relation.clone(),
            joins: vec![],
        });
        for join in &table.joins {
            let JoinOperator::Inner(JoinConstraint::On(predicate)) = &join.join_operator else {
                return Ok(());
            };
            if !matches!(join.relation, TableFactor::Table { args: None, .. }) {
                return Ok(());
            }
            explicit = true;
            on.push(predicate.clone());
            from.push(TableWithJoins {
                relation: join.relation.clone(),
                joins: vec![],
            });
        }
    }
    if from.len() < 3 || !explicit {
        return Ok(());
    }
    let field = |expr: &Expr| -> Option<&Field> {
        match crate::bind::unparenthesized(expr) {
            Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
                let source = sources.iter().find(|source| {
                    crate::schema::name_eq(&source.alias, &parts[parts.len() - 2].value)
                })?;
                let name = &parts.last()?.value;
                source
                    .fields
                    .iter()
                    .take(source.visible_fields())
                    .find(|field| crate::schema::name_eq(&field.name, name))
            }
            Expr::Identifier(name) => {
                let mut matches = sources
                    .iter()
                    .flat_map(|source| source.fields.iter().take(source.visible_fields()))
                    .filter(|field| crate::schema::name_eq(&field.name, &name.value));
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            }
            _ => None,
        }
    };
    fn safe<'a>(expr: &Expr, field: &impl Fn(&Expr) -> Option<&'a Field>) -> bool {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => safe(left, field) && safe(right, field),
            Expr::BinaryOp {
                left,
                op:
                    BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq,
                right,
            } => {
                let col = |expr: &Expr| field(expr).is_some_and(|field| field.kind.is_integer());
                let lit = |expr: &Expr| matches!(crate::bind::unparenthesized(expr), Expr::Value(Value::Number(value, _)) if value.parse::<i64>().is_ok());
                (col(left) && (col(right) || lit(right))) || (lit(left) && col(right))
            }
            _ => false,
        }
    }
    if on.iter().any(|predicate| !safe(predicate, &field))
        || select
            .selection
            .as_ref()
            .is_some_and(|predicate| !safe(predicate, &field))
    {
        return Ok(());
    }
    let wildcard = matches!(select.projection.as_slice(), [SelectItem::Wildcard(options)] if *options == WildcardAdditionalOptions::default());
    if !wildcard
        && !global_count
        && select.projection.iter().any(|item| match item {
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                field(expr).is_none()
            }
            _ => true,
        })
    {
        return Ok(());
    }
    source_tree(&select.from, sources, context)?;
    let SetExpr::Select(select) = query.body.as_mut() else {
        unreachable!()
    };
    if wildcard {
        select.projection = sources
            .iter()
            .flat_map(|source| {
                source
                    .fields
                    .iter()
                    .take(source.visible_fields())
                    .map(move |field| SelectItem::ExprWithAlias {
                        expr: Expr::CompoundIdentifier(vec![
                            Ident::with_quote('`', &source.alias),
                            Ident::with_quote('`', &field.name),
                        ]),
                        alias: Ident::with_quote('`', &field.name),
                    })
            })
            .collect();
    }
    select.from = from;
    for predicate in on {
        select.selection = Some(match select.selection.take() {
            Some(previous) => Expr::BinaryOp {
                left: Box::new(previous),
                op: BinaryOperator::And,
                right: Box::new(predicate),
            },
            None => predicate,
        });
    }
    Ok(())
}

fn reorder_comma_sources(
    query: &mut Query,
    sources: &mut Vec<Source>,
    inputs: &mut Vec<Input<'_>>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    scan_stats: &mut Vec<Option<ScanStats>>,
) -> Result<()> {
    let correlated_candidates =
        context.candidate_primary_in.is_some() || crate::query::has_subquery(query);
    let SetExpr::Select(select) = query.body.as_mut() else {
        return Ok(());
    };
    if select.from.len() < 3
        || select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        })
        || select.from.iter().any(|table| !table.joins.is_empty())
    {
        return Ok(());
    }
    let aliases = select
        .from
        .iter()
        .map(|table| match &table.relation {
            TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } => Some(
                alias
                    .as_ref()
                    .map(|alias| alias.name.value.clone())
                    .unwrap_or_else(|| name.0.last().unwrap().value.clone()),
            ),
            TableFactor::Derived {
                lateral: false,
                alias: Some(alias),
                ..
            } => Some(alias.name.value.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    let Some(aliases) = aliases else {
        return Ok(());
    };
    if aliases.iter().enumerate().any(|(index, alias)| {
        aliases[..index]
            .iter()
            .any(|previous| crate::schema::name_eq(previous, alias))
    }) {
        return Ok(());
    }
    fn column(expr: &Expr, aliases: &[String], sources: &[Source]) -> Option<ColumnRef> {
        match crate::bind::unparenthesized(expr) {
            Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
                let source = aliases.iter().position(|alias| {
                    crate::schema::name_eq(alias, &parts[parts.len() - 2].value)
                })?;
                let field = sources[source]
                    .fields
                    .iter()
                    .take(sources[source].visible_fields())
                    .position(|field| {
                        crate::schema::name_eq(&field.name, &parts.last().unwrap().value)
                    })?;
                Some(ColumnRef { source, field })
            }
            Expr::Identifier(column) => {
                let mut matches = sources.iter().enumerate().flat_map(|(source, item)| {
                    item.fields
                        .iter()
                        .take(item.visible_fields())
                        .enumerate()
                        .filter(|(_, field)| crate::schema::name_eq(&field.name, &column.value))
                        .map(move |(field, _)| ColumnRef { source, field })
                });
                let found = matches.next()?;
                matches.next().is_none().then_some(found)
            }
            _ => None,
        }
    }
    fn source(expr: &Expr, aliases: &[String], sources: &[Source]) -> Option<usize> {
        column(expr, aliases, sources).map(|column| column.source)
    }
    fn collect_keys(
        expr: &Expr,
        aliases: &[String],
        sources: &[Source],
        keys: &mut Vec<(ColumnRef, ColumnRef)>,
    ) {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                collect_keys(left, aliases, sources, keys);
                collect_keys(right, aliases, sources, keys);
            }
            Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } => {
                if let (Some(left), Some(right)) = (
                    column(left, aliases, sources),
                    column(right, aliases, sources),
                ) && left.source != right.source
                {
                    keys.push((left, right));
                }
            }
            _ => {}
        }
    }
    fn mask(expr: &Expr, aliases: &[String], sources: &[Source]) -> Option<u64> {
        struct Columns<'a> {
            aliases: &'a [String],
            sources: &'a [Source],
            mask: u64,
            valid: bool,
        }
        impl Visitor for Columns<'_> {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                if matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                    if let Some(index) = source(expr, self.aliases, self.sources) {
                        self.mask |= 1u64 << index;
                    } else {
                        self.valid = false;
                    }
                }
                ControlFlow::Continue(())
            }
        }
        let mut columns = Columns {
            aliases,
            sources,
            mask: 0,
            valid: true,
        };
        let _ = expr.visit(&mut columns);
        columns.valid.then_some(columns.mask)
    }
    fn and_branches<'a>(expr: &'a Expr, output: &mut Vec<&'a Expr>) {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                and_branches(left, output);
                and_branches(right, output);
            }
            expr => output.push(expr),
        }
    }
    fn or_branches<'a>(expr: &'a Expr, output: &mut Vec<&'a Expr>) {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::Or,
                right,
            } => {
                or_branches(left, output);
                or_branches(right, output);
            }
            expr => output.push(expr),
        }
    }
    let mut keys = Vec::new();
    if let Some(selection) = &select.selection {
        collect_keys(selection, &aliases, sources, &mut keys);
    }
    if keys.is_empty() {
        return Ok(());
    }
    let edges: Vec<_> = keys.iter().map(|(l, r)| (l.source, r.source)).collect();
    let primary_edges: Vec<_> = keys
        .iter()
        .flat_map(|&(left, right)| [(left, right), (right, left)])
        .filter(|(target, _)| sources[target.source].primary.first() == Some(&target.field))
        .map(|(target, probe)| (target.source, probe.source))
        .collect();
    let mut scores = vec![0usize; sources.len()];
    let mut predicates = Vec::new();
    if let Some(selection) = &select.selection {
        and_branches(selection, &mut predicates);
    }
    for predicate in predicates {
        if mask(predicate, &aliases, sources).is_some_and(|mask| mask.count_ones() == 1) {
            let index = mask(predicate, &aliases, sources).unwrap().trailing_zeros() as usize;
            scores[index] = scores[index].max(1);
        }
        let mut alternatives = Vec::new();
        or_branches(predicate, &mut alternatives);
        if alternatives.len() < 2 {
            continue;
        }
        let branches = alternatives
            .into_iter()
            .map(|alternative| {
                let mut predicates = Vec::new();
                and_branches(alternative, &mut predicates);
                predicates
            })
            .collect::<Vec<_>>();
        for (index, score) in scores.iter_mut().enumerate() {
            let source = 1u64 << index;
            if branches.iter().all(|branch| {
                branch
                    .iter()
                    .any(|predicate| mask(predicate, &aliases, sources) == Some(source))
            }) {
                *score = 2;
            }
        }
    }
    for (index, input) in inputs.iter().enumerate() {
        if let Input::Stored(name, _) = input {
            scan_stats[index] = Some(stored_stats(view, context, name, cancel)?);
        }
    }
    let graph_order = (|| -> Result<Option<Vec<usize>>> {
        if correlated_candidates
            || context.join_reorder_forbidden
            || !matches!(view, View::Read(..))
        {
            return Ok(None);
        }
        // MO's fallback selectivities model ordinary local filters. An
        // unrecognized residual can still be evaluated by the normal binder.
        let mut selectivities = scores
            .iter()
            .map(|&score| if score == 2 { 0.1 } else { 1.0 })
            .collect::<Vec<_>>();
        let mut predicates = Vec::new();
        and_branches(
            select.selection.as_ref().expect("join selection"),
            &mut predicates,
        );
        for predicate in predicates {
            let Some(mask) =
                mask(predicate, &aliases, sources).filter(|mask| mask.count_ones() == 1)
            else {
                continue;
            };
            let index = mask.trailing_zeros() as usize;
            let estimate = match crate::bind::unparenthesized(predicate) {
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Eq,
                    right,
                } if column(left, &aliases, sources).is_some()
                    != column(right, &aliases, sources).is_some() =>
                {
                    0.01
                }
                Expr::BinaryOp {
                    op: BinaryOperator::NotEq,
                    ..
                } => 0.9,
                Expr::BinaryOp {
                    op:
                        BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq,
                    ..
                }
                | Expr::Between { negated: false, .. } => 0.1,
                _ => continue,
            };
            selectivities[index] = planner::and_selectivity(selectivities[index], estimate);
        }
        let mut estimates = Vec::with_capacity(inputs.len());
        for ((input, stats), selectivity) in inputs.iter().zip(scan_stats.iter()).zip(selectivities)
        {
            let (Input::Stored(name, false), Some(stats)) = (input, stats) else {
                return Ok(None);
            };
            let rows = if stats.complete {
                stats.rows
            } else if let Some(cold) = view.join_cold_rows_hint(name, cancel)? {
                cold.max(stats.rows)
            } else {
                return Ok(None);
            };
            estimates.push(planner::Estimate { rows, selectivity });
        }
        let mut ndv = HashMap::new();
        let mut graph = Vec::with_capacity(keys.len());
        for (left, right) in keys.iter().copied() {
            let left_source = &sources[left.source];
            let right_source = &sources[right.source];
            if !hash_compatible(
                &left_source.fields[left.field].kind,
                &right_source.fields[right.field].kind,
            ) {
                return Ok(None);
            }
            let unique = |key: ColumnRef, source: &Source| source.primary == [key.field];
            let default_domain = estimates[left.source]
                .rows
                .max(estimates[right.source].rows);
            let domain = match (unique(left, left_source), unique(right, right_source)) {
                // A full primary key prevents fan-out on the opposite side.
                (true, true) => default_domain,
                (true, false) => estimates[left.source].rows,
                (false, true) => estimates[right.source].rows,
                (false, false)
                    if left_source.fields[left.field].kind.is_integer()
                        && right_source.fields[right.field].kind.is_integer()
                        && [left, right].iter().all(|key| {
                            scan_stats[key.source].is_some_and(|stats| stats.complete)
                        }) =>
                {
                    let mut distinct = [None; 2];
                    for (side, key) in [left, right].into_iter().enumerate() {
                        let entry = ndv.entry((key.source, key.field));
                        distinct[side] = match entry {
                            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                let Input::Stored(name, false) = &inputs[key.source] else {
                                    unreachable!()
                                };
                                let mut projection = vec![false; sources[key.source].fields.len()];
                                projection[key.field] = true;
                                *entry.insert(
                                    complete_key_ndv(
                                        view,
                                        name,
                                        scan_stats[key.source],
                                        &[key.field],
                                        &projection,
                                        cancel,
                                    )?
                                    .map(|(_, count)| count as u64),
                                )
                            }
                        };
                    }
                    distinct[0]
                        .zip(distinct[1])
                        .map_or(1, |(left, right)| left.max(right))
                }
                // Without statistics or a uniqueness proof, the join may
                // fan out to the Cartesian product. Keep that risk in the cost.
                (false, false) => 1,
            };
            graph.push(planner::Edge {
                left: left.source,
                right: right.source,
                selectivity: 1.0 / domain.max(1) as f64,
            });
        }
        Ok(Some(planner::order(&estimates, &graph)))
    })()?;
    let cost = |index: usize| -> Option<Reverse<u64>> {
        scan_stats[index]
            .filter(|stats| stats.complete)
            .map(|stats| Reverse(stats.bytes))
    };
    let degrees = (0..sources.len())
        .map(|index| {
            edges
                .iter()
                .filter(|(left, right)| *left == index || *right == index)
                .count()
        })
        .collect::<Vec<_>>();
    let primary_order = |first: usize| {
        let mut order = vec![first];
        while order.len() < aliases.len() {
            let mut next = Option::<(usize, (usize, usize, usize))>::None;
            for candidate in 0..aliases.len() {
                if order.contains(&candidate) {
                    continue;
                }
                let connections = edges
                    .iter()
                    .filter(|(left, right)| {
                        (*left == candidate && order.contains(right))
                            || (*right == candidate && order.contains(left))
                    })
                    .count();
                let primary_connections = primary_edges
                    .iter()
                    .filter(|(target, probe)| *target == candidate && order.contains(probe))
                    .count();
                if primary_connections == 0 {
                    continue;
                }
                let priority = (primary_connections, connections, scores[candidate]);
                if next.is_none_or(|(best, best_priority)| {
                    let ordering = match (cost(candidate), cost(best)) {
                        (Some(candidate_cost), Some(best_cost)) => scores[candidate]
                            .cmp(&scores[best])
                            .then_with(|| candidate_cost.cmp(&best_cost))
                            .then_with(|| primary_connections.cmp(&best_priority.0))
                            .then_with(|| connections.cmp(&best_priority.1))
                            .then_with(|| degrees[candidate].cmp(&degrees[best])),
                        _ => priority
                            .cmp(&best_priority)
                            .then_with(|| degrees[candidate].cmp(&degrees[best])),
                    };
                    ordering == Ordering::Greater
                }) {
                    next = Some((candidate, priority));
                }
            }
            order.push(next?.0);
        }
        Some(order)
    };
    let mut order: Option<Vec<usize>> = None;
    for first in (0..aliases.len()).filter(|_| graph_order.is_none()) {
        if let Some(candidate) = primary_order(first)
            && order.as_ref().is_none_or(|best| {
                scores[first]
                    .cmp(&scores[best[0]])
                    .then_with(|| cost(first).cmp(&cost(best[0])))
                    .then_with(|| degrees[first].cmp(&degrees[best[0]]))
                    == Ordering::Greater
            })
        {
            order = Some(candidate);
        }
    }
    // A complete primary-lookup chain can start with a large unfiltered scan.
    // Let the connected hash fallback start at a locally filtered source when
    // the chain cannot do so; its actual build remains subject to the budget.
    let prefer_filtered = order.as_ref().is_some_and(|candidate| {
        let first = candidate[0];
        (scores[first] == 0
            && scores.iter().any(|&score| score > 0)
            && !scores.iter().enumerate().any(|(index, &score)| {
                score > 0 && scan_stats[index].is_some_and(|stats| stats.complete)
            }))
            || (correlated_candidates
                && scan_stats[first].is_some_and(|stats| !stats.complete)
                && scores.iter().enumerate().any(|(index, &score)| {
                    score > 0
                        && scan_stats[index]
                            .is_some_and(|stats| stats.complete && stats.rows <= 256)
                }))
    });
    if prefer_filtered {
        order = None;
    }
    let order = graph_order.or(order).unwrap_or_else(|| {
        // No costed or complete primary lookup order exists. Retain the bounded hash
        // fallback and its filtered-small-first ordering.
        let mut first = 0usize;
        if prefer_filtered
            || scan_stats
                .iter()
                .all(|stats| stats.is_some_and(|stats| stats.complete))
        {
            for candidate in 1..aliases.len() {
                let ordering = scores[candidate]
                    .cmp(&scores[first])
                    .then_with(|| cost(candidate).cmp(&cost(first)))
                    .then_with(|| degrees[candidate].cmp(&degrees[first]));
                if ordering == Ordering::Greater {
                    first = candidate;
                }
            }
        }
        let mut order = vec![first];
        while order.len() < aliases.len() {
            let mut next = Option::<(usize, (usize, usize))>::None;
            for candidate in 0..aliases.len() {
                if order.contains(&candidate) {
                    continue;
                }
                let connections = edges
                    .iter()
                    .filter(|(left, right)| {
                        (*left == candidate && order.contains(right))
                            || (*right == candidate && order.contains(left))
                    })
                    .count();
                if connections == 0 && next.is_some() {
                    continue;
                }
                let priority = (connections, scores[candidate]);
                if next.is_none_or(|(best, best_priority)| {
                    let ordering = match (cost(candidate), cost(best)) {
                        (Some(candidate_cost), Some(best_cost)) => (connections > 0)
                            .cmp(&(best_priority.0 > 0))
                            .then_with(|| scores[candidate].cmp(&scores[best]))
                            .then_with(|| candidate_cost.cmp(&best_cost))
                            .then_with(|| connections.cmp(&best_priority.0))
                            .then_with(|| degrees[candidate].cmp(&degrees[best])),
                        _ => priority
                            .cmp(&best_priority)
                            .then_with(|| degrees[candidate].cmp(&degrees[best])),
                    };
                    ordering == Ordering::Greater
                }) {
                    next = Some((candidate, priority));
                }
            }
            order.push(next.expect("a remaining source").0);
        }
        order
    });
    if order.iter().copied().eq(0..aliases.len()) {
        return Ok(());
    }
    let original = std::mem::take(&mut select.from);
    select.from = order.iter().map(|index| original[*index].clone()).collect();
    let mut original_sources = std::mem::take(sources)
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    *sources = order
        .iter()
        .map(|index| original_sources[*index].take().unwrap())
        .collect();
    let mut original_inputs = std::mem::take(inputs)
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    *inputs = order
        .iter()
        .map(|index| original_inputs[*index].take().unwrap())
        .collect();
    let original_stats = std::mem::take(scan_stats);
    *scan_stats = order.iter().map(|index| original_stats[*index]).collect();
    Ok(())
}

fn unfold_star(
    node: &Node,
    sources: &[Source],
    visited: &mut Vec<String>,
    projection: &mut Vec<SelectItem>,
) {
    if let NodeKind::Leaf { index, .. } = &node.kind {
        for (field_index, field) in sources[*index]
            .fields
            .iter()
            .take(sources[*index].visible_fields())
            .enumerate()
        {
            if visited
                .iter()
                .any(|name| crate::schema::name_eq(name, &field.name))
            {
                continue;
            }
            projection.push(SelectItem::ExprWithAlias {
                expr: bound_column(
                    ColumnRef {
                        source: *index,
                        field: field_index,
                    },
                    sources,
                    0,
                ),
                alias: Ident::with_quote('`', &field.name),
            });
        }
        return;
    }
    let NodeKind::Join { left, right, .. } = &node.kind else {
        unreachable!()
    };
    let mut handled = 0;
    for using in &node.using {
        if visited
            .iter()
            .any(|name| crate::schema::name_eq(name, &using.name))
        {
            continue;
        }
        visited.push(using.name.clone());
        handled += 1;
        projection.push(SelectItem::ExprWithAlias {
            expr: using_expr(&using.arms, sources, 0),
            alias: Ident::with_quote('`', &using.name),
        });
    }
    unfold_star(left, sources, visited, projection);
    unfold_star(right, sources, visited, projection);
    for _ in 0..handled {
        visited.pop();
    }
}

pub(crate) fn row_cell_payload(cell: &Cell) -> usize {
    match cell {
        Cell::Decimal(s)
        | Cell::Date(s)
        | Cell::DateTime(s)
        | Cell::Timestamp(s)
        | Cell::Json(s)
        | Cell::Text(s) => s.len(),
        Cell::Vector(v) => v.len().saturating_mul(4),
        Cell::Vector64(v) => v.len().saturating_mul(8),
        Cell::Binary(v) => v.len(),
        _ => 0,
    }
}

pub(crate) fn row_size(row: &Row) -> usize {
    let payload: usize = row.iter().map(row_cell_payload).sum();
    std::mem::size_of::<Row>()
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(payload)
}
fn push(rows: &mut Vec<Row>, row: Row, bytes: &mut usize) -> Result<()> {
    *bytes = bytes.saturating_add(row_size(&row));
    if *bytes > MAX_RESULT {
        return Err(Error::resource("join intermediate exceeds 4 MiB"));
    }
    rows.push(row);
    Ok(())
}

// Reserve conservatively for hash-map growth, grouped row indexes and owned
// equality keys, including duplicate keys. This also covers Vec capacity growth.
fn hash_row_charge(row: &Row, columns: &[usize]) -> usize {
    let key_payload = columns.iter().fold(0usize, |sum, &column| {
        sum.saturating_add(crate::aggregate::payload(&row[column]))
            .saturating_add(std::mem::size_of::<crate::keys::EqualityKey>())
    });
    let spare_cells = row.capacity().saturating_sub(row.len()) * std::mem::size_of::<Cell>();
    let spare_payload = row.iter().fold(0usize, |sum, cell| {
        let extra = match cell {
            Cell::Decimal(v)
            | Cell::Date(v)
            | Cell::DateTime(v)
            | Cell::Timestamp(v)
            | Cell::Json(v)
            | Cell::Text(v) => v.capacity().saturating_sub(v.len()),
            Cell::Binary(v) => v.capacity().saturating_sub(v.len()),
            Cell::Vector(v) => v.capacity().saturating_sub(v.len()).saturating_mul(4),
            Cell::Vector64(v) => v.capacity().saturating_sub(v.len()).saturating_mul(8),
            _ => 0,
        };
        sum.saturating_add(extra)
    });
    row_size(row)
        .saturating_add(spare_cells)
        .saturating_add(spare_payload)
        .saturating_add(4 * std::mem::size_of::<Row>())
        .saturating_add(4 * (std::mem::size_of::<HashKey>() + std::mem::size_of::<usize>()))
        .saturating_add(4 * std::mem::size_of::<Vec<usize>>())
        .saturating_add(4 * std::mem::size_of::<usize>())
        .saturating_add(key_payload)
}
enum Input<'a> {
    Stored(String, bool),
    Derived(&'a Query, Option<crate::cte_diagnostics::Reference>),
    View(Box<Query>),
    Generated(Option<crate::series::Plan>),
    Applied(crate::series::Source<'a>),
}

pub(crate) type DerivedExecutor<'a> =
    dyn Fn(&Query, bool, usize, Option<&mut RowSink<'_>>) -> Result<(Reply, Schema)> + 'a;
pub(crate) type SystemExecutor<'a> = dyn Fn(&str) -> Result<Option<Vec<(String, Row)>>> + 'a;

fn scan_with(
    view: &View<'_>,
    input: &Input<'_>,
    projection: Option<&[bool]>,
    cancel: &AtomicBool,
    (depth, execute_derived, lock_trace): (
        usize,
        Option<&DerivedExecutor<'_>>,
        Option<&crate::row_identity::Trace>,
    ),
    execute_system: &SystemExecutor<'_>,
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    if let Input::Generated(plan) = input {
        let mut completed = true;
        plan.as_ref()
            .expect("generated scan during preparation")
            .for_each(cancel, &mut |row| {
                if emit(row)? {
                    return Ok(true);
                }
                completed = false;
                Ok(false)
            })?;
        return Ok(completed);
    }
    match input {
        Input::Stored(name, include_key) => {
            let lock_source = lock_trace
                .map(|trace| crate::query::lock_source(trace, view, name))
                .transpose()?;
            if let Some(rows) = execute_system(name)? {
                for (key, mut row) in rows {
                    check_cancel(cancel)?;
                    if *include_key {
                        row.push(Cell::Text(key));
                    }
                    if !emit((String::new(), row))? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            let mut completed = true;
            if !include_key && matches!(view, View::Read(..)) {
                view.scan_rows_values(
                    name,
                    cancel,
                    crate::storage::RowScan {
                        projection,
                        ..Default::default()
                    },
                    None,
                    &mut |row| {
                        completed = emit((String::new(), row))?;
                        Ok(completed)
                    },
                )?;
                return Ok(completed);
            }
            view.for_each_row(name, cancel, None, None, projection, &mut |(
                key,
                mut row,
            )| {
                if let (Some(trace), Some(id)) = (lock_trace, lock_source) {
                    row.push(Cell::Text(trace.key(id, &key)?));
                } else if *include_key {
                    row.push(Cell::Text(key));
                }
                if emit((String::new(), row))? {
                    Ok(true)
                } else {
                    completed = false;
                    Ok(false)
                }
            })?;
            Ok(completed)
        }
        Input::Derived(..) | Input::View(..) => {
            let query = match input {
                Input::Derived(query, _) => *query,
                Input::View(query) => query.as_ref(),
                _ => unreachable!(),
            };
            let mut completed = true;
            let mut inner_sink = |row| {
                if emit((String::new(), row))? {
                    Ok(true)
                } else {
                    completed = false;
                    Ok(false)
                }
            };
            let _reference = crate::cte_diagnostics::enter(match input {
                Input::Derived(_, reference) => *reference,
                _ => None,
            });
            execute_derived.ok_or_else(|| bad("derived source execution is unavailable"))?(
                query,
                false,
                depth + 1,
                Some(&mut inner_sink),
            )?;
            Ok(completed)
        }
        Input::Generated(_) => unreachable!(),
        Input::Applied(_) => Err(bad("correlated source requires its left row")),
    }
}

fn scan_join_leaf(
    view: &View<'_>,
    name: &str,
    cancel: &AtomicBool,
    options: crate::storage::RowScan<'_>,
    prefilter: Option<crate::storage::ScanPrefilter<'_>>,
    values_only: bool,
    emit: &mut RowVisitor<'_>,
) -> Result<()> {
    if values_only && matches!(view, View::Read(..)) {
        view.scan_rows_values(name, cancel, options, prefilter, &mut |row| {
            emit((String::new(), row))
        })
    } else {
        view.scan_rows(name, cancel, options, prefilter, emit)
    }
}

fn scan(
    view: &View<'_>,
    input: &Input<'_>,
    cancel: &AtomicBool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
) -> Result<Vec<Row>> {
    let mut result = Vec::new();
    let mut bytes = 0;
    scan_with(
        view,
        input,
        None,
        cancel,
        (depth, execute_derived, None),
        execute_system,
        &mut |(_, row)| {
            push(&mut result, row, &mut bytes)?;
            Ok(true)
        },
    )?;
    Ok(result)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HashKind {
    Signed,
    Unsigned,
    Float,
    Date,
    DateTime,
    Timestamp,
    Time,
    Text,
    Binary,
}

fn hash_kind(kind: &Kind) -> Option<HashKind> {
    match kind {
        Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => Some(HashKind::Signed),
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64 => {
            Some(HashKind::Unsigned)
        }
        Kind::Float | Kind::Float32 => Some(HashKind::Float),
        Kind::Date => Some(HashKind::Date),
        Kind::DateTime(_) => Some(HashKind::DateTime),
        Kind::Timestamp(_) => Some(HashKind::Timestamp),
        Kind::Time(_) => Some(HashKind::Time),
        kind if kind.is_text() => Some(HashKind::Text),
        kind if kind.is_binary() => Some(HashKind::Binary),
        _ => None,
    }
}

pub(crate) fn hash_compatible(left: &Kind, right: &Kind) -> bool {
    // BIGINT UNSIGNED is represented as UInt, while narrower unsigned
    // integers use Int. Their typed hash and primary keys are not identical.
    if (matches!(left, Kind::Uint64) && right.is_integer() && !matches!(right, Kind::Uint64))
        || (matches!(right, Kind::Uint64) && left.is_integer() && !matches!(left, Kind::Uint64))
    {
        return false;
    }
    let (Some(left_family), Some(right_family)) = (hash_kind(left), hash_kind(right)) else {
        return false;
    };
    if matches!(
        left_family,
        HashKind::DateTime | HashKind::Timestamp | HashKind::Time
    ) {
        left == right
    } else {
        left_family == right_family
    }
}

#[derive(Default)]
struct HashPlan {
    left: Vec<usize>,
    right: Vec<usize>,
}

fn joined_column(expr: &Expr) -> Option<usize> {
    let Expr::Identifier(name) = expr else {
        return None;
    };
    name.value.strip_prefix("__mors_join_")?.parse().ok()
}

fn predicate_sources(
    expr: &Expr,
    sources: &[Source],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Option<u64>> {
    struct Columns<'a> {
        sources: &'a [Source],
        schema: &'a Schema,
        context: EvalContext<'a>,
        independent_queries: usize,
        mask: u64,
        valid: bool,
        error: Option<Error>,
    }
    impl Visitor for Columns<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if self.independent_queries > 0 {
                self.independent_queries += 1;
                return ControlFlow::Continue(());
            }
            let Some(subqueries) = self.context.subqueries else {
                self.valid = false;
                return ControlFlow::Continue(());
            };
            match subqueries.is_correlated(query, self.context, Some(self.schema)) {
                Ok(false) => self.independent_queries = 1,
                Ok(true) => self.valid = false,
                Err(error) => {
                    self.valid = false;
                    if self.error.is_none() {
                        self.error = Some(error);
                    }
                }
            }
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.independent_queries = self.independent_queries.saturating_sub(1);
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.independent_queries > 0 {
                return ControlFlow::Continue(());
            }
            match expr {
                // MATCH columns are Idents inside the expression, not visited
                // as column expressions. Its candidate owner handles leaf
                // filtering; keep the complete predicate at the JOIN scope.
                Expr::MatchAgainst { .. } => self.valid = false,
                Expr::Identifier(name) => {
                    if let Some(column) = joined_column(expr) {
                        let mut offset = 0;
                        for (index, source) in self.sources.iter().enumerate() {
                            if column < offset + source.fields.len() {
                                self.mask |= 1u64 << index;
                                break;
                            }
                            offset += source.fields.len();
                        }
                    } else if name.quote_style.is_some() {
                        self.valid = false;
                    }
                }
                // Qualified outer columns are constant for one correlated
                // execution. Binding remains responsible for rejecting an
                // unresolved qualifier; only local synthetic columns affect
                // the source mask.
                Expr::CompoundIdentifier(_) => {}
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    let mut columns = Columns {
        sources,
        schema,
        context,
        independent_queries: 0,
        mask: 0,
        valid: true,
        error: None,
    };
    let _ = expr.visit(&mut columns);
    if let Some(error) = columns.error {
        return Err(error);
    }
    Ok(columns.valid.then_some(columns.mask))
}

fn append_predicate(slot: &mut Option<Box<Expr>>, expr: Expr) {
    let right = Box::new(expr);
    *slot = Some(match slot.take() {
        Some(left) => Box::new(Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        }),
        None => right,
    });
}

fn local_predicate(expr: &Expr, sources: &[Source], start: usize) -> Expr {
    struct Rebase(usize);
    impl VisitorMut for Rebase {
        type Break = ();
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            if let Some(index) = joined_column(expr) {
                let Expr::Identifier(name) = expr else {
                    unreachable!()
                };
                *name = Ident::new(format!("__mors_join_{}", index - self.0));
            }
            ControlFlow::Continue(())
        }
    }
    let base = sources[..start]
        .iter()
        .map(|source| source.fields.len())
        .sum();
    let mut local = expr.clone();
    let _ = VisitMut::visit(&mut local, &mut Rebase(base));
    local
}

fn source_mask(node: &Node) -> u64 {
    ((1u64 << (node.end - node.start)) - 1) << node.start
}

fn push_inner_predicate(
    node: &mut Node,
    expr: &Expr,
    sources: &[Source],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<bool> {
    let Some(mask) = predicate_sources(expr, sources, schema, context)? else {
        return Ok(false);
    };
    if mask == 0 || mask & !source_mask(node) != 0 {
        return Ok(false);
    }
    match &mut node.kind {
        NodeKind::Leaf {
            index, predicate, ..
        } if mask == 1u64 << *index => {
            append_predicate(predicate, local_predicate(expr, sources, *index));
            Ok(true)
        }
        NodeKind::Join {
            left,
            right,
            mode: Mode::Inner,
            condition,
        } => {
            if push_inner_predicate(left, expr, sources, schema, context)?
                || push_inner_predicate(right, expr, sources, schema, context)?
            {
                return Ok(true);
            }
            if mask & source_mask(left) == 0 || mask & source_mask(right) == 0 {
                return Ok(false);
            }
            append_predicate(condition, local_predicate(expr, sources, node.start));
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn inner_only(node: &Node) -> bool {
    match &node.kind {
        NodeKind::Leaf { .. } => true,
        NodeKind::Join {
            left,
            right,
            mode: Mode::Inner,
            ..
        } => inner_only(left) && inner_only(right),
        _ => false,
    }
}

fn conjuncts<'a>(expr: &'a Expr, result: &mut Vec<&'a Expr>) {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            conjuncts(left, result);
            conjuncts(right, result);
        }
        expr => result.push(expr),
    }
}

fn disjuncts<'a>(expr: &'a Expr, result: &mut Vec<&'a Expr>) {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or,
            right,
        } => {
            disjuncts(left, result);
            disjuncts(right, result);
        }
        expr => result.push(expr),
    }
}

fn push_or_predicates(
    tree: &mut Node,
    expr: &Expr,
    sources: &[Source],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<()> {
    if !matches!(
        crate::bind::unparenthesized(expr),
        Expr::BinaryOp {
            op: BinaryOperator::Or,
            ..
        }
    ) || predicate_sources(expr, sources, schema, context)?
        .is_some_and(|mask| mask.count_ones() <= 1)
    {
        return Ok(());
    }
    let mut alternatives = Vec::new();
    disjuncts(expr, &mut alternatives);
    let branches = alternatives
        .into_iter()
        .map(|alternative| {
            let mut predicates = Vec::new();
            conjuncts(alternative, &mut predicates);
            predicates
        })
        .collect::<Vec<_>>();
    for index in 0..sources.len() {
        let source = 1u64 << index;
        let mut necessary = None;
        for branch in &branches {
            let mut local = None;
            for predicate in branch {
                if predicate_sources(predicate, sources, schema, context)? == Some(source) {
                    append_predicate(&mut local, (*predicate).clone());
                }
            }
            let Some(local) = local else {
                necessary = None;
                break;
            };
            necessary = Some(match necessary.take() {
                Some(left) => Box::new(Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Or,
                    right: local,
                }),
                None => local,
            });
        }
        if let Some(necessary) = necessary {
            push_inner_predicate(tree, &necessary, sources, schema, context)?;
        }
    }
    Ok(())
}

fn push_inner_selection(
    tree: &mut Node,
    selection: Option<&Expr>,
    sources: &[Source],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<()> {
    if !inner_only(tree) {
        return Ok(());
    }
    let mut predicates = Vec::new();
    if let Some(selection) = selection {
        conjuncts(selection, &mut predicates);
    }
    for predicate in predicates {
        push_inner_predicate(tree, predicate, sources, schema, context)?;
        push_or_predicates(tree, predicate, sources, schema, context)?;
    }
    Ok(())
}

fn correlation_filter(
    table: &TableWithJoins,
    source: &Source,
    predicate: &Expr,
) -> Option<Rc<Query>> {
    if !matches!(table.relation, TableFactor::Table { args: None, .. }) {
        return None;
    }
    struct Local {
        width: usize,
    }
    impl Visitor for Local {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            let valid = match expr {
                Expr::Identifier(_) => {
                    joined_column(expr).is_some_and(|column| column < self.width)
                }
                Expr::CompoundIdentifier(_)
                | Expr::Subquery(_)
                | Expr::Exists { .. }
                | Expr::InSubquery { .. }
                | Expr::AnyOp { .. }
                | Expr::AllOp { .. } => false,
                _ => true,
            };
            if valid {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        }
    }
    if predicate
        .visit(&mut Local {
            width: source.fields.len(),
        })
        .is_break()
    {
        return None;
    }
    struct Rebase<'a>(&'a [Field]);
    impl VisitorMut for Rebase<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            if let Some(column) = joined_column(expr) {
                let Expr::Identifier(name) = expr else {
                    unreachable!()
                };
                *name = Ident::with_quote('`', &self.0[column].name);
            }
            ControlFlow::Continue(())
        }
    }
    let mut predicate = predicate.clone();
    let _ = VisitMut::visit(&mut predicate, &mut Rebase(&source.fields));
    let mut select = crate::sql::empty_select();
    select.projection = vec![SelectItem::Wildcard(WildcardAdditionalOptions::default())];
    select.from = vec![table.clone()];
    select.selection = Some(predicate);
    Some(Rc::new(crate::sql::bare_query(SetExpr::Select(Box::new(
        select,
    )))))
}

fn attach_correlation_filters(
    node: &Node,
    inputs: &[Input<'_>],
    tables: &[TableWithJoins],
    sources: &[Source],
    columns: &mut [OuterColumn],
) {
    match &node.kind {
        NodeKind::Leaf {
            index,
            predicate: Some(predicate),
            ..
        } => {
            if !matches!(inputs.get(*index), Some(Input::Stored(_, false))) {
                return;
            }
            let Some(filter) = tables
                .get(*index)
                .zip(sources.get(*index))
                .and_then(|(table, source)| correlation_filter(table, source, predicate))
            else {
                return;
            };
            let source = &sources[*index];
            let base = sources[..*index]
                .iter()
                .map(|source| source.fields.len())
                .sum::<usize>();
            for column in columns
                .iter_mut()
                .filter(|column| (base..base + source.fields.len()).contains(&column.index))
            {
                column.correlation_filter = Some(filter.clone());
            }
        }
        NodeKind::Join { left, right, .. } => {
            attach_correlation_filters(left, inputs, tables, sources, columns);
            attach_correlation_filters(right, inputs, tables, sources, columns);
        }
        NodeKind::Leaf { .. } => {}
    }
}

// A second pass over an inner join can supply a superset of its eventual
// correlated probes. Only copy simple deterministic conjuncts; the original
// predicate remains responsible for deciding which rows are returned.
fn join_correlation_filter(query: &Query, inputs: &[Input<'_>]) -> Option<Rc<Query>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if query.with.is_some()
        || select.from.len() < 2
        || select.from.iter().any(|table| {
            !table.joins.is_empty()
                || !matches!(table.relation, TableFactor::Table { args: None, .. })
        })
        || inputs
            .iter()
            .any(|input| !matches!(input, Input::Stored(_, false)))
    {
        return None;
    }
    struct Simple;
    impl Visitor for Simple {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Identifier(_)
                | Expr::CompoundIdentifier(_)
                | Expr::Value(_)
                | Expr::Nested(_) => ControlFlow::Continue(()),
                Expr::BinaryOp {
                    op:
                        BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq,
                    ..
                } => ControlFlow::Continue(()),
                _ => ControlFlow::Break(()),
            }
        }
    }
    let mut predicates = Vec::new();
    conjuncts(select.selection.as_ref()?, &mut predicates);
    let mut selection = None;
    for predicate in predicates {
        if predicate.visit(&mut Simple).is_continue() {
            append_predicate(&mut selection, predicate.clone());
        }
    }
    let mut candidate = crate::sql::empty_select();
    candidate.from = select.from.clone();
    candidate.projection = vec![SelectItem::Wildcard(WildcardAdditionalOptions::default())];
    candidate.selection = selection.map(|expr| *expr);
    Some(Rc::new(crate::sql::bare_query(SetExpr::Select(Box::new(
        candidate,
    )))))
}

fn prune_columns(query: &mut Query, tree: &mut Node, sources: &mut [Source]) {
    fn flat(node: &Node) -> bool {
        match &node.kind {
            NodeKind::Leaf { .. } => true,
            NodeKind::Join {
                left,
                right,
                mode: Mode::Inner,
                ..
            } => flat(left) && flat(right),
            NodeKind::Join {
                left,
                right,
                mode: Mode::Left,
                ..
            } => {
                matches!(left.kind, NodeKind::Leaf { .. })
                    && matches!(right.kind, NodeKind::Leaf { .. })
            }
            _ => false,
        }
    }
    if !flat(tree) {
        return;
    }

    let old_offsets = sources
        .iter()
        .scan(0usize, |offset, source| {
            let current = *offset;
            *offset += source.fields.len();
            Some(current)
        })
        .collect::<Vec<_>>();
    let mut used = vec![
        false;
        old_offsets.last().copied().unwrap_or(0)
            + sources.last().map_or(0, |source| source.fields.len())
    ];
    // Nested scopes may shadow an outer name. Marking every matching source
    // column is a safe superset and avoids decoding unrelated wide columns.
    struct Used<'a> {
        columns: &'a mut [bool],
        sources: &'a [Source],
        offsets: &'a [usize],
    }
    impl Visitor for Used<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if let Some(column) = joined_column(expr) {
                self.columns[column] = true;
                return ControlFlow::Continue(());
            }
            let (qualifier, name) = match expr {
                Expr::Identifier(name) => (None, &name.value),
                Expr::CompoundIdentifier(parts) if parts.len() >= 2 => (
                    Some(&parts[parts.len() - 2].value),
                    &parts[parts.len() - 1].value,
                ),
                _ => return ControlFlow::Continue(()),
            };
            for (index, source) in self.sources.iter().enumerate() {
                if qualifier
                    .is_some_and(|qualifier| !crate::schema::name_eq(&source.alias, qualifier))
                {
                    continue;
                }
                for (column, field) in source
                    .fields
                    .iter()
                    .take(source.visible_fields())
                    .enumerate()
                {
                    if crate::schema::name_eq(&field.name, name) {
                        self.columns[self.offsets[index] + column] = true;
                    }
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut visitor = Used {
        columns: &mut used,
        sources,
        offsets: &old_offsets,
    };
    let _ = Visit::visit(&*query, &mut visitor);
    fn tree_used(node: &Node, visitor: &mut Used<'_>) {
        match &node.kind {
            NodeKind::Leaf { predicate, .. } => {
                if let Some(predicate) = predicate {
                    let _ = predicate.visit(visitor);
                }
            }
            NodeKind::Join {
                left,
                right,
                condition,
                ..
            } => {
                tree_used(left, visitor);
                tree_used(right, visitor);
                if let Some(condition) = condition {
                    let _ = condition.visit(visitor);
                }
            }
        }
    }
    tree_used(tree, &mut visitor);
    for (source, &offset) in sources.iter().zip(&old_offsets) {
        for &primary in &source.primary {
            used[offset + primary] = true;
        }
        if source.row_key {
            used[offset + source.fields.len() - 1] = true;
        }
    }

    let old_widths = sources
        .iter()
        .map(|source| source.fields.len())
        .collect::<Vec<_>>();
    let mut global = vec![usize::MAX; used.len()];
    let mut new_offsets = Vec::with_capacity(sources.len());
    let mut projections = Vec::with_capacity(sources.len());
    let mut new_width = 0usize;
    for (index, source) in sources.iter_mut().enumerate() {
        new_offsets.push(new_width);
        let old_width = source.fields.len();
        let columns = (0..old_width)
            .filter(|column| used[old_offsets[index] + column])
            .collect::<Vec<_>>();
        for (new, &old) in columns.iter().enumerate() {
            global[old_offsets[index] + old] = new_width + new;
        }
        source.primary = source
            .primary
            .iter()
            .map(|primary| {
                columns
                    .iter()
                    .position(|column| column == primary)
                    .expect("primary columns are retained")
            })
            .collect();
        source.fields = columns
            .iter()
            .map(|&column| source.fields[column].clone())
            .collect();
        new_width += source.fields.len();
        projections.push(columns);
    }

    struct Rebase<'a> {
        global: &'a [usize],
    }
    impl VisitorMut for Rebase<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            if let Some(column) = joined_column(expr) {
                let Expr::Identifier(name) = expr else {
                    unreachable!()
                };
                *name = Ident::new(format!("__mors_join_{}", self.global[column]));
            }
            ControlFlow::Continue(())
        }
    }
    let _ = query.visit(&mut Rebase { global: &global });
    fn rebase_tree(
        node: &mut Node,
        sources: &[Source],
        old_offsets: &[usize],
        new_offsets: &[usize],
        old_widths: &[usize],
        projections: &[Vec<usize>],
        global: &[usize],
    ) {
        struct Local<'a> {
            global: &'a [usize],
            old: usize,
            new: usize,
        }
        impl VisitorMut for Local<'_> {
            type Break = ();
            fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
                if let Some(column) = joined_column(expr) {
                    let Expr::Identifier(name) = expr else {
                        unreachable!()
                    };
                    *name = Ident::new(format!(
                        "__mors_join_{}",
                        self.global[self.old + column] - self.new
                    ));
                }
                ControlFlow::Continue(())
            }
        }
        match &mut node.kind {
            NodeKind::Leaf {
                index,
                predicate,
                columns,
                storage_projection,
            } => {
                if let Some(predicate) = predicate {
                    let _ = predicate.visit(&mut Local {
                        global,
                        old: old_offsets[*index],
                        new: new_offsets[*index],
                    });
                }
                if projections[*index].len() != old_widths[*index] {
                    *columns = Some(projections[*index].clone());
                    let mut projection = vec![false; old_widths[*index]];
                    for &column in &projections[*index] {
                        projection[column] = true;
                    }
                    *storage_projection = Some(projection);
                }
                node.width = sources[*index].fields.len();
            }
            NodeKind::Join {
                left,
                right,
                condition,
                ..
            } => {
                rebase_tree(
                    left,
                    sources,
                    old_offsets,
                    new_offsets,
                    old_widths,
                    projections,
                    global,
                );
                rebase_tree(
                    right,
                    sources,
                    old_offsets,
                    new_offsets,
                    old_widths,
                    projections,
                    global,
                );
                if let Some(condition) = condition {
                    let _ = condition.visit(&mut Local {
                        global,
                        old: old_offsets[node.start],
                        new: new_offsets[node.start],
                    });
                }
                node.width = left.width + right.width;
            }
        }
        for using in &mut node.using {
            for arm in &mut using.arms {
                arm.field = global[old_offsets[arm.source] + arm.field] - new_offsets[arm.source];
            }
        }
    }
    rebase_tree(
        tree,
        sources,
        &old_offsets,
        &new_offsets,
        &old_widths,
        &projections,
        &global,
    );
}

fn collect_hash_plan(expr: &Expr, left_width: usize, schema: &Schema) -> HashPlan {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            let mut plan = collect_hash_plan(left, left_width, schema);
            let mut right = collect_hash_plan(right, left_width, schema);
            plan.left.append(&mut right.left);
            plan.right.append(&mut right.right);
            plan
        }
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or,
            right,
        } => {
            // An equality required by every OR branch is a necessary hash key.
            // The complete original condition still decides whether a pair matches.
            let left = collect_hash_plan(left, left_width, schema);
            let right = collect_hash_plan(right, left_width, schema);
            let mut plan = HashPlan::default();
            for (left, right_column) in left.left.into_iter().zip(left.right) {
                if right
                    .left
                    .iter()
                    .zip(&right.right)
                    .any(|(&candidate, &other)| candidate == left && other == right_column)
                {
                    plan.left.push(left);
                    plan.right.push(right_column);
                }
            }
            plan
        }
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } => {
            let mut plan = HashPlan::default();
            let (Some(left), Some(right)) = (joined_column(left), joined_column(right)) else {
                return plan;
            };
            let (left, right) =
                if left < left_width && (left_width..schema.fields.len()).contains(&right) {
                    (left, right - left_width)
                } else if right < left_width && (left_width..schema.fields.len()).contains(&left) {
                    (right, left - left_width)
                } else {
                    return plan;
                };
            let left_kind = &schema.fields[left].kind;
            let right_kind = &schema.fields[left_width + right].kind;
            let fixed_decimal = left_kind == right_kind
                && matches!(left_kind, Kind::Decimal(precision, _) if *precision <= 38);
            if hash_compatible(left_kind, right_kind) || fixed_decimal {
                plan.left.push(left);
                plan.right.push(right);
            }
            plan
        }
        _ => HashPlan::default(),
    }
}

fn hash_plan(condition: Option<&Expr>, left_width: usize, schema: &Schema) -> Option<HashPlan> {
    let plan = collect_hash_plan(condition?, left_width, schema);
    (!plan.left.is_empty()).then_some(plan)
}

// Only a complete, directly bound equality can replace the full ON evaluator.
fn batch_direct_integer_keys(
    condition: Option<&Expr>,
    left_width: usize,
    schema: &Schema,
    plan: &HashPlan,
    build_right: bool,
) -> Option<(usize, usize)> {
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Eq,
        right,
    } = crate::bind::unparenthesized(condition?)
    else {
        return None;
    };
    let (a, b) = (joined_column(left)?, joined_column(right)?);
    let (&l, &r) = (plan.left.first()?, plan.right.first()?);
    if plan.left.len() != 1
        || plan.right.len() != 1
        || !((a == l && b == left_width + r) || (b == l && a == left_width + r))
        || schema.fields[l].kind != schema.fields[left_width + r].kind
        || hash_kind(&schema.fields[l].kind) != Some(HashKind::Signed)
    {
        return None;
    }
    Some(if build_right { (l, r) } else { (r, l) })
}

// Match row_size after BatchValue::into_cell, without cloning borrowed text or
// building an entire probe Row. Fixed decimal/date use the original conversion.
fn batch_probe_row_charge(row: crate::batch::BatchRow<'_>, width: usize) -> Result<usize> {
    use crate::batch::BatchValue;
    let mut size = width.saturating_mul(std::mem::size_of::<Cell>());
    for column in 0..width {
        let value = row.value(column)?;
        let payload = match value {
            BatchValue::DecimalText(s)
            | BatchValue::Date(s)
            | BatchValue::DateTime(s)
            | BatchValue::Timestamp(s)
            | BatchValue::Text(s) => s.len(),
            BatchValue::Decimal(_) | BatchValue::DateDays(_) => {
                row_cell_payload(&value.into_cell())
            }
            BatchValue::Cell(cell) => row_cell_payload(cell),
            _ => 0,
        };
        size = size.saturating_add(payload);
    }
    Ok(size)
}

#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) enum HashKey {
    Scalar(crate::keys::EqualityKey),
    Row(Vec<crate::keys::EqualityKey>),
}

fn observed_probe_key<T>(key: Option<T>, event: Option<&diagnostic::Event>) -> Option<T> {
    if key.is_none()
        && let Some(event) = event
    {
        event.add("probe_null_keys_at_lookup", 1);
    }
    key
}

fn record_null_output(event: Option<&diagnostic::Event>) {
    if let Some(event) = event {
        event.add("null_extended_output_rows", 1);
        event.add("output_rows", 1);
    }
}

fn join_equality_key(cell: &Cell) -> Result<crate::keys::EqualityKey> {
    if let Cell::Decimal(value) = cell {
        let Some(mut value) = crate::decimal::FixedDecimal::parse(value) else {
            return crate::keys::equality_key(cell);
        };
        while value.scale > 0 && value.coefficient % 10 == 0 {
            value.coefficient /= 10;
            value.scale -= 1;
        }
        let Cell::Decimal(value) = value.into_cell() else {
            unreachable!();
        };
        return Ok(crate::keys::EqualityKey::Decimal(value));
    }
    crate::keys::equality_key(cell)
}

pub(crate) fn hash_key(row: &[Cell], columns: &[usize]) -> Result<Option<HashKey>> {
    if let [column] = columns {
        let cell = &row[*column];
        if *cell == Cell::Null {
            return Ok(None);
        }
        return Ok(Some(HashKey::Scalar(join_equality_key(cell)?)));
    }
    let mut key = Vec::with_capacity(columns.len());
    for &column in columns {
        let cell = &row[column];
        if *cell == Cell::Null {
            return Ok(None);
        }
        key.push(join_equality_key(cell)?);
    }
    Ok(Some(HashKey::Row(key)))
}

// Like MO's hashmap.Iterator.Find, look up a batch's key columns before
// materializing its projected rows. Keep the same equality-key representation
// as the row path, including its NULL and floating-point rules.
pub(crate) fn batch_hash_key(
    row: crate::batch::BatchRow<'_>,
    columns: &[usize],
) -> Result<Option<HashKey>> {
    if let [column] = columns {
        let value = row.value(*column)?;
        return if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(HashKey::Scalar(join_equality_key(
                &value.into_cell(),
            )?)))
        };
    }
    let mut key = Vec::with_capacity(columns.len());
    for &column in columns {
        let value = row.value(column)?;
        if value.is_null() {
            return Ok(None);
        }
        key.push(join_equality_key(&value.into_cell())?);
    }
    Ok(Some(HashKey::Row(key)))
}

// Batch execution may not reorder volatile or correlated predicates.
fn simple_batch_predicate(expr: &Expr) -> bool {
    simple_replay_predicate(expr, false)
}

fn simple_replay_predicate(expr: &Expr, typed_literals: bool) -> bool {
    struct Simple(bool);
    impl Visitor for Simple {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Identifier(_)
                | Expr::Value(_)
                | Expr::Nested(_)
                | Expr::Like { .. }
                | Expr::IsNull(_)
                | Expr::IsNotNull(_) => ControlFlow::Continue(()),
                Expr::TypedString { .. } if self.0 => ControlFlow::Continue(()),
                Expr::BinaryOp {
                    op:
                        BinaryOperator::And
                        | BinaryOperator::Or
                        | BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq,
                    ..
                } => ControlFlow::Continue(()),
                _ => ControlFlow::Break(()),
            }
        }
    }
    expr.visit(&mut Simple(typed_literals)).is_continue()
}

// Admit only already-bound DATE ranges and constant calendar arithmetic that
// the ordinary evaluator can evaluate successfully. Never evaluate arbitrary
// functions or a row-dependent interval while deciding whether to replay.
fn replay_predicate(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> bool {
    fn date_constant(expr: &Expr, context: EvalContext<'_>) -> bool {
        let expr = crate::bind::unparenthesized(expr);
        match expr {
            Expr::TypedString {
                data_type: DataType::Date,
                value,
            } => crate::date::parse(value).is_some(),
            Expr::BinaryOp {
                left,
                op: BinaryOperator::Plus | BinaryOperator::Minus,
                right,
            } => {
                let Expr::TypedString {
                    data_type: DataType::Date,
                    value,
                } = crate::bind::unparenthesized(left)
                else {
                    return false;
                };
                let Expr::Interval(interval) = crate::bind::unparenthesized(right) else {
                    return false;
                };
                let amount = crate::bind::unparenthesized(&interval.value);
                let literal = matches!(amount, Expr::Value(_))
                    || matches!(amount, Expr::UnaryOp { op: UnaryOperator::Plus | UnaryOperator::Minus, expr } if matches!(crate::bind::unparenthesized(expr), Expr::Value(_)));
                literal
                    && crate::date::parse(value).is_some()
                    && matches!(crate::expr::eval(expr, None, &[], EvalContext { evaluation_cache: None, ..context }), Ok(Cell::Date(value)) if crate::date::parse(&value).is_some())
            }
            _ => false,
        }
    }
    struct Normalize<'a, 'c> {
        schema: &'a Schema,
        context: EvalContext<'c>,
    }
    impl VisitorMut for Normalize<'_, '_> {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            if let Expr::Between {
                expr: value,
                low,
                high,
                ..
            } = expr
            {
                let safe_column = joined_column(crate::bind::unparenthesized(value))
                    .and_then(|column| self.schema.fields.get(column))
                    .is_some_and(|field| field.kind == Kind::Date);
                if !safe_column
                    || !date_constant(low, self.context)
                    || !date_constant(high, self.context)
                {
                    return ControlFlow::Break(());
                }
                *expr = Expr::Value(Value::Boolean(true));
            } else if matches!(
                expr,
                Expr::BinaryOp {
                    op: BinaryOperator::Plus | BinaryOperator::Minus,
                    ..
                }
            ) {
                if !date_constant(expr, self.context) {
                    return ControlFlow::Break(());
                }
                *expr = Expr::Value(Value::Boolean(true));
            } else if let Expr::TypedString {
                data_type: DataType::Date,
                value,
            } = expr
                && crate::date::parse(value).is_none()
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    let mut expr = expr.clone();
    VisitMut::visit(&mut expr, &mut Normalize { schema, context }).is_continue()
        && simple_replay_predicate(&expr, true)
}

// Leaf predicates address compacted join columns, whereas a storage batch
// keeps original column positions. Rebind only those positions and reuse the
// existing typed filter; unsupported expressions retain the row evaluator.
fn batch_leaf_filter(
    predicate: &Expr,
    columns: Option<&[usize]>,
    stored: &Schema,
    context: EvalContext<'_>,
) -> Option<(crate::expr::CompiledFilter, Schema)> {
    struct StorageColumns<'a>(Option<&'a [usize]>);
    impl VisitorMut for StorageColumns<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            if let Some(column) = joined_column(expr) {
                let Some(column) = self
                    .0
                    .map_or(Some(column), |columns| columns.get(column).copied())
                else {
                    return ControlFlow::Break(());
                };
                *expr = Expr::Identifier(Ident::new(format!("__mors_join_{column}")));
            }
            ControlFlow::Continue(())
        }
    }
    let mut predicate = predicate.clone();
    if VisitMut::visit(&mut predicate, &mut StorageColumns(columns)).is_break() {
        return None;
    }
    let mut storage_schema = stored.clone();
    for (index, field) in storage_schema.fields.iter_mut().enumerate() {
        field.name = format!("__mors_join_{index}");
    }
    let filter = crate::expr::CompiledFilter::compile(&predicate, Some(&storage_schema), context);
    filter.batch_support().then_some((filter, storage_schema))
}

// Buffering a child join must not reorder volatile expressions, correlated
// inputs, or derived-source evaluation relative to its consumer. Admit only
// stored INNER subtrees with simple deterministic predicates.
fn batchable_subtree(node: &Node, inputs: &[Input<'_>]) -> bool {
    match &node.kind {
        NodeKind::Leaf {
            index, predicate, ..
        } => {
            matches!(inputs[*index], Input::Stored(_, false))
                && predicate.as_deref().is_none_or(simple_batch_predicate)
        }
        NodeKind::Join {
            left,
            right,
            mode: Mode::Inner,
            condition,
        } => {
            condition.as_deref().is_none_or(simple_batch_predicate)
                && batchable_subtree(left, inputs)
                && batchable_subtree(right, inputs)
        }
        _ => false,
    }
}

fn replayable_subtree(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    view: &View<'_>,
    context: EvalContext<'_>,
    extended: bool,
) -> Result<bool> {
    fn safe(
        node: &Node,
        inputs: &[Input<'_>],
        sources: &[Source],
        context: EvalContext<'_>,
        extended: bool,
    ) -> bool {
        let predicate_safe = |p: &Expr| {
            if extended {
                replay_predicate(p, &schema(&sources[node.start..node.end]), context)
            } else {
                simple_replay_predicate(p, true)
            }
        };
        match &node.kind {
            NodeKind::Leaf {
                index, predicate, ..
            } => {
                matches!(inputs[*index], Input::Stored(_, false))
                    && predicate.as_deref().is_none_or(predicate_safe)
            }
            NodeKind::Join {
                left,
                right,
                mode: Mode::Inner,
                condition,
            } => {
                condition.as_deref().is_none_or(predicate_safe)
                    && safe(left, inputs, sources, context, extended)
                    && safe(right, inputs, sources, context, extended)
            }
            _ => false,
        }
    }
    if !safe(node, inputs, sources, context, extended) {
        return Ok(false);
    }
    for input in &inputs[node.start..node.end] {
        let Input::Stored(name, false) = input else {
            return Ok(false);
        };
        if view.temporary(name)?.is_some() || view.virtual_system_table(name)?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

// This subtree is executed once, not replayed. Limit the additional fallback
// to stored INNER trees with a pushed, independent grouped positive IN/HAVING
// predicate and otherwise simple predicates. The subquery owner checks correlation.
fn independent_in_build_subtree(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<bool> {
    fn inspect(
        node: &Node,
        inputs: &[Input<'_>],
        sources: &[Source],
        view: &View<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<bool>> {
        match &node.kind {
            NodeKind::Leaf {
                index, predicate, ..
            } => {
                let Input::Stored(name, false) = &inputs[*index] else {
                    return Ok(None);
                };
                if view.temporary(name)?.is_some() || view.virtual_system_table(name)?.is_some() {
                    return Ok(None);
                }
                let mut found = false;
                let mut parts = Vec::new();
                if let Some(predicate) = predicate.as_deref() {
                    conjuncts(predicate, &mut parts);
                }
                for part in parts {
                    if simple_replay_predicate(part, true) {
                        continue;
                    }
                    let Expr::InSubquery {
                        subquery,
                        negated: false,
                        ..
                    } = part
                    else {
                        return Ok(None);
                    };
                    let SetExpr::Select(select) = subquery.body.as_ref() else {
                        return Ok(None);
                    };
                    if select.having.is_none()
                        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if !keys.is_empty())
                        || crate::expr::CompiledFilter::independent_in_prefilter(
                            part,
                            &schema(&sources[*index..*index + 1]),
                            context,
                            None,
                        )
                        .is_none()
                    {
                        return Ok(None);
                    }
                    found = true;
                }
                Ok(Some(found))
            }
            NodeKind::Join {
                left,
                right,
                mode: Mode::Inner,
                condition,
            } => {
                if !condition
                    .as_deref()
                    .is_none_or(|p| simple_replay_predicate(p, true))
                {
                    return Ok(None);
                }
                let left = inspect(left, inputs, sources, view, context)?;
                let right = inspect(right, inputs, sources, view, context)?;
                Ok(left.zip(right).map(|(left, right)| left || right))
            }
            _ => Ok(None),
        }
    }
    Ok(inspect(node, inputs, sources, view, context)? == Some(true))
}

// This is a direction heuristic, not a bound: many-to-many joins can produce
// more than either input, and a cold directory may omit hot rows or contain
// obsolete versions. Never use it to admit memory or as exact ScanStats.
fn join_side_rows_estimate(
    node: &Node,
    inputs: &[Input<'_>],
    stats: &[Option<ScanStats>],
    view: &View<'_>,
    cancel: &AtomicBool,
) -> Result<Option<u64>> {
    match &node.kind {
        NodeKind::Leaf { index, .. } => {
            if let Some(stats) = stats[*index].filter(|s| s.complete) {
                return Ok(Some(stats.rows));
            }
            let Input::Stored(name, false) = &inputs[*index] else {
                return Ok(None);
            };
            view.join_cold_rows_hint(name, cancel)
        }
        NodeKind::Join {
            left,
            right,
            mode: Mode::Inner,
            ..
        } => {
            let l = join_side_rows_estimate(left, inputs, stats, view, cancel)?;
            let r = join_side_rows_estimate(right, inputs, stats, view, cancel)?;
            Ok(l.zip(r).map(|(l, r)| l.max(r)))
        }
        _ => Ok(None),
    }
}

// Only deterministic expressions understood by the existing batch scalar
// evaluator are admitted. EXTRACT delegates to the same temporal owner as the
// ordinary SQL projection, including NULL and the session time zone.
enum BatchProjection {
    Scalar(crate::expr::CompiledExpr),
    Extract {
        field: sqlparser::ast::DateTimeField,
        input: crate::expr::CompiledExpr,
        kind: Kind,
    },
}

impl BatchProjection {
    fn compile(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> Option<Self> {
        fn scalar(expr: &Expr) -> bool {
            match crate::bind::unparenthesized(expr) {
                Expr::Identifier(_) | Expr::Value(_) => true,
                Expr::BinaryOp {
                    left,
                    op:
                        BinaryOperator::Plus
                        | BinaryOperator::Minus
                        | BinaryOperator::Multiply
                        | BinaryOperator::Divide
                        | BinaryOperator::MyIntegerDivide
                        | BinaryOperator::Modulo,
                    right,
                } => scalar(left) && scalar(right),
                _ => false,
            }
        }
        match crate::bind::unparenthesized(expr) {
            Expr::Extract { field, expr, .. } if scalar(expr) => Some(Self::Extract {
                field: field.clone(),
                input: crate::expr::CompiledExpr::compile(expr, Some(schema), context)?,
                kind: crate::bind::validate_expr_in(expr, Some(schema), context).ok()?,
            }),
            expr if scalar(expr) => Some(Self::Scalar(crate::expr::CompiledExpr::compile(
                expr,
                Some(schema),
                context,
            )?)),
            _ => None,
        }
    }

    fn evaluate(&self, row: crate::batch::BatchRow<'_>, context: EvalContext<'_>) -> Result<Cell> {
        match self {
            Self::Scalar(expr) => Ok(expr.eval_batch(row, context)?.into_cell()),
            Self::Extract { field, input, kind } => crate::temporal_extract::evaluate(
                field,
                input.eval_batch(row, context)?.into_cell(),
                kind,
                context.time_zone,
            ),
        }
    }
}

// The input rows remain owned by the child join; key vectors are temporary.
// As in MO's hashjoin.probe, resolve a batch to matching build selections,
// then enumerate duplicates and recheck the complete ON expression.
#[allow(clippy::too_many_arguments)]
fn probe_intermediate_batch<const DIAG: bool>(
    rows: &[Row],
    schema: &Schema,
    columns: &[usize],
    table: &HashTable,
    build_rows: &[Row],
    build_right: bool,
    cancel: &AtomicBool,
    pair: &impl Fn(&Row, &Row, bool) -> Result<Option<Row>>,
    diag: &JoinDiagSlot<'_, DIAG>,
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    diag.update(|d| {
        d.probe_batches += 1;
        d.used_batch_probe = true;
    });
    let batch = crate::batch::DataBatch::from_key_rows(schema, columns, rows, cancel)?;
    let mut selections: [Option<&[usize]>; crate::batch::BATCH_ROWS] =
        [None; crate::batch::BATCH_ROWS];
    for (offset, selection) in selections[..batch.rows()].iter_mut().enumerate() {
        check_cancel(cancel)?;
        diag.update(|d| d.probe_rows_in += 1);
        if let Some(key) = observed_probe_key(
            batch_hash_key(batch.row(offset), columns)?,
            diag.observation,
        ) {
            *selection = table.get(&key).map(Vec::as_slice);
        }
    }
    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
        eprintln!("batch_join_intermediate rows={}", rows.len());
    }
    #[cfg(test)]
    BATCH_INTERMEDIATE_TRACE.with(|trace| {
        let mut trace = trace.borrow_mut();
        trace.0 += 1;
        trace.1 += rows.len();
    });
    for (probe, selection) in rows.iter().zip(&selections) {
        let Some(bucket) = selection else { continue };
        let mut any = false;
        for &index in *bucket {
            check_cancel(cancel)?;
            if let Some(event) = diag.observation {
                event.add("candidate_pairs", 1);
            }
            let (left, right) = if build_right {
                (probe, &build_rows[index])
            } else {
                (&build_rows[index], probe)
            };
            if let Some(row) = pair(left, right, false)? {
                if !any {
                    diag.update(|d| d.probe_rows_matched += 1);
                    any = true;
                }
                if !emit((String::new(), row))? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

// One group ID per distinct key and an ordered selection of build rows per
// group, matching the role of MO hashbuild's iterator IDs and GroupSels.
#[derive(Default)]
struct HashTable {
    groups: HashMap<HashKey, usize>,
    selections: Vec<Vec<usize>>,
    lifecycle: Option<diagnostic::Lifecycle>,
}
impl HashTable {
    fn get(&self, key: &HashKey) -> Option<&Vec<usize>> {
        self.groups.get(key).map(|&group| &self.selections[group])
    }
    fn contains_key(&self, key: &HashKey) -> bool {
        self.groups.contains_key(key)
    }
    fn len(&self) -> usize {
        self.groups.len()
    }
    fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
    fn keys(&self) -> impl Iterator<Item = &HashKey> {
        self.groups.keys()
    }
    fn insert(&mut self, key: HashKey, row: usize) {
        let group = *self.groups.entry(key).or_insert_with(|| {
            self.selections.push(Vec::new());
            self.selections.len() - 1
        });
        self.selections[group].push(row);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_hash(
    rows: &[Row],
    columns: &[usize],
    schema: &Schema,
    row_bytes: usize,
    batch_allowance: usize,
    cancel: &AtomicBool,
    observation: Option<&diagnostic::Event>,
    partition: Option<usize>,
) -> Result<HashTable> {
    let mut table = HashTable {
        lifecycle: diagnostic::Lifecycle::new(observation, "legacy_hash", partition),
        ..HashTable::default()
    };
    let mut bytes = 0usize;
    let mut projection = vec![false; schema.fields.len()];
    for &column in columns {
        projection[column] = true;
    }
    let allowance = batch_allowance.min(crate::batch::BATCH_BYTES);
    let use_batch = batch_probe_enabled()
        && allowance > 0
        && crate::batch::DataBatch::supports(schema, Some(&projection));
    let mut insert = |index: usize, key: Option<HashKey>| -> Result<()> {
        if let Some(event) = observation {
            event.add("hash_build_examined_rows", 1);
        }
        let Some(key) = key else {
            if let Some(event) = observation {
                event.add("hash_build_null_rows", 1);
            }
            return Ok(());
        };
        bytes = bytes
            .saturating_add(std::mem::size_of::<Vec<crate::keys::EqualityKey>>())
            .saturating_add(std::mem::size_of::<Vec<usize>>())
            .saturating_add(std::mem::size_of::<usize>());
        for &column in columns {
            bytes = bytes
                .saturating_add(std::mem::size_of::<crate::keys::EqualityKey>())
                .saturating_add(crate::aggregate::payload(&rows[index][column]));
        }
        if row_bytes.saturating_add(bytes) > MAX_JOIN_BUILD_BYTES {
            return Err(Error::resource("join hash build exceeds 128 MiB"));
        }
        table.insert(key, index);
        if let Some(event) = observation {
            event.add("hash_build_inserted_rows", 1);
        }
        Ok(())
    };
    let mut start = 0;
    while start < rows.len() {
        check_cancel(cancel)?;
        let mut end = start;
        let mut reserved = 0usize;
        if use_batch {
            while end < rows.len() && end - start < crate::batch::BATCH_ROWS {
                let charge = row_size(&rows[end]).saturating_mul(3);
                if charge > allowance.saturating_sub(reserved) {
                    break;
                }
                reserved += charge;
                end += 1;
            }
        }
        if end == start {
            insert(start, hash_key(&rows[start], columns)?)?;
            start += 1;
            continue;
        }
        let batch =
            crate::batch::DataBatch::from_key_rows(schema, columns, &rows[start..end], cancel)?;
        if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
            eprintln!("batch_join_build rows={}", end - start);
        }
        #[cfg(test)]
        BATCH_BUILD_TRACE.with(|trace| {
            let mut trace = trace.borrow_mut();
            trace.0 += 1;
            trace.1 += end - start;
        });
        for offset in 0..batch.rows() {
            check_cancel(cancel)?;
            insert(start + offset, batch_hash_key(batch.row(offset), columns)?)?;
        }
        start = end;
    }
    if let Some(lifecycle) = &mut table.lifecycle {
        lifecycle.complete();
    }
    Ok(table)
}

fn stored_leaf(node: &Node, inputs: &[Input<'_>]) -> Option<usize> {
    let NodeKind::Leaf { index, .. } = &node.kind else {
        return None;
    };
    matches!(inputs[*index], Input::Stored(..)).then_some(*index)
}

fn filtered_stored_leaf(node: &Node, inputs: &[Input<'_>]) -> Option<bool> {
    stored_leaf(node, inputs).map(|_| {
        matches!(
            node.kind,
            NodeKind::Leaf {
                predicate: Some(_),
                ..
            }
        )
    })
}

// Adapted from MatrixOne (Apache-2.0), pkg/sql/plan/runtime_filter.go
// generateRuntimeFilters and stats.go recalcStatsByRuntimeFilter, at
// f964de9bf3494da9afed7e001f0b44ba23b6f8eb. With no NDV statistics, snapshot row counts are only an upper
// bound on distinct keys. An unknown predicate or incomplete sample must not
// disable the existing runtime filter. MO uses HashmapSize / probe NDV < .1.
fn runtime_filter_estimate(
    build: &Node,
    probe: &Node,
    inputs: &[Input<'_>],
    stats: &[Option<ScanStats>],
) -> Option<(f64, f64, f64)> {
    fn selectivity(node: &Node) -> Option<f64> {
        let NodeKind::Leaf { predicate, .. } = &node.kind else {
            return None;
        };
        let Some(predicate) = predicate else {
            return Some(1.0);
        };
        fn estimate(expr: &Expr) -> Option<f64> {
            match crate::bind::unparenthesized(expr) {
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::And,
                    right,
                } => Some(planner::and_selectivity(estimate(left)?, estimate(right)?)),
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Eq,
                    right,
                } if (joined_column(left).is_some()
                    && matches!(
                        crate::bind::unparenthesized(right),
                        Expr::Value(Value::Number(_, _))
                    ))
                    || (joined_column(right).is_some()
                        && matches!(
                            crate::bind::unparenthesized(left),
                            Expr::Value(Value::Number(_, _))
                        )) =>
                {
                    Some(0.01)
                }
                _ => None,
            }
        }
        estimate(predicate)
    }
    let build_stats = stats[stored_leaf(build, inputs)?].filter(|s| s.complete)?;
    let probe_stats = stats[stored_leaf(probe, inputs)?].filter(|s| s.complete)?;
    let build_sel = selectivity(build)?;
    let probe_sel = selectivity(probe)?;
    let build_rows = build_stats.rows as f64 * build_sel;
    let probe_rows = probe_stats.rows as f64 * probe_sel;
    let reduced_probe = probe_stats.rows as f64 * planner::and_selectivity(probe_sel, build_sel);
    Some((build_rows, probe_rows, reduced_probe))
}

fn runtime_filter_worthwhile(estimate: Option<(f64, f64, f64)>) -> bool {
    #[cfg(test)]
    if TEST_FORCE_RF_PASS.with(|force| force.get()) {
        return false;
    }
    estimate.is_none_or(|(build, probe, _)| probe > 0.0 && build / probe < 0.1)
}

fn prepare_hash_join_stats(
    node: &Node,
    view: &View<'_>,
    cancel: &AtomicBool,
    inputs: &[Input<'_>],
    sources: &[Source],
    stats: &mut [Option<ScanStats>],
) -> Result<()> {
    let NodeKind::Join {
        left,
        right,
        mode,
        condition,
    } = &node.kind
    else {
        return Ok(());
    };
    let current_schema = schema(&sources[node.start..node.end]);
    if matches!(mode, Mode::Inner | Mode::Left)
        && hash_plan(condition.as_deref(), left.width, &current_schema).is_some()
    {
        let selective_pair = matches!(mode, Mode::Inner)
            && match (
                filtered_stored_leaf(left, inputs),
                filtered_stored_leaf(right, inputs),
            ) {
                (Some(left), Some(right)) => left != right,
                _ => false,
            };
        if selective_pair
            && [stored_leaf(left, inputs), stored_leaf(right, inputs)]
                .into_iter()
                .flatten()
                .all(|index| stats[index].is_none())
        {
            return Ok(());
        }
        for index in [stored_leaf(left, inputs), stored_leaf(right, inputs)]
            .into_iter()
            .flatten()
        {
            if stats[index].is_none() {
                let Input::Stored(name, _) = &inputs[index] else {
                    unreachable!()
                };
                stats[index] = Some(view.scan_stats(name, cancel, STATS_SCAN_ROWS)?);
            }
        }
    }
    prepare_hash_join_stats(left, view, cancel, inputs, sources, stats)?;
    prepare_hash_join_stats(right, view, cancel, inputs, sources, stats)
}

fn build_within_budget(
    node: &Node,
    inputs: &[Input<'_>],
    scan_stats: &[Option<ScanStats>],
    sources: &[Source],
) -> bool {
    let Some(index) = stored_leaf(node, inputs) else {
        return false;
    };
    let Some(stats) = scan_stats[index].filter(|stats| stats.complete) else {
        return false;
    };
    let rows = usize::try_from(stats.rows).unwrap_or(usize::MAX);
    let cells = sources[index]
        .fields
        .len()
        .saturating_mul(std::mem::size_of::<Cell>());
    let overhead = std::mem::size_of::<Row>().saturating_add(cells);
    // Stored JSON includes every source column and therefore bounds the payload
    // remaining after projection. Filtered leaves can only reduce this estimate.
    usize::try_from(stats.bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(rows.saturating_mul(overhead))
        <= MAX_RESULT
}

struct PrimaryJoinPlan {
    target_right: bool,
    target: usize,
    target_filtered: bool,
    keys: Vec<(usize, usize)>,
    probe_columns: Vec<usize>,
    target_columns: Vec<usize>,
}

fn primary_join_plan(
    left: &Node,
    right: &Node,
    hash: &HashPlan,
    inputs: &[Input<'_>],
    sources: &[Source],
) -> Option<PrimaryJoinPlan> {
    let mut prefix = None;
    for target_right in [true, false] {
        let target_node = if target_right { right } else { left };
        let NodeKind::Leaf { index, .. } = &target_node.kind else {
            continue;
        };
        if !matches!(inputs[*index], Input::Stored(_, false)) {
            continue;
        }
        let (probe_columns, target_columns) = if target_right {
            (&hash.left, &hash.right)
        } else {
            (&hash.right, &hash.left)
        };
        let mut keys = Vec::new();
        for &target in &sources[*index].primary {
            let Some(position) = target_columns.iter().position(|&column| column == target) else {
                break;
            };
            keys.push((probe_columns[position], target));
        }
        if !keys.is_empty() {
            let full = keys.len() == sources[*index].primary.len();
            let plan = PrimaryJoinPlan {
                target_right,
                target: *index,
                target_filtered: matches!(
                    &target_node.kind,
                    NodeKind::Leaf {
                        predicate: Some(_),
                        ..
                    }
                ),
                keys,
                probe_columns: probe_columns.clone(),
                target_columns: target_columns.clone(),
            };
            // A complete key needs one point lookup per probe; a prefix can
            // visit many target rows for the same probe.
            if full {
                return Some(plan);
            }
            if prefix.is_none() {
                prefix = Some(plan);
            }
        }
    }
    prefix
}

struct CascadeMetrics {
    build: String,
    probe: String,
    distinct: usize,
    hits: SharedCell<usize>,
    rejects: SharedCell<usize>,
}

impl Drop for CascadeMetrics {
    fn drop(&mut self) {
        use std::io::Write;
        let record = serde_json::json!({
            "event": "cascade_filter", "build": self.build, "probe": self.probe,
            "build_distinct": self.distinct, "hits": self.hits.get(), "rejects": self.rejects.get(),
        });
        let _ = writeln!(std::io::stderr().lock(), "cascade_filter {record}");
    }
}

struct ProbePrefilter<'a> {
    metrics: Option<CascadeMetrics>,
    target: usize,
    projection: Vec<bool>,
    columns: Vec<usize>,
    table: &'a HashTable,
    cache_key: Option<crate::storage::ScanCacheKey>,
    date_range: Option<(usize, &'a str, &'a str)>,
    column_prune: Vec<(usize, crate::storage::column_engine_read::PruneOp)>,
}

fn runtime_column_prune(
    rows: &[Row],
    build_columns: &[usize],
    build_schema: &Schema,
    probe_columns: &[usize],
    probe_schema: &Schema,
    storage_columns: &[usize],
    cancel: &AtomicBool,
) -> Result<Vec<(usize, crate::storage::column_engine_read::PruneOp)>> {
    use crate::storage::column_engine_read::{PruneOp, PrunePredicate};
    let mut result = Vec::new();
    for ((&build, &probe), &storage) in build_columns.iter().zip(probe_columns).zip(storage_columns)
    {
        let kind = &build_schema.fields[build].kind;
        if *kind != probe_schema.fields[probe].kind {
            continue;
        }
        let mut bounds: Option<(Vec<u8>, Cell, Vec<u8>, Cell)> = None;
        let mut supported = true;
        for row in rows {
            check_cancel(cancel)?;
            let value = &row[build];
            if matches!(value, Cell::Null) {
                continue;
            }
            if !PrunePredicate::supports(kind, value) {
                supported = false;
                break;
            }
            let Ok(key) = crate::storage::column_format::sort_key_field(kind, value) else {
                supported = false;
                break;
            };
            if let Some((low, low_value, high, high_value)) = &mut bounds {
                if key < *low {
                    *low = key.clone();
                    *low_value = value.clone();
                }
                if key > *high {
                    *high = key;
                    *high_value = value.clone();
                }
            } else {
                bounds = Some((key.clone(), value.clone(), key, value.clone()));
            }
        }
        if supported && let Some((low, low_value, high, high_value)) = bounds {
            if low == high {
                result.push((storage, PruneOp::Eq(low_value)));
            } else {
                result.push((storage, PruneOp::Ge(low_value)));
                result.push((storage, PruneOp::Le(high_value)));
            }
        }
    }
    Ok(result)
}

impl ProbePrefilter<'_> {
    fn accepts(&self, key: Option<HashKey>) -> bool {
        let accepted = key.is_some_and(|key| self.table.contains_key(&key));
        self.record_candidate(accepted);
        accepted
    }

    fn record_candidate(&self, accepted: bool) {
        if let Some(metrics) = &self.metrics {
            let counter = if accepted {
                &metrics.hits
            } else {
                &metrics.rejects
            };
            counter.set(counter.get().saturating_add(1));
        }
    }

    fn date_may_match(&self, zones: &[Option<(String, String)>]) -> bool {
        #[cfg(test)]
        if crate::exec_guard::block_pruning_disabled() {
            return true;
        }
        let may_match = self.date_range.is_none_or(|(column, low, high)| {
            zones
                .get(column)
                .and_then(Option::as_ref)
                .is_none_or(|(min, max)| low <= max.as_str() && min.as_str() <= high)
        });
        #[cfg(test)]
        if !may_match {
            RUNTIME_BLOCK_TRACE.with(|count| count.set(count.get() + 1));
            crate::exec_guard::record_rf_pruned_block();
        }
        may_match
    }
}

fn leaf_key_mapping(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    probe_columns: &[usize],
) -> Option<(usize, Vec<bool>, Vec<usize>)> {
    let NodeKind::Leaf {
        index,
        columns,
        storage_projection,
        ..
    } = &node.kind
    else {
        return None;
    };
    if !matches!(inputs[*index], Input::Stored(_, false)) {
        return None;
    }
    let width = storage_projection
        .as_ref()
        .map_or(sources[*index].fields.len(), Vec::len);
    let mut projection = vec![false; width];
    let mut storage_columns = Vec::with_capacity(probe_columns.len());
    for &column in probe_columns {
        let column = columns
            .as_ref()
            .map_or(Some(column), |columns| columns.get(column).copied())?;
        if column >= width {
            return None;
        }
        projection[column] = true;
        storage_columns.push(column);
    }
    Some((*index, projection, storage_columns))
}

fn join_probe_prefilter<'a>(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    probe_columns: &[usize],
    table: &'a HashTable,
) -> Option<ProbePrefilter<'a>> {
    let (index, projection, storage_columns) =
        leaf_key_mapping(node, inputs, sources, probe_columns)?;
    // sources contains the compacted schema; storage_columns addresses persisted rows.
    let nullable = probe_columns
        .iter()
        .any(|&column| sources[index].fields[column].nullable);
    let kinds = probe_columns
        .iter()
        .map(|&column| sources[index].fields[column].kind.clone())
        .collect::<Vec<_>>();
    let cache_key = (table.len() <= RUNTIME_FILTER_MAX_KEYS
        && !nullable
        && kinds.iter().all(|kind| {
            matches!(
                kind,
                Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int8 | Kind::Int16
            )
        }))
    .then(|| {
        crate::storage::ScanCacheKey::from_keys(
            storage_columns.clone(),
            nullable,
            table
                .keys()
                .map(|key| match key {
                    HashKey::Scalar(key) => vec![key.clone()],
                    HashKey::Row(key) => key.clone(),
                })
                .collect(),
            &kinds,
        )
    })
    .flatten();
    let date_range = (|| {
        let [column] = storage_columns.as_slice() else {
            return None;
        };
        let mut values = table.keys().map(|key| match key {
            HashKey::Scalar(crate::keys::EqualityKey::Date(value)) => Some(value.as_str()),
            _ => None,
        });
        let first = values.next()??;
        let mut low = first;
        let mut high = first;
        for value in values {
            let value = value?;
            low = low.min(value);
            high = high.max(value);
        }
        Some((*column, low, high))
    })();
    Some(ProbePrefilter {
        metrics: None,
        target: index,
        projection,
        columns: storage_columns,
        table,
        cache_key,
        date_range,
        column_prune: Vec::new(),
    })
}

// A sibling predicate can be skipped only when every possible DATE/NULL row
// can evaluate it without side effects or errors. Bindings here are already
// rebased to the leaf's compact schema by local_predicate.
fn cascade_safe_date_range(predicate: &Expr, source: &Source) -> bool {
    let Expr::Between {
        expr,
        low,
        high,
        negated: false,
    } = crate::bind::unparenthesized(predicate)
    else {
        return false;
    };
    let Some(column) = joined_column(crate::bind::unparenthesized(expr)) else {
        return false;
    };
    if !source
        .fields
        .get(column)
        .is_some_and(|field| field.kind == Kind::Date)
    {
        return false;
    }
    [low, high].into_iter().all(|bound| {
        matches!(
            crate::bind::unparenthesized(bound),
            Expr::TypedString { data_type: DataType::Date, value }
                if crate::date::parse(value).is_some()
        )
    })
}

// A filter may cross a stored INNER join with a total, direct equality. This
// check also excludes a primary lookup path that would bypass the leaf scan.
fn cascade_children<'a>(
    node: &'a Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    view: &View<'_>,
) -> Option<(&'a Node, &'a Node)> {
    let NodeKind::Join {
        left,
        right,
        mode: Mode::Inner,
        condition: Some(condition),
    } = &node.kind
    else {
        return None;
    };
    let Expr::BinaryOp {
        left: l,
        op: BinaryOperator::Eq,
        right: r,
    } = crate::bind::unparenthesized(condition)
    else {
        return None;
    };
    let (l, r) = (joined_column(l)?, joined_column(r)?);
    let all = schema(&sources[node.start..node.end]);
    let child_hash = hash_plan(Some(condition), left.width, &all)?;
    if let Some(primary) = primary_join_plan(left, right, &child_hash, inputs, sources) {
        let Input::Stored(name, false) = &inputs[primary.target] else {
            return None;
        };
        // The primary lookup branch is only reachable for row storage. Keep
        // that path unchanged; column storage always uses the scan/hash path.
        view.column_table(name).ok()??;
    }
    let (lk, rk) = (&all.fields.get(l)?.kind, &all.fields.get(r)?.kind);
    if lk != rk
        || !matches!(
            lk,
            Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int8 | Kind::Int16
        )
        || !((l < left.width && r >= left.width) || (r < left.width && l >= left.width))
    {
        return None;
    }
    Some((left, right))
}

fn cascade_leaf(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    view: &View<'_>,
    allow_date_range: bool,
) -> Option<()> {
    let NodeKind::Leaf {
        index, predicate, ..
    } = &node.kind
    else {
        return None;
    };
    if let Some(predicate) = predicate
        && (!allow_date_range || !cascade_safe_date_range(predicate, &sources[*index]))
    {
        return None;
    }
    let Input::Stored(name, false) = &inputs[*index] else {
        return None;
    };
    if sources[*index].row_key
        || sources[*index].fulltext_candidates.is_some()
        || view.temporary(name).ok()?.is_some()
        || view.virtual_system_table(name).ok()?.is_some()
    {
        return None;
    }
    Some(())
}

fn cascade_sibling(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    view: &View<'_>,
) -> Option<()> {
    if matches!(node.kind, NodeKind::Leaf { .. }) {
        return cascade_leaf(node, inputs, sources, view, true);
    }
    let (left, right) = cascade_children(node, inputs, sources, view)?;
    cascade_sibling(left, inputs, sources, view)?;
    cascade_sibling(right, inputs, sources, view)
}

fn cascade_target<'a>(
    node: &'a Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    view: &View<'_>,
    column: usize,
) -> Option<(&'a Node, usize)> {
    if matches!(node.kind, NodeKind::Leaf { .. }) {
        cascade_leaf(node, inputs, sources, view, false)?;
        return (column < node.width).then_some((node, column));
    }
    let (left, right) = cascade_children(node, inputs, sources, view)?;
    let (target, target_column, sibling) = if column < left.width {
        (left, column, right)
    } else if column < node.width {
        (right, column - left.width, left)
    } else {
        return None;
    };
    cascade_sibling(sibling, inputs, sources, view)?;
    cascade_target(target, inputs, sources, view, target_column)
}

fn routed_filters<'a>(
    filters: &[&'a ProbePrefilter<'a>],
    node: &Node,
) -> Vec<&'a ProbePrefilter<'a>> {
    filters
        .iter()
        .copied()
        .filter(|filter| (node.start..node.end).contains(&filter.target))
        .collect()
}

fn allow_cascade(node: &mut Node, routed_direction_allowed: bool) {
    node.cascade_allowed = true;
    node.routed_direction_allowed = routed_direction_allowed;
    if let NodeKind::Join { left, right, .. } = &mut node.kind {
        allow_cascade(left, routed_direction_allowed);
        allow_cascade(right, routed_direction_allowed);
    }
}

// For a complete, unfiltered integer leaf of at most STATS_SCAN_ROWS (1024)
// rows, count distinct non-NULL probe keys in the same read snapshot. Larger
// or incomplete scans and other shapes keep the existing estimate; no
// partial prefix is extrapolated.
fn complete_probe_ndv(
    node: &Node,
    inputs: &[Input<'_>],
    sources: &[Source],
    stats: &[Option<ScanStats>],
    prefilter: &ProbePrefilter<'_>,
    view: &View<'_>,
    cancel: &AtomicBool,
) -> Result<Option<usize>> {
    let NodeKind::Leaf {
        index,
        predicate: None,
        ..
    } = &node.kind
    else {
        return Ok(None);
    };
    let Some(stats) =
        stats[*index].filter(|stats| stats.complete && stats.rows <= STATS_SCAN_ROWS as u64)
    else {
        return Ok(None);
    };
    let [column] = prefilter.columns.as_slice() else {
        return Ok(None);
    };
    let Input::Stored(name, false) = &inputs[*index] else {
        return Ok(None);
    };
    if !matches!(view, View::Read(..))
        || view.temporary(name)?.is_some()
        || view.virtual_system_table(name)?.is_some()
    {
        return Ok(None);
    }
    let schema = view.schema(name)?;
    if !schema
        .fields
        .get(*column)
        .is_some_and(|field| field.kind.is_integer())
        || sources[*index].row_key
    {
        return Ok(None);
    }
    let Some((rows, keys)) = complete_key_ndv(
        view,
        name,
        Some(stats),
        &prefilter.columns,
        &prefilter.projection,
        cancel,
    )?
    else {
        return Ok(None);
    };
    #[cfg(test)]
    PROBE_NDV_TRACE.with(|trace| trace.set(Some((rows, keys))));
    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
        eprintln!("runtime_filter_probe_ndv rows={rows} distinct={keys}");
    }
    Ok(Some(keys))
}

fn complete_key_ndv(
    view: &View<'_>,
    name: &str,
    stats: Option<ScanStats>,
    columns: &[usize],
    projection: &[bool],
    cancel: &AtomicBool,
) -> Result<Option<(usize, usize)>> {
    let Some(stats) = stats.filter(|stats| stats.complete && stats.rows <= STATS_SCAN_ROWS as u64)
    else {
        return Ok(None);
    };
    let mut keys = HashSet::new();
    let mut rows = 0usize;
    view.scan_rows_values(
        name,
        cancel,
        crate::storage::RowScan {
            projection: Some(projection),
            ..Default::default()
        },
        None,
        &mut |row| {
            rows += 1;
            if let Some(key) = hash_key(&row, columns)? {
                keys.insert(key);
            }
            Ok(rows <= STATS_SCAN_ROWS)
        },
    )?;
    Ok((rows as u64 == stats.rows && rows <= STATS_SCAN_ROWS).then_some((rows, keys.len())))
}

fn emit_final_spill_batch(
    observation: Option<&diagnostic::Event>,
    emit: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    if let Some(event) = observation {
        event.set("output_stage", "emit_final_batch");
    }
    emit()
}

fn finish_node_observation(event: &diagnostic::Event, result: &Result<bool>) {
    match result {
        Ok(true) => event.set("status", "complete"),
        Ok(false) => event.set("status", "stopped"),
        Err(error) => {
            event.set("status", "error");
            event.set("error_code", error.code);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_node(
    parent_invocation: Option<u64>,
    parent_build_attempt: Option<usize>,
    allow_column_spill: bool,
    node: &Node,
    mut batch_emit: Option<&mut BatchVisitor<'_>>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    depth: usize,
    cache_candidate_scans: bool,
    independent_subqueries: bool,
    retry_filtered_primary: bool,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    inputs: &[Input<'_>],
    scan_stats: &[Option<ScanStats>],
    sources: &[Source],
    pairs: &SharedCell<usize>,
    pair_bytes: &SharedCell<usize>,
    probe_filters: &[&ProbePrefilter<'_>],
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    #[cfg(test)]
    if matches!(node.kind, NodeKind::Join { .. }) {
        NODE_EXECUTION_TRACE.with(|trace| trace.borrow_mut().push((node.start, node.end)));
    }
    let observation = if diagnostic::enabled() && matches!(node.kind, NodeKind::Join { .. }) {
        let event = diagnostic::Event::new("legacy", serde_json::json!([node.start, node.end]), 1);
        event.set("record_type", "invocation");
        event.set("parent_invocation", serde_json::json!(parent_invocation));
        event.set(
            "parent_build_attempt",
            serde_json::json!(parent_build_attempt),
        );
        event.set("attempt", serde_json::Value::Null);
        if let Some(retry) = crate::batch::join_retry_context()
            && ((parent_invocation.is_none() && retry.root.get().is_none())
                || (retry_filtered_primary
                    && parent_invocation.is_some()
                    && parent_invocation == retry.root.get()))
        {
            if parent_invocation.is_none() {
                retry.root.set(event.invocation());
            }
            event.set("retry_edge", retry.edge);
            event.set("carrier", retry.carrier);
            event.set(
                "carrier_attempt",
                if retry.carrier == "batch" { 1 } else { 2 },
            );
            event.set("carrier_retry_from", serde_json::json!(retry.retry_from));
            if parent_invocation.is_none() {
                event.set("retry_from", serde_json::json!(retry.retry_from));
            }
            let accounting = if retry.carrier == "batch" {
                "provisional_batch"
            } else {
                "retry_result"
            };
            event.set("carrier_delivery_accounting", accounting);
            event.set("delivery_accounting", accounting);
        }
        if let NodeKind::Join {
            left, right, mode, ..
        } = &node.kind
        {
            let aliases = |side: &Node| {
                sources[side.start..side.end]
                    .iter()
                    .map(|s| &s.alias)
                    .collect::<Vec<_>>()
            };
            event.set("left", serde_json::json!(aliases(left)));
            event.set("right", serde_json::json!(aliases(right)));
            event.set(
                "mode",
                match mode {
                    Mode::Inner => "inner",
                    Mode::Left => "left",
                    Mode::Right => "right",
                    Mode::Full => "full",
                },
            );
            event.set("primary_retry", retry_filtered_primary);
            if retry_filtered_primary {
                event.set("retry_from", serde_json::json!(parent_invocation));
                event.set(
                    "retry_from_attempt",
                    serde_json::json!(parent_build_attempt),
                );
                event.set("retry_reason", "filtered_primary_build_overflow");
                event.set("retry_carrier", "row");
            }
        }
        Some(event)
    } else {
        None
    };
    let source_observation = if diagnostic::enabled()
        && parent_invocation.is_some()
        && matches!(node.kind, NodeKind::Leaf { .. })
    {
        let event = diagnostic::Event::new("legacy", serde_json::json!([node.start, node.end]), 1);
        event.set("record_type", "source_execution");
        event.set("parent_invocation", serde_json::json!(parent_invocation));
        event.set(
            "parent_build_attempt",
            serde_json::json!(parent_build_attempt),
        );
        event.set("relation_instance", node.start);
        event.set("alias", sources[node.start].alias.as_str());
        event.set(
            "role",
            if parent_build_attempt.is_some() {
                "build"
            } else {
                "probe_or_partition"
            },
        );
        Some(event)
    } else {
        None
    };
    macro_rules! run {
        ($batch:expr, $emit:expr) => {{
            if join_diag_enabled() || observation.is_some() {
                execute_node_impl::<true>(
                    allow_column_spill,
                    node,
                    $batch,
                    view,
                    context,
                    cancel,
                    depth,
                    cache_candidate_scans,
                    independent_subqueries,
                    retry_filtered_primary,
                    execute_derived,
                    execute_system,
                    inputs,
                    scan_stats,
                    sources,
                    pairs,
                    pair_bytes,
                    probe_filters,
                    $emit,
                    observation.as_ref(),
                )
            } else {
                execute_node_impl::<false>(
                    allow_column_spill,
                    node,
                    $batch,
                    view,
                    context,
                    cancel,
                    depth,
                    cache_candidate_scans,
                    independent_subqueries,
                    retry_filtered_primary,
                    execute_derived,
                    execute_system,
                    inputs,
                    scan_stats,
                    sources,
                    pairs,
                    pair_bytes,
                    probe_filters,
                    $emit,
                    observation.as_ref(),
                )
            }
        }};
    }
    if let Some(event) = observation.as_ref().or(source_observation.as_ref()) {
        let has_batch = batch_emit.is_some();
        let mut observed_batch = |batch: &crate::batch::DataBatch| {
            event.add("delivered_rows", batch.rows());
            let result = batch_emit.as_deref_mut().expect("batch sink exists")(batch);
            if result.is_ok() {
                event.add("downstream_success_rows", batch.rows());
            }
            result
        };
        let batch = if has_batch {
            Some(&mut observed_batch as &mut BatchVisitor<'_>)
        } else {
            None
        };
        let mut observed_row = |row| {
            event.add("delivered_rows", 1);
            let result = emit(row);
            if result.is_ok() {
                event.add("downstream_success_rows", 1);
            }
            result
        };
        let result = run!(batch, &mut observed_row);
        finish_node_observation(event, &result);
        result
    } else {
        run!(batch_emit, emit)
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_node_impl<const DIAG: bool>(
    allow_column_spill: bool,
    node: &Node,
    mut batch_emit: Option<&mut BatchVisitor<'_>>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    depth: usize,
    cache_candidate_scans: bool,
    independent_subqueries: bool,
    retry_filtered_primary: bool,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    inputs: &[Input<'_>],
    scan_stats: &[Option<ScanStats>],
    sources: &[Source],
    pairs: &SharedCell<usize>,
    pair_bytes: &SharedCell<usize>,
    probe_filters: &[&ProbePrefilter<'_>],
    emit: &mut RowVisitor<'_>,
    observation: Option<&diagnostic::Event>,
) -> Result<bool> {
    // Each node owns temporary schemas. Their stack addresses can be reused by
    // another node, so a statement-wide type cache keyed by schema address can
    // otherwise return a type from a different node's columns.
    let evaluation_cache = crate::context::EvaluationCache::default();
    let context = EvalContext {
        evaluation_cache: Some(&evaluation_cache),
        ..context
    };
    let NodeKind::Join {
        left,
        right,
        mode,
        condition,
    } = &node.kind
    else {
        let NodeKind::Leaf {
            index,
            predicate,
            columns,
            storage_projection,
        } = &node.kind
        else {
            unreachable!()
        };
        let mut source_schema = schema(&sources[*index..*index + 1]);
        source_schema.primary = sources[*index].primary.clone();
        let compiled_predicate = predicate.as_ref().map(|predicate| {
            crate::expr::CompiledFilter::compile(predicate, Some(&source_schema), context)
        });
        let mut filtered = |item: (String, Vec<Cell>)| {
            let (key, mut row) = item;
            if let Some(columns) = columns {
                row = columns.iter().map(|&column| row[column].clone()).collect();
            }
            if let Some(predicate) = &compiled_predicate
                && truth(predicate.eval_with_prefilter(Some(&source_schema), &row, context)?)?
                    != Some(true)
            {
                return Ok(true);
            }
            emit((key, row))
        };
        if let (Some(keys), Input::Stored(name, false)) =
            (&sources[*index].fulltext_candidates, &inputs[*index])
        {
            let mut completed = true;
            view.for_each_row_by_key(name, keys.clone(), cancel, &mut |(_, row)| {
                if filtered((String::new(), row))? {
                    Ok(true)
                } else {
                    completed = false;
                    Ok(false)
                }
            })?;
            return Ok(completed);
        }
        if matches!(view, View::Read(..))
            && let Input::Stored(name, false) = &inputs[*index]
            && let Some(values) =
                crate::expr::primary_key_prefix(predicate.as_deref(), &source_schema, context)
        {
            let mut completed = true;
            if matches!(view, View::Read(..)) && !sources[*index].row_key {
                view.for_each_primary_prefix_values(
                    name,
                    &source_schema,
                    &values,
                    cancel,
                    storage_projection.as_deref(),
                    &mut |row| {
                        completed = filtered((String::new(), row))?;
                        Ok(completed)
                    },
                )?;
                return Ok(completed);
            }
            view.for_each_primary_prefix(
                name,
                &source_schema,
                &values,
                cancel,
                storage_projection.as_deref(),
                &mut |item| {
                    if filtered(item)? {
                        Ok(true)
                    } else {
                        completed = false;
                        Ok(false)
                    }
                },
            )?;
            return Ok(completed);
        }
        if let Some(first) = probe_filters.first()
            && let Input::Stored(name, false) = &inputs[*index]
            && execute_system(name)?.is_none()
        {
            debug_assert!(probe_filters.iter().all(|filter| filter.target == *index));
            #[cfg(test)]
            CASCADE_FILTER_WIDTH_TRACE
                .with(|width| width.set(width.get().max(probe_filters.len())));
            let projection = if probe_filters.len() == 1 {
                std::borrow::Cow::Borrowed(first.projection.as_slice())
            } else {
                let mut projection = first.projection.clone();
                for filter in &probe_filters[1..] {
                    for (selected, required) in projection.iter_mut().zip(&filter.projection) {
                        *selected |= required;
                    }
                }
                std::borrow::Cow::Owned(projection)
            };
            let mut joint_prune = Vec::new();
            let column_prune = if probe_filters.len() == 1 {
                first.column_prune.as_slice()
            } else {
                for filter in probe_filters {
                    joint_prune.extend_from_slice(&filter.column_prune);
                }
                &joint_prune
            };
            let mut candidate = |row: &[Cell]| {
                for filter in probe_filters {
                    if !filter.accepts(hash_key(row, &filter.columns)?) {
                        return Ok(false);
                    }
                }
                Ok(true)
            };
            let mut completed = true;
            let reuse = if cache_candidate_scans
                && matches!(view, View::Read(..))
                && probe_filters.len() == 1
            {
                first.cache_key.as_ref().and_then(|key| {
                    context
                        .subqueries
                        .map(|subqueries| crate::storage::ScanReuse {
                            cache: subqueries.scan_cache(),
                            key,
                        })
                })
            } else {
                None
            };
            // A hash probe only consumes row values. Scan the stored vectors
            // in key order, materializing projected SQL cells only on hits.
            if reuse.is_none()
                && matches!(view, View::Read(..))
                && view.temporary(name)?.is_none()
                && view.has_column_blocks(name)?
            {
                let stored = view.schema(name)?;
                let projection = storage_projection.as_deref();
                if crate::batch::DataBatch::supports(&stored, projection)
                    && probe_filters.iter().all(|filter| filter.columns.len() == 1)
                {
                    view.for_each_batch(
                        name,
                        &stored,
                        cancel,
                        projection,
                        &|zones, _| {
                            probe_filters
                                .iter()
                                .all(|filter| filter.date_may_match(zones))
                        },
                        column_prune,
                        &mut |batch| {
                            'probe: for offset in 0..batch.rows() {
                                check_cancel(cancel)?;
                                let row = batch.row(offset);
                                for filter in probe_filters {
                                    if !filter.accepts(batch_hash_key(row, &filter.columns)?) {
                                        continue 'probe;
                                    }
                                }
                                let values = (0..stored.fields.len())
                                    .map(|index| {
                                        row.value(index).map(crate::batch::BatchValue::into_cell)
                                    })
                                    .collect::<Result<Vec<_>>>()?;
                                if !filtered((String::new(), values))? {
                                    completed = false;
                                    return Ok(false);
                                }
                            }
                            Ok(true)
                        },
                    )?;
                    return Ok(completed);
                }
            }
            scan_join_leaf(
                view,
                name,
                cancel,
                crate::storage::RowScan {
                    projection: storage_projection.as_deref(),
                    reuse,
                    column_prune,
                    ..Default::default()
                },
                Some(crate::storage::ScanPrefilter {
                    projection: &projection,
                    filter: &mut candidate,
                }),
                !sources[*index].row_key,
                &mut |item| {
                    if filtered(item)? {
                        Ok(true)
                    } else {
                        completed = false;
                        Ok(false)
                    }
                },
            )?;
            return Ok(completed);
        }
        if let Input::Stored(name, false) = &inputs[*index]
            && execute_system(name)?.is_none()
        {
            let storage_schema = columns.as_ref().map(|columns| {
                let mut fields = (0..storage_projection.as_ref().map_or(0, Vec::len))
                    .map(|index| {
                        let mut field = row_key_field();
                        field.name = format!("__mors_storage_unused_{index}");
                        field
                    })
                    .collect::<Vec<_>>();
                for (compact, &stored) in columns.iter().enumerate() {
                    fields[stored] = source_schema.fields[compact].clone();
                }
                Schema {
                    fields,
                    primary: Vec::new(),
                    ..source_schema.clone()
                }
            });
            let filter_schema = storage_schema.as_ref().unwrap_or(&source_schema);
            let output_columns = storage_projection
                .as_ref()
                .map_or(filter_schema.fields.len(), |projection| {
                    projection.iter().filter(|&&selected| selected).count()
                });
            if let Some(predicate) = predicate.as_deref()
                && let Some((prefilter, projection)) =
                    crate::expr::CompiledFilter::leading_column_prefilter(
                        predicate,
                        filter_schema,
                        context,
                        output_columns,
                    )
            {
                let mut candidate = |row: &[Cell]| {
                    Ok(
                        truth(prefilter.eval_with_prefilter(Some(filter_schema), row, context)?)?
                            != Some(false),
                    )
                };
                let mut completed = true;
                scan_join_leaf(
                    view,
                    name,
                    cancel,
                    crate::storage::RowScan {
                        projection: storage_projection.as_deref(),
                        ..Default::default()
                    },
                    Some(crate::storage::ScanPrefilter {
                        projection: &projection,
                        filter: &mut candidate,
                    }),
                    !sources[*index].row_key,
                    &mut |item| {
                        if filtered(item)? {
                            Ok(true)
                        } else {
                            completed = false;
                            Ok(false)
                        }
                    },
                )?;
                return Ok(completed);
            }
        }
        return scan_with(
            view,
            &inputs[*index],
            storage_projection.as_deref(),
            cancel,
            (depth, execute_derived, context.lock_trace),
            execute_system,
            &mut filtered,
        );
    };
    let inherited_filters = probe_filters;
    let current_schema = schema(&sources[node.start..node.end]);
    let hash = hash_plan(condition.as_deref(), left.width, &current_schema);
    if let (Some(event), Some(plan)) = (observation, hash.as_ref()) {
        event.set("left_key_slots", serde_json::json!(plan.left));
        event.set("right_key_slots", serde_json::json!(plan.right));
    }
    let safe_condition = |p: &Expr| {
        if node.routed_direction_allowed {
            replay_predicate(p, &current_schema, context)
        } else {
            simple_replay_predicate(p, true)
        }
    };
    // MO swaps INNER children when left Outcnt*size_factor is smaller, making
    // the original left side the build input. The same View supplies complete
    // leaf statistics for that bounded decision. LEFT may build its preserved
    // side only with match tracking below. Other modes and non-leaf inputs
    // retain their direction.
    let (mut build_right, mut retry_left) = if matches!(mode, Mode::Right) {
        (false, false)
    } else if matches!(mode, Mode::Inner | Mode::Left) && hash.is_some() {
        let side_stats =
            |node: &Node| stored_leaf(node, inputs).and_then(|index| scan_stats[index]);
        match (side_stats(left), side_stats(right)) {
            (Some(left_stats), Some(right_stats))
                if !left_stats.complete && !right_stats.complete =>
            {
                match (
                    filtered_stored_leaf(left, inputs),
                    filtered_stored_leaf(right, inputs),
                ) {
                    (Some(true), Some(false)) => (false, false),
                    (Some(false), Some(true)) => (true, true),
                    _ => (true, false),
                }
            }
            (Some(left), Some(right)) if left.complete && right.complete => {
                let weighted =
                    |stats: ScanStats| stats.rows as f64 * (stats.bytes as f64).powf(0.1);
                (weighted(left) >= weighted(right), false)
            }
            // A truncated scan is only an observation, not the size of that
            // input. Prefer one bounded attempt on the completely measured
            // leaf without comparing it with the other leaf's lower bound.
            (Some(left), Some(right)) if left.complete && !right.complete => (false, false),
            (Some(left), Some(right)) if !left.complete && right.complete => (true, false),
            (None, Some(right_stats))
                if right_stats.complete
                    && !build_within_budget(right, inputs, scan_stats, sources) =>
            {
                // An unfiltered large leaf remains a streaming probe. A filtered
                // leaf first builds its actual rows, with a bounded left-build
                // fallback when those rows still exceed the build budget.
                let filtered = matches!(
                    right.kind,
                    NodeKind::Leaf {
                        predicate: Some(_),
                        ..
                    }
                );
                (filtered, filtered)
            }
            (None, None) => match (
                filtered_stored_leaf(left, inputs),
                filtered_stored_leaf(right, inputs),
            ) {
                // A selective two-leaf join needs no statistics pass: the actual
                // build remains bounded and overflows to the opposite build or
                // the existing external path.
                (Some(true), Some(false)) => (false, false),
                (Some(false), Some(true)) => (true, true),
                _ => (true, false),
            },
            _ => (true, false),
        }
    } else {
        (true, false)
    };
    // A routed parent filter has already passed cascade admission and will be
    // applied to the indicated leaf. A truncated statistics prefix says
    // nothing about the number of rows surviving that filter.
    let routed_side =
        if node.routed_direction_allowed && matches!(mode, Mode::Inner) && hash.is_some() {
            match (stored_leaf(left, inputs), stored_leaf(right, inputs)) {
                (Some(li), Some(ri)) => {
                    let l = inherited_filters.iter().any(|f| f.target == li);
                    let r = inherited_filters.iter().any(|f| f.target == ri);
                    if l != r {
                        // Selective leaf pairs can skip the initial statistics
                        // pass. Obtain bounded statistics in the same view before
                        // treating either missing observation as truncated.
                        let stats = |index: usize| -> Result<ScanStats> {
                            if let Some(stats) = scan_stats[index] {
                                return Ok(stats);
                            }
                            let Input::Stored(name, false) = &inputs[index] else {
                                unreachable!("stored leaf must be a read-only table")
                            };
                            view.scan_stats(name, cancel, STATS_SCAN_ROWS)
                        };
                        let (ls, rs) = (stats(li)?, stats(ri)?);
                        match (ls.complete, rs.complete) {
                            (true, true) => {
                                let weighted =
                                    |s: ScanStats| s.rows as f64 * (s.bytes as f64).powf(0.1);
                                Some(weighted(ls) >= weighted(rs))
                            }
                            (true, false) => Some(false),
                            (false, true) => Some(true),
                            (false, false) => Some(r),
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
    let replayable = matches!(mode, Mode::Inner)
        && hash.is_some()
        && matches!(view, View::Read(..))
        && context.outer.is_none()
        && condition.as_deref().is_none_or(safe_condition)
        && replayable_subtree(
            left,
            inputs,
            sources,
            view,
            context,
            node.routed_direction_allowed,
        )?
        && replayable_subtree(
            right,
            inputs,
            sources,
            view,
            context,
            node.routed_direction_allowed,
        )?;
    let mut cold_hint = None;
    // Preserve the original cold-directory decision independently of the
    // additional direction admission and its broader predicate support.
    if matches!(mode, Mode::Inner)
        && hash.is_some()
        && matches!(view, View::Read(..))
        && context.outer.is_none()
        && condition
            .as_deref()
            .is_none_or(|p| simple_replay_predicate(p, true))
        && replayable_subtree(left, inputs, sources, view, context, false)?
        && replayable_subtree(right, inputs, sources, view, context, false)?
        && !retry_left
        && filtered_stored_leaf(left, inputs).is_some()
        && filtered_stored_leaf(left, inputs) == filtered_stored_leaf(right, inputs)
        && let (Some(li), Some(ri)) = (stored_leaf(left, inputs), stored_leaf(right, inputs))
        && !(scan_stats[li].is_some_and(|s| s.complete)
            && scan_stats[ri].is_some_and(|s| s.complete))
        && let (Input::Stored(ln, false), Input::Stored(rn, false)) = (&inputs[li], &inputs[ri])
        && let (Some(l), Some(r)) = (
            view.join_cold_rows_hint(ln, cancel)?,
            view.join_cold_rows_hint(rn, cancel)?,
        )
        && l != r
    {
        cold_hint = Some((l, r));
        build_right = r < l;
    }
    if let Some(side) = routed_side {
        build_right = side;
        // The legacy retry always targets left and only applies to a first
        // right build; it must never retry the same side after this hint.
        retry_left &= side;
    }
    if replayable
        && node.routed_direction_allowed
        && routed_side.is_none()
        && let (Some(li), Some(ri)) = (stored_leaf(left, inputs), stored_leaf(right, inputs))
        && let (Input::Stored(ln, false), Input::Stored(rn, false)) = (&inputs[li], &inputs[ri])
    {
        let ls = match scan_stats[li] {
            Some(s) => s,
            None => view.scan_stats(ln, cancel, STATS_SCAN_ROWS)?,
        };
        let rs = match scan_stats[ri] {
            Some(s) => s,
            None => view.scan_stats(rn, cancel, STATS_SCAN_ROWS)?,
        };
        if ls.complete || rs.complete {
            build_right = match (ls.complete, rs.complete) {
                (true, true) => {
                    let weighted = |s: ScanStats| s.rows as f64 * (s.bytes as f64).powf(0.1);
                    weighted(ls) >= weighted(rs)
                }
                (true, false) => false,
                (false, true) => true,
                (false, false) => unreachable!(),
            };
            retry_left &= build_right;
        } else if let (Some(l), Some(r)) = (
            view.join_cold_rows_hint(ln, cancel)?,
            view.join_cold_rows_hint(rn, cancel)?,
        ) {
            cold_hint = Some((l, r));
            build_right = if l == r {
                right.width < left.width
            } else {
                r < l
            };
            retry_left &= build_right;
        }
    }
    let mut subtree_estimate = None;
    if replayable
        && (matches!(left.kind, NodeKind::Join { .. })
            || matches!(right.kind, NodeKind::Join { .. }))
        && let (Some(l), Some(r)) = (
            join_side_rows_estimate(left, inputs, scan_stats, view, cancel)?,
            join_side_rows_estimate(right, inputs, scan_stats, view, cancel)?,
        )
        && l != r
    {
        subtree_estimate = Some((l, r));
        build_right = r < l;
    }
    if replayable && subtree_estimate.is_none() {
        if matches!(right.kind, NodeKind::Join { .. })
            && build_within_budget(left, inputs, scan_stats, sources)
        {
            build_right = false;
        } else if matches!(left.kind, NodeKind::Join { .. })
            && build_within_budget(right, inputs, scan_stats, sources)
        {
            build_right = true;
        }
    }
    #[cfg(test)]
    if matches!(right.kind, NodeKind::Join { .. })
        && DIRECT_BOUNDARY.with(|slot| {
            let trace = slot.borrow();
            trace.enabled && trace.force_right_subtree_probe
        })
    {
        build_right = false;
    }
    if DIAG && join_diag_enabled() {
        let leaf_stats = |child: &Node| {
            stored_leaf(child, inputs)
                .and_then(|i| scan_stats[i])
                .map(|s| serde_json::json!({"rows":s.rows,"bytes":s.bytes,"complete":s.complete}))
        };
        let aliases = |child: &Node| {
            sources[child.start..child.end]
                .iter()
                .map(|s| s.alias.as_str())
                .collect::<Vec<_>>()
        };
        eprintln!(
            "{}",
            serde_json::json!({"event":"join_side_admission", "node":[node.start,node.end], "left":aliases(left), "right":aliases(right), "left_stats":leaf_stats(left), "right_stats":leaf_stats(right), "cold_physical_rows_hint":cold_hint, "subtree_rows_estimate":subtree_estimate, "initial_side":if build_right {"right"} else {"left"}, "replayable":replayable, "legacy_retry_left":retry_left, "primary_fallback":retry_filtered_primary})
        );
    }
    let (mut build_node, mut probe_node) = if build_right {
        (right, left)
    } else {
        (left, right)
    };
    if let Some(event) = observation {
        event.set(
            "initial_build_side",
            if build_right { "right" } else { "left" },
        );
    }
    let mut build_rows = Vec::new();
    let mut build_bytes = 0usize;
    let compiled_condition = condition.as_ref().map(|condition| {
        crate::expr::CompiledFilter::compile(condition, Some(&current_schema), context)
    });
    let diag = JoinDiagSlot::<DIAG>::new(observation);
    macro_rules! pair {
        ($timed:expr) => {
            |l: &Row, r: &Row, candidate: bool| -> Result<Option<Row>> {
                check_cancel(cancel)?;
                if let Some(event) = observation {
                    event.add("pair_evaluator_calls", 1);
                }
                if candidate {
                    pairs.set(pairs.get().saturating_add(1));
                    if pairs.get() > MAX_PAIRS {
                        return Err(Error::join_candidate_limit(
                            "join exceeds 1000000 candidate pairs",
                        ));
                    }
                    pair_bytes.set(
                        pair_bytes
                            .get()
                            .saturating_add(row_size(l))
                            .saturating_add(row_size(r)),
                    );
                    if pair_bytes.get() > MAX_PAIR_BYTES {
                        return Err(Error::join_candidate_limit(
                            "join candidate processing exceeds 128 MiB",
                        ));
                    }
                }
                let row = if $timed {
                    diag.materialize(|| {
                        let mut row = l.clone();
                        row.extend(r.iter().cloned());
                        row
                    })
                } else {
                    let mut row = l.clone();
                    row.extend(r.iter().cloned());
                    row
                };
                if let Some(condition) = &compiled_condition
                    && truth(condition.eval_with_prefilter(
                        Some(&current_schema),
                        &row,
                        EvalContext {
                            fulltext_filter: true,
                            ..context
                        },
                    )?)? != Some(true)
                {
                    return Ok(None);
                }
                if let Some(event) = observation {
                    event.add("pair_evaluator_output", 1);
                    event.add("matched_output_rows", 1);
                    event.add("output_rows", 1);
                }
                Ok(Some(row))
            }
        };
    }
    let pair = pair!(false);
    if inherited_filters.is_empty()
        && matches!(view, View::Read(..))
        && let Some(primary) = hash
            .as_ref()
            .and_then(|hash| primary_join_plan(left, right, hash, inputs, sources))
        && sources[primary.target].fulltext_candidates.is_none()
        && let Input::Stored(target_name, false) = &inputs[primary.target]
        && view.column_table(target_name)?.is_none()
        // Selective target predicates first try a bounded hash build. If that
        // build overflows, its retry uses the same exact primary-key lookups.
        && (!primary.target_filtered || retry_filtered_primary)
        && (matches!(mode, Mode::Inner)
            || (matches!(mode, Mode::Left) && primary.target_right)
            || (matches!(mode, Mode::Right) && !primary.target_right))
        && !(primary.target_right == build_right
            && build_within_budget(build_node, inputs, scan_stats, sources))
    {
        if let Some(event) = observation {
            event.set("path", "primary_lookup");
            event.set("candidate_pairs", 0usize);
            event.set("output_rows", 0usize);
            event.set(
                "lookup_target_side",
                if primary.target_right {
                    "right"
                } else {
                    "left"
                },
            );
            event.set("ht_allocated_bytes", serde_json::Value::Null);
            event.set("ht_peak_bytes", serde_json::Value::Null);
            event.set("ht_unavailable_reason", "primary_lookup");
        }
        let (probe_node, target_node) = if primary.target_right {
            (left, right)
        } else {
            (right, left)
        };
        let NodeKind::Leaf {
            predicate: target_predicate,
            columns: target_columns,
            storage_projection: target_storage_projection,
            ..
        } = &target_node.kind
        else {
            unreachable!()
        };
        let Input::Stored(target_name, false) = &inputs[primary.target] else {
            unreachable!()
        };
        let mut target_schema = schema(&sources[primary.target..primary.target + 1]);
        target_schema.primary = sources[primary.target].primary.clone();
        let compiled_target_predicate = target_predicate.as_ref().map(|predicate| {
            crate::expr::CompiledFilter::compile(predicate, Some(&target_schema), context)
        });
        let preserve_probe = matches!(mode, Mode::Left | Mode::Right);
        let full_primary = primary.keys.len() == target_schema.primary.len();
        // Full primary-key lookup can consume the matched columns emitted by
        // a child join without transposing its complete row output. A child
        // that cannot supply a batch asks the enclosing aggregate to retry
        // through the existing row/external path before producing results.
        if batch_emit.is_some()
            && full_primary
            && view.column_table(target_name)?.is_none()
            && matches!(mode, Mode::Inner)
            && !cache_candidate_scans
            && context.outer.is_none()
            && matches!(probe_node.kind, NodeKind::Join { .. })
            && batchable_subtree(probe_node, inputs)
            && crate::batch::DataBatch::supports(&current_schema, None)
        {
            let reader = view.primary_prefix_reader(target_name)?;
            return execute_node(
                observation.and_then(|event| event.invocation()),
                None,
                false,
                probe_node,
                Some(&mut |batch| {
                    let mut output = crate::batch::DataBatch::new_gather(&current_schema)?;
                    let mut output_bytes = 0usize;
                    for offset in 0..batch.rows() {
                        check_cancel(cancel)?;
                        if let Some(event) = observation {
                            event.add("probe_input_rows", 1);
                        }
                        let probe_row = batch.row(offset);
                        let Some(probe_hash) = batch_hash_key(probe_row, &primary.probe_columns)?
                        else {
                            if let Some(event) = observation {
                                event.add("probe_null_keys", 1);
                            }
                            continue;
                        };
                        let values = primary
                            .keys
                            .iter()
                            .map(|&(column, _)| probe_row.value(column).map(|v| v.into_cell()))
                            .collect::<Result<Vec<_>>>()?;
                        if values.contains(&Cell::Null) {
                            continue;
                        }
                        let probe = (0..probe_node.width)
                            .map(|column| probe_row.value(column).map(|v| v.into_cell()))
                            .collect::<Result<Row>>()?;
                        let mut completed = true;
                        if let Some(event) = observation {
                            event.add("lookup_calls", 1);
                        }
                        reader.visit(
                            &target_schema,
                            &values,
                            cancel,
                            target_storage_projection.as_deref(),
                            &mut |(_, target)| {
                                if let Some(event) = observation {
                                    event.add("lookup_returned_rows", 1);
                                }
                                let target = if let Some(columns) = target_columns {
                                    columns
                                        .iter()
                                        .map(|&column| target[column].clone())
                                        .collect()
                                } else {
                                    target
                                };
                                if let Some(predicate) = &compiled_target_predicate
                                    && truth(predicate.eval_with_prefilter(
                                        Some(&target_schema),
                                        &target,
                                        context,
                                    )?)? != Some(true)
                                {
                                    return Ok(true);
                                }
                                if hash_key(&target, &primary.target_columns)?.as_ref()
                                    != Some(&probe_hash)
                                {
                                    if let Some(event) = observation {
                                        event.add("lookup_key_rejected_rows", 1);
                                    }
                                    return Ok(true);
                                }
                                if let Some(event) = observation {
                                    event.add("candidate_pairs", 1);
                                }
                                let (left, right) = if primary.target_right {
                                    (&probe, &target)
                                } else {
                                    (&target, &probe)
                                };
                                if let Some(row) = pair(left, right, false)? {
                                    let charge = row_size(&row).saturating_mul(3);
                                    if charge > crate::batch::BATCH_BYTES {
                                        return Err(Error::resource(
                                            "join batch output exceeds budget",
                                        ));
                                    }
                                    if output.rows() > 0
                                        && (output.rows() == crate::batch::BATCH_ROWS
                                            || charge
                                                > crate::batch::BATCH_BYTES
                                                    .saturating_sub(output_bytes))
                                    {
                                        if !batch_emit.as_deref_mut().unwrap()(&output)? {
                                            completed = false;
                                            return Ok(false);
                                        }
                                        output =
                                            crate::batch::DataBatch::new_gather(&current_schema)?;
                                        output_bytes = 0;
                                    }
                                    output.push_join_match(
                                        probe_row,
                                        None,
                                        &target,
                                        primary.target_right,
                                    )?;
                                    output_bytes = output_bytes.saturating_add(charge);
                                }
                                Ok(true)
                            },
                        )?;
                        if !completed {
                            return Ok(false);
                        }
                    }
                    if output.rows() != 0 {
                        #[cfg(test)]
                        BATCH_DERIVED_TRACE.with(|trace| trace.borrow_mut().0 += 1);
                        if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                            eprintln!("batch_join_primary rows={}", output.rows());
                        }
                        batch_emit.as_deref_mut().unwrap()(&output)
                    } else {
                        Ok(true)
                    }
                }),
                view,
                context,
                cancel,
                depth,
                cache_candidate_scans,
                independent_subqueries,
                false,
                execute_derived,
                execute_system,
                inputs,
                scan_stats,
                sources,
                pairs,
                pair_bytes,
                &[],
                &mut |_| Err(Error::resource("join batch input requires row fallback")),
            );
        }
        let mut last_lookup: Option<(Vec<Cell>, Option<Row>)> = None;
        // Repeated integer probes in subquery-bearing plans can otherwise
        // reread the same primary rows during both candidate and outer scans.
        // This optional cache is confined to this read view and join operator;
        // once full, unseen keys keep using the ordinary point-lookup path.
        let cache_lookups = cache_candidate_scans || context.candidate_primary_in.is_some();
        let mut lookup_cache: HashMap<(bool, u64), Option<Row>> = HashMap::new();
        let mut lookup_bytes = 0usize;
        let mut lookup_probes = 0usize;
        let mut reader = None;
        return execute_node(
            observation.and_then(|event| event.invocation()),
            None,
            false,
            probe_node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            false,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &[],
            &mut |(_, probe)| {
                if let Some(event) = observation {
                    event.add("probe_input_rows", 1);
                }
                let null_probe = |probe: Row| {
                    if primary.target_right {
                        let mut row = probe;
                        row.extend(std::iter::repeat_n(Cell::Null, right.width));
                        row
                    } else {
                        let mut row = vec![Cell::Null; left.width];
                        row.extend(probe);
                        row
                    }
                };
                let values = primary
                    .keys
                    .iter()
                    .map(|&(column, _)| probe[column].clone())
                    .collect::<Vec<_>>();
                let probe_hash = hash_key(&probe, &primary.probe_columns)?;
                if values.contains(&Cell::Null) || probe_hash.is_none() {
                    if let Some(event) = observation {
                        event.add("probe_null_keys", 1);
                    }
                    return if preserve_probe {
                        record_null_output(observation);
                        emit((String::new(), null_probe(probe)))
                    } else {
                        Ok(true)
                    };
                }
                let probe_hash = probe_hash.expect("a null-free probe has a hash key");
                let mut matched = false;
                let mut completed = true;
                let mut visit_target = |target: Row| {
                    if let Some(predicate) = &compiled_target_predicate
                        && truth(predicate.eval_with_prefilter(
                            Some(&target_schema),
                            &target,
                            context,
                        )?)? != Some(true)
                    {
                        return Ok(true);
                    }
                    // Match the ordinary hash path before charging a
                    // candidate: a primary prefix can omit other join keys.
                    if hash_key(&target, &primary.target_columns)?.as_ref() != Some(&probe_hash) {
                        if let Some(event) = observation {
                            event.add("lookup_key_rejected_rows", 1);
                        }
                        return Ok(true);
                    }
                    if let Some(event) = observation {
                        event.add("candidate_pairs", 1);
                    }
                    let (left, right) = if primary.target_right {
                        (&probe, &target)
                    } else {
                        (&target, &probe)
                    };
                    // Exact primary matches are output rows, not candidate
                    // search work. Their destination still charges results.
                    if let Some(row) = pair(left, right, false)? {
                        matched = true;
                        if !emit((String::new(), row))? {
                            completed = false;
                            return Ok(false);
                        }
                    }
                    Ok(true)
                };
                if full_primary && last_lookup.as_ref().is_some_and(|(key, _)| key != &values) {
                    last_lookup = None;
                }
                let cache_key = if cache_lookups && full_primary {
                    lookup_probes = lookup_probes.saturating_add(1);
                    if lookup_probes >= 128 {
                        match values.as_slice() {
                            [Cell::Int(value)] => Some((false, *value as u64)),
                            [Cell::UInt(value)] => Some((true, *value)),
                            _ => None,
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                let cached = cache_key
                    .and_then(|key| lookup_cache.get(&key).cloned())
                    .or_else(|| {
                        full_primary
                            .then(|| last_lookup.as_ref().map(|(_, target)| target.clone()))
                            .flatten()
                    });
                if let Some(target) = cached {
                    if let Some(event) = observation {
                        event.add("lookup_cache_hits", 1);
                    }
                    if let Some(target) = target {
                        visit_target(target)?;
                    }
                } else {
                    if full_primary {
                        last_lookup = Some((values.clone(), None));
                    }
                    let mut visit = |(_, target): (String, Row)| {
                        if let Some(event) = observation {
                            event.add("lookup_returned_rows", 1);
                        }
                        let target = if let Some(columns) = target_columns {
                            columns
                                .iter()
                                .map(|&column| target[column].clone())
                                .collect()
                        } else {
                            target
                        };
                        // Adjacent probes often repeat a full primary key.
                        // Retain one bounded projected row to avoid a seek.
                        if full_primary {
                            if row_size(&target).saturating_add(row_size(&values)) <= MAX_RESULT {
                                if let Some((key, cached)) = &mut last_lookup
                                    && key == &values
                                {
                                    *cached = Some(target.clone());
                                }
                            } else {
                                last_lookup = None;
                            }
                        }
                        visit_target(target)
                    };
                    if let Some(event) = observation {
                        event.add("lookup_calls", 1);
                    }
                    if view.column_table(target_name)?.is_some() {
                        view.for_each_primary_prefix(
                            target_name,
                            &target_schema,
                            &values,
                            cancel,
                            target_storage_projection.as_deref(),
                            &mut visit,
                        )?;
                    } else {
                        let reader = match &mut reader {
                            Some(reader) => reader,
                            slot @ None => slot.insert(view.primary_prefix_reader(target_name)?),
                        };
                        reader.visit(
                            &target_schema,
                            &values,
                            cancel,
                            target_storage_projection.as_deref(),
                            &mut visit,
                        )?;
                    }
                    if let (Some(key), Some((_, target))) = (cache_key, &last_lookup)
                        && !lookup_cache.contains_key(&key)
                    {
                        // Account for hash-table growth as well as the row.
                        // Three slots per entry cover the load factor and a
                        // power-of-two resize; misses remain optional.
                        let bytes = 3 * (std::mem::size_of::<((bool, u64), Option<Row>)>() + 1)
                            + target.as_ref().map_or(0, row_size);
                        if bytes <= MAX_RESULT.saturating_sub(lookup_bytes) {
                            lookup_cache.insert(key, target.clone());
                            lookup_bytes += bytes;
                            if let Some(event) = observation {
                                event.set("lookup_budget_proxy_bytes", lookup_bytes);
                                event
                                    .set("lookup_cache_capacity_elements", lookup_cache.capacity());
                            }
                        }
                    }
                }
                if completed && preserve_probe && !matched {
                    record_null_output(observation);
                    return emit((String::new(), null_probe(probe)));
                }
                Ok(completed)
            },
        );
    }
    let build_limit = join_build_limit()?;
    if let Some(event) = observation {
        event.set("build_budget_bytes", build_limit);
        event.set("active_build_attempt", 1usize);
    }
    let mut build_overflow = false;
    let mut build_workspace = 0usize;
    let mut build_spill: Option<external::BuildSpill> = None;
    let first_attempt = observation.map(|event| event.build_attempt(1));
    if let Some(event) = &first_attempt {
        event.set("build_side", if build_right { "right" } else { "left" });
        event.set("build_input_rows", 0usize);
    }
    #[cfg(test)]
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().push((node.start, node.end, build_right)));
    if DIAG && join_diag_enabled() {
        eprintln!(
            "{}",
            serde_json::json!({"event":"join_build_attempt", "node":[node.start,node.end], "attempt":1, "side":if build_right {"right"} else {"left"}, "carrier":"rows", "budget":build_limit, "primary_fallback":retry_filtered_primary})
        );
    }
    let first_result = execute_node(
        observation.and_then(|event| event.invocation()),
        Some(1),
        false,
        build_node,
        None,
        view,
        context,
        cancel,
        depth,
        cache_candidate_scans,
        independent_subqueries,
        false,
        execute_derived,
        execute_system,
        inputs,
        scan_stats,
        sources,
        pairs,
        pair_bytes,
        &routed_filters(inherited_filters, build_node),
        &mut |(_, row)| {
            if let Some(event) = observation {
                event.add("build_attempt_1_input_rows", 1);
            }
            if let Some(event) = &first_attempt {
                event.add("build_input_rows", 1);
            }
            if let Some(plan) = &hash {
                let columns = if build_right { &plan.right } else { &plan.left };
                if let Some(spill) = &mut build_spill {
                    spill.write(&row, columns, cancel)?;
                    return Ok(true);
                }
                let charge = hash_row_charge(&row, columns);
                if charge > build_limit.saturating_sub(build_workspace) {
                    build_overflow = true;
                    if matches!(build_node.kind, NodeKind::Join { .. }) {
                        let mut spill =
                            external::BuildSpill::new(context, build_right, observation);
                        for buffered in build_rows.drain(..) {
                            spill.write(&buffered, columns, cancel)?;
                        }
                        build_rows = Vec::new();
                        spill.write(&row, columns, cancel)?;
                        build_spill = Some(spill);
                        return Ok(true);
                    }
                    return Ok(false);
                }
                build_workspace += charge;
                build_bytes = build_bytes.saturating_add(row_size(&row));
                build_rows.push(row);
            } else {
                if retry_left && build_bytes.saturating_add(row_size(&row)) > build_limit {
                    build_overflow = true;
                    return Ok(false);
                }
                push(&mut build_rows, row, &mut build_bytes)?;
            }
            Ok(true)
        },
    );
    if let Some(event) = &first_attempt {
        match &first_result {
            Err(error) => {
                event.set("status", "error");
                event.set("error_code", error.code);
            }
            Ok(_) if build_overflow => event.set(
                "status",
                if build_spill.is_some() {
                    "budget_spill"
                } else {
                    "budget_stop"
                },
            ),
            Ok(_) => event.set("status", "build_complete"),
        }
        event.set("build_buffered_rows", build_rows.len());
        event.set("build_budget_proxy_bytes", build_workspace);
    }
    first_result?;
    drop(first_attempt);
    // Preserve the pre-existing fixed-left retry, including its write-view and
    // filtered-primary paths. The additional symmetric retry is read-only and
    // must not run again when the primary fallback re-enters this node.
    let retry_unexecuted_subtree = build_overflow
        && matches!(mode, Mode::Inner)
        && hash.is_some()
        && matches!(view, View::Read(..))
        && context.outer.is_none()
        && !retry_filtered_primary
        && matches!(build_node.kind, NodeKind::Leaf { .. })
        && matches!(probe_node.kind, NodeKind::Join { .. })
        && condition.as_deref().is_none_or(safe_condition)
        && replayable_subtree(
            build_node,
            inputs,
            sources,
            view,
            context,
            node.routed_direction_allowed,
        )?
        && ((replayable && node.routed_direction_allowed)
            || (build_right
                && replayable
                && (cache_candidate_scans || context.candidate_primary_in.is_some())
                && independent_subqueries
                && stored_leaf(build_node, inputs)
                    .and_then(|index| scan_stats[index])
                    .is_some_and(|stats| !stats.complete))
            || (build_right
                && independent_in_build_subtree(probe_node, inputs, sources, view, context)?));
    let column_spill = if build_overflow
        && build_spill.is_none()
        && allow_column_spill
        && matches!(mode, Mode::Inner)
        && batch_emit.is_some()
        && batch_probe_enabled()
        && matches!(view, View::Read(..))
        && context.outer.is_none()
        && !cache_candidate_scans
        && inherited_filters.is_empty()
        && node.start == 0
        && node.end == sources.len()
        && let Some(plan) = hash.as_ref()
        && batch_direct_integer_keys(
            condition.as_deref(),
            left.width,
            &current_schema,
            plan,
            true,
        )
        .is_some()
    {
        external::supports_columns(left, right, plan, view, inputs, sources)?
    } else {
        false
    };
    let retried = retry_unexecuted_subtree
        || (build_overflow
            && matches!(build_node.kind, NodeKind::Leaf { .. })
            && matches!(probe_node.kind, NodeKind::Leaf { .. })
            && context.outer.is_none()
            && condition.as_deref().is_none_or(safe_condition)
            && replayable_subtree(
                build_node,
                inputs,
                sources,
                view,
                context,
                node.routed_direction_allowed,
            )?
            && replayable_subtree(
                probe_node,
                inputs,
                sources,
                view,
                context,
                node.routed_direction_allowed,
            )?
            && (retry_left || (replayable && !retry_filtered_primary)));
    if retried {
        if let Some(event) = observation {
            event.set("build_attempt_1_status", "budget_retry");
            event.set("active_build_attempt", 2usize);
        }
        // clear() retains the potentially large first-side allocation.
        build_rows = Vec::new();
        build_bytes = 0;
        build_workspace = 0;
        build_right = if retry_left && !retry_unexecuted_subtree {
            false
        } else {
            !build_right
        };
        if let Some(event) = observation {
            event.set(
                "build_attempt_2_side",
                if build_right { "right" } else { "left" },
            );
        }
        let second_attempt = observation.map(|event| event.build_attempt(2));
        if let Some(event) = &second_attempt {
            event.set("build_side", if build_right { "right" } else { "left" });
            event.set("build_input_rows", 0usize);
        }
        (build_node, probe_node) = if build_right {
            (right, left)
        } else {
            (left, right)
        };
        build_overflow = false;
        #[cfg(test)]
        BUILD_ATTEMPT_TRACE
            .with(|trace| trace.borrow_mut().push((node.start, node.end, build_right)));
        if DIAG && join_diag_enabled() {
            eprintln!(
                "{}",
                serde_json::json!({"event":"join_build_attempt", "node":[node.start,node.end], "attempt":2, "side":if build_right {"right"} else {"left"}, "carrier":"rows", "budget":build_limit, "legacy":retry_left, "unexecuted_subtree":retry_unexecuted_subtree})
            );
        }
        let filtered_primary_fallback = if let Some(primary) = hash
            .as_ref()
            .and_then(|plan| primary_join_plan(left, right, plan, inputs, sources))
            .filter(|primary| primary.target_filtered)
            && let Input::Stored(name, false) = &inputs[primary.target]
        {
            view.column_table(name)?.is_none()
        } else {
            false
        };
        let second_result = execute_node(
            observation.and_then(|event| event.invocation()),
            Some(2),
            false,
            build_node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            false,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &routed_filters(inherited_filters, build_node),
            &mut |(_, row)| {
                if let Some(event) = observation {
                    event.add("build_attempt_2_input_rows", 1);
                }
                if let Some(event) = &second_attempt {
                    event.add("build_input_rows", 1);
                }
                if let Some(spill) = &mut build_spill {
                    let plan = hash.as_ref().expect("subtree spill requires hash keys");
                    spill.write(
                        &row,
                        if build_right { &plan.right } else { &plan.left },
                        cancel,
                    )?;
                    return Ok(true);
                }
                let charge = hash.as_ref().map_or_else(
                    || row_size(&row),
                    |plan| {
                        hash_row_charge(&row, if build_right { &plan.right } else { &plan.left })
                    },
                );
                if charge > build_limit.saturating_sub(build_workspace) {
                    build_overflow = true;
                    if !column_spill
                        && (retry_unexecuted_subtree
                            || (node.routed_direction_allowed
                                && replayable
                                && !retry_filtered_primary
                                && !filtered_primary_fallback
                                && hash.is_some()))
                    {
                        let plan = hash.as_ref().expect("subtree spill requires hash keys");
                        let columns = if build_right { &plan.right } else { &plan.left };
                        let mut spill =
                            external::BuildSpill::new(context, build_right, observation);
                        for buffered in build_rows.drain(..) {
                            spill.write(&buffered, columns, cancel)?;
                        }
                        build_rows = Vec::new();
                        spill.write(&row, columns, cancel)?;
                        build_spill = Some(spill);
                        return Ok(true);
                    }
                    return Ok(false);
                }
                build_workspace += charge;
                if hash.is_some() {
                    build_bytes = build_bytes.saturating_add(row_size(&row));
                    build_rows.push(row);
                } else {
                    push(&mut build_rows, row, &mut build_bytes)?;
                }
                Ok(true)
            },
        );
        if let Some(event) = &second_attempt {
            match &second_result {
                Err(error) => {
                    event.set("status", "error");
                    event.set("error_code", error.code);
                }
                Ok(_) if build_overflow => event.set(
                    "status",
                    if build_spill.is_some() {
                        "budget_spill"
                    } else {
                        "budget_stop"
                    },
                ),
                Ok(_) => event.set("status", "build_complete"),
            }
            event.set("build_buffered_rows", build_rows.len());
            event.set("build_budget_proxy_bytes", build_workspace);
        }
        second_result?;
    }
    // A large filtered primary target spills both complete projections. Retry
    // this node once with streaming primary lookups before using external JOIN.
    if build_overflow
        && build_spill.is_none()
        && !retry_filtered_primary
        && let Some(primary) = hash
            .as_ref()
            .and_then(|hash| primary_join_plan(left, right, hash, inputs, sources))
        && primary.target_filtered
        && let Input::Stored(target_name, false) = &inputs[primary.target]
        && view.column_table(target_name)?.is_none()
    {
        build_rows.clear();
        if let Some(event) = observation {
            event.set("retry_to", "filtered_primary");
            event.set("retry_reason", "filtered_primary_build_overflow");
            event.set("delivery_accounting", "delegated_to_retry");
        }
        return execute_node(
            observation.and_then(|event| event.invocation()),
            Some(if retried { 2 } else { 1 }),
            false,
            node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            true,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            inherited_filters,
            emit,
        );
    }
    if build_overflow {
        if let Some(event) = observation {
            event.set("candidate_pairs", 0usize);
            event.set("output_rows", 0usize);
        }
        drop(build_rows);
        // This first column-spill slice is restricted to a single direct
        // integer equality over two unfiltered stored leaves. Admission is
        // decided before writing any temporary files.
        if build_spill.is_none()
            && column_spill
            && let Some(plan) = hash.as_ref()
        {
            let result = external::execute_columns(
                left,
                right,
                plan,
                view,
                context,
                cancel,
                inputs,
                sources,
                &pair,
                &mut |batch| batch_emit.as_deref_mut().unwrap()(batch),
                observation,
            );
            match result {
                Ok(Some(completed)) => return Ok(completed),
                Ok(None) => {}
                Err(mut error) => {
                    error.no_batch_retry = true;
                    return Err(error);
                }
            }
        }
        // External partitioning remains the existing row owner. When the
        // enclosing INNER chain can consume batches, gather its output in a
        // separately capped buffer; an oversized row requests the ordinary
        // row retry before any grouped result is emitted.
        const SPILL_BATCH_BYTES: usize = 64 * 1024;
        #[cfg(test)]
        let spill_batch_limit =
            SPILL_BATCH_BYTES.min(TEST_SPILL_BATCH_LIMIT.with(|limit| limit.get()));
        #[cfg(not(test))]
        let spill_batch_limit = SPILL_BATCH_BYTES;
        if matches!(mode, Mode::Inner)
            && batch_emit.is_some()
            && crate::batch::DataBatch::supports(&current_schema, None)
        {
            let mut output = crate::batch::DataBatch::new_gather(&current_schema)?;
            let mut bytes = 0usize;
            let mut send = |(_, row): (String, Row)| {
                check_cancel(cancel)?;
                let charge = row_size(&row).saturating_mul(3);
                if charge > spill_batch_limit {
                    return Err(Error::resource("external join batch row exceeds budget"));
                }
                if output.rows() > 0
                    && (output.rows() == crate::batch::BATCH_ROWS
                        || charge > spill_batch_limit.saturating_sub(bytes))
                {
                    if !batch_emit.as_deref_mut().unwrap()(&output)? {
                        return Ok(false);
                    }
                    output = crate::batch::DataBatch::new_gather(&current_schema)?;
                    bytes = 0;
                }
                for (column, value) in row.iter().enumerate() {
                    output.push_projected_value(column, value)?;
                }
                output.finish_projected_row();
                bytes = bytes.saturating_add(charge);
                Ok(true)
            };
            let completed = external::execute(
                left,
                right,
                *mode,
                hash.as_ref().expect("external join requires hash keys"),
                view,
                context,
                cancel,
                depth,
                cache_candidate_scans,
                independent_subqueries,
                execute_derived,
                execute_system,
                inputs,
                scan_stats,
                sources,
                pairs,
                pair_bytes,
                inherited_filters,
                build_spill,
                &pair,
                &mut send,
                observation,
            )?;
            if completed && output.rows() > 0 {
                #[cfg(test)]
                BATCH_SPILL_TRACE.with(|trace| trace.set(trace.get() + 1));
                if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                    eprintln!("batch_join_spill_output rows={}", output.rows());
                }
                return emit_final_spill_batch(observation, || {
                    batch_emit.as_deref_mut().unwrap()(&output)
                });
            }
            return Ok(completed);
        }
        return external::execute(
            left,
            right,
            *mode,
            hash.as_ref().expect("external join requires hash keys"),
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            inherited_filters,
            build_spill,
            &pair,
            emit,
            observation,
        );
    }
    let mut matched = vec![false; build_rows.len()];
    if let Some(plan) = hash {
        if let Some(event) = observation {
            event.set("candidate_pairs", 0usize);
            event.set("output_rows", 0usize);
        }
        let pair = pair!(DIAG);
        #[cfg(test)]
        HASH_BUILD_TRACE.with(|trace| {
            let aliases = |side: &Node| {
                sources[side.start..side.end]
                    .iter()
                    .map(|source| source.alias.clone())
                    .collect()
            };
            let build: Vec<String> = aliases(build_node);
            crate::exec_guard::record_hash_build(build.clone());
            trace.borrow_mut().push((build, aliases(probe_node)));
        });
        let (build_columns, probe_columns) = if build_right {
            (&plan.right, &plan.left)
        } else {
            (&plan.left, &plan.right)
        };
        let build_schema = schema(&sources[build_node.start..build_node.end]);
        if let Some(event) = observation {
            event.set("path", "memory_hash");
        }
        let table = build_hash(
            &build_rows,
            build_columns,
            &build_schema,
            build_bytes,
            build_limit.saturating_sub(build_workspace),
            cancel,
            observation,
            None,
        )?;
        if let Some(event) = observation {
            event.set("path", "memory_hash");
            event.set("build_side", if build_right { "right" } else { "left" });
            event.set("build_buffered_rows", build_rows.len());
            event.set(
                "build_retained_rows",
                table.selections.iter().map(Vec::len).sum::<usize>(),
            );
            event.set(
                "build_null_keys",
                build_rows
                    .len()
                    .saturating_sub(table.selections.iter().map(Vec::len).sum::<usize>()),
            );
            event.set("build_budget_proxy_bytes", build_workspace);
            event.set(
                "build_materialized_row_representation_bytes",
                build_rows.iter().map(row_size).sum::<usize>(),
            );
            event.set(
                "build_matched_row_representation_bytes",
                table
                    .selections
                    .iter()
                    .flatten()
                    .map(|&i| row_size(&build_rows[i]))
                    .sum::<usize>(),
            );
            event.set(
                "selection_index_used_bytes",
                table
                    .selections
                    .iter()
                    .map(|v| v.len() * std::mem::size_of::<usize>())
                    .sum::<usize>(),
            );
            event.set("hash_distinct_keys", table.groups.len());
            event.set("hash_map_capacity_elements", table.groups.capacity());
            event.set(
                "selection_outer_capacity_bytes",
                table.selections.capacity() * std::mem::size_of::<Vec<usize>>(),
            );
            event.set(
                "selection_index_capacity_bytes",
                table
                    .selections
                    .iter()
                    .map(|v| v.capacity() * std::mem::size_of::<usize>())
                    .sum::<usize>(),
            );
            let cell_payload = |cell: &Cell| match cell {
                Cell::Decimal(v)
                | Cell::Date(v)
                | Cell::DateTime(v)
                | Cell::Timestamp(v)
                | Cell::Json(v)
                | Cell::Text(v) => v.capacity(),
                Cell::Binary(v) => v.capacity(),
                Cell::Vector(v) => v.capacity() * std::mem::size_of::<f32>(),
                Cell::Vector64(v) => v.capacity() * std::mem::size_of::<f64>(),
                _ => 0,
            };
            let key_payload = |key: &crate::keys::EqualityKey| match key {
                crate::keys::EqualityKey::Decimal(v)
                | crate::keys::EqualityKey::Date(v)
                | crate::keys::EqualityKey::DateTime(v)
                | crate::keys::EqualityKey::Timestamp(v)
                | crate::keys::EqualityKey::Text(v) => v.capacity(),
                crate::keys::EqualityKey::Binary(v) => v.capacity(),
                _ => 0,
            };
            event.set(
                "build_row_outer_capacity_bytes",
                build_rows.capacity() * std::mem::size_of::<Row>(),
            );
            event.set(
                "build_row_cell_capacity_bytes",
                build_rows
                    .iter()
                    .map(|row| row.capacity() * std::mem::size_of::<Cell>())
                    .sum::<usize>(),
            );
            event.set(
                "build_row_payload_capacity_bytes",
                build_rows.iter().flatten().map(cell_payload).sum::<usize>(),
            );
            let key_payload_len = |key: &crate::keys::EqualityKey| match key {
                crate::keys::EqualityKey::Decimal(v)
                | crate::keys::EqualityKey::Date(v)
                | crate::keys::EqualityKey::DateTime(v)
                | crate::keys::EqualityKey::Timestamp(v)
                | crate::keys::EqualityKey::Text(v) => v.len(),
                crate::keys::EqualityKey::Binary(v) => v.len(),
                _ => 0,
            };
            event.set(
                "hash_key_heap_used_representation_bytes",
                table
                    .keys()
                    .map(|key| match key {
                        HashKey::Scalar(key) => key_payload_len(key),
                        HashKey::Row(keys) => {
                            keys.len() * std::mem::size_of::<crate::keys::EqualityKey>()
                                + keys.iter().map(key_payload_len).sum::<usize>()
                        }
                    })
                    .sum::<usize>(),
            );
            event.set(
                "hash_key_heap_capacity_bytes",
                table
                    .keys()
                    .map(|key| match key {
                        HashKey::Scalar(key) => key_payload(key),
                        HashKey::Row(keys) => {
                            keys.capacity() * std::mem::size_of::<crate::keys::EqualityKey>()
                                + keys.iter().map(key_payload).sum::<usize>()
                        }
                    })
                    .sum::<usize>(),
            );
            event.set("build_encoded_bytes", serde_json::Value::Null);
            event.set("ht_allocated_bytes", serde_json::Value::Null);
            event.set("ht_peak_bytes", serde_json::Value::Null);
        }
        if DIAG && join_diag_enabled() {
            use std::io::Write;
            let bindings = |side: &Node, columns: &[usize]| {
                columns
                    .iter()
                    .map(|&column| {
                        let mut offset = column;
                        for source in &sources[side.start..side.end] {
                            if let Some(field) = source.fields.get(offset) {
                                return format!("{}.{}", source.alias, field.name);
                            }
                            offset -= source.fields.len();
                        }
                        format!("<unresolved:{column}>")
                    })
                    .collect::<Vec<_>>()
            };
            let record = serde_json::json!({
                "event": "join_hash_binding", "build": bindings(build_node, build_columns),
                "probe": bindings(probe_node, probe_columns), "build_rows": build_rows.len(),
                "build_distinct": table.len(), "build_range": [build_node.start, build_node.end],
                "probe_range": [probe_node.start, probe_node.end],
            });
            let _ = writeln!(std::io::stderr().lock(), "join_hash_binding {record}");
        }
        diag.start(*mode, build_rows.len());
        if matches!(mode, Mode::Inner)
            && table.is_empty()
            && let Some(index) = stored_leaf(probe_node, inputs)
            && let Input::Stored(name, false) = &inputs[index]
            && view.virtual_system_table(name)?.is_none()
        {
            #[cfg(test)]
            if !crate::exec_guard::runtime_filter_disabled() {
                check_cancel(cancel)?;
                diag.update(|d| d.rf_enabled = true);
                RUNTIME_FILTER_TRACE.with(|trace| trace.borrow_mut().0 += 1);
                crate::exec_guard::record_rf_drop_op();
                return Ok(true);
            }
            #[cfg(not(test))]
            {
                check_cancel(cancel)?;
                diag.update(|d| d.rf_enabled = true);
                return Ok(true);
            }
        }
        // Once built, the hash table gives the exact number of distinct,
        // non-NULL build keys. Probe row count remains the general heuristic;
        // a complete small leaf can additionally supply its exact NDV below.
        // Missing estimates keep the existing fallback; EXPLAIN reports estimates.
        let estimate = runtime_filter_estimate(build_node, probe_node, inputs, scan_stats)
            .map(|(_, probe, reduced)| (table.len() as f64, probe, reduced));
        let column_filter = if table.len() > RUNTIME_FILTER_MAX_KEYS
            && let Some(index) = stored_leaf(probe_node, inputs)
            && let Input::Stored(name, false) = &inputs[index]
        {
            view.column_table(name)?.is_some()
        } else {
            false
        };
        let mut probe_prefilter = (matches!(mode, Mode::Inner)
            && (table.len() <= RUNTIME_FILTER_MAX_KEYS || column_filter)
            && runtime_filter_worthwhile(estimate))
        .then(|| join_probe_prefilter(probe_node, inputs, sources, probe_columns, &table))
        .flatten();
        if probe_prefilter.is_none()
            && node.cascade_allowed
            && matches!(mode, Mode::Inner)
            && matches!(probe_node.kind, NodeKind::Join { .. })
            && matches!(view, View::Read(..))
            && !cache_candidate_scans
            && context.outer.is_none()
            && table.len() <= RUNTIME_FILTER_MAX_KEYS
            && let ([build_col], [probe_col]) = (build_columns.as_slice(), probe_columns.as_slice())
            && let Some((leaf, leaf_column)) =
                cascade_target(probe_node, inputs, sources, view, *probe_col)
            && let NodeKind::Leaf { index, .. } = leaf.kind
            && let Input::Stored(name, false) = &inputs[index]
            && view.temporary(name)?.is_none()
            && view.virtual_system_table(name)?.is_none()
            && sources[index].fields[leaf_column].kind == build_schema.fields[*build_col].kind
            && matches!(
                build_schema.fields[*build_col].kind,
                Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int8 | Kind::Int16
            )
        {
            probe_prefilter = join_probe_prefilter(leaf, inputs, sources, &[leaf_column], &table);
            if let Some(filter) = &mut probe_prefilter {
                #[cfg(test)]
                CASCADE_CREATED_TRACE.with(|trace| trace.set(trace.get() + 1));
                // The cascade is scoped to this completed hash table. Do not
                // retain the optional scan-cache copy of the key set.
                filter.cache_key = None;
                if DIAG && join_diag_enabled() {
                    let mut offset = *build_col;
                    let mut build = String::new();
                    for source in &sources[build_node.start..build_node.end] {
                        if let Some(field) = source.fields.get(offset) {
                            build = format!("{}.{}", source.alias, field.name);
                            break;
                        }
                        offset -= source.fields.len();
                    }
                    filter.metrics = Some(CascadeMetrics {
                        build,
                        probe: format!(
                            "{}.{}",
                            sources[index].alias, sources[index].fields[leaf_column].name
                        ),
                        distinct: table.len(),
                        hits: SharedCell::new(0),
                        rejects: SharedCell::new(0),
                    });
                }
            }
        }
        #[cfg(test)]
        if crate::exec_guard::runtime_filter_disabled() {
            probe_prefilter = None;
        }
        if let Some(prefilter) = &probe_prefilter
            && let Some(ndv) = complete_probe_ndv(
                probe_node, inputs, sources, scan_stats, prefilter, view, cancel,
            )?
            && (ndv == 0 || table.len() as f64 / ndv as f64 >= 0.1)
        {
            probe_prefilter = None;
        }
        if let Some(prefilter) = &mut probe_prefilter {
            let probe_schema = schema(&sources[probe_node.start..probe_node.end]);
            prefilter.column_prune = runtime_column_prune(
                &build_rows,
                build_columns,
                &build_schema,
                probe_columns,
                &probe_schema,
                &prefilter.columns,
                cancel,
            )?;
        }
        #[cfg(test)]
        {
            RUNTIME_FILTER_TRACE.with(|trace| {
                let mut trace = trace.borrow_mut();
                if probe_prefilter.is_some() {
                    trace.1 += 1;
                } else {
                    trace.2 += 1;
                }
            });
            if probe_prefilter.is_some() {
                crate::exec_guard::record_rf_in_op();
            } else {
                crate::exec_guard::record_rf_unfiltered_op();
            }
        }
        diag.update(|d| d.rf_enabled = probe_prefilter.is_some());
        // Outer joins must retain every probe row; this mapping is used only
        // to locate key columns and never filters the scan.
        let authoritative_probe = if matches!(view, View::Read(..))
            && let NodeKind::Leaf { index, .. } = &probe_node.kind
            && let Input::Stored(name, false) = &inputs[*index]
            && view.temporary(name)?.is_none()
            && view.virtual_system_table(name)?.is_none()
        {
            view.column_table(name)?.is_some()
        } else {
            false
        };
        let outer_batch_keys = (!matches!(mode, Mode::Inner)
            && table.len() <= RUNTIME_FILTER_MAX_KEYS)
            .then(|| join_probe_prefilter(probe_node, inputs, sources, probe_columns, &table))
            .flatten();
        // PASS does not publish a filter. The authoritative column path also
        // evaluates supported leaf predicates before looking up each row.
        let probe_schema = schema(&sources[probe_node.start..probe_node.end]);
        let pass_batch_keys = (matches!(mode, Mode::Inner)
            && (batch_emit.is_some() || authoritative_probe)
            && probe_prefilter.is_none()
            && matches!(&probe_node.kind, NodeKind::Leaf { predicate, .. }
                if predicate.is_none() || authoritative_probe && predicate.as_deref().is_some_and(simple_batch_predicate))
            && build_columns
                .iter()
                .zip(probe_columns)
                .all(|(&build, &probe)| {
                    build_schema.fields[build].kind == probe_schema.fields[probe].kind
                        && matches!(
                            build_schema.fields[build].kind,
                            Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int8 | Kind::Int16
                        )
                }))
        .then(|| leaf_key_mapping(probe_node, inputs, sources, probe_columns))
        .flatten();
        let batch_keys = probe_prefilter
            .as_ref()
            .or(outer_batch_keys.as_ref())
            .map(|filter| filter.columns.as_slice())
            .or_else(|| {
                pass_batch_keys
                    .as_ref()
                    .map(|(_, _, columns)| columns.as_slice())
            });
        let authoritative_keys =
            (authoritative_probe && batch_keys.is_none() && !matches!(mode, Mode::Inner))
                .then(|| leaf_key_mapping(probe_node, inputs, sources, probe_columns))
                .flatten();
        let batch_keys = batch_keys.or_else(|| {
            authoritative_keys
                .as_ref()
                .map(|(_, _, columns)| columns.as_slice())
        });
        // Batch lookup returns build buckets before materializing probe rows.
        // Keep cached scans and row identities on their existing paths. Hash
        // keys use the same encoding as row probes; a deterministic leaf filter
        // is evaluated on the compact source row before emitting any match.
        let mut probe_filters = routed_filters(inherited_filters, probe_node);
        if (probe_filters.is_empty() || matches!(mode, Mode::Inner))
            && batch_probe_enabled()
            && matches!(view, View::Read(..))
            && !cache_candidate_scans
            && let Some(batch_keys) = batch_keys
            && let NodeKind::Leaf {
                index,
                predicate,
                columns,
                storage_projection,
            } = &probe_node.kind
            && (matches!(mode, Mode::Inner) || predicate.is_none())
            && predicate.as_deref().is_none_or(simple_batch_predicate)
            && !sources[*index].row_key
            && sources[*index].fulltext_candidates.is_none()
            && let Input::Stored(name, false) = &inputs[*index]
            && execute_system(name)?.is_none()
            && view.temporary(name)?.is_none()
            && {
                let mut pk_schema = schema(&sources[*index..*index + 1]);
                pk_schema.primary = sources[*index].primary.clone();
                crate::expr::primary_key_prefix(predicate.as_deref(), &pk_schema, context).is_none()
            }
        {
            let stored = view.schema(name)?;
            let projection = storage_projection.as_deref();
            // A sealed Rocks block can be decoded before it is split into
            // execution batches. Reserve for vector slots and bounded values;
            // variable text additionally requires complete, snapshot-local row
            // statistics, so a large or incomplete scan keeps the row path.
            let scan_rows = crate::storage::column_blocks::PHYSICAL_ROWS;
            let mut selected_columns = 0usize;
            let mut extra_per_row = 0usize;
            let mut text_projection = false;
            let bounded_projection = stored.fields.iter().enumerate().all(|(index, field)| {
                if projection.is_some_and(|projection| !projection[index]) {
                    return true;
                }
                selected_columns += 1;
                match &field.kind {
                    kind if kind.is_integer() => true,
                    Kind::Bool | Kind::Float | Kind::Float32 | Kind::Time(_) => true,
                    Kind::Date => {
                        extra_per_row = extra_per_row.saturating_add(40);
                        true
                    }
                    Kind::Decimal(precision, _) if *precision <= 38 => {
                        // The vector uses DecimalValue slots, and a decimal
                        // that does not fit the fixed representation owns a
                        // canonical string bounded by precision, sign and dot.
                        extra_per_row = extra_per_row.saturating_add(
                            std::mem::size_of::<crate::batch::DecimalValue>()
                                .saturating_add(precision.saturating_add(2))
                                .saturating_sub(24),
                        );
                        true
                    }
                    kind if kind.is_text() => {
                        text_projection = true;
                        true
                    }
                    _ => false,
                }
            });
            let text_allowance = if text_projection && bounded_projection && !authoritative_probe {
                let stats = view.scan_stats(name, cancel, crate::batch::BATCH_ROWS * 8)?;
                stats.complete.then(|| {
                    usize::try_from(stats.bytes)
                        .unwrap_or(usize::MAX)
                        .saturating_mul(2)
                })
            } else {
                Some(0)
            };
            let scan_allowance = if authoritative_probe {
                crate::batch::BATCH_BYTES.saturating_mul(2).saturating_add(
                    crate::batch::BATCH_ROWS * std::mem::size_of::<Option<&[usize]>>(),
                )
            } else {
                crate::batch::BATCH_BYTES
                    .saturating_add(
                        scan_rows
                            .saturating_mul(selected_columns)
                            .saturating_mul(24),
                    )
                    .saturating_add(scan_rows.saturating_mul(extra_per_row))
                    .saturating_add(text_allowance.unwrap_or(usize::MAX))
                    .saturating_add(
                        crate::batch::BATCH_ROWS * std::mem::size_of::<Option<&[usize]>>(),
                    )
            };
            if bounded_projection
                && scan_allowance <= MAX_RESULT
                && scan_allowance <= build_limit.saturating_sub(build_workspace)
                && crate::batch::DataBatch::supports(&stored, projection)
            {
                let source_schema = schema(&sources[*index..*index + 1]);
                let compiled_predicate = predicate.as_ref().map(|predicate| {
                    crate::expr::CompiledFilter::compile(predicate, Some(&source_schema), context)
                });
                let batch_predicate = predicate.as_deref().and_then(|predicate| {
                    batch_leaf_filter(predicate, columns.as_deref(), &stored, context)
                });
                let mut column_prune = if authoritative_probe && predicate.is_some() {
                    // A leaf predicate may report an error on a row ahead of
                    // a later conjunct; keep only RF block pruning that the
                    // row path applies ahead of leaf evaluation.
                    Vec::new()
                } else {
                    batch_predicate
                        .as_ref()
                        .map_or_else(Vec::new, |(filter, schema)| {
                            filter.column_prune(schema, context)
                        })
                };
                if matches!(mode, Mode::Inner)
                    && let Some(filter) = &probe_prefilter
                {
                    column_prune.extend(filter.column_prune.iter().cloned());
                }
                for filter in &probe_filters {
                    column_prune.extend(filter.column_prune.iter().cloned());
                }
                #[cfg(test)]
                CASCADE_FILTER_WIDTH_TRACE.with(|width| {
                    width.set(
                        width
                            .get()
                            .max(probe_filters.len() + usize::from(probe_prefilter.is_some())),
                    );
                });
                let mut completed = true;
                let preserve_probe = if build_right {
                    matches!(mode, Mode::Left | Mode::Full)
                } else {
                    matches!(mode, Mode::Right)
                };
                let mut batch_count = 0usize;
                let mut input_rows = 0usize;
                let mut materialized = 0usize;
                let mut typed_filter_rows = 0usize;
                let output_allowance = build_limit
                    .saturating_sub(build_workspace)
                    .saturating_sub(scan_allowance)
                    .min(crate::batch::BATCH_BYTES);
                let gather = batch_emit.is_some()
                    && matches!(mode, Mode::Inner)
                    && output_allowance > 0
                    && crate::batch::DataBatch::supports(&current_schema, None);
                let mut output_batch = if gather {
                    Some(crate::batch::DataBatch::new_gather(&current_schema)?)
                } else {
                    None
                };
                let mut output_bytes = 0usize;
                let mut consume = |delivery| {
                    if let Some(event) = observation {
                        let rows = match &delivery {
                            crate::storage::ColumnProbeDelivery::Batch(batch) => batch.rows(),
                            crate::storage::ColumnProbeDelivery::Wide(_) => 1,
                        };
                        event.add("column_probe_delivered_rows", rows);
                        event.add("column_probe_deliveries", 1);
                    }
                    let batch = match delivery {
                        crate::storage::ColumnProbeDelivery::Batch(batch) => batch,
                        crate::storage::ColumnProbeDelivery::Wide(mut row) => {
                            check_cancel(cancel)?;
                            #[cfg(test)]
                            TEST_COLUMN_PROBE_WIDE.with(|count| count.set(count.get() + 1));
                            if let Some(output) = &mut output_batch
                                && output.rows() > 0
                            {
                                if !batch_emit.as_deref_mut().unwrap()(output)? {
                                    completed = false;
                                    return Ok(false);
                                }
                                *output = crate::batch::DataBatch::new_gather(&current_schema)?;
                                output_bytes = 0;
                            }
                            input_rows += 1;
                            diag.update(|d| d.probe_rows_in += 1);
                            let check_key_workspace = |row: &Row,
                                                       key_cols: &[usize]|
                             -> Result<()> {
                                let key_bytes = key_cols.iter().fold(0usize, |acc, &col| {
                                    acc.saturating_add(
                                        std::mem::size_of::<crate::keys::EqualityKey>(),
                                    )
                                    .saturating_add(crate::aggregate::payload(&row[col]))
                                });
                                if row_size(row)
                                    .saturating_add(key_bytes)
                                    .saturating_add(output_bytes)
                                    > build_limit.saturating_sub(build_workspace)
                                {
                                    let mut error =
                                        Error::resource("join probe workspace exceeds budget");
                                    error.no_batch_retry = true;
                                    return Err(error);
                                }
                                Ok(())
                            };
                            if let Some(filter) = probe_prefilter.as_ref() {
                                check_key_workspace(&row, batch_keys)?;
                                if !filter.accepts(hash_key(&row, batch_keys)?) {
                                    return Ok(true);
                                }
                            }
                            let mut probe: Row = if let Some(columns) = columns {
                                columns
                                    .iter()
                                    .map(|&column| std::mem::replace(&mut row[column], Cell::Null))
                                    .collect()
                            } else {
                                std::mem::take(&mut row)
                            };
                            materialized += 1;
                            if let Some(predicate) = &compiled_predicate
                                && truth(predicate.eval_with_prefilter(
                                    Some(&source_schema),
                                    &probe,
                                    context,
                                )?)? != Some(true)
                            {
                                return Ok(true);
                            }
                            if let Some(columns) = columns {
                                for (&column, value) in columns.iter().zip(&mut probe) {
                                    std::mem::swap(&mut row[column], value);
                                }
                            } else {
                                std::mem::swap(&mut row, &mut probe);
                            }
                            check_key_workspace(&row, batch_keys)?;
                            let bucket = {
                                let key =
                                    observed_probe_key(hash_key(&row, batch_keys)?, observation);
                                key.as_ref().and_then(|key| table.get(key))
                            };
                            let accepted =
                                probe_filters.iter().try_fold(true, |accepted, filter| {
                                    check_cancel(cancel)?;
                                    if !accepted {
                                        return Ok::<_, Error>(false);
                                    }
                                    check_key_workspace(&row, &filter.columns)?;
                                    Ok(filter.accepts(hash_key(&row, &filter.columns)?))
                                })?;
                            if !accepted || (bucket.is_none() && !preserve_probe) {
                                return Ok(true);
                            }
                            if let Some(columns) = columns {
                                for (&column, value) in columns.iter().zip(&mut probe) {
                                    std::mem::swap(&mut row[column], value);
                                }
                            } else {
                                std::mem::swap(&mut row, &mut probe);
                            }
                            #[cfg(test)]
                            {
                                RUNTIME_FILTER_TRACE.with(|trace| trace.borrow_mut().3 += 1);
                                crate::exec_guard::record_rf_probe_rows(1);
                            }
                            let mut any = false;
                            for &index in bucket.into_iter().flatten() {
                                check_cancel(cancel)?;
                                if let Some(event) = observation {
                                    event.add("candidate_pairs", 1);
                                }
                                let build = &build_rows[index];
                                // Both the scanner batch and output_batch have
                                // already been flushed before delivering a wide
                                // row, so only live probe/pair allocations count.
                                let pair_workspace = row_size(&probe)
                                    .saturating_mul(2)
                                    .saturating_add(row_size(build))
                                    .saturating_add(output_bytes);
                                if pair_workspace > build_limit.saturating_sub(build_workspace) {
                                    let mut error =
                                        Error::resource("join probe workspace exceeds budget");
                                    error.no_batch_retry = true;
                                    return Err(error);
                                }
                                let (l, r) = if build_right {
                                    (&probe, build)
                                } else {
                                    (build, &probe)
                                };
                                if let Some(row) = pair(l, r, false)? {
                                    if !any {
                                        diag.update(|d| d.probe_rows_matched += 1);
                                    }
                                    any = true;
                                    matched[index] = true;
                                    if !emit((String::new(), row))? {
                                        completed = false;
                                        return Ok(false);
                                    }
                                }
                            }
                            if !any && preserve_probe {
                                let pad_width = if build_right { right.width } else { left.width };
                                let null_pad_workspace = row_size(&probe)
                                    .saturating_add(
                                        pad_width.saturating_mul(std::mem::size_of::<Cell>()),
                                    )
                                    .saturating_add(output_bytes);
                                if null_pad_workspace > build_limit.saturating_sub(build_workspace)
                                {
                                    let mut error =
                                        Error::resource("join probe workspace exceeds budget");
                                    error.no_batch_retry = true;
                                    return Err(error);
                                }
                                let row = if build_right {
                                    let mut row = probe;
                                    row.extend(std::iter::repeat_n(Cell::Null, right.width));
                                    row
                                } else {
                                    let mut row = vec![Cell::Null; left.width];
                                    row.extend(probe);
                                    row
                                };
                                record_null_output(observation);
                                if !emit((String::new(), row))? {
                                    completed = false;
                                    return Ok(false);
                                }
                            }
                            return Ok(true);
                        }
                    };
                    check_cancel(cancel)?;
                    // The scanner bounds batches to BATCH_ROWS. Keeping the
                    // selections on the stack adds no per-row allocation.
                    let mut selections: [Option<&[usize]>; crate::batch::BATCH_ROWS] =
                        [None; crate::batch::BATCH_ROWS];
                    if batch.rows() > selections.len() {
                        return Err(storage("batch probe exceeds row limit"));
                    }
                    batch_count += 1;
                    #[cfg(test)]
                    TEST_COLUMN_PROBE_SEEN.with(|count| count.set(count.get() + 1));
                    input_rows += batch.rows();
                    diag.update(|d| {
                        d.probe_batches += 1;
                        d.used_batch_probe = true;
                    });
                    let ordered_predicate = authoritative_probe
                        && compiled_predicate.is_some()
                        && probe_prefilter.is_none();
                    // With a leaf predicate, evaluate it before deriving that
                    // row's key so their first error follows row scan order.
                    if !ordered_predicate
                        && let [column] = batch_keys
                        && let Some((values, valid)) = batch.signed_column_bits(*column)
                    {
                        for (offset, &value) in values.iter().enumerate() {
                            check_cancel(cancel)?;
                            diag.update(|d| d.probe_rows_in += 1);
                            if valid
                                .is_none_or(|bits| bits[offset / 64] & (1 << (offset % 64)) != 0)
                            {
                                let key = HashKey::Scalar(crate::keys::EqualityKey::Int(value));
                                selections[offset] = table.get(&key).map(Vec::as_slice);
                            } else if let Some(event) = observation {
                                event.add("probe_null_keys_at_lookup", 1);
                            }
                        }
                    } else if !ordered_predicate {
                        for (offset, selection) in selections[..batch.rows()].iter_mut().enumerate()
                        {
                            check_cancel(cancel)?;
                            diag.update(|d| d.probe_rows_in += 1);
                            if let Some(key) = observed_probe_key(
                                batch_hash_key(batch.row(offset), batch_keys)?,
                                observation,
                            ) {
                                *selection = table.get(&key).map(Vec::as_slice);
                            }
                        }
                    }
                    'probe: for (offset, bucket) in selections[..batch.rows()].iter().enumerate() {
                        let batch_row = batch.row(offset);
                        if probe_prefilter.is_some() && bucket.is_none() {
                            continue;
                        }
                        let mut early_probe = None;
                        if authoritative_probe && let Some(predicate) = &compiled_predicate {
                            check_cancel(cancel)?;
                            if let Some((filter, filter_schema)) = &batch_predicate {
                                typed_filter_rows += 1;
                                if filter.eval_batch(Some(filter_schema), batch_row, context)?
                                    != Some(true)
                                {
                                    continue;
                                }
                            } else {
                                let probe = if let Some(columns) = columns {
                                    columns
                                        .iter()
                                        .map(|&column| {
                                            batch_row
                                                .value(column)
                                                .map(crate::batch::BatchValue::into_cell)
                                        })
                                        .collect::<Result<Row>>()?
                                } else {
                                    (0..stored.fields.len())
                                        .map(|column| {
                                            batch_row
                                                .value(column)
                                                .map(crate::batch::BatchValue::into_cell)
                                        })
                                        .collect::<Result<Row>>()?
                                };
                                materialized += 1;
                                if truth(predicate.eval_with_prefilter(
                                    Some(&source_schema),
                                    &probe,
                                    context,
                                )?)? != Some(true)
                                {
                                    continue;
                                }
                                early_probe = Some(probe);
                            }
                        }
                        let bucket = if ordered_predicate {
                            diag.update(|d| d.probe_rows_in += 1);
                            observed_probe_key(batch_hash_key(batch_row, batch_keys)?, observation)
                                .and_then(|key| table.get(&key).map(Vec::as_slice))
                        } else {
                            *bucket
                        };
                        for filter in &probe_filters {
                            check_cancel(cancel)?;
                            if !filter.accepts(batch_hash_key(batch_row, &filter.columns)?) {
                                continue 'probe;
                            }
                        }
                        if bucket.is_none() && !preserve_probe {
                            continue;
                        }
                        check_cancel(cancel)?;
                        if !authoritative_probe
                            && let Some((filter, filter_schema)) = &batch_predicate
                        {
                            typed_filter_rows += 1;
                            if filter.eval_batch(Some(filter_schema), batch_row, context)?
                                != Some(true)
                            {
                                continue;
                            }
                        }
                        let probe = if let Some(probe) = early_probe {
                            probe
                        } else {
                            diag.materialize(|| -> Result<Row> {
                                Ok(if let Some(columns) = columns {
                                    columns
                                        .iter()
                                        .map(|&column| {
                                            batch_row
                                                .value(column)
                                                .map(crate::batch::BatchValue::into_cell)
                                        })
                                        .collect::<Result<Row>>()?
                                } else {
                                    (0..stored.fields.len())
                                        .map(|column| {
                                            batch_row
                                                .value(column)
                                                .map(crate::batch::BatchValue::into_cell)
                                        })
                                        .collect::<Result<Row>>()?
                                })
                            })?
                        };
                        if !authoritative_probe
                            || compiled_predicate.is_none()
                            || batch_predicate.is_some()
                        {
                            materialized += 1;
                        }
                        if !authoritative_probe
                            && batch_predicate.is_none()
                            && let Some(predicate) = &compiled_predicate
                            && truth(predicate.eval_with_prefilter(
                                Some(&source_schema),
                                &probe,
                                context,
                            )?)? != Some(true)
                        {
                            continue;
                        }
                        #[cfg(test)]
                        {
                            RUNTIME_FILTER_TRACE.with(|trace| trace.borrow_mut().3 += 1);
                            crate::exec_guard::record_rf_probe_rows(1);
                        }
                        let mut any = false;
                        for &index in bucket.unwrap_or(&[]) {
                            check_cancel(cancel)?;
                            if let Some(event) = observation {
                                event.add("candidate_pairs", 1);
                            }
                            let build = &build_rows[index];
                            if authoritative_probe {
                                let pair_workspace = scan_allowance
                                    .saturating_add(output_bytes)
                                    .saturating_add(row_size(&probe).saturating_mul(2))
                                    .saturating_add(row_size(build));
                                if pair_workspace > build_limit.saturating_sub(build_workspace) {
                                    let mut error =
                                        Error::resource("join probe workspace exceeds budget");
                                    error.no_batch_retry = true;
                                    return Err(error);
                                }
                            }
                            let (l, r) = if build_right {
                                (&probe, build)
                            } else {
                                (build, &probe)
                            };
                            if let Some(row) = pair(l, r, false)? {
                                if !any {
                                    diag.update(|d| d.probe_rows_matched += 1);
                                }
                                any = true;
                                matched[index] = true;
                                if let Some(output) = &mut output_batch {
                                    let charge = row_size(&row).saturating_mul(3);
                                    if output.rows() > 0
                                        && (output.rows() == crate::batch::BATCH_ROWS
                                            || charge
                                                > output_allowance.saturating_sub(output_bytes))
                                    {
                                        if !batch_emit.as_deref_mut().unwrap()(output)? {
                                            completed = false;
                                            return Ok(false);
                                        }
                                        *output =
                                            crate::batch::DataBatch::new_gather(&current_schema)?;
                                        output_bytes = 0;
                                    }
                                    if charge <= output_allowance {
                                        output.push_join_match(
                                            batch_row,
                                            columns.as_deref(),
                                            build,
                                            build_right,
                                        )?;
                                        output_bytes = output_bytes.saturating_add(charge);
                                    } else if !emit((String::new(), row))? {
                                        completed = false;
                                        return Ok(false);
                                    }
                                } else if !emit((String::new(), row))? {
                                    completed = false;
                                    return Ok(false);
                                }
                            }
                        }
                        if !any && preserve_probe {
                            let row = if build_right {
                                let mut row = probe;
                                row.extend(std::iter::repeat_n(Cell::Null, right.width));
                                row
                            } else {
                                let mut row = vec![Cell::Null; left.width];
                                row.extend(probe);
                                row
                            };
                            record_null_output(observation);
                            if !emit((String::new(), row))? {
                                completed = false;
                                return Ok(false);
                            }
                        }
                    }
                    #[cfg(test)]
                    if TEST_COLUMN_PROBE_CANCEL_AFTER.with(|limit| batch_count >= limit.get()) {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                    }
                    Ok(true)
                };
                let consumer_error = SharedCell::new(false);
                if authoritative_probe {
                    #[allow(unused_mut)]
                    let mut batch_bytes = crate::batch::BATCH_BYTES;
                    #[cfg(test)]
                    TEST_COLUMN_PROBE_BYTES
                        .with(|limit| batch_bytes = batch_bytes.min(limit.get()));
                    view.for_each_column_probe(
                        name,
                        &stored,
                        cancel,
                        projection,
                        &column_prune,
                        batch_bytes,
                        &mut |delivery| {
                            let result = consume(delivery);
                            consumer_error.set(result.is_err());
                            result
                        },
                    )
                    .map_err(|mut error| {
                        if !consumer_error.get() {
                            error.no_batch_retry = true;
                        }
                        error
                    })?;
                } else {
                    view.for_each_batch(
                        name,
                        &stored,
                        cancel,
                        projection,
                        &|zones, _| {
                            probe_prefilter
                                .as_ref()
                                .is_none_or(|filter| filter.date_may_match(zones))
                                && probe_filters
                                    .iter()
                                    .all(|filter| filter.date_may_match(zones))
                        },
                        &column_prune,
                        &mut |batch| {
                            let result = consume(crate::storage::ColumnProbeDelivery::Batch(batch));
                            consumer_error.set(result.is_err());
                            result
                        },
                    )
                    .map_err(|mut error| {
                        if !consumer_error.get() {
                            error.no_batch_retry = true;
                        }
                        error
                    })?;
                }
                if completed
                    && let Some(output) = &output_batch
                    && output.rows() > 0
                    && !batch_emit.as_deref_mut().unwrap()(output)?
                {
                    return Ok(false);
                }
                if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                    eprintln!(
                        "batch_join_scan table={name:?} batches={batch_count} rows={input_rows} matched_rows={materialized} typed_filter_rows={typed_filter_rows}"
                    );
                }
                #[cfg(test)]
                BATCH_LEAF_FILTER_TRACE.with(|trace| trace.set(trace.get() + typed_filter_rows));
                #[cfg(test)]
                {
                    BATCH_PROBE_TRACE.with(|trace| {
                        let mut trace = trace.borrow_mut();
                        trace.0 += batch_count;
                        trace.1 += input_rows;
                        trace.2 += materialized;
                    });
                    crate::exec_guard::record_batch_probe(batch_count, input_rows, materialized);
                }
                if crate::batch::telemetry_enabled() {
                    let query_id = crate::batch::telemetry_query_id();
                    eprintln!(
                        "{{\"event\":\"batch_hash_probe\",\"query_id\":{query_id},\"table\":{name:?},\"batches\":{batch_count},\"input_rows\":{input_rows},\"materialized_rows\":{materialized}}}"
                    );
                }
                if !completed {
                    return Ok(false);
                }
                if (matches!(mode, Mode::Left) && !build_right) || matches!(mode, Mode::Full) {
                    for (build, &was_matched) in build_rows.iter().zip(&matched) {
                        if was_matched {
                            continue;
                        }
                        check_cancel(cancel)?;
                        let row = if build_right {
                            let mut row = vec![Cell::Null; left.width];
                            row.extend(build.iter().cloned());
                            row
                        } else {
                            let mut row = build.clone();
                            row.extend(std::iter::repeat_n(Cell::Null, right.width));
                            row
                        };
                        record_null_output(observation);
                        if !emit((String::new(), row))? {
                            return Ok(false);
                        }
                    }
                }
                return Ok(true);
            }
        }
        probe_filters.extend(probe_prefilter.as_ref());
        // When a consumer accepts batches, preserve the child's actual column
        // vectors through this hash join. General ON conditions use a
        // temporary row for rechecking; output is gathered from the probe
        // vectors and the matched build row, including duplicate matches.
        if batch_emit.is_some()
            && batch_probe_enabled()
            && matches!(mode, Mode::Inner)
            && matches!(view, View::Read(..))
            && !cache_candidate_scans
            && context.outer.is_none()
            && matches!(probe_node.kind, NodeKind::Join { .. })
            && batchable_subtree(probe_node, inputs)
            && crate::batch::DataBatch::supports(&current_schema, None)
        {
            let allowance = MAX_RESULT
                .saturating_sub(build_bytes)
                .min(crate::batch::BATCH_BYTES);
            #[cfg(test)]
            let allowance = DIRECT_BOUNDARY.with(|slot| {
                let trace = slot.borrow();
                if trace.enabled {
                    trace.allowance.map_or(allowance, |cap| allowance.min(cap))
                } else {
                    allowance
                }
            });
            if allowance > 0 {
                let direct_keys = batch_direct_integer_keys(
                    condition.as_deref(),
                    left.width,
                    &current_schema,
                    &plan,
                    build_right,
                );
                #[cfg(test)]
                if let Some((probe, build)) = direct_keys {
                    DIRECT_BOUNDARY.with(|slot| {
                        let mut trace = slot.borrow_mut();
                        if trace.enabled {
                            trace.directions.push((build_right, probe, build));
                        }
                    });
                }
                return execute_node(
                    observation.and_then(|event| event.invocation()),
                    None,
                    false,
                    probe_node,
                    Some(&mut |batch| {
                        diag.update(|d| {
                            d.probe_batches += 1;
                            d.used_batch_probe = true;
                        });
                        let mut output = crate::batch::DataBatch::new_gather(&current_schema)?;
                        let mut output_bytes = 0usize;
                        for offset in 0..batch.rows() {
                            check_cancel(cancel)?;
                            diag.update(|d| d.probe_rows_in += 1);
                            let probe_row = batch.row(offset);
                            let Some(key) = observed_probe_key(
                                batch_hash_key(probe_row, probe_columns)?,
                                observation,
                            ) else {
                                #[cfg(test)]
                                if direct_keys.is_some() {
                                    DIRECT_BOUNDARY.with(|slot| {
                                        let mut trace = slot.borrow_mut();
                                        if trace.enabled {
                                            trace.null_probe_keys += 1;
                                        }
                                    });
                                }
                                continue;
                            };
                            let Some(bucket) = table.get(&key) else {
                                continue;
                            };
                            let direct_probe = if let Some((column, _)) = direct_keys {
                                match probe_row.value(column)? {
                                    crate::batch::BatchValue::Int(value) => Some(value),
                                    _ => None,
                                }
                            } else {
                                None
                            };
                            let mut probe = None;
                            let probe_charge = if direct_probe.is_some() {
                                Some(batch_probe_row_charge(probe_row, probe_node.width)?)
                            } else {
                                probe = Some(diag.materialize(|| {
                                    (0..probe_node.width)
                                        .map(|index| probe_row.value(index).map(|v| v.into_cell()))
                                        .collect::<Result<Row>>()
                                })?);
                                None
                            };
                            let mut any = false;
                            for &index in bucket {
                                let build = &build_rows[index];
                                let charge = if let (Some(value), Some((_, build_column))) =
                                    (direct_probe, direct_keys)
                                    && let Cell::Int(other) = &build[build_column]
                                {
                                    check_cancel(cancel)?;
                                    if value != *other {
                                        continue;
                                    }
                                    if let Some(event) = observation {
                                        event.add("candidate_pairs", 1);
                                        event.add("output_rows", 1);
                                        event.add("matched_output_rows", 1);
                                    }
                                    #[cfg(test)]
                                    BATCH_DIRECT_MATCH_TRACE
                                        .with(|trace| trace.set(trace.get() + 1));
                                    Some(
                                        row_size(build)
                                            .saturating_add(probe_charge.unwrap())
                                            .saturating_mul(3),
                                    )
                                } else {
                                    if let Some(event) = observation {
                                        event.add("candidate_pairs", 1);
                                    }
                                    if probe.is_none() {
                                        probe = Some(diag.materialize(|| {
                                            (0..probe_node.width)
                                                .map(|index| {
                                                    probe_row.value(index).map(|v| v.into_cell())
                                                })
                                                .collect::<Result<Row>>()
                                        })?);
                                    }
                                    let probe = probe.as_ref().unwrap();
                                    let (left, right) = if build_right {
                                        (probe, build)
                                    } else {
                                        (build, probe)
                                    };
                                    pair(left, right, false)?
                                        .map(|row| row_size(&row).saturating_mul(3))
                                };
                                if let Some(charge) = charge {
                                    #[cfg(test)]
                                    if direct_keys.is_some() {
                                        DIRECT_BOUNDARY.with(|slot| {
                                            let mut trace = slot.borrow_mut();
                                            if trace.enabled {
                                                let mut old = (0..probe_node.width)
                                                    .map(|column| {
                                                        probe_row.value(column).unwrap().into_cell()
                                                    })
                                                    .collect::<Row>();
                                                old.extend(build.iter().cloned());
                                                trace
                                                    .old_charges
                                                    .push(row_size(&old).saturating_mul(3));
                                                trace.charges.push(charge);
                                            }
                                        });
                                    }
                                    if !any {
                                        diag.update(|d| d.probe_rows_matched += 1);
                                        any = true;
                                    }
                                    if charge > allowance {
                                        return Err(Error::resource(
                                            "join batch output exceeds budget",
                                        ));
                                    }
                                    if output.rows() > 0
                                        && (output.rows() == crate::batch::BATCH_ROWS
                                            || charge > allowance.saturating_sub(output_bytes))
                                    {
                                        if !batch_emit.as_deref_mut().unwrap()(&output)? {
                                            return Ok(false);
                                        }
                                        #[cfg(test)]
                                        if direct_keys.is_some()
                                            && !direct_boundary_delivered(output.rows(), cancel)
                                        {
                                            return Ok(false);
                                        }
                                        output =
                                            crate::batch::DataBatch::new_gather(&current_schema)?;
                                        output_bytes = 0;
                                    }
                                    output.push_join_match(probe_row, None, build, build_right)?;
                                    output_bytes = output_bytes.saturating_add(charge);
                                }
                            }
                        }
                        if output.rows() != 0 {
                            #[cfg(test)]
                            BATCH_DERIVED_TRACE.with(|trace| trace.borrow_mut().1 += 1);
                            if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                                eprintln!("batch_join_chain rows={}", output.rows());
                            }
                            #[cfg(not(test))]
                            {
                                batch_emit.as_deref_mut().unwrap()(&output)
                            }
                            #[cfg(test)]
                            {
                                let completed = batch_emit.as_deref_mut().unwrap()(&output)?;
                                if completed
                                    && direct_keys.is_some()
                                    && !direct_boundary_delivered(output.rows(), cancel)
                                {
                                    return Ok(false);
                                }
                                Ok(completed)
                            }
                        } else {
                            Ok(true)
                        }
                    }),
                    view,
                    context,
                    cancel,
                    depth,
                    cache_candidate_scans,
                    independent_subqueries,
                    false,
                    execute_derived,
                    execute_system,
                    inputs,
                    scan_stats,
                    sources,
                    pairs,
                    pair_bytes,
                    &probe_filters,
                    &mut |(_, probe)| {
                        check_cancel(cancel)?;
                        diag.update(|d| d.probe_rows_in += 1);
                        let mut any = false;
                        if let Some(key) =
                            observed_probe_key(hash_key(&probe, probe_columns)?, observation)
                            && let Some(bucket) = table.get(&key)
                        {
                            for &index in bucket {
                                if let Some(event) = observation {
                                    event.add("candidate_pairs", 1);
                                }
                                let (left, right) = if build_right {
                                    (&probe, &build_rows[index])
                                } else {
                                    (&build_rows[index], &probe)
                                };
                                if let Some(row) = pair(left, right, false)? {
                                    if !any {
                                        diag.update(|d| d.probe_rows_matched += 1);
                                        any = true;
                                    }
                                    if !emit((String::new(), row))? {
                                        return Ok(false);
                                    }
                                }
                            }
                        }
                        Ok(true)
                    },
                );
            }
        }
        // A child join currently emits rows. Buffer bounded row groups and
        // transpose only their key columns into the same typed batch interface
        // used by stored scans; retain the rows for ON and output. Other modes
        // keep their existing unmatched-row tracking.
        if batch_probe_enabled()
            && matches!(mode, Mode::Inner)
            && matches!(view, View::Read(..))
            && !cache_candidate_scans
            && context.outer.is_none()
            && matches!(probe_node.kind, NodeKind::Join { .. })
            && batchable_subtree(probe_node, inputs)
        {
            let probe_schema = schema(&sources[probe_node.start..probe_node.end]);
            let mut key_projection = vec![false; probe_schema.fields.len()];
            for &column in probe_columns {
                key_projection[column] = true;
            }
            let allowance = MAX_RESULT
                .saturating_sub(build_bytes)
                .min(crate::batch::BATCH_BYTES);
            if allowance > 0
                && crate::batch::DataBatch::supports(&probe_schema, Some(&key_projection))
            {
                let mut pending = Vec::new();
                let mut pending_bytes = 0usize;
                let mut stopped = false;
                let completed = execute_node(
                    observation.and_then(|event| event.invocation()),
                    None,
                    false,
                    probe_node,
                    None,
                    view,
                    context,
                    cancel,
                    depth,
                    cache_candidate_scans,
                    independent_subqueries,
                    false,
                    execute_derived,
                    execute_system,
                    inputs,
                    scan_stats,
                    sources,
                    pairs,
                    pair_bytes,
                    &probe_filters,
                    &mut |(_, probe)| {
                        check_cancel(cancel)?;
                        // Reserve for the original row, key-vector copies and
                        // vector bookkeeping. Oversized single rows use the
                        // original hash path without adding a new rejection.
                        let charge = row_size(&probe).saturating_mul(3);
                        if !pending.is_empty()
                            && (pending.len() == crate::batch::BATCH_ROWS
                                || charge > allowance.saturating_sub(pending_bytes))
                        {
                            if !probe_intermediate_batch(
                                &pending,
                                &probe_schema,
                                probe_columns,
                                &table,
                                &build_rows,
                                build_right,
                                cancel,
                                &pair,
                                &diag,
                                emit,
                            )? {
                                stopped = true;
                                return Ok(false);
                            }
                            pending.clear();
                            pending_bytes = 0;
                        }
                        if charge > allowance {
                            diag.update(|d| d.probe_rows_in += 1);
                            let mut any = false;
                            if let Some(key) =
                                observed_probe_key(hash_key(&probe, probe_columns)?, observation)
                                && let Some(bucket) = table.get(&key)
                            {
                                for &index in bucket {
                                    if let Some(event) = observation {
                                        event.add("candidate_pairs", 1);
                                    }
                                    let (left, right) = if build_right {
                                        (&probe, &build_rows[index])
                                    } else {
                                        (&build_rows[index], &probe)
                                    };
                                    if let Some(row) = pair(left, right, false)? {
                                        if !any {
                                            diag.update(|d| d.probe_rows_matched += 1);
                                            any = true;
                                        }
                                        if !emit((String::new(), row))? {
                                            stopped = true;
                                            return Ok(false);
                                        }
                                    }
                                }
                            }
                        } else {
                            pending_bytes = pending_bytes.saturating_add(charge);
                            pending.push(probe);
                        }
                        Ok(true)
                    },
                );
                // Earlier rows must reach the consumer even if a later child
                // row fails; a LIMIT may stop before observing that error.
                if !stopped
                    && !pending.is_empty()
                    && !probe_intermediate_batch(
                        &pending,
                        &probe_schema,
                        probe_columns,
                        &table,
                        &build_rows,
                        build_right,
                        cancel,
                        &pair,
                        &diag,
                        emit,
                    )?
                {
                    return Ok(false);
                }
                return Ok(completed? && !stopped);
            }
        }
        if !execute_node(
            observation.and_then(|event| event.invocation()),
            None,
            false,
            probe_node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            false,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &probe_filters,
            &mut |(_, probe)| {
                check_cancel(cancel)?;
                diag.update(|d| d.probe_rows_in += 1);
                #[cfg(test)]
                {
                    RUNTIME_FILTER_TRACE.with(|trace| trace.borrow_mut().3 += 1);
                    crate::exec_guard::record_rf_probe_rows(1);
                }
                let mut any = false;
                if let Some(key) = observed_probe_key(hash_key(&probe, probe_columns)?, observation)
                    && let Some(bucket) = table.get(&key)
                {
                    for &index in bucket {
                        if let Some(event) = observation {
                            event.add("candidate_pairs", 1);
                        }
                        let build = &build_rows[index];
                        let (l, r) = if build_right {
                            (&probe, build)
                        } else {
                            (build, &probe)
                        };
                        if let Some(row) = pair(l, r, false)? {
                            if !any {
                                diag.update(|d| d.probe_rows_matched += 1);
                            }
                            any = true;
                            matched[index] = true;
                            if !emit((String::new(), row))? {
                                return Ok(false);
                            }
                        }
                    }
                }
                let unmatched = if build_right {
                    matches!(mode, Mode::Left | Mode::Full)
                } else {
                    matches!(mode, Mode::Right)
                };
                if !any && unmatched {
                    let row = if build_right {
                        let mut row = probe;
                        row.extend(std::iter::repeat_n(Cell::Null, right.width));
                        row
                    } else {
                        let mut row = vec![Cell::Null; left.width];
                        row.extend(probe);
                        row
                    };
                    record_null_output(observation);
                    return emit((String::new(), row));
                }
                Ok(true)
            },
        )? {
            return Ok(false);
        }
    } else if matches!(mode, Mode::Right) {
        if !execute_node(
            observation.and_then(|event| event.invocation()),
            None,
            false,
            probe_node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            false,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &[],
            &mut |(_, probe)| {
                let mut any = false;
                for l in &build_rows {
                    if let Some(row) = pair(l, &probe, true)? {
                        any = true;
                        if !emit((String::new(), row))? {
                            return Ok(false);
                        }
                    }
                }
                if !any {
                    let mut row = vec![Cell::Null; left.width];
                    row.extend(probe);
                    record_null_output(observation);
                    return emit((String::new(), row));
                }
                Ok(true)
            },
        )? {
            return Ok(false);
        }
    } else if !execute_node(
        observation.and_then(|event| event.invocation()),
        None,
        false,
        probe_node,
        None,
        view,
        context,
        cancel,
        depth,
        cache_candidate_scans,
        independent_subqueries,
        false,
        execute_derived,
        execute_system,
        inputs,
        scan_stats,
        sources,
        pairs,
        pair_bytes,
        &[],
        &mut |(_, probe)| {
            let mut any = false;
            for (i, r) in build_rows.iter().enumerate() {
                if let Some(row) = pair(&probe, r, true)? {
                    any = true;
                    matched[i] = true;
                    if !emit((String::new(), row))? {
                        return Ok(false);
                    }
                }
            }
            if !any && matches!(mode, Mode::Left | Mode::Full) {
                let mut row = probe;
                row.extend(std::iter::repeat_n(Cell::Null, right.width));
                record_null_output(observation);
                return emit((String::new(), row));
            }
            Ok(true)
        },
    )? {
        return Ok(false);
    }
    if matches!(mode, Mode::Left) && !build_right {
        for (left_row, matched) in build_rows.iter().zip(&matched) {
            if !matched {
                check_cancel(cancel)?;
                let mut row = left_row.clone();
                row.extend(std::iter::repeat_n(Cell::Null, right.width));
                record_null_output(observation);
                if !emit((String::new(), row))? {
                    return Ok(false);
                }
            }
        }
    }
    if matches!(mode, Mode::Full) {
        for (r, matched) in build_rows.into_iter().zip(matched) {
            if !matched {
                check_cancel(cancel)?;
                let mut row = vec![Cell::Null; left.width];
                row.extend(r);
                record_null_output(observation);
                if !emit((String::new(), row))? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    sink: Option<&mut RowSink<'_>>,
) -> Result<(Reply, Schema)> {
    select_impl(
        query,
        view,
        context,
        cancel,
        prepare,
        depth,
        execute_derived,
        execute_system,
        sink,
        false,
        None,
        None,
    )
}

// Called only after the derived-query owner has prepared and authorized the
// inner SELECT against this same view. Unsupported shapes return 1037 before
// any client result is published, so the caller can use its normal row path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn projected_batches(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    depth: usize,
    execute_system: &SystemExecutor<'_>,
    output: &Schema,
    consume: &mut ProjectionVisitor<'_>,
) -> Result<()> {
    select_impl(
        query,
        view,
        context,
        cancel,
        false,
        depth,
        None,
        execute_system,
        None,
        false,
        None,
        Some((output, consume)),
    )
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn update(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
) -> Result<(Reply, Schema)> {
    select_impl(
        query,
        view,
        context,
        cancel,
        prepare,
        depth,
        execute_derived,
        execute_system,
        None,
        true,
        None,
        None,
    )
}

pub(crate) fn explain(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    execute_system: &SystemExecutor<'_>,
) -> Result<Reply> {
    let mut lines = Vec::new();
    select_impl(
        query,
        view,
        context,
        cancel,
        true,
        0,
        None,
        execute_system,
        None,
        false,
        Some(&mut lines),
        None,
    )?;
    Ok(Reply {
        columns: vec![Column::new("TP QUERY PLAN".into(), &Kind::Text)],
        rows: if prepare {
            vec![]
        } else {
            lines
                .into_iter()
                .map(|line| vec![Cell::Text(line)])
                .collect()
        },
        ..Default::default()
    })
}

#[allow(clippy::too_many_arguments)]
fn select_impl(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    sink: Option<&mut RowSink<'_>>,
    update_keys: bool,
    plan_output: Option<&mut Vec<String>>,
    batch_projection: Option<BatchProjectionRequest<'_, '_>>,
) -> Result<(Reply, Schema)> {
    let uses_fulltext = crate::fulltext::needed(query);
    if uses_fulltext && (update_keys || crate::aggregate::needed(query)) {
        return Err(Error::unsupported(
            "MATCH in aggregate or UPDATE JOIN is not implemented",
        ));
    }
    let cache_candidate_scans = crate::query::has_subquery(query);
    let apply = crate::series::is_apply(query);
    let tracing = context.lock_trace.is_some();
    debug_assert!(!tracing || (!apply && !update_keys));
    let mut normalized = query.clone();
    let tables = crate::sql::sources(&normalized)?;
    let bound_apply = if apply {
        let left = &tables[0];
        let left_source = if let Some((inner, alias)) = crate::sql::derived_source(left)? {
            if depth >= 8 {
                return Err(Error::resource("more than 8 nested derived tables"));
            }
            let (_, left_schema) = execute_derived
                .ok_or_else(|| bad("derived source preparation is unavailable"))?(
                inner,
                true,
                depth + 1,
                None,
            )?;
            let left_schema = crate::sql::aliased_schema(left_schema, alias)?;
            Source {
                origin: std::rc::Rc::new(left.relation.clone()),
                alias: alias.map_or_else(String::new, |alias| alias.name.value.clone()),
                fields: left_schema.fields,
                primary: vec![],
                row_key: false,
                fulltext_schema: None,
                fulltext_candidates: None,
            }
        } else {
            let left_schema =
                view.schema(&table_name(crate::sql::relation(left)?, context.database)?)?;
            let TableFactor::Table {
                name: object,
                alias,
                ..
            } = &left.relation
            else {
                unreachable!()
            };
            let alias = alias
                .as_ref()
                .map(|alias| alias.name.value.clone())
                .unwrap_or_else(|| object.0.last().unwrap().value.clone());
            Source {
                origin: std::rc::Rc::new(left.relation.clone()),
                alias,
                fields: left_schema.fields,
                primary: vec![],
                row_key: false,
                fulltext_schema: None,
                fulltext_candidates: None,
            }
        };
        let left_sources = [left_source];
        let binder = Binder {
            sources: &left_sources,
            aliases: &[],
            alias_first: false,
            tree: None,
            base: 0,
            end: left_sources.len(),
        };
        let mut bound = tables[1].clone();
        let TableFactor::Table {
            args: Some(args), ..
        } = &mut bound.relation
        else {
            unreachable!()
        };
        for arg in &mut args.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = arg else {
                unreachable!()
            };
            binder.bind(expr)?;
        }
        Some(bound)
    } else {
        None
    };
    let mut sources = Vec::new();
    let mut inputs = Vec::new();
    for (index, original_table) in tables.iter().enumerate() {
        let table = if apply && index == 1 {
            bound_apply.as_ref().unwrap()
        } else {
            original_table
        };
        let (alias, mut source_schema, input) = if apply && index == 1 {
            let mut series = crate::series::source(table)?.unwrap();
            series.preserve_column(original_table);
            let left_schema = schema(&sources);
            let (_, source_schema) = series.plan_at(context, true, Some(&left_schema), &[])?;
            let alias = series.alias.clone();
            (alias, source_schema, Input::Applied(series))
        } else if let Some(series) = crate::series::source(table)? {
            let (generated, source_schema) = series.plan(context, prepare)?;
            (series.alias, source_schema, Input::Generated(generated))
        } else if let Some((inner, alias)) = crate::sql::derived_source(table)? {
            if depth >= 8 {
                return Err(Error::resource("more than 8 nested derived tables"));
            }
            let (_, source_schema) = execute_derived
                .ok_or_else(|| bad("derived source preparation is unavailable"))?(
                inner,
                true,
                depth + 1,
                None,
            )?;
            let source_schema = crate::sql::aliased_schema(source_schema, alias)?;
            // An empty alias permits unqualified binding without exposing a synthetic qualifier.
            (
                alias.map_or_else(String::new, |alias| alias.name.value.clone()),
                source_schema,
                Input::Derived(inner, crate::cte_diagnostics::source(query, index, "join")),
            )
        } else {
            let name = table_name(crate::sql::relation(table)?, context.database)?;
            if uses_fulltext && view.is_snapshot_relation(&name) {
                return Err(Error::unsupported(
                    "full-text searches on historical relations are not implemented",
                ));
            }
            let source_schema = view.schema(&name)?;
            crate::sql::validate_index_hints(table, &source_schema)?;
            let stored_view = source_schema.view && view.virtual_system_table(&name)?.is_none();
            if stored_view && !update_keys {
                return Err(Error::unsupported("joining views is not implemented"));
            }
            let TableFactor::Table {
                name: object,
                alias,
                ..
            } = &table.relation
            else {
                unreachable!()
            };
            let alias = alias
                .as_ref()
                .map(|a| a.name.value.clone())
                .unwrap_or_else(|| object.0.last().unwrap().value.clone());
            if stored_view {
                // Keep view expansion and its DEFINER/INVOKER checks in the
                // existing single-source executor. JOIN only supplies the
                // relation and alias; it does not reconstruct a view definition.
                let Statement::Query(mut query) = crate::sql::parse("SELECT *")? else {
                    unreachable!()
                };
                let SetExpr::Select(select) = query.body.as_mut() else {
                    unreachable!()
                };
                select.from = vec![table.clone()];
                (alias, source_schema, Input::View(query))
            } else {
                let mut source_schema = source_schema;
                if update_keys {
                    source_schema.fields.push(row_key_field());
                }
                (
                    alias,
                    source_schema,
                    Input::Stored(name, update_keys || tracing),
                )
            }
        };
        if !alias.is_empty()
            && sources
                .iter()
                .any(|s: &Source| crate::schema::name_eq(&s.alias, &alias))
        {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: table '{alias}' specified more than once"),
            ));
        }
        if tracing {
            source_schema.fields.push(row_key_field());
        }
        let row_key = tracing || matches!(input, Input::Stored(_, true));
        let primary = match &input {
            Input::Stored(name, false)
                if !view.is_snapshot_relation(name)
                    && view.temporary(name)?.is_none()
                    && view.virtual_system_table(name)?.is_none() =>
            {
                source_schema.primary.clone()
            }
            _ => vec![],
        };
        let fulltext_schema = match &input {
            Input::Stored(name, false)
                if uses_fulltext
                    && view.temporary(name)?.is_none()
                    && view.virtual_system_table(name)?.is_none() =>
            {
                Some(source_schema.clone())
            }
            _ => None,
        };
        sources.push(Source {
            origin: std::rc::Rc::new(original_table.relation.clone()),
            alias,
            fields: source_schema.fields,
            primary,
            row_key,
            fulltext_schema,
            fulltext_candidates: None,
        });
        inputs.push(input);
    }
    let mut scan_stats = vec![None; inputs.len()];
    if !apply && !update_keys && !uses_fulltext {
        normalize_inner_graph(&mut normalized, &sources, context)?;
        // Resolve unqualified equality columns after every source schema is available;
        // comma joins otherwise retain a cross-product prefix for ordinary TPC-H SQL.
        if !prepare || plan_output.is_some() {
            reorder_comma_sources(
                &mut normalized,
                &mut sources,
                &mut inputs,
                view,
                context,
                cancel,
                &mut scan_stats,
            )?;
        }
    }
    #[cfg(test)]
    if !prepare {
        let order: Vec<String> = sources.iter().map(|source| source.alias.clone()).collect();
        JOIN_ORDER_TRACE.with(|trace| *trace.borrow_mut() = order.clone());
        crate::exec_guard::set_join_source_order(order);
    }
    let query = &normalized;
    let scope_columns = outer_columns(&sources);
    let context = EvalContext {
        scope_columns: Some(&scope_columns),
        ..context
    };
    let independent_subqueries = if !prepare {
        let joined = schema(&sources);
        prime_predicates(query, &joined, context)?
    } else {
        false
    };
    let mut rewritten = query.clone();
    let SetExpr::Select(original) = query.body.as_ref() else {
        unreachable!()
    };
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    let aliases: Vec<String> = select
        .projection
        .iter()
        .filter_map(|p| match p {
            SelectItem::ExprWithAlias { alias, .. } => Some(alias.value.clone()),
            _ => None,
        })
        .collect();
    let mut tree = if apply {
        None
    } else {
        Some(source_tree(&original.from, &sources, context)?)
    };
    let binder = Binder {
        sources: &sources,
        aliases: &[],
        alias_first: false,
        tree: tree.as_ref(),
        base: 0,
        end: sources.len(),
    };
    let mut projection = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(options) | SelectItem::QualifiedWildcard(_, options)
                if *options == WildcardAdditionalOptions::default() =>
            {
                let qualifier = match item {
                    SelectItem::QualifiedWildcard(name, _) if (1..=2).contains(&name.0.len()) => {
                        Some(name.0.last().unwrap())
                    }
                    SelectItem::QualifiedWildcard(_, _) => {
                        return Err(Error::unsupported("qualified wildcard is not implemented"));
                    }
                    _ => None,
                };
                if let (None, Some(tree)) = (qualifier, &tree) {
                    unfold_star(tree, &sources, &mut Vec::new(), &mut projection);
                    continue;
                }
                let mut offset = 0;
                let mut found = false;
                for source in &sources {
                    if qualifier.is_none_or(|q| crate::schema::name_eq(&source.alias, &q.value)) {
                        found = true;
                        for (i, field) in source
                            .fields
                            .iter()
                            .take(source.visible_fields())
                            .enumerate()
                        {
                            projection.push(SelectItem::ExprWithAlias {
                                expr: Expr::Identifier(Ident::new(format!(
                                    "__mors_join_{}",
                                    offset + i
                                ))),
                                alias: Ident::with_quote('`', &field.name),
                            });
                        }
                    }
                    offset += source.fields.len();
                }
                if !found {
                    return Err(Error::new(
                        20301,
                        "HY000",
                        format!(
                            "invalid input: missing FROM-clause entry for table '{}'",
                            qualifier.unwrap().value
                        ),
                    ));
                }
            }
            SelectItem::UnnamedExpr(expr) => {
                let heading = crate::bind::unparenthesized(expr);
                let label = match expr {
                    Expr::Identifier(id) => id.value.clone(),
                    Expr::CompoundIdentifier(parts) => parts.last().unwrap().value.clone(),
                    _ => crate::labels::expression(heading),
                };
                let mut expr = expr.clone();
                binder.bind(&mut expr)?;
                projection.push(SelectItem::ExprWithAlias {
                    expr,
                    alias: Ident::with_quote('`', label),
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                let mut expr = expr.clone();
                binder.bind(&mut expr)?;
                projection.push(SelectItem::ExprWithAlias {
                    expr,
                    alias: alias.clone(),
                });
            }
            _ => return Err(Error::unsupported("projection is not implemented")),
        }
    }
    select.projection = projection;
    if let Some(expr) = &mut select.selection {
        binder.bind(expr)?;
    }
    let alias_binder = Binder {
        sources: &sources,
        aliases: &aliases,
        alias_first: false,
        tree: tree.as_ref(),
        base: 0,
        end: sources.len(),
    };
    if let GroupByExpr::Expressions(keys, _) = &mut select.group_by {
        for key in keys {
            alias_binder.bind(key)?;
        }
    }
    if let Some(expr) = &mut select.having {
        alias_binder.bind(expr)?;
    }
    if let Some(order) = &mut rewritten.order_by {
        let order_binder = Binder {
            sources: &sources,
            aliases: &aliases,
            alias_first: true,
            tree: tree.as_ref(),
            base: 0,
            end: sources.len(),
        };
        for item in &mut order.exprs {
            let original = item.expr.clone();
            order_binder.bind(&mut item.expr)?;
            if matches!(original, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                && original != item.expr
            {
                // Do not let an output alias shadow a bound source field.
                item.expr = Expr::Nested(Box::new(item.expr.clone()));
            }
        }
    }
    if let Some(limit) = &mut rewritten.limit {
        binder.bind(limit)?;
    }
    if !apply && !update_keys && !uses_fulltext {
        prune_columns(&mut rewritten, tree.as_mut().unwrap(), &mut sources);
    }
    if uses_fulltext {
        if let SetExpr::Select(select) = rewritten.body.as_ref()
            && let Some(selection) = &select.selection
        {
            fulltext::validate_filter(selection)?;
        }
        if let Some(tree) = &tree {
            fulltext::validate_tree(tree)?;
        }
    }
    if !prepare && !apply {
        if let SetExpr::Select(select) = rewritten.body.as_ref()
            && let Some(selection) = &select.selection
        {
            fulltext::candidates(
                selection,
                &mut sources,
                &inputs,
                view,
                context,
                cancel,
                None,
            )?;
        }
        if let Some(Node {
            kind:
                NodeKind::Join {
                    left,
                    right,
                    mode,
                    condition: Some(condition),
                },
            ..
        }) = tree.as_ref()
            && matches!(left.kind, NodeKind::Leaf { .. })
            && matches!(right.kind, NodeKind::Leaf { .. })
        {
            let eligible = match mode {
                Mode::Inner => None,
                Mode::Left => Some(right.start),
                Mode::Right => Some(left.start),
                Mode::Full => Some(usize::MAX),
            };
            fulltext::candidates(
                condition,
                &mut sources,
                &inputs,
                view,
                context,
                cancel,
                eligible,
            )?;
        }
    }
    let combined = schema(&sources);
    let join_fulltext = fulltext::Statement::new(view, &sources, &inputs);
    let scope_columns = outer_columns(&sources);
    let context = EvalContext {
        scope_columns: Some(&scope_columns),
        fulltext: Some(&join_fulltext),
        ..context
    };
    if !prepare && crate::fulltext::needed(&rewritten) {
        join_fulltext.prepare(&rewritten, context)?;
        if let Some(tree) = &tree {
            join_fulltext.prepare_tree(tree, context)?;
        }
    }
    let select = match rewritten.body.as_mut() {
        SetExpr::Select(select) => select,
        _ => unreachable!(),
    };
    if let (Some(tree), Some(selection)) = (tree.as_mut(), &select.selection) {
        push_inner_selection(tree, Some(selection), &sources, &combined, context)?;
    }
    if !prepare
        && !update_keys
        && !apply
        && matches!(view, View::Read(..))
        && !cache_candidate_scans
        && context.outer.is_none()
        && rewritten.limit.is_none()
        && rewritten.offset.is_none()
        && rewritten.fetch.is_none()
        && rewritten.limit_by.is_empty()
        && let Some(tree) = tree.as_mut()
    {
        let reorderable = !context.join_reorder_forbidden
            && if crate::aggregate::needed(&rewritten) {
                let labels = sources
                    .iter()
                    .flat_map(|source| {
                        source
                            .fields
                            .iter()
                            .take(source.visible_fields())
                            .map(|field| format!("{}.{}", source.alias, field.name))
                    })
                    .collect::<Vec<_>>();
                crate::aggregate::plan(&rewritten, Some(&combined), context, &labels)
                    .is_ok_and(|(_, _, plan)| plan.join_direction_reorderable())
            } else {
                true
            };
        allow_cascade(tree, reorderable);
    }
    if plan_output.is_some()
        && let Some(tree) = tree.as_ref()
    {
        prepare_hash_join_stats(tree, view, cancel, &inputs, &sources, &mut scan_stats)?;
    }
    if let (Some(output), Some(tree)) = (plan_output, tree.as_ref()) {
        fn describe(
            node: &Node,
            sources: &[Source],
            inputs: &[Input<'_>],
            stats: &[Option<ScanStats>],
            depth: usize,
            output: &mut Vec<String>,
        ) {
            let indent = "  ".repeat(depth);
            match &node.kind {
                NodeKind::Leaf {
                    index, predicate, ..
                } => {
                    output.push(format!(
                        "{indent}Table Scan on {}{}",
                        sources[*index].alias,
                        if predicate.is_some() { " (filter)" } else { "" }
                    ));
                }
                NodeKind::Join {
                    left,
                    right,
                    mode,
                    condition,
                } => {
                    let mode = match mode {
                        Mode::Inner => "Inner",
                        Mode::Left => "Left",
                        Mode::Right => "Right",
                        Mode::Full => "Full",
                    };
                    let schema = schema(&sources[node.start..node.end]);
                    let hash = hash_plan(condition.as_deref(), left.width, &schema);
                    let strategy = if hash.is_some() {
                        "hash candidate"
                    } else {
                        "nested loop"
                    };
                    output.push(format!(
                        "{indent}{mode} Join ({strategy}; build side chosen at execution)"
                    ));
                    if matches!(
                        node.kind,
                        NodeKind::Join {
                            mode: Mode::Inner,
                            ..
                        }
                    ) && let Some(hash) = hash
                    {
                        let name = |side: &Node, column: usize| {
                            let mut offset = column;
                            for source in &sources[side.start..side.end] {
                                if let Some(field) = source.fields.get(offset) {
                                    return format!("{}.{}", source.alias, field.name);
                                }
                                offset -= source.fields.len();
                            }
                            "?".to_owned()
                        };
                        let keys = hash
                            .left
                            .iter()
                            .zip(&hash.right)
                            .map(|(&l, &r)| format!("{}={}", name(left, l), name(right, r)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let decision = |build: &Node, probe: &Node| {
                            if !stored_leaf(probe, inputs).is_some_and(|index| {
                                matches!(inputs[index], Input::Stored(_, false))
                            }) {
                                return "not eligible (probe is not a stored leaf)".to_owned();
                            }
                            match runtime_filter_estimate(build, probe, inputs, stats) {
                                Some(estimate @ (build_rows, probe_rows, reduced)) => format!(
                                    "{} (build={build_rows:.2}, probe={probe_rows:.2}, estimated filtered probe={reduced:.2})",
                                    if runtime_filter_worthwhile(Some(estimate)) {
                                        "candidate"
                                    } else {
                                        "pass"
                                    }
                                ),
                                None => "candidate (statistics unavailable)".to_owned(),
                            }
                        };
                        output.push(format!("{indent}  Runtime Filter keys [{keys}] (build-left: {}; build-right: {}; actual side and DROP/IN/PASS at execution; column block bounds when available)", decision(left, right), decision(right, left)));
                    }
                    describe(left, sources, inputs, stats, depth + 1, output);
                    describe(right, sources, inputs, stats, depth + 1, output);
                }
            }
        }
        describe(tree, &sources, &inputs, &scan_stats, 0, output);
    }
    let correlation_tables = crate::sql::sources(query)?;
    let mut correlated_columns = outer_columns(&sources);
    if let Some(tree) = tree.as_ref() {
        attach_correlation_filters(
            tree,
            &inputs,
            &correlation_tables,
            &sources,
            &mut correlated_columns,
        );
    }
    if matches!(view, View::Read(..))
        && !apply
        && !update_keys
        && context.outer.is_none()
        && let Some(filter) = join_correlation_filter(query, &inputs)
    {
        for column in &mut correlated_columns {
            column.join_correlation_filter = Some(filter.clone());
        }
    }
    let context = EvalContext {
        scope_columns: Some(&correlated_columns),
        ..context
    };
    let input = |batch_emit: Option<&mut BatchVisitor<'_>>,
                 emit: &mut RowVisitor<'_>|
     -> Result<()> {
        if apply {
            let left = scan(
                view,
                &inputs[0],
                cancel,
                depth,
                execute_derived,
                execute_system,
            )?;
            let Input::Applied(series) = &inputs[1] else {
                unreachable!()
            };
            let left_schema = schema(&sources[..1]);
            let mut pairs = 0usize;
            let mut pair_bytes = 0usize;
            let mut stopped = false;
            for left in left {
                let (generated, _) = series.plan_at(context, false, Some(&left_schema), &left)?;
                generated.unwrap().for_each(cancel, &mut |(_, right)| {
                    check_cancel(cancel)?;
                    pairs = pairs.saturating_add(1);
                    if pairs > MAX_PAIRS {
                        return Err(Error::join_candidate_limit(
                            "join exceeds 1000000 candidate pairs",
                        ));
                    }
                    pair_bytes = pair_bytes
                        .saturating_add(row_size(&left))
                        .saturating_add(row_size(&right));
                    if pair_bytes > MAX_PAIR_BYTES {
                        return Err(Error::join_candidate_limit(
                            "join candidate processing exceeds 128 MiB",
                        ));
                    }
                    let mut row = left.clone();
                    row.extend(right);
                    if !emit((String::new(), row))? {
                        stopped = true;
                        return Ok(false);
                    }
                    Ok(true)
                })?;
                if stopped {
                    break;
                }
            }
            return Ok(());
        }
        let mut scan_stats = scan_stats.clone();
        prepare_hash_join_stats(
            tree.as_ref().unwrap(),
            view,
            cancel,
            &inputs,
            &sources,
            &mut scan_stats,
        )?;
        let pairs = SharedCell::new(0usize);
        let pair_bytes = SharedCell::new(0usize);
        let use_scan_cache = cache_candidate_scans && batch_emit.is_none();
        execute_node(
            None,
            None,
            !cache_candidate_scans,
            tree.as_ref().unwrap(),
            batch_emit,
            view,
            context,
            cancel,
            depth,
            use_scan_cache,
            independent_subqueries,
            false,
            execute_derived,
            execute_system,
            &inputs,
            &scan_stats,
            &sources,
            &pairs,
            &pair_bytes,
            &[],
            emit,
        )
        .map(|_| ())
    };
    if let Some((output_schema, consume)) = batch_projection {
        let SetExpr::Select(select) = rewritten.body.as_ref() else {
            unreachable!()
        };
        let eligible = !apply
            && !update_keys
            && !cache_candidate_scans
            && context.outer.is_none()
            && matches!(view, View::Read(..))
            && !crate::aggregate::needed(&rewritten)
            && !crate::window::needed(&rewritten)
            && rewritten.order_by.is_none()
            && rewritten.limit.is_none()
            && rewritten.offset.is_none()
            && rewritten.with.is_none()
            && rewritten.limit_by.is_empty()
            && rewritten.fetch.is_none()
            && rewritten.locks.is_empty()
            && rewritten.for_clause.is_none()
            && rewritten.settings.is_none()
            && rewritten.format_clause.is_none()
            && select.distinct.is_none()
            && select.having.is_none()
            && select.selection.as_ref().is_none_or(simple_batch_predicate)
            && tree
                .as_ref()
                .is_some_and(|tree| batchable_subtree(tree, &inputs))
            && crate::batch::DataBatch::supports(output_schema, None);
        let projections = select
            .projection
            .iter()
            .map(|item| match item {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                    BatchProjection::compile(expr, &combined, context)
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        let Some(projections) =
            projections.filter(|p| eligible && p.len() == output_schema.fields.len())
        else {
            return Err(Error::resource("derived projection requires row fallback"));
        };
        let filter = select
            .selection
            .as_ref()
            .map(|expr| crate::expr::CompiledFilter::compile(expr, Some(&combined), context));
        let consume = std::cell::RefCell::new(consume);
        input(
            Some(&mut |batch| {
                let mut output = crate::batch::DataBatch::new_gather(output_schema)?;
                let mut output_bytes = 0usize;
                for index in 0..batch.rows() {
                    check_cancel(cancel)?;
                    let row = batch.row(index);
                    if let Some(filter) = &filter {
                        let selected = if filter.batch_support() {
                            filter.eval_batch(Some(&combined), row, context)?
                        } else {
                            let values = (0..combined.fields.len())
                                .map(|column| row.value(column).map(|v| v.into_cell()))
                                .collect::<Result<Row>>()?;
                            truth(filter.eval_with_prefilter(Some(&combined), &values, context)?)?
                        };
                        if selected != Some(true) {
                            continue;
                        }
                    }
                    if output.rows() > 0
                        && (output.rows() == crate::batch::BATCH_ROWS
                            || output_bytes >= crate::batch::BATCH_BYTES / 2)
                    {
                        if !consume.borrow_mut()(ProjectionInput::Batch(&output))? {
                            return Ok(false);
                        }
                        output = crate::batch::DataBatch::new_gather(output_schema)?;
                        output_bytes = 0;
                    }
                    for (column, expression) in projections.iter().enumerate() {
                        let value = expression.evaluate(row, context)?;
                        let payload = match &value {
                            Cell::Decimal(v)
                            | Cell::Text(v)
                            | Cell::Date(v)
                            | Cell::DateTime(v)
                            | Cell::Timestamp(v) => v.len(),
                            _ => 0,
                        };
                        output_bytes = output_bytes.saturating_add(
                            std::mem::size_of::<Cell>()
                                .saturating_add(payload)
                                .saturating_mul(3),
                        );
                        if output_bytes > crate::batch::BATCH_BYTES {
                            return Err(Error::resource("derived batch projection exceeds budget"));
                        }
                        output.push_projected_value(column, &value)?;
                    }
                    output.finish_projected_row();
                }
                if output.rows() != 0 {
                    #[cfg(test)]
                    BATCH_DERIVED_TRACE.with(|trace| trace.borrow_mut().2 += 1);
                    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                        eprintln!("batch_derived_projection rows={}", output.rows());
                    }
                    consume.borrow_mut()(ProjectionInput::Batch(&output))
                } else {
                    Ok(true)
                }
            }),
            &mut |(_, row)| {
                if let Some(filter) = &filter
                    && truth(filter.eval_with_prefilter(Some(&combined), &row, context)?)?
                        != Some(true)
                {
                    return Ok(true);
                }
                let projected = select
                    .projection
                    .iter()
                    .map(|item| match item {
                        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                            crate::expr::eval(expr, Some(&combined), &row, context)
                        }
                        _ => unreachable!(),
                    })
                    .collect::<Result<Row>>()?;
                consume.borrow_mut()(ProjectionInput::Row(&projected))
            },
        )?;
        return Ok((Reply::default(), output_schema.clone()));
    }
    if crate::aggregate::needed(&rewritten) {
        let labels = sources
            .iter()
            .flat_map(|source| {
                source
                    .fields
                    .iter()
                    .take(source.visible_fields())
                    .map(|field| format!("{}.{}", source.alias, field.name))
            })
            .collect::<Vec<_>>();
        let (grouped, output, plan) =
            crate::aggregate::plan(&rewritten, Some(&combined), context, &labels)?;
        let SetExpr::Select(select) = rewritten.body.as_ref() else {
            unreachable!()
        };
        let batch_filter = select.selection.as_ref().map(|selection| {
            crate::expr::CompiledFilter::compile_where(selection, Some(&combined), context)
        });
        let batch_subquery = batch_filter
            .as_ref()
            .is_some_and(|filter| filter.has_batch_subquery() && filter.batch_where_support());
        let batch_group = !apply
            && !update_keys
            && (!cache_candidate_scans || batch_subquery)
            && context.outer.is_none()
            && matches!(view, View::Read(..))
            && tree
                .as_ref()
                .is_some_and(|tree| batchable_subtree(tree, &inputs))
            && plan.has_groups()
            && plan.batch_support(&combined)
            && batch_filter
                .as_ref()
                .is_none_or(|filter| filter.batch_where_support());
        #[cfg(test)]
        let batch_group =
            batch_group && !crate::exec_guard::batch_aggregate_disabled() && batch_probe_enabled();
        return crate::query::json_result_metadata(
            &rewritten,
            Some(&combined),
            crate::query::select_rows_with(
                &grouped,
                Some(output),
                context,
                cancel,
                prepare,
                false,
                true,
                sink,
                |_, _, emit, precheck| {
                    let retry_edge = (batch_group && diagnostic::enabled()).then(|| {
                        let event = diagnostic::Event::new("legacy", serde_json::Value::Null, 1);
                        event.set("record_type", "join_group_carrier");
                        event.set("carrier", "batch");
                        event
                    });
                    let batch_root = retry_edge
                        .as_ref()
                        .map(|_| std::rc::Rc::new(std::cell::Cell::new(None)));
                    let row_root = retry_edge
                        .as_ref()
                        .map(|_| std::rc::Rc::new(std::cell::Cell::new(None)));
                    if batch_group {
                        let result = plan.execute_group_inputs(
                            |consume| {
                                let _retry_scope = retry_edge
                                    .as_ref()
                                    .and_then(|event| event.invocation())
                                    .map(|edge| {
                                        crate::batch::JoinRetryGuard::start(
                                            crate::batch::JoinRetryContext {
                                                edge,
                                                carrier: "batch",
                                                retry_from: None,
                                                root: batch_root.as_ref().unwrap().clone(),
                                            },
                                        )
                                    });
                                let consume = std::cell::RefCell::new(consume);
                                input(
                                    Some(&mut |batch| {
                                        #[cfg(test)]
                                        {
                                            BATCH_JOIN_GROUP_TRACE
                                                .with(|trace| trace.set(trace.get() + 1));
                                            crate::exec_guard::record_batch_join_group_hit();
                                        }
                                        if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                                            eprintln!(
                                                "batch_join_group_input rows={}",
                                                batch.rows()
                                            );
                                        }
                                        let selected = if let Some(filter) = &batch_filter {
                                            filter.select_batch(batch, Some(&combined), context)?
                                        } else {
                                            (0..batch.rows() as u32).collect()
                                        };
                                        consume.borrow_mut()(crate::aggregate::GroupInput::Batch(
                                            batch, &selected,
                                        ))
                                    }),
                                    &mut |(_, row)| {
                                        if let Some(filter) = &batch_filter
                                            && truth(filter.eval_with_prefilter(
                                                Some(&combined),
                                                &row,
                                                context,
                                            )?)? != Some(true)
                                        {
                                            return Ok(true);
                                        }
                                        consume.borrow_mut()(crate::aggregate::GroupInput::Row(
                                            &row,
                                        ))
                                    },
                                )
                            },
                            &combined,
                            context,
                            cancel,
                        );
                        match result {
                            Ok(rows) => {
                                if let Some(event) = &retry_edge {
                                    event.set(
                                        "batch_root",
                                        serde_json::json!(
                                            batch_root.as_ref().and_then(|root| root.get())
                                        ),
                                    );
                                }
                                return diagnostic::emit_group_rows(
                                    retry_edge.as_ref(),
                                    rows,
                                    precheck,
                                    emit,
                                );
                            }
                            Err(error) if !error.no_batch_retry && error.code == 1037 => {
                                if let Some(event) = &retry_edge {
                                    event.set("status", "retrying");
                                    event.set("retry_reason", "batch_resource_error");
                                    event.set("retry_error_code", error.code);
                                    event.set(
                                        "retry_from",
                                        serde_json::json!(
                                            batch_root.as_ref().and_then(|root| root.get())
                                        ),
                                    );
                                    event.set("retry_from_carrier", "batch");
                                    event.set("retry_to_carrier", "row");
                                    event.set("retry_from_attempt", 1usize);
                                    event.set("retry_to_attempt", 2usize);
                                }
                                #[cfg(test)]
                                {
                                    BATCH_JOIN_GROUP_FALLBACK_TRACE
                                        .with(|trace| trace.set(trace.get() + 1));
                                    crate::exec_guard::record_batch_join_group_fallback();
                                }
                                if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                                    eprintln!("batch_join_group_fallback");
                                }
                            }
                            Err(error) => {
                                if let Some(event) = &retry_edge {
                                    event.set("status", "error");
                                    event.set("error_code", error.code);
                                    event.set(
                                        "batch_root",
                                        serde_json::json!(
                                            batch_root.as_ref().and_then(|root| root.get())
                                        ),
                                    );
                                }
                                return Err(error);
                            }
                        }
                    }
                    let rows = plan.execute_with(
                        |emit| {
                            let _retry_scope = retry_edge
                                .as_ref()
                                .and_then(|event| event.invocation())
                                .map(|edge| {
                                    crate::batch::JoinRetryGuard::start(
                                        crate::batch::JoinRetryContext {
                                            edge,
                                            carrier: "row",
                                            retry_from: batch_root
                                                .as_ref()
                                                .and_then(|root| root.get()),
                                            root: row_root.as_ref().unwrap().clone(),
                                        },
                                    )
                                });
                            input(None, emit)
                        },
                        Some(&combined),
                        select.selection.as_ref(),
                        context,
                        cancel,
                    );
                    if let Some(event) = &retry_edge {
                        event.set(
                            "retry_to",
                            serde_json::json!(row_root.as_ref().and_then(|root| root.get())),
                        );
                        if let Err(error) = &rows {
                            event.set("status", "error");
                            event.set("error_code", error.code);
                        }
                    }
                    diagnostic::emit_group_rows(retry_edge.as_ref(), rows?, precheck, emit)
                },
            ),
        );
    }
    crate::query::json_result_metadata(
        &rewritten,
        Some(&combined),
        crate::query::select_rows_with(
            &rewritten,
            Some(combined.clone()),
            context,
            cancel,
            prepare,
            false,
            true,
            sink,
            |_, materialize, emit, precheck| {
                let mut attach_keys = |(key, row): (String, Row)| {
                    if !tracing {
                        return emit((key, row));
                    }
                    let mut keys = String::new();
                    let mut end = 0;
                    for source in &sources {
                        end += source.fields.len();
                        match &row[end - 1] {
                            Cell::Text(key) => keys.push_str(key),
                            Cell::Null => (), // Null-extended side of an outer join.
                            _ => unreachable!("internal join row identity"),
                        }
                    }
                    emit((keys, row))
                };
                if materialize {
                    let mut collected = Vec::new();
                    let mut bytes = 0;
                    input(None, &mut |(_, row)| {
                        push(&mut collected, row, &mut bytes)?;
                        Ok(true)
                    })?;
                    let rows = collected
                        .into_iter()
                        .map(|row| (String::new(), row))
                        .collect::<Vec<_>>();
                    precheck(&rows)?;
                    for row in rows {
                        if !attach_keys(row)? {
                            break;
                        }
                    }
                    return Ok(());
                }
                input(None, &mut attach_keys)
            },
        ),
    )
}

#[cfg(test)]
mod runtime_filter_tests;

#[cfg(test)]
mod round18_tests;

#[cfg(test)]
mod cascade_tests;
