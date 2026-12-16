use std::{ops::ControlFlow, sync::atomic::AtomicBool};

use sqlparser::ast::{Expr, Ident, Query, SetExpr, Value, VisitMut, VisitorMut};

use super::{
    SharedCompile,
    aggregate::AGG_SLOT_PREFIX,
    expr::placeholder_index,
    select::{ParsedSelect, ParsedSource, parse_select_inputs},
    subquery::{ScopeLookup, SubqueryScope, compute_ranges_and_info, resolve_in_scope},
};
use crate::{context::EvalContext, storage::View, types::Result};

const PROJECTION_PREFIX: &str = "__mors_group_projection_";

pub(super) fn projection_ref(index: usize) -> Expr {
    reference(PROJECTION_PREFIX, index)
}

fn reference(prefix: &str, index: usize) -> Expr {
    Expr::Value(Value::Placeholder(format!("{prefix}{index}")))
}

pub(super) fn bind_references<'a>(
    keys: &[Expr],
    projection_groups: &[Option<usize>],
    input_projections: &[Expr],
    expressions: impl IntoIterator<Item = &'a mut Expr>,
    parsed: &ParsedSelect<'_>,
    scope: &SubqueryScope<'_>,
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }

    let root = Columns::new(parsed);
    let mut binder = IdentityBinder {
        shared: SharedCompile {
            check_stored_prepare: scope.shared.check_stored_prepare,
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
        // Alias/ordinal references below preserve the exact projection even
        // when other independent expressions contain another volatile call.
        if !crate::expr::contains_sleep(key) {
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
    ranges: Vec<std::ops::Range<usize>>,
    merged: &'a std::collections::HashMap<String, Expr>,
}

impl<'a> Columns<'a> {
    fn new(parsed: &'a ParsedSelect<'_>) -> Self {
        let (ranges, _) = compute_ranges_and_info(&parsed.inputs);
        Self {
            inputs: &parsed.inputs,
            ranges,
            merged: &parsed.merged_using_exprs,
        }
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
                let (qualifier, column) = match expr {
                    Expr::Identifier(id) if !crate::bind::is_unquoted_variable(id) => (None, &*id),
                    Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                        let [qualifier, column] = parts.as_slice() else {
                            unreachable!()
                        };
                        (Some(qualifier), column)
                    }
                    _ => return ControlFlow::Continue(()),
                };
                for (index, columns) in self.scopes.iter().enumerate().rev() {
                    let depth = self.depth_offset + self.scopes.len() - 1 - index;
                    if qualifier.is_none()
                        && let Some(merged) = columns.merged.get(&column.value.to_ascii_lowercase())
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
                    match resolve_in_scope(qualifier, column, columns.inputs, &columns.ranges) {
                        ScopeLookup::Found(slot) => {
                            // This identifier only exists in the comparison
                            // tree. Slot offsets distinguish relation instances.
                            *expr = Expr::Identifier(Ident::new(format!("\0{depth}:{slot}")));
                            break;
                        }
                        ScopeLookup::AmbiguousOrMissingInScope => break,
                        ScopeLookup::NotFound => {}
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
        let input = Columns::new(&parsed);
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
