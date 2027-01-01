use super::{Cell, EvalContext, MAX_REQUEST, MAX_SQL_REQUEST, Result, Session, View};
use crate::types::{Error, Kind, bad};
use crate::user_variable::{UserVariable, UserVariableView, UserVariables};
use crate::variables::user_variable;
use sqlparser::{
    ast::{BinaryOperator, Expr, Ident, ObjectName, OneOrManyWithParens, Statement},
    tokenizer::{Location, Token},
};
use std::sync::Arc;

const MAX_STATEMENTS: usize = 32;
const MAX_VARIABLES: usize = 128;

pub(super) struct Source {
    pub(super) sql: String,
    pub(super) database: String,
}

pub(super) enum Action {
    Complete,
    Prepare {
        name: String,
        source: String,
    },
    Execute {
        source: Arc<Source>,
        values: Vec<Cell>,
    },
}

// Only route the supported session commands here. The regular compiler remains
// authoritative for all other SQL, including malformed or unsupported forms.
pub(super) fn resolve(
    session: &mut Session,
    preparsed: &mut crate::sql::PreparsedSql<'_>,
) -> Result<Option<Action>> {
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
        return Ok(Some(Action::Prepare { name, source }));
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
            let (source, count) = session
                .sql_prepared
                .get(&name)
                .ok_or_else(|| missing(&name))?;
            if *count != using.len() {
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
            Ok(Some(Action::Execute {
                source: Arc::clone(source),
                values,
            }))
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
            Ok(Some(Action::Complete))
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
                let published = &session.user_variables;
                let mut staged = UserVariables::new();
                for (name, value) in assignments {
                    let variables = UserVariableView::with_staged(published, &staged);
                    let cell = match value {
                        Expr::Identifier(other)
                            if other.value.starts_with('@') && !other.value.starts_with("@@") =>
                        {
                            variables
                                .get(&user_variable(other)?)
                                .cloned()
                                .unwrap_or_else(|| {
                                    UserVariable::new(Cell::Null, Kind::Text, &session.time_zone)
                                })
                        }
                        _ => evaluate_in_view(session, &view, value, variables)?,
                    };
                    staged.insert(name, cell);
                }
                let additions = staged.keys().filter(|name| !published.contains_key(*name));
                let unchanged = published
                    .iter()
                    .filter(|(name, _)| !staged.contains_key(*name));
                if published.len() + additions.count() > MAX_VARIABLES
                    || variable_bytes(unchanged.chain(&staged)) > MAX_REQUEST
                {
                    return Err(Error::resource("user variable budget exceeded"));
                }
                Ok(staged)
            })?;
            session.user_variables.extend(staged);
            Ok(Some(Action::Complete))
        }
        _ => Ok(None),
    }
}

pub(super) fn evaluate(
    session: &Session,
    expression: &Expr,
    variables: &UserVariables,
) -> Result<UserVariable> {
    session.with_view(|view| {
        evaluate_in_view(session, &view, expression, UserVariableView::new(variables))
    })
}

fn evaluate_in_view(
    session: &Session,
    view: &View<'_>,
    expression: &Expr,
    variables: UserVariableView<'_>,
) -> Result<UserVariable> {
    let _column_access = view.column_access();
    let mut expression = expression.clone();
    let rules = session.active_relation_rules(view)?;
    crate::sql::prepare_session_expression(&mut expression, &session.database, rules.as_ref())?;
    let evaluation_cache = crate::context::EvaluationCache::default();
    super::with_session_eval_context(
        session,
        super::password_policy::read(view)?,
        Some(variables),
        Some(&evaluation_cache),
        None,
        std::time::SystemTime::now(),
        |context| {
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
        },
    )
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

fn variable_bytes<'a>(values: impl Iterator<Item = (&'a String, &'a UserVariable)>) -> usize {
    values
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

// Registration follows successful validation of the saved SQL.
pub(super) fn register(
    session: &mut Session,
    name: String,
    source: String,
    parameters: usize,
) -> Result<()> {
    let count = session.sql_prepared.len() + usize::from(!session.sql_prepared.contains_key(&name));
    let bytes = session
        .sql_prepared
        .iter()
        .filter(|(key, _)| *key != &name)
        .map(|(key, (source, _))| key.len() + source.sql.len() + source.database.len())
        .sum::<usize>()
        + name.len()
        + source.len()
        + session.database.len();
    if count > MAX_STATEMENTS || bytes > MAX_REQUEST {
        return Err(Error::resource("SQL prepared statement budget exceeded"));
    }
    let source = Arc::new(Source {
        sql: source,
        database: session.database.clone(),
    });
    session.sql_prepared.insert(name, (source, parameters));
    Ok(())
}
