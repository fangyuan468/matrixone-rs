//! Session state needed while evaluating a statement.

use crate::types::{Cell, Error, Kind, Result, Row, Schema, bad};
use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, Ident, OrderBy, Query, SearchModifier, Select, SelectItem,
    SetExpr, Value, Visit, Visitor,
};
use std::{
    any::Any,
    cell::{Cell as BudgetCell, RefCell},
    collections::HashMap,
    ops::ControlFlow,
    rc::Rc,
};

pub(crate) type SpillBudget = Rc<BudgetCell<usize>>;
pub(crate) type ExistsFilterPair = (Rc<dyn Any>, Rc<dyn Any>);

// Logical expressions use the statement's parameter offsets. The ordinary SQL
// tree contains values for the existing binders and for execution.
#[derive(Clone)]
pub(crate) struct GroupExpressions {
    pub projection: Vec<SelectItem>,
    pub group_by: GroupByExpr,
    pub having: Option<Expr>,
    pub order_by: Option<OrderBy>,
}

#[derive(Default)]
pub(crate) struct GroupBindings {
    pub(crate) has_parameters: bool,
    pub(crate) blocks: Vec<Option<GroupExpressions>>,
    pub(crate) values: Vec<Expr>,
}

impl GroupBindings {
    pub(crate) fn block_index(select: &Select) -> Option<usize> {
        let sqlparser::tokenizer::Token::Placeholder(id) = &select.select_token.0.token else {
            return None;
        };
        id.parse().ok()
    }

    pub(crate) fn get(&self, select: &Select) -> Option<&GroupExpressions> {
        self.blocks.get(Self::block_index(select)?)?.as_ref()
    }

    pub(crate) fn in_query(&self, query: &Query) -> bool {
        fn in_body(bindings: &GroupBindings, body: &SetExpr) -> bool {
            match body {
                SetExpr::Select(select) => bindings.get(select).is_some(),
                SetExpr::SetOperation { left, right, .. } => {
                    in_body(bindings, left) || in_body(bindings, right)
                }
                _ => false,
            }
        }

        struct Find<'a>(&'a GroupBindings);
        impl Visitor for Find<'_> {
            type Break = ();

            fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
                if in_body(self.0, &query.body) {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            }
        }
        query.visit(&mut Find(self)).is_break()
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct OuterColumn {
    pub origin: Option<std::sync::Arc<sqlparser::ast::TableFactor>>,
    pub qualifier: Option<String>,
    pub name: String,
    pub storage_name: String,
    pub index: usize,
    // A filtered stored leaf can supply a bounded superset of correlated keys.
    pub correlation_filter: Option<Rc<Query>>,
    pub join_correlation_filter: Option<Rc<Query>>,
}

pub(crate) struct ResolvedScope<'a> {
    index: usize,
    field: &'a crate::types::Field,
}

impl ResolvedScope<'_> {
    pub(crate) fn index(&self) -> usize {
        self.index
    }
    pub(crate) fn name(&self) -> &str {
        &self.field.name
    }

    pub(crate) fn kind(&self) -> Kind {
        self.field.kind.clone()
    }

    pub(crate) fn value(&self, row: &[Cell]) -> Result<Cell> {
        row.get(self.index)
            .cloned()
            .ok_or_else(|| bad("invalid row for column reference"))
    }
}

pub(crate) struct OuterScope<'a> {
    pub schema: Option<&'a Schema>,
    pub columns: &'a [OuterColumn],
    pub row: Option<&'a [Cell]>,
    pub parent: Option<&'a OuterScope<'a>>,
    // This flag belongs to the child subquery which created the scope frame.
    pub correlated: &'a std::cell::Cell<bool>,
}

pub(crate) struct ResolvedOuter<'a> {
    scope: &'a OuterScope<'a>,
    column: &'a OuterColumn,
}

impl<'a> ResolvedOuter<'a> {
    pub(crate) fn is_in_scope(&self, scope: &OuterScope<'_>) -> bool {
        std::ptr::eq(self.scope, scope)
    }

    pub(crate) fn index(&self) -> usize {
        self.column.index
    }

    fn field(&self) -> Result<&crate::types::Field> {
        let field = self
            .scope
            .schema
            .and_then(|schema| schema.fields.get(self.column.index))
            .ok_or_else(|| bad("invalid correlated outer column"))?;
        if field.name != self.column.storage_name {
            return Err(Error::unsupported(
                "correlated references at this query stage are not implemented",
            ));
        }
        Ok(field)
    }

    pub(crate) fn kind(&self) -> Result<Kind> {
        Ok(self.field()?.kind.clone())
    }

    pub(crate) fn value(&self) -> Result<Cell> {
        self.field()?;
        self.scope
            .row
            .and_then(|row| row.get(self.column.index))
            .cloned()
            .ok_or_else(|| bad("correlated outer column requires its row"))
    }

    pub(crate) fn correlation_filter(&self) -> Option<&'a Rc<Query>> {
        self.column.correlation_filter.as_ref()
    }

    pub(crate) fn join_correlation_filter(&self) -> Option<&'a Rc<Query>> {
        self.column.join_correlation_filter.as_ref()
    }
}

fn find_column<'a>(
    columns: &'a [OuterColumn],
    qualifier: Option<&str>,
    name: &str,
) -> Result<Option<&'a OuterColumn>> {
    let mut matches = columns.iter().filter(|column| {
        qualifier.is_none_or(|qualifier| {
            column
                .qualifier
                .as_deref()
                .is_some_and(|candidate| crate::schema::name_eq(candidate, qualifier))
        }) && crate::schema::name_eq(&column.name, name)
    });
    let column = matches.next();
    if column.is_some() && matches.next().is_some() {
        return Err(Error::new(
            20301,
            "HY000",
            format!("invalid input: ambiguous column reference to '{name}'"),
        ));
    }
    Ok(column)
}

/// Resolve a qualified column in the current SELECT before trying outer scopes.
pub(crate) fn resolve_scope<'a>(
    schema: Option<&'a Schema>,
    columns: Option<&[OuterColumn]>,
    qualifier: &str,
    name: &str,
) -> Result<Option<ResolvedScope<'a>>> {
    let Some(columns) = columns else {
        return Ok(None);
    };
    let Some(schema_value) = schema else {
        return Ok(None);
    };
    // A nested JOIN ON clause evaluates a subtree schema with the parent
    // context. Sibling sources remain outside that clause's local scope.
    if schema_value.fields.len() != columns.len() {
        return Ok(None);
    }
    if !columns.iter().any(|column| {
        column
            .qualifier
            .as_deref()
            .is_some_and(|candidate| crate::schema::name_eq(candidate, qualifier))
    }) {
        return Ok(None);
    }
    let Some(column) = find_column(columns, Some(qualifier), name)? else {
        return Err(Error::new(
            20301,
            "HY000",
            format!("invalid input: column '{name}' does not exist"),
        ));
    };
    let field = schema_value
        .fields
        .get(column.index)
        .ok_or_else(|| bad("invalid current query column"))?;
    if field.name != column.storage_name {
        return Err(Error::unsupported(
            "column references at this query stage are not implemented",
        ));
    }
    Ok(Some(ResolvedScope {
        index: column.index,
        field,
    }))
}

/// Resolve through enclosing query scopes, marking every child query whose
/// execution depends on the selected outer row. Local columns are handled first.
pub(crate) fn resolve_outer<'a>(
    mut current: Option<&'a OuterScope<'a>>,
    qualifier: Option<&str>,
    name: &str,
) -> Result<Option<ResolvedOuter<'a>>> {
    while let Some(scope) = current {
        scope.correlated.set(true);
        if let Some(column) = find_column(scope.columns, qualifier, name)? {
            return Ok(Some(ResolvedOuter { scope, column }));
        }
        current = scope.parent;
    }
    Ok(None)
}

pub(crate) fn outer_qualifier_exists(
    mut current: Option<&OuterScope<'_>>,
    qualifier: &str,
) -> bool {
    while let Some(scope) = current {
        if scope.columns.iter().any(|column| {
            column
                .qualifier
                .as_deref()
                .is_some_and(|candidate| crate::schema::name_eq(candidate, qualifier))
        }) {
            return true;
        }
        current = scope.parent;
    }
    false
}

/// Whether an expression can be evaluated again without an enclosing row.
/// Independent subqueries retain their complete nested scopes.
pub(crate) fn independently_evaluable(
    expr: &Expr,
    schema: &Schema,
    context: EvalContext<'_>,
) -> bool {
    struct Independent<'a> {
        schema: &'a Schema,
        context: EvalContext<'a>,
        queries: usize,
        valid: bool,
    }
    impl Visitor for Independent<'_> {
        type Break = ();

        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if self.queries > 0 {
                self.queries += 1;
                return ControlFlow::Continue(());
            }
            self.queries = 1;
            match self.context.subqueries {
                Some(subqueries) => {
                    match subqueries.is_correlated(query, self.context, Some(self.schema)) {
                        Ok(false) => {}
                        // Preparation is only an optimization probe. The ordinary
                        // execution path owns validation and its error ordering.
                        Ok(true) | Err(_) => self.valid = false,
                    }
                }
                None => self.valid = false,
            }
            ControlFlow::Continue(())
        }

        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.queries = self.queries.saturating_sub(1);
            ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.queries > 0 {
                return ControlFlow::Continue(());
            }
            match expr {
                Expr::CompoundIdentifier(_) => self.valid = false,
                Expr::Identifier(name)
                    if crate::schema::field_index(self.schema, &name.value).is_err() =>
                {
                    self.valid = false;
                }
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    let mut independent = Independent {
        schema,
        context,
        queries: 0,
        valid: true,
    };
    let _ = expr.visit(&mut independent);
    independent.valid
}

pub(crate) enum ViewIdentity {
    Administrator,
    Session { role_id: u64, role: String },
    Definer(u64),
}

pub(crate) struct ViewScope {
    pub(crate) database: String,
    pub(crate) identity: ViewIdentity,
}

pub(crate) type ViewBinder<'a> = dyn FnMut(
        &Query,
        &crate::storage::View<'_>,
        EvalContext<'_>,
    ) -> Result<Option<crate::execute::BoundView>>
    + 'a;

pub(crate) trait Subqueries: RelationStatistics {
    fn is_view_definition(&self) -> bool;
    fn bind_view(
        &self,
        table: &str,
        context: EvalContext<'_>,
        prepare: bool,
        bind: &mut ViewBinder<'_>,
    ) -> Result<Option<(crate::execute::BoundView, ViewScope)>>;
    fn with_view_scope(
        &self,
        scope: &ViewScope,
        view: &crate::storage::View<'_>,
        context: EvalContext<'_>,
        run: &mut dyn FnMut(&crate::storage::View<'_>, EvalContext<'_>) -> Result<()>,
    ) -> Result<()>;
    fn scan_cache(&self) -> &dyn crate::storage::StatementScanCache;
    fn schema(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
    ) -> Result<Schema>;
    fn is_correlated(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
    ) -> Result<bool>;
    fn rows(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Rc<Vec<Row>>>;
    fn exists(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool>;
    /// Prepare the optional WHERE-only semi/anti membership path.
    fn prepare_exists_filter(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<dyn Any>>>;
    /// Speculatively prepare two adjacent WHERE semi/anti filters together.
    fn prepare_exists_pair(
        &self,
        first: &Query,
        second: &Query,
        context: EvalContext<'_>,
        schema: &Schema,
        row: &[Cell],
    ) -> Result<Option<ExistsFilterPair>>;
    fn probe_exists_filter(
        &self,
        plan: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool>;
    /// Probe a prepared correlated EXISTS directly from a column batch.
    /// None means this plan cannot safely use the batch path.
    fn probe_exists_batch(
        &self,
        plan: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        batch: &crate::batch::DataBatch,
    ) -> Result<Option<Vec<bool>>>;
    fn in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell>;
    fn prepare_in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<dyn Any>>>;
    fn prepare_batch_in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<dyn Any>>>;
    fn probe_in_subquery(
        &self,
        prepared: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell>;
    /// Probe a supported scalar IN/MARK plan directly from a column batch.
    /// None requests the ordinary row path.
    fn probe_in_batch(
        &self,
        prepared: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        batch: &crate::batch::DataBatch,
        expr: &Expr,
        negated: bool,
    ) -> Result<Option<Vec<Option<bool>>>>;
    #[allow(clippy::too_many_arguments)]
    fn quantified_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
        value: &Cell,
        op: &BinaryOperator,
        all: bool,
    ) -> Result<Cell>;
    /// Same-statement derived/CTE reuse. Runs only for independently evaluable
    /// bodies that can be safely materialized once by the compiler.
    fn derived_safe_to_share(&self, query: &Query, context: EvalContext<'_>) -> bool;
}

#[derive(Clone)]
pub(crate) enum SavedRows {
    Metadata(Row),
    Data {
        json: std::sync::Arc<serde_json::value::RawValue>,
        width: usize,
        count: u64,
    },
}

pub(crate) trait QueryResults {
    fn configured(&self) -> bool;
    fn variable(&self, name: &str, global: bool) -> Cell;
    fn last_query_id(&self, offset: i64) -> Result<Cell>;
    fn metadata_schema(&self) -> Schema;
    fn result_schema(&self, query_id: &str) -> Result<Schema>;
    fn scan(&self, query_id: &str, metadata: bool) -> Result<(Schema, SavedRows)>;
}

pub(crate) trait RelationStatistics {
    fn relation_stats(&self, database: &str, table: &str) -> Result<crate::storage::ScanStats>;
}

pub(crate) trait Fulltext {
    fn eval(
        &self,
        columns: &[Ident],
        value: &Value,
        modifier: &Option<SearchModifier>,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell>;
}

#[derive(Default)]
pub(crate) struct EvaluationCache {
    kinds: RefCell<HashMap<Expr, Vec<(TypeScope, Kind)>>>,
    constants: RefCell<HashMap<Expr, Cell>>,
    in_ranges: RefCell<HashMap<Expr, Vec<(TypeScope, InRangeConstants)>>>,
}

#[derive(Clone)]
pub(crate) struct InRangeConstants {
    pub target: Kind,
    pub low: Cell,
    pub high: Cell,
    pub flag: u8,
    pub empty: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TypeScope {
    database: *const u8,
    schema: Option<*const Schema>,
    columns: Option<*const OuterColumn>,
    outer: Option<*const u8>,
}

impl EvaluationCache {
    fn type_scope(schema: Option<&Schema>, context: EvalContext<'_>) -> TypeScope {
        TypeScope {
            database: context.database.as_ptr(),
            schema: schema.map(std::ptr::from_ref),
            columns: context.scope_columns.map(|columns| columns.as_ptr()),
            outer: context
                .outer
                .map(|outer| std::ptr::from_ref(outer) as *const u8),
        }
    }

    pub(crate) fn in_range(
        &self,
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<InRangeConstants> {
        let scope = Self::type_scope(schema, context);
        self.in_ranges
            .borrow()
            .get(expr)?
            .iter()
            .find(|(candidate, _)| *candidate == scope)
            .map(|(_, result)| result.clone())
    }

    pub(crate) fn insert_in_range(
        &self,
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
        result: InRangeConstants,
    ) {
        let scope = Self::type_scope(schema, context);
        let mut entries = self.in_ranges.borrow_mut();
        let entry = entries.entry(expr.clone()).or_default();
        if !entry.iter().any(|(candidate, _)| *candidate == scope) {
            entry.push((scope, result));
        }
    }
    pub(crate) fn kind(
        &self,
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<Kind> {
        let scope = TypeScope {
            database: context.database.as_ptr(),
            schema: schema.map(std::ptr::from_ref),
            columns: context.scope_columns.map(|columns| columns.as_ptr()),
            outer: context
                .outer
                .map(|outer| std::ptr::from_ref(outer) as *const u8),
        };
        self.kinds
            .borrow()
            .get(expr)?
            .iter()
            .find(|(candidate, _)| *candidate == scope)
            .map(|(_, kind)| kind.clone())
    }

    pub(crate) fn insert_kind(
        &self,
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
        kind: Kind,
    ) {
        let scope = TypeScope {
            database: context.database.as_ptr(),
            schema: schema.map(std::ptr::from_ref),
            columns: context.scope_columns.map(|columns| columns.as_ptr()),
            outer: context
                .outer
                .map(|outer| std::ptr::from_ref(outer) as *const u8),
        };
        let mut kinds = self.kinds.borrow_mut();
        let entry = kinds.entry(expr.clone()).or_default();
        if !entry.iter().any(|(candidate, _)| *candidate == scope) {
            entry.push((scope, kind));
        }
    }

    pub(crate) fn constant(&self, expr: &Expr) -> Option<Cell> {
        self.constants.borrow().get(expr).cloned()
    }

    pub(crate) fn insert_constant(&self, expr: &Expr, value: Cell) {
        self.constants.borrow_mut().insert(expr.clone(), value);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CandidatePrimaryIn<'a> {
    pub table: &'a str,
    pub query: &'a Query,
}

// The statement owner supplies constant evaluation without a binder dependency on the evaluator.
pub(crate) type ValidateInRangeConstants =
    fn(&Expr, &[&Expr], &Kind, Option<&Schema>, EvalContext<'_>) -> Result<()>;

#[derive(Clone, Copy)]
pub(crate) struct EvalContext<'a> {
    pub database: &'a str,
    pub current_role: &'a str,
    pub tenant: u64,
    pub last_insert_id: u64,
    pub autocommit: bool,
    pub transaction_isolation: &'a str,
    pub transaction_read_only: bool,
    pub sql_mode: &'a str,
    pub character_set_results: &'a str,
    pub auto_increment_offset: u64,
    pub max_allowed_packet: u64,
    pub wait_timeout: u64,
    pub interactive_timeout: u64,
    pub lock_wait_timeout: u64,
    pub privilege_cache_enabled: bool,
    pub privilege_cache_global: bool,
    pub remap_hint: bool,
    pub protected_databases: &'a str,
    pub protected_databases_global: &'a str,
    pub query_results: Option<&'a dyn QueryResults>,
    pub view_security_invoker: bool,
    pub time_zone: &'a crate::time_zone::TimeZone,
    pub block_encryption_mode: &'a str,
    pub fulltext_relevancy_algorithm: &'a str,
    pub fulltext_bloom_filter_pushdown: bool,
    pub ivf_probe_limit: usize,
    pub ivf_preload_entries: bool,
    pub fulltext: Option<&'a dyn Fulltext>,
    pub fulltext_filter: bool,
    pub user_variables: Option<&'a crate::user_variable::UserVariables>,
    pub statement_time: std::time::SystemTime,
    pub password_policy: crate::password_policy::Policy,
    // Statement type and the live SQL mode determine division-by-zero errors.
    pub division_by_zero_is_error: bool,
    pub cancel: &'a std::sync::atomic::AtomicBool,
    pub like_patterns: &'a crate::like::Patterns,
    pub regexp_patterns: &'a crate::regexp::Patterns,
    pub subqueries: Option<&'a dyn Subqueries>,
    // Scoped to a grouped EXISTS build that supplied this independent filter.
    pub candidate_primary_in: Option<&'a CandidatePrimaryIn<'a>>,
    pub outer: Option<&'a OuterScope<'a>>,
    // Visible relation columns for the current SELECT's expression scope.
    pub scope_columns: Option<&'a [OuterColumn]>,
    // Applies only to the current SELECT, never to its derived/view sources.
    pub exists_only: bool,
    pub evaluation_cache: Option<&'a EvaluationCache>,
    pub validate_in_range_constants: ValidateInRangeConstants,
    // One statement-wide account shared by aggregate, JOIN, and SQL ORDER BY spills.
    pub spill_budget: Option<&'a SpillBudget>,
    // An enclosing consumer requires the legacy JOIN input order.
    pub join_reorder_forbidden: bool,
    pub binding_only: bool,
    pub group_bindings: Option<&'a GroupBindings>,
    pub lock_trace: Option<&'a crate::row_identity::Trace>,
}
