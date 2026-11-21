//! Bounded multi-source SELECT over the caller's transaction snapshot.
use crate::context::{EvalContext, OuterColumn};
use crate::expr::{eval, truth};
use crate::schema::table_name;
use crate::storage::{ScanStats, View};
use crate::types::*;
use sqlparser::ast::*;
use std::{
    cell::Cell as SharedCell, collections::HashMap, ops::ControlFlow, sync::atomic::AtomicBool,
};

const MAX_PAIRS: usize = 1_000_000;
const MAX_PAIR_BYTES: usize = 128 * 1024 * 1024;
const MAX_STATS_SCAN_ROWS: usize = 1024;

struct Source {
    alias: String,
    fields: Vec<Field>,
    row_key: bool,
}

impl Source {
    fn visible_fields(&self) -> usize {
        self.fields.len() - usize::from(self.row_key)
    }
}

fn row_key_field() -> Field {
    Field {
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

fn schema(sources: &[Source]) -> Schema {
    let mut fields = Vec::new();
    for source in sources {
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
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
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
    start: usize,
    end: usize,
    width: usize,
    using: Vec<MergedColumn>,
    kind: NodeKind,
}

enum NodeKind {
    Leaf(usize),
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
            NodeKind::Leaf(index) => {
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
        start: index,
        end: index + 1,
        width: sources[index].fields.len(),
        using: Vec::new(),
        kind: NodeKind::Leaf(index),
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

fn unfold_star(
    node: &Node,
    sources: &[Source],
    visited: &mut Vec<String>,
    projection: &mut Vec<SelectItem>,
) {
    if let NodeKind::Leaf(index) = &node.kind {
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

fn row_size(row: &Row) -> usize {
    let payload: usize = row
        .iter()
        .map(|cell| match cell {
            Cell::Decimal(s)
            | Cell::Date(s)
            | Cell::DateTime(s)
            | Cell::Timestamp(s)
            | Cell::Json(s)
            | Cell::Text(s) => s.len(),
            Cell::Vector(v) => v.len().saturating_mul(4),
            Cell::Vector64(v) => v.len().saturating_mul(8),
            _ => 0,
        })
        .sum();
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
enum Input<'a> {
    Stored(String, bool),
    Derived(&'a Query),
    View(Box<Query>),
    Generated(Option<crate::series::Plan>),
    Applied(crate::series::Source<'a>),
}

pub(crate) type DerivedExecutor<'a> = dyn Fn(&Query, bool, usize) -> Result<(Reply, Schema)> + 'a;
pub(crate) type SystemExecutor<'a> = dyn Fn(&str) -> Result<Option<Vec<(String, Row)>>> + 'a;

fn scan_with(
    view: &View<'_>,
    input: &Input<'_>,
    cancel: &AtomicBool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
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
    let rows = match input {
        Input::Stored(name, _) => match execute_system(name)? {
            Some(rows) => rows,
            None => view.rows(name, cancel, None)?,
        },
        Input::Derived(..) | Input::View(..) => {
            let query = match input {
                Input::Derived(query) => *query,
                Input::View(query) => query.as_ref(),
                _ => unreachable!(),
            };
            let rows = execute_derived
                .ok_or_else(|| bad("derived source execution is unavailable"))?(
                query,
                false,
                depth + 1,
            )?
            .0
            .rows;
            for row in rows {
                check_cancel(cancel)?;
                if !emit((String::new(), row))? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Input::Generated(_) => unreachable!(),
        Input::Applied(_) => return Err(bad("correlated source requires its left row")),
    };
    let include_key = matches!(input, Input::Stored(_, true));
    for (key, mut row) in rows {
        check_cancel(cancel)?;
        if include_key {
            row.push(Cell::Text(key));
        }
        if !emit((String::new(), row))? {
            return Ok(false);
        }
    }
    Ok(true)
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
        cancel,
        depth,
        execute_derived,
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

fn hash_compatible(left: &Kind, right: &Kind) -> bool {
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

fn collect_hash_plan(expr: &Expr, left_width: usize, schema: &Schema, plan: &mut HashPlan) {
    match expr {
        Expr::Nested(inner) => collect_hash_plan(inner, left_width, schema, plan),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            collect_hash_plan(left, left_width, schema, plan);
            collect_hash_plan(right, left_width, schema, plan);
        }
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } => {
            let (Some(left), Some(right)) = (joined_column(left), joined_column(right)) else {
                return;
            };
            let (left, right) =
                if left < left_width && (left_width..schema.fields.len()).contains(&right) {
                    (left, right - left_width)
                } else if right < left_width && (left_width..schema.fields.len()).contains(&left) {
                    (right, left - left_width)
                } else {
                    return;
                };
            if hash_compatible(
                &schema.fields[left].kind,
                &schema.fields[left_width + right].kind,
            ) {
                plan.left.push(left);
                plan.right.push(right);
            }
        }
        _ => (),
    }
}

fn hash_plan(condition: Option<&Expr>, left_width: usize, schema: &Schema) -> Option<HashPlan> {
    let mut plan = HashPlan::default();
    collect_hash_plan(condition?, left_width, schema, &mut plan);
    (!plan.left.is_empty()).then_some(plan)
}

fn hash_key(row: &Row, columns: &[usize]) -> Result<Option<Vec<crate::aggregate::Key>>> {
    let mut key = Vec::with_capacity(columns.len());
    for &column in columns {
        let cell = &row[column];
        if *cell == Cell::Null {
            return Ok(None);
        }
        key.push(crate::aggregate::key(cell)?);
    }
    Ok(Some(key))
}

fn build_hash(
    rows: &[Row],
    columns: &[usize],
    cancel: &AtomicBool,
) -> Result<HashMap<Vec<crate::aggregate::Key>, Vec<usize>>> {
    let mut table = HashMap::new();
    let mut bytes = 0usize;
    for (index, row) in rows.iter().enumerate() {
        check_cancel(cancel)?;
        let Some(key) = hash_key(row, columns)? else {
            continue;
        };
        // Charge an upper bound for each entry and bucket index. Duplicate keys
        // conservatively retain the charge for their transient lookup key.
        bytes = bytes
            .saturating_add(std::mem::size_of::<Vec<crate::aggregate::Key>>())
            .saturating_add(std::mem::size_of::<Vec<usize>>())
            .saturating_add(std::mem::size_of::<usize>());
        for &column in columns {
            bytes = bytes
                .saturating_add(std::mem::size_of::<crate::aggregate::Key>())
                .saturating_add(crate::aggregate::payload(&row[column]));
        }
        if bytes > MAX_RESULT {
            return Err(Error::resource("join hash build exceeds 4 MiB"));
        }
        table.entry(key).or_insert_with(Vec::new).push(index);
    }
    Ok(table)
}

fn stored_leaf(node: &Node, inputs: &[Input<'_>]) -> Option<usize> {
    let NodeKind::Leaf(index) = &node.kind else {
        return None;
    };
    matches!(inputs[*index], Input::Stored(..)).then_some(*index)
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
    if matches!(mode, Mode::Inner)
        && hash_plan(condition.as_deref(), left.width, &current_schema).is_some()
        && let (Some(left_index), Some(right_index)) =
            (stored_leaf(left, inputs), stored_leaf(right, inputs))
    {
        for index in [left_index, right_index] {
            if stats[index].is_none() {
                let Input::Stored(name, _) = &inputs[index] else {
                    unreachable!()
                };
                stats[index] = Some(view.scan_stats(name, cancel, MAX_STATS_SCAN_ROWS)?);
            }
        }
    }
    prepare_hash_join_stats(left, view, cancel, inputs, sources, stats)?;
    prepare_hash_join_stats(right, view, cancel, inputs, sources, stats)
}

#[allow(clippy::too_many_arguments)]
fn execute_node(
    node: &Node,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    inputs: &[Input<'_>],
    scan_stats: &[Option<ScanStats>],
    sources: &[Source],
    pairs: &SharedCell<usize>,
    pair_bytes: &SharedCell<usize>,
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    let NodeKind::Join {
        left,
        right,
        mode,
        condition,
    } = &node.kind
    else {
        let NodeKind::Leaf(index) = &node.kind else {
            unreachable!()
        };
        return scan_with(
            view,
            &inputs[*index],
            cancel,
            depth,
            execute_derived,
            execute_system,
            emit,
        );
    };
    let current_schema = schema(&sources[node.start..node.end]);
    let hash = hash_plan(condition.as_deref(), left.width, &current_schema);
    // MO swaps INNER children when left Outcnt*size_factor is smaller, making
    // the original left side the build input. Rust uses actual row counts and
    // encoded value bytes from the same View for that bounded decision. An
    // incomplete right scan is a lower bound; an incomplete left scan cannot
    // prove a swap. Other modes and non-leaf inputs retain their direction.
    let build_right = if matches!(mode, Mode::Right) {
        false
    } else if matches!(mode, Mode::Inner) && hash.is_some() {
        let side_stats =
            |node: &Node| stored_leaf(node, inputs).and_then(|index| scan_stats[index]);
        match (side_stats(left), side_stats(right)) {
            (Some(left), Some(right)) if left.complete => {
                let weighted =
                    |stats: ScanStats| stats.rows as f64 * (stats.bytes as f64).powf(0.1);
                weighted(left) >= weighted(right)
            }
            _ => true,
        }
    } else {
        true
    };
    let (build_node, probe_node) = if build_right {
        (right, left)
    } else {
        (left, right)
    };
    let mut build_rows = Vec::new();
    let mut build_bytes = 0;
    execute_node(
        build_node,
        view,
        context,
        cancel,
        depth,
        execute_derived,
        execute_system,
        inputs,
        scan_stats,
        sources,
        pairs,
        pair_bytes,
        &mut |(_, row)| {
            push(&mut build_rows, row, &mut build_bytes)?;
            Ok(true)
        },
    )?;
    let mut matched = vec![false; build_rows.len()];
    let pair = |l: &Row, r: &Row| -> Result<Option<Row>> {
        check_cancel(cancel)?;
        pairs.set(pairs.get().saturating_add(1));
        if pairs.get() > MAX_PAIRS {
            return Err(Error::resource("join exceeds 1000000 candidate pairs"));
        }
        pair_bytes.set(
            pair_bytes
                .get()
                .saturating_add(row_size(l))
                .saturating_add(row_size(r)),
        );
        if pair_bytes.get() > MAX_PAIR_BYTES {
            return Err(Error::resource("join candidate processing exceeds 128 MiB"));
        }
        let mut row = l.clone();
        row.extend(r.iter().cloned());
        if let Some(condition) = condition
            && truth(eval(condition, Some(&current_schema), &row, context)?)? != Some(true)
        {
            return Ok(None);
        }
        Ok(Some(row))
    };
    if let Some(plan) = hash {
        let (build_columns, probe_columns) = if build_right {
            (&plan.right, &plan.left)
        } else {
            (&plan.left, &plan.right)
        };
        let table = build_hash(&build_rows, build_columns, cancel)?;
        if !execute_node(
            probe_node,
            view,
            context,
            cancel,
            depth,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &mut |(_, probe)| {
                check_cancel(cancel)?;
                let mut any = false;
                if let Some(key) = hash_key(&probe, probe_columns)?
                    && let Some(bucket) = table.get(&key)
                {
                    for &index in bucket {
                        let build = &build_rows[index];
                        let (l, r) = if build_right {
                            (&probe, build)
                        } else {
                            (build, &probe)
                        };
                        if let Some(row) = pair(l, r)? {
                            any = true;
                            if build_right {
                                matched[index] = true;
                            }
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
                    return emit((String::new(), row));
                }
                Ok(true)
            },
        )? {
            return Ok(false);
        }
    } else if matches!(mode, Mode::Right) {
        if !execute_node(
            probe_node,
            view,
            context,
            cancel,
            depth,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &mut |(_, probe)| {
                let mut any = false;
                for l in &build_rows {
                    if let Some(row) = pair(l, &probe)? {
                        any = true;
                        if !emit((String::new(), row))? {
                            return Ok(false);
                        }
                    }
                }
                if !any {
                    let mut row = vec![Cell::Null; left.width];
                    row.extend(probe);
                    return emit((String::new(), row));
                }
                Ok(true)
            },
        )? {
            return Ok(false);
        }
    } else if !execute_node(
        probe_node,
        view,
        context,
        cancel,
        depth,
        execute_derived,
        execute_system,
        inputs,
        scan_stats,
        sources,
        pairs,
        pair_bytes,
        &mut |(_, probe)| {
            let mut any = false;
            for (i, r) in build_rows.iter().enumerate() {
                if let Some(row) = pair(&probe, r)? {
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
                return emit((String::new(), row));
            }
            Ok(true)
        },
    )? {
        return Ok(false);
    }
    if matches!(mode, Mode::Full) {
        for (r, matched) in build_rows.into_iter().zip(matched) {
            if !matched {
                check_cancel(cancel)?;
                let mut row = vec![Cell::Null; left.width];
                row.extend(r);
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
        false,
    )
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
        true,
    )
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
    update_keys: bool,
) -> Result<(Reply, Schema)> {
    let apply = crate::series::is_apply(query);
    let tables = crate::sql::sources(query)?;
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
            )?;
            let left_schema = crate::sql::aliased_schema(left_schema, alias)?;
            Source {
                alias: alias.map_or_else(String::new, |alias| alias.name.value.clone()),
                fields: left_schema.fields,
                row_key: false,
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
                alias,
                fields: left_schema.fields,
                row_key: false,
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
        let (alias, source_schema, input) = if apply && index == 1 {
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
            )?;
            let source_schema = crate::sql::aliased_schema(source_schema, alias)?;
            // An empty alias permits unqualified binding without exposing a synthetic qualifier.
            (
                alias.map_or_else(String::new, |alias| alias.name.value.clone()),
                source_schema,
                Input::Derived(inner),
            )
        } else {
            let name = table_name(crate::sql::relation(table)?, context.database)?;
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
                (alias, source_schema, Input::Stored(name, update_keys))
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
        let row_key = matches!(input, Input::Stored(_, true));
        sources.push(Source {
            alias,
            fields: source_schema.fields,
            row_key,
        });
        inputs.push(input);
    }
    let combined = schema(&sources);
    let mut scope_columns = Vec::with_capacity(combined.fields.len());
    let mut source_offset = 0;
    for source in &sources {
        for (field, index) in source
            .fields
            .iter()
            .take(source.visible_fields())
            .zip(source_offset..)
        {
            scope_columns.push(OuterColumn {
                qualifier: Some(source.alias.clone()),
                name: field.name.clone(),
                storage_name: format!("__mors_join_{index}"),
                index,
            });
        }
        source_offset += source.fields.len();
    }
    let context = EvalContext {
        scope_columns: Some(&scope_columns),
        ..context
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
    let tree = if apply {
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
    let input = |emit: &mut RowVisitor<'_>| -> Result<()> {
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
                        return Err(Error::resource("join exceeds 1000000 candidate pairs"));
                    }
                    pair_bytes = pair_bytes
                        .saturating_add(row_size(&left))
                        .saturating_add(row_size(&right));
                    if pair_bytes > MAX_PAIR_BYTES {
                        return Err(Error::resource("join candidate processing exceeds 128 MiB"));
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
        let mut scan_stats = vec![None; inputs.len()];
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
        execute_node(
            tree.as_ref().unwrap(),
            view,
            context,
            cancel,
            depth,
            execute_derived,
            execute_system,
            &inputs,
            &scan_stats,
            &sources,
            &pairs,
            &pair_bytes,
            emit,
        )
        .map(|_| ())
    };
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
                None,
                |_, _, emit, precheck| {
                    let rows = plan.execute_with(
                        input,
                        Some(&combined),
                        select.selection.as_ref(),
                        context,
                        cancel,
                    )?;
                    precheck(&rows)?;
                    for row in rows {
                        if !emit(row)? {
                            break;
                        }
                    }
                    Ok(())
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
            None,
            |_, materialize, emit, precheck| {
                if materialize {
                    let mut collected = Vec::new();
                    let mut bytes = 0;
                    input(&mut |(_, row)| {
                        push(&mut collected, row, &mut bytes)?;
                        Ok(true)
                    })?;
                    let rows = collected
                        .into_iter()
                        .map(|row| (String::new(), row))
                        .collect::<Vec<_>>();
                    precheck(&rows)?;
                    for row in rows {
                        if !emit(row)? {
                            break;
                        }
                    }
                    return Ok(());
                }
                input(emit)
            },
        ),
    )
}
