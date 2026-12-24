use super::parse::parse;
use crate::context::{GroupBindings, GroupExpressions};
use crate::types::*;
use sqlparser::ast::*;
use sqlparser::tokenizer::Token;
use std::ops::ControlFlow;

fn visit_select_blocks(
    body: &mut SetExpr,
    order: Option<&OrderBy>,
    visit: &mut impl FnMut(&mut Select, Option<&OrderBy>),
) {
    match body {
        SetExpr::Select(select) => visit(select, order),
        SetExpr::SetOperation { left, right, .. } => {
            visit_select_blocks(left, None, visit);
            visit_select_blocks(right, None, visit);
        }
        // A parenthesized branch has a Query visited in its own right.
        _ => {}
    }
}

fn visit_group_blocks(
    statement: &mut Statement,
    mut visit: impl FnMut(&mut Select, Option<&OrderBy>),
) {
    struct Blocks<F>(F);
    impl<F: FnMut(&mut Select, Option<&OrderBy>)> VisitorMut for Blocks<F> {
        type Break = ();

        fn post_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
            visit_select_blocks(
                &mut query.body,
                query.order_by.as_ref(),
                &mut |select, order| {
                    if has_group_keys(select) {
                        (self.0)(select, order);
                    }
                },
            );
            ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Blocks(&mut visit));
}

pub(crate) fn materialize_group_parameters(node: &mut impl VisitMut, bindings: &GroupBindings) {
    struct Values<'a>(&'a [Expr]);
    impl VisitorMut for Values<'_> {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            let name = match expr {
                Expr::Value(Value::Placeholder(name))
                | Expr::MatchAgainst {
                    match_value: Value::Placeholder(name),
                    ..
                } => name,
                _ => return ControlFlow::Continue(()),
            };
            let Some(value) = name
                .strip_prefix(BIND_PARAMETER_PREFIX)
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|i| self.0.get(i))
            else {
                return ControlFlow::Continue(());
            };
            if let Expr::MatchAgainst { match_value, .. } = expr {
                let Expr::Value(value) = value else {
                    unreachable!("MATCH parameter was checked during SQL binding");
                };
                *match_value = value.clone();
            } else {
                *expr = value.clone();
            }
            ControlFlow::Continue(())
        }
    }
    let _ = node.visit(&mut Values(&bindings.values));
}

const BIND_PARAMETER_PREFIX: &str = "__mors_parameter_";

pub(super) enum BoundParameters<'a> {
    Values,
    RememberValues(&'a mut Vec<Expr>),
    Positions { base: usize },
}

pub(super) fn group_parameter_output<'a>(
    statement: &mut Statement,
    bindings: Option<&'a mut GroupBindings>,
    shape: &Bind<'_>,
    prepare: bool,
) -> Result<BoundParameters<'a>> {
    let Some(bindings) = bindings.filter(|_| shape.count != 0) else {
        return Ok(BoundParameters::Values);
    };
    bindings.has_parameters = true;
    let start = bindings.blocks.len();
    visit_group_blocks(statement, |select, order| {
        if !has_group_parameter(&select.projection)
            && !has_group_parameter(&select.group_by)
            && !has_group_parameter(&select.having)
            && !order.is_some_and(has_group_parameter)
        {
            return;
        }
        let index = bindings.blocks.len();
        // Attached tokens are metadata and excluded from AST equality and SQL
        // formatting. Keep the original source span for CTE bookkeeping.
        select.select_token.0.token = Token::Placeholder(index.to_string());
        bindings.blocks.push(None);
    });
    if bindings.blocks.len() == start {
        return Ok(BoundParameters::Values);
    }

    let mut logical = statement.clone();
    let mut bind = Bind {
        parameter_output: BoundParameters::Positions {
            base: bindings.values.len(),
        },
        params: shape.params,
        count: 0,
        prepare,
        shape: false,
        cte_check: shape.cte_check,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut logical, &mut bind) {
        return Err(error);
    }
    visit_group_blocks(&mut logical, |select, order| {
        let Some(index) = GroupBindings::block_index(select) else {
            return;
        };
        bindings.blocks[index] = Some(GroupExpressions {
            projection: select.projection.clone(),
            group_by: select.group_by.clone(),
            having: select.having.clone(),
            order_by: order.cloned(),
        });
    });
    Ok(BoundParameters::RememberValues(&mut bindings.values))
}

fn has_group_parameter(node: &impl Visit) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if let Expr::Value(Value::Placeholder(name))
            | Expr::MatchAgainst {
                match_value: Value::Placeholder(name),
                ..
            } = expr
                && name == "?"
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    node.visit(&mut Find).is_break()
}

pub(crate) fn has_group_keys(select: &Select) -> bool {
    matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if !keys.is_empty())
}

pub(super) struct Bind<'a> {
    pub(super) parameter_output: BoundParameters<'a>,
    pub(super) params: &'a [Cell],
    pub(super) count: usize,
    pub(super) prepare: bool,
    pub(super) shape: bool,
    pub(super) cte_check: bool,
}
impl Bind<'_> {
    fn parameter_result(&mut self, value: Expr) -> Expr {
        match &mut self.parameter_output {
            BoundParameters::Values => value,
            BoundParameters::RememberValues(values) => {
                values.push(value.clone());
                value
            }
            BoundParameters::Positions { base } => Expr::Value(Value::Placeholder(format!(
                "{BIND_PARAMETER_PREFIX}{}",
                *base + self.count - 1
            ))),
        }
    }
}

impl VisitorMut for Bind<'_> {
    type Break = Error;

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
        if self.prepare {
            // Row counts do not affect prepared metadata. Defer only direct
            // placeholders; EXECUTE compiles the original SQL with real values.
            let mut defer = |expression: &mut Expr| {
                if matches!(expression, Expr::Value(Value::Placeholder(name)) if name == "?") {
                    let value = Expr::Value(Value::Number("0".into(), false));
                    self.count += 1;
                    *expression = self.parameter_result(value);
                }
            };
            if let Some(limit) = query.limit.as_mut() {
                defer(limit);
            }
            if let Some(offset) = query.offset.as_mut() {
                defer(&mut offset.value);
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
        // sqlparser stores MATCH's search parameter as a Value, so the normal
        // Expr::Value visitor never binds it. Reuse that binding for execution;
        // metadata inference needs a non-empty string for literal validation.
        let match_placeholder = match expr {
            Expr::MatchAgainst {
                match_value: Value::Placeholder(name),
                ..
            } => Some(name.clone()),
            _ => None,
        };
        if let Some(ref name) = match_placeholder {
            if name != "?" {
                return ControlFlow::Break(Error::unsupported(
                    "only positional ? parameters are supported",
                ));
            }
            if self.prepare || matches!(self.parameter_output, BoundParameters::Positions { .. }) {
                let Expr::MatchAgainst { match_value, .. } = expr else {
                    unreachable!()
                };
                self.count += 1;
                let Expr::Value(value) = self
                    .parameter_result(Expr::Value(Value::SingleQuotedString("fulltext".into())))
                else {
                    unreachable!();
                };
                *match_value = value;
            } else {
                let mut bound = Expr::Value(Value::Placeholder(name.clone()));
                if let ControlFlow::Break(error) = self.pre_visit_expr(&mut bound) {
                    return ControlFlow::Break(error);
                }
                let Expr::Value(value) = bound else {
                    return ControlFlow::Break(Error::unsupported(
                        "MATCH AGAINST requires a string literal",
                    ));
                };
                let Expr::MatchAgainst { match_value, .. } = expr else {
                    unreachable!()
                };
                *match_value = value;
            }
        }
        // MO binds CURRENT_ROLE() at prepare time. Until the prepared-plan
        // owner retains that value, reject it rather than return a live role.
        if self.prepare
            && !self.shape
            && !self.cte_check
            && matches!(expr, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("current_role"))
        {
            return ControlFlow::Break(Error::unsupported(
                "preparing current_role is not implemented",
            ));
        }
        // Validate syntax shape before binding. Literal content is never round-tripped as SQL.
        if self.shape
            && let Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) = expr
        {
            v.clear();
        }

        if let Expr::Value(Value::Placeholder(name)) = expr {
            if name != "?" {
                return ControlFlow::Break(Error::unsupported(
                    "only positional ? parameters are supported",
                ));
            }
            let value = if self.prepare
                || matches!(self.parameter_output, BoundParameters::Positions { .. })
            {
                Cell::Null
            } else {
                match self.params.get(self.count) {
                    Some(v) => v.clone(),
                    None => return ControlFlow::Break(bad("missing parameter")),
                }
            };
            self.count += 1;
            let value = match value {
                Cell::Null => Expr::Value(Value::Null),
                Cell::Int(v) => match parse(&format!("SELECT {v}")) {
                    Ok(Statement::Query(q)) => match *q.body {
                        SetExpr::Select(s) => match &s.projection[0] {
                            SelectItem::UnnamedExpr(e) => e.clone(),
                            _ => unreachable!(),
                        },
                        _ => unreachable!(),
                    },
                    _ => return ControlFlow::Break(bad("invalid integer parameter")),
                },
                Cell::UInt(v) => Expr::Value(Value::Number(v.to_string(), false)),
                Cell::Float(v) if v.is_finite() => {
                    // Keep the existing floating-literal comparison/coercion
                    // rules. A transparent grouping excludes the generated
                    // spelling from the direct VALUES string-literal path.
                    Expr::Nested(Box::new(Expr::Value(Value::Number(
                        format!("{v:e}"),
                        false,
                    ))))
                }
                Cell::Text(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::Binary(v) => Expr::Value(Value::HexStringLiteral(
                    v.iter().map(|b| format!("{b:02x}")).collect(),
                )),
                Cell::Decimal(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::Date(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::DateTime(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::Time(v) => Expr::Value(Value::SingleQuotedString(crate::time::format(v, 6))),
                Cell::Timestamp(_) => {
                    return ControlFlow::Break(Error::unsupported(
                        "typed TIMESTAMP parameters are not implemented",
                    ));
                }
                Cell::Vector(v) if v.iter().all(|x| x.is_finite()) => {
                    vector_parameter(serde_json::to_string(&v).unwrap(), "vecf32", v.len())
                }
                Cell::Vector64(v) if v.iter().all(|x| x.is_finite()) => {
                    vector_parameter(serde_json::to_string(&v).unwrap(), "vecf64", v.len())
                }
                _ => return ControlFlow::Break(bad("non-finite parameter")),
            };
            *expr = self.parameter_result(value);
        }
        ControlFlow::Continue(())
    }
}

fn vector_parameter(value: String, name: &str, size: usize) -> Expr {
    Expr::Cast {
        kind: CastKind::Cast,
        expr: Box::new(Expr::Value(Value::SingleQuotedString(value))),
        data_type: DataType::Custom(ObjectName(vec![Ident::new(name)]), vec![size.to_string()]),
        format: None,
    }
}
