//! Bounded, independent integer generate_series table sources.
use crate::context::EvalContext;
use crate::types::*;
use sqlparser::ast::*;
use std::sync::atomic::AtomicBool;

pub(crate) struct Source<'a> {
    pub alias: String,
    args: Vec<&'a Expr>,
}

pub(crate) fn source(table: &TableWithJoins) -> Result<Option<Source<'_>>> {
    let TableFactor::Table {
        name,
        alias,
        args: Some(args),
        with_hints,
        version,
        with_ordinality,
        partitions,
        json_path,
    } = &table.relation
    else {
        return Ok(None);
    };
    if !table.joins.is_empty()
        || name.0.len() != 1
        || !name.0[0].value.eq_ignore_ascii_case("generate_series")
        || args.settings.is_some()
        || !with_hints.is_empty()
        || version.is_some()
        || *with_ordinality
        || !partitions.is_empty()
        || json_path.is_some()
        || alias.as_ref().is_some_and(|a| !a.columns.is_empty())
    {
        return Err(Error::unsupported("table function is not implemented"));
    }
    if !(1..=3).contains(&args.args.len()) {
        return Err(Error::unsupported(
            "generate_series requires one to three arguments",
        ));
    }
    let args = args
        .args
        .iter()
        .map(|arg| match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Ok(expr),
            _ => Err(Error::unsupported(
                "generate_series argument is not implemented",
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(Source {
        alias: alias
            .as_ref()
            .map_or_else(|| name.0[0].value.clone(), |a| a.name.value.clone()),
        args,
    }))
}

pub(crate) fn uses(query: &Query) -> bool {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    select.from.iter().any(|table| {
        let is_series = |factor: &TableFactor| {
            matches!(factor,
            TableFactor::Table { name, args: Some(_), .. }
                if name.0.len() == 1 && name.0[0].value.eq_ignore_ascii_case("generate_series"))
        };
        is_series(&table.relation) || table.joins.iter().any(|join| is_series(&join.relation))
    })
}

pub(crate) fn schema() -> Schema {
    Schema {
        fields: vec![Field {
            name: "result".into(),
            kind: Kind::Int,
            nullable: false,
            auto_increment: false,
            sequence_slot: None,
            default: None,
            float_display: None,
            comment: String::new(),
        }],
        primary: None,
        indexes: vec![],
        sequence: None,
        view: false,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Range {
    start: i64,
    step: i64,
    len: usize,
}

impl Source<'_> {
    pub(crate) fn plan(&self, context: EvalContext<'_>, prepare: bool) -> Result<Option<Range>> {
        let mut values = Vec::new();
        for (index, arg) in self.args.iter().enumerate() {
            let label = match (self.args.len(), index) {
                (1, _) => "end",
                (_, 0) => "start",
                (_, 1) => "end",
                _ => "step",
            };
            // A prepared placeholder is represented as NULL. Do not evaluate it
            // or subqueries during preparation; correlated sources are unsupported.
            let null = matches!(arg, Expr::Value(Value::Null));
            let kind = crate::bind::validate_expr(arg, None)?;
            if !null && !matches!(kind, Kind::Int | Kind::Int32) {
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!(
                        "invalid input: the type of generate_series {label} must be int32 or int64"
                    ),
                ));
            }
            if prepare {
                continue;
            }
            let context = EvalContext {
                subqueries: None,
                ..context
            };
            let value = match crate::expr::eval(arg, None, &[], context)? {
                Cell::Int(value) => value,
                Cell::Null => {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!(
                            "invalid input: the value of generate_series {label} can't be NULL"
                        ),
                    ));
                }
                _ => {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!(
                            "invalid input: the type of generate_series {label} must be int32 or int64"
                        ),
                    ));
                }
            };
            values.push(value);
        }
        if prepare {
            return Ok(None);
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
        // Match the existing bounded scan model and account for each input row
        // before allocating; this remains a materialized rather than streaming scan.
        let row_bytes = std::mem::size_of::<(String, Row)>() + std::mem::size_of::<Cell>();
        if len > 100_000 || len > (MAX_SCAN / row_bytes) as i128 {
            return Err(Error::resource(
                "generate_series exceeds local-alpha scan budget",
            ));
        }
        Ok(Some(Range {
            start,
            step,
            len: len as usize,
        }))
    }
}

impl Range {
    pub(crate) fn rows(self, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
        let mut rows = Vec::with_capacity(self.len);
        let mut value = self.start;
        for index in 0..self.len {
            check_cancel(cancel)?;
            rows.push((String::new(), vec![Cell::Int(value)]));
            if index + 1 < self.len {
                value = value
                    .checked_add(self.step)
                    .ok_or_else(|| bad("integer overflow"))?;
            }
        }
        Ok(rows)
    }
}
