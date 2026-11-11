//! Implemented session and global settings; unrelated SETs use the SQL parser.
use super::{Error, MAX_REQUEST, Reply, Result, Session, roles};
use crate::types::{Cell, bad};
use sqlparser::{
    ast::{Expr, SelectItem, SetExpr, Statement, Value, Visit, VisitMut, Visitor, VisitorMut},
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};
use std::ops::ControlFlow;

fn word(token: Option<&Token>, value: &str) -> bool {
    matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(value))
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    if sql
        .trim_start()
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("select"))
        && sql.contains("@@")
    {
        return read_query(session, sql, params, prepare);
    }
    if !sql
        .trim_start()
        .get(..3)
        .is_some_and(|s| s.eq_ignore_ascii_case("set"))
    {
        return Ok(None);
    }
    if sql.len() > MAX_REQUEST {
        return Err(Error::resource("SQL exceeds 64 KiB"));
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
    if !word(tokens.first(), "set") {
        return Ok(None);
    }
    let mut index = 1;
    let mut global = false;
    if word(tokens.get(index), "global")
        || word(tokens.get(index), "session")
        || word(tokens.get(index), "local")
    {
        global = word(tokens.get(index), "global");
        index += 1;
    } else if word(tokens.get(index), "@@global")
        || word(tokens.get(index), "@@session")
        || word(tokens.get(index), "@@local")
    {
        global = word(tokens.get(index), "@@global");
        index += 1;
        if tokens.get(index) != Some(&Token::Period) {
            return Ok(None);
        }
        index += 1;
    }
    if let Some(Token::Word(name)) = tokens.get(index)
        && name.quote_style.is_none()
    {
        let name = name
            .value
            .strip_prefix("@@")
            .unwrap_or(&name.value)
            .to_ascii_lowercase();
        if let Some(setting) = setting(&name) {
            if global {
                return Err(Error::unsupported(
                    "global system settings are not implemented",
                ));
            }
            if prepare
                || !params.is_empty()
                || comments
                || tokens.get(index + 1) != Some(&Token::Eq)
                || tokens.len() != index + 3
            {
                return Err(Error::unsupported(
                    "system setting assignment options are not implemented",
                ));
            }
            let value = setting.convert(&tokens[index + 2])?;
            session.user_variables.insert(setting_key(&name), value);
            return Ok(Some(Reply {
                in_transaction: session.transaction.is_some(),
                ..Reply::default()
            }));
        }
    }
    let view_security = word(tokens.get(index), "view_security_type")
        || word(tokens.get(index), "@@view_security_type");
    if !view_security
        && !word(tokens.get(index), "enable_privilege_cache")
        && !word(tokens.get(index), "@@enable_privilege_cache")
    {
        return Ok(None);
    }
    if prepare
        || !params.is_empty()
        || comments
        || tokens.get(index + 1) != Some(&Token::Eq)
        || tokens.len() != index + 3
    {
        return Err(Error::unsupported(if view_security {
            "view security assignment options are not implemented"
        } else {
            "privilege cache assignment options are not implemented"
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

// SQL user-variable keys always start with '@'. Keep system settings in a
// distinct, bounded namespace until Session owns a field.
const SETTING_PREFIX: &str = "\0system-setting:";
const MAX_SETTING_STRING: usize = 4096;

#[derive(Clone, Copy)]
enum Setting {
    Bool(bool),
    ProbeLimit,
    FulltextAlgorithm,
}

fn setting(name: &str) -> Option<Setting> {
    Some(match name {
        "foreign_key_checks" => Setting::Bool(true),
        "experimental_fulltext_index"
        | "experimental_hnsw_index"
        | "experimental_ivf_index"
        | "ivf_preload_entries"
        | "fulltext_bloom_filter_pushdown" => Setting::Bool(false),
        "probe_limit" => Setting::ProbeLimit,
        "ft_relevancy_algorithm" => Setting::FulltextAlgorithm,
        _ => return None,
    })
}

fn setting_key(name: &str) -> String {
    format!("{SETTING_PREFIX}{name}")
}

impl Setting {
    fn default_value(self) -> Cell {
        match self {
            Self::Bool(value) => Cell::Int(i64::from(value)),
            Self::ProbeLimit => Cell::Int(5),
            Self::FulltextAlgorithm => Cell::Text("TF-IDF".into()),
        }
    }

    fn convert(self, token: &Token) -> Result<Cell> {
        // MO's doSetVar treats the evaluated boolean TRUE as DEFAULT; a
        // quoted 'TRUE' remains a string and goes through type conversion.
        if word(Some(token), "default") || word(Some(token), "true") {
            return Ok(self.default_value());
        }
        if word(Some(token), "null") {
            return match self {
                Self::Bool(_) => Ok(Cell::Int(1)),
                Self::FulltextAlgorithm => Ok(Cell::Text(String::new())),
                Self::ProbeLimit => Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: convert to the system variable int type failed",
                )),
            };
        }
        let raw = match token {
            Token::Word(w) if w.quote_style.is_none() => w.value.as_str(),
            Token::Number(value, _)
            | Token::SingleQuotedString(value)
            | Token::DoubleQuotedString(value) => value.as_str(),
            _ => {
                return Err(Error::unsupported(
                    "system setting expression is not implemented",
                ));
            }
        };
        match self {
            Self::Bool(_) => match raw.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => Ok(Cell::Int(1)),
                "off" | "false" | "0" => Ok(Cell::Int(0)),
                _ => Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: convert to the system variable bool type failed",
                )),
            },
            Self::ProbeLimit => {
                let value = raw
                    .parse::<i64>()
                    .ok()
                    .filter(|value| (1..=80_000).contains(value))
                    .ok_or_else(|| {
                        Error::new(
                            20101,
                            "HY000",
                            "internal error: convert to the system variable int type failed",
                        )
                    })?;
                Ok(Cell::Int(value))
            }
            Self::FulltextAlgorithm => {
                if !matches!(
                    token,
                    Token::SingleQuotedString(_) | Token::DoubleQuotedString(_)
                ) {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: convert to the system variable string type failed",
                    ));
                }
                if raw.len() > MAX_SETTING_STRING {
                    return Err(Error::resource("system setting string exceeds 4096 bytes"));
                }
                Ok(Cell::Text(raw.to_owned()))
            }
        }
    }
}

fn variable(expr: &Expr) -> Option<(String, bool)> {
    match expr {
        Expr::Identifier(name) if name.quote_style.is_none() => {
            Some((name.value.strip_prefix("@@")?.to_ascii_lowercase(), false))
        }
        Expr::CompoundIdentifier(parts)
            if parts.len() == 2 && parts.iter().all(|part| part.quote_style.is_none()) =>
        {
            let scope = &parts[0].value;
            if scope.eq_ignore_ascii_case("@@global") {
                Some((parts[1].value.to_ascii_lowercase(), true))
            } else if scope.eq_ignore_ascii_case("@@session")
                || scope.eq_ignore_ascii_case("@@local")
            {
                Some((parts[1].value.to_ascii_lowercase(), false))
            } else {
                None
            }
        }
        _ => None,
    }
}

struct HasSetting(bool);
impl Visitor for HasSetting {
    type Break = ();
    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        self.0 |= variable(expr).is_some_and(|(name, _)| setting(&name).is_some());
        ControlFlow::Continue(())
    }
}

enum Slot {
    Original(usize),
    Setting(Cell),
}

struct Rewrite<'a> {
    session: &'a Session,
    slots: Vec<Slot>,
    originals: usize,
    changed: bool,
}
impl VisitorMut for Rewrite<'_> {
    type Break = super::Error;
    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
        if let Some((name, global)) = variable(expr)
            && let Some(setting) = setting(&name)
        {
            if global {
                return ControlFlow::Break(Error::unsupported(
                    "global system settings are not implemented",
                ));
            }
            let value = self
                .session
                .user_variables
                .get(&setting_key(&name))
                .cloned()
                .unwrap_or_else(|| setting.default_value());
            self.slots.push(Slot::Setting(value));
            self.changed = true;
            *expr = Expr::Value(Value::Placeholder("?".into()));
        } else if let Expr::Value(Value::Placeholder(name)) = expr {
            if name != "?" {
                return ControlFlow::Break(Error::unsupported(
                    "only positional ? parameters are supported",
                ));
            }
            self.slots.push(Slot::Original(self.originals));
            self.originals += 1;
        }
        ControlFlow::Continue(())
    }
}

fn read_query(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    if sql.len() > MAX_REQUEST {
        return Err(Error::resource("SQL exceeds 64 KiB"));
    }
    let Ok(mut statement) = crate::sql::parse(sql) else {
        return Ok(None);
    };
    let Statement::Query(query) = &statement else {
        return Ok(None);
    };
    let mut labels = Vec::new();
    if let SetExpr::Select(select) = query.body.as_ref() {
        for (index, item) in select.projection.iter().enumerate() {
            let (expr, alias) = match item {
                SelectItem::UnnamedExpr(expr) => (expr, false),
                SelectItem::ExprWithAlias { expr, .. } => (expr, true),
                _ => continue,
            };
            let mut found = HasSetting(false);
            let _ = expr.visit(&mut found);
            if found.0 {
                let direct =
                    variable(expr).and_then(|(name, _)| setting(&name).map(|kind| (name, kind)));
                let label = if alias {
                    None
                } else if let Some((name, _)) = &direct {
                    Some(format!("@@{name}"))
                } else {
                    Some(expr.to_string())
                };
                labels.push((index, label, direct.map(|(_, kind)| kind)));
            }
        }
        if !labels.is_empty()
            && select.projection.iter().any(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
                )
            })
        {
            return Err(Error::unsupported(
                "session setting projections mixed with wildcard are not implemented",
            ));
        }
    }
    let mut rewrite = Rewrite {
        session,
        slots: Vec::new(),
        originals: 0,
        changed: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut statement, &mut rewrite) {
        return Err(error);
    }
    if !rewrite.changed {
        return Ok(None);
    }
    if prepare {
        return Err(Error::unsupported(
            "preparing session settings is not implemented",
        ));
    }
    if rewrite.originals != params.len() {
        return Err(bad("parameter count mismatch"));
    }
    let bound = rewrite
        .slots
        .into_iter()
        .map(|slot| match slot {
            Slot::Original(index) => params[index].clone(),
            Slot::Setting(value) => value,
        })
        .collect::<Vec<_>>();
    let originals = rewrite.originals;
    let tokens = Tokenizer::new(&MySqlDialect {}, sql)
        .tokenize()
        .map_err(|e| bad(e.to_string()))?;
    if tokens.iter().any(|token| {
        matches!(
            token,
            Token::Whitespace(
                Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)
            )
        )
    }) {
        return Err(Error::unsupported(
            "comments with session settings are not implemented",
        ));
    }
    let rewritten = statement.to_string();
    if crate::sql::parse(&rewritten).ok().as_ref() != Some(&statement) {
        return Err(Error::unsupported(
            "session setting query cannot be safely rewritten",
        ));
    }
    let mut reply = session.execute_inner(&rewritten, &bound, false)?;
    for (index, label, direct) in labels {
        if let Some(column) = reply.columns.get_mut(index) {
            if let Some(label) = label {
                column.name = label;
            }
            if let Some(kind) = direct {
                match kind {
                    Setting::Bool(_) => column.kind = "system_bool".into(),
                    Setting::ProbeLimit => column.kind = "system_variable".into(),
                    Setting::FulltextAlgorithm => (),
                }
            }
        }
    }
    reply.parameters = originals;
    Ok(Some(reply))
}
