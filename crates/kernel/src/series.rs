//! Generated table sources: series, seeded random rows and JSON UNNEST.
use crate::context::{EvalContext, SavedRows};
use crate::random_go::Rand;
use crate::types::*;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use sqlparser::ast::*;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_INTEGER_EVALS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
}

/// Properties of each independently bound series projection after expansion.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Projection {
    Identity,
    Integer,
    ConstantText(usize),
    // Bytes surrounding one unmodified integer, including nested CONCAT.
    AffixedInteger(usize),
    Null,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Series,
    RandomInt,
    RandomFloat,
    Unnest,
    ResultScan,
    MetaScan,
}

pub(crate) type Source<'a> = TableSource<&'a Expr>;
pub(crate) type BoundSource = TableSource<Expr>;

pub(crate) struct TableSource<A> {
    pub alias: String,
    pub(crate) args: Vec<A>,
    kind: SourceKind,
    column: String,
}

fn function_name(factor: &TableFactor) -> Option<&str> {
    let TableFactor::Table {
        name,
        args: Some(_),
        ..
    } = factor
    else {
        return None;
    };
    if name.0.len() != 1 {
        return None;
    }
    let name = name.0[0].value.as_str();
    [
        "generate_series",
        "generate_random_int64",
        "generate_random_float64",
        "unnest",
        "result_scan",
        "meta_scan",
    ]
    .into_iter()
    .find(|candidate| name.eq_ignore_ascii_case(candidate))
}

pub(crate) fn source(table: &TableWithJoins) -> Result<Option<Source<'_>>> {
    parse_source(&table.relation, !table.joins.is_empty())
}

pub(crate) fn bind_source(factor: &TableFactor) -> Result<Option<BoundSource>> {
    Ok(parse_source(factor, false)?.map(|source| BoundSource {
        alias: source.alias,
        kind: source.kind,
        column: source.column,
        args: source.args.into_iter().cloned().collect(),
    }))
}

impl BoundSource {
    pub(crate) fn borrowed(&self) -> Source<'_> {
        Source {
            alias: self.alias.clone(),
            column: self.column.clone(),
            kind: self.kind,
            args: self.args.iter().collect(),
        }
    }

    pub(crate) fn is_integer_series(&self, schema: &Schema) -> bool {
        self.kind == SourceKind::Series
            && matches!(schema.fields.as_slice(),[field] if field.kind==Kind::Int)
    }
}

fn parse_source(factor: &TableFactor, has_joins: bool) -> Result<Option<Source<'_>>> {
    let TableFactor::Table {
        name,
        alias,
        args: Some(args),
        with_hints,
        version,
        with_ordinality,
        partitions,
        json_path,
    } = factor
    else {
        return Ok(None);
    };
    if has_joins || name.0.len() != 1 {
        return Err(Error::unsupported("table function is not implemented"));
    }
    let function = name.0[0].value.as_str();
    let kind = if function.eq_ignore_ascii_case("generate_series") {
        SourceKind::Series
    } else if function.eq_ignore_ascii_case("generate_random_int64") {
        SourceKind::RandomInt
    } else if function.eq_ignore_ascii_case("generate_random_float64") {
        SourceKind::RandomFloat
    } else if function.eq_ignore_ascii_case("unnest") {
        SourceKind::Unnest
    } else if function.eq_ignore_ascii_case("result_scan") {
        SourceKind::ResultScan
    } else if function.eq_ignore_ascii_case("meta_scan") {
        SourceKind::MetaScan
    } else {
        return Err(Error::unsupported("table function is not implemented"));
    };
    if args.settings.is_some()
        || !with_hints.is_empty()
        || version.is_some()
        || *with_ordinality
        || !partitions.is_empty()
        || json_path.is_some()
        || alias.as_ref().is_some_and(|a| !a.columns.is_empty())
    {
        return Err(Error::unsupported("table function is not implemented"));
    }
    let valid_count = match kind {
        SourceKind::Series => (1..=3).contains(&args.args.len()),
        SourceKind::RandomInt | SourceKind::RandomFloat => args.args.len() <= 4,
        SourceKind::Unnest => (1..=3).contains(&args.args.len()),
        SourceKind::ResultScan | SourceKind::MetaScan => args.args.len() == 1,
    };
    if !valid_count {
        return Err(Error::unsupported(match kind {
            SourceKind::Series => "generate_series requires one to three arguments",
            SourceKind::RandomInt | SourceKind::RandomFloat => {
                "random table function accepts at most four arguments"
            }
            SourceKind::Unnest => "UNNEST requires one to three arguments",
            SourceKind::ResultScan | SourceKind::MetaScan => {
                "saved-result table function requires one argument"
            }
        }));
    }
    if kind == SourceKind::Unnest && alias.is_none() {
        return Err(Error::unsupported(
            "Every table function must have an alias",
        ));
    }
    let args = args
        .args
        .iter()
        .map(|arg| match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Ok(expr),
            _ => Err(Error::unsupported(
                "table function argument is not implemented",
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    let column = if kind == SourceKind::Unnest {
        crate::unnest::column_name(args[0])
    } else {
        String::new()
    };
    Ok(Some(Source {
        alias: alias
            .as_ref()
            .map_or_else(|| name.0[0].value.clone(), |a| a.name.value.clone()),
        args,
        kind,
        column,
    }))
}

fn uses_table(table: &TableWithJoins) -> bool {
    fn factor(factor: &TableFactor) -> bool {
        match factor {
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => uses_table(table_with_joins),
            factor => function_name(factor).is_some(),
        }
    }
    factor(&table.relation) || table.joins.iter().any(|join| factor(&join.relation))
}

pub(crate) fn uses(query: &Query) -> bool {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    select.from.iter().any(uses_table)
}

pub(crate) fn is_apply_factor(factor: &TableFactor) -> bool {
    function_name(factor).is_some_and(|name| {
        name.eq_ignore_ascii_case("generate_series") || name.eq_ignore_ascii_case("unnest")
    })
}

fn apply_left(factor: &TableFactor) -> bool {
    matches!(
        factor,
        TableFactor::Table { args: None, .. } | TableFactor::Derived { lateral: false, .. }
    )
}

/// Correlated table functions use the existing bounded APPLY execution. The
/// comma form is specific to UNNEST; ordinary JOIN conditions remain intact.
pub(crate) fn is_apply(query: &Query) -> bool {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    if let [table] = select.from.as_slice()
        && let [join] = table.joins.as_slice()
    {
        return apply_left(&table.relation)
            && matches!(join.join_operator, JoinOperator::CrossApply)
            && is_apply_factor(&join.relation);
    }
    let [left, right] = select.from.as_slice() else {
        return false;
    };
    left.joins.is_empty()
        && right.joins.is_empty()
        && apply_left(&left.relation)
        && function_name(&right.relation).is_some_and(|name| name.eq_ignore_ascii_case("unnest"))
}

fn schema(fields: Vec<(&str, Kind)>) -> Schema {
    Schema {
        fields: fields
            .into_iter()
            .map(|(name, kind)| Field {
                origin_name: None,
                name: name.into(),
                kind,
                nullable: false,
                auto_increment: false,
                sequence_slot: None,
                default: None,
                on_update: None,
                float_display: None,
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

#[derive(Clone, Copy)]
pub(crate) struct Range {
    start: i64,
    step: i64,
    len: usize,
}

#[derive(Clone, Copy)]
enum Interval {
    Microsecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

#[derive(Clone, Copy)]
pub(crate) struct DateRange {
    start: NaiveDateTime,
    end: NaiveDateTime,
    step: i64,
    interval: Interval,
    scale: usize,
    text: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RandomMethod {
    Int64,
    Int64N,
    Float64,
    Exp,
    Normal,
}

#[derive(Clone)]
pub(crate) struct RandomPlan {
    total: i64,
    seed: i64,
    method: RandomMethod,
    max: Option<i64>,
}

#[derive(Clone)]
pub(crate) enum Plan {
    Integer(Range),
    Datetime(DateRange),
    Random(RandomPlan),
    Unnest(crate::unnest::Plan),
    SavedRows(SavedRows),
}

impl SavedRows {
    fn for_each(
        &self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        use serde::de::{Error as _, SeqAccess, Visitor};
        let Self::Data { json, width, count } = self else {
            if let Self::Metadata(row) = self {
                check_cancel(cancel)?;
                emit((String::new(), row.clone()))?;
            }
            return Ok(());
        };
        struct Rows<'a> {
            cancel: &'a AtomicBool,
            width: usize,
            count: u64,
            emit: &'a mut dyn FnMut((String, Row)) -> Result<bool>,
            stopped: &'a mut Option<Result<()>>,
        }
        impl<'de> Visitor<'de> for Rows<'_> {
            type Value = ();
            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("saved query result rows")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
                let mut rows = 0;
                while let Some(row) = seq.next_element::<Row>()? {
                    rows += 1;
                    if row.len() != self.width || rows > self.count {
                        return Err(A::Error::custom("invalid query result record"));
                    }
                    match check_cancel(self.cancel).and_then(|()| (self.emit)((String::new(), row)))
                    {
                        Ok(true) => (),
                        outcome => {
                            *self.stopped = Some(outcome.map(|_| ()));
                            return Err(A::Error::custom("result scan stopped"));
                        }
                    }
                }
                if rows != self.count {
                    return Err(A::Error::custom("invalid query result row count"));
                }
                Ok(())
            }
        }
        let mut stopped = None;
        let result = serde::Deserializer::deserialize_seq(
            &mut serde_json::Deserializer::from_str(json.get()),
            Rows {
                cancel,
                width: *width,
                count: *count,
                emit,
                stopped: &mut stopped,
            },
        );
        stopped.unwrap_or_else(|| result.map_err(crate::types::storage))
    }
}

impl Source<'_> {
    pub(crate) fn independent_datetime_arguments(&self) -> bool {
        self.kind == SourceKind::Series
            && self.args.len() == 3
            && self.args.iter().all(|arg| literal_text(arg).is_some())
    }

    pub(crate) fn independent_integer_arguments(&self) -> bool {
        fn literal(expr: &Expr) -> bool {
            match expr {
                Expr::Value(Value::Number(_, _)) => true,
                Expr::UnaryOp {
                    op: UnaryOperator::Plus | UnaryOperator::Minus,
                    expr,
                } => {
                    matches!(expr.as_ref(), Expr::Value(Value::Number(_, _)))
                }
                _ => false,
            }
        }
        self.kind == SourceKind::Series && self.args.iter().all(|arg| literal(arg))
    }

    pub(crate) fn plan(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
    ) -> Result<(Option<Plan>, Schema)> {
        self.plan_at(context, prepare, None, &[])
    }

    pub(crate) fn plan_at(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<(Option<Plan>, Schema)> {
        match self.kind {
            SourceKind::Series => self.series(context, prepare, outer_schema, outer_row),
            SourceKind::RandomInt | SourceKind::RandomFloat => {
                self.random(context, prepare, outer_schema, outer_row)
            }
            SourceKind::Unnest => crate::unnest::plan(
                &self.args,
                self.column.clone(),
                context,
                prepare,
                outer_schema,
                outer_row,
            )
            .map(|(plan, schema)| (plan.map(Plan::Unnest), schema)),
            SourceKind::ResultScan | SourceKind::MetaScan => {
                self.saved_result(context, prepare, outer_schema, outer_row)
            }
        }
    }

    fn saved_result(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<(Option<Plan>, Schema)> {
        let results = context
            .query_results
            .ok_or_else(|| Error::unsupported("saved-result scans require a live session"))?;
        if !results.configured() {
            return Err(Error::new(
                20101,
                "HY000",
                "no configure: save query result",
            ));
        }
        let metadata = self.kind == SourceKind::MetaScan;
        if prepare && metadata {
            return Ok((None, results.metadata_schema()));
        }
        if prepare && matches!(self.args[0], Expr::Value(Value::Null)) {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: invalid argument of result_scan",
            ));
        }
        let query_id = match self.eval(self.args[0], context, outer_schema, outer_row)? {
            Cell::Text(value) => value,
            _ => {
                return Err(Error::new(
                    20301,
                    "HY000",
                    if metadata {
                        "invalid input: invalid argument of meta_scan"
                    } else {
                        "invalid input: invalid argument of result_scan"
                    },
                ));
            }
        };
        if prepare {
            return Ok((None, results.result_schema(&query_id)?));
        }
        let (schema, rows) = results.scan(&query_id, metadata)?;
        Ok((Some(Plan::SavedRows(rows)), schema))
    }

    fn series(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<(Option<Plan>, Schema)> {
        let first = crate::bind::validate_expr(self.args[0], outer_schema)?;
        if matches!(
            first,
            Kind::Text | Kind::Char(_) | Kind::Varchar(_) | Kind::Date | Kind::DateTime(_)
        ) && !matches!(self.args[0], Expr::Value(Value::Null))
        {
            self.datetime_series(context, prepare, outer_schema, outer_row)
        } else {
            self.integer_series(context, prepare, outer_schema, outer_row)
        }
    }

    fn integer_series(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<(Option<Plan>, Schema)> {
        let schema = schema(vec![("result", Kind::Int)]);
        let mut values = Vec::new();
        for (index, arg) in self.args.iter().enumerate() {
            let label = argument_label(self.args.len(), index);
            let null = matches!(arg, Expr::Value(Value::Null));
            let kind = crate::bind::validate_expr(arg, outer_schema)?;
            if !null && !matches!(kind, Kind::Int | Kind::Int32) {
                return Err(integer_type_error(arg, &kind, label));
            }
            if prepare {
                continue;
            }
            let context = EvalContext {
                subqueries: None,
                ..context
            };
            #[cfg(test)]
            TEST_INTEGER_EVALS.set(TEST_INTEGER_EVALS.get() + 1);
            let value = match crate::expr::eval(arg, outer_schema, outer_row, context)? {
                Cell::Int(value) => value,
                Cell::Null => return Err(null_integer_arg(self.args.len(), index)),
                _ => return Err(integer_type_error(arg, &kind, label)),
            };
            values.push(value);
        }
        if prepare {
            return Ok((None, schema));
        }
        Ok((Some(integer_plan(&values)?), schema))
    }

    fn datetime_series(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<(Option<Plan>, Schema)> {
        if self.args.len() != 3 {
            return Err(invalid_input(
                "generate_series datetime must specify step using varchar",
            ));
        }
        for (index, arg) in self.args.iter().enumerate() {
            let kind = crate::bind::validate_expr(arg, outer_schema)?;
            let null = matches!(arg, Expr::Value(Value::Null));
            let valid = if index == 2 {
                kind.is_text()
            } else {
                kind.is_text() || matches!(kind, Kind::Date | Kind::DateTime(_))
            };
            if !null && !valid {
                return Err(Error::unsupported(
                    "generate_series datetime argument type is not supported",
                ));
            }
        }
        let first_kind = crate::bind::validate_expr(self.args[0], outer_schema)?;
        let prepared_scale = match first_kind {
            Kind::DateTime(scale) => scale,
            Kind::Date => 0,
            _ => datetime_scale(self.args[0], self.args[1]).unwrap_or(6),
        };
        // MO plans VARCHAR for text arguments even though generation uses Datetime.
        let text = !matches!(first_kind, Kind::Date | Kind::DateTime(_));
        if prepare {
            let kind = if text {
                Kind::Text
            } else {
                Kind::DateTime(prepared_scale)
            };
            return Ok((None, schema(vec![("result", kind)])));
        }
        let (step, interval) =
            parse_step(&self.eval(self.args[2], context, outer_schema, outer_row)?)?;
        let start = self.eval(self.args[0], context, outer_schema, outer_row)?;
        let end = self.eval(self.args[1], context, outer_schema, outer_row)?;
        let start = datetime_argument(start, "start")?;
        let end = datetime_argument(end, "end")?;
        let scale = match first_kind {
            Kind::DateTime(scale) => scale,
            Kind::Date => 0,
            _ => text_datetime_scale(&start, &end),
        };
        let parse = |value: &str, label: &str| {
            let parsed = crate::datetime::parse(value, scale).ok_or_else(|| {
                invalid_input(format!(
                    "invalid generate_series datetime {label} '{value}'"
                ))
            })?;
            NaiveDateTime::parse_from_str(&parsed, "%Y-%m-%d %H:%M:%S%.6f")
                .map_err(|_| invalid_input("invalid generate_series datetime"))
        };
        let start = parse(&start, "start")?;
        let end = parse(&end, "end")?;
        let kind = if text {
            Kind::Text
        } else {
            Kind::DateTime(scale)
        };
        Ok((
            Some(Plan::Datetime(DateRange {
                start,
                end,
                step,
                interval,
                scale,
                text,
            })),
            schema(vec![("result", kind)]),
        ))
    }

    fn eval(
        &self,
        expression: &Expr,
        context: EvalContext<'_>,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<Cell> {
        crate::expr::eval(
            expression,
            outer_schema,
            outer_row,
            EvalContext {
                subqueries: None,
                ..context
            },
        )
    }

    fn random(
        &self,
        context: EvalContext<'_>,
        prepare: bool,
        outer_schema: Option<&Schema>,
        outer_row: &[Cell],
    ) -> Result<(Option<Plan>, Schema)> {
        let integer = self.kind == SourceKind::RandomInt;
        let schema = schema(if integer {
            vec![("nth", Kind::Int), ("i64", Kind::Int)]
        } else {
            vec![("nth", Kind::Int), ("f64", Kind::Float)]
        });
        if self.args.is_empty() {
            return Err(invalid_input(
                "random tvf: at least one argument is required",
            ));
        }
        for (index, arg) in self.args.iter().enumerate() {
            let kind = crate::bind::validate_expr(arg, outer_schema)?;
            let null = matches!(arg, Expr::Value(Value::Null));
            let valid = if index == 2 {
                kind.is_text()
            } else {
                matches!(kind, Kind::Int | Kind::Int32)
            };
            if !null && !valid {
                let label = match index {
                    0 => "total",
                    1 => "seed",
                    2 => "method",
                    _ => "iMax",
                };
                return Err(invalid_input(format!(
                    "the type of gen_random {label} must be {}",
                    if index == 2 {
                        "varchar"
                    } else {
                        "int32 or int64"
                    }
                )));
            }
        }
        if prepare {
            return Ok((None, schema));
        }
        let integer_value = |index: usize, label: &str, nullable: bool| -> Result<Option<i64>> {
            let Some(arg) = self.args.get(index) else {
                return Ok(None);
            };
            match self.eval(arg, context, outer_schema, outer_row)? {
                Cell::Int(value) => Ok(Some(value)),
                Cell::Null if nullable => Ok(None),
                Cell::Null => Err(invalid_input(format!(
                    "the value of gen_random {label} can't be NULL"
                ))),
                _ => Err(invalid_input(format!(
                    "the type of gen_random {label} must be int32 or int64"
                ))),
            }
        };
        let total = integer_value(0, "total", false)?.unwrap();
        let seed = integer_value(1, "seed", true)?.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos() as i64)
        });
        let method_text = if let Some(arg) = self.args.get(2) {
            match self.eval(arg, context, outer_schema, outer_row)? {
                Cell::Text(value) => value,
                Cell::Null => String::new(),
                _ => return Err(invalid_input("gen_random method must be varchar")),
            }
        } else {
            String::new()
        };
        let method_text = if method_text.is_empty() {
            if integer { "int64" } else { "float64" }
        } else {
            method_text.as_str()
        };
        let method = match method_text {
            "int64" if integer => RandomMethod::Int64,
            "int64n" if integer => RandomMethod::Int64N,
            "float64" if !integer => RandomMethod::Float64,
            "exp" if !integer => RandomMethod::Exp,
            "normal" if !integer => RandomMethod::Normal,
            "int64" | "int64n" | "float64" | "exp" | "normal" => {
                let target = if integer { "int64" } else { "float64" };
                return Err(invalid_input(format!(
                    "gen_random method {method_text} can't be used to generate {target} random numbers"
                )));
            }
            _ => {
                return Err(invalid_input(
                    "gen_random method must be one of int64, int64n, float64, exp, normal",
                ));
            }
        };
        let max = integer_value(3, "iMax", false)?;
        if max.is_some() && method != RandomMethod::Int64N {
            return Err(invalid_input("only int64n can have a max value"));
        }
        if max.is_none() && method == RandomMethod::Int64N {
            return Err(invalid_input("int64n must have a max value"));
        }
        if max.is_some_and(|max| max <= 0) {
            return Err(invalid_input("gen_random iMax must be positive"));
        }
        Ok((
            Some(Plan::Random(RandomPlan {
                total,
                seed,
                method,
                max,
            })),
            schema,
        ))
    }
}

impl Plan {
    pub(crate) fn saved_result_bytes(&self) -> usize {
        match self {
            Self::SavedRows(SavedRows::Data { json, .. }) => json.get().len(),
            Self::SavedRows(SavedRows::Metadata(row)) => crate::types::row_size(row),
            _ => 0,
        }
    }

    /// Only admit text that preserves every distinct generated instant.
    /// The iterator also advances once after emitting the last value.
    pub(crate) fn unique_datetime_text_width(&self) -> Option<usize> {
        let Self::Datetime(range) = self else {
            return None;
        };
        if !range.text
            || (matches!(range.interval, Interval::Microsecond) && range.scale < 6)
            || !(1..=9999).contains(&range.start.year())
            || !(1..=9999).contains(&range.end.year())
        {
            return None;
        }
        add_interval(range.end, range.step, range.interval).ok()?;
        Some(range.text_width())
    }

    pub(crate) fn integer_len(&self) -> Option<usize> {
        match self {
            Self::Integer(range) => Some(range.len),
            _ => None,
        }
    }

    pub(crate) fn integer_fits_i32(&self) -> bool {
        self.integer_fits(i128::from(i32::MIN), i128::from(i32::MAX))
    }

    pub(crate) fn integer_fits_float32_exact(&self) -> bool {
        self.integer_fits(-(1 << 24), 1 << 24)
    }

    pub(crate) fn integer_fits_decimal(&self, precision: usize, scale: usize) -> bool {
        if !(1..=65).contains(&precision) || scale > precision {
            return false;
        }
        // The source is already restricted to i32; ten integer digits cover it.
        let limit = 10_i128.pow((precision - scale).min(10) as u32);
        self.integer_fits(1 - limit, limit - 1)
    }

    pub(crate) fn integer_fits_varchar(&self, width: usize) -> bool {
        let Self::Integer(range) = self else {
            return false;
        };
        if range.len == 0 {
            return true;
        }
        let first = i128::from(range.start);
        let last = first + i128::from(range.step) * (range.len - 1) as i128;
        first.to_string().len() <= width && last.to_string().len() <= width
    }

    fn integer_fits(&self, min: i128, max: i128) -> bool {
        let Self::Integer(range) = self else {
            return false;
        };
        if range.len == 0 {
            return true;
        }
        let last = i128::from(range.start) + i128::from(range.step) * (range.len - 1) as i128;
        (min..=max).contains(&i128::from(range.start)) && (min..=max).contains(&last)
    }

    pub(crate) fn for_each(
        &self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        match self {
            Self::Integer(range) => range.for_each_value(cancel, |value| {
                emit((String::new(), vec![Cell::Int(value)]))
            }),
            Self::Datetime(range) => range.for_each(cancel, emit),
            Self::Random(random) => random.for_each(cancel, emit),
            Self::Unnest(unnest) => unnest.for_each(cancel, emit),
            Self::SavedRows(rows) => rows.for_each(cancel, emit),
        }
    }
}

impl Range {
    pub(crate) fn contains(self, value: i64) -> bool {
        let distance = i128::from(value) - i128::from(self.start);
        let step = i128::from(self.step);
        let position = distance / step;
        distance % step == 0 && (0..self.len as i128).contains(&position)
    }

    pub(crate) fn for_each_value(
        self,
        cancel: &AtomicBool,
        mut emit: impl FnMut(i64) -> Result<bool>,
    ) -> Result<()> {
        let mut value = self.start;
        for index in 0..self.len {
            check_cancel(cancel)?;
            if !emit(value)? {
                break;
            }
            if index + 1 < self.len {
                value = value
                    .checked_add(self.step)
                    .ok_or_else(|| bad("integer overflow"))?;
            }
        }
        Ok(())
    }
}

impl DateRange {
    fn text_width(self) -> usize {
        if self.scale == 0 { 19 } else { 20 + self.scale }
    }

    fn for_each(
        self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        let mut value = self.start;
        loop {
            if (self.step > 0 && value > self.end) || (self.step < 0 && value < self.end) {
                break;
            }
            check_cancel(cancel)?;
            let text = value.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
            let cell = if self.text {
                Cell::Text(text[..self.text_width()].into())
            } else {
                Cell::DateTime(text)
            };
            if !emit((String::new(), vec![cell]))? {
                break;
            }
            value = add_interval(value, self.step, self.interval)?;
        }
        Ok(())
    }
}

impl RandomPlan {
    fn for_each(
        &self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        let mut random = Rand::new(self.seed);
        for index in 0..self.total {
            check_cancel(cancel)?;
            let value = match self.method {
                RandomMethod::Int64 => Cell::Int(random.int63()),
                RandomMethod::Int64N => Cell::Int(random.int63n(self.max.unwrap())),
                RandomMethod::Float64 => Cell::Float(random.float64()),
                RandomMethod::Exp => Cell::Float(random.exp_float64()),
                RandomMethod::Normal => Cell::Float(random.norm_float64()),
            };
            if !emit((String::new(), vec![Cell::Int(index + 1), value]))? {
                break;
            }
        }
        Ok(())
    }
}

pub(crate) fn null_integer_arg(count: usize, index: usize) -> Error {
    invalid_input(format!(
        "the value of generate_series {} can't be NULL",
        argument_label(count, index)
    ))
}

/// Both validated SQL arguments and directly bound APPLY slots use the
/// same range arithmetic, including descending ranges and a zero step.
pub(crate) fn integer_plan(values: &[i64]) -> Result<Plan> {
    if !(1..=3).contains(&values.len()) {
        return Err(bad("invalid integer series width"));
    }
    let (start, end) = if values.len() == 1 {
        (1, values[0])
    } else {
        (values[0], values[1])
    };
    let step = values
        .get(2)
        .copied()
        .unwrap_or(if start < end { 1 } else { -1 });
    if step == 0 {
        return Err(Error::new(
            20101,
            "HY000",
            "invalid input: generate_series step cannot be zero",
        ));
    }
    let len = if (step > 0 && start > end) || (step < 0 && start < end) {
        0
    } else {
        let distance = (i128::from(end) - i128::from(start)).abs();
        distance / i128::from(step).abs() + 1
    };
    let len = usize::try_from(len)
        .map_err(|_| Error::resource("generate_series exceeds addressable row count"))?;
    Ok(Plan::Integer(Range { start, step, len }))
}

fn argument_label(count: usize, index: usize) -> &'static str {
    match (count, index) {
        (1, _) => "end",
        (_, 0) => "start",
        (_, 1) => "end",
        _ => "step",
    }
}

fn integer_type_error(arg: &Expr, kind: &Kind, label: &str) -> Error {
    let exponent = matches!(
        arg,
        Expr::Value(Value::Number(value, _)) if value.contains(['e', 'E'])
    );
    let prefix = if exponent || kind.is_text() {
        ""
    } else {
        "the type of "
    };
    invalid_input(format!(
        "{prefix}generate_series {label} must be int32 or int64"
    ))
}

fn invalid_input(message: impl Into<String>) -> Error {
    Error::new(20101, "HY000", format!("invalid input: {}", message.into()))
}

fn datetime_argument(value: Cell, label: &str) -> Result<String> {
    match value {
        Cell::Text(value) | Cell::Date(value) | Cell::DateTime(value) => Ok(value),
        Cell::Null => Err(invalid_input(format!(
            "generate_series datetime {label} can't be NULL"
        ))),
        _ => Err(Error::unsupported(
            "generate_series datetime argument type is not supported",
        )),
    }
}

fn parse_step(value: &Cell) -> Result<(i64, Interval)> {
    let Cell::Text(value) = value else {
        return Err(invalid_input(
            "generate_series datetime must specify step using varchar",
        ));
    };
    let value = value.trim();
    let value = value.strip_suffix('s').unwrap_or(value);
    let value = value.strip_suffix("(s)").unwrap_or(value);
    let parts = value.split(' ').collect::<Vec<_>>();
    let [step, unit] = parts.as_slice() else {
        return Err(invalid_input(format!("invalid step '{value}'")));
    };
    let step = step
        .parse::<i64>()
        .map_err(|_| invalid_input(format!("invalid step '{value}'")))?;
    if step == 0 {
        return Err(invalid_input("generate_series step cannot be zero"));
    }
    let interval = match unit.to_ascii_lowercase().as_str() {
        "microsecond" => Interval::Microsecond,
        "second" => Interval::Second,
        "minute" => Interval::Minute,
        "hour" => Interval::Hour,
        "day" => Interval::Day,
        "week" => Interval::Week,
        "month" => Interval::Month,
        "quarter" => Interval::Quarter,
        "year" => Interval::Year,
        _ => return Err(invalid_input(format!("invalid interval type '{unit}'"))),
    };
    Ok((step, interval))
}

fn literal_text(expr: &Expr) -> Option<&str> {
    match crate::bind::unparenthesized(expr) {
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            Some(value)
        }
        _ => None,
    }
}

fn datetime_scale(start: &Expr, end: &Expr) -> Option<usize> {
    Some(text_datetime_scale(
        literal_text(start)?,
        literal_text(end)?,
    ))
}

fn text_datetime_scale(start: &str, end: &str) -> usize {
    fn scale(value: &str) -> usize {
        value
            .rfind('.')
            .map_or(0, |index| value.len().saturating_sub(index))
            .min(6)
    }
    scale(start).max(scale(end))
}

fn add_interval(value: NaiveDateTime, step: i64, interval: Interval) -> Result<NaiveDateTime> {
    let error = || invalid_input(format!("invalid step '{step}'"));
    match interval {
        Interval::Month | Interval::Quarter | Interval::Year => {
            let months = match interval {
                Interval::Month => i128::from(step),
                Interval::Quarter => i128::from(step) * 3,
                Interval::Year => i128::from(step) * 12,
                _ => unreachable!(),
            };
            let current = i128::from(value.year()) * 12 + i128::from(value.month0());
            let target = current.checked_add(months).ok_or_else(error)?;
            let year = target.div_euclid(12);
            let month = target.rem_euclid(12) as u32 + 1;
            if !(1..=9999).contains(&year) {
                return Err(error());
            }
            let year = year as i32;
            NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(error)?;
            let next = if month == 12 {
                NaiveDate::from_ymd_opt(year + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(year, month + 1, 1)
            };
            let last_day = next
                .and_then(|next| next.pred_opt())
                .map_or(28, |date| date.day());
            let date = NaiveDate::from_ymd_opt(year, month, value.day().min(last_day))
                .ok_or_else(error)?;
            if date.year() < 1 {
                return Err(error());
            }
            Ok(date.and_time(value.time()))
        }
        _ => {
            let multiplier = match interval {
                Interval::Microsecond => 1,
                Interval::Second => 1_000_000,
                Interval::Minute => 60 * 1_000_000,
                Interval::Hour => 60 * 60 * 1_000_000,
                Interval::Day => 24 * 60 * 60 * 1_000_000,
                Interval::Week => 7 * 24 * 60 * 60 * 1_000_000,
                _ => unreachable!(),
            };
            let micros = step.checked_mul(multiplier).ok_or_else(error)?;
            let result = value
                .checked_add_signed(Duration::microseconds(micros))
                .ok_or_else(error)?;
            if !(1..=9999).contains(&result.year()) {
                return Err(error());
            }
            Ok(result)
        }
    }
}
