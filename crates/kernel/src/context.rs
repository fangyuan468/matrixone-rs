//! Session state needed while evaluating a statement.

use crate::types::{Cell, Result, Row, Schema};
use sqlparser::ast::Query;
use std::rc::Rc;

pub(crate) trait Subqueries {
    fn schema(&self, query: &Query) -> Result<Schema>;
    fn rows(&self, query: &Query) -> Result<Rc<Vec<Row>>>;
    fn exists(&self, query: &Query) -> Result<bool>;
    fn in_subquery(&self, query: &Query, values: &[Cell], negated: bool) -> Result<Cell>;
}

#[derive(Clone, Copy)]
pub(crate) struct EvalContext<'a> {
    pub database: &'a str,
    pub current_role: &'a str,
    pub tenant: u64,
    pub last_insert_id: u64,
    pub autocommit: bool,
    pub privilege_cache_enabled: bool,
    pub privilege_cache_global: bool,
    pub view_security_invoker: bool,
    pub time_zone: &'a crate::time_zone::TimeZone,
    pub block_encryption_mode: &'a str,
    pub user_variables: Option<&'a std::collections::BTreeMap<String, crate::types::Cell>>,
    pub statement_time: std::time::SystemTime,
    pub password_policy: crate::password_policy::Policy,
    // The supported fixed SQL mode raises division-by-zero errors during DML.
    pub division_by_zero_is_error: bool,
    pub cancel: &'a std::sync::atomic::AtomicBool,
    pub like_patterns: &'a crate::like::Patterns,
    pub regexp_patterns: &'a crate::regexp::Patterns,
    pub subqueries: Option<&'a dyn Subqueries>,
    // Applies only to the current SELECT, never to its derived/view sources.
    pub exists_only: bool,
}
