use super::{Cell, EvalContext, MAX_REQUEST, MAX_SQL_REQUEST, Reply, Result, Session, View};
use crate::types::{Error, Kind, bad};
use crate::user_variable::{UserVariable, UserVariables};
use crate::variables::user_variable;
use sqlparser::{
    ast::{BinaryOperator, Expr, Ident, ObjectName, OneOrManyWithParens, Statement},
    tokenizer::{Location, Token},
};

const MAX_STATEMENTS: usize = 32;
const MAX_VARIABLES: usize = 128;

// Only route the supported session commands here. The regular compiler remains
// authoritative for all other SQL, including malformed or unsupported forms.
pub(super) fn execute(
    session: &mut Session,
    preparsed: &mut crate::sql::PreparsedSql<'_>,
    save_decision: &super::query_result::SaveDecision<'_>,
    column_sink: &mut Option<&mut dyn super::ColumnResultSink>,
) -> Result<Option<Reply>> {
    let sql = preparsed.sql();
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Some(tokenized) = preparsed.tokens()? else {
        return Ok(None);
    };
    let first = match tokenized.tokens.first() {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.as_str(),
        _ => "",
    };
    if first.eq_ignore_ascii_case("prepare") {
        let tokens: Vec<_> = crate::sql::tokenize(sql)?
            .into_iter()
            .filter(|token| !matches!(token.token, Token::Whitespace(_)))
            .collect();
        let [prepare, name, from, source, ..] = tokens.as_slice() else {
            return Err(bad("expected PREPARE name FROM statement"));
        };
        let (Token::Word(prepare), Token::Word(name), Token::Word(from)) =
            (&prepare.token, &name.token, &from.token)
        else {
            return Err(bad("expected PREPARE name FROM statement"));
        };
        if prepare.quote_style.is_some() || !prepare.value.eq_ignore_ascii_case("prepare") {
            return Err(bad("expected PREPARE"));
        }
        if from.quote_style.is_some() || !from.value.eq_ignore_ascii_case("from") {
            return Err(bad("expected FROM in PREPARE"));
        }
        let name = statement_name(&name.value)?;
        let literal_only =
            tokens.len() == 4 || (tokens.len() == 5 && tokens[4].token == Token::SemiColon);
        let source = match &source.token {
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) if literal_only => {
                value.clone()
            }
            Token::Word(word) if word.quote_style.is_none() && word.value.starts_with('@') => {
                if !literal_only {
                    return Err(bad(
                        "PREPARE variable source must be a single user variable",
                    ));
                }
                let name = user_variable(&Ident::new(&word.value))?;
                match session
                    .user_variables
                    .get(&name)
                    .map(|variable| &variable.value)
                {
                    Some(Cell::Text(value)) => value.clone(),
                    _ => return Err(bad("PREPARE source must be a text user variable")),
                }
            }
            // MO also supports an unquoted statement after FROM. Slice the
            // original SQL; formatting tokens would change escaped literals.
            _ => sql[offset(sql, source.span.start)?..].to_owned(),
        };
        let source = crate::sql::executable_comment_sql(&source, true)?
            .ok_or_else(|| bad("cannot prepare empty SQL"))?
            .into_owned();
        if crate::sql::is_session_integer_assignment(&source) {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: cannot prepare TCL and DCL statement",
            ));
        }
        let mut preparsed = crate::sql::PreparsedSql::inspect(&source);
        let info =
            if let Some(info) = super::account_sql::execute(session, &mut preparsed, &[], true)? {
                info
            } else {
                let command = crate::sql::compile(&source, &[], true)?;
                if matches!(
                    command,
                    crate::sql::Command::Use(_) | crate::sql::Command::DropDatabase(..)
                ) {
                    return Err(Error::unsupported(
                        "preparing USE or DROP DATABASE is not implemented",
                    ));
                }
                // The existing binary prepare path validates/binds without executing.
                session.execute_inner(&source, &[], true, save_decision, "", None)?
            };
        let count =
            session.sql_prepared.len() + usize::from(!session.sql_prepared.contains_key(&name));
        let bytes = session
            .sql_prepared
            .iter()
            .filter(|(key, _)| *key != &name)
            .map(|(key, (text, _, database))| key.len() + text.len() + database.len())
            .sum::<usize>()
            + name.len()
            + source.len()
            + session.database.len();
        if count > MAX_STATEMENTS || bytes > MAX_REQUEST {
            return Err(Error::resource("SQL prepared statement budget exceeded"));
        }
        session
            .sql_prepared
            .insert(name, (source, info.parameters, session.database.clone()));
        return Ok(Some(Reply::default()));
    }
    if !first.eq_ignore_ascii_case("execute")
        && !first.eq_ignore_ascii_case("deallocate")
        && !first.eq_ignore_ascii_case("set")
    {
        return Ok(None);
    }
    let statement = crate::sql::parse(sql)?;
    match statement {
        Statement::Execute {
            name,
            parameters,
            has_parentheses: false,
            using,
        } if parameters.is_empty() => {
            let name = object_statement_name(&name)?;
            let (source, count, database) = session
                .sql_prepared
                .get(&name)
                .cloned()
                .ok_or_else(|| missing(&name))?;
            if count != using.len() {
                return Err(Error::new(
                    1105,
                    "HY000",
                    "invalid input: Incorrect arguments to EXECUTE",
                ));
            }
            let values = using
                .iter()
                .map(|expr| match expr {
                    Expr::Identifier(name) => user_variable(name).map(|name| {
                        session
                            .user_variables
                            .get(&name)
                            .map(|variable| variable.value.clone())
                            .unwrap_or(Cell::Null)
                    }),
                    _ => Err(Error::unsupported("EXECUTE USING requires user variables")),
                })
                .collect::<Result<Vec<_>>>()?;
            // MO binds unqualified objects to the database selected during
            // PREPARE, even when the current database changes before EXECUTE.
            let selected = std::mem::replace(&mut session.database, database);
            let result = session.execute_inner(
                &source,
                &values,
                false,
                save_decision,
                "",
                column_sink.take(),
            );
            session.database = selected;
            Ok(Some(result?))
        }
        Statement::Deallocate {
            name,
            prepare: true,
        } => {
            let name = statement_name(&name.value)?;
            session
                .sql_prepared
                .remove(&name)
                .ok_or_else(|| missing(&name))?;
            Ok(Some(Reply::default()))
        }
        Statement::SetVariable {
            local: false,
            hivevar: false,
            variables: OneOrManyWithParens::One(name),
            value,
        } if is_user_object(&name) => {
            let mut assignments = vec![(
                user_variable(&name.0[0])?,
                value.first().ok_or_else(|| bad("missing assignment"))?,
            )];
            for expression in value.iter().skip(1) {
                match expression {
                    Expr::BinaryOp {
                        left,
                        op: BinaryOperator::Eq,
                        right,
                    } => match left.as_ref() {
                        Expr::Identifier(name) => {
                            assignments.push((user_variable(name)?, right.as_ref()))
                        }
                        _ => return Err(Error::unsupported("invalid user variable assignment")),
                    },
                    _ => return Err(Error::unsupported("invalid user variable assignment")),
                }
            }
            let staged = session.with_view(|view| {
                let mut staged = session.user_variables.clone();
                for (name, value) in assignments {
                    let cell = match value {
                        Expr::Identifier(other)
                            if other.value.starts_with('@') && !other.value.starts_with("@@") =>
                        {
                            staged
                                .get(&user_variable(other)?)
                                .cloned()
                                .unwrap_or_else(|| {
                                    UserVariable::new(Cell::Null, Kind::Text, &session.time_zone)
                                })
                        }
                        _ => evaluate_in_view(session, &view, value, &staged)?,
                    };
                    staged.insert(name, cell);
                }
                if staged.len() > MAX_VARIABLES || variable_bytes(&staged) > MAX_REQUEST {
                    return Err(Error::resource("user variable budget exceeded"));
                }
                Ok(staged)
            })?;
            session.user_variables = staged;
            Ok(Some(Reply::default()))
        }
        _ => Ok(None),
    }
}

pub(super) fn evaluate(
    session: &Session,
    expression: &Expr,
    variables: &UserVariables,
) -> Result<UserVariable> {
    session.with_view(|view| evaluate_in_view(session, &view, expression, variables))
}

fn evaluate_in_view(
    session: &Session,
    view: &View<'_>,
    expression: &Expr,
    variables: &UserVariables,
) -> Result<UserVariable> {
    let _column_access = view.column_access();
    let mut expression = expression.clone();
    let rules = session.active_relation_rules(view)?;
    crate::sql::prepare_session_expression(&mut expression, &session.database, rules.as_ref())?;
    let like_patterns = crate::like::Patterns::default();
    let regexp_patterns = crate::regexp::Patterns::default();
    let evaluation_cache = crate::context::EvaluationCache::default();
    let spill_budget = crate::context::SpillBudget::default();
    let protected_databases_global = session.engine.protected_databases_global(session.tenant);
    let query_results = super::query_result::Reader {
        engine: &session.engine,
        tenant: session.tenant,
        state: &session.query_results,
        principal: session.principal.as_ref(),
        secondary_roles: session.secondary_roles,
        cancel: &session.cancel,
    };
    let published_read_sequence = || session.engine.db.published_read_sequence();
    let context = EvalContext {
        database: &session.database,
        current_role: session.principal.as_ref().map_or(
            if session.tenant == 0 {
                "moadmin"
            } else {
                "accountadmin"
            },
            |identity| identity.role.as_str(),
        ),
        tenant: session.tenant,
        last_insert_id: session.last_insert_id,
        published_read_sequence: Some(&published_read_sequence),
        autocommit: session.autocommit,
        transaction_isolation: session.isolation.name(),
        global_transaction_isolation: session.global_isolation().name(),
        transaction_read_only: session.session_transaction_read_only,
        sql_mode: &session.sql_mode,
        character_set_results: &session.character_set_results,
        auto_increment_offset: session.auto_increment_offset,
        max_allowed_packet: session.max_allowed_packet,
        wait_timeout: session.wait_timeout,
        interactive_timeout: session.interactive_timeout,
        lock_wait_timeout: session.lock_wait_timeout,
        privilege_cache_enabled: session.privilege_cache_enabled,
        privilege_cache_global: session.engine.privilege_cache_global(session.tenant),
        remap_hint: session.remap_hint,
        protected_databases: &session.protected_databases,
        protected_databases_global: &protected_databases_global,
        query_results: Some(&query_results),
        view_security_invoker: session.view_security_invoker,
        time_zone: &session.time_zone,
        block_encryption_mode: &session.block_encryption_mode,
        fulltext_relevancy_algorithm: &session.fulltext_relevancy_algorithm,
        fulltext_bloom_filter_pushdown: session.fulltext_bloom_filter_pushdown,
        ivf_probe_limit: session.ivf_probe_limit,
        ivf_preload_entries: session.ivf_preload_entries,
        fulltext: None,
        fulltext_filter: false,
        user_variables: Some(variables),
        statement_time: std::time::SystemTime::now(),
        password_policy: super::password_policy::read(view)?,
        division_by_zero_is_error: false,
        cancel: &session.cancel,
        like_patterns: &like_patterns,
        regexp_patterns: &regexp_patterns,
        subqueries: None,
        candidate_primary_in: None,
        outer: None,
        scope_columns: None,

        evaluation_cache: Some(&evaluation_cache),
        validate_in_range_constants: crate::expr::validate_in_range_constants,
        spill_budget: Some(&spill_budget),
        bound_slots_only: false,
        join_reorder_forbidden: false,
        binding_only: false,
        group_bindings: None,
        lock_trace: None,
    };
    // An earlier assignment can change a later subquery's variable bindings.
    let subqueries = super::subquery::Execution::new(session, view, context);
    let context = EvalContext {
        subqueries: Some(&subqueries),
        ..context
    };
    let bound = crate::bind::validate_expr_in(&expression, None, context)?;
    let kind = if crate::conditional::boolean_expr(&expression) {
        Kind::Bool
    } else {
        bound
    };
    let value = crate::expr::eval(&expression, None, &[], context)?;
    Ok(UserVariable::new(value, kind, &session.time_zone))
}

fn offset(sql: &str, location: Location) -> Result<usize> {
    let (mut line, mut column) = (1, 1);
    for (index, ch) in sql.char_indices() {
        if (line, column) == (location.line, location.column) {
            return Ok(index);
        }
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    Err(bad("invalid prepared statement location"))
}

fn is_user_object(name: &ObjectName) -> bool {
    name.0.len() == 1 && name.0[0].value.starts_with('@') && !name.0[0].value.starts_with("@@")
}

fn statement_name(name: &str) -> Result<String> {
    if name.is_empty() || name.len() > 300 {
        return Err(bad("invalid prepared statement name"));
    }
    Ok(name.to_ascii_lowercase())
}

fn object_statement_name(name: &ObjectName) -> Result<String> {
    if name.0.len() != 1 {
        return Err(bad("invalid prepared statement name"));
    }
    statement_name(&name.0[0].value)
}

fn missing(name: &str) -> Error {
    Error::new(
        20400,
        "HY000",
        format!("invalid state prepared statement '{name}' does not exist"),
    )
}

fn variable_bytes(values: &UserVariables) -> usize {
    values
        .iter()
        .map(|(name, variable)| {
            name.len()
                + match &variable.value {
                    Cell::Null => 0,
                    Cell::Int(_) | Cell::UInt(_) | Cell::Float(_) | Cell::Time(_) => 8,
                    Cell::Text(value)
                    | Cell::Decimal(value)
                    | Cell::Date(value)
                    | Cell::DateTime(value)
                    | Cell::Json(value)
                    | Cell::Timestamp(value) => value.len(),
                    Cell::Vector(value) => value.len() * 4,
                    Cell::Binary(value) => value.len(),
                    Cell::Vector64(value) => value.len() * 8,
                }
        })
        .sum()
}
