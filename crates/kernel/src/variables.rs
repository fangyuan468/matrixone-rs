use crate::types::*;
use sqlparser::ast::Expr;

fn variable(expr: &Expr) -> Option<(&str, bool)> {
    Some(match expr {
        Expr::Identifier(name) if name.quote_style.is_none() => {
            (name.value.strip_prefix("@@")?, false)
        }
        Expr::CompoundIdentifier(parts)
            if parts.len() == 2
                && parts.iter().all(|p| p.quote_style.is_none())
                && matches!(
                    parts[0].value.to_ascii_lowercase().as_str(),
                    "@@session" | "@@global"
                ) =>
        {
            (
                parts[1].value.as_str(),
                parts[0].value.eq_ignore_ascii_case("@@global"),
            )
        }
        _ => return None,
    })
}

pub(crate) fn boolean_label(expr: &Expr) -> Option<String> {
    let (name, global) = variable(expr)?;
    let name = name.to_ascii_lowercase();
    if !matches!(
        name.as_str(),
        "autocommit" | "transaction_read_only" | "tx_read_only" | "enable_privilege_cache"
    ) {
        return None;
    }
    Some(format!("@@{}{name}", if global { "global." } else { "" }))
}

// Read-only facts about the currently implemented local engine, not MO defaults.
pub(crate) fn read(
    expr: &Expr,
    autocommit: bool,
    privilege_cache_enabled: bool,
    privilege_cache_global: bool,
    view_security_invoker: bool,
) -> Option<Result<Cell>> {
    let (name, global) = variable(expr)?;
    let value = match name.to_ascii_lowercase().as_str() {
        "autocommit" => Cell::Int(i64::from(global || autocommit)),
        "enable_privilege_cache" => Cell::Int(i64::from(if global {
            privilege_cache_global
        } else {
            privilege_cache_enabled
        })),
        "view_security_type" if !global => Cell::Text(
            if view_security_invoker {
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
        "auto_increment_increment" | "auto_increment_offset" | "lower_case_table_names" => {
            Cell::Int(1)
        }
        "max_allowed_packet" => Cell::Int(MAX_REQUEST as i64),
        "interactive_timeout" | "wait_timeout" | "net_write_timeout" => Cell::Int(30),
        "query_cache_size" | "query_cache_type" | "transaction_read_only" | "tx_read_only" => {
            Cell::Int(0)
        }
        "character_set_client" | "character_set_connection" | "character_set_server" => {
            Cell::Text("utf8mb4".into())
        }
        // The wire layer emits each column's UTF-8 encoding without result transcoding.
        "character_set_results" => Cell::Null,
        "collation_server" | "collation_connection" => Cell::Text("utf8mb4_bin".into()),
        "init_connect" => Cell::Text(String::new()),
        // Supported transactional types reject invalid values rather than truncating them.
        "sql_mode" => Cell::Text("STRICT_TRANS_TABLES".into()),
        "time_zone" | "system_time_zone" => Cell::Text("UTC".into()),
        "transaction_isolation" | "tx_isolation" => Cell::Text("SERIALIZABLE".into()),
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
