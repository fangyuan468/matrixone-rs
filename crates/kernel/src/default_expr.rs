//! DDL-time folding for deterministic arithmetic column defaults.

use crate::{
    context::EvalContext,
    schema::{coerce, deferred_default},
    types::{Cell, ColumnDefault, Field, Result, Schema},
};
use sqlparser::ast::{ColumnDef, ColumnOption, CreateTable, Expr};
use std::sync::atomic::AtomicBool;

fn default_expression(column: &ColumnDef) -> Option<&Expr> {
    column
        .options
        .iter()
        .find_map(|option| match &option.option {
            ColumnOption::Default(expr) => Some(expr),
            _ => None,
        })
}

fn evaluate(expr: &Expr) -> Result<Cell> {
    let time_zone = crate::time_zone::TimeZone::utc();
    let cancel = AtomicBool::new(false);
    let like_patterns = crate::like::Patterns::default();
    let regexp_patterns = crate::regexp::Patterns::default();
    let evaluation_cache = crate::context::EvaluationCache::default();
    crate::expr::eval(
        expr,
        None,
        &[],
        EvalContext {
            database: "",
            current_role: "",
            tenant: 0,
            last_insert_id: 0,
            published_read_sequence: None,
            autocommit: true,
            transaction_isolation: "REPEATABLE-READ",
            global_transaction_isolation: "REPEATABLE-READ",
            transaction_read_only: false,
            sql_mode: crate::variables::DEFAULT_SQL_MODE,
            character_set_results: "utf8mb4",
            auto_increment_offset: 1,
            max_allowed_packet: crate::types::MAX_SQL_REQUEST as u64,
            wait_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            interactive_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            lock_wait_timeout: 0,
            privilege_cache_enabled: false,
            privilege_cache_global: false,
            remap_hint: false,
            protected_databases: "",
            protected_databases_global: "",
            query_results: None,
            view_security_invoker: false,
            time_zone: &time_zone,
            block_encryption_mode: crate::aes_functions::DEFAULT_MODE,
            fulltext_relevancy_algorithm: "TF-IDF",
            fulltext_bloom_filter_pushdown: false,
            ivf_probe_limit: 5,
            ivf_preload_entries: false,
            fulltext: None,
            fulltext_filter: false,
            user_variables: None,
            statement_time: std::time::SystemTime::UNIX_EPOCH,
            password_policy: crate::password_policy::Policy::default(),
            division_by_zero_is_error: true,
            cancel: &cancel,
            like_patterns: &like_patterns,
            regexp_patterns: &regexp_patterns,
            subqueries: None,
            candidate_primary_in: None,
            outer: None,
            scope_columns: None,

            evaluation_cache: Some(&evaluation_cache),
            validate_in_range_constants: crate::expr::validate_in_range_constants,
            spill_budget: None,
            bound_slots_only: false,
            join_reorder_forbidden: false,
            binding_only: false,
            group_bindings: None,
            lock_trace: None,
        },
    )
}

pub(crate) fn bind_column(column: &ColumnDef, field: &mut Field) -> Result<()> {
    let Some(expr) = default_expression(column).filter(|expr| deferred_default(expr)) else {
        return Ok(());
    };
    if field.auto_increment {
        return Err(crate::types::Error::unsupported(
            "AUTO_INCREMENT with a default is not implemented",
        ));
    }
    let value = evaluate(expr)?;
    let value = if let crate::types::Kind::Timestamp(scale) = field.kind {
        crate::datetime::assignment(value, scale)?
    } else {
        coerce(value, field)?
    };
    let sql = expr.to_string();
    field.default = Some(ColumnDefault {
        value,
        sql: sql.clone(),
        display: sql,
        timestamp_scale: None,
    });
    Ok(())
}

pub(crate) fn bind_schema(create: &CreateTable, schema: &mut Schema) -> Result<()> {
    for (column, field) in create.columns.iter().zip(&mut schema.fields) {
        bind_column(column, field)?;
    }
    Ok(())
}
