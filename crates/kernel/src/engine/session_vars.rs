//! Implemented session and global settings; unrelated SETs use the SQL parser.
use super::{Error, MAX_SQL_REQUEST, Reply, Result, Session, roles};
use crate::types::{Cell, Column, Kind};
use crate::variables::{DEFAULT_IDLE_TIMEOUT, session_integer_name, transaction_isolation_name};
use sqlparser::{
    ast::{Expr, ShowStatementFilter, Statement, Value},
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

fn word(token: Option<&Token>, value: &str) -> bool {
    matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(value))
}

// MO's frontend accepts these characteristics and deliberately performs no
// semantic action. Retain this syntax for native Engine callers.
fn set_transaction(tokens: &[Token]) -> Result<()> {
    let mut index = 1;
    let mut characteristics = 0;
    while index < tokens.len() {
        characteristics += 1;
        if word(tokens.get(index), "isolation") {
            if !word(tokens.get(index + 1), "level") {
                return Err(Error::unsupported("invalid transaction isolation level"));
            }
            index += 2;
            if word(tokens.get(index), "read") {
                if !word(tokens.get(index + 1), "committed")
                    && !word(tokens.get(index + 1), "uncommitted")
                {
                    return Err(Error::unsupported("invalid transaction isolation level"));
                }
                index += 2;
            } else if word(tokens.get(index), "repeatable") {
                if !word(tokens.get(index + 1), "read") {
                    return Err(Error::unsupported("invalid transaction isolation level"));
                }
                index += 2;
            } else if word(tokens.get(index), "serializable") {
                index += 1;
            } else {
                return Err(Error::unsupported("invalid transaction isolation level"));
            }
        } else if word(tokens.get(index), "read") {
            if !word(tokens.get(index + 1), "write") && !word(tokens.get(index + 1), "only") {
                return Err(Error::unsupported("invalid transaction access mode"));
            }
            index += 2;
        } else {
            return Err(Error::unsupported("invalid transaction characteristic"));
        }
        if index == tokens.len() {
            break;
        }
        if tokens.get(index) != Some(&Token::Comma) {
            return Err(Error::unsupported(
                "invalid transaction characteristic list",
            ));
        }
        index += 1;
        if index == tokens.len() {
            return Err(Error::unsupported(
                "invalid transaction characteristic list",
            ));
        }
    }
    if characteristics == 0 || index != tokens.len() {
        return Err(Error::unsupported("empty transaction characteristic list"));
    }
    Ok(())
}

fn integer_target(token: Option<&Token>) -> Option<&'static str> {
    let Token::Word(name) = token? else {
        return None;
    };
    if name.quote_style.is_some() {
        return None;
    }
    session_integer_name(name.value.strip_prefix("@@").unwrap_or(&name.value))
}

fn assignment_scope(tokens: &[Token]) -> Option<(usize, bool)> {
    if !word(tokens.first(), "set") {
        return None;
    }
    let scope = tokens.get(1);
    if word(scope, "global") || word(scope, "session") || word(scope, "local") {
        Some((2, word(scope, "global")))
    } else if word(scope, "@@global")
        || word(scope, "@@session")
        || (word(scope, "@@local")
            && (integer_target(tokens.get(3)).is_some()
                || tokens.get(3).is_some_and(|token| {
                    matches!(token, Token::Word(word) if transaction_isolation_name(&word.value))
                })))
    {
        (tokens.get(2) == Some(&Token::Period)).then(|| (3, word(scope, "@@global")))
    } else {
        Some((1, false))
    }
}

pub(super) fn is_session_integer_assignment(sql: &str) -> bool {
    let Ok(mut tokens) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return false;
    };
    tokens.retain(|t| !matches!(t, Token::Whitespace(_)));
    assignment_scope(&tokens).is_some_and(|(index, _)| {
        integer_target(tokens.get(index)).is_some() && tokens.get(index + 1) == Some(&Token::Eq)
    })
}

fn variable_name_matches(name: &str, pattern: &str) -> bool {
    let pattern = pattern.as_bytes();
    let mut rest = name.as_bytes();
    let mut at = 0;
    let mut retry = None;
    while let Some((&first, tail)) = rest.split_first() {
        match pattern.get(at) {
            Some(b'%') => {
                at += 1;
                retry = Some((at, rest));
            }
            Some(&part) if part == b'_' || part == first => {
                at += 1;
                rest = tail;
            }
            _ => {
                let Some((after_percent, suffix)) = retry else {
                    return false;
                };
                let Some((_, tail)) = suffix.split_first() else {
                    return false;
                };
                retry = Some((after_percent, tail));
                at = after_percent;
                rest = tail;
            }
        }
    }
    pattern[at..].iter().all(|&byte| byte == b'%')
}

fn policy_pattern(pattern: &str) -> bool {
    let name = pattern.trim_start_matches('%');
    let name = name.replace(r"\_", "_");
    // Wider patterns may include unimplemented variables outside these families.
    [
        "validate_password",
        "connection_control_",
        "password_history",
        "password_reuse_interval",
    ]
    .iter()
    .any(|stem| {
        name.strip_prefix(stem).is_some_and(|suffix| {
            stem.ends_with('_') || suffix.is_empty() || suffix.starts_with(['.', '%'])
        })
    })
}

fn show_variables(session: &Session, sql: &str, prepare: bool) -> Result<Option<Reply>> {
    let Ok(Statement::ShowVariables {
        filter: Some(filter),
        global,
        ..
    }) = crate::sql::parse(sql)
    else {
        return Ok(None);
    };
    let pattern = match filter {
        ShowStatementFilter::Like(pattern) => pattern,
        ShowStatementFilter::Where(expr) => {
            let Expr::BinaryOp {
                left,
                op: sqlparser::ast::BinaryOperator::Eq,
                right,
            } = crate::bind::unparenthesized(&expr)
            else {
                return Ok(None);
            };
            let (
                Expr::Identifier(field),
                Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)),
            ) = (
                crate::bind::unparenthesized(left),
                crate::bind::unparenthesized(right),
            )
            else {
                return Ok(None);
            };
            if !field.value.eq_ignore_ascii_case("variable_name")
                || session_integer_name(value).is_none()
            {
                return Ok(None);
            }
            value.clone()
        }
        _ => return Ok(None),
    };
    let mut rows = Vec::new();
    if transaction_isolation_name(&pattern) {
        let isolation = if global {
            session.global_isolation()
        } else {
            session.isolation
        };
        if !prepare {
            rows.push(vec![
                Cell::Text(pattern.to_ascii_lowercase()),
                Cell::Text(isolation.name().into()),
            ]);
        }
    } else if let Some(name) = session_integer_name(&pattern) {
        let value = match (name, global) {
            ("max_allowed_packet", true) => MAX_SQL_REQUEST as u64,
            ("max_allowed_packet", false) => session.max_allowed_packet,
            (_, true) => DEFAULT_IDLE_TIMEOUT,
            ("wait_timeout", false) => session.wait_timeout,
            _ => session.interactive_timeout,
        };
        if !prepare {
            rows.push(vec![Cell::Text(name.into()), Cell::Text(value.to_string())]);
        }
    } else {
        let pattern = pattern.to_ascii_lowercase();
        if !policy_pattern(&pattern) {
            return Ok(None);
        }
        if !prepare {
            let policy = if global {
                super::password_policy::current(&session.engine, session.tenant)?
            } else {
                *session
                    .password_policy_at_connect
                    .as_ref()
                    .map_err(Clone::clone)?
            };
            let mut values: Vec<_> = crate::password_policy::SPECS
                .iter()
                .zip(policy.0)
                .filter(|(spec, _)| variable_name_matches(spec.name, &pattern))
                .collect();
            values.sort_unstable_by_key(|(spec, _)| spec.name);
            rows.extend(values.into_iter().map(|(spec, value)| {
                let value = if spec.boolean {
                    if value == 0 { "off" } else { "on" }.to_owned()
                } else {
                    value.to_string()
                };
                vec![Cell::Text(spec.name.into()), Cell::Text(value)]
            }));
        }
    }
    let columns = ["Variable_name", "Value"]
        .map(|name| {
            let mut column = Column::new(name.into(), &Kind::Text);
            column.kind = "show_variable".into();
            column
        })
        .into();
    Ok(Some(Reply {
        columns,
        rows,
        in_transaction: session.transaction.is_some(),
        ..Reply::default()
    }))
}

fn set_session_integer(session: &mut Session, name: &str, sql: &str) -> Result<Reply> {
    let Statement::SetVariable { value, .. } = crate::sql::parse(sql)? else {
        return Err(Error::unsupported("invalid session integer assignment"));
    };
    let [expression] = value.as_slice() else {
        return Err(Error::unsupported(
            "session integer requires one assignment",
        ));
    };
    let wait = name == "wait_timeout";
    let packet = name == "max_allowed_packet";
    let (minimum, max, default) = match name {
        "max_allowed_packet" => (1024, 1_073_741_824, MAX_SQL_REQUEST as u64),
        "wait_timeout" => (1, 2_147_483, DEFAULT_IDLE_TIMEOUT),
        _ => (1, 31_536_000, DEFAULT_IDLE_TIMEOUT),
    };
    let value = if matches!(expression, Expr::Identifier(name) if name.quote_style.is_none() && name.value.eq_ignore_ascii_case("DEFAULT"))
        || (!packet && matches!(expression, Expr::Value(Value::Boolean(true))))
    {
        default
    } else {
        let conversion_error = || {
            Error::new(
                20101,
                "HY000",
                "internal error: convert to the system variable int type failed",
            )
        };
        // SQL fixed-point literals arrive as DECIMAL in MO. The shared scalar
        // evaluator represents untyped numeric literals with a decimal point as DOUBLE.
        if matches!(crate::bind::unparenthesized(expression), Expr::Value(Value::Number(text, _)) if text.contains('.') && !text.contains(['e', 'E']))
        {
            return Err(conversion_error());
        }
        let value =
            super::session_prepare::evaluate(session, expression, &session.user_variables)?.value;
        let value = match value {
            Cell::Int(value) => u64::try_from(value).ok(),
            Cell::UInt(value) => Some(value),
            Cell::Float(value) if (1.0..=max as f64).contains(&value) && value.fract() == 0.0 => {
                Some(value as u64)
            }
            Cell::Text(value) => value.parse().ok(),
            _ => None,
        };
        value
            .filter(|value| (minimum..=max).contains(value))
            .ok_or_else(conversion_error)?
    };
    if packet {
        // The wire budget is fixed at handshake, independent of subsequent
        // session assignments. Do not advertise a larger local capacity.
        if value > MAX_SQL_REQUEST as u64 {
            return Err(Error::unsupported(
                "max_allowed_packet above the local request limit is not implemented",
            ));
        }
        session.max_allowed_packet = value;
    } else if value > DEFAULT_IDLE_TIMEOUT {
        return Err(Error::new(
            20301,
            "HY000",
            format!("invalid input: {name} must be <= {DEFAULT_IDLE_TIMEOUT}"),
        ));
    } else if wait {
        session.wait_timeout = value;
    } else {
        session.interactive_timeout = value;
    }
    Ok(Reply {
        wait_timeout: if wait { value } else { 0 },
        in_transaction: session.transaction.is_some(),
        ..Reply::default()
    })
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let leading = sql.trim_start();
    if leading
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case("show"))
    {
        return show_variables(session, sql, prepare);
    }
    if !leading
        .get(..3)
        .is_some_and(|s| s.eq_ignore_ascii_case("set"))
        && !leading.starts_with("/*")
        && !leading.starts_with("--")
        && !leading.starts_with('#')
    {
        return Ok(None);
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    let comments = raw.iter().any(|t| {
        matches!(
            t,
            Token::Whitespace(
                Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)
            )
        )
    });
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    let Some((index, global)) = assignment_scope(&tokens) else {
        return Ok(None);
    };
    if let Some(name) = integer_target(tokens.get(index)) {
        if prepare {
            return Err(Error::new(
                1064,
                "HY000",
                "SQL parser error: cannot prepare SET statement",
            ));
        }
        if global || !params.is_empty() || tokens.get(index + 1) != Some(&Token::Eq) {
            return Err(Error::unsupported(
                "session integer assignment options are not implemented",
            ));
        }
        return set_session_integer(session, name, sql).map(Some);
    }
    if word(tokens.get(index), "names") {
        if !params.is_empty() {
            return Err(Error::unsupported(
                "SET NAMES parameters are not implemented",
            ));
        }
        // The session and wire protocol have one UTF-8 character set. Matching
        // SET NAMES statements are idempotent; other settings stay explicit errors.
        match crate::sql::parse(sql)? {
            Statement::SetNames {
                charset_name,
                collation_name,
            } => {
                if !charset_name.eq_ignore_ascii_case("utf8mb4") {
                    return Err(Error::unsupported(format!(
                        "character set {charset_name} is not implemented"
                    )));
                }
                if let Some(name) = collation_name.as_deref()
                    && !name.eq_ignore_ascii_case("utf8mb4_bin")
                {
                    return Err(Error::unsupported(format!(
                        "collation {name} is not implemented for SET NAMES"
                    )));
                }
            }
            Statement::SetNamesDefault {} => {}
            _ => return Err(Error::unsupported("invalid SET NAMES statement")),
        }
        session.character_set_results = "utf8mb4".into();
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if word(tokens.get(index), "character_set_results")
        || word(tokens.get(index), "@@character_set_results")
    {
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "character_set_results assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "GLOBAL character_set_results assignment is not implemented",
            ));
        }
        // Fixed MO converts NULL to an empty string. Result bytes remain UTF-8;
        // the requested client/result transcoding modes are not implemented.
        session.character_set_results = match &tokens[index + 2] {
            Token::Word(value)
                if value.quote_style.is_none() && value.value.eq_ignore_ascii_case("NULL") =>
            {
                String::new()
            }
            Token::Word(value)
                if value.quote_style.is_none()
                    && matches!(
                        value.value.to_ascii_lowercase().as_str(),
                        "default" | "utf8mb4"
                    ) =>
            {
                "utf8mb4".into()
            }
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)
                if value.eq_ignore_ascii_case("utf8mb4") =>
            {
                "utf8mb4".into()
            }
            _ => {
                return Err(Error::unsupported(
                    "character_set_results requires NULL, DEFAULT, or utf8mb4",
                ));
            }
        };
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if word(tokens.get(index), "transaction") {
        if prepare || !params.is_empty() {
            return Err(Error::unsupported("SET TRANSACTION cannot be prepared"));
        }
        if !session.engine.service {
            set_transaction(&tokens[index..])?;
        } else {
            use super::TransactionIsolation::*;
            let requested = &tokens[index + 1..];
            let isolation = match requested {
                [a, b, c, d] if word(Some(a), "isolation") && word(Some(b), "level") => {
                    if word(Some(c), "read") && word(Some(d), "committed") {
                        ReadCommitted
                    } else if word(Some(c), "repeatable") && word(Some(d), "read") {
                        Snapshot
                    } else {
                        return Err(Error::unsupported(
                            "unsupported transaction isolation level",
                        ));
                    }
                }
                _ => {
                    return Err(Error::unsupported(
                        "SET TRANSACTION requires one supported isolation level",
                    ));
                }
            };
            if global {
                return Err(Error::unsupported(
                    "GLOBAL transaction isolation assignment is not implemented",
                ));
            }
            if session.transaction.is_some() {
                return Err(Error::new(
                    1568,
                    "25001",
                    "transaction isolation cannot change during a transaction",
                ));
            }
            if index == 1 {
                session.next_isolation = Some(isolation);
            } else {
                session.isolation = isolation;
            }
        }
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    let view_security = word(tokens.get(index), "view_security_type")
        || word(tokens.get(index), "@@view_security_type");
    let time_zone = word(tokens.get(index), "time_zone") || word(tokens.get(index), "@@time_zone");
    let aes_mode = word(tokens.get(index), "block_encryption_mode")
        || word(tokens.get(index), "@@block_encryption_mode");
    let relevancy = word(tokens.get(index), "ft_relevancy_algorithm")
        || word(tokens.get(index), "@@ft_relevancy_algorithm");
    let experimental_fulltext = word(tokens.get(index), "experimental_fulltext_index")
        || word(tokens.get(index), "@@experimental_fulltext_index");
    let fulltext_pushdown = word(tokens.get(index), "fulltext_bloom_filter_pushdown")
        || word(tokens.get(index), "@@fulltext_bloom_filter_pushdown");
    let probe_limit =
        word(tokens.get(index), "probe_limit") || word(tokens.get(index), "@@probe_limit");
    let ivf_preload = word(tokens.get(index), "ivf_preload_entries")
        || word(tokens.get(index), "@@ivf_preload_entries");
    let isolation = word(tokens.get(index), "transaction_isolation")
        || word(tokens.get(index), "@@transaction_isolation")
        || word(tokens.get(index), "tx_isolation")
        || word(tokens.get(index), "@@tx_isolation");
    let read_only = word(tokens.get(index), "transaction_read_only")
        || word(tokens.get(index), "@@transaction_read_only");
    let lock_wait = word(tokens.get(index), "lock_wait_timeout")
        || word(tokens.get(index), "@@lock_wait_timeout");
    let auto_increment_offset = word(tokens.get(index), "auto_increment_offset")
        || word(tokens.get(index), "@@auto_increment_offset");
    let is_sql_mode = word(tokens.get(index), "sql_mode") || word(tokens.get(index), "@@sql_mode");
    let remap_hint = word(tokens.get(index), "enable_remap_hint")
        || word(tokens.get(index), "@@enable_remap_hint");
    if !view_security
        && !time_zone
        && !aes_mode
        && !relevancy
        && !experimental_fulltext
        && !fulltext_pushdown
        && !probe_limit
        && !ivf_preload
        && !isolation
        && !lock_wait
        && !read_only
        && !auto_increment_offset
        && !is_sql_mode
        && !remap_hint
        && !word(tokens.get(index), "enable_privilege_cache")
        && !word(tokens.get(index), "@@enable_privilege_cache")
    {
        return Ok(None);
    }
    if probe_limit || ivf_preload {
        if global
            || prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "IVFFLAT variable assignment options are not implemented",
            ));
        }
        let token = &tokens[index + 2];
        let value = match token {
            Token::Word(word) if word.quote_style.is_none() => word.value.as_str(),
            Token::Number(value, _)
            | Token::SingleQuotedString(value)
            | Token::DoubleQuotedString(value) => value.as_str(),
            _ => return Err(Error::unsupported("invalid IVFFLAT variable value")),
        };
        if probe_limit {
            session.ivf_probe_limit = if matches!(token, Token::Word(_))
                && value.eq_ignore_ascii_case("DEFAULT")
            {
                5
            } else {
                let parsed = if matches!(token, Token::Number(_, _)) {
                    value
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.fract() == 0.0 && (1.0..=80_000.0).contains(value))
                        .map(|value| value as usize)
                } else {
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|value| (1..=80_000).contains(value))
                };
                parsed.ok_or_else(|| {
                    Error::unsupported("probe_limit requires an integer between 1 and 80000")
                })?
            };
        } else {
            session.ivf_preload_entries = match (token, value.to_ascii_uppercase().as_str()) {
                (Token::Word(_), "DEFAULT") => false,
                (Token::Word(_), "NULL") => true,
                (_, "1" | "ON" | "TRUE") => true,
                (_, "0" | "OFF" | "FALSE") => false,
                (Token::Number(value, _), _) if value.parse::<f64>() == Ok(1.0) => true,
                (Token::Number(value, _), _) if value.parse::<f64>() == Ok(0.0) => false,
                _ => {
                    return Err(Error::unsupported(
                        "ivf_preload_entries requires a boolean value",
                    ));
                }
            };
        }
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if is_sql_mode {
        if prepare || !params.is_empty() || tokens.get(index + 1) != Some(&Token::Eq) {
            return Err(Error::unsupported(
                "sql_mode assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "GLOBAL sql_mode assignment is not implemented",
            ));
        }
        let statement = crate::sql::parse(sql)?;
        let Statement::SetVariable { value, .. } = statement else {
            return Err(Error::unsupported("invalid sql_mode assignment"));
        };
        if value.len() != 1 {
            return Err(Error::unsupported(
                "sql_mode assignment options are not implemented",
            ));
        }
        let expression = &value[0];
        let mode = if matches!(
            expression,
            Expr::Identifier(name)
                if name.quote_style.is_none() && name.value.eq_ignore_ascii_case("DEFAULT")
        ) {
            crate::variables::DEFAULT_SQL_MODE.into()
        } else {
            match super::session_prepare::evaluate(session, expression, &session.user_variables)?
                .value
            {
                Cell::Text(value) => crate::variables::normalize_sql_mode(&value)?,
                _ => {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: convert to the system variable set type failed",
                    ));
                }
            }
        };
        session.sql_mode = mode;
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if isolation {
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "transaction isolation assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "GLOBAL transaction isolation assignment is not implemented",
            ));
        }
        if session.transaction.is_some() {
            return Err(if session.engine.service {
                Error::new(
                    1568,
                    "25001",
                    "transaction isolation cannot change during a transaction",
                )
            } else {
                Error::unsupported("transaction isolation cannot change during a transaction")
            });
        }
        let value = match &tokens[index + 2] {
            Token::Word(word) if word.quote_style.is_none() => word.value.as_str(),
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value.as_str(),
            _ => return Err(Error::unsupported("invalid transaction isolation value")),
        };
        let isolation = match value.to_ascii_uppercase().as_str() {
            "READ-COMMITTED" => super::TransactionIsolation::ReadCommitted,
            "REPEATABLE-READ" => super::TransactionIsolation::Snapshot,
            "DEFAULT"
                if !session.engine.service || matches!(&tokens[index + 2], Token::Word(_)) =>
            {
                session.global_isolation()
            }
            _ => {
                return Err(Error::unsupported(
                    "transaction isolation requires READ-COMMITTED or REPEATABLE-READ",
                ));
            }
        };
        session.isolation = isolation;
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if auto_increment_offset {
        let negative = tokens.get(index + 2) == Some(&Token::Minus);
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3 + usize::from(negative)
        {
            return Err(Error::unsupported(
                "auto_increment_offset assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "GLOBAL auto_increment_offset assignment is not implemented",
            ));
        }
        let invalid = || {
            Error::new(
                20101,
                "HY000",
                "internal error: convert to the system variable int type failed",
            )
        };
        if negative {
            return Err(invalid());
        }
        session.auto_increment_offset = match &tokens[index + 2] {
            Token::Word(word)
                if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("DEFAULT") =>
            {
                1
            }
            Token::Number(value, _) => value
                .parse::<f64>()
                .ok()
                .filter(|value| value.fract() == 0.0 && (1.0..=65_535.0).contains(value))
                .map(|value| value as u64)
                .ok_or_else(invalid)?,
            Token::Word(word) if word.quote_style.is_none() => word
                .value
                .parse::<u64>()
                .ok()
                .filter(|value| (1..=65_535).contains(value))
                .ok_or_else(invalid)?,
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value
                .parse::<u64>()
                .ok()
                .filter(|value| (1..=65_535).contains(value))
                .ok_or_else(invalid)?,
            _ => return Err(invalid()),
        };
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if read_only {
        if global
            || prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "transaction_read_only assignment options are not implemented",
            ));
        }
        session.session_transaction_read_only = match &tokens[index + 2] {
            Token::Number(value, _) if value == "1" => true,
            Token::Number(value, _) if value == "0" => false,
            Token::Word(value)
                if value.quote_style.is_none() && value.value.eq_ignore_ascii_case("ON") =>
            {
                true
            }
            Token::Word(value)
                if value.quote_style.is_none()
                    && (value.value.eq_ignore_ascii_case("OFF")
                        || value.value.eq_ignore_ascii_case("DEFAULT")) =>
            {
                false
            }
            _ => return Err(Error::unsupported("transaction_read_only requires 0 or 1")),
        };
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if lock_wait {
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "lock_wait_timeout assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "GLOBAL lock_wait_timeout assignment is not implemented",
            ));
        }
        let value = match &tokens[index + 2] {
            Token::Word(word) if word.quote_style.is_none() => word.value.as_str(),
            Token::Number(value, _)
            | Token::SingleQuotedString(value)
            | Token::DoubleQuotedString(value) => value.as_str(),
            _ => return Err(Error::unsupported("invalid lock_wait_timeout value")),
        };
        let timeout = if value.eq_ignore_ascii_case("DEFAULT") {
            crate::variables::DEFAULT_LOCK_WAIT_TIMEOUT
        } else {
            value
                .parse::<u64>()
                .ok()
                .filter(|value| (1..=31_536_000).contains(value))
                .ok_or_else(|| {
                    Error::new(
                        1232,
                        "42000",
                        "Incorrect argument type to variable 'lock_wait_timeout'",
                    )
                })?
        };
        session.lock_wait_timeout = timeout;
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if relevancy || experimental_fulltext || fulltext_pushdown {
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "FULLTEXT variable assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "SET GLOBAL FULLTEXT variables are not implemented",
            ));
        }
        let value = match &tokens[index + 2] {
            Token::Word(word) if word.quote_style.is_none() => word.value.as_str(),
            Token::Number(value, _)
            | Token::SingleQuotedString(value)
            | Token::DoubleQuotedString(value) => value.as_str(),
            _ => return Err(Error::unsupported("invalid FULLTEXT variable value")),
        };
        if relevancy {
            session.fulltext_relevancy_algorithm = match value.to_ascii_uppercase().as_str() {
                "TF-IDF" | "DEFAULT" => "TF-IDF".into(),
                "BM25" => "BM25".into(),
                _ => {
                    return Err(Error::unsupported(
                        "ft_relevancy_algorithm requires TF-IDF or BM25",
                    ));
                }
            };
        } else if fulltext_pushdown {
            let literal = &tokens[index + 2];
            session.fulltext_bloom_filter_pushdown =
                match (literal, value.to_ascii_uppercase().as_str()) {
                    (Token::Word(_), "NULL") => true,
                    (Token::Word(_), "DEFAULT") => false,
                    (_, "1" | "ON" | "TRUE") => true,
                    (_, "0" | "OFF" | "FALSE") => false,
                    (Token::Number(number, _), _) if number.parse::<f64>() == Ok(1.0) => true,
                    (Token::Number(number, _), _) if number.parse::<f64>() == Ok(0.0) => false,
                    _ => {
                        return Err(Error::unsupported(
                            "fulltext_bloom_filter_pushdown requires a boolean value",
                        ));
                    }
                };
        } else if !matches!(
            value.to_ascii_uppercase().as_str(),
            "0" | "1" | "ON" | "OFF" | "TRUE" | "FALSE" | "DEFAULT"
        ) {
            return Err(Error::unsupported(
                "experimental_fulltext_index requires a boolean value",
            ));
        }
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if aes_mode {
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "block_encryption_mode assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "SET GLOBAL block_encryption_mode is not implemented",
            ));
        }
        let value = match &tokens[index + 2] {
            Token::SingleQuotedString(v) | Token::DoubleQuotedString(v) => v.as_str(),
            Token::Word(w)
                if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("DEFAULT") =>
            {
                crate::aes_functions::DEFAULT_MODE
            }
            _ => {
                return Err(Error::unsupported(
                    "block_encryption_mode assignment requires a string literal",
                ));
            }
        };
        session.block_encryption_mode = value.into();
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if time_zone {
        if prepare
            || !params.is_empty()
            || tokens.get(index + 1) != Some(&Token::Eq)
            || tokens.len() != index + 3
        {
            return Err(Error::unsupported(
                "time_zone assignment options are not implemented",
            ));
        }
        if global {
            return Err(Error::unsupported(
                "SET GLOBAL time_zone is not implemented",
            ));
        }
        let value = match &tokens[index + 2] {
            Token::SingleQuotedString(v) | Token::DoubleQuotedString(v) => v.as_str(),
            Token::Word(w)
                if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("DEFAULT") =>
            {
                "UTC"
            }
            _ => {
                return Err(Error::unsupported(
                    "time_zone assignment requires a literal",
                ));
            }
        };
        session.time_zone = crate::time_zone::TimeZone::parse(value)?;
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if prepare
        || !params.is_empty()
        || comments
        || tokens.get(index + 1) != Some(&Token::Eq)
        || tokens.len() != index + 3
    {
        return Err(Error::unsupported(if view_security {
            "view security assignment options are not implemented"
        } else if remap_hint {
            "remap hint assignment options are not implemented"
        } else {
            "privilege cache assignment options are not implemented"
        }));
    }
    if remap_hint {
        if global {
            return Err(Error::new(
                20101,
                "HY000",
                "enable_remap_hint is a session variable",
            ));
        }
        let value = match &tokens[index + 2] {
            Token::Word(word) if word.quote_style.is_none() => word.value.as_str(),
            Token::Number(value, _)
            | Token::SingleQuotedString(value)
            | Token::DoubleQuotedString(value) => value.as_str(),
            _ => {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: convert to the system variable bool type failed",
                ));
            }
        };
        session.remap_hint = match value.to_ascii_uppercase().as_str() {
            "ON" | "1" | "TRUE" => true,
            "OFF" | "0" | "FALSE" | "DEFAULT" => false,
            _ => {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: convert to the system variable bool type failed",
                ));
            }
        };
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if view_security {
        if global {
            return Err(Error::new(
                20101,
                "HY000",
                "view_security_type is a session variable",
            ));
        }
        let value = match &tokens[index + 2] {
            Token::Word(w) if w.quote_style.is_none() => w.value.as_str(),
            Token::SingleQuotedString(v) | Token::DoubleQuotedString(v) => v.as_str(),
            _ => return Err(Error::new(20101, "HY000", "invalid view_security_type")),
        };
        session.view_security_invoker = match value.to_ascii_uppercase().as_str() {
            "INVOKER" => true,
            "DEFINER" | "DEFAULT" => false,
            _ => return Err(Error::new(20101, "HY000", "invalid view_security_type")),
        };
        return Ok(Some(Reply {
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if global && session.principal.is_some() {
        return Err(roles::denied());
    }
    let raw_value = match &tokens[index + 2] {
        Token::Word(w) if w.quote_style.is_none() => w.value.as_str(),
        Token::Number(v, _) | Token::SingleQuotedString(v) | Token::DoubleQuotedString(v) => {
            v.as_str()
        }
        _ => {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: convert to the system variable bool type failed",
            ));
        }
    };
    let enabled = match raw_value.to_ascii_uppercase().as_str() {
        "ON" | "1" | "TRUE" => true,
        "OFF" | "0" | "FALSE" => false,
        "DEFAULT" => true,
        _ => {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: convert to the system variable bool type failed",
            ));
        }
    };
    if global {
        if session.transaction.is_some() {
            return Err(Error::unsupported(
                "SET GLOBAL in a transaction is not implemented",
            ));
        }
        session
            .engine
            .set_privilege_cache_global(session.tenant, enabled)?;
    } else {
        session.privilege_cache_enabled = enabled;
    }
    if !enabled {
        session.privilege_cache.borrow_mut().take();
    }
    Ok(Some(Reply {
        in_transaction: session.transaction.is_some(),
        ..Reply::default()
    }))
}
