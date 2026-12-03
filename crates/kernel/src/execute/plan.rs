//! Admission for a grouped inner graph with a fixed-point projection.
use super::join::KeyLayout;
use crate::batch::SlotId;
use crate::decimal::{ArithmeticPlan, arithmetic_plan};
use crate::storage::{View, column_engine_read::ColumnMask};
use crate::types::{Kind, Result, Schema};
use sqlparser::ast::{
    BinaryOperator, DateTimeField, Expr, GroupByExpr, Ident, Query, Select, SelectItem, SetExpr,
    TableFactor, Value,
};

// D1 retains this statement-local result for the next planning stage. The
// schemas come from the original checks in the same view when the input is
// identical, or from binding the actual parameters after all checks. This is not an
// admission decision: D2 must separately prove that execution is safe.
#[allow(dead_code)]
pub(crate) struct CheckedReadSelectCtes {
    pub(crate) parsed: crate::sql::ReadSelectCtes,
    pub(crate) schemas: Vec<Schema>,
}

impl CheckedReadSelectCtes {
    #[allow(dead_code)]
    pub(crate) fn input(&self, id: crate::sql::CteId) -> Option<(&Query, &Schema)> {
        let declaration = self.parsed.declarations.get(id.ordinal)?;
        let schema = self.schemas.get(id.ordinal)?;
        (declaration.id == id).then_some((&declaration.input, schema))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Column {
    relation: usize,
    column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Domain {
    Signed,
    Unsigned,
}

fn domain(kind: &Kind) -> Option<Domain> {
    if !kind.is_integer() {
        None
    } else if *kind == Kind::Uint64 {
        Some(Domain::Unsigned)
    } else {
        Some(Domain::Signed)
    }
}

#[derive(Debug)]
struct Edge {
    left: Column,
    right: Column,
    domain: Domain,
}

fn column(expr: &Expr, ranges: &[std::ops::Range<usize>]) -> Option<Column> {
    let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    let index: usize = id.value.strip_prefix("__mors_join_")?.parse().ok()?;
    let relation = ranges.iter().position(|range| range.contains(&index))?;
    Some(Column {
        relation,
        column: index - ranges[relation].start,
    })
}

#[cfg(test)]
fn bind_equalities(inputs: &[(TableFactor, Schema)], predicates: &[Expr]) -> Option<Vec<Edge>> {
    let mut expressions = predicates.to_vec();
    let ranges = crate::join::bind_inner_slots(inputs, &mut expressions).ok()?;
    equalities(inputs, &expressions, &ranges)
}

fn equalities(
    inputs: &[(TableFactor, Schema)],
    expressions: &[Expr],
    ranges: &[std::ops::Range<usize>],
) -> Option<Vec<Edge>> {
    fn collect(
        expr: &Expr,
        ranges: &[std::ops::Range<usize>],
        inputs: &[(TableFactor, Schema)],
        edges: &mut Vec<Edge>,
    ) -> Option<()> {
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if *op == BinaryOperator::And {
            collect(left, ranges, inputs, edges)?;
            return collect(right, ranges, inputs, edges);
        }
        if *op != BinaryOperator::Eq {
            return None;
        }
        let left = column(left, ranges)?;
        let right = column(right, ranges)?;
        if left.relation == right.relation {
            return None;
        }
        let domain = domain(&inputs[left.relation].1.fields[left.column].kind)?;
        if domain != self::domain(&inputs[right.relation].1.fields[right.column].kind)? {
            return None;
        }
        edges.push(Edge {
            left,
            right,
            domain,
        });
        Some(())
    }
    let mut edges = Vec::new();
    for expression in expressions {
        collect(expression, ranges, inputs, &mut edges)?;
    }
    Some(edges)
}

// Both original edges remain in the plan; this only proves an additional
// bridge through the same lineitem slot in one lossless integer domain.
fn bridge(edges: &[Edge], first: usize, second: usize, shared: usize) -> Option<(Column, Column)> {
    let oriented = |edge: &Edge, relation| {
        if edge.left.relation == relation && edge.right.relation == shared {
            Some((edge.left, edge.right, edge.domain))
        } else if edge.right.relation == relation && edge.left.relation == shared {
            Some((edge.right, edge.left, edge.domain))
        } else {
            None
        }
    };
    for a in edges.iter().filter_map(|edge| oriented(edge, first)) {
        for b in edges.iter().filter_map(|edge| oriented(edge, second)) {
            if a.1 == b.1 && a.2 == b.2 {
                return Some((a.0, b.0));
            }
        }
    }
    None
}

fn plain_select(query: &Query, ordered: bool, grouped: bool) -> Option<&Select> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let mut remainder = select.as_ref().clone();
    let empty = crate::sql::empty_select();
    remainder.select_token = empty.select_token.clone();
    remainder.from.clear();
    remainder.projection.clear();
    remainder.selection = None;
    if grouped {
        remainder.group_by = empty.group_by.clone();
    }
    let mut shell = query.clone();
    *shell.body = SetExpr::Select(Box::new(remainder));
    if ordered {
        shell.order_by = None;
    }
    (shell == crate::sql::bare_query(SetExpr::Select(Box::new(empty)))).then_some(select)
}

fn item(item: &SelectItem) -> Option<(&Expr, Option<&Ident>)> {
    match item {
        SelectItem::UnnamedExpr(expr) => Some((expr, None)),
        SelectItem::ExprWithAlias { expr, alias } => Some((expr, Some(alias))),
        _ => None,
    }
}

fn named(expr: &Expr, name: &Ident, table: Option<&Ident>) -> bool {
    let same = |id: &Ident| {
        !crate::bind::is_unquoted_variable(id) && crate::schema::name_eq(&id.value, &name.value)
    };
    match crate::bind::unparenthesized(expr) {
        Expr::Identifier(id) => same(id),
        Expr::CompoundIdentifier(ids) => matches!(ids.as_slice(), [t, id]
            if table.is_some_and(|table| crate::schema::name_eq(&t.value, &table.value))
                && !crate::bind::is_unquoted_variable(t) && same(id)),
        _ => false,
    }
}

fn binary(expr: &Expr, expected: BinaryOperator) -> Option<(&Expr, &Expr)> {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp { left, op, right } if *op == expected => Some((left, right)),
        _ => None,
    }
}

pub(super) struct ProfitShape<'a> {
    sources: &'a [sqlparser::ast::TableWithJoins],
    text: &'a Expr,
    date: &'a Expr,
    price: &'a Expr,
    discount: &'a Expr,
    cost: &'a Expr,
    quantity: &'a Expr,
    unit_expr: &'a Expr,
    unit: u32,
    predicate: &'a Expr,
}

impl<'a> ProfitShape<'a> {
    pub(super) fn recognize(query: &'a Query) -> Option<Self> {
        let outer = plain_select(query, true, true)?;
        let (inner, alias) = crate::sql::derived(query)?;
        if outer.selection.is_some() || alias.is_some_and(|alias| !alias.columns.is_empty()) {
            return None;
        }
        let table = alias.map(|alias| &alias.name);
        let select = plain_select(inner, false, false)?;
        if select.from.len() != 6 || select.from.iter().any(|table| {
            crate::sql::relation(table).is_err()
                || !matches!(
                    &table.relation, TableFactor::Table { with_hints, .. } if with_hints.is_empty()
                )
        }) {
            return None;
        }
        let [text, year, amount] = select.projection.as_slice() else {
            return None;
        };
        let (text, Some(text_name)) = item(text)? else {
            return None;
        };
        let (year, Some(year_name)) = item(year)? else {
            return None;
        };
        let (amount, Some(amount_name)) = item(amount)? else {
            return None;
        };
        let Expr::Extract {
            field: DateTimeField::Year,
            expr: date,
            ..
        } = crate::bind::unparenthesized(year)
        else {
            return None;
        };
        let [out_text, out_year, out_sum] = outer.projection.as_slice() else {
            return None;
        };
        let GroupByExpr::Expressions(keys, modifiers) = &outer.group_by else {
            return None;
        };
        let [group_text, group_year] = keys.as_slice() else {
            return None;
        };
        let order = query.order_by.as_ref()?;
        let [order_text, order_year] = order.exprs.as_slice() else {
            return None;
        };
        let (out_text, None) = item(out_text)? else {
            return None;
        };
        let (out_year, None) = item(out_year)? else {
            return None;
        };
        let (sum, sum_alias) = item(out_sum)?;
        if sum_alias.is_some_and(|alias| {
            crate::schema::name_eq(&alias.value, &text_name.value)
                || crate::schema::name_eq(&alias.value, &year_name.value)
        }) || !modifiers.is_empty()
            || order.interpolate.is_some()
            || order_text.with_fill.is_some()
            || order_year.with_fill.is_some()
            || order_text.asc == Some(false)
            || order_year.asc != Some(false)
            || order_text.nulls_first == Some(false)
            || order_year.nulls_first == Some(true)
            || ![out_text, group_text, &order_text.expr]
                .iter()
                .all(|e| named(e, text_name, table))
            || ![out_year, group_year, &order_year.expr]
                .iter()
                .all(|e| named(e, year_name, table))
            || !named(super::route::sum_input(sum)?, amount_name, table)
        {
            return None;
        }
        let (revenue, expense) = binary(amount, BinaryOperator::Minus)?;
        let (price, reduction) = binary(revenue, BinaryOperator::Multiply)?;
        let (one, discount) = binary(reduction, BinaryOperator::Minus)?;
        let Expr::Value(Value::Number(unit, false)) = crate::bind::unparenthesized(one) else {
            return None;
        };
        let unit = unit.parse().ok()?;
        let (cost, quantity) = binary(expense, BinaryOperator::Multiply)?;
        Some(Self {
            sources: &select.from,
            text,
            date,
            price,
            discount,
            cost,
            quantity,
            unit_expr: one,
            unit,
            predicate: select.selection.as_ref()?,
        })
    }

    pub(super) fn bind(
        &self,
        view: &View<'_>,
        context: crate::context::EvalContext<'_>,
    ) -> Result<ProfitBinding> {
        let mut names = Vec::with_capacity(self.sources.len());
        let mut inputs = Vec::with_capacity(self.sources.len());
        for source in self.sources {
            let name = crate::schema::table_name(crate::sql::relation(source)?, context.database)?;
            let database = name.split_once('.').map_or(context.database, |(db, _)| db);
            if view.temporary(&name)?.is_some()
                || view.virtual_system_table(&name)?.is_some()
                || crate::views::definition(view, &name)?.is_some()
                || view.subscription(context.tenant, database)?.is_some()
            {
                return Ok(ProfitBinding::OtherRelation);
            }
            let Some((_, schema)) = view.column_table(&name)? else {
                return Ok(ProfitBinding::Unsupported);
            };
            names.push(name);
            inputs.push((source.relation.clone(), schema));
        }
        Ok(self
            .bind_slots(&names, &inputs)
            .map_or(ProfitBinding::Unsupported, |plan| {
                ProfitBinding::Bound(Box::new(plan))
            }))
    }

    fn bind_slots(&self, names: &[String], inputs: &[(TableFactor, Schema)]) -> Option<ProfitPlan> {
        let mut expressions = [
            self.text,
            self.date,
            self.price,
            self.discount,
            self.cost,
            self.quantity,
            self.predicate,
        ]
        .map(Clone::clone);
        let ranges = crate::join::bind_inner_slots(inputs, &mut expressions).ok()?;
        let [
            text_expr,
            date_expr,
            price_expr,
            discount_expr,
            cost_expr,
            quantity_expr,
            predicate,
        ] = &expressions;
        let [text, date, price, discount, cost, quantity] = [
            text_expr,
            date_expr,
            price_expr,
            discount_expr,
            cost_expr,
            quantity_expr,
        ]
        .map(|expr| column(expr, &ranges));
        let (text, date, price, discount, cost, quantity) =
            (text?, date?, price?, discount?, cost?, quantity?);
        let mut terms = Vec::new();
        conjuncts(predicate, &mut terms);
        let (patterns, predicates): (Vec<_>, Vec<_>) = terms
            .into_iter()
            .partition(|expr| matches!(expr, Expr::Like { .. }));
        let [
            Expr::Like {
                negated: false,
                any: false,
                expr: filter,
                pattern,
                escape_char: None,
            },
        ] = patterns.as_slice()
        else {
            return None;
        };
        let Expr::Value(Value::SingleQuotedString(pattern)) = pattern.as_ref() else {
            return None;
        };
        let filter = column(filter, &ranges)?;
        let kind = |column: Column| &inputs[column.relation].1.fields[column.column].kind;
        let (Kind::Char(max_chars) | Kind::Varchar(max_chars)) = kind(filter) else {
            return None;
        };
        if !crate::like::LikeProgram::can_push_down(pattern, *max_chars)
            || !kind(text).is_text()
            || *kind(date) != Kind::Date
        {
            return None;
        }
        let decimal = Kind::Decimal(15, 2);
        if [price, discount, cost, quantity]
            .into_iter()
            .any(|col| *kind(col) != decimal)
        {
            return None;
        }
        let (filtered, supplier_cost, fact, dated, label) = (
            filter.relation,
            cost.relation,
            price.relation,
            date.relation,
            text.relation,
        );
        if discount.relation != fact || quantity.relation != fact {
            return None;
        }
        let distinct = [filtered, supplier_cost, fact, dated, label];
        let lookup = (0..6).find(|relation| !distinct.contains(relation))?;
        let mut all = [filtered, supplier_cost, fact, dated, label, lookup];
        all.sort_unstable();
        if all != [0, 1, 2, 3, 4, 5] {
            return None;
        }

        let edges = equalities(
            inputs,
            &predicates.into_iter().cloned().collect::<Vec<_>>(),
            &ranges,
        )?;
        if edges.len() != 6 || edges.iter().any(|edge| edge.domain != Domain::Signed) {
            return None;
        }
        let (part_key, ps_part) = bridge(&edges, filtered, supplier_cost, fact)?;
        let only_edge = |build, probe| {
            let pairs = edges
                .iter()
                .filter_map(|edge| {
                    if edge.left.relation == build && edge.right.relation == probe {
                        Some((edge.left, edge.right))
                    } else if edge.right.relation == build && edge.left.relation == probe {
                        Some((edge.right, edge.left))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            match pairs.as_slice() {
                [pair] => Some(*pair),
                _ => None,
            }
        };
        let (part_check, line_part) = only_edge(filtered, fact)?;
        let (supp_key, line_supp) = only_edge(lookup, fact)?;
        let (line_order, order_key) = only_edge(fact, dated)?;
        let (nation_key, supplier_nation) = only_edge(label, lookup)?;
        let ps_edges = edges
            .iter()
            .filter_map(|edge| match (edge.left.relation, edge.right.relation) {
                (a, b) if a == supplier_cost && b == fact => Some((edge.left, edge.right)),
                (a, b) if a == fact && b == supplier_cost => Some((edge.right, edge.left)),
                _ => None,
            })
            .collect::<Vec<_>>();
        if part_key != part_check || !ps_edges.contains(&(ps_part, line_part)) {
            return None;
        }
        let ps_supp = ps_edges
            .iter()
            .find_map(|(ps, l)| (*ps != ps_part && *l == line_supp).then_some(*ps))?;
        if !kind(supplier_nation).is_integer()
            || *kind(supplier_nation) == Kind::Uint64
            || inputs[dated].1.primary != [order_key.column]
            || inputs[label].1.primary != [nation_key.column]
        {
            return None;
        }

        let leaf = |index: usize, columns: &[Column]| {
            let mut mask = vec![false; inputs[index].1.fields.len()];
            for col in columns {
                mask[col.column] = true;
            }
            Some(Leaf {
                name: names[index].clone(),
                mask: ColumnMask::new(mask).ok()?,
            })
        };
        let slot = |col: Column| u16::try_from(col.column).ok().map(SlotId);
        let key = |build: Column, probe: Column| {
            KeyLayout::bind(&[(
                slot(build)?,
                kind(build).clone(),
                slot(probe)?,
                kind(probe).clone(),
            )])
            .ok()
        };
        let key_on_gather = |build: u16, probe: Column| {
            KeyLayout::bind(&[(SlotId(build), Kind::Int, slot(probe)?, kind(probe).clone())]).ok()
        };
        let unit_minus = arithmetic_plan(
            &BinaryOperator::Minus,
            self.unit_expr,
            &Kind::Int,
            discount_expr,
            &decimal,
        )
        .ok()??;
        let revenue = arithmetic_plan(
            &BinaryOperator::Multiply,
            price_expr,
            &decimal,
            discount_expr,
            unit_minus.result(),
        )
        .ok()??;
        let expense = arithmetic_plan(
            &BinaryOperator::Multiply,
            cost_expr,
            &decimal,
            quantity_expr,
            &decimal,
        )
        .ok()??;
        let amount = arithmetic_plan(
            &BinaryOperator::Minus,
            price_expr,
            revenue.result(),
            cost_expr,
            expense.result(),
        )
        .ok()??;
        if *amount.result() != Kind::Decimal(38, 4) {
            return None;
        }
        Some(ProfitPlan {
            filtered: leaf(filtered, &[part_key, filter])?,
            bridge_payload: leaf(supplier_cost, &[ps_part, ps_supp, cost])?,
            lookup: leaf(lookup, &[supp_key, supplier_nation])?,
            fact: leaf(
                fact,
                &[line_part, line_supp, line_order, price, discount, quantity],
            )?,
            dated: leaf(dated, &[order_key, date])?,
            label: leaf(label, &[nation_key, text])?,
            j1: key(part_key, ps_part)?,
            j2: KeyLayout::bind(&[
                (
                    SlotId(0),
                    Kind::Int,
                    slot(line_part)?,
                    kind(line_part).clone(),
                ),
                (
                    SlotId(1),
                    Kind::Int,
                    slot(line_supp)?,
                    kind(line_supp).clone(),
                ),
            ])
            .ok()?,
            j3: key(supp_key, line_supp)?,
            j4: key_on_gather(0, order_key)?,
            j4_reverse: key(order_key, line_order)?,
            j5: key(nation_key, supplier_nation)?,
            filter: slot(filter)?,
            pattern: pattern.clone(),
            unit: self.unit,
            part_key: slot(part_key)?,
            ps_part: slot(ps_part)?,
            ps_supp: slot(ps_supp)?,
            cost: slot(cost)?,
            supplier_nation: slot(supplier_nation)?,
            line_part: slot(line_part)?,
            line_supp: slot(line_supp)?,
            line_order: slot(line_order)?,
            price: slot(price)?,
            discount: slot(discount)?,
            quantity: slot(quantity)?,
            date: slot(date)?,
            text: slot(text)?,
            unit_minus,
            revenue,
            expense,
            amount,
        })
    }
}

fn conjuncts<'a>(expr: &'a Expr, terms: &mut Vec<&'a Expr>) {
    if let Some((left, right)) = binary(expr, BinaryOperator::And) {
        conjuncts(left, terms);
        conjuncts(right, terms);
    } else {
        terms.push(crate::bind::unparenthesized(expr));
    }
}

pub(super) enum ProfitBinding {
    OtherRelation,
    Unsupported,
    Bound(Box<ProfitPlan>),
}

pub(super) struct Leaf {
    pub(super) name: String,
    pub(super) mask: ColumnMask,
}

pub(super) struct ProfitPlan {
    pub(super) filtered: Leaf,
    pub(super) bridge_payload: Leaf,
    pub(super) lookup: Leaf,
    pub(super) fact: Leaf,
    pub(super) dated: Leaf,
    pub(super) label: Leaf,
    pub(super) j1: KeyLayout,
    pub(super) j2: KeyLayout,
    pub(super) j3: KeyLayout,
    pub(super) j4: KeyLayout,
    pub(super) j4_reverse: KeyLayout,
    pub(super) j5: KeyLayout,
    pub(super) filter: SlotId,
    pub(super) pattern: String,
    pub(super) unit: u32,
    pub(super) part_key: SlotId,
    pub(super) ps_part: SlotId,
    pub(super) ps_supp: SlotId,
    pub(super) cost: SlotId,
    pub(super) supplier_nation: SlotId,
    pub(super) line_part: SlotId,
    pub(super) line_supp: SlotId,
    pub(super) line_order: SlotId,
    pub(super) price: SlotId,
    pub(super) discount: SlotId,
    pub(super) quantity: SlotId,
    pub(super) date: SlotId,
    pub(super) text: SlotId,
    pub(super) unit_minus: ArithmeticPlan,
    pub(super) revenue: ArithmeticPlan,
    pub(super) expense: ArithmeticPlan,
    pub(super) amount: ArithmeticPlan,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::ast::{SelectItem, SetExpr, Statement};

    #[test]
    fn w4_p1c3_bridge_requires_both_bound_equalities_and_same_domain() {
        let Statement::Query(query) =
            crate::sql::parse("SELECT a.id = c.id, b.id = c.id FROM t a, t b, t c").unwrap()
        else {
            panic!()
        };
        let SetExpr::Select(select) = *query.body else {
            panic!()
        };
        let mut schema = super::super::schema(vec![Kind::Int]);
        schema.fields[0].name = "id".into();
        let mut inputs = select
            .from
            .iter()
            .map(|source| (source.relation.clone(), schema.clone()))
            .collect::<Vec<_>>();
        let predicates = select
            .projection
            .iter()
            .map(|item| match item {
                SelectItem::UnnamedExpr(expr) => expr.clone(),
                _ => panic!(),
            })
            .collect::<Vec<_>>();
        let edges = bind_equalities(&inputs, &predicates).unwrap();
        assert_eq!(
            bridge(&edges, 0, 1, 2),
            Some((
                Column {
                    relation: 0,
                    column: 0
                },
                Column {
                    relation: 1,
                    column: 0
                }
            ))
        );
        assert!(
            bridge(
                &bind_equalities(&inputs, &predicates[..1]).unwrap(),
                0,
                1,
                2
            )
            .is_none()
        );
        assert!(
            bridge(
                &bind_equalities(&inputs, &predicates[1..]).unwrap(),
                0,
                1,
                2
            )
            .is_none()
        );
        inputs[1].1.fields[0].kind = Kind::Uint64;
        assert!(bind_equalities(&inputs, &predicates).is_none());
    }
}
