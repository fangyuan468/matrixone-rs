//! Physical generation starts only after all scopes have been bound. Shared
//! definitions are ordered by dependency (a child is bound before its parent).
use super::{
    BoundStatement, SharedCompile,
    logical::{BoundJoin, BoundQuery, BoundScan, BoundSubquery, JoinCondition, LogicalPlan},
};
use crate::{
    context::EvalContext,
    execute::{
        RowSlot,
        join::KeyLayout,
        physical::{
            ApplyOp, DependentPlan, DerivedOp, FilterOp, HashAggregateOp, HashJoinOp, LimitOp,
            NestedLoopJoinOp, PhysicalOp, PhysicalPlan, ProjectOp, ScanOp, SetBranch, SetOp,
            SharedBuild, SortOp, SpoolNode, SubqueryPlan, TableFunctionOp, WindowOp,
        },
        plan,
    },
    storage::{View, column_engine_read::ColumnMask},
    types::{Result, Schema, bad},
};
use sqlparser::ast::Expr;
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
};

#[cfg(test)]
thread_local! {
    pub(in crate::execute) static TEST_LOWERED: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
}

#[derive(Default)]
pub(super) struct Generator {
    spools: Vec<Arc<SpoolNode>>,
    builds: HashMap<usize, Arc<SharedBuild>>,
}

impl BoundStatement {
    pub(in crate::execute) fn lower(self) -> Result<PhysicalPlan> {
        Generator::new(self.spools)?.query(self.query)
    }
}

pub(in crate::execute) fn bind_subquery_for_row(
    expression: Expr,
    outer: Option<&Schema>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<(SubqueryPlan, Vec<RowSlot>)>> {
    let mut shared = SharedCompile::default();
    let Some((bound, slots)) =
        super::subquery::bind_row(expression, outer, view, context, cancel, &mut shared)?
    else {
        return Ok(None);
    };
    let mut generator = Generator::new(shared.into_spools())?;
    Ok(Some((generator.subquery(bound)?, slots)))
}

impl Generator {
    fn new(definitions: Vec<(BoundQuery, Schema)>) -> Result<Self> {
        let mut generator = Self::default();
        for (definition, schema) in definitions {
            let plan = generator.query(definition)?;
            generator
                .spools
                .push(Arc::new(SpoolNode::new(plan, schema)));
        }
        Ok(generator)
    }

    fn query(&mut self, query: BoundQuery) -> Result<PhysicalPlan> {
        #[cfg(test)]
        TEST_LOWERED.set(TEST_LOWERED.get() + 1);
        Ok(PhysicalPlan {
            root: self.operator(query.root)?,
            output_width: query.output_width,
            subqueries: query
                .subqueries
                .into_iter()
                .map(|sub| self.subquery(sub))
                .collect::<Result<_>>()?,
            division_by_zero_is_error: query.division_by_zero_is_error,
        })
    }

    fn subquery(&mut self, sub: BoundSubquery) -> Result<SubqueryPlan> {
        let dependent = if let Some(d) = sub.dependent {
            Some(Box::new(DependentPlan {
                reuse_slot: d.reuse_slot,
                candidate_peer: d.candidate_peer,
                charge_scans: d.charge_scans,
                reuse_partitions: d.reuse_partitions,
                check_scalar_before_case: d.check_scalar_before_case,
                limit_zero: d.limit_zero,
                right: self.query(d.right)?,
                schema: d.schema,
                equality: d.equality,
                range: d.range,
                prefix: d.prefix,
            }))
        } else {
            None
        };
        Ok(SubqueryPlan {
            plan: self.query(sub.plan)?,
            binding: sub.binding,
            shared: sub
                .shared
                .map(|id| self.builds.entry(id).or_default().clone()),
            dependent,
        })
    }

    fn branch(&mut self, branch: plan::SetBranch<BoundQuery>) -> Result<SetBranch> {
        Ok(SetBranch {
            plan: self.query(branch.plan)?,
            casts: branch.casts,
        })
    }

    fn scan(scan: BoundScan) -> Result<ScanOp> {
        let width = scan.schema.fields.len();
        let mut early = scan
            .predicate
            .as_ref()
            .map_or_else(|| vec![false; width], |p| p.columns.clone());
        if early.len() != width || scan.columns.iter().any(|&c| c >= width) {
            return Err(bad("invalid bound scan column"));
        }
        let split =
            scan.predicate.is_some() || scan.columns.iter().any(|c| scan.join_keys.contains(c));
        let mut late = vec![false; width];
        let mut output_sources = Vec::with_capacity(scan.columns.len());
        for column in scan.columns {
            let read_late = split && !early[column] && !scan.join_keys.contains(&column);
            if read_late {
                late[column] = true;
            } else {
                early[column] = true;
            }
            output_sources.push((read_late, column));
        }
        Ok(ScanOp {
            scan_id: scan.scan_id,
            table: scan.table,
            schema: scan.schema,
            early: ColumnMask::new(early)?,
            late: late
                .contains(&true)
                .then(|| ColumnMask::new(late))
                .transpose()?,
            predicate: scan.predicate,
            prune: scan.prune,
            output_sources,
            lookup: scan.lookup,
            ivfflat_query: scan.ivfflat_query,
            fulltext_filter: scan.fulltext_filter,
            include_row_key: scan.include_row_key,
        })
    }

    fn join(&mut self, join: BoundJoin) -> Result<PhysicalOp> {
        let BoundJoin {
            join_type,
            build,
            probe,
            condition,
            build_projected,
            probe_schema,
            output_sources,
            output_schema,
            residual,
            residual_sources,
            residual_schema,
        } = join;
        let build = Box::new(self.operator(build)?);
        let probe = Box::new(self.operator(probe)?);
        Ok(match condition {
            JoinCondition::Equi {
                keys,
                runtime_targets,
                probe_runtime_targets,
            } => PhysicalOp::HashJoin(Box::new(HashJoinOp {
                join_type,
                build,
                probe,
                layout: KeyLayout::bind(&keys)?,
                build_projected,
                probe_schema,
                output_sources,
                output_schema,
                residual,
                residual_sources,
                residual_schema,
                runtime_targets,
                probe_runtime_targets,
            })),
            JoinCondition::Other { build_schema } => {
                PhysicalOp::NestedLoopJoin(Box::new(NestedLoopJoinOp {
                    join_type,
                    build,
                    probe,
                    build_projected,
                    build_schema,
                    probe_schema,
                    output_sources,
                    output_schema,
                    condition: residual,
                    condition_sources: residual_sources,
                    condition_schema: residual_schema,
                }))
            }
        })
    }

    pub(super) fn operator(&mut self, node: LogicalPlan) -> Result<PhysicalOp> {
        use LogicalPlan as L;
        Ok(match node {
            L::OneRow => PhysicalOp::OneRow,
            L::CandidateInput => PhysicalOp::CandidateInput,
            L::Scan(scan) => PhysicalOp::ColumnScan(Box::new(Self::scan(*scan)?)),
            L::TableFunction {
                source,
                label,
                schema,
            } => PhysicalOp::TableFunction(Box::new(TableFunctionOp {
                source: *source,
                label,
                schema,
            })),
            L::Derived(derived) => PhysicalOp::Derived(Box::new(DerivedOp {
                #[cfg(test)]
                trace: derived.trace,
                plan: self.query(derived.plan)?,
                identity_schema: derived.identity_schema,
                view_scope: derived.view_scope,
            })),
            L::Spool(reference) => PhysicalOp::Spool(
                self.spools
                    .get(reference.id)
                    .ok_or_else(|| bad("missing spool definition"))?
                    .clone(),
            ),
            L::Set(set) => PhysicalOp::Set(Box::new(SetOp {
                operator: set.operator,
                all: set.all,
                schema: set.schema,
                left: self.branch(set.left)?,
                right: self.branch(set.right)?,
            })),
            L::Join(join) => self.join(*join)?,
            L::Window {
                input,
                plan,
                output_schema,
            } => PhysicalOp::Window(Box::new(WindowOp {
                input: Box::new(self.operator(*input)?),
                plan: *plan,
                output_schema,
            })),
            L::Apply {
                input,
                source,
                left_schema,
                output_schema,
            } => PhysicalOp::Apply(Box::new(ApplyOp {
                input: Box::new(self.operator(*input)?),
                source,
                left_schema: *left_schema,
                output_schema,
            })),
            L::Filter { input, predicate } => PhysicalOp::Filter(FilterOp {
                input: Box::new(self.operator(*input)?),
                predicate,
            }),
            L::Aggregate {
                input,
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            } => PhysicalOp::HashAggregate(HashAggregateOp {
                input: Box::new(self.operator(*input)?),
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            }),
            L::Project {
                input,
                exprs,
                output_schema,
                split_count,
            } => PhysicalOp::Project(ProjectOp {
                input: Box::new(self.operator(*input)?),
                exprs,
                output_schema,
                split_count,
            }),
            L::Sort {
                input,
                keys,
                limit,
                offset,
                output_schema,
            } => PhysicalOp::Sort(SortOp {
                input: Box::new(self.operator(*input)?),
                keys,
                limit,
                offset,
                output_schema,
            }),
            L::Limit {
                input,
                limit,
                offset,
            } => PhysicalOp::Limit(LimitOp {
                input: Box::new(self.operator(*input)?),
                limit,
                offset,
            }),
        })
    }
}
