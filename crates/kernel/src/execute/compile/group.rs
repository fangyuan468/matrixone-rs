use std::{ops::ControlFlow, sync::atomic::AtomicBool};

use sqlparser::ast::{Expr, Ident, Query, SetExpr, TableFactor, Value, VisitMut, VisitorMut};

use super::{
    SharedCompile,
    aggregate::AGG_SLOT_PREFIX,
    expr::{comparison_constant, placeholder_index},
    source::{ParsedSelect, ParsedSource, parse_select_inputs},
    subquery::{SubqueryScope, compute_ranges_and_info, resolve_in_scope},
};
use crate::{
    bind::columns::{ColumnLookup, column_reference},
    context::EvalContext,
    storage::View,
    types::Result,
};

use super::logical::GROUP_PROJECTION_PREFIX as PROJECTION_PREFIX;

pub(super) fn projection_ref(index: usize) -> Expr {
    reference(PROJECTION_PREFIX, index)
}

fn reference(prefix: &str, index: usize) -> Expr {
    Expr::Value(Value::Placeholder(format!("{prefix}{index}")))
}

pub(super) fn bind_references<'a>(
    keys: &[Expr],
    explicit_key: &[bool],
    projection_groups: &[Option<usize>],
    input_projections: &[Expr],
    expressions: impl IntoIterator<Item = &'a mut Expr>,
    parsed: &ParsedSelect<'_>,
    scope: &SubqueryScope<'_>,
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }

    let root = Columns::new(parsed, scope.context.database);
    let mut binder = IdentityBinder {
        shared: SharedCompile {
            check_stored_prepare: scope.shared.check_stored_prepare,
            bind_without_outer: scope.shared.bind_without_outer,
            ..SharedCompile::default()
        },
        view: scope.view,
        context: EvalContext {
            binding_only: true,
            lock_trace: None,
            ..scope.context
        },
        cancel: scope.cancel,
    };
    let mut identities = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        // An expression in GROUP BY can be referenced by repeating it.
        // For a volatile key selected by alias or ordinal, only references to
        // that particular projection share its evaluation.
        if explicit_key[index] || !crate::expr::contains_volatile_scalar(key) {
            identities.push((index, binder.identity(key, &[&root])?));
        }
    }

    let mut bind = References {
        identities: &identities,
        binder: &mut binder,
        root: &root,
        projection_groups,
        input_projections,
        query_depth: 0,
        aggregate_depth: 0,
    };
    for expr in expressions {
        if let ControlFlow::Break(error) = expr.visit(&mut bind) {
            return Err(error);
        }
    }
    Ok(())
}

struct References<'a, 'b> {
    identities: &'a [(usize, Expr)],
    binder: &'a mut IdentityBinder<'b>,
    root: &'a Columns<'a>,
    projection_groups: &'a [Option<usize>],
    input_projections: &'a [Expr],
    query_depth: usize,
    aggregate_depth: usize,
}

impl VisitorMut for References<'_, '_> {
    type Break = crate::types::Error;

    fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
        self.query_depth += 1;
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
        self.query_depth -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
        if self.query_depth != 0 {
            return ControlFlow::Continue(());
        }
        if let Some(projection) = placeholder_index(expr, PROJECTION_PREFIX) {
            if self.aggregate_depth == 0 {
                let group = self.projection_groups[projection].expect("bound group projection");
                *expr = reference(AGG_SLOT_PREFIX, group);
                return ControlFlow::Continue(());
            }
            *expr = self.input_projections[projection].clone();
        }
        if crate::aggregate::core::aggregate(expr) {
            self.aggregate_depth += 1;
        } else if self.aggregate_depth == 0
            && (self.identities.iter().any(|(_, key)| same_root(key, expr))
                || !self.root.merged.is_empty()
                    && matches!(crate::bind::unparenthesized(expr), Expr::Identifier(_)))
        {
            let identity = match self.binder.identity(expr, &[self.root]) {
                Ok(identity) => identity,
                Err(error) => return ControlFlow::Break(error),
            };
            if let Some((index, _)) = self.identities.iter().find(|(_, key)| key == &identity) {
                *expr = reference(AGG_SLOT_PREFIX, *index);
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
        if self.query_depth == 0 && crate::aggregate::core::aggregate(expr) {
            self.aggregate_depth -= 1;
        }
        ControlFlow::Continue(())
    }
}

fn same_root(key: &Expr, candidate: &Expr) -> bool {
    let candidate = crate::bind::unparenthesized(candidate);
    matches!(key, Expr::Identifier(_)) && matches!(candidate, Expr::CompoundIdentifier(_))
        || std::mem::discriminant(key) == std::mem::discriminant(candidate)
}

struct Columns<'a> {
    inputs: &'a [ParsedSource],
    database: &'a str,
    ranges: Vec<std::ops::Range<usize>>,
    merged: &'a std::collections::HashMap<String, Expr>,
}

impl<'a> Columns<'a> {
    fn new(parsed: &'a ParsedSelect<'_>, database: &'a str) -> Self {
        let (ranges, _) = compute_ranges_and_info(&parsed.inputs);
        Self {
            inputs: &parsed.inputs,
            database,
            ranges,
            merged: &parsed.merged_using_exprs,
        }
    }

    fn source_database(&self, relation: usize) -> &str {
        if let TableFactor::Table { name, .. } = &self.inputs[relation].binding_factor
            && let [database, _] = name.0.as_slice()
        {
            return &database.value;
        }
        self.database
    }
}

struct IdentityBinder<'a> {
    shared: SharedCompile,
    view: &'a View<'a>,
    context: EvalContext<'a>,
    cancel: &'a AtomicBool,
}

impl IdentityBinder<'_> {
    fn identity(&mut self, expr: &Expr, scopes: &[&Columns<'_>]) -> Result<Expr> {
        let mut expr = expr.clone();
        self.normalize(&mut expr, scopes, 0)?;
        Ok(expr)
    }

    fn normalize(
        &mut self,
        node: &mut impl VisitMut,
        scopes: &[&Columns<'_>],
        depth_offset: usize,
    ) -> Result<()> {
        struct Bind<'a, 'b, 'c> {
            binder: &'a mut IdentityBinder<'b>,
            scopes: &'a [&'c Columns<'c>],
            depth_offset: usize,
            query_depth: usize,
        }
        impl VisitorMut for Bind<'_, '_, '_> {
            type Break = crate::types::Error;

            fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
                if self.query_depth == 0
                    && let Err(error) = self.binder.normalize_query(query, self.scopes)
                {
                    return ControlFlow::Break(error);
                }
                self.query_depth += 1;
                ControlFlow::Continue(())
            }

            fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
                self.query_depth -= 1;
                ControlFlow::Continue(())
            }

            fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
                if self.query_depth != 0 {
                    return ControlFlow::Continue(());
                }
                while let Expr::Nested(inner) = expr {
                    *expr = std::mem::replace(inner.as_mut(), Expr::Value(Value::Null));
                }
                // Compare the result of the largest eligible subtree while
                // its original operand syntax is still available to the binder.
                if let Some(literal) = comparison_constant(expr, self.binder.context) {
                    *expr = literal;
                    return ControlFlow::Continue(());
                }
                let Some(reference) = column_reference(expr) else {
                    return ControlFlow::Continue(());
                };
                for (index, columns) in self.scopes.iter().enumerate().rev() {
                    let depth = self.depth_offset + self.scopes.len() - 1 - index;
                    if reference.qualifier.is_none()
                        && let Some(merged) = columns
                            .merged
                            .get(&reference.column.value.to_ascii_lowercase())
                    {
                        let mut replacement = merged.clone();
                        if let Err(error) =
                            self.binder
                                .normalize(&mut replacement, &self.scopes[..=index], depth)
                        {
                            return ControlFlow::Break(error);
                        }
                        *expr = replacement;
                        break;
                    }
                    match resolve_in_scope(
                        reference.qualifier,
                        reference.column,
                        columns.inputs,
                        &columns.ranges,
                    ) {
                        ColumnLookup::Found { slot, relation } => {
                            if let Some(database) = reference.database
                                && !crate::schema::name_eq(
                                    &database.value,
                                    columns.source_database(relation),
                                )
                            {
                                // Keep the original spelling for the existing
                                // execution binder and its qualifier diagnostics.
                                break;
                            }
                            // This identifier only exists in the comparison
                            // tree. Slot offsets distinguish relation instances.
                            *expr = Expr::Identifier(Ident::new(format!("\0{depth}:{slot}")));
                            break;
                        }
                        ColumnLookup::MissingInRelation if self.scopes.len() > 1 => {
                            return ControlFlow::Break(crate::types::Error::new(
                                20301,
                                "HY000",
                                format!(
                                    "invalid input: column {} does not exist",
                                    reference.column.value
                                ),
                            ));
                        }
                        ColumnLookup::Ambiguous | ColumnLookup::MissingInRelation => break,
                        // Independent binding is speculative. Only diagnose a
                        // missing qualifier after visiting the full scope chain.
                        ColumnLookup::NotFound
                            if index == 0
                                && self.scopes.len() > 1
                                && !self.binder.shared.bind_without_outer
                                && self.binder.context.outer.is_none()
                                && let Some(name) = reference.qualifier =>
                        {
                            return ControlFlow::Break(crate::bind::missing_table_qualifier(
                                &name.value,
                            ));
                        }
                        ColumnLookup::NotFound => {}
                    }
                }
                ControlFlow::Continue(())
            }
        }
        match node.visit(&mut Bind {
            binder: self,
            scopes,
            depth_offset,
            query_depth: 0,
        }) {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(error) => Err(error),
        }
    }

    fn normalize_query(&mut self, query: &mut Query, outer: &[&Columns<'_>]) -> Result<()> {
        if query.with.is_some() {
            return Ok(());
        }
        match query.body.as_mut() {
            SetExpr::SetOperation { left, right, .. } => {
                for branch in [left, right] {
                    let mut input = crate::sql::bare_query(branch.as_ref().clone());
                    self.normalize_query(&mut input, outer)?;
                    *branch.as_mut() = *input.body;
                }
                return Ok(());
            }
            SetExpr::Query(inner) => return self.normalize_query(inner, outer),
            SetExpr::Select(_) => {}
            _ => return Ok(()),
        }

        let mut sources = query.clone();
        sources.limit = None;
        sources.offset = None;
        if let Some(bindings) = self.context.group_bindings {
            crate::sql::materialize_group_parameters(&mut sources, bindings);
        }
        let Some(parsed) = parse_select_inputs(
            &sources,
            &mut self.shared,
            self.view,
            self.context,
            self.cancel,
        )?
        else {
            return Ok(());
        };
        let input = Columns::new(&parsed, self.context.database);
        let mut scopes = outer.to_vec();
        scopes.push(&input);
        let SetExpr::Select(select) = query.body.as_mut() else {
            unreachable!()
        };
        // SELECT and WHERE read the input scope. Leave post-aggregate
        // clauses and JOIN ON for their own alias and visibility rules.
        self.normalize(&mut select.projection, &scopes, 0)?;
        self.normalize(&mut select.selection, &scopes, 0)
    }
}
