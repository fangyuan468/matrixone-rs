pub(crate) const DEFAULT_LOCK_WAIT_TIMEOUT: u64 = 120;

use crate::types::*;
use crate::user_variable::{UserVariable, UserVariableView};
use sqlparser::ast::{Expr, Ident, Statement, Visit, Visitor};
use std::ops::ControlFlow;

pub(crate) const DEFAULT_IDLE_TIMEOUT: u64 = 86_400;

pub(crate) const DEFAULT_SQL_MODE: &str = "ERROR_FOR_DIVISION_BY_ZERO,STRICT_TRANS_TABLES";
const SUPPORTED_SQL_MODES: [&str; 3] = [
    "ERROR_FOR_DIVISION_BY_ZERO",
    "NO_AUTO_VALUE_ON_ZERO",
    "STRICT_TRANS_TABLES",
];

pub(crate) fn normalize_sql_mode(value: &str) -> Result<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let mut enabled = [false; SUPPORTED_SQL_MODES.len()];
    for item in value.split(',') {
        let item = item.trim_end_matches(' ');
        let Some(index) = SUPPORTED_SQL_MODES
            .iter()
            .position(|mode| mode.eq_ignore_ascii_case(item))
        else {
            return Err(Error::new(
                20101,
                "HY000",
                format!(
                    "internal error: convert from string {value} to the system variable set type failed"
                ),
            ));
        };
        enabled[index] = true;
    }
    Ok(SUPPORTED_SQL_MODES
        .iter()
        .zip(enabled)
        .filter_map(|(mode, enabled)| enabled.then_some(*mode))
        .collect::<Vec<_>>()
        .join(","))
}

pub(crate) fn sql_mode_enabled(modes: &str, expected: &str) -> bool {
    modes.split(',').any(|mode| mode == expected)
}

pub(crate) fn user_variable(name: &Ident) -> Result<String> {
    if name.quote_style.is_some()
        || !name.value.starts_with('@')
        || name.value.starts_with("@@")
        || name.value.len() <= 1
        || name.value.len() > 301
    {
        return Err(Error::unsupported("invalid user variable name"));
    }
    Ok(name.value.to_ascii_lowercase())
}

pub(crate) fn user_name(expr: &Expr) -> Option<Result<String>> {
    match expr {
        Expr::Identifier(name)
            if name.quote_style.is_none()
                && name.value.starts_with('@')
                && !name.value.starts_with("@@") =>
        {
            Some(user_variable(name))
        }
        _ => None,
    }
}

pub(crate) fn user_read(
    expr: &Expr,
    variables: Option<UserVariableView<'_>>,
) -> Option<Result<Cell>> {
    Some(
        user_name(expr)?.and_then(|name| {
            user_value(&name, variables)?.map_or(Ok(Cell::Null), UserVariable::read)
        }),
    )
}

fn user_value<'a>(
    name: &str,
    variables: Option<UserVariableView<'a>>,
) -> Result<Option<&'a UserVariable>> {
    let variables = variables
        .ok_or_else(|| Error::unsupported("user variable reads require a live session"))?;
    Ok(variables.get(name))
}

pub(crate) fn validate_user_reads(
    expr: &Expr,
    variables: Option<UserVariableView<'_>>,
) -> Result<()> {
    struct Validate<'a>(Option<UserVariableView<'a>>);
    impl Visitor for Validate<'_> {
        type Break = Error;
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
            if let Some(Err(error)) = user_name(expr).map(|name| {
                name.and_then(|name| {
                    user_value(&name, self.0)?.map_or(Ok(()), |value| value.read().map(|_| ()))
                })
            }) {
                return ControlFlow::Break(error);
            }
            ControlFlow::Continue(())
        }
    }
    match expr.visit(&mut Validate(variables)) {
        ControlFlow::Break(error) => Err(error),
        _ => Ok(()),
    }
}

pub(crate) fn in_statement(statement: &Statement) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if user_name(expr).is_some() {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    statement.visit(&mut Find).is_break()
}

fn variable(expr: &Expr) -> Option<(String, bool, bool)> {
    Some(match expr {
        Expr::Identifier(name) if name.quote_style.is_none() => {
            (name.value.strip_prefix("@@")?.to_owned(), false, false)
        }
        Expr::CompoundIdentifier(parts)
            if (2..=3).contains(&parts.len()) && parts.iter().all(|p| p.quote_style.is_none()) =>
        {
            let first = parts[0].value.as_str();
            let global = first.eq_ignore_ascii_case("@@global");
            let session = first.eq_ignore_ascii_case("@@session")
                || (first.eq_ignore_ascii_case("@@local")
                    && parts.len() == 2
                    && (session_integer_name(&parts[1].value).is_some()
                        || transaction_isolation_name(&parts[1].value)));
            let start = if global || session { 1 } else { 0 };
            let mut names: Vec<_> = parts[start..]
                .iter()
                .map(|part| part.value.as_str())
                .collect();
            if start == 0 {
                names[0] = names[0].strip_prefix("@@")?;
            }
            (names.join("."), global, session)
        }
        _ => return None,
    })
}

pub(crate) fn transaction_isolation_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("transaction_isolation") || name.eq_ignore_ascii_case("tx_isolation")
}

pub(crate) fn session_integer_name(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("max_allowed_packet") {
        Some("max_allowed_packet")
    } else if name.eq_ignore_ascii_case("wait_timeout") {
        Some("wait_timeout")
    } else if name.eq_ignore_ascii_case("interactive_timeout") {
        Some("interactive_timeout")
    } else {
        None
    }
}

pub(crate) fn session_integer_label(expr: &Expr) -> Option<String> {
    let (name, _, _) = variable(expr)?;
    session_integer_name(&name).map(|name| format!("@@{name}"))
}

pub(crate) fn boolean_label(expr: &Expr) -> Option<String> {
    let (name, global, _) = variable(expr)?;
    let name = name.to_ascii_lowercase();
    if !matches!(
        name.as_str(),
        "autocommit"
            | "transaction_read_only"
            | "tx_read_only"
            | "enable_privilege_cache"
            | "enable_remap_hint"
    ) {
        return None;
    }
    Some(format!("@@{}{name}", if global { "global." } else { "" }))
}

pub(crate) fn protected_databases_label(expr: &Expr) -> Option<String> {
    let (name, global, _) = variable(expr)?;
    if !name.eq_ignore_ascii_case("protected_databases") {
        return None;
    }
    Some(format!(
        "@@{}protected_databases",
        if global { "global." } else { "" }
    ))
}

pub(crate) fn password_policy_label(expr: &Expr) -> Option<String> {
    let (name, _, session) = variable(expr)?;
    if session || crate::password_policy::index(&name).is_none() {
        return None;
    }
    Some(format!("@@{}", name.to_ascii_lowercase()))
}

pub(crate) fn block_encryption_mode(expr: &Expr) -> Option<Result<()>> {
    let (name, global, _) = variable(expr)?;
    if !name.eq_ignore_ascii_case("block_encryption_mode") {
        return None;
    }
    Some(if global {
        Err(Error::unsupported(
            "GLOBAL block_encryption_mode is not implemented",
        ))
    } else {
        Ok(())
    })
}

// Read-only facts about the currently implemented local engine, not MO defaults.
pub(crate) fn read(
    expr: &Expr,
    context: Option<crate::context::EvalContext<'_>>,
) -> Option<Result<Cell>> {
    let (name, global, session) = variable(expr)?;
    let password_policy = context.map_or_else(crate::password_policy::Policy::default, |context| {
        context.password_policy
    });
    if let Some(index) = crate::password_policy::index(&name) {
        return Some(if session {
            Err(Error::new(
                20101,
                "HY000",
                "password policy variable is global",
            ))
        } else {
            Ok(Cell::Int(password_policy.0[index] as i64))
        });
    }
    let value = match name.to_ascii_lowercase().as_str() {
        "autocommit" => Cell::Int(i64::from(
            global || context.is_none_or(|context| context.autocommit),
        )),
        "enable_privilege_cache" => Cell::Int(i64::from(if global {
            context.is_none_or(|context| context.privilege_cache_global)
        } else {
            context.is_none_or(|context| context.privilege_cache_enabled)
        })),
        "enable_remap_hint" if !global => {
            Cell::Int(i64::from(context.is_some_and(|context| context.remap_hint)))
        }
        "enable_remap_hint" => {
            return Some(Err(Error::new(
                20101,
                "HY000",
                "enable_remap_hint is a session variable",
            )));
        }
        "protected_databases" => Cell::Text(
            if global {
                context.map_or("", |context| context.protected_databases_global)
            } else {
                context.map_or("", |context| context.protected_databases)
            }
            .into(),
        ),
        "view_security_type" if !global => Cell::Text(
            if context.is_some_and(|context| context.view_security_invoker) {
                "INVOKER"
            } else {
                "DEFINER"
            }
            .into(),
        ),
        "view_security_type" => {
            return Some(Err(Error::new(
                20101,
                "HY000",
                "view_security_type is a session variable",
            )));
        }
        "auto_increment_offset" => Cell::Int(if global {
            1
        } else {
            context.map_or(1, |context| context.auto_increment_offset) as i64
        }),
        "auto_increment_increment" | "lower_case_table_names" => Cell::Int(1),
        "max_allowed_packet" => Cell::Int(if global {
            MAX_SQL_REQUEST as i64
        } else {
            context.map_or(MAX_SQL_REQUEST as u64, |context| context.max_allowed_packet) as i64
        }),
        "wait_timeout" | "interactive_timeout" => Cell::Int(if global {
            DEFAULT_IDLE_TIMEOUT
        } else {
            context.map_or(DEFAULT_IDLE_TIMEOUT, |context| {
                if name.eq_ignore_ascii_case("wait_timeout") {
                    context.wait_timeout
                } else {
                    context.interactive_timeout
                }
            })
        } as i64),
        "net_write_timeout" => Cell::Int(30),
        "lock_wait_timeout" => Cell::Int(if global {
            DEFAULT_LOCK_WAIT_TIMEOUT as i64
        } else {
            context.map_or(DEFAULT_LOCK_WAIT_TIMEOUT, |context| {
                context.lock_wait_timeout
            }) as i64
        }),
        "performance_schema" => Cell::Int(0),
        "transaction_read_only" => Cell::Int(i64::from(
            !global && context.is_some_and(|context| context.transaction_read_only),
        )),
        "query_cache_size" | "query_cache_type" | "tx_read_only" => Cell::Int(0),
        // The wire layer accepts and emits UTF-8 without result transcoding.
        "character_set_results" if !global => Cell::Text(
            context
                .map_or("utf8mb4", |context| context.character_set_results)
                .into(),
        ),
        "character_set_client" | "character_set_connection" | "character_set_server" => {
            Cell::Text("utf8mb4".into())
        }
        "collation_server" | "collation_connection" => Cell::Text("utf8mb4_bin".into()),
        "init_connect" => Cell::Text(String::new()),
        "sql_mode" => Cell::Text(
            if global {
                DEFAULT_SQL_MODE
            } else {
                context.map_or(DEFAULT_SQL_MODE, |context| context.sql_mode)
            }
            .into(),
        ),
        "time_zone" => Cell::Text(
            if global {
                "UTC"
            } else {
                context.map_or("UTC", |context| context.time_zone.name())
            }
            .into(),
        ),
        "ft_relevancy_algorithm" => Cell::Text(
            context
                .map_or("TF-IDF", |context| {
                    if global {
                        "TF-IDF"
                    } else {
                        context.fulltext_relevancy_algorithm
                    }
                })
                .into(),
        ),
        "experimental_fulltext_index" => Cell::Int(0),
        "probe_limit" | "ivf_preload_entries" if global => {
            return Some(Err(Error::unsupported(
                "GLOBAL IVFFLAT settings are not implemented",
            )));
        }
        "probe_limit" => Cell::Int(context.map_or(5, |context| context.ivf_probe_limit) as i64),
        "ivf_preload_entries" => Cell::Int(i64::from(
            context.is_some_and(|context| context.ivf_preload_entries),
        )),
        "fulltext_bloom_filter_pushdown" => {
            if global {
                return Some(Err(Error::unsupported(
                    "fulltext_bloom_filter_pushdown is a session variable",
                )));
            }
            Cell::Int(i64::from(
                context.is_some_and(|context| context.fulltext_bloom_filter_pushdown),
            ))
        }
        "save_query_result" | "query_result_maxsize" | "query_result_timeout" => {
            let name = name.to_ascii_lowercase();
            let Some(results) = context.and_then(|context| context.query_results) else {
                return Some(Err(Error::unsupported(
                    "query result variables require a live session",
                )));
            };
            results.variable(&name, global)
        }
        "system_time_zone" => Cell::Text("UTC".into()),
        "transaction_isolation" | "tx_isolation" => Cell::Text(
            if global {
                context.map_or("REPEATABLE-READ", |context| {
                    context.global_transaction_isolation
                })
            } else {
                context.map_or("REPEATABLE-READ", |context| context.transaction_isolation)
            }
            .into(),
        ),
        "license" => Cell::Text("Apache-2.0".into()),
        "version" => Cell::Text("8.0.30-mo-rust-local-alpha".into()),
        "version_comment" => Cell::Text("mo-rust local-alpha".into()),
        _ => {
            return Some(Err(Error::new(
                1193,
                "HY000",
                format!("Unknown system variable '{name}'"),
            )));
        }
    };
    Some(Ok(value))
}
