//! Bound data shared by logical planning and execution. None of these
//! descriptors opens a reader, allocates a result cache or runs an operator.
use super::{
    expression::BoundExpr,
    set::SetCast,
    subquery::{PrefixProbe, RangeKey, SubqueryBinding},
};
use crate::types::{Cell, Kind, Schema};

pub(super) enum AggregateSpec {
    CountAll,
    Count(BoundExpr),
    CountDistinct(BoundExpr),
    Sum {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Avg {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Min(BoundExpr),
    Max(BoundExpr),
    Median {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Bitwise {
        expr: BoundExpr,
        op: crate::aggregate::bitwise::Bitwise,
    },
    Statistic {
        expr: BoundExpr,
        kind: Kind,
        stat: crate::aggregate::statistics::Statistic,
        distinct: bool,
    },
    AnyValue(BoundExpr),
    GroupConcat {
        exprs: Vec<BoundExpr>,
        separator: String,
        distinct: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) enum JoinOutputSlot {
    Probe(usize),
    Build(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
}

impl JoinType {
    pub(super) fn emits_unmatched(self) -> bool {
        matches!(self, Self::Left | Self::Full | Self::Anti)
    }

    pub(super) fn emits_unmatched_build(self) -> bool {
        matches!(self, Self::Right | Self::Full)
    }

    pub(super) fn drops_empty_build(self) -> bool {
        matches!(self, Self::Inner | Self::Semi | Self::Right)
    }

    pub(super) fn is_semi_or_anti(self) -> bool {
        matches!(self, Self::Semi | Self::Anti)
    }
}

pub(super) enum ScanLookup {
    PrimaryPrefix(Vec<Cell>),
    SecondaryIndex {
        index: Box<crate::types::Index>,
        values: Vec<Cell>,
        sorted_int_pk: bool,
    },
}

#[derive(Clone)]
pub(super) struct RuntimeTarget {
    pub(super) scan_id: usize,
    pub(super) column: usize,
    pub(super) kind: Kind,
}

pub(super) struct SetBranch<P> {
    pub(super) plan: P,
    pub(super) casts: Vec<SetCast>,
}

impl<P> SetBranch<P> {
    pub(super) fn is_passthrough(&self) -> bool {
        self.casts
            .iter()
            .all(|cast| cast.source == cast.target && cast.exact_literal.is_none())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetOperator {
    Union,
    Except,
    Intersect,
}

pub(super) struct Set<P> {
    pub(super) operator: SetOperator,
    pub(super) all: bool,
    pub(super) left: SetBranch<P>,
    pub(super) right: SetBranch<P>,
    pub(super) schema: Schema,
}

pub(super) struct Subquery<P, B> {
    pub(super) plan: P,
    pub(super) binding: SubqueryBinding,
    pub(super) shared: Option<B>,
    pub(super) dependent: Option<Box<Dependent<P>>>,
}

pub(super) struct Dependent<P> {
    pub(super) reuse_slot: Option<usize>,
    // Index of the other consumer and index of the wider physical source.
    pub(super) candidate_peer: Option<(usize, usize)>,
    pub(super) charge_scans: bool,
    pub(super) reuse_partitions: bool,
    pub(super) check_scalar_before_case: bool,
    pub(super) limit_zero: bool,
    pub(super) right: P,
    pub(super) schema: Schema,
    pub(super) equality: Vec<(usize, usize)>,
    pub(super) range: Option<RangeKey>,
    pub(super) prefix: Option<PrefixProbe>,
}

pub(super) enum SeriesArgument {
    Column(crate::batch::SlotId),
    Constant(Option<i64>),
}

pub(super) enum ApplySource {
    IntegerSeries(Vec<SeriesArgument>),
    Function(crate::series::BoundSource),
}
