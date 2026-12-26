use crate::conditional::null_literal;
use crate::context::{EvalContext, outer_qualifier_exists, resolve_scope};
use crate::schema::{field_index, vector_kind};
use crate::types::*;
use sqlparser::ast::*;

pub(crate) mod columns;

pub(crate) const MAX_SCOPED_SUBQUERIES: usize = 32;

pub(crate) fn scoped_subquery_limit() -> Error {
    Error::resource("more than 32 independent subqueries")
}

pub(crate) fn is_unquoted_variable(name: &Ident) -> bool {
    name.quote_style.is_none() && name.value.starts_with('@')
}

/// Bind source-independent projection constants whose storage kind differs
/// from ordinary expression validation. No row or session value is inspected.
pub(crate) fn projection_literal(expr: &Expr) -> Result<Option<(Kind, Cell)>> {
    match unparenthesized(expr) {
        Expr::Value(Value::Null) => Ok(Some((Kind::Bool, Cell::Null))),
        Expr::Value(Value::SingleQuotedString(value)) => {
            let width = value.chars().count();
            let kind = if width == 0 {
                Kind::Char(0)
            } else {
                Kind::Varchar(width)
            };
            Ok(Some((kind, Cell::Text(value.clone()))))
        }
        _ => crate::decimal::fixed_literal(expr),
    }
}

// Unnamed projection headings use the outer expression; inner parentheses stay.
pub(crate) fn unparenthesized(mut expr: &Expr) -> &Expr {
    while let Expr::Nested(inner) = expr {
        expr = inner;
    }
    expr
}

#[derive(Clone, Copy)]
pub(crate) enum SelectAliasMode {
    BeforeColumns,
    AfterColumns,
}

// MO expands explicit SELECT aliases only in the current query scope. HAVING
// gives source columns priority; ORDER BY gives aliases priority.
pub(crate) fn expand_select_aliases(
    expression: &Expr,
    projection: &[SelectItem],
    source: Option<&Schema>,
    mode: SelectAliasMode,
) -> Expr {
    struct Expand<'a> {
        projection: &'a [SelectItem],
        source: Option<&'a Schema>,
        mode: SelectAliasMode,
        query_depth: usize,
        expression_depth: usize,
        replacement_depth: Option<usize>,
    }
    impl VisitorMut for Expand<'_> {
        type Break = ();

        fn pre_visit_query(&mut self, _: &mut Query) -> std::ops::ControlFlow<()> {
            self.query_depth += 1;
            std::ops::ControlFlow::Continue(())
        }

        fn post_visit_query(&mut self, _: &mut Query) -> std::ops::ControlFlow<()> {
            self.query_depth -= 1;
            std::ops::ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, expr: &mut Expr) -> std::ops::ControlFlow<()> {
            self.expression_depth += 1;
            if self.query_depth != 0 || self.replacement_depth.is_some() {
                return std::ops::ControlFlow::Continue(());
            }
            let Expr::Identifier(name) = expr else {
                return std::ops::ControlFlow::Continue(());
            };
            if is_unquoted_variable(name) {
                return std::ops::ControlFlow::Continue(());
            }
            if matches!(self.mode, SelectAliasMode::AfterColumns)
                && self.source.is_some_and(|schema| {
                    schema
                        .fields
                        .iter()
                        .any(|field| crate::schema::name_eq(&field.name, &name.value))
                })
            {
                return std::ops::ControlFlow::Continue(());
            }
            if let Some(replacement) = self.projection.iter().rev().find_map(|item| match item {
                SelectItem::ExprWithAlias { expr, alias }
                    if crate::schema::name_eq(&alias.value, &name.value) =>
                {
                    Some(expr.clone())
                }
                _ => None,
            }) {
                *expr = replacement;
                // qualifyColumnNames returns the alias AST directly; it does
                // not recursively expand names inside that replacement.
                self.replacement_depth = Some(self.expression_depth);
            }
            std::ops::ControlFlow::Continue(())
        }

        fn post_visit_expr(&mut self, _: &mut Expr) -> std::ops::ControlFlow<()> {
            if self.replacement_depth == Some(self.expression_depth) {
                self.replacement_depth = None;
            }
            self.expression_depth -= 1;
            std::ops::ControlFlow::Continue(())
        }
    }

    let mut expression = expression.clone();
    let _ = VisitMut::visit(
        &mut expression,
        &mut Expand {
            projection,
            source,
            mode,
            query_depth: 0,
            expression_depth: 0,
            replacement_depth: None,
        },
    );
    expression
}

fn unaliased_order_column<'a>(item: &'a SelectItem, name: &str) -> Option<&'a Expr> {
    let SelectItem::UnnamedExpr(expr) = item else {
        return None;
    };
    match expr {
        Expr::Identifier(column) if crate::schema::name_eq(&column.value, name) => Some(expr),
        Expr::CompoundIdentifier(parts)
            if parts
                .last()
                .is_some_and(|column| crate::schema::name_eq(&column.value, name)) =>
        {
            Some(expr)
        }
        _ => None,
    }
}

fn ambiguous_order_column(name: &str) -> Error {
    Error::new(
        20301,
        "HY000",
        format!("invalid input: Column '{name}' in order clause is ambiguous"),
    )
}

// A direct ORDER BY name resolves to an explicit alias or an unaliased direct
// projection before falling back to ordinary expression binding.
pub(crate) fn resolve_order_identifier(
    projection: &[SelectItem],
    name: &Ident,
) -> Result<Option<Expr>> {
    let mut aliases = projection.iter().filter_map(|item| match item {
        SelectItem::ExprWithAlias { expr, alias }
            if crate::schema::name_eq(&alias.value, &name.value) =>
        {
            Some(expr)
        }
        _ => None,
    });
    if let Some(alias) = aliases.next() {
        if aliases.next().is_some()
            || projection
                .iter()
                .any(|item| unaliased_order_column(item, &name.value).is_some())
        {
            return Err(ambiguous_order_column(&name.value));
        }
        return Ok(Some(alias.clone()));
    }

    let mut matches = Vec::new();
    for expression in projection
        .iter()
        .filter_map(|item| unaliased_order_column(item, &name.value))
    {
        if !matches.contains(&expression) {
            matches.push(expression);
        }
    }
    if matches.len() > 1 {
        return Err(ambiguous_order_column(&name.value));
    }
    Ok(matches.first().map(|expression| (*expression).clone()))
}

pub(crate) fn order_position(expr: &Expr, projection_len: usize) -> Result<Option<usize>> {
    if let Expr::UnaryOp {
        op: UnaryOperator::Plus,
        expr,
    } = expr
    {
        return order_position(expr, projection_len);
    }
    let (number, negative) = match expr {
        Expr::Value(Value::Number(number, _)) => (number, false),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => match expr.as_ref() {
            Expr::Value(Value::Number(number, _)) => (number, true),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::new(
            1149,
            "42000",
            "SQL syntax error: non-integer constant in ORDER BY",
        ));
    }
    let index = if negative {
        None
    } else {
        number
            .parse::<usize>()
            .ok()
            .and_then(|position| position.checked_sub(1))
            .filter(|index| *index < projection_len)
    };
    let Some(index) = index else {
        let position = if negative && number != "0" {
            format!("-{number}")
        } else {
            number.clone()
        };
        return Err(Error::new(
            1149,
            "42000",
            format!("SQL syntax error: ORDER BY position {position} is not in select list"),
        ));
    };
    Ok(Some(index))
}

pub(crate) fn no_tables_used() -> Error {
    Error::new(1064, "HY000", "SQL parser error: No tables used")
}

pub(crate) fn quantified_left_subquery() -> Error {
    Error::new(
        20105,
        "HY000",
        "not supported: a quantified subquery's left operand can't contain subquery",
    )
}

pub(crate) fn quantified_subquery_column_count(width: usize) -> Error {
    Error::new(
        20301,
        "HY000",
        if width == 1 {
            "invalid input: subquery should return 1 column".to_owned()
        } else {
            format!("invalid input: subquery should return {width} columns")
        },
    )
}

pub(crate) fn in_subquery_row_width(width: usize) -> Error {
    if width == 1 {
        scalar_in_column_count()
    } else {
        Error::new(
            1241,
            "21000",
            format!("Operand should contain {width} column(s)"),
        )
    }
}

pub(crate) fn scalar_subquery_column_count() -> Error {
    Error::new(1241, "21000", "Operand should contain 1 column(s)")
}

pub(crate) fn scalar_subquery_multiple_rows() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: scalar subquery returns more than 1 row",
    )
}

pub(crate) fn scalar_in_column_count() -> Error {
    Error::new(
        20301,
        "HY000",
        "invalid input: subquery returns more than 1 column",
    )
}

pub(crate) fn args(function: &Function) -> Result<Vec<&Expr>> {
    let list = match &function.args {
        FunctionArguments::List(list) => list,
        FunctionArguments::None
            if matches!(
                function.name.to_string().to_ascii_lowercase().as_str(),
                "now" | "current_timestamp" | "localtime" | "localtimestamp"
            ) =>
        {
            return Ok(Vec::new());
        }
        _ => return Err(Error::unsupported("function arguments are not implemented")),
    };
    let values = list
        .args
        .iter()
        .map(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => Ok(e),
            _ => Err(Error::unsupported(
                "named or wildcard function arguments are not implemented",
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    if !list.clauses.is_empty()
        || list.duplicate_treatment.is_some()
        || function.to_string()
            != format!(
                "{}({})",
                function.name,
                values
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
    {
        return Err(Error::unsupported("function modifiers are not implemented"));
    }
    Ok(values)
}

fn metric_args(
    name: &str,
    values: &[&Expr],
    schema: Option<&Schema>,
    validation: Option<EvalContext<'_>>,
) -> Result<()> {
    let kinds = values
        .iter()
        .map(|e| validate_expr_with(e, schema, validation))
        .collect::<Result<Vec<_>>>()?;
    if kinds.iter().any(Kind::is_number) {
        return Err(function_argument_error(name, values, &kinds));
    }
    Ok(())
}

fn function_argument_error(name: &str, values: &[&Expr], kinds: &[Kind]) -> Error {
    let labels = values
        .iter()
        .zip(kinds)
        .map(|(expr, kind)| {
            if matches!(expr, Expr::Value(Value::Null)) {
                "ANY"
            } else {
                match kind {
                    Kind::Bool => "BOOL",
                    Kind::Int => "BIGINT",
                    Kind::Uint64 => "BIGINT UNSIGNED",
                    Kind::Int32 | Kind::Int24 => "INT",
                    Kind::Uint32 | Kind::Uint24 => "INT UNSIGNED",
                    Kind::Int8 => "TINYINT",
                    Kind::Uint8 => "TINYINT UNSIGNED",
                    Kind::Int16 => "SMALLINT",
                    Kind::Uint16 => "SMALLINT UNSIGNED",
                    Kind::Float => "DOUBLE",
                    Kind::Float32 => "FLOAT",
                    Kind::Decimal(..) => "DECIMAL",
                    Kind::Date => "DATE",
                    Kind::DateTime(_) => "DATETIME",
                    Kind::Timestamp(_) => "TIMESTAMP",
                    Kind::Time(_) => "TIME",
                    Kind::Json => "JSON",
                    Kind::Vector(_) => "VECF32",
                    Kind::Vector64(_) => "VECF64",
                    Kind::Text | Kind::Char(_) | Kind::Varchar(_) => "VARCHAR",
                    Kind::Binary | Kind::FixedBinary(_) => "BINARY",
                    Kind::Varbinary(_) => "VARBINARY",
                    Kind::Blob => "BLOB",
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    Error::new(
        20203,
        "HY000",
        format!("invalid argument function {name}, bad value [{labels}]"),
    )
}

pub(crate) fn row_values(expr: &Expr) -> &[Expr] {
    match expr {
        Expr::Tuple(values) => values,
        _ => std::slice::from_ref(expr),
    }
}

fn contains_subquery(expr: &Expr) -> bool {
    visit_expressions(expr, |expr| {
        if matches!(
            expr,
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
        ) {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
    .is_break()
}

fn reject_json(kind: &Kind) -> Result<()> {
    if *kind == Kind::Json {
        return Err(Error::unsupported("JSON operation is not implemented"));
    }
    Ok(())
}

pub(crate) fn validate_predicate(expr: &Expr, schema: Option<&Schema>) -> Result<()> {
    reject_json(&validate_expr(expr, schema)?)
}

pub(crate) fn validate_predicate_in(
    expr: &Expr,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<()> {
    reject_json(&validate_expr_in(expr, schema, context)?)
}

fn comparable(left: &Kind, right: &Kind) -> bool {
    let text = |kind: &Kind| matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_));
    (left.is_number() && right.is_number())
        || (left.is_binary() && (right.is_binary() || right.is_text()))
        || (right.is_binary() && left.is_text())
        || (matches!(left, Kind::Bool)
            && (matches!(right, Kind::Bool) || right.is_integer() || text(right)))
        || (matches!(right, Kind::Bool) && (left.is_integer() || text(left)))
        || (text(left) && text(right))
        || (left.is_integer() && text(right))
        || (right.is_integer() && text(left))
        || (matches!(left, Kind::Decimal(..)) && text(right))
        || (matches!(right, Kind::Decimal(..)) && text(left))
        || (matches!(left, Kind::Uint64) && text(right))
        || (matches!(right, Kind::Uint64) && text(left))
        || (matches!(left, Kind::Date)
            && (matches!(right, Kind::Date) || text(right) || right.is_integer()))
        || (matches!(right, Kind::Date) && (text(left) || left.is_integer()))
        || (matches!(left, Kind::DateTime(_))
            && (matches!(right, Kind::DateTime(_)) || text(right)))
        || (matches!(right, Kind::DateTime(_)) && text(left))
        || (matches!(left, Kind::Timestamp(_))
            && (matches!(right, Kind::Timestamp(_)) || text(right)))
        || (matches!(right, Kind::Timestamp(_)) && text(left))
        || (matches!(left, Kind::Time(_))
            && (matches!(right, Kind::Time(_)) || text(right) || right.is_number()))
        || (matches!(right, Kind::Time(_)) && (text(left) || left.is_number()))
}

// IN_RANGE uses the original MO literal types for overload selection; the
// general expression binder deliberately represents those more coarsely.
fn in_range_kind(expr: &Expr, kind: &Kind) -> Option<Kind> {
    if null_literal(expr) {
        return None;
    }
    match unparenthesized(expr) {
        Expr::Value(Value::Boolean(_)) => Some(Kind::Bool),
        Expr::Value(Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) => {
            Some(if s.is_empty() {
                Kind::Char(0)
            } else {
                Kind::Varchar(s.len())
            })
        }
        _ => {
            if let Some(number) = crate::decimal::literal(expr)
                && number.contains('.')
                && !number.contains(['e', 'E'])
            {
                let scale = number.split_once('.').map_or(0, |(_, f)| f.len());
                let digits = number
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>();
                let small = digits.trim_start_matches('0').len() <= 18 && scale <= 18;
                // Precision 0 denotes a DECIMAL64 literal (MO gives it width 18);
                // declared DECIMAL columns retain their actual width.
                return Some(Kind::Decimal(if small { 0 } else { 38 }, scale));
            }
            Some(kind.clone())
        }
    }
}

fn in_range_same_oid(a: &Kind, b: &Kind) -> bool {
    match (a, b) {
        (Kind::Decimal(p, _), Kind::Decimal(q, _)) => {
            (p <= &16) == (q <= &16) && (p <= &38) == (q <= &38)
        }
        (Kind::Char(_), Kind::Char(_))
        | (Kind::Varchar(_), Kind::Varchar(_))
        | (Kind::Time(_), Kind::Time(_))
        | (Kind::DateTime(_), Kind::DateTime(_))
        | (Kind::Timestamp(_), Kind::Timestamp(_)) => true,
        _ => a == b,
    }
}

fn in_range_pair(left: &Kind, right: &Kind) -> Option<Kind> {
    if in_range_same_oid(left, right) {
        return Some(left.clone());
    }
    if left.is_text() && right.is_text() {
        return match (left, right) {
            (Kind::Char(_), Kind::Varchar(_)) | (Kind::Varchar(_), Kind::Char(_)) => {
                Some(Kind::Varchar(0))
            }
            (Kind::Text, Kind::Char(_) | Kind::Varchar(_)) => Some(right.clone()),
            (Kind::Text, _) | (_, Kind::Text) => Some(left.clone()),
            _ => None,
        };
    }
    if left.is_text() || right.is_text() {
        let other = if left.is_text() { right } else { left };
        return match other {
            Kind::Decimal(p, _) if *p <= 38 => Some(Kind::Float),
            Kind::Bool
            | Kind::Date
            | Kind::Time(_)
            | Kind::DateTime(_)
            | Kind::Timestamp(_)
            | Kind::Float
            | Kind::Float32
            | Kind::Decimal(..) => Some(other.clone()),
            k if k.is_integer() => Some(k.clone()),
            _ => None,
        };
    }
    if matches!(left, Kind::Bool) && right.is_integer() {
        return Some(right.clone());
    }
    if matches!(right, Kind::Bool) && left.is_integer() {
        return Some(left.clone());
    }
    if left.is_number() && right.is_number() {
        if matches!(left, Kind::Float | Kind::Float32)
            || matches!(right, Kind::Float | Kind::Float32)
        {
            return Some(Kind::Float);
        }
        if matches!(left, Kind::Decimal(..))
            || matches!(right, Kind::Decimal(..))
            || matches!(
                (left, right),
                (Kind::Int, Kind::Uint64) | (Kind::Uint64, Kind::Int)
            )
        {
            // MO merges the scales of the two *first-operand* targets.
            let scale = match left {
                Kind::Decimal(_, scale) => *scale,
                _ => 0,
            };
            let precision = if matches!(left, Kind::Decimal(p, _) if *p > 38)
                || matches!(right, Kind::Decimal(p, _) if *p > 38)
            {
                65
            } else {
                38
            };
            return Some(Kind::Decimal(precision, scale));
        }
        // The common official case is a narrow integer column and INT64 literals.
        if *left == Kind::Int || *right == Kind::Int {
            return Some(Kind::Int);
        }
    }
    None
}

fn in_range_narrow_literal(expr: &Expr, source: &Kind, target: &Kind) -> bool {
    if crate::decimal::literal(expr).is_none()
        && !matches!(
            unparenthesized(expr),
            Expr::Value(
                Value::SingleQuotedString(_) | Value::DoubleQuotedString(_) | Value::Boolean(_)
            )
        )
    {
        return false;
    }
    if in_range_same_oid(source, target)
        && !matches!(
            (source, target),
            (Kind::Decimal(..), Kind::Decimal(..))
                | (Kind::Char(_), Kind::Char(_))
                | (Kind::Varchar(_), Kind::Varchar(_))
        )
    {
        return true;
    }
    if let Some(number) = crate::decimal::literal(expr) {
        if source.is_integer() && target.is_integer() {
            let value = number
                .parse::<i64>()
                .map(Cell::Int)
                .or_else(|_| number.parse::<u64>().map(Cell::UInt));
            return value.is_ok_and(|v| crate::numeric_cast::cast(v, target).is_ok());
        }
        if source.is_integer() && matches!(target, Kind::Float | Kind::Float32) {
            let limit = if *target == Kind::Float32 {
                16_777_216_i64
            } else {
                i32::MAX as i64
            };
            return number
                .parse::<i64>()
                .is_ok_and(|v| v >= -limit && v <= limit);
        }
        if let (Kind::Decimal(_, s), Kind::Decimal(_, t)) = (source, target) {
            return s <= t
                || number
                    .split_once('.')
                    .is_some_and(|(_, frac)| frac.chars().skip(*t).all(|c| c == '0'));
        }
    }
    if let Expr::Value(Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) =
        unparenthesized(expr)
    {
        return match target {
            Kind::Char(n) | Kind::Varchar(n) => s.len() <= *n,
            Kind::Text => true,
            _ => false,
        };
    }
    false
}

pub(crate) fn in_range_target(values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    let types = (0..3)
        .map(|i| in_range_kind(values[i], &kinds[i]))
        .collect::<Vec<_>>();
    let pair = |index: usize| match (&types[0], &types[index]) {
        (None, Some(k)) | (Some(k), None) => Some(k.clone()),
        (None, None) => Some(Kind::Int),
        (Some(a), Some(b)) => in_range_pair(a, b),
    };
    let (Some(low), Some(high)) = (pair(1), pair(2)) else {
        return Err(Error::unsupported(
            "IN_RANGE comparison types are not implemented",
        ));
    };
    if !in_range_same_oid(&low, &high) {
        return Err(Error::new(
            20203,
            "HY000",
            "invalid argument function in_range",
        ));
    }
    if let (Some(first), Some(lo), Some(hi)) = (&types[0], &types[1], &types[2])
        && in_range_narrow_literal(values[1], lo, first)
        && in_range_narrow_literal(values[2], hi, first)
    {
        return Ok(first.clone());
    }
    match (low, high) {
        (Kind::Decimal(p, s), Kind::Decimal(_, t)) => Ok(Kind::Decimal(p, s.max(t))),
        (target, _) => Ok(target),
    }
}

pub(crate) fn comparison_operand(column: &Kind, peer: &Expr, peer_kind: &Kind) -> Result<()> {
    if column.is_integer()
        && let Some(value) = crate::string_functions::binary_number(peer)
    {
        crate::numeric_cast::cast(
            value?,
            if *column == Kind::Uint64 {
                &Kind::Uint64
            } else {
                &Kind::Int
            },
        )?;
    }
    if column.is_integer() && *column != Kind::Uint64 {
        match peer {
            Expr::Nested(inner) => return comparison_operand(column, inner, peer_kind),
            Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
                // Constant coercions must also fail for an empty table.
                crate::numeric_cast::cast(Cell::Text(value.clone()), &Kind::Int)?;
            }
            _ => {}
        }
    }
    if !matches!(column, Kind::Decimal(..)) || null_literal(peer) {
        return Ok(());
    }
    if crate::decimal::comparison_literal(peer)?.is_some()
        || matches!(
            peer,
            Expr::Value(Value::SingleQuotedString(_) | Value::DoubleQuotedString(_))
        )
        || peer_kind.is_integer()
        || matches!(peer_kind, Kind::Decimal(..))
    {
        return Ok(());
    }
    Err(Error::unsupported(
        "mixed DECIMAL comparison is not implemented",
    ))
}

// Simple CASE and NULLIF are rewritten to equality by MO. Keep their operand
// validation on the same path as ordinary comparison operators.
pub(crate) fn validate_comparison_operands(
    left: &Expr,
    left_kind: &Kind,
    right: &Expr,
    right_kind: &Kind,
) -> Result<()> {
    if (matches!(left_kind, Kind::Bool) || matches!(right_kind, Kind::Bool))
        && !null_literal(left)
        && !null_literal(right)
        && !comparable(left_kind, right_kind)
    {
        return Err(Error::unsupported(
            "BOOL comparison type is not implemented",
        ));
    }
    comparison_operand(left_kind, right, right_kind)?;
    comparison_operand(right_kind, left, left_kind)
}

// Use the same fixed constant as the vector probe for a DECIMAL peer.
// A floating peer retains ordinary floating literal semantics.
fn probe_kind(expr: &Expr, ordinary: Kind, peer: &Kind) -> Result<Kind> {
    if matches!(peer, Kind::Decimal(..))
        && let Some((kind, _)) = crate::decimal::fixed_literal(expr)?
    {
        return Ok(kind);
    }
    Ok(ordinary)
}

// Only this mixed pair uses DOUBLE. In particular, it is not a shared
// hash domain and does not imply integer/decimal membership support.
fn floating_decimal_pair(left: &Kind, right: &Kind) -> bool {
    matches!(
        (left, right),
        (Kind::Float | Kind::Float32, Kind::Decimal(..))
            | (Kind::Decimal(..), Kind::Float | Kind::Float32)
    )
}

pub(crate) fn validate_in_subquery_pair(
    left_expr: &Expr,
    left: &Kind,
    right: &Kind,
    null_subquery: bool,
    row_valued: bool,
) -> Result<()> {
    let text = |kind: &Kind| matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_));
    let scalar = |kind: &Kind| {
        kind.is_number()
            || text(kind)
            || matches!(
                kind,
                Kind::Bool | Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_) | Kind::Time(_)
            )
    };
    let signed = |kind: &Kind| {
        matches!(
            kind,
            Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32
        )
    };
    let epoch_numeric = |kind: &Kind| kind.is_integer() || matches!(kind, Kind::Decimal(..));
    let exact = (left.is_integer() && right.is_integer())
        || (left == &Kind::Bool && right == &Kind::Bool)
        || (text(left) && text(right))
        || matches!(
            (left, right),
            (Kind::Float | Kind::Float32, Kind::Float | Kind::Float32)
        )
        || matches!((left, right), (Kind::Decimal(..), Kind::Decimal(..)))
        || matches!(
            (left, right),
            (Kind::Date, Kind::Date)
                | (Kind::DateTime(_), Kind::DateTime(_))
                | (Kind::Timestamp(_), Kind::Timestamp(_))
                | (Kind::Time(_), Kind::Time(_))
        );
    let direct_numeric = row_valued
        && (matches!(
            (left, right),
            (Kind::Float | Kind::Float32, right) if signed(right)
        ) || matches!(
            (left, right),
            (left, Kind::Float | Kind::Float32) if signed(left)
        ) || matches!(
            (left, right),
            (Kind::Decimal(..), right) if right.is_integer()
        ) || matches!(
            (left, right),
            (left, Kind::Decimal(..)) if left.is_integer()
        ));
    let epoch_comparison = (matches!(left, Kind::DateTime(_) | Kind::Timestamp(_))
        && epoch_numeric(right))
        || (matches!(right, Kind::DateTime(_) | Kind::Timestamp(_)) && epoch_numeric(left));
    if !scalar(left)
        || !scalar(right)
        || (!null_literal(left_expr)
            && !null_subquery
            && !exact
            && !floating_decimal_pair(left, right)
            && !direct_numeric
            && !epoch_comparison)
    {
        return Err(Error::unsupported(
            "IN subquery comparison between these types is not implemented",
        ));
    }
    Ok(())
}

pub(crate) fn validate_quantified_pair(
    left_expr: &Expr,
    left: &Kind,
    right: &Kind,
    null_subquery: bool,
) -> Result<()> {
    reject_json(left)?;
    reject_json(right)?;
    if !floating_decimal_pair(left, right) {
        comparison_operand(right, left_expr, left)?;
    }
    if !null_literal(left_expr) && !null_subquery && !comparable(left, right) {
        return Err(Error::unsupported(
            "ANY subquery comparison between these types is not implemented",
        ));
    }
    Ok(())
}

pub(crate) fn validate_expr(expr: &Expr, schema: Option<&Schema>) -> Result<Kind> {
    validate_expr_with(expr, schema, None)
}

pub(crate) fn missing_table_qualifier(table: &str) -> Error {
    Error::new(
        20301,
        "HY000",
        format!("invalid input: missing FROM-clause entry for table '{table}'"),
    )
}

pub(crate) fn validate_expr_in(
    expr: &Expr,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<Kind> {
    crate::variables::validate_user_reads(expr, context.user_variables)?;
    validate_expr_with(expr, schema, Some(context))
}

// Direct decimal literals are converted exactly by string expansion. A decimal
// literal mixed with an actual float is promoted to DOUBLE by MO, but a pure
// decimal intermediate must not silently use our general floating evaluator.
fn validate_expansion_argument(
    expr: &Expr,
    schema: Option<&Schema>,
    validation: Option<EvalContext<'_>>,
) -> Result<()> {
    let arithmetic = match expr {
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
                    | BinaryOperator::MyIntegerDivide
                    | BinaryOperator::Modulo
            ) =>
        {
            Some((left.as_ref(), op.clone(), right.as_ref()))
        }
        Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("mod") => {
            let values = args(f)?;
            (values.len() == 2).then_some((values[0], BinaryOperator::Modulo, values[1]))
        }
        _ => None,
    };
    if let Some((left, op, right)) = arithmetic {
        let l = validate_expr_with(left, schema, validation)?;
        let r = validate_expr_with(right, schema, validation)?;
        let l = crate::string_functions::numeric_kind(left, &l)?;
        let r = crate::string_functions::numeric_kind(right, &r)?;
        if crate::decimal::arithmetic_kind(&op, left, &l, right, &r)?.is_some() {
            return Ok(());
        }
    }
    if crate::decimal::literal(expr).is_some() || !crate::arithmetic::implicit_decimal(expr) {
        return Ok(());
    }
    match expr {
        Expr::Nested(inner)
        | Expr::UnaryOp { expr: inner, .. }
        | Expr::Cast { expr: inner, .. } => {
            return validate_expansion_argument(inner, schema, validation);
        }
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
        } => {
            let l = validate_expr_with(left, schema, validation)?;
            let r = validate_expr_with(right, schema, validation)?;
            validate_expansion_argument(left, schema, validation)?;
            validate_expansion_argument(right, schema, validation)?;
            let actual_float = |expr: &Expr, kind: &Kind| {
                matches!(kind, Kind::Float | Kind::Float32)
                    && crate::decimal::literal(expr).is_none_or(|value| value.contains(['e', 'E']))
            };
            if actual_float(left, &l) || actual_float(right, &r) {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(Error::unsupported(
        "string expansion of compound decimal expressions is not implemented",
    ))
}

pub(crate) fn validate_string_conversion(
    expr: &Expr,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<Kind> {
    let kind = validate_expr_in(expr, schema, context)?;
    if matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..)) {
        validate_expansion_argument(expr, schema, Some(context))?;
    }
    Ok(kind)
}

pub(crate) fn outer_reference<'a>(
    expr: &Expr,
    outer: Option<&'a crate::context::OuterScope<'a>>,
) -> Result<Option<crate::context::ResolvedOuter<'a>>> {
    match expr {
        Expr::Identifier(name) if !is_unquoted_variable(name) => {
            crate::context::resolve_outer(outer, None, &name.value)
        }
        Expr::CompoundIdentifier(parts) if !parts.first().is_some_and(is_unquoted_variable) => {
            if !(2..=3).contains(&parts.len()) {
                return Err(Error::unsupported("qualified column is not implemented"));
            }
            crate::context::resolve_outer(
                outer,
                Some(&parts[parts.len() - 2].value),
                &parts[parts.len() - 1].value,
            )
        }
        Expr::Nested(inner) => outer_reference(inner, outer),
        _ => Ok(None),
    }
}

fn validate_expr_with(
    expr: &Expr,
    schema: Option<&Schema>,
    validation: Option<EvalContext<'_>>,
) -> Result<Kind> {
    if let Some(context) = validation
        && let Some(cache) = context.evaluation_cache
        && let Some(kind) = cache.kind(expr, schema, context)
    {
        return Ok(kind);
    }
    let result = validate_expr_uncached(expr, schema, validation);
    if let (Some(context), Ok(kind)) = (validation, &result)
        && let Some(cache) = context.evaluation_cache
    {
        cache.insert_kind(expr, schema, context, kind.clone());
    }
    result
}

fn validate_expr_uncached(
    expr: &Expr,
    schema: Option<&Schema>,
    validation: Option<EvalContext<'_>>,
) -> Result<Kind> {
    if let Some(name) = crate::variables::user_name(expr) {
        name?;
        // Fixed MO baseBindVar exposes TEXT independently of the stored value.
        return Ok(Kind::Text);
    }
    let validate_expr =
        |expr: &Expr, schema: Option<&Schema>| validate_expr_with(expr, schema, validation);
    let validate_predicate = |expr: &Expr, schema: Option<&Schema>| {
        reject_json(&validate_expr_with(expr, schema, validation)?)
    };
    if let Some(value) = crate::variables::block_encryption_mode(expr) {
        value?;
        return Ok(Kind::Text);
    }
    if let Some(value) = crate::variables::read(expr, validation) {
        return Ok(match value? {
            Cell::Int(_) => Kind::Int,
            _ => Kind::Text,
        });
    }
    match expr {
        Expr::Identifier(name) => {
            let missing = || {
                Error::new(
                    20301,
                    "HY000",
                    format!("invalid input: column {} does not exist", name.value),
                )
            };
            if let Some(index) = schema.and_then(|schema| field_index(schema, &name.value).ok()) {
                return Ok(schema.unwrap().fields[index].kind.clone());
            }
            if let Some(resolved) =
                outer_reference(expr, validation.and_then(|context| context.outer))?
            {
                return resolved.kind();
            }
            Err(missing())
        }
        Expr::CompoundIdentifier(parts) => {
            if !(2..=3).contains(&parts.len()) {
                return Err(Error::unsupported("qualified column is not implemented"));
            }
            let table = &parts[parts.len() - 2].value;
            let column = &parts[parts.len() - 1].value;
            if let Some(resolved) = resolve_scope(
                schema,
                validation.and_then(|context| context.scope_columns),
                table,
                column,
            )? {
                return Ok(resolved.kind());
            }
            if let Some(resolved) =
                outer_reference(expr, validation.and_then(|context| context.outer))?
            {
                return resolved.kind();
            }
            let message =
                if outer_qualifier_exists(validation.and_then(|context| context.outer), table) {
                    format!("invalid input: column '{column}' does not exist")
                } else {
                    return Err(missing_table_qualifier(table));
                };
            Err(Error::new(20301, "HY000", message))
        }
        Expr::Value(Value::Number(value, _)) => {
            if value.contains(['.', 'e', 'E']) {
                Ok(Kind::Float)
            } else if value.parse::<i64>().is_err() && value.parse::<u64>().is_ok() {
                Ok(Kind::Uint64)
            } else {
                Ok(Kind::Int)
            }
        }
        Expr::Value(Value::Null | Value::SingleQuotedString(_) | Value::DoubleQuotedString(_)) => {
            Ok(Kind::Text)
        }
        Expr::Value(Value::Boolean(_)) => Ok(Kind::Int),
        Expr::Value(Value::HexStringLiteral(value)) => {
            crate::string_functions::binary_literal(value)?;
            Ok(Kind::Binary)
        }
        Expr::Value(Value::SingleQuotedByteStringLiteral(value)) => {
            crate::string_functions::bit_literal(value)?;
            Ok(Kind::Binary)
        }
        Expr::IntroducedString { introducer, value } => {
            crate::string_functions::introduced_binary(introducer, value)?;
            Ok(Kind::Binary)
        }
        Expr::TypedString { data_type, .. } => {
            if *data_type == sqlparser::ast::DataType::Binary(None) {
                return Ok(Kind::Binary);
            }
            let name = crate::temporal_conversion::typed_name(data_type).ok_or_else(|| {
                Error::unsupported("typed literal is not implemented for this type")
            })?;
            crate::temporal_conversion::validate_unary(name, &Kind::Text)
        }
        Expr::Nested(inner) => validate_expr(inner, schema),
        Expr::Collate { expr, collation } => {
            crate::schema::validate_collation(collation)?;
            let kind = validate_expr(expr, schema)?;
            if !kind.is_text() {
                return Err(Error::unsupported("COLLATE requires a text expression"));
            }
            Ok(kind)
        }
        Expr::Extract { field, expr, .. } => {
            crate::temporal_extract::validate(field, &validate_expr(expr, schema)?)
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => crate::conditional::validate_case(
            operand.as_deref(),
            conditions,
            results,
            else_result.as_deref(),
            |child| validate_expr(child, schema),
            validate_comparison_operands,
        ),
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => {
            let input = validate_expr(expr, schema)?;
            if input == Kind::Json {
                return Err(Error::unsupported("CAST from JSON is not implemented"));
            }
            if let Some(target) = crate::string_cast::target(data_type, true)? {
                if matches!(input, Kind::Float | Kind::Float32 | Kind::Decimal(..)) {
                    validate_expansion_argument(expr, schema, validation)?;
                }
                crate::string_cast::validate(&input, target)
            } else if let Some(target) = crate::decimal::target(data_type)? {
                // Preserve direct numeric spelling; arbitrary decimal
                // intermediates still go through the existing rejection.
                crate::decimal::validate_cast(
                    &input,
                    crate::decimal::literal(expr).is_some_and(|s| !s.contains(['e', 'E'])),
                    target,
                )
            } else if let Some(target) = crate::numeric_cast::target(data_type) {
                if let Some(value) = crate::string_functions::binary_number(expr) {
                    crate::numeric_cast::cast(value?, &target)?;
                    return Ok(target);
                }
                crate::numeric_cast::validate(&input, target)
            } else if *data_type == DataType::Date {
                if input.is_integer() && !null_literal(expr) {
                    return Err(Error::new(
                        20203,
                        "HY000",
                        format!(
                            "invalid argument operator cast, bad value [{} DATE]",
                            crate::vector_ops::type_name(&input, expr)
                        ),
                    ));
                }
                Ok(Kind::Date)
            } else if matches!(data_type, DataType::Bool | DataType::Boolean) {
                if !null_literal(expr)
                    && !input.is_integer()
                    && !matches!(
                        input,
                        Kind::Bool | Kind::Text | Kind::Char(_) | Kind::Varchar(_)
                    )
                {
                    return Err(Error::unsupported(
                        "CAST to BOOL from this type is not implemented",
                    ));
                }
                Ok(Kind::Bool)
            } else if let DataType::Timestamp(scale, TimezoneInfo::None) = data_type {
                if !null_literal(expr)
                    && !matches!(
                        input,
                        Kind::Text
                            | Kind::Char(_)
                            | Kind::Varchar(_)
                            | Kind::Date
                            | Kind::DateTime(_)
                            | Kind::Timestamp(_)
                    )
                {
                    return Err(Error::unsupported(
                        "CAST to TIMESTAMP from this type is not implemented",
                    ));
                }
                Ok(Kind::Timestamp(crate::datetime::precision(*scale)?))
            } else if let DataType::Datetime(scale) = data_type {
                if input.is_integer() && !null_literal(expr) {
                    return Err(Error::new(
                        20203,
                        "HY000",
                        format!(
                            "invalid argument operator cast, bad value [{} DATETIME]",
                            crate::vector_ops::type_name(&input, expr)
                        ),
                    ));
                }
                Ok(Kind::DateTime(crate::datetime::precision(*scale)?))
            } else if let DataType::Time(scale, TimezoneInfo::None) = data_type {
                if !null_literal(expr)
                    && !(input.is_number()
                        || matches!(
                            input,
                            Kind::Text
                                | Kind::Char(_)
                                | Kind::Varchar(_)
                                | Kind::Date
                                | Kind::DateTime(_)
                                | Kind::Time(_)
                        ))
                {
                    return Err(Error::unsupported(
                        "CAST to TIME from this type is not implemented",
                    ));
                }
                Ok(Kind::Time(crate::time::precision(*scale)?))
            } else {
                vector_kind(data_type)
            }
        }
        Expr::IsNull(e) | Expr::IsNotNull(e) => {
            validate_expr(e, schema)?;
            Ok(Kind::Int)
        }
        Expr::IsUnknown(e) | Expr::IsNotUnknown(e) => {
            validate_expr(e, schema)?;
            Ok(Kind::Bool)
        }
        Expr::IsTrue(e) | Expr::IsFalse(e) | Expr::IsNotTrue(e) | Expr::IsNotFalse(e) => {
            let kind = validate_expr(e, schema)?;
            if !kind.is_integer()
                && !matches!(
                    kind,
                    Kind::Bool
                        | Kind::Text
                        | Kind::Char(_)
                        | Kind::Varchar(_)
                        | Kind::Float
                        | Kind::Float32
                )
            {
                return Err(Error::unsupported(
                    "IS boolean conversion for this type is not implemented",
                ));
            }
            Ok(Kind::Bool)
        }
        Expr::RLike {
            expr: value,
            pattern,
            ..
        } => {
            let values = [value.as_ref(), pattern.as_ref()];
            let kinds = [
                validate_expr(value, schema)?,
                validate_expr(pattern, schema)?,
            ];
            for (arg, kind) in values.iter().zip(&kinds) {
                if matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..)) {
                    validate_expansion_argument(arg, schema, validation)?;
                }
            }
            crate::string_functions::validate("reg_match", &values, &kinds)
        }
        Expr::Like {
            expr: value_expr,
            pattern,
            any,
            escape_char,
            ..
        }
        | Expr::ILike {
            expr: value_expr,
            pattern,
            any,
            escape_char,
            ..
        } => {
            if *any {
                return Err(Error::unsupported("LIKE modifier is not implemented"));
            }
            crate::like::escape(escape_char.as_deref())?;
            for value in [value_expr, pattern] {
                let kind = validate_expr(value, schema)?;
                let date_like = matches!(expr, Expr::Like { .. }) && matches!(kind, Kind::Date);
                if crate::arithmetic::boolean_literal(value)
                    || (!kind.is_text() && !kind.is_binary() && !kind.is_number() && !date_like)
                {
                    return Err(Error::unsupported("LIKE requires string operands"));
                }
                if kind.is_number() {
                    validate_expansion_argument(value, schema, validation)?;
                }
            }
            Ok(Kind::Bool)
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            let kind = validate_expr(expr, schema)?;
            reject_json(&kind)?;
            for bound in [low, high] {
                let bound_kind = validate_expr(bound, schema)?;
                reject_json(&bound_kind)?;
                comparison_operand(&kind, bound, &bound_kind)?;
                comparison_operand(&bound_kind, expr, &kind)?;
                if !null_literal(expr) && !null_literal(bound) && !comparable(&kind, &bound_kind) {
                    return Err(Error::unsupported(
                        "BETWEEN comparison between these types is not implemented",
                    ));
                }
            }
            Ok(Kind::Bool)
        }
        Expr::Subquery(query) => {
            let context = validation
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            let output = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?
                .schema(query, context, schema)?;
            let [field] = output.schema.fields.as_slice() else {
                return Err(scalar_subquery_column_count());
            };
            Ok(field.kind.clone())
        }
        Expr::Exists { subquery, .. } => {
            let context = validation
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?
                .schema(subquery, context, schema)?;
            Ok(Kind::Bool)
        }
        Expr::AnyOp {
            left: left_expr,
            compare_op,
            right,
            ..
        }
        | Expr::AllOp {
            left: left_expr,
            compare_op,
            right,
        } => {
            if !matches!(
                compare_op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Gt
                    | BinaryOperator::Lt
                    | BinaryOperator::GtEq
                    | BinaryOperator::LtEq
            ) {
                return Err(Error::unsupported(
                    "ANY comparison operator is not implemented",
                ));
            }
            let left = row_values(unparenthesized(left_expr));
            let kinds = left
                .iter()
                .map(|value| validate_expr_with(value, schema, validation))
                .collect::<Result<Vec<_>>>()?;
            let Expr::Subquery(subquery) = unparenthesized(right) else {
                return Err(Error::unsupported("ANY requires a subquery"));
            };
            let context = validation
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            let output = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?
                .schema(subquery, context, schema)?;
            if left.len() != output.schema.fields.len() {
                return Err(quantified_subquery_column_count(left.len()));
            }
            if contains_subquery(left_expr) {
                return Err(quantified_left_subquery());
            }
            for (((expr, kind), field), &literal_null) in left
                .iter()
                .zip(kinds)
                .zip(&output.schema.fields)
                .zip(&output.literal_nulls)
            {
                validate_quantified_pair(
                    expr,
                    &probe_kind(expr, kind, &field.kind)?,
                    &field.kind,
                    literal_null,
                )?;
            }
            Ok(Kind::Bool)
        }
        Expr::InSubquery { expr, subquery, .. } => {
            let left = row_values(expr);
            let kinds = left
                .iter()
                .map(|value| validate_expr(value, schema))
                .collect::<Result<Vec<_>>>()?;
            let context = validation
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            let right = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?
                .schema(subquery, context, schema)?;
            if left.len() != right.schema.fields.len() {
                return Err(in_subquery_row_width(left.len()));
            }
            if contains_subquery(expr) {
                return Err(quantified_left_subquery());
            }
            for (((left_expr, left_kind), field), &literal_null) in left
                .iter()
                .zip(kinds)
                .zip(&right.schema.fields)
                .zip(&right.literal_nulls)
            {
                validate_in_subquery_pair(
                    left_expr,
                    &probe_kind(left_expr, left_kind, &field.kind)?,
                    &field.kind,
                    literal_null,
                    left.len() > 1,
                )?;
            }
            Ok(Kind::Bool)
        }
        Expr::InList { expr, list, .. } => {
            if list.is_empty() {
                return Err(bad("IN requires a nonempty list"));
            }
            let left = row_values(expr);
            let kinds = left
                .iter()
                .map(|value| validate_expr(value, schema))
                .collect::<Result<Vec<_>>>()?;
            for kind in &kinds {
                reject_json(kind)?;
            }
            for item in list {
                let right = row_values(item);
                if left.len() != right.len() {
                    return Err(bad("IN row values have different lengths"));
                }
                for ((left, kind), right) in left.iter().zip(&kinds).zip(right) {
                    let right_kind = validate_expr(right, schema)?;
                    reject_json(&right_kind)?;
                    comparison_operand(kind, right, &right_kind)?;
                    comparison_operand(&right_kind, left, kind)?;
                    let numeric_bytes = (kind.is_integer()
                        && crate::string_functions::binary_number(right).is_some())
                        || (right_kind.is_integer()
                            && crate::string_functions::binary_number(left).is_some());
                    if !null_literal(left)
                        && !null_literal(right)
                        && !comparable(kind, &right_kind)
                        && !numeric_bytes
                    {
                        return Err(Error::unsupported(
                            "IN comparison between these types is not implemented",
                        ));
                    }
                }
            }
            Ok(Kind::Int)
        }
        Expr::UnaryOp {
            op: op @ (UnaryOperator::Minus | UnaryOperator::Plus),
            expr,
        } => {
            let kind = validate_expr(expr, schema)?;
            reject_json(&kind)?;
            let kind = crate::string_functions::numeric_kind(expr, &kind)?;
            if *op == UnaryOperator::Minus
                && matches!(expr.as_ref(), Expr::Value(Value::Number(value, _)) if !value.contains(['.', 'e', 'E']))
            {
                return Ok(Kind::Int);
            }
            // MO fixedTypeMatch prefers INT64 for CHAR and VARCHAR.
            // Quoted literals are bound as Text by the scalar binder.
            if *op == UnaryOperator::Minus && kind.is_text() {
                if matches!(kind, Kind::Char(_) | Kind::Varchar(_))
                    || matches!(
                        unparenthesized(expr),
                        Expr::Value(
                            Value::SingleQuotedString(_)
                                | Value::DoubleQuotedString(_)
                                | Value::Null
                        )
                    )
                {
                    return Ok(Kind::Int);
                }
                return Err(Error::unsupported("TEXT negation is not implemented"));
            }
            if *op == UnaryOperator::Minus && kind == Kind::Uint64 {
                return Err(Error::unsupported(
                    "unsigned integer negation is not implemented",
                ));
            }
            if kind == Kind::Bool {
                let name = if *op == UnaryOperator::Minus {
                    "unary_minus"
                } else {
                    "unary_plus"
                };
                return Err(Error::new(
                    20203,
                    "HY000",
                    format!("invalid argument operator {name}, bad value [BOOL]"),
                ));
            }
            Ok(kind)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => {
            validate_predicate(expr, schema)?;
            Ok(Kind::Int)
        }
        Expr::BinaryOp { left, op, right } => {
            if let Some(kind) =
                crate::temporal_interval::validate_interval_binary(left, op, right, |value| {
                    validate_expr_with(value, schema, validation)
                })?
            {
                return Ok(kind);
            }
            let l = validate_expr(left, schema)?;
            let r = validate_expr(right, schema)?;
            if *op == BinaryOperator::Minus
                && crate::temporal_interval::temporal_subtraction(&l, &r)
            {
                return Ok(Kind::Int);
            }
            if matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
                if l != Kind::Json || !r.is_text() {
                    return Err(Error::unsupported(
                        "JSON arrow requires a JSON column and a text path",
                    ));
                }
                return Ok(if *op == BinaryOperator::Arrow {
                    Kind::Json
                } else {
                    Kind::Varchar(65535)
                });
            }
            let json_extraction = |expression: &Expr| match unparenthesized(expression) {
                Expr::BinaryOp {
                    op: BinaryOperator::Arrow,
                    ..
                } => true,
                Expr::Function(function) => function
                    .name
                    .to_string()
                    .eq_ignore_ascii_case("json_extract"),
                _ => false,
            };
            let json_text_equality = matches!(op, BinaryOperator::Eq | BinaryOperator::NotEq)
                && ((l == Kind::Json && r.is_text()) || (r == Kind::Json && l.is_text()));
            let json_comparison = json_text_equality
                || (matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Gt
                        | BinaryOperator::Lt
                        | BinaryOperator::GtEq
                        | BinaryOperator::LtEq
                ) && ((l == Kind::Json
                    && json_extraction(left)
                    && (r.is_text() || r.is_number() || r == Kind::Json))
                    || (r == Kind::Json
                        && json_extraction(right)
                        && (l.is_text() || l.is_number() || l == Kind::Json))));
            if !json_comparison {
                reject_json(&l)?;
                reject_json(&r)?;
            }
            match op {
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide => {
                    if *op == BinaryOperator::Plus
                        && (l.is_text() || crate::string_functions::binary_number(left).is_some())
                        && (r.is_text() || crate::string_functions::binary_number(right).is_some())
                    {
                        return Ok(Kind::Varchar(65535));
                    }
                    let l = crate::string_functions::numeric_kind(left, &l)?;
                    let r = crate::string_functions::numeric_kind(right, &r)?;
                    if let Some(kind) = crate::decimal::arithmetic_kind(op, left, &l, right, &r)? {
                        return Ok(kind);
                    }
                    if matches!(
                        op,
                        BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
                    ) && ((l.is_text() && r.is_number()) || (r.is_text() && l.is_number()))
                    {
                        // fixedTypeCastRule1 promotes mixed TEXT/numeric
                        // addition, subtraction and multiplication to DOUBLE.
                        return Ok(Kind::Float);
                    }
                    if *op == BinaryOperator::Divide
                        && (l.is_text() || r.is_text())
                        && !crate::vector_ops::is_vector(&l)
                        && !crate::vector_ops::is_vector(&r)
                    {
                        return crate::arithmetic::validate(op, left, &l, right, &r);
                    }
                    if l == Kind::Uint64 || r == Kind::Uint64 {
                        return crate::arithmetic::uint64_kind(op, left, &l, right, &r);
                    }
                    if matches!(l, Kind::Date) || matches!(r, Kind::Date) {
                        return Err(Error::unsupported("DATE arithmetic is not implemented"));
                    }
                    if matches!(l, Kind::DateTime(_)) || matches!(r, Kind::DateTime(_)) {
                        return Err(Error::unsupported("DATETIME arithmetic is not implemented"));
                    }
                    if matches!(l, Kind::Timestamp(_)) || matches!(r, Kind::Timestamp(_)) {
                        return Err(Error::unsupported(
                            "TIMESTAMP arithmetic is not implemented",
                        ));
                    }
                    if matches!(l, Kind::Time(_)) || matches!(r, Kind::Time(_)) {
                        return Err(Error::unsupported("TIME arithmetic is not implemented"));
                    }
                    if matches!(l, Kind::Decimal(..)) || matches!(r, Kind::Decimal(..)) {
                        return Err(Error::unsupported("DECIMAL arithmetic is not implemented"));
                    }
                    if let Some(kind) = crate::vector_ops::arithmetic_kind(op, &l, &r, left, right)?
                    {
                        return Ok(kind);
                    }
                    if *op == BinaryOperator::Divide {
                        return crate::arithmetic::validate(op, left, &l, right, &r);
                    }
                    Ok(crate::arithmetic::ordinary_numeric_kind(&l, &r))
                }
                BinaryOperator::MyIntegerDivide | BinaryOperator::Modulo => {
                    let l = crate::string_functions::numeric_kind(left, &l)?;
                    let r = crate::string_functions::numeric_kind(right, &r)?;
                    if let Some(kind) = crate::decimal::arithmetic_kind(op, left, &l, right, &r)? {
                        return Ok(kind);
                    }
                    crate::arithmetic::validate(op, left, &l, right, &r)
                }
                BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::Lt
                | BinaryOperator::GtEq
                | BinaryOperator::LtEq => {
                    validate_comparison_operands(left, &l, right, &r)?;
                    Ok(Kind::Int)
                }
                BinaryOperator::And | BinaryOperator::Or => Ok(Kind::Int),
                BinaryOperator::BitwiseAnd
                | BinaryOperator::BitwiseOr
                | BinaryOperator::BitwiseXor => {
                    if let Some(kind) = crate::arithmetic::binary_bitwise_kind(left, &l, right, &r)
                    {
                        return Ok(kind);
                    }
                    for (value, kind) in [(left.as_ref(), &l), (right.as_ref(), &r)] {
                        if let Some(number) = crate::string_functions::binary_number(value) {
                            crate::numeric_cast::cast(number?, &Kind::Int)?;
                            continue;
                        }
                        validate_expansion_argument(value, schema, validation)?;
                        crate::numeric_cast::validate(kind, Kind::Int)?;
                    }
                    Ok(Kind::Int)
                }
                _ => Err(Error::unsupported("expression operator is not implemented")),
            }
        }
        Expr::Trim {
            expr,
            trim_what,
            trim_characters,
            ..
        } => {
            let values = crate::string_functions::trim_args(
                expr,
                trim_what.as_deref(),
                trim_characters.as_deref(),
            )?;
            let kinds = values
                .iter()
                .map(|value| {
                    let kind = validate_expr(value, schema)?;
                    if matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..)) {
                        validate_expansion_argument(value, schema, validation)?;
                    }
                    Ok(kind)
                })
                .collect::<Result<Vec<_>>>()?;
            crate::string_functions::validate("trim", &values, &kinds)
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            let values = crate::string_functions::substring_args(
                expr,
                substring_from.as_deref(),
                substring_for.as_deref(),
            )?;
            let kinds = values
                .iter()
                .map(|value| {
                    let kind = validate_expr(value, schema)?;
                    if matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..)) {
                        validate_expansion_argument(value, schema, validation)?;
                    }
                    reject_json(&kind)?;
                    Ok(kind)
                })
                .collect::<Result<Vec<_>>>()?;
            crate::string_functions::validate("substring", &values, &kinds)
        }
        round @ (Expr::Ceil { expr, field } | Expr::Floor { expr, field }) => {
            crate::scalar_math::rounding_ast(field)?;
            // FLOOR's text overload casts to INT64; CEIL has a direct string overload.
            let name = if matches!(round, Expr::Ceil { .. }) {
                "ceil"
            } else {
                "floor"
            };
            crate::scalar_math::validate(name, &[expr], &[validate_expr(expr, schema)?])
        }
        Expr::MatchAgainst {
            columns,
            match_value,
            opt_search_modifier,
        } => crate::fulltext::validate(columns, match_value, opt_search_modifier, schema),
        Expr::Function(f) => {
            let values = args(f)?;
            let function_name = f.name.to_string().to_ascii_lowercase();
            if crate::json::Modifier::for_function(&function_name).is_some() {
                let kinds = values
                    .iter()
                    .map(|expr| validate_expr_with(expr, schema, validation))
                    .collect::<Result<Vec<_>>>()?;
                return crate::json::Modifier::result_kind(&kinds)
                    .ok_or_else(|| function_argument_error(&function_name, &values, &kinds));
            }
            if crate::json::is_function(&function_name) {
                return crate::json::validate_function(&function_name, &values, |value| {
                    validate_expr(value, schema)
                });
            }
            if f.name.to_string().eq_ignore_ascii_case("isnull") && values.len() == 1 {
                validate_expr(values[0], schema)?;
                return Ok(Kind::Bool);
            }
            if crate::temporal_interval::supports(&function_name) {
                return crate::temporal_interval::validate_function(
                    &function_name,
                    &values,
                    |value| validate_expr_with(value, schema, validation),
                );
            }
            if function_name == "sleep" {
                let kinds = values
                    .iter()
                    .map(|value| validate_expr_with(value, schema, validation))
                    .collect::<Result<Vec<_>>>()?;
                if kinds.len() != 1
                    || !(kinds[0].is_number() || kinds[0].is_text() || kinds[0] == Kind::Bool)
                {
                    return Err(function_argument_error("sleep", &values, &kinds));
                }
                return Ok(Kind::Uint8);
            }
            let conditional_json = matches!(
                function_name.as_str(),
                "if" | "iff" | "ifnull" | "nullif" | "coalesce"
            );
            let kinds = values
                .iter()
                .map(|value| {
                    let kind = validate_expr(value, schema)?;
                    if function_name != "crc32" && !conditional_json {
                        reject_json(&kind)?;
                    }
                    Ok(kind)
                })
                .collect::<Result<Vec<_>>>()?;
            match f.name.to_string().to_ascii_lowercase().as_str() {
                "in_range" => {
                    if values.len() != 4 {
                        return Err(Error::new(
                            20203,
                            "HY000",
                            format!(
                                "invalid argument in_range function have invalid input args length, bad value {}",
                                values.len()
                            ),
                        ));
                    }
                    let target = in_range_target(&values, &kinds)?;
                    for (index, ordinal) in [(3, "4th"), (1, "2nd"), (2, "3rd")] {
                        if !crate::scalar_math::constant(values[index])
                            || null_literal(values[index])
                        {
                            let requirement = if index == 3 {
                                "unsigned tinyint literal"
                            } else {
                                "constant"
                            };
                            return Err(Error::new(
                                20301,
                                "HY000",
                                format!(
                                    "invalid input: {ordinal} argument of in_range must be {requirement}"
                                ),
                            ));
                        }
                    }
                    if let Some(context) = validation {
                        (context.validate_in_range_constants)(
                            expr, &values, &target, schema, context,
                        )?;
                    }
                    Ok(Kind::Bool)
                }
                "cast_range_value_unit" if values.len() == 2 => {
                    if (!kinds[0].is_integer() && !matches!(values[0], Expr::Value(Value::Null)))
                        || (!kinds[1].is_text() && !matches!(values[1], Expr::Value(Value::Null)))
                    {
                        return Err(Error::unsupported(
                            "CAST_RANGE_VALUE_UNIT requires an integer and a string",
                        ));
                    }
                    Ok(Kind::Int)
                }
                name if crate::scalar_math::supports(name) => {
                    crate::scalar_math::validate(name, &values, &kinds)
                }
                name if crate::temporal_conversion::supports(name) => {
                    if name == "from_unixtime" {
                        for (value, kind) in values.iter().zip(&kinds) {
                            if matches!(kind, Kind::Float | Kind::Float32) {
                                validate_expansion_argument(value, schema, validation)?;
                            }
                        }
                    }
                    crate::temporal_conversion::validate(name, &values, &kinds)
                }
                name if crate::temporal_components::is_component(name) => {
                    crate::temporal_components::validate(name, &values, &kinds)
                }
                "mod" if values.len() == 2 => {
                    let l = crate::string_functions::numeric_kind(values[0], &kinds[0])?;
                    let r = crate::string_functions::numeric_kind(values[1], &kinds[1])?;
                    if let Some(kind) = crate::decimal::arithmetic_kind(
                        &BinaryOperator::Modulo,
                        values[0],
                        &l,
                        values[1],
                        &r,
                    )? {
                        return Ok(kind);
                    }
                    crate::arithmetic::validate(
                        &BinaryOperator::Modulo,
                        values[0],
                        &l,
                        values[1],
                        &r,
                    )
                }
                name if crate::conditional::supports(name) => {
                    crate::conditional::validate_function(
                        name,
                        &values,
                        &kinds,
                        validate_comparison_operands,
                    )
                }
                name if crate::string_codecs::supports(name) => {
                    if !crate::string_codecs::is_serial(name) {
                        for (value, kind) in values.iter().zip(&kinds) {
                            if matches!(kind, Kind::Float | Kind::Float32) {
                                validate_expansion_argument(value, schema, validation)?;
                            }
                        }
                    }
                    crate::string_codecs::validate(name, &values, &kinds)
                }
                name if crate::string_functions::is_string_function(name) => {
                    for (value, kind) in values.iter().zip(&kinds) {
                        if matches!(kind, Kind::Float | Kind::Float32) {
                            validate_expansion_argument(value, schema, validation)?;
                        }
                    }
                    crate::string_functions::validate(name, &values, &kinds)
                }
                "subvector" if (2..=3).contains(&values.len()) => {
                    let kind = validate_expr(values[0], schema)?;
                    for value in &values[1..] {
                        if crate::vector_ops::is_vector(&validate_expr(value, schema)?) {
                            return Err(Error::unsupported("vector slice index must be numeric"));
                        }
                    }
                    match kind {
                        Kind::Vector64(_) => Ok(Kind::Vector64(65535)),
                        Kind::Vector(_) | Kind::Text | Kind::Char(_) | Kind::Varchar(_) => {
                            Ok(Kind::Vector(65535))
                        }
                        _ => Err(Error::unsupported("subvector requires a vector")),
                    }
                }
                name @ ("abs" | "sqrt") if values.len() == 1 => {
                    let kind = validate_expr(values[0], schema)?;
                    match (name, kind) {
                        ("abs", kind @ (Kind::Vector(_) | Kind::Vector64(_))) => Ok(kind),
                        ("abs", kind) => crate::arithmetic::abs_kind(
                            values[0],
                            &crate::string_functions::numeric_kind(values[0], &kind)?,
                        ),
                        ("sqrt", Kind::Vector(_) | Kind::Vector64(_)) => Ok(Kind::Vector64(65535)),
                        ("sqrt", kind) => crate::scalar_math::validate("sqrt", &values, &[kind]),
                        _ => Err(Error::unsupported("scalar abs is not implemented")),
                    }
                }
                "l2_distance" | "l2_distance_sq" if values.len() == 2 => {
                    for e in values {
                        validate_expr(e, schema)?;
                    }
                    Ok(Kind::Float)
                }
                name @ ("inner_product" | "cosine_similarity" | "cosine_distance")
                    if values.len() == 2 =>
                {
                    metric_args(name, &values, schema, validation)?;
                    Ok(Kind::Float)
                }
                name @ ("summation" | "l1_norm" | "l2_norm") if values.len() == 1 => {
                    metric_args(name, &values, schema, validation)?;
                    Ok(Kind::Float)
                }
                "normalize_l2" if values.len() == 1 => {
                    metric_args("normalize_l2", &values, schema, validation)?;
                    Ok(match validate_expr(values[0], schema)? {
                        kind @ (Kind::Vector(_) | Kind::Vector64(_)) => kind,
                        _ => Kind::Vector(65535),
                    })
                }
                "vector_dims" if values.len() == 1 => {
                    validate_expr(values[0], schema)?;
                    Ok(Kind::Int)
                }
                "version" | "database" if values.is_empty() => Ok(Kind::Text),
                "mo_logtail_applied_time" if values.is_empty() => Ok(Kind::Varchar(21)),
                "mo_logtail_applied_time" => Err(bad("invalid function arguments")),
                "current_account_id" if values.is_empty() => Ok(Kind::Uint32),
                "current_account_id" => Err(bad("invalid function arguments")),
                "current_role" | "current_role_name" if values.is_empty() => {
                    Ok(Kind::Varchar(65535))
                }
                "current_role" | "current_role_name" => Err(bad("invalid function arguments")),
                name @ ("mo_table_rows" | "mo_table_size") if values.len() == 2 => {
                    for (value, kind) in values.iter().zip(&kinds) {
                        if !kind.is_text() && !matches!(value, Expr::Value(Value::Null)) {
                            return Err(bad(format!("{name} arguments must be strings")));
                        }
                    }
                    Ok(Kind::Int)
                }
                "mo_table_rows" | "mo_table_size" => Err(bad("invalid function arguments")),
                "last_insert_id" if values.is_empty() => Ok(Kind::Uint64),
                "last_query_id" | "last_uuid" if values.len() <= 1 => {
                    if let Some(value) = values.first() {
                        let kind = validate_expr(value, schema)?;
                        if !kind.is_integer() && !matches!(value, Expr::Value(Value::Null)) {
                            return Err(bad("last_query_id offset must be an integer"));
                        }
                    }
                    Ok(Kind::Varchar(36))
                }
                "last_query_id" | "last_uuid" => Err(bad("invalid function arguments")),
                _ => Err(Error::unsupported("function is not implemented")),
            }
        }
        _ => Err(Error::unsupported("expression is not implemented")),
    }
}

pub(crate) fn has_subquery(node: &impl Visit) -> bool {
    use std::ops::ControlFlow;
    struct Find;
    impl Visitor for Find {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
            if matches!(
                expr,
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
            ) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    node.visit(&mut Find).is_break()
}
