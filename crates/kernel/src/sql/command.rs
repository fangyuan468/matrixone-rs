use crate::types::*;
use sqlparser::ast::*;
use sqlparser::tokenizer::Location;
use std::collections::BTreeMap;
use std::ops::ControlFlow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RankMode {
    Default,
    Pre,
    Post,
    Force,
}

/// Statement-local options which sqlparser cannot represent on Query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedQueryMeta {
    pub(super) ranks: BTreeMap<Location, RankMode>,
}

impl ParsedQueryMeta {
    pub(crate) fn rank(&self, query: &Query) -> Option<RankMode> {
        let SetExpr::Select(select) = query.body.as_ref() else {
            return None;
        };
        self.ranks.get(&select.select_token.0.span.start).copied()
    }

    // sqlparser intentionally ignores token locations for Query equality.
    // Equal syntax can yield different candidates under different rank modes.
    pub(crate) fn same_plan(&self, left: &Query, right: &Query) -> bool {
        if left != right {
            return false;
        }
        if self.ranks.is_empty() {
            return true;
        }
        struct Modes<'a>(&'a ParsedQueryMeta, Vec<Option<RankMode>>);
        impl Visitor for Modes<'_> {
            type Break = ();
            fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
                self.1.push(self.0.rank(query));
                ControlFlow::Continue(())
            }
        }
        let modes = |query: &Query| {
            let mut modes = Modes(self, Vec::new());
            let _ = query.visit(&mut modes);
            modes.1
        };
        modes(left) == modes(right)
    }
}

pub(crate) struct SelectInput<'a> {
    pub query: &'a Query,
    pub meta: ParsedQueryMeta,
}

impl<'a> SelectInput<'a> {
    pub(crate) fn plain(query: &'a Query) -> Self {
        Self {
            query,
            meta: ParsedQueryMeta::default(),
        }
    }
}

pub(crate) enum AlterOperation {
    AddColumn(Box<Field>, Option<MySQLColumnPosition>),
    ModifyColumn {
        column: String,
        field: Box<Field>,
        position: Option<MySQLColumnPosition>,
        primary: bool,
        default_null: bool,
        indexes: Vec<Index>,
    },
    AddPrimary(Vec<String>),
    DropPrimary,
    AddForeignKey(TableConstraint),
    DropForeignKey(String),
    DropColumn(String),
    DropIndex(String),
    RenameColumn(String, String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SnapshotTarget {
    Account(String),
    Cluster,
    Database(String),
    Table { database: String, table: String },
}

#[derive(Clone, Copy)]
pub(crate) enum BranchConflict {
    Fail,
    Skip,
    Accept,
}

#[derive(Clone, Copy)]
pub(crate) enum BranchOutput {
    Rows,
    Limit(usize),
    Count,
    Summary,
}

pub(crate) struct BranchRelation {
    pub database: Option<String>,
    pub name: String,
    pub snapshot: Option<String>,
}

impl BranchRelation {
    pub(crate) fn qualified_name(&self, current_database: &str) -> Result<String> {
        let database = self.database.as_deref().unwrap_or(current_database);
        if database.is_empty() {
            return Err(Error::new(1046, "3D000", "No database selected"));
        }
        Ok(format!("{database}.{}", self.name))
    }
}

pub(crate) enum Command {
    Begin(TransactionAccessMode),
    Commit,
    Rollback,
    Savepoint(String),
    ReleaseSavepoint(String),
    RollbackTo(String),
    SetAutocommit(bool),
    Use(String),
    Show(bool, Option<String>, Option<ShowStatementFilter>),
    ExplainTable(ObjectName),
    ExplainSelect(Query, usize, bool),
    Describe(ObjectName, bool),
    ShowCreate(ObjectName, Option<String>),
    ShowIndex(ObjectName),
    // Wide AUTO_INCREMENT starts cannot fit sqlparser's u32 option field.
    Create(
        Box<CreateTable>,
        Vec<IndexOptions>,
        Option<Schema>,
        Option<u64>,
        usize,
    ),
    CreateIndex(ObjectName, String, Vec<String>, bool, IndexOptions),
    DropIndex(ObjectName, String, bool),
    Alter(ObjectName, Vec<AlterOperation>),
    CreateView(ObjectName, Query, String),
    CreateDatabase(String, bool, Option<String>),
    DropDatabase(String, bool),
    MergeDataBranch {
        source: String,
        target: String,
        conflict: BranchConflict,
    },
    DiffDataBranch {
        source: BranchRelation,
        target: BranchRelation,
        columns: Option<Vec<String>>,
        output: BranchOutput,
    },
    CreateDataBranch {
        target: String,
        source: BranchRelation,
    },
    CreateSnapshot {
        name: String,
        target: SnapshotTarget,
        if_not_exists: bool,
    },
    DropSnapshot {
        name: String,
        if_exists: bool,
    },
    ShowSnapshots,
    ShowPitr(Option<Expr>),
    RestoreAccount {
        account: String,
        to_account: Option<String>,
        snapshot: String,
    },
    RestoreDatabase {
        account: String,
        database: String,
        snapshot: String,
    },
    RestoreTable {
        account: String,
        database: String,
        table: String,
        snapshot: String,
    },
    RestoreCluster {
        snapshot: String,
    },
    Drop(ObjectName, bool),
    DropMany(Vec<ObjectName>, bool),
    DropView(ObjectName, bool),
    Truncate(ObjectName),
    Load(crate::load::LoadData),
    Insert(Insert, usize),
    Update(Box<Statement>, Option<Box<Expr>>, Vec<OrderByExpr>, usize),
    Delete(Delete, usize),
    Select(Query, usize, ParsedQueryMeta),
}
impl Command {
    pub(crate) fn parameters(&self) -> usize {
        match self {
            Self::Create(_, _, _, _, n)
            | Self::Insert(_, n)
            | Self::Update(_, _, _, n)
            | Self::Delete(_, n)
            | Self::Select(_, n, _)
            | Self::ExplainSelect(_, n, _) => *n,
            _ => 0,
        }
    }
}

pub(crate) fn empty_select() -> Select {
    Select {
        select_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        distinct: None,
        top: None,
        top_before_distinct: false,
        projection: Vec::new(),
        into: None,
        from: Vec::new(),
        lateral_views: Vec::new(),
        prewhere: None,
        selection: None,
        group_by: GroupByExpr::Expressions(Vec::new(), Vec::new()),
        cluster_by: Vec::new(),
        distribute_by: Vec::new(),
        sort_by: Vec::new(),
        having: None,
        named_window: Vec::new(),
        qualify: None,
        window_before_qualify: false,
        value_table_mode: None,
        connect_by: None,
    }
}

pub(crate) fn bare_query(body: SetExpr) -> Query {
    if let SetExpr::Query(query) = body {
        return *query;
    }
    Query {
        with: None,
        body: Box::new(body),
        order_by: None,
        limit: None,
        limit_by: Vec::new(),
        offset: None,
        fetch: None,
        locks: Vec::new(),
        for_clause: None,
        settings: None,
        format_clause: None,
    }
}
