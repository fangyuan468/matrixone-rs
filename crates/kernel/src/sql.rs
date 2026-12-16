use crate::bind::validate_expr;
use crate::context::{GroupBindings, GroupExpressions};
use crate::schema::{ident, schema};
use crate::types::*;
use sqlparser::{
    ast::*,
    dialect::{Dialect, MySqlDialect, Precedence},
    keywords::Keyword,
    parser::{Parser, ParserError},
    tokenizer::{Span, Token, TokenWithSpan, Tokenizer, Whitespace, Word},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::ControlFlow,
};

mod executable_comment;

pub(crate) use executable_comment::expand as executable_comment_sql;

/// MatrixOne source annotations describe the submitted SQL. Special statement
/// handlers need its first token, while history and result capture need the
/// original annotated text.
pub(crate) fn without_source_tag(sql: &str) -> &str {
    let Some((tag, statement)) = sql
        .trim_start()
        .strip_prefix("/*")
        .and_then(|body| body.split_once("*/"))
    else {
        return sql;
    };
    if source_tag(tag) {
        statement.trim_start()
    } else {
        sql
    }
}

fn source_tag(tag: &str) -> bool {
    ["cloud_nonuser", "cloud_user", "save_result"]
        .iter()
        .any(|known| tag.trim().eq_ignore_ascii_case(known))
}

/// Preserve original spelling. Use token locations so marker-like text in a
/// quoted name and semicolons inside comments are ordinary statement bytes.
pub(crate) fn database_source(sql: &str) -> Result<String> {
    if !sql.contains("/*") && !sql.contains(';') {
        return Ok(sql.trim().to_owned());
    }
    let mut out = String::new();
    let mut copied = 0;
    let mut chars = sql.char_indices();
    let (mut line, mut column) = (1, 1);
    for token in tokenize(sql, false)? {
        let delimiter = token.token == Token::SemiColon;
        if !delimiter
            && !matches!(&token.token, Token::Whitespace(Whitespace::MultiLineComment(body)) if source_tag(body))
        {
            continue;
        }
        let location = token.span.start;
        let pos = loop {
            let (pos, ch) = chars
                .next()
                .ok_or_else(|| bad("invalid database SQL location"))?;
            let at_start = (line, column) == (location.line, location.column);
            if ch == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
            if at_start {
                break pos;
            }
        };
        out.push_str(&sql[copied..pos]);
        if delimiter {
            return Ok(out.trim().to_owned());
        }
        copied = pos
            + sql[pos..]
                .find("*/")
                .ok_or_else(|| bad("invalid source annotation"))?
            + 2;
    }
    out.push_str(&sql[copied..]);
    Ok(out.trim().to_owned())
}

// sqlparser 0.53 parses DIV with parse_expr().unwrap(), which both changes
// associativity and can panic on malformed input. Preserve the MySQL dialect's
// other hooks while using its precedence-aware, fallible expression parser.
#[derive(Debug)]
struct MoDialect {
    // Function AST Display renders POSITION(a, b). Accept that spelling only
    // for our sanitized shape round-trip; MO's public grammar requires IN.
    canonical: bool,
}

const MAX_EXPRESSION_DEPTH: usize = 128;
const MAX_BOOLEAN_CHAIN_OPERANDS: usize = 512;
const BOOLEAN_CHAIN_REBALANCE_THRESHOLD: usize = 16;
const EXPRESSION_DEPTH_ERROR: &str = "SQL expression depth exceeds 128";
const BOOLEAN_CHAIN_ERROR: &str = "SQL boolean chain exceeds 512 operands";
const UPDATE_LIMIT_MARKER: &str = "__mors_update_limit";
const UPDATE_ORDER_MARKER: &str = "__mors_update_order";
const UPDATE_ORDER_ASC_MARKER: &str = "__mors_update_order_asc";
const UPDATE_ORDER_DESC_MARKER: &str = "__mors_update_order_desc";
const UPDATE_ORDER_NULLS_FIRST_SUFFIX: &str = "_nulls_first";
const UPDATE_ORDER_NULLS_LAST_SUFFIX: &str = "_nulls_last";
const PARENTHESIZED_IN_SET_MARKER: &str = "__mors_parenthesized_in_set";
const INDEX_HINT_MARKER_PREFIX: &str = "__mors_mysql_index_hint_";

// sqlparser has no MO rank option field. Admit the supported root form at the
// token boundary and preserve its meaning on the query AST; do not discard it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RankMode {
    Default,
    Pre,
    Post,
    Force,
}

fn normalize_rank(tokens: &mut Vec<TokenWithSpan>) -> Result<Option<RankMode>> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(i)
        })
        .collect::<Vec<_>>();
    let is_word = |index: usize, expected: &str| {
        matches!(&tokens[index].token,
        Token::Word(word) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
    };
    let mut depth = 0usize;
    let mut rank = None;
    for n in 0..positions.len() {
        match tokens[positions[n]].token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
        if n + 3 < positions.len()
            && is_word(positions[n], "BY")
            && is_word(positions[n + 1], "RANK")
            && is_word(positions[n + 2], "WITH")
            && is_word(positions[n + 3], "OPTION")
        {
            if depth != 0 || rank.is_some() {
                return Err(Error::unsupported(
                    "nested or multiple BY RANK clauses are not implemented",
                ));
            }
            rank = Some(n);
        }
    }
    let Some(n) = rank else {
        return Ok(None);
    };
    let end = if positions
        .last()
        .is_some_and(|&i| tokens[i].token == Token::SemiColon)
    {
        positions.len() - 1
    } else {
        positions.len()
    };
    let mut mode = RankMode::Default;
    let mut i = n + 4;
    while i < end {
        let value = match &tokens[positions[i]].token {
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value,
            _ => return Err(Error::unsupported("BY RANK requires string options")),
        };
        let Some((key, value)) = value.split_once('=') else {
            return Err(Error::unsupported("invalid BY RANK option"));
        };
        if value.contains('=') {
            return Err(Error::unsupported("invalid BY RANK option"));
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "mode" => {
                mode = match value.trim().to_ascii_lowercase().as_str() {
                    "pre" => RankMode::Pre,
                    "post" => RankMode::Post,
                    "force" => RankMode::Force,
                    _ => return Err(Error::unsupported("unsupported BY RANK mode")),
                };
            }
            // The fixed MO revision parses this option but its planner does not read it.
            "fudge_factor" => {}
            _ => return Err(Error::unsupported("unsupported BY RANK option")),
        }
        i += 1;
        if i < end {
            if tokens[positions[i]].token != Token::Comma || i + 1 == end {
                return Err(Error::unsupported("invalid BY RANK option list"));
            }
            i += 1;
        }
    }
    if i == n + 4 {
        return Err(Error::unsupported("BY RANK requires options"));
    }
    tokens.drain(positions[n]..positions[end - 1] + 1);
    Ok(Some(mode))
}

pub(crate) fn rank_mode(query: &Query) -> Option<RankMode> {
    match query.limit_by.as_slice() {
        [Expr::Value(Value::Number(value, false))] => match value.as_str() {
            "0" => Some(RankMode::Pre),
            "1" => Some(RankMode::Post),
            "2" => Some(RankMode::Force),
            "3" => Some(RankMode::Default),
            _ => None,
        },
        _ => None,
    }
}

// Parser recursion limits do not bound left-associative ASTs. Check before
// parse_infix clones its left operand, and again before binding/displaying ASTs.
#[derive(Clone, Copy, PartialEq)]
enum BooleanChain {
    And,
    Or,
}
impl BooleanChain {
    fn new(operator: &BinaryOperator) -> Option<Self> {
        match operator {
            BinaryOperator::And => Some(Self::And),
            BinaryOperator::Or => Some(Self::Or),
            _ => None,
        }
    }
    fn matches(self, operator: &BinaryOperator) -> bool {
        Self::new(operator) == Some(self)
    }
}

#[derive(Clone, Copy)]
enum ExpressionDepthError {
    Depth,
    BooleanWidth,
}
impl ExpressionDepthError {
    fn message(self) -> &'static str {
        match self {
            Self::Depth => EXPRESSION_DEPTH_ERROR,
            Self::BooleanWidth => BOOLEAN_CHAIN_ERROR,
        }
    }
}

fn boolean_chain_operands(root: &Expr, chain: BooleanChain) -> usize {
    let mut pending = vec![root];
    let mut operands = 0;
    while let Some(expr) = pending.pop() {
        let mut expr = expr;
        while let Expr::Nested(inner) = expr {
            expr = inner;
        }
        if let Expr::BinaryOp { left, op, right } = expr
            && chain.matches(op)
        {
            pending.push(right);
            pending.push(left);
        } else {
            operands += 1;
            if operands > MAX_BOOLEAN_CHAIN_OPERANDS {
                break;
            }
        }
    }
    operands
}

fn boolean_chain_too_wide(root: &Expr, chain: BooleanChain) -> bool {
    boolean_chain_operands(root, chain) > MAX_BOOLEAN_CHAIN_OPERANDS
}

// Clone operands instead of a left-deep chain, then keep every later visitor
// and Drop on a logarithmic-depth tree. Leaf order remains left to right.
fn cloned_boolean_operands(root: &Expr, chain: BooleanChain) -> Vec<Expr> {
    let mut pending = vec![root];
    let mut operands = Vec::new();
    while let Some(expr) = pending.pop() {
        let mut expr = expr;
        while let Expr::Nested(inner) = expr {
            expr = inner;
        }
        if let Expr::BinaryOp { left, op, right } = expr
            && chain.matches(op)
        {
            pending.push(right);
            pending.push(left);
        } else {
            operands.push(expr.clone());
        }
    }
    operands
}

fn balanced_boolean_chain(mut operands: Vec<Expr>, chain: BooleanChain) -> Expr {
    let op = match chain {
        BooleanChain::And => BinaryOperator::And,
        BooleanChain::Or => BinaryOperator::Or,
    };
    while operands.len() > 1 {
        let mut combined = Vec::with_capacity(operands.len().div_ceil(2));
        let mut current = operands.into_iter();
        while let Some(left) = current.next() {
            if let Some(right) = current.next() {
                combined.push(Expr::BinaryOp {
                    left: Box::new(left),
                    op: op.clone(),
                    right: Box::new(right),
                });
            } else {
                combined.push(left);
            }
        }
        operands = combined;
    }
    operands.pop().expect("boolean chain has operands")
}

struct ExpressionDepth {
    depth: usize,
    frames: Vec<(bool, Option<BooleanChain>)>,
}
impl ExpressionDepth {
    fn new() -> Self {
        Self {
            depth: 0,
            frames: Vec::new(),
        }
    }
}
impl Visitor for ExpressionDepth {
    type Break = ExpressionDepthError;

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<ExpressionDepthError> {
        let parent = self.frames.last().and_then(|frame| frame.1);
        let (increment, chain) = match expr {
            Expr::Nested(_) if parent.is_some() => (false, parent),
            Expr::BinaryOp { op, .. } => {
                if let Some(chain) = BooleanChain::new(op) {
                    let continuation = parent == Some(chain);
                    if !continuation && boolean_chain_too_wide(expr, chain) {
                        return ControlFlow::Break(ExpressionDepthError::BooleanWidth);
                    }
                    (!continuation, Some(chain))
                } else {
                    (true, None)
                }
            }
            _ => (true, None),
        };
        if increment {
            self.depth += 1;
        }
        if self.depth > MAX_EXPRESSION_DEPTH {
            return ControlFlow::Break(ExpressionDepthError::Depth);
        }
        self.frames.push((increment, chain));
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, _: &Expr) -> ControlFlow<ExpressionDepthError> {
        if let Some((increment, _)) = self.frames.pop()
            && increment
        {
            self.depth -= 1;
        }
        ControlFlow::Continue(())
    }
}

// sqlparser 0.53 gates INTERVAL qualifiers on its built-in keyword list, so
// MO's compound units never reach DateTimeField::Custom. Keep the parser's AST
// and precision handling while admitting those unquoted identifiers here.
fn parse_mo_interval(parser: &mut Parser) -> std::result::Result<Expr, ParserError> {
    parser.next_token();
    let value = parser.parse_expr()?;
    let leading_field = if parser.next_token_is_temporal_unit() {
        Some(parser.parse_date_time_field()?)
    } else if matches!(
        parser.peek_token().token,
        Token::Word(ref word) if word.quote_style.is_none()
    ) {
        Some(DateTimeField::Custom(parser.parse_identifier(false)?))
    } else {
        return Err(ParserError::ParserError(
            "INTERVAL requires a unit after the literal value".into(),
        ));
    };
    let (leading_precision, last_field, fractional_seconds_precision) =
        if leading_field == Some(DateTimeField::Second) {
            let (leading_precision, fractional_seconds_precision) =
                parser.parse_optional_precision_scale()?;
            (leading_precision, None, fractional_seconds_precision)
        } else {
            let leading_precision = parser.parse_optional_precision()?;
            let last_field = if parser.parse_keyword(Keyword::TO) {
                let field = parser.parse_date_time_field()?;
                parser.parse_optional_precision()?;
                Some(field)
            } else {
                None
            };
            (leading_precision, last_field, None)
        };
    Ok(Expr::Interval(Interval {
        value: Box::new(value),
        leading_field,
        leading_precision,
        last_field,
        fractional_seconds_precision,
    }))
}

fn mysql_insert_set_ahead(parser: &mut Parser) -> bool {
    if !matches!(parser.peek_token().token, Token::Word(ref word)
        if word.keyword == Keyword::INSERT && word.quote_style.is_none())
    {
        return false;
    }
    // sqlparser 0.53 has no INSERT SET node. Recognize only the statement
    // prefix; ordinary INSERT ... (columns) / SELECT / VALUES stays upstream.
    for index in 1..16 {
        match parser.peek_nth_token(index).token {
            Token::Word(ref word) if word.keyword == Keyword::SET && word.quote_style.is_none() => {
                return true;
            }
            Token::Word(ref word) if matches!(word.keyword, Keyword::SELECT | Keyword::VALUES) => {
                return false;
            }
            Token::LParen | Token::EOF => return false,
            _ => (),
        }
    }
    false
}

fn parse_mysql_insert_set(parser: &mut Parser) -> std::result::Result<Statement, ParserError> {
    parser.expect_keyword(Keyword::INSERT)?;
    let ignore = parser.parse_keyword(Keyword::IGNORE);
    let into = parser.parse_keyword(Keyword::INTO);
    let table = parser.parse_keyword(Keyword::TABLE);
    let table_name = parser.parse_object_name(false)?;
    parser.expect_keyword(Keyword::SET)?;
    let assignments = parser.parse_comma_separated(Parser::parse_assignment)?;
    let mut columns = Vec::with_capacity(assignments.len());
    let mut values = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let AssignmentTarget::ColumnName(name) = assignment.target else {
            return Err(ParserError::ParserError(
                "INSERT SET requires column assignments".into(),
            ));
        };
        let [column] = name.0.as_slice() else {
            return Err(ParserError::ParserError(
                "INSERT SET requires unqualified column names".into(),
            ));
        };
        columns.push(column.clone());
        values.push(assignment.value);
    }
    let on = if parser.parse_keyword(Keyword::ON) {
        parser.expect_keyword(Keyword::DUPLICATE)?;
        parser.expect_keyword(Keyword::KEY)?;
        parser.expect_keyword(Keyword::UPDATE)?;
        Some(OnInsert::DuplicateKeyUpdate(
            parser.parse_comma_separated(Parser::parse_assignment)?,
        ))
    } else {
        None
    };
    Ok(Statement::Insert(Insert {
        or: None,
        ignore,
        into,
        table_name,
        table_alias: None,
        columns,
        overwrite: false,
        source: Some(Box::new(bare_query(SetExpr::Values(Values {
            explicit_row: false,
            rows: vec![values],
        })))),
        partitioned: None,
        after_columns: vec![],
        table,
        on,
        returning: None,
        replace_into: false,
        priority: None,
        insert_alias: None,
    }))
}

fn nested_update_source(table: TableWithJoins) -> TableFactor {
    if table.joins.is_empty() {
        table.relation
    } else {
        TableFactor::NestedJoin {
            table_with_joins: Box::new(table),
            alias: None,
        }
    }
}

fn parse_mo_update_from(parser: &mut Parser) -> std::result::Result<TableWithJoins, ParserError> {
    let mut table = parser.parse_table_and_joins()?;
    while parser.consume_token(&Token::Comma) {
        // Comma has lower precedence than the explicit JOIN to its right.
        // Preserve that tree instead of flattening it into the preceding FROM.
        let right = parser.parse_table_and_joins()?;
        table.joins.push(Join {
            relation: nested_update_source(right),
            global: false,
            join_operator: JoinOperator::CrossJoin,
        });
    }
    Ok(table)
}

fn parse_mo_update(parser: &mut Parser) -> std::result::Result<(Statement, bool), ParserError> {
    let mut table = parser.parse_table_and_joins()?;
    let mut comma_targets = false;
    while parser.consume_token(&Token::Comma) {
        comma_targets = true;
        let right = parser.parse_table_and_joins()?;
        table.joins.push(Join {
            relation: right.relation,
            global: false,
            join_operator: JoinOperator::CrossJoin,
        });
        table.joins.extend(right.joins);
    }
    parser.expect_keyword(Keyword::SET)?;
    let assignments = parser.parse_comma_separated(Parser::parse_assignment)?;
    let from = if parser.parse_keyword(Keyword::FROM) {
        Some(parse_mo_update_from(parser)?)
    } else {
        None
    };
    let selection = if parser.parse_keyword(Keyword::WHERE) {
        Some(parser.parse_expr()?)
    } else {
        None
    };
    let returning = if parser.parse_keyword(Keyword::RETURNING) {
        Some(parser.parse_comma_separated(Parser::parse_select_item)?)
    } else {
        None
    };
    Ok((
        Statement::Update {
            table,
            assignments,
            from,
            selection,
            returning,
            or: None,
        },
        comma_targets,
    ))
}

fn parse_mo_update_statement(parser: &mut Parser) -> std::result::Result<Statement, ParserError> {
    parser.expect_keyword(Keyword::UPDATE)?;
    let (mut statement, comma_targets) = parse_mo_update(parser)?;
    let Statement::Update {
        returning: returning @ None,
        from,
        ..
    } = &mut statement
    else {
        return Ok(statement);
    };
    let allows_order_and_limit = from.is_none();
    let mut markers =
        if allows_order_and_limit && parser.parse_keywords(&[Keyword::ORDER, Keyword::BY]) {
            parser
                .parse_comma_separated(Parser::parse_order_by_expr)?
                .into_iter()
                .map(|item| {
                    if item.with_fill.is_some() {
                        return Err(ParserError::ParserError(
                            "UPDATE ORDER BY WITH FILL is not implemented".into(),
                        ));
                    }
                    let mut marker = match item.asc {
                        None => UPDATE_ORDER_MARKER,
                        Some(true) => UPDATE_ORDER_ASC_MARKER,
                        Some(false) => UPDATE_ORDER_DESC_MARKER,
                    }
                    .to_owned();
                    match item.nulls_first {
                        Some(true) => marker.push_str(UPDATE_ORDER_NULLS_FIRST_SUFFIX),
                        Some(false) => marker.push_str(UPDATE_ORDER_NULLS_LAST_SUFFIX),
                        None => {}
                    }
                    Ok(SelectItem::ExprWithAlias {
                        expr: item.expr,
                        alias: Ident::with_quote('[', marker),
                    })
                })
                .collect::<std::result::Result<Vec<_>, ParserError>>()?
        } else {
            Vec::new()
        };
    // MO accepts LIMIT for one table_reference, including a JOIN with multiple
    // write targets. Its comma-separated table_references production has no LIMIT.
    if allows_order_and_limit && !comma_targets && parser.parse_keyword(Keyword::LIMIT) {
        // sqlparser 0.53 has no UPDATE ORDER BY or LIMIT fields. Carry the
        // real expressions only until classify extracts them. The bracket
        // quote style cannot be produced by the MySQL lexer.
        markers.push(SelectItem::ExprWithAlias {
            expr: parser.parse_expr()?,
            alias: Ident::with_quote('[', UPDATE_LIMIT_MARKER),
        });
    }
    if !markers.is_empty() {
        *returning = Some(markers);
    }
    Ok(statement)
}

fn alter_table_custom_operation_ahead(parser: &mut Parser) -> bool {
    if !matches!(parser.peek_token().token, Token::Word(ref word)
        if word.keyword == Keyword::ALTER && word.quote_style.is_none())
        || !matches!(parser.peek_nth_token(1).token, Token::Word(ref word)
            if word.keyword == Keyword::TABLE && word.quote_style.is_none())
    {
        return false;
    }
    for index in 2.. {
        match parser.peek_nth_token(index).token {
            Token::Word(ref word)
                if word.keyword == Keyword::DROP && word.quote_style.is_none() =>
            {
                if matches!(parser.peek_nth_token(index + 1).token, Token::Word(ref next)
                    if matches!(next.keyword, Keyword::INDEX | Keyword::KEY)
                        && next.quote_style.is_none())
                    || (matches!(parser.peek_nth_token(index + 1).token, Token::Word(ref next)
                        if next.keyword == Keyword::FOREIGN && next.quote_style.is_none())
                        && matches!(parser.peek_nth_token(index + 2).token, Token::Word(ref next)
                            if next.keyword == Keyword::KEY && next.quote_style.is_none()))
                {
                    return true;
                }
            }
            Token::SemiColon | Token::EOF => return false,
            _ => (),
        }
    }
    false
}

fn parse_mo_alter_table_operation(
    parser: &mut Parser,
) -> std::result::Result<AlterTableOperation, ParserError> {
    if matches!(parser.peek_token().token, Token::Word(ref word)
        if word.keyword == Keyword::DROP && word.quote_style.is_none())
    {
        parser.next_token();
        if parser.parse_keyword(Keyword::INDEX) || parser.parse_keyword(Keyword::KEY) {
            let name = parser_index_identifier(parser, "ALTER TABLE DROP INDEX")?;
            // sqlparser 0.53 has no ALTER DROP INDEX node. Preserve the name
            // in an internal DropColumn marker until classify extracts it;
            // the MySQL lexer cannot produce this bracket quote style.
            return Ok(AlterTableOperation::DropColumn {
                column_name: Ident {
                    quote_style: Some('['),
                    ..name
                },
                if_exists: false,
                cascade: false,
            });
        }
        if parser.parse_keywords(&[Keyword::FOREIGN, Keyword::KEY]) {
            let name = parser_index_identifier(parser, "ALTER TABLE DROP FOREIGN KEY")?;
            return Ok(AlterTableOperation::DropConstraint {
                name: Ident {
                    quote_style: Some('['),
                    ..name
                },
                if_exists: false,
                cascade: false,
            });
        }
        parser.prev_token();
    }
    parser.parse_alter_table_operation()
}

fn parse_mo_alter_table(parser: &mut Parser) -> std::result::Result<Statement, ParserError> {
    parser.expect_keyword(Keyword::ALTER)?;
    parser.expect_keyword(Keyword::TABLE)?;
    let if_exists = parser.parse_keywords(&[Keyword::IF, Keyword::EXISTS]);
    let only = parser.parse_keyword(Keyword::ONLY);
    let name = parser.parse_object_name(false)?;
    let on_cluster = if parser.parse_keywords(&[Keyword::ON, Keyword::CLUSTER]) {
        Some(parser.parse_identifier(false)?)
    } else {
        None
    };
    let operations = parser.parse_comma_separated(parse_mo_alter_table_operation)?;
    let location = if parser.parse_keyword(Keyword::LOCATION) {
        Some(HiveSetLocation {
            has_set: false,
            location: parser.parse_identifier(false)?,
        })
    } else if parser.parse_keywords(&[Keyword::SET, Keyword::LOCATION]) {
        Some(HiveSetLocation {
            has_set: true,
            location: parser.parse_identifier(false)?,
        })
    } else {
        None
    };
    Ok(Statement::AlterTable {
        name,
        if_exists,
        only,
        operations,
        location,
        on_cluster,
    })
}

fn alter_drop_index_name(operation: &AlterTableOperation) -> Option<&Ident> {
    match operation {
        AlterTableOperation::DropColumn {
            column_name,
            if_exists: false,
            cascade: false,
        } if column_name.quote_style == Some('[') => Some(column_name),
        _ => None,
    }
}

fn alter_drop_foreign_key_name(operation: &AlterTableOperation) -> Option<&Ident> {
    match operation {
        AlterTableOperation::DropConstraint {
            name,
            if_exists: false,
            cascade: false,
        } if name.quote_style == Some('[') => Some(name),
        _ => None,
    }
}

fn with_write_ahead(parser: &mut Parser) -> bool {
    if !matches!(parser.peek_token().token, Token::Word(ref word)
        if word.keyword == Keyword::WITH && word.quote_style.is_none())
    {
        return false;
    }
    let mut depth = 0usize;
    for index in 1.. {
        match parser.peek_nth_token(index).token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Word(ref word)
                if depth == 0
                    && matches!(word.keyword, Keyword::UPDATE | Keyword::DELETE)
                    && word.quote_style.is_none() =>
            {
                return true;
            }
            Token::Word(ref word)
                if depth == 0
                    && matches!(
                        word.keyword,
                        Keyword::SELECT | Keyword::VALUES | Keyword::INSERT
                    )
                    && word.quote_style.is_none() =>
            {
                return false;
            }
            Token::EOF => return false,
            _ => (),
        }
    }
    false
}

fn parse_mo_with_write(parser: &mut Parser) -> std::result::Result<Statement, ParserError> {
    let with_token = parser.expect_keyword(Keyword::WITH)?;
    let recursive = parser.parse_keyword(Keyword::RECURSIVE);
    let cte_tables = parser.parse_comma_separated(Parser::parse_cte)?;
    let write = if parser.parse_keyword(Keyword::DELETE) {
        parser.parse_delete()?
    } else {
        parse_mo_update_statement(parser)?
    };
    // sqlparser uses this statement-valued body for WITH UPDATE; it is
    // unwrapped before classification for both write statements.
    let mut query = bare_query(SetExpr::Update(write));
    query.with = Some(With {
        with_token: with_token.into(),
        recursive,
        cte_tables,
    });
    Ok(Statement::Query(Box::new(query)))
}

#[derive(Clone)]
struct CteSource {
    query: Query,
    alias: TableAlias,
    id: Option<CteId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CteId {
    pub(crate) scope: usize,
    pub(crate) ordinal: usize,
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)] // Retained for the D2 planner, not yet used by execution.
pub(crate) struct CteReference {
    pub(crate) factor: usize,
    pub(crate) id: CteId,
    pub(crate) select_position: Option<(u64, u64)>,
    pub(crate) source_index: usize,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // Retained for the D2 planner, not yet used by execution.
pub(crate) struct CteDeclaration {
    pub(crate) id: CteId,
    pub(crate) query: Query,
    pub(crate) input: Query,
    pub(crate) alias: TableAlias,
    pub(crate) references: Vec<CteReference>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // Retained for the D2 planner, not yet used by execution.
pub(crate) struct ReadSelectCtes {
    pub(crate) root: Query,
    pub(crate) references: Vec<CteReference>,
    pub(crate) declarations: Vec<CteDeclaration>,
    expanded: Option<Query>,
}

impl ReadSelectCtes {
    // An additional bound-input check must not evaluate session variables,
    // volatile functions or dependent subqueries while merely planning.
    pub(crate) fn inputs_safe_to_recheck(&self) -> bool {
        struct Safe;
        impl Visitor for Safe {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                match expr {
                    Expr::Identifier(id) if crate::bind::is_unquoted_variable(id) => {
                        ControlFlow::Break(())
                    }
                    Expr::CompoundIdentifier(ids)
                        if ids.first().is_some_and(crate::bind::is_unquoted_variable) =>
                    {
                        ControlFlow::Break(())
                    }
                    Expr::Function(function)
                        if !["sum", "min", "max", "count", "avg"]
                            .iter()
                            .any(|name| function.name.to_string().eq_ignore_ascii_case(name)) =>
                    {
                        ControlFlow::Break(())
                    }
                    Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                        ControlFlow::Break(())
                    }
                    _ => ControlFlow::Continue(()),
                }
            }
        }
        self.declarations
            .iter()
            .all(|declaration| declaration.input.visit(&mut Safe).is_continue())
    }
}

// Inline a non-recursive CTE as the existing derived-source boundary. CTE
// definitions are expanded in declaration order with only earlier names in
// scope. A freshly inlined definition is already self-contained, so its nested
// queries must not be expanded again in the outer statement's wider scope.
struct ExpandCtes<'a> {
    sources: &'a HashMap<String, CteSource>,
    query_depth: usize,
    inlined_depth: Option<usize>,
    inline_next_query: bool,
    factor: usize,
    references: Vec<CteReference>,
    query_positions: Vec<(Option<(u64, u64)>, usize)>,
    record_positions: bool,
}

impl ExpandCtes<'_> {
    fn new(sources: &HashMap<String, CteSource>) -> ExpandCtes<'_> {
        ExpandCtes {
            sources,
            query_depth: 0,
            inlined_depth: None,
            inline_next_query: false,
            factor: 0,
            references: Vec::new(),
            query_positions: Vec::new(),
            record_positions: sources.values().any(|source| source.id.is_some()),
        }
    }
}

impl VisitorMut for ExpandCtes<'_> {
    type Break = Error;

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
        if self.record_positions {
            let position = match query.body.as_ref() {
                SetExpr::Select(select)
                    if select.from.iter().all(|table| {
                        !matches!(table.relation, TableFactor::NestedJoin { .. })
                            && table.joins.iter().all(|join| {
                                !matches!(join.relation, TableFactor::NestedJoin { .. })
                            })
                    }) =>
                {
                    let start = select.select_token.0.span.start;
                    (start.line != 0 && start.column != 0).then_some((start.line, start.column))
                }
                _ => None,
            };
            self.query_positions.push((position, 0));
        }
        self.query_depth += 1;
        if self.inline_next_query {
            self.inlined_depth = Some(self.query_depth);
            self.inline_next_query = false;
        }
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
        if self.inlined_depth == Some(self.query_depth) {
            self.inlined_depth = None;
        }
        self.query_depth -= 1;
        if self.record_positions {
            self.query_positions.pop();
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
        if self.inlined_depth.is_some() {
            return ControlFlow::Continue(());
        }
        let factor_index = self.factor;
        self.factor += 1;
        let (select_position, source_index) =
            if let Some((position, index)) = self.query_positions.last_mut() {
                let result = (*position, *index);
                *index += 1;
                result
            } else {
                (None, 0)
            };
        let TableFactor::Table {
            name,
            alias,
            args,
            with_hints,
            version,
            with_ordinality,
            partitions,
            json_path,
        } = factor
        else {
            return ControlFlow::Continue(());
        };
        let [name] = name.0.as_slice() else {
            return ControlFlow::Continue(());
        };
        let Some(source) = self
            .sources
            .get(&crate::schema::fold_name(&name.value))
            .cloned()
        else {
            return ControlFlow::Continue(());
        };
        if args.is_some()
            || !with_hints.is_empty()
            || version.is_some()
            || *with_ordinality
            || !partitions.is_empty()
            || json_path.is_some()
        {
            return ControlFlow::Break(Error::unsupported(
                "CTE relation options are not implemented",
            ));
        }
        if let Some(id) = source.id {
            self.references.push(CteReference {
                factor: factor_index,
                id,
                select_position,
                source_index,
            });
        }
        let alias = match alias {
            Some(alias) => TableAlias {
                name: alias.name.clone(),
                columns: if alias.columns.is_empty() {
                    source.alias.columns.clone()
                } else {
                    alias.columns.clone()
                },
            },
            None => source.alias,
        };
        *factor = TableFactor::Derived {
            lateral: false,
            subquery: Box::new(source.query),
            alias: Some(alias),
        };
        self.inline_next_query = true;
        ControlFlow::Continue(())
    }
}

// MO detects a recursive member in the right SELECT of UNION ALL when
// binding the CTE. An unused declaration is checked before FOR UPDATE is set.
fn binds_direct_recursive_cte(body: &SetExpr, with: &With) -> bool {
    fn references(select: &Select, name: &str) -> usize {
        fn count(source: &TableFactor, name: &str) -> usize {
            match source {
                TableFactor::Table {
                    name: source,
                    args: None,
                    ..
                } if matches!(source.0.as_slice(), [source] if crate::schema::name_eq(&source.value, name)) => {
                    1
                }
                TableFactor::NestedJoin {
                    table_with_joins, ..
                } => count_join(table_with_joins, name),
                _ => 0,
            }
        }
        fn count_join(source: &TableWithJoins, name: &str) -> usize {
            count(&source.relation, name)
                + source
                    .joins
                    .iter()
                    .map(|join| count(&join.relation, name))
                    .sum::<usize>()
        }
        select
            .from
            .iter()
            .map(|source| count_join(source, name))
            .sum()
    }
    let SetExpr::Select(root) = body else {
        return false;
    };
    let [cte] = with.cte_tables.as_slice() else {
        return false;
    };
    let name = &cte.alias.name.value;
    if cte.query.with.is_some() || cte.query.order_by.is_some() || references(root, name) == 0 {
        return false;
    }
    let SetExpr::SetOperation {
        op: SetOperator::Union,
        set_quantifier: SetQuantifier::All,
        left,
        right,
    } = cte.query.body.as_ref()
    else {
        return false;
    };
    matches!(left.as_ref(), SetExpr::Select(anchor) if references(anchor, name) == 0)
        && matches!(right.as_ref(), SetExpr::Select(member)
            if matches!(member.from.as_slice(), [source]
                if matches!(source.relation, TableFactor::Table { args: None, .. })
                    && source.joins.iter().all(|join|
                        matches!(join.join_operator, JoinOperator::Inner(_) | JoinOperator::CrossJoin)
                            && matches!(join.relation, TableFactor::Table { args: None, .. })))
                && references(member, name) == 1)
}

// MatrixOne query_builder.go strips parenthesized selects before binding
// ORDER BY and LIMIT. Keep a UNION operand's clauses local to its branch.
pub(crate) fn flatten_select(query: &mut Query) -> Result<()> {
    while let SetExpr::Query(inner) = query.body.as_mut() {
        if query.with.is_some()
            || !query.locks.is_empty()
            || !query.limit_by.is_empty()
            || query.fetch.is_some()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
            || !inner.locks.is_empty()
        {
            return Err(Error::unsupported(
                "parenthesized query clause is not implemented",
            ));
        }
        if query.order_by.is_some() && inner.order_by.is_some() {
            return Err(Error::new(
                1149,
                "HY000",
                "SQL syntax error: multiple ORDER BY clauses not allowed",
            ));
        }
        if (query.limit.is_some() || query.offset.is_some())
            && (inner.limit.is_some() || inner.offset.is_some())
        {
            return Err(Error::new(
                1149,
                "HY000",
                "SQL syntax error: multiple LIMIT clauses not allowed",
            ));
        }
        let SetExpr::Query(mut next) = *std::mem::replace(
            &mut query.body,
            Box::new(SetExpr::Select(Box::new(empty_select()))),
        ) else {
            unreachable!()
        };
        next.order_by = next.order_by.or(query.order_by.take());
        next.limit = next.limit.or(query.limit.take());
        next.offset = next.offset.or(query.offset.take());
        *query = *next;
    }
    Ok(())
}

fn lower_set_operands(
    body: &mut SetExpr,
    mut checks: Option<&mut Vec<(Query, TableAlias)>>,
    validate: bool,
    depth: usize,
) -> Result<()> {
    if depth >= 8 {
        return Err(Error::resource("more than 8 nested set operations"));
    }
    let SetExpr::SetOperation { left, right, .. } = body else {
        return Ok(());
    };
    for operand in [left, right] {
        match operand.as_mut() {
            SetExpr::Query(branch) => {
                flatten_select(branch)?;
                if branch.with.is_some() {
                    if !matches!(branch.body.as_ref(), SetExpr::Select(_))
                        || branch.with.as_ref().is_some_and(|w| w.recursive)
                    {
                        return Err(Error::unsupported("unsupported UNION branch WITH scope"));
                    }
                    let mut statement = Statement::Query(branch.clone());
                    lower_nonrecursive_with(&mut statement, checks.as_deref_mut(), validate)?;
                    let Statement::Query(expanded) = statement else {
                        unreachable!()
                    };
                    *branch = expanded;
                } else if matches!(branch.body.as_ref(), SetExpr::SetOperation { .. }) {
                    lower_set_operands(
                        &mut branch.body,
                        checks.as_deref_mut(),
                        validate,
                        depth + 1,
                    )?;
                }
            }
            SetExpr::SetOperation { .. } => {
                lower_set_operands(operand, checks.as_deref_mut(), validate, depth + 1)?
            }
            _ => (),
        }
    }
    Ok(())
}

fn lower_nonrecursive_with(
    statement: &mut Statement,
    checks: Option<&mut Vec<(Query, TableAlias)>>,
    validate: bool,
) -> Result<()> {
    lower_nonrecursive_with_capture(statement, checks, validate, None)
}

fn lower_nonrecursive_with_capture(
    statement: &mut Statement,
    mut checks: Option<&mut Vec<(Query, TableAlias)>>,
    validate: bool,
    mut captured: Option<&mut Option<ReadSelectCtes>>,
) -> Result<()> {
    // A view's query has the same declaration scope as a top-level SELECT.
    // Keep the CREATE VIEW wrapper for its own shape check and source text;
    // the stored executable query is the lowered, self-contained form.
    if let Statement::CreateView { query, .. } = statement {
        let mut inner = Statement::Query(query.clone());
        lower_nonrecursive_with(&mut inner, checks, validate)?;
        let Statement::Query(lowered) = inner else {
            return Err(Error::unsupported("view query is not implemented"));
        };
        *query = lowered;
        return Ok(());
    }
    let Statement::Query(query) = statement else {
        return Ok(());
    };
    flatten_select(query)?;
    if query.with.is_none() && matches!(query.body.as_ref(), SetExpr::SetOperation { .. }) {
        return lower_set_operands(&mut query.body, checks, validate, 0);
    }
    let write = matches!(query.body.as_ref(), SetExpr::Update(_));
    let delete = matches!(query.body.as_ref(), SetExpr::Update(Statement::Delete(_)));
    let verb = if delete { "DELETE" } else { "UPDATE" };
    let Some(with) = query.with.clone() else {
        return if write {
            Err(Error::unsupported(format!(
                "{verb} query wrapper is not implemented"
            )))
        } else {
            Ok(())
        };
    };
    if write
        && (query.order_by.is_some()
            || query.limit.is_some()
            || !query.limit_by.is_empty()
            || query.offset.is_some()
            || query.fetch.is_some()
            || !query.locks.is_empty()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some())
    {
        return Err(Error::unsupported(format!(
            "WITH {verb} clause is not implemented"
        )));
    }
    if with.recursive {
        if !write
            && matches!(select_for_update(query), Ok(true))
            && binds_direct_recursive_cte(&query.body, &with)
        {
            return Err(Error::new(
                20105,
                "HY000",
                "not supported: SELECT ... FOR UPDATE on a recursive CTE",
            ));
        }
        return Err(Error::unsupported(if write {
            format!("recursive CTE {verb} is not implemented")
        } else {
            "recursive CTE is not implemented".into()
        }));
    }

    let capture = captured.is_some() && !write && matches!(query.body.as_ref(), SetExpr::Select(_));
    let mut original_root = capture.then(|| query.as_ref().clone());
    if let Some(root) = &mut original_root {
        root.with = None;
    }
    let mut declarations = Vec::new();
    let mut sources = HashMap::new();
    for (ordinal, cte) in with.cte_tables.iter().enumerate() {
        if cte.from.is_some() || cte.materialized.is_some() {
            return Err(Error::unsupported("CTE option is not implemented"));
        }
        let key = crate::schema::fold_name(&cte.alias.name.value);
        if sources.contains_key(&key) {
            return Err(bad(format!(
                "WITH query name \"{}\" specified more than once",
                cte.alias.name.value
            )));
        }
        let mut query = cte.query.as_ref().clone();
        let mut expand = ExpandCtes::new(&sources);
        if let ControlFlow::Break(error) = VisitMut::visit(&mut query, &mut expand) {
            return Err(error);
        }
        // Validate every declaration, including an unused one, before the WITH
        // wrapper is removed. Catalog binding still occurs when a source runs.
        if validate {
            match classify(Statement::Query(Box::new(query.clone())), 0, true)? {
                Command::Select(..) => (),
                _ => return Err(Error::unsupported("CTE query is not implemented")),
            }
        }
        if let Some(checks) = &mut checks {
            checks.push((query.clone(), cte.alias.clone()));
        }
        let id = CteId { scope: 0, ordinal };
        if capture {
            declarations.push(CteDeclaration {
                id,
                query: cte.query.as_ref().clone(),
                input: query.clone(),
                alias: cte.alias.clone(),
                references: expand.references,
            });
        }
        sources.insert(
            key,
            CteSource {
                query,
                alias: cte.alias.clone(),
                id: capture.then_some(id),
            },
        );
    }

    if write {
        let SetExpr::Update(dml) = query.body.as_ref() else {
            unreachable!()
        };
        let mut dml = dml.clone();
        if let ControlFlow::Break(error) = VisitMut::visit(&mut dml, &mut ExpandCtes::new(&sources))
        {
            return Err(error);
        }
        *statement = dml;
    } else {
        query.with = None;
        let mut expand = ExpandCtes::new(&sources);
        if let ControlFlow::Break(error) = VisitMut::visit(query, &mut expand) {
            return Err(error);
        }
        if let (Some(output), Some(root)) = (captured.as_mut(), original_root) {
            **output = Some(ReadSelectCtes {
                root,
                references: expand.references,
                declarations,
                expanded: Some(query.as_ref().clone()),
            });
        }
    }
    Ok(())
}

// Capture only the scope supported by the existing WITH lowering. References
// are collected by the very visitor that chooses and inlines their source.
pub(crate) fn capture_read_ctes(root: &Query) -> Result<Option<ReadSelectCtes>> {
    let Some(with) = &root.with else {
        return Ok(None);
    };
    if with.recursive || !matches!(root.body.as_ref(), SetExpr::Select(_)) {
        return Ok(None);
    }
    struct NestedWith(usize, bool);
    impl Visitor for NestedWith {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if self.0 != 0 && query.with.is_some() {
                self.1 = true;
            }
            self.0 += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.0 -= 1;
            ControlFlow::Continue(())
        }
    }
    let mut nested = NestedWith(0, false);
    let _ = root.visit(&mut nested);
    if nested.1 {
        return Ok(None);
    }
    let mut statement = Statement::Query(Box::new(root.clone()));
    let mut captured = None;
    lower_nonrecursive_with_capture(&mut statement, None, true, Some(&mut captured))?;
    Ok(captured)
}

// Inlining can remove, duplicate or reorder placeholders. Until parameters are
// bound to declaration identities, reject only those transformations rather
// than execute a statement with the wrong values or parameter count.
fn validate_cte_parameter_order(
    statement: &Statement,
    retain_checks: bool,
) -> Result<Option<Vec<Query>>> {
    let query = match statement {
        Statement::Query(query) | Statement::CreateView { query, .. } => query,
        _ => return Ok(None),
    };
    if query.with.is_none()
        && !matches!(
            query.body.as_ref(),
            SetExpr::Query(_) | SetExpr::SetOperation { .. }
        )
    {
        return Ok(None);
    }
    struct Mark(Vec<String>);
    impl VisitorMut for Mark {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            let value = match expr {
                Expr::Value(Value::Placeholder(value)) => Some(value),
                Expr::MatchAgainst {
                    match_value: Value::Placeholder(value),
                    ..
                } => Some(value),
                _ => None,
            };
            if let Some(value) = value {
                let marker = format!("__mors_cte_parameter_{}", self.0.len());
                *value = marker.clone();
                self.0.push(marker);
            }
            ControlFlow::Continue(())
        }
    }
    struct Read(Vec<String>);
    impl Visitor for Read {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Value(Value::Placeholder(value))
                | Expr::MatchAgainst {
                    match_value: Value::Placeholder(value),
                    ..
                } => self.0.push(value.clone()),
                _ => (),
            }
            ControlFlow::Continue(())
        }
    }
    let mut marked = statement.clone();
    let mut before = Mark(Vec::new());
    let _ = VisitMut::visit(&mut marked, &mut before);
    if before.0.is_empty() {
        return Ok(None);
    }
    let mut checks = Vec::new();
    lower_nonrecursive_with(&mut marked, retain_checks.then_some(&mut checks), false)?;
    let mut after = Read(Vec::new());
    let _ = marked.visit(&mut after);
    if before.0 != after.0 {
        return Err(Error::unsupported(
            "CTE parameter expansion changes parameter order or count",
        ));
    }
    Ok(retain_checks.then(|| checks.into_iter().map(|(query, _)| query).collect()))
}

// The parameter-order check already marked each original placeholder before
// lowering. Bind each checked input by those original positions, including
// earlier declarations inlined into a later declaration.
fn bind_captured_ctes(
    mut ctes: ReadSelectCtes,
    mut original: Statement,
    params: &[Cell],
    marked_checks: Option<Vec<Query>>,
) -> Option<ReadSelectCtes> {
    let mut bind = Bind {
        parameter_output: BoundParameters::Values,
        params,
        count: 0,
        prepare: false,
        shape: false,
        cte_check: false,
    };
    // References index the original factors visited by ExpandCtes. Only the
    // expanded binding inputs may be normalized; doing so here erases factors
    // (including a CTE named DUAL) and invalidates those indices.
    if VisitMut::visit(&mut original, &mut bind).is_break() || bind.count != params.len() {
        return None;
    }
    let Statement::Query(mut root) = original else {
        return None;
    };
    let with = root.with.take()?;
    if with.cte_tables.len() != ctes.declarations.len() {
        return None;
    }
    ctes.root = *root;
    for (declaration, original) in ctes.declarations.iter_mut().zip(with.cte_tables) {
        declaration.query = *original.query;
    }
    if let Some(checks) = marked_checks {
        if checks.len() != ctes.declarations.len() {
            return None;
        }
        struct Parameters<'a> {
            params: &'a [Cell],
            values: Vec<Cell>,
        }
        impl VisitorMut for Parameters<'_> {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
                let value = match expr {
                    Expr::Value(Value::Placeholder(value))
                    | Expr::MatchAgainst {
                        match_value: Value::Placeholder(value),
                        ..
                    } => value,
                    _ => return ControlFlow::Continue(()),
                };
                let Some(index) = value
                    .strip_prefix("__mors_cte_parameter_")
                    .and_then(|n| n.parse::<usize>().ok())
                else {
                    return ControlFlow::Break(());
                };
                let Some(cell) = self.params.get(index) else {
                    return ControlFlow::Break(());
                };
                self.values.push(cell.clone());
                *value = "?".into();
                ControlFlow::Continue(())
            }
        }
        for (declaration, mut input) in ctes.declarations.iter_mut().zip(checks) {
            let mut selected = Parameters {
                params,
                values: Vec::new(),
            };
            if VisitMut::visit(&mut input, &mut selected).is_break() {
                return None;
            }
            let mut bind = Bind {
                parameter_output: BoundParameters::Values,
                params: &selected.values,
                count: 0,
                prepare: false,
                shape: false,
                cte_check: false,
            };
            if VisitMut::visit(&mut input, &mut bind).is_break()
                || bind.count != selected.values.len()
            {
                return None;
            }
            declaration.input = input;
        }
    }
    for declaration in &mut ctes.declarations {
        let mut input = Statement::Query(Box::new(declaration.input.clone()));
        if normalize_dual(&mut input).is_err() {
            return None;
        }
        let Statement::Query(input) = input else {
            return None;
        };
        declaration.input = *input;
    }
    Some(ctes)
}

// MatrixOne preprocessCte binds every declaration in declaration order, even
// when no outer relation references it (query_builder.go, Apache-2.0). Keep
// these checks separate from the inlined executable tree so their binding runs
// against the same catalog view and security context as the enclosing query.
pub(crate) fn cte_check_input(query: Query, alias: TableAlias) -> Query {
    let mut select = empty_select();
    select
        .projection
        .push(SelectItem::Wildcard(Default::default()));
    select.from.push(TableWithJoins {
        relation: TableFactor::Derived {
            lateral: false,
            subquery: Box::new(query),
            alias: Some(alias),
        },
        joins: Vec::new(),
    });
    bare_query(SetExpr::Select(Box::new(select)))
}

pub(crate) fn cte_check_queries(
    sql: &str,
    mut group_bindings: Option<&mut GroupBindings>,
) -> Result<Vec<Query>> {
    let (mut statement, _, _, _) = parse_details(sql, false)?;
    let mut checks = Vec::new();
    lower_nonrecursive_with(&mut statement, Some(&mut checks), true)?;
    checks
        .into_iter()
        .map(|(query, alias)| {
            let mut statement = Statement::Query(Box::new(cte_check_input(query, alias)));
            let mut shape = statement.clone();
            let mut shape_bind = Bind {
                parameter_output: BoundParameters::Values,
                params: &[],
                count: 0,
                prepare: true,
                shape: true,
                cte_check: true,
            };
            if let ControlFlow::Break(error) = VisitMut::visit(&mut shape, &mut shape_bind) {
                return Err(error);
            }
            classify(shape, shape_bind.count, true)?;
            normalize_dual(&mut statement)?;
            crate::labels::preserve_parameter_headings(&mut statement);
            let parameter_output = group_parameter_output(
                &mut statement,
                group_bindings.as_deref_mut(),
                &shape_bind,
                true,
            )?;
            let mut bind = Bind {
                parameter_output,
                params: &[],
                count: 0,
                prepare: true,
                shape: false,
                cte_check: true,
            };
            if let ControlFlow::Break(error) = VisitMut::visit(&mut statement, &mut bind) {
                return Err(error);
            }
            match classify(statement, bind.count, false)? {
                Command::Select(query, _) => Ok(query),
                _ => Err(Error::unsupported("CTE declaration is not a SELECT")),
            }
        })
        .collect()
}

fn scalar_call(name: impl Into<String>, args: impl IntoIterator<Item = Expr>) -> Expr {
    Expr::Function(Function {
        name: ObjectName(vec![Ident::new(name)]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: args
                .into_iter()
                .map(|expr| FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)))
                .collect(),
            clauses: vec![],
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: vec![],
    })
}

impl Dialect for MoDialect {
    fn dialect(&self) -> std::any::TypeId {
        std::any::TypeId::of::<MySqlDialect>()
    }
    fn is_identifier_start(&self, ch: char) -> bool {
        MySqlDialect {}.is_identifier_start(ch)
    }
    fn is_identifier_part(&self, ch: char) -> bool {
        MySqlDialect {}.is_identifier_part(ch)
    }
    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        // Live MySQL syntax cannot manufacture our bracket-quoted hint marker.
        // Canonical shape checks must nevertheless round-trip that internal AST.
        (self.canonical && ch == '[') || MySqlDialect {}.is_delimited_identifier_start(ch)
    }
    fn identifier_quote_style(&self, identifier: &str) -> Option<char> {
        MySqlDialect {}.identifier_quote_style(identifier)
    }
    fn supports_string_literal_backslash_escape(&self) -> bool {
        // AST Display emits decoded string contents. Canonical shape checks
        // must read those backslashes literally instead of decoding them twice.
        !self.canonical && MySqlDialect {}.supports_string_literal_backslash_escape()
    }
    fn supports_numeric_prefix(&self) -> bool {
        MySqlDialect {}.supports_numeric_prefix()
    }
    fn allow_extract_custom(&self) -> bool {
        // sqlparser 0.53 lists the simple units, while MO also accepts
        // YEAR_MONTH and the compound clock units. The binder checks the set.
        true
    }
    fn parse_column_option(
        &self,
        parser: &mut Parser,
    ) -> std::result::Result<
        Option<std::result::Result<Option<ColumnOption>, ParserError>>,
        ParserError,
    > {
        let unique = matches!(
            parser.peek_token().token,
            Token::Word(ref word) if word.keyword == Keyword::UNIQUE && word.quote_style.is_none()
        );
        let key = matches!(
            parser.peek_nth_token(1).token,
            Token::Word(ref word) if word.keyword == Keyword::KEY && word.quote_style.is_none()
        );
        if !unique || !key {
            return Ok(None);
        }
        Ok(Some((|| {
            parser.expect_keywords(&[Keyword::UNIQUE, Keyword::KEY])?;
            let characteristics = parser.parse_constraint_characteristics()?;
            Ok(Some(ColumnOption::Unique {
                is_primary: false,
                characteristics,
            }))
        })()))
    }
    fn parse_prefix(&self, parser: &mut Parser) -> Option<std::result::Result<Expr, ParserError>> {
        if matches!(
            parser.peek_token().token,
            Token::Word(ref word) if word.keyword == Keyword::INTERVAL && word.quote_style.is_none()
        ) {
            return Some(parse_mo_interval(parser));
        }
        if matches!(
            parser.peek_token().token,
            Token::Word(ref word)
                if word.value == PARENTHESIZED_IN_SET_MARKER && word.quote_style == Some('[')
        ) {
            parser.next_token();
            return Some(parser.parse_query().map(Expr::Subquery));
        }
        // MO's substr_option gives MID and SUBSTR the same FROM/FOR grammar
        // as SUBSTRING. Keep the spelling for projection headings.
        let Token::Word(word) = parser.peek_token().token else {
            return None;
        };
        if word.quote_style.is_some()
            || !matches!(
                word.value.to_ascii_lowercase().as_str(),
                "mid" | "substr" | "position" | "serial_extract"
            )
            || parser.peek_nth_token(1).token != Token::LParen
        {
            return None;
        }
        parser.next_token();
        if word.value.eq_ignore_ascii_case("serial_extract") && !self.canonical {
            return Some((|| {
                parser.expect_token(&Token::LParen)?;
                let data = parser.parse_expr()?;
                parser.expect_token(&Token::Comma)?;
                let index = parser.parse_expr()?;
                parser.expect_keyword(Keyword::AS)?;
                let data_type = parser.parse_data_type()?;
                parser.expect_token(&Token::RParen)?;
                // Keep the type as a real AST child for binding, visitors and
                // sanitized-shape round trips; never rewrite SQL text.
                let target = Expr::Cast {
                    kind: CastKind::Cast,
                    expr: Box::new(Expr::Value(Value::Null)),
                    data_type,
                    format: None,
                };
                Ok(scalar_call(word.value, [data, index, target]))
            })());
        }
        if word.value.eq_ignore_ascii_case("serial_extract") {
            // Canonical function grammar is handled by the ordinary parser.
            parser.prev_token();
            return None;
        }
        let position = word.value.eq_ignore_ascii_case("position");
        let parsed = if position {
            parser.parse_position_expr(Ident::new(&word.value))
        } else {
            parser.parse_substring_expr()
        };
        Some(parsed.and_then(|expr| {
            let args = match expr {
                Expr::Position { expr, r#in } => vec![*expr, *r#in],
                Expr::Function(function) if position && self.canonical => {
                    return Ok(Expr::Function(function));
                }
                Expr::Substring {
                    expr,
                    substring_from,
                    substring_for,
                    ..
                } => {
                    if substring_from.is_none() && substring_for.is_some() {
                        return Err(ParserError::ParserError(
                            "substring requires a starting position".into(),
                        ));
                    }
                    let mut args = vec![*expr];
                    args.extend(substring_from.map(|expr| *expr));
                    args.extend(substring_for.map(|expr| *expr));
                    args
                }
                _ => return Err(ParserError::ParserError("POSITION requires IN".into())),
            };
            Ok(scalar_call(word.value, args))
        }))
    }
    fn parse_statement(
        &self,
        parser: &mut Parser,
    ) -> Option<std::result::Result<Statement, ParserError>> {
        if mysql_insert_set_ahead(parser) {
            return Some(parse_mysql_insert_set(parser));
        }
        if with_write_ahead(parser) {
            return Some(parse_mo_with_write(parser));
        }
        if alter_table_custom_operation_ahead(parser) {
            return Some(parse_mo_alter_table(parser));
        }
        if matches!(parser.peek_token().token, Token::Word(ref word)
            if word.keyword == Keyword::UPDATE && word.quote_style.is_none())
        {
            return Some(parse_mo_update_statement(parser));
        }
        MySqlDialect {}.parse_statement(parser)
    }
    fn require_interval_qualifier(&self) -> bool {
        MySqlDialect {}.require_interval_qualifier()
    }
    fn supports_limit_comma(&self) -> bool {
        MySqlDialect {}.supports_limit_comma()
    }
    fn supports_create_table_select(&self) -> bool {
        MySqlDialect {}.supports_create_table_select()
    }
    fn prec_value(&self, precedence: Precedence) -> u8 {
        if matches!(precedence, Precedence::PgOther) {
            // MySQL JSON extraction binds more tightly than comparison.
            25
        } else {
            MySqlDialect {}.prec_value(precedence)
        }
    }
    fn get_next_precedence(&self, parser: &Parser) -> Option<std::result::Result<u8, ParserError>> {
        match parser.peek_token().token {
            Token::Word(w) if w.keyword == Keyword::MOD => {
                Some(Ok(self.prec_value(Precedence::MulDivModOp)))
            }
            // MO mysql_sql.y gives PIPE_CONCAT the same left-associative
            // precedence as OR, below arithmetic and comparisons.
            Token::StringConcat => Some(Ok(self.prec_value(Precedence::Or))),
            _ => None,
        }
    }
    fn parse_infix(
        &self,
        parser: &mut Parser,
        expr: &Expr,
        precedence: u8,
    ) -> Option<std::result::Result<Expr, ParserError>> {
        if let ControlFlow::Break(error) = expr.visit(&mut ExpressionDepth::new()) {
            return Some(Err(ParserError::ParserError(error.message().into())));
        }
        if parser.consume_token(&Token::StringConcat) {
            return Some(
                parser
                    .parse_subexpr(precedence)
                    .map(|right| scalar_call("concat", [expr.clone(), right])),
            );
        }
        let boolean_chain = match &parser.peek_token().token {
            Token::Word(word) if word.keyword == Keyword::AND => Some(BooleanChain::And),
            Token::Word(word) if word.keyword == Keyword::OR => Some(BooleanChain::Or),
            _ => None,
        };
        if let Some(chain) = boolean_chain {
            let operands = boolean_chain_operands(expr, chain);
            if operands >= MAX_BOOLEAN_CHAIN_OPERANDS {
                return Some(Err(ParserError::ParserError(BOOLEAN_CHAIN_ERROR.into())));
            }
            if operands >= BOOLEAN_CHAIN_REBALANCE_THRESHOLD {
                parser.next_token();
                return Some(parser.parse_subexpr(precedence).map(|right| {
                    let mut operands = cloned_boolean_operands(expr, chain);
                    operands.push(right);
                    balanced_boolean_chain(operands, chain)
                }));
            }
        }
        let op = if parser.parse_keyword(Keyword::DIV) {
            BinaryOperator::MyIntegerDivide
        } else if parser.parse_keyword(Keyword::MOD) {
            BinaryOperator::Modulo
        } else {
            return None;
        };
        Some(
            parser
                .parse_subexpr(precedence)
                .map(|right| Expr::BinaryOp {
                    left: Box::new(expr.clone()),
                    op,
                    right: Box::new(right),
                }),
        )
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
    Select(Query, usize),
}
impl Command {
    pub(crate) fn parameters(&self) -> usize {
        match self {
            Self::Create(_, _, _, _, n)
            | Self::Insert(_, n)
            | Self::Update(_, _, _, n)
            | Self::Delete(_, n)
            | Self::Select(_, n)
            | Self::ExplainSelect(_, n, _) => *n,
            _ => 0,
        }
    }
}

pub(crate) fn parse(sql: &str) -> Result<Statement> {
    parse_with_legacy_strings(sql, false)
}

// Definitions written by older versions were serialized with sqlparser's old
// unescaping. Continue interpreting those definitions exactly as before.
pub(crate) fn parse_legacy(sql: &str) -> Result<Statement> {
    parse_with_legacy_strings(sql, true)
}

fn parse_with_legacy_strings(sql: &str, legacy: bool) -> Result<Statement> {
    parse_with_dialect(sql, legacy, false)
}

fn snapshot_literal(token: &Token) -> Option<String> {
    match token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Word(word) => Some(word.value.clone()),
        _ => None,
    }
}

// Preserve MATCH(alias.column) across sqlparser's Vec<Ident> AST boundary.
// Only rewrite a complete MATCH column list followed by AGAINST.
fn normalize_fulltext_columns(tokens: &mut Vec<TokenWithSpan>, canonical: bool) -> Result<()> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(i)
        })
        .collect::<Vec<_>>();
    let mut replacements = Vec::new();
    for start in 0..positions.len() {
        if !matches!(&tokens[positions[start]].token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("match"))
            || positions
                .get(start + 1)
                .is_none_or(|&i| tokens[i].token != Token::LParen)
        {
            continue;
        }
        let mut at = start + 2;
        let mut found = Vec::new();
        let mut internal = false;
        while let Some(&first) = positions.get(at) {
            let Token::Word(qualifier) = &tokens[first].token else {
                break;
            };
            at += 1;
            if positions
                .get(at)
                .is_some_and(|&i| tokens[i].token == Token::Period)
            {
                let Some(&last) = positions.get(at + 1) else {
                    break;
                };
                let Token::Word(column) = &tokens[last].token else {
                    break;
                };
                found.push((first, last, qualifier.value.clone(), column.value.clone()));
                at += 2;
            } else if qualifier.quote_style == Some('`')
                && crate::fulltext::internal_column_name(&qualifier.value)
            {
                internal = true;
            }
            let Some(&next) = positions.get(at) else {
                break;
            };
            if tokens[next].token == Token::Comma {
                at += 1;
                continue;
            }
            if tokens[next].token == Token::RParen
                && positions.get(at + 1).is_some_and(|&i| matches!(&tokens[i].token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("against"))) {
                if internal && !canonical {
                    return Err(Error::unsupported("reserved internal MATCH column"));
                }
                replacements.extend(found);
            }
            break;
        }
    }
    for (first, last, qualifier, column) in replacements.into_iter().rev() {
        let ident = crate::fulltext::qualified_column(&qualifier, &column);
        if let Token::Word(word) = &mut tokens[first].token {
            word.value = ident.value;
            word.quote_style = ident.quote_style;
            word.keyword = Keyword::NoKeyword;
        }
        tokens.drain(first + 1..=last);
    }
    Ok(())
}

// Match the source token by its span. Traversal order and repeated table names
// cannot identify which occurrence in a SELECT carried the suffix.
fn normalize_snapshot_tokens(tokens: &mut Vec<TokenWithSpan>) -> Result<BTreeMap<Span, String>> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let mut hints = BTreeMap::new();
    let mut suffixes = Vec::new();
    for (n, indexes) in positions.windows(5).enumerate() {
        if tokens[indexes[0]].token != Token::LBrace
            || !matches!(&tokens[indexes[1]].token, Token::Word(word)
                if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("snapshot"))
            || tokens[indexes[2]].token != Token::Eq
            || tokens[indexes[4]].token != Token::RBrace
        {
            continue;
        }
        let name = snapshot_literal(&tokens[indexes[3]].token)
            .ok_or_else(|| bad("snapshot name must be an identifier or string literal"))?;
        let source = n
            .checked_sub(1)
            .map(|index| &tokens[positions[index]])
            .filter(|token| matches!(token.token, Token::Word(_)))
            .ok_or_else(|| Error::unsupported("snapshot requires a persistent table source"))?;
        hints.insert(source.span, name);
        suffixes.push(indexes[0]..=indexes[4]);
    }
    if !suffixes.is_empty() {
        // Retain in one pass even when a statement has many historical sources.
        let mut suffixes = suffixes.into_iter().peekable();
        let mut index = 0;
        tokens.retain(|_| {
            let keep = !suffixes.peek().is_some_and(|range| range.contains(&index));
            if suffixes.peek().is_some_and(|range| *range.end() == index) {
                suffixes.next();
            }
            index += 1;
            keep
        });
    }
    Ok(hints)
}

fn attach_snapshots(statement: &mut Statement, mut hints: BTreeMap<Span, String>) -> Result<()> {
    if !matches!(statement, Statement::Query(_)) {
        return Err(Error::unsupported("snapshot sources require a SELECT"));
    }
    reject_native_table_versions(statement)?;
    struct Attach<'a>(&'a mut BTreeMap<Span, String>);
    impl VisitorMut for Attach<'_> {
        type Break = Error;
        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
            if !query.locks.is_empty() {
                return ControlFlow::Break(Error::unsupported(
                    "snapshot locking reads are not implemented",
                ));
            }
            if matches!(query.body.as_ref(), SetExpr::Insert(_) | SetExpr::Update(_)) {
                return ControlFlow::Break(Error::unsupported("snapshot sources require a SELECT"));
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
            if let TableFactor::Table {
                name,
                version,
                args: None,
                with_ordinality: false,
                partitions,
                json_path: None,
                ..
            } = factor
                && partitions.is_empty()
                && let Some(table) = name.0.last()
                && let Some(snapshot) = self.0.remove(&table.span)
            {
                *version = Some(TableVersion::ForSystemTimeAsOf(Expr::Value(
                    Value::SingleQuotedString(snapshot),
                )));
            }
            ControlFlow::Continue(())
        }
    }
    if let ControlFlow::Break(error) = statement.visit(&mut Attach(&mut hints)) {
        return Err(error);
    }
    if !hints.is_empty() {
        return Err(Error::unsupported(
            "snapshot requires a persistent table source",
        ));
    }
    Ok(())
}

pub(crate) fn has_snapshot_sources(query: &Query) -> bool {
    struct Sources;
    impl Visitor for Sources {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            if matches!(
                factor,
                TableFactor::Table {
                    version: Some(_),
                    ..
                }
            ) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Sources).is_break()
}

// The old executor accepts one historical relation at the root. Keep this
// gate until the storage binder can route each historical leaf independently.
pub(crate) fn validate_legacy_snapshot_query(query: &Query) -> Result<()> {
    let simple_root = matches!(query.body.as_ref(), SetExpr::Select(select)
        if matches!(select.from.as_slice(), [table] if table.joins.is_empty()
            && matches!(table.relation, TableFactor::Table { version: Some(_), .. })));
    struct Queries(usize);
    impl Visitor for Queries {
        type Break = ();
        fn pre_visit_query(&mut self, _query: &Query) -> ControlFlow<()> {
            self.0 += 1;
            if self.0 > 1 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    if !simple_root || query.visit(&mut Queries(0)).is_break() {
        return Err(Error::unsupported(
            "snapshot JOIN, subquery, derived and CTE sources are not implemented",
        ));
    }
    Ok(())
}

fn reject_native_table_versions(ast: &impl Visit) -> Result<()> {
    struct Versions;
    impl Visitor for Versions {
        type Break = Error;
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Error> {
            if matches!(
                factor,
                TableFactor::Table {
                    version: Some(_),
                    ..
                }
            ) {
                ControlFlow::Break(Error::unsupported(
                    "native table time travel is not implemented",
                ))
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    match ast.visit(&mut Versions) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

fn parse_details(
    sql: &str,
    legacy: bool,
) -> Result<(Statement, Vec<IndexOptions>, Option<u64>, bool)> {
    parse_details_with_dialect(sql, legacy, false)
}

fn parse_with_dialect(sql: &str, legacy: bool, canonical: bool) -> Result<Statement> {
    parse_details_with_dialect(sql, legacy, canonical).map(|(statement, _, _, _)| statement)
}

fn parse_details_with_dialect(
    sql: &str,
    legacy: bool,
    canonical: bool,
) -> Result<(Statement, Vec<IndexOptions>, Option<u64>, bool)> {
    let dialect: &dyn Dialect = if legacy {
        &MySqlDialect {}
    } else {
        &MoDialect { canonical }
    };
    let mut tokens = if canonical {
        Tokenizer::new(dialect, sql)
            .tokenize_with_location()
            .map_err(|e| bad(e.to_string()))?
    } else {
        tokenize(sql, legacy)?
    };
    // sqlparser's MySQL dialect accepts EXPLAIN t but not EXPLAIN TABLE t.
    // Normalize only the leading keyword and verify the parsed statement below
    // so a query cannot be accepted in place of a table name.
    let mut explain_table = false;
    if !legacy {
        let positions = tokens
            .iter()
            .enumerate()
            .filter_map(|(i, token)| {
                (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(i)
            })
            .take(2)
            .collect::<Vec<_>>();
        if let [first, second] = positions.as_slice()
            && matches!(&tokens[*first].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == Keyword::EXPLAIN)
            && matches!(&tokens[*second].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == Keyword::TABLE)
        {
            tokens.remove(*second);
            explain_table = true;
        }
    }
    let mut extracted_index_options = Vec::new();
    let mut wide_auto_increment_start = None;
    let mut duplicate_key_ignore = false;
    let mut snapshot_hints = BTreeMap::new();
    let mut rank = None;
    if !legacy {
        normalize_select_no_cache(sql, &mut tokens)?;
        normalize_set_minus(&mut tokens);
        normalize_fulltext_columns(&mut tokens, canonical)?;
        rank = normalize_rank(&mut tokens)?;
        snapshot_hints = normalize_snapshot_tokens(&mut tokens)?;
        // MO Lexer.toFloat rejects overflowing scientific literals before
        // binding. Keep exact DECIMAL literals and persisted legacy SQL on
        // their existing paths; report this lexer failure at the numeric span.
        for token in &tokens {
            if let Token::Number(number, _) = &token.token
                && number.contains(['e', 'E'])
                && number.parse::<f64>().is_ok_and(|value| !value.is_finite())
            {
                return Err(syntax_error(
                    sql,
                    &tokens,
                    &ParserError::ParserError("floating literal overflow".into()),
                    token.clone(),
                ));
            }
        }
        normalize_cast_integer_aliases(sql, &mut tokens)?;
        normalize_create_table_charset_tokens(&mut tokens);
        wide_auto_increment_start = normalize_wide_auto_increment_start(&mut tokens);
        normalize_key_ddl_tokens(&mut tokens);
        extracted_index_options = normalize_index_option_tokens(&mut tokens);
        normalize_index_hint_tokens(&mut tokens);
        normalize_float_declaration_tokens(&mut tokens);
        normalize_parenthesized_in_set_tokens(&mut tokens);
        duplicate_key_ignore = normalize_duplicate_key_ignore_tokens(&mut tokens);
        normalize_scaled_math_function_tokens(&mut tokens);
        for token in &mut tokens {
            if let Token::Word(word) = &token.token
                && word.quote_style.is_none()
                && let Some(bits) = word
                    .value
                    .strip_prefix("0b")
                    .or_else(|| word.value.strip_prefix("0B"))
            {
                // MO treats both 0b... and B'...' as byte strings. Keep the
                // digits until binding; converting to an integer here loses
                // leading zero bytes and changes HEX/length/string results.
                if bits.is_empty() {
                    return Err(bad("empty 0b literal"));
                }
                crate::string_functions::bit_literal(bits)?;
                token.token = Token::SingleQuotedByteStringLiteral(bits.to_owned());
            }
        }
    }
    let locations = (!legacy).then(|| tokens.clone());
    let mut parser = Parser::new(dialect)
        .with_recursion_limit(24)
        .with_tokens_with_locations(tokens);
    let mut statements = parser.parse_statements().map_err(|error| {
        if let Some(tokens) = &locations {
            syntax_error(sql, tokens, &error, parser.peek_token())
        } else {
            bad(error.to_string())
        }
    })?;
    if statements.len() != 1 {
        return Err(Error::unsupported("exactly one SQL statement is required"));
    }
    let mut statement = statements.remove(0);
    if explain_table && !matches!(statement, Statement::ExplainTable { .. }) {
        return Err(bad("EXPLAIN TABLE requires a table name"));
    }
    struct QuerySyntax<'a> {
        sql: &'a str,
        tokens: Option<&'a [TokenWithSpan]>,
    }
    impl Visitor for QuerySyntax<'_> {
        type Break = Error;
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
            if let (Some(tokens), Expr::Function(function)) = (self.tokens, expr)
                && let FunctionArguments::List(args) = &function.args
                && args.args.len() > 1
                && let [name] = function.name.0.as_slice()
                && name.quote_style.is_none()
                && matches!(
                    name.value.to_ascii_lowercase().as_str(),
                    "median" | "bit_and" | "bit_or" | "bit_xor"
                )
                && let Some(comma) = first_argument_delimiter(tokens, name)
            {
                return ControlFlow::Break(syntax_error(
                    self.sql,
                    tokens,
                    &ParserError::ParserError("single-expression aggregate".into()),
                    comma.clone(),
                ));
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Error> {
            if !query.limit_by.is_empty() {
                ControlFlow::Break(Error::unsupported("LIMIT BY is not implemented"))
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    if let ControlFlow::Break(error) = statement.visit(&mut QuerySyntax {
        sql,
        tokens: locations.as_deref().filter(|_| !canonical),
    }) {
        return Err(error);
    }
    if let Some(rank) = rank {
        let Statement::Query(query) = &mut statement else {
            return Err(Error::unsupported("BY RANK requires a root SELECT"));
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Err(Error::unsupported("BY RANK requires SELECT LIMIT"));
        };
        if query.limit.is_none() {
            return Err(Error::unsupported("BY RANK requires SELECT LIMIT"));
        }
        if query.with.is_some()
            || select.from.len() != 1
            || !select.from[0].joins.is_empty()
            || !matches!(select.from[0].relation, TableFactor::Table { .. })
        {
            return Err(Error::unsupported(
                "BY RANK currently requires one base table",
            ));
        }
        query.limit_by.push(Expr::Value(Value::Number(
            match rank {
                RankMode::Pre => "0",
                RankMode::Post => "1",
                RankMode::Force => "2",
                RankMode::Default => "3",
            }
            .into(),
            false,
        )));
    }
    if duplicate_key_ignore {
        let Statement::Insert(insert) = &mut statement else {
            return Err(bad("ON DUPLICATE KEY IGNORE requires INSERT"));
        };
        if insert.ignore || insert.on.is_some() {
            return Err(Error::unsupported(
                "INSERT IGNORE with a conflict clause is not implemented",
            ));
        }
        insert.ignore = true;
    }
    let _ = VisitMut::visit(&mut statement, &mut NormalizeParenthesizedIn);
    if !legacy {
        restore_float_declarations(&mut statement);
    }
    let snapshot_syntax = !snapshot_hints.is_empty();
    if snapshot_syntax {
        attach_snapshots(&mut statement, snapshot_hints)?;
    }
    if let ControlFlow::Break(error) = statement.visit(&mut ExpressionDepth::new()) {
        return Err(bad(error.message()));
    }
    Ok((
        statement,
        extracted_index_options,
        wide_auto_increment_start,
        snapshot_syntax,
    ))
}

// MO's grammar stops at the first argument separator. Only visit a call
// already parsed as multi-argument, retaining nested expressions and spans.
fn first_argument_delimiter<'a>(
    tokens: &'a [TokenWithSpan],
    name: &Ident,
) -> Option<&'a TokenWithSpan> {
    let start = tokens.iter().position(|t| t.span == name.span)?;
    let mut depth = 0usize;
    for token in &tokens[start + 1..] {
        match token.token {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket if depth <= 1 => return None,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Comma if depth == 1 => return Some(token),
            _ => {}
        }
    }
    None
}

// Adapt the parser's unexpected-token location to MO's scanner contract:
// PrePos is the end of the preceding token, and Col is the byte position after
// scanning the unexpected token. Keep this at the parsing boundary; semantic
// validation errors and recursion budgets retain their own diagnostics.
fn syntax_error(
    sql: &str,
    tokens: &[TokenWithSpan],
    error: &ParserError,
    fallback: TokenWithSpan,
) -> Error {
    let ParserError::ParserError(message) = error else {
        return bad(error.to_string());
    };
    // Our dialect uses this variant for its AST budget, not a grammar error.
    if matches!(
        message.as_str(),
        EXPRESSION_DEPTH_ERROR | BOOLEAN_CHAIN_ERROR
    ) {
        return bad(message);
    }
    let location = message
        .rsplit_once(" at Line: ")
        .and_then(|(_, at)| {
            let (line, column) = at.split_once(", Column: ")?;
            Some((line.parse::<u64>().ok()?, column.parse::<u64>().ok()?))
        })
        .unwrap_or((fallback.span.start.line, fallback.span.start.column));
    let index = tokens.iter().position(|t| {
        !matches!(t.token, Token::Whitespace(_))
            && (t.span.start.line, t.span.start.column) == location
    });
    let unexpected = index.map_or(&fallback, |i| &tokens[i]);
    let offset = |location: sqlparser::tokenizer::Location| {
        let mut line = 1;
        let mut column = 1;
        for (offset, ch) in sql.char_indices() {
            if (line, column) == (location.line, location.column) {
                return offset;
            }
            if ch == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        sql.len()
    };
    let end = offset(unexpected.span.end);
    let preceding = index.map_or(tokens, |i| &tokens[..i]);
    let pre = preceding
        .iter()
        .rev()
        .find(|t| {
            !matches!(
                t.token,
                Token::Whitespace(Whitespace::Space | Whitespace::Newline | Whitespace::Tab)
                    | Token::EOF
            )
        })
        .map_or(0, |t| offset(t.span.end));
    let near = &sql[pre..];
    let mut limit = near.len().min(1024);
    while !near.is_char_boundary(limit) {
        limit -= 1;
    }
    let line = sql[..end].bytes().filter(|&b| b == b'\n').count() + 1;
    let column = sql[..end].rfind('\n').map_or(end, |newline| end - newline);
    Error::new(
        1064,
        "HY000",
        format!(
            "SQL parser error: You have an error in your SQL syntax; check the manual that corresponds to your MatrixOne server version for the right syntax to use. syntax error at line {line} column {column} near \"{}\"{};",
            &near[..limit],
            if near.len() > limit {
                format!(" (total length {})", near.len())
            } else {
                String::new()
            }
        ),
    )
}

// sqlparser 0.53 calls the difference operator EXCEPT. Preserve identifiers,
// quoted names, function calls and spans, including those of snapshot leaves.
fn normalize_set_minus(tokens: &mut [TokenWithSpan]) {
    for i in 0..tokens.len() {
        if !index_hint_word(tokens, i, "minus") {
            continue;
        }
        let mut next = next_index_hint_token(tokens, i + 1);
        if index_hint_word(tokens, next, "all") || index_hint_word(tokens, next, "distinct") {
            next = next_index_hint_token(tokens, next + 1);
        }
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::LParen)) {
            let previous = tokens[..i]
                .iter()
                .rev()
                .find(|t| !matches!(t.token, Token::Whitespace(_)));
            // A relation or projection can end in a bare identifier as well
            // as a closing parenthesis. Do not reinterpret a prefix function.
            if !matches!(
                previous.map(|t| &t.token),
                Some(Token::RParen | Token::Number(..) | Token::SingleQuotedString(_))
            ) && !matches!(previous.map(|t| &t.token), Some(Token::Word(w)) if w.quote_style.is_some() || w.keyword == Keyword::NoKeyword)
            {
                continue;
            }
            while matches!(tokens.get(next).map(|t| &t.token), Some(Token::LParen)) {
                next = next_index_hint_token(tokens, next + 1);
            }
        }
        if index_hint_word(tokens, next, "select")
            && let Token::Word(w) = &mut tokens[i].token
        {
            w.value = "EXCEPT".into();
            w.keyword = Keyword::EXCEPT;
        }
    }
}

// The fixed MO planner carries no cache decision from SQL_NO_CACHE. Consume
// it only among SELECT options and keep quoted identifiers on the usual path.
fn normalize_select_no_cache(sql: &str, tokens: &mut [TokenWithSpan]) -> Result<()> {
    let mut options = false;
    let mut unexpected = None;
    for token in &mut *tokens {
        match &token.token {
            Token::Whitespace(_) | Token::EOF => {}
            Token::Word(word) if word.quote_style.is_none() => {
                if word.value.eq_ignore_ascii_case("SQL_NO_CACHE") {
                    if !options {
                        unexpected = Some(token.clone());
                        break;
                    }
                    token.token = Token::Whitespace(Whitespace::Space);
                } else if word.keyword == Keyword::SELECT {
                    options = true;
                } else if !matches!(word.keyword, Keyword::ALL | Keyword::DISTINCT) {
                    options = false;
                }
            }
            _ => options = false,
        }
    }
    if let Some(token) = unexpected {
        return Err(syntax_error(
            sql,
            tokens,
            &ParserError::ParserError("unexpected SQL_NO_CACHE".into()),
            token,
        ));
    }
    Ok(())
}

// sqlparser 0.53 has no ON DUPLICATE KEY IGNORE node. Remove that complete
// top-level suffix and normalize the parsed INSERT to the existing ignore AST;
// canonical SQL consequently uses the equivalent INSERT IGNORE spelling.
fn normalize_duplicate_key_ignore_tokens(tokens: &mut Vec<TokenWithSpan>) -> bool {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let mut depth = 0usize;
    let mut suffixes = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        match tokens[index].token {
            Token::RParen => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Token::LParen => {
                depth += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0
            && word(index, "on")
            && positions
                .get(n + 1)
                .is_some_and(|&next| word(next, "duplicate"))
            && positions.get(n + 2).is_some_and(|&next| word(next, "key"))
            && positions
                .get(n + 3)
                .is_some_and(|&next| word(next, "ignore"))
        {
            suffixes.push((index, positions[n + 3]));
        }
    }
    let [(start, end)] = suffixes.as_slice() else {
        return false;
    };
    tokens.drain(start..=end);
    true
}

// sqlparser's parse_in recognizes a subquery only when SELECT or WITH directly
// follows its outer parenthesis. Mark MO's parenthesized UNION left operand so
// the dialect can return the complete query to the existing IN normalization.
// Bracket-quoted marker words cannot be produced by the MySQL tokenizer.
fn normalize_parenthesized_in_set_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let mut markers = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        if !word(index, "in") {
            continue;
        }
        let Some(&outer) = positions.get(n + 1) else {
            continue;
        };
        let Some(&nested) = positions.get(n + 2) else {
            continue;
        };
        if tokens[outer].token != Token::LParen || tokens[nested].token != Token::LParen {
            continue;
        }
        let mut first = n + 2;
        while positions
            .get(first)
            .is_some_and(|&index| tokens[index].token == Token::LParen)
        {
            first += 1;
        }
        if !positions
            .get(first)
            .is_some_and(|&index| word(index, "select"))
        {
            continue;
        }
        let mut depth = 1usize;
        let mut parenthesized_union = false;
        for &index in &positions[n + 2..] {
            match tokens[index].token {
                Token::LParen => depth += 1,
                Token::RParen if depth == 1 => break,
                Token::RParen => depth -= 1,
                _ if depth == 1 && word(index, "union") => {
                    parenthesized_union = true;
                    break;
                }
                _ => {}
            }
        }
        if parenthesized_union {
            markers.push(nested);
        }
    }
    for index in markers.into_iter().rev() {
        let mut marker = tokens[index].clone();
        marker.token = Token::Word(Word {
            value: PARENTHESIZED_IN_SET_MARKER.into(),
            quote_style: Some('['),
            keyword: Keyword::NoKeyword,
        });
        tokens.insert(index, marker);
    }
}

// sqlparser's CEIL/FLOOR AST accepts only an unsigned numeric scale and rejects
// columns, parameters, NULL and negative literals before binding. Use its
// ordinary Function AST so MO's overloads and constant-scale checks see all of
// these forms; quoted identifiers and non-call keywords keep their meaning.
fn normalize_scaled_math_function_tokens(tokens: &mut [TokenWithSpan]) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    for (n, &index) in positions.iter().enumerate() {
        if !matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && matches!(word.keyword, Keyword::CEIL | Keyword::FLOOR))
            || !positions
                .get(n + 1)
                .is_some_and(|&next| tokens[next].token == Token::LParen)
        {
            continue;
        }
        let Token::Word(word) = &mut tokens[index].token else {
            unreachable!()
        };
        word.keyword = Keyword::NoKeyword;
    }
}

// sqlparser accepts CAST(... AS SIGNED), but not MO's optional INT/INTEGER.
// Combine only the final type tokens inside a CAST. Conversely, sqlparser's
// INT32 cast type is absent from MO's grammar and must fail at parsing, before
// binding. Strings, projection aliases and persisted legacy SQL stay untouched.
fn normalize_cast_integer_aliases(sql: &str, tokens: &mut Vec<TokenWithSpan>) -> Result<()> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| (!matches!(token.token, Token::Whitespace(_))).then_some(i))
        .collect::<Vec<_>>();
    let word = |token: &Token, name: &str| {
        matches!(token, Token::Word(w)
        if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(name))
    };
    let mut stack = Vec::new();
    let mut replacements = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        match tokens[index].token {
            Token::LParen => stack.push(n > 0 && word(&tokens[positions[n - 1]].token, "cast")),
            Token::RParen => {
                stack.pop();
            }
            _ if stack.last() == Some(&true)
                && word(&tokens[index].token, "as")
                && n + 1 < positions.len() =>
            {
                let alias = &tokens[positions[n + 1]].token;
                if matches!(alias, Token::Word(w) if w.value.eq_ignore_ascii_case("int32")) {
                    return Err(syntax_error(
                        sql,
                        tokens,
                        &ParserError::ParserError("invalid CAST type".into()),
                        tokens[positions[n + 1]].clone(),
                    ));
                }
                if n + 3 >= positions.len() {
                    continue;
                }
                let integer = &tokens[positions[n + 2]].token;
                if (word(alias, "signed") || word(alias, "unsigned"))
                    && (word(integer, "int") || word(integer, "integer"))
                    && matches!(tokens[positions[n + 3]].token, Token::RParen)
                    && let (Token::Word(alias), Token::Word(integer)) = (alias, integer)
                {
                    replacements.push((
                        positions[n + 1],
                        positions[n + 2],
                        format!("{} {}", alias.value, integer.value),
                    ));
                }
            }
            _ => {}
        }
    }
    for (alias, integer, value) in replacements.into_iter().rev() {
        tokens[alias].token = Token::Word(Word {
            value,
            quote_style: None,
            keyword: Keyword::NoKeyword,
        });
        tokens.remove(integer);
    }
    Ok(())
}

// sqlparser accepts DEFAULT CHARSET=<name> and COLLATE=<name> after CREATE
// TABLE, while MO also spells these options CHARACTER SET <name> and COLLATE
// <name>. Normalize only top-level table options; column declarations and
// query COLLATE expressions retain their native grammar and source spans.
fn normalize_create_table_charset_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let Some(first) = positions.first().copied() else {
        return;
    };
    if !word(first, "create")
        || !positions
            .iter()
            .copied()
            .take_while(|index| !matches!(tokens[*index].token, Token::LParen))
            .any(|index| word(index, "table"))
    {
        return;
    }
    let mut depth = 0usize;
    let mut definitions_done = false;
    let mut character_sets = Vec::new();
    let mut equals = Vec::new();
    for (n, index) in positions.iter().copied().enumerate() {
        match tokens[index].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                definitions_done |= depth == 0;
            }
            _ if definitions_done && depth == 0 => {
                let character_set = word(index, "character")
                    && positions.get(n + 1).is_some_and(|next| word(*next, "set"));
                let collation = word(index, "collate");
                if !character_set && !collation {
                    continue;
                }
                let value = if character_set { n + 2 } else { n + 1 };
                let Some(name) = positions.get(value).copied() else {
                    continue;
                };
                if !matches!(tokens[name].token, Token::Word(_)) {
                    continue;
                }
                if character_set {
                    character_sets.push((index, positions[n + 1]));
                }
                let mut token = tokens[index].clone();
                token.token = Token::Eq;
                equals.push((name, token));
            }
            _ => {}
        }
    }
    for (character, set) in character_sets {
        if let Token::Word(word) = &mut tokens[character].token {
            word.value = "DEFAULT".into();
            word.keyword = Keyword::DEFAULT;
        }
        if let Token::Word(word) = &mut tokens[set].token {
            word.value = "CHARSET".into();
            word.keyword = Keyword::CHARSET;
        }
    }
    for (index, token) in equals.into_iter().rev() {
        tokens.insert(index, token);
    }
}

// sqlparser 0.53 stores a CREATE TABLE AUTO_INCREMENT option as u32, while
// MO carries it as uint64. Preserve wider integer tokens outside that AST
// field and leave a zero placeholder for the supported-shape round trip.
fn normalize_wide_auto_increment_start(tokens: &mut [TokenWithSpan]) -> Option<u64> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let first = positions.first().copied()?;
    if !word(first, "create")
        || !positions
            .iter()
            .copied()
            .take_while(|index| !matches!(tokens[*index].token, Token::LParen))
            .any(|index| word(index, "table"))
    {
        return None;
    }
    let mut depth = 0usize;
    let mut definitions_done = false;
    let mut replacement = None;
    for (n, index) in positions.iter().copied().enumerate() {
        match tokens[index].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                definitions_done |= depth == 0;
            }
            _ if definitions_done && depth == 0 => {
                if word(index, "as") || word(index, "select") {
                    break;
                }
                if !word(index, "auto_increment") {
                    continue;
                }
                let mut value = n + 1;
                if positions
                    .get(value)
                    .is_some_and(|next| tokens[*next].token == Token::Eq)
                {
                    value += 1;
                }
                let Some(value_index) = positions.get(value).copied() else {
                    continue;
                };
                let Token::Number(number, _) = &tokens[value_index].token else {
                    continue;
                };
                if number.parse::<u32>().is_ok() {
                    continue;
                }
                if let Ok(start) = number.parse::<u64>() {
                    replacement = Some((value_index, start));
                    break;
                }
            }
            _ => {}
        }
    }
    let (index, start) = replacement?;
    let Token::Number(number, _) = &mut tokens[index].token else {
        unreachable!();
    };
    *number = "0".into();
    Some(start)
}

// sqlparser 0.53 requires a constraint name after ALTER ... ADD CONSTRAINT.
// Remove only that redundant token from the unnamed PRIMARY KEY form.
fn normalize_key_ddl_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let Some(first) = positions.first().copied() else {
        return;
    };
    let table = positions.get(1).is_some_and(|index| word(*index, "table"));
    if !word(first, "alter") || !table {
        return;
    }
    let mut removals = Vec::new();
    for window in positions.windows(4) {
        if word(window[0], "add")
            && word(window[1], "constraint")
            && word(window[2], "primary")
            && word(window[3], "key")
        {
            removals.push(window[1]);
        }
    }
    for index in removals.into_iter().rev() {
        tokens.remove(index);
    }
}

struct ParsedIndexHint {
    end: usize,
    marker: String,
    indexes: Vec<TokenWithSpan>,
}

fn next_index_hint_token(tokens: &[TokenWithSpan], mut index: usize) -> usize {
    while index < tokens.len() && matches!(tokens[index].token, Token::Whitespace(_)) {
        index += 1;
    }
    index
}

fn index_hint_word(tokens: &[TokenWithSpan], index: usize, expected: &str) -> bool {
    matches!(tokens.get(index).map(|token| &token.token), Some(Token::Word(word))
        if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
}

fn parse_index_hint(tokens: &[TokenWithSpan], start: usize) -> Option<ParsedIndexHint> {
    let action = ["use", "ignore", "force"]
        .into_iter()
        .find(|action| index_hint_word(tokens, start, action))?;
    let kind = next_index_hint_token(tokens, start + 1);
    if !index_hint_word(tokens, kind, "index") && !index_hint_word(tokens, kind, "key") {
        return None;
    }
    let mut cursor = next_index_hint_token(tokens, kind + 1);
    let mut scope = "";
    if index_hint_word(tokens, cursor, "for") {
        let subject = next_index_hint_token(tokens, cursor + 1);
        if index_hint_word(tokens, subject, "join") {
            scope = "_join";
            cursor = next_index_hint_token(tokens, subject + 1);
        } else {
            let by = next_index_hint_token(tokens, subject + 1);
            if !index_hint_word(tokens, by, "by") {
                return None;
            }
            if index_hint_word(tokens, subject, "order") {
                scope = "_order_by";
            } else if index_hint_word(tokens, subject, "group") {
                scope = "_group_by";
            } else {
                return None;
            }
            cursor = next_index_hint_token(tokens, by + 1);
        }
    }
    if !matches!(
        tokens.get(cursor).map(|token| &token.token),
        Some(Token::LParen)
    ) {
        return None;
    }
    cursor = next_index_hint_token(tokens, cursor + 1);
    let mut indexes = Vec::new();
    let mut after_comma = false;
    let end = loop {
        if matches!(
            tokens.get(cursor).map(|token| &token.token),
            Some(Token::RParen)
        ) {
            if after_comma {
                return None;
            }
            break cursor + 1;
        }
        if !matches!(
            tokens.get(cursor).map(|token| &token.token),
            Some(Token::Word(_))
        ) {
            return None;
        }
        indexes.push(tokens[cursor].clone());
        cursor = next_index_hint_token(tokens, cursor + 1);
        match tokens.get(cursor).map(|token| &token.token) {
            Some(Token::Comma) => {
                after_comma = true;
                cursor = next_index_hint_token(tokens, cursor + 1);
            }
            Some(Token::RParen) => break cursor + 1,
            _ => return None,
        }
    };
    Some(ParsedIndexHint {
        end,
        marker: format!("{INDEX_HINT_MARKER_PREFIX}{action}{scope}"),
        indexes,
    })
}

// sqlparser 0.53 exposes only MSSQL WITH (...) hints. Normalize MySQL's full
// index-hint grammar into bracket-quoted internal functions in that AST field;
// live MySQL tokenization cannot produce those markers itself.
fn normalize_index_hint_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let mut output = Vec::with_capacity(tokens.len());
    let mut cursor = 0;
    while cursor < tokens.len() {
        let Some(first) = parse_index_hint(tokens, cursor) else {
            output.push(tokens[cursor].clone());
            cursor += 1;
            continue;
        };
        let span = tokens[cursor].span;
        let mut hints = vec![first];
        let mut end = hints[0].end;
        loop {
            let next = next_index_hint_token(tokens, end);
            let Some(hint) = parse_index_hint(tokens, next) else {
                break;
            };
            end = hint.end;
            hints.push(hint);
        }
        macro_rules! push_token {
            ($token:expr) => {
                output.push(TokenWithSpan::new($token, span))
            };
        }
        push_token!(Token::make_keyword("WITH"));
        push_token!(Token::LParen);
        for (position, hint) in hints.into_iter().enumerate() {
            if position != 0 {
                push_token!(Token::Comma);
            }
            push_token!(Token::make_word(&hint.marker, Some('[')));
            push_token!(Token::LParen);
            for (index, name) in hint.indexes.into_iter().enumerate() {
                if index != 0 {
                    push_token!(Token::Comma);
                }
                output.push(name);
            }
            push_token!(Token::RParen);
        }
        push_token!(Token::RParen);
        cursor = end;
    }
    *tokens = output;
}

fn index_comment_literal(token: &Token) -> Option<String> {
    match token {
        Token::Word(Word {
            value,
            keyword: Keyword::NoKeyword,
            ..
        })
        | Token::SingleQuotedString(value)
        | Token::DoubleQuotedString(value)
        | Token::UnicodeStringLiteral(value) => Some(value.clone()),
        _ => None,
    }
}

// sqlparser 0.53 has no key-prefix storage in its index columns. Remove only
// decimal prefix lengths from key parts and retain them for the schema binder.
fn scan_index_prefixes(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    depths: &[usize],
    open: usize,
    close: usize,
    removals: &mut Vec<usize>,
) -> Vec<Option<u32>> {
    let content_depth = depths[open] + 1;
    let mut prefixes = Vec::new();
    let mut start = open + 1;
    for cursor in open + 1..=close {
        let boundary = cursor == close
            || (depths[cursor] == content_depth
                && matches!(tokens[positions[cursor]].token, Token::Comma));
        if !boundary {
            continue;
        }
        let mut prefix = None;
        if start + 3 < cursor
            && matches!(tokens[positions[start + 1]].token, Token::LParen)
            && matches!(tokens[positions[start + 3]].token, Token::RParen)
            && let Token::Number(number, _) = &tokens[positions[start + 2]].token
            && let Ok(length) = number.parse::<u32>()
        {
            prefix = Some(length);
            removals.extend((1..=3).map(|offset| positions[start + offset]));
        }
        prefixes.push(prefix);
        start = cursor + 1;
    }
    if prefixes.iter().all(Option::is_none) {
        Vec::new()
    } else {
        prefixes
    }
}

// sqlparser 0.53 has no option storage on a plain table INDEX or CreateIndex.
// Strip only recognized trailing index options, retaining their values for the
// common schema binder. Unknown options remain in the token stream and fail the
// ordinary supported-shape check instead of being silently discarded.
fn scan_index_tail(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    mut cursor: usize,
    end: usize,
    options: &mut IndexOptions,
    removals: &mut Vec<usize>,
) {
    let word = |index: usize, expected: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
    };
    while cursor + 1 < end {
        let option = positions[cursor];
        let value = positions[cursor + 1];
        if word(option, "lists") {
            let (number, consumed) = if tokens[value].token == Token::Eq && cursor + 2 < end {
                (positions[cursor + 2], 3)
            } else {
                (value, 2)
            };
            let Token::Number(number, _) = &tokens[number].token else {
                break;
            };
            options.lists = Some(number.clone());
            removals.extend((0..consumed).map(|offset| positions[cursor + offset]));
            cursor += consumed;
            continue;
        }
        if word(option, "op_type")
            && let Some(op_type) = index_comment_literal(&tokens[value].token)
        {
            options.op_type = op_type;
            removals.extend([option, value]);
            cursor += 2;
            continue;
        }
        if word(option, "with")
            && word(value, "parser")
            && cursor + 2 < end
            && let Token::Word(parser) = &tokens[positions[cursor + 2]].token
            && parser.quote_style.is_none()
        {
            options.parser.clone_from(&parser.value);
            removals.extend([option, value, positions[cursor + 2]]);
            cursor += 3;
            continue;
        }
        if word(option, "comment")
            && let Some(comment) = index_comment_literal(&tokens[value].token)
        {
            options.comment = comment;
        } else if word(option, "using")
            && let Token::Word(algorithm) = &tokens[value].token
            && algorithm.quote_style.is_none()
        {
            // Preserve an unsupported algorithm through duplicate options so a
            // later BTREE cannot hide an earlier invalid declaration.
            if options.algorithm.is_empty()
                || (options.algorithm.eq_ignore_ascii_case("btree")
                    && !algorithm.value.eq_ignore_ascii_case("btree"))
            {
                options.algorithm.clone_from(&algorithm.value);
            }
        } else {
            break;
        }
        removals.extend([option, value]);
        cursor += 2;
    }
}

fn matching_index_rparen(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    depths: &[usize],
    open: usize,
    end: usize,
) -> Option<usize> {
    (open + 1..end).find(|&cursor| {
        depths[cursor] == depths[open] + 1
            && matches!(tokens[positions[cursor]].token, Token::RParen)
    })
}

fn table_constraint_options(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    depths: &[usize],
    start: usize,
    end: usize,
    removals: &mut Vec<usize>,
) -> Option<IndexOptions> {
    let word = |cursor: usize, expected: &str| {
        matches!(&tokens[positions[cursor]].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
    };
    let mut first = start;
    if first < end && word(first, "constraint") {
        first += 1;
        if first < end
            && ![
                "unique", "primary", "foreign", "check", "index", "key", "fulltext", "spatial",
            ]
            .iter()
            .any(|keyword| word(first, keyword))
        {
            first += 1;
        }
    }
    if first >= end
        || !(word(first, "unique")
            || word(first, "index")
            || word(first, "key")
            || word(first, "fulltext"))
    {
        return None;
    }
    let open = (first..end).find(|&cursor| {
        depths[cursor] == 1 && matches!(tokens[positions[cursor]].token, Token::LParen)
    })?;
    let close = matching_index_rparen(tokens, positions, depths, open, end)?;
    let mut options = IndexOptions {
        fulltext: word(first, "fulltext"),
        ..IndexOptions::default()
    };
    options.prefix_lengths = scan_index_prefixes(tokens, positions, depths, open, close, removals);
    if open >= first + 2 && word(open - 2, "using") {
        let algorithm = positions[open - 1];
        if let Token::Word(algorithm) = &tokens[algorithm].token
            && algorithm.quote_style.is_none()
        {
            options.algorithm.clone_from(&algorithm.value);
            removals.extend([positions[open - 2], positions[open - 1]]);
        }
    }
    scan_index_tail(tokens, positions, close + 1, end, &mut options, removals);
    Some(options)
}

fn normalize_index_option_tokens(tokens: &mut Vec<TokenWithSpan>) -> Vec<IndexOptions> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let mut depths = Vec::with_capacity(positions.len());
    let mut depth = 0usize;
    for &index in &positions {
        depths.push(depth);
        match tokens[index].token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let word = |cursor: usize, expected: &str| {
        positions.get(cursor).is_some_and(|&index| {
            matches!(&tokens[index].token, Token::Word(word)
                if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
        })
    };
    let mut options = Vec::new();
    let mut removals = Vec::new();
    let create_table = word(0, "create")
        && positions.iter().enumerate().any(|(cursor, &index)| {
            depths[cursor] == 0
                && matches!(tokens[index].token, Token::LParen)
                && (1..cursor).any(|cursor| word(cursor, "table"))
        });
    if create_table {
        let outer = (1..positions.len()).find(|&cursor| {
            depths[cursor] == 0 && matches!(tokens[positions[cursor]].token, Token::LParen)
        });
        if let Some(outer) = outer {
            let mut start = outer + 1;
            let mut cursor = start;
            while cursor < positions.len() {
                let boundary = (depths[cursor] == 1
                    && matches!(tokens[positions[cursor]].token, Token::Comma))
                    || (depths[cursor] == 1
                        && matches!(tokens[positions[cursor]].token, Token::RParen));
                if boundary {
                    if let Some(index_options) = table_constraint_options(
                        tokens,
                        &positions,
                        &depths,
                        start,
                        cursor,
                        &mut removals,
                    ) {
                        options.push(index_options);
                    }
                    if matches!(tokens[positions[cursor]].token, Token::RParen) {
                        break;
                    }
                    start = cursor + 1;
                }
                cursor += 1;
            }
        }
    } else if word(0, "create")
        && (word(1, "index") || ((word(1, "unique") || word(1, "fulltext")) && word(2, "index")))
    {
        let index = if word(1, "index") { 1 } else { 2 };
        let on =
            (index + 1..positions.len()).find(|&cursor| depths[cursor] == 0 && word(cursor, "on"));
        if let Some(on) = on {
            let mut index_options = IndexOptions {
                fulltext: word(1, "fulltext"),
                ..IndexOptions::default()
            };
            if index_options.fulltext {
                removals.push(positions[1]);
            }
            // MO accepts CREATE INDEX name USING BTREE ON table (...), while
            // sqlparser only stores USING after the table name.
            if on >= 2 && word(on - 2, "using") {
                let algorithm = positions[on - 1];
                if let Token::Word(algorithm_word) = &tokens[algorithm].token
                    && algorithm_word.quote_style.is_none()
                {
                    index_options.algorithm.clone_from(&algorithm_word.value);
                    removals.extend([positions[on - 2], algorithm]);
                }
            }
            if let Some(open) = (on + 1..positions.len()).find(|&cursor| {
                depths[cursor] == 0 && matches!(tokens[positions[cursor]].token, Token::LParen)
            }) && let Some(close) =
                matching_index_rparen(tokens, &positions, &depths, open, positions.len())
            {
                index_options.prefix_lengths =
                    scan_index_prefixes(tokens, &positions, &depths, open, close, &mut removals);
                let end = (close + 1..positions.len())
                    .find(|&cursor| matches!(tokens[positions[cursor]].token, Token::SemiColon))
                    .unwrap_or(positions.len());
                scan_index_tail(
                    tokens,
                    &positions,
                    close + 1,
                    end,
                    &mut index_options,
                    &mut removals,
                );
            }
            options.push(index_options);
        }
    } else if word(0, "alter")
        && word(1, "table")
        && let Some(add) =
            (2..positions.len()).find(|&cursor| depths[cursor] == 0 && word(cursor, "add"))
        && let Some(open) = (add + 1..positions.len()).find(|&cursor| {
            depths[cursor] == 0 && matches!(tokens[positions[cursor]].token, Token::LParen)
        })
    {
        let mut first = add + 1;
        if word(first, "constraint") {
            first += 2;
        }
        if (word(first, "unique")
            || word(first, "index")
            || word(first, "key")
            || word(first, "fulltext"))
            && let Some(close) =
                matching_index_rparen(tokens, &positions, &depths, open, positions.len())
        {
            let end = (close + 1..positions.len())
                .find(|&cursor| {
                    depths[cursor] == 0
                        && matches!(
                            tokens[positions[cursor]].token,
                            Token::Comma | Token::SemiColon
                        )
                })
                .unwrap_or(positions.len());
            let mut index_options = IndexOptions {
                fulltext: word(first, "fulltext"),
                ..IndexOptions::default()
            };
            index_options.prefix_lengths =
                scan_index_prefixes(tokens, &positions, &depths, open, close, &mut removals);
            if open >= first + 2 && word(open - 2, "using") {
                let algorithm = positions[open - 1];
                if let Token::Word(algorithm) = &tokens[algorithm].token
                    && algorithm.quote_style.is_none()
                {
                    index_options.algorithm.clone_from(&algorithm.value);
                    removals.extend([positions[open - 2], positions[open - 1]]);
                }
            }
            scan_index_tail(
                tokens,
                &positions,
                close + 1,
                end,
                &mut index_options,
                &mut removals,
            );
            options.push(index_options);
        }
    }
    removals.sort_unstable();
    removals.dedup();
    for index in removals.into_iter().rev() {
        tokens.remove(index);
    }
    options
}

// sqlparser 0.53 has FLOAT(M) but unit DOUBLE/REAL, so native variants cannot
// retain MO's FLOAT/DOUBLE/REAL declaration arguments. Carry them through a
// transient custom type, then restore a canonical AST before shape validation.
fn normalize_float_declaration_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let first = positions.first().copied();
    let ddl = first.is_some_and(|first| {
        if word(first, "alter") {
            positions.get(1).is_some_and(|index| word(*index, "table"))
        } else if word(first, "create") {
            positions
                .iter()
                .copied()
                .take_while(|index| !matches!(tokens[*index].token, Token::LParen))
                .any(|index| word(index, "table"))
        } else {
            false
        }
    });
    if !ddl {
        return;
    }
    let mut replacements = Vec::new();
    for (n, start) in positions.iter().copied().enumerate() {
        let Some(name) = ["float", "double", "real"]
            .into_iter()
            .find(|name| word(start, name))
        else {
            continue;
        };
        let Some(open) = positions.get(n + 1).copied() else {
            continue;
        };
        if tokens[open].token != Token::LParen {
            continue;
        }
        let Some(precision) = positions.get(n + 2).copied() else {
            continue;
        };
        let Token::Number(precision_value, _) = &tokens[precision].token else {
            continue;
        };
        if precision_value.is_empty() || !precision_value.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut scale = None;
        if positions
            .get(n + 3)
            .is_some_and(|index| tokens[*index].token == Token::Comma)
        {
            let Some(scale_index) = positions.get(n + 4).copied() else {
                continue;
            };
            let Token::Number(value, _) = &tokens[scale_index].token else {
                continue;
            };
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            scale = Some((scale_index, value));
        }
        let consumed = if scale.is_some() { 5 } else { 3 };
        let Some(close) = positions.get(n + consumed).copied() else {
            continue;
        };
        if tokens[close].token != Token::RParen {
            continue;
        }
        let mut value = format!("__mors_{name}_{precision_value}");
        if let Some((_, scale)) = scale {
            value.push('_');
            value.push_str(scale);
        }
        replacements.push((start, close, value));
    }
    for (start, close, value) in replacements.into_iter().rev() {
        let mut replacement = tokens[start].clone();
        replacement.token = Token::Word(Word {
            value,
            quote_style: None,
            keyword: Keyword::NoKeyword,
        });
        tokens.splice(start..=close, [replacement]);
    }
}

fn restore_float_declaration(data_type: &mut DataType) {
    let DataType::Custom(name, sizes) = data_type else {
        return;
    };
    if name.0.len() != 1 || name.0[0].quote_style.is_some() || !sizes.is_empty() {
        return;
    }
    let value = &name.0[0].value;
    let Some((base, arguments)) = ["float", "double", "real"].into_iter().find_map(|base| {
        value
            .strip_prefix(&format!("__mors_{base}_"))
            .map(|args| (base, args))
    }) else {
        return;
    };
    let arguments = arguments.split('_').collect::<Vec<_>>();
    if !(1..=2).contains(&arguments.len())
        || arguments
            .iter()
            .any(|value| value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()))
    {
        return;
    }
    *data_type = DataType::Custom(
        ObjectName(vec![Ident::new(base)]),
        arguments.into_iter().map(str::to_owned).collect(),
    );
}

fn restore_float_declarations(statement: &mut Statement) {
    match statement {
        Statement::CreateTable(create) => {
            for column in &mut create.columns {
                restore_float_declaration(&mut column.data_type);
            }
        }
        Statement::AlterTable { operations, .. } => {
            for operation in operations {
                match operation {
                    AlterTableOperation::AddColumn { column_def, .. } => {
                        restore_float_declaration(&mut column_def.data_type);
                    }
                    AlterTableOperation::ModifyColumn { data_type, .. } => {
                        restore_float_declaration(data_type);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn tokenize(sql: &str, legacy: bool) -> Result<Vec<TokenWithSpan>> {
    let dialect = MySqlDialect {};
    let mut tokens = Tokenizer::new(&dialect, sql)
        .tokenize_with_location()
        .map_err(|e| bad(e.to_string()))?;
    if !legacy && (sql.contains(r"\_") || sql.contains(r"\%")) {
        let raw = Tokenizer::new(&dialect, sql)
            .with_unescape(false)
            .tokenize_with_location()
            .map_err(|e| bad(e.to_string()))?;
        if raw.len() != tokens.len() {
            return Err(bad("inconsistent SQL tokenization"));
        }
        for (token, raw) in tokens.iter_mut().zip(raw) {
            if token.span != raw.span {
                return Err(bad("inconsistent SQL token positions"));
            }
            let (value, quote) = match (&mut token.token, raw.token) {
                (Token::SingleQuotedString(value), Token::SingleQuotedString(raw)) => {
                    ((value, raw), '\'')
                }
                (Token::DoubleQuotedString(value), Token::DoubleQuotedString(raw)) => {
                    ((value, raw), '"')
                }
                _ => continue,
            };
            let (value, raw) = value;
            let mut chars = raw.chars();
            let mut adjusted = String::with_capacity(raw.len());
            let mut changed = false;
            while let Some(ch) = chars.next() {
                adjusted.push(ch);
                if ch == '\\'
                    && let Some(next) = chars.next()
                {
                    if next == '_' || next == '%' {
                        adjusted.push('\\');
                        changed = true;
                    }
                    adjusted.push(next);
                }
            }
            if changed {
                // Delegate all other quote and backslash decoding to the same
                // tokenizer; only the two MySQL wildcard escapes differ.
                let quoted = format!("{quote}{adjusted}{quote}");
                let decoded = Tokenizer::new(&dialect, &quoted)
                    .tokenize()
                    .map_err(|e| bad(e.to_string()))?;
                *value = match decoded.as_slice() {
                    [Token::SingleQuotedString(v)] | [Token::DoubleQuotedString(v)] => v.clone(),
                    _ => return Err(bad("invalid SQL string token")),
                };
            }
        }
    }
    Ok(tokens)
}
// Compare a reconstructed supported AST, so additional clauses cannot be ignored.
fn supported(statement: &Statement, canonical: String) -> Result<()> {
    if *statement != parse_with_dialect(&canonical, false, true)? {
        Err(Error::unsupported("statement contains unsupported clauses"))
    } else {
        Ok(())
    }
}
fn clear_comment_values(column: &mut ColumnDef) {
    for option in &mut column.options {
        if let ColumnOption::Comment(value) = &mut option.option {
            value.clear();
        }
    }
}
fn join<T: std::fmt::Display>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
fn where_clause(selection: &Option<Expr>) -> String {
    selection
        .as_ref()
        .map(|e| format!(" WHERE {e}"))
        .unwrap_or_default()
}

fn autocommit_value(expr: &Expr) -> Result<bool> {
    let value = match expr {
        Expr::Value(Value::Null) => return Ok(true),
        Expr::Value(Value::Boolean(value)) => return Ok(*value),
        Expr::Value(Value::Number(value, _))
        | Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            value.as_str()
        }
        Expr::Identifier(value) if value.quote_style.is_none() => value.value.as_str(),
        _ => {
            return Err(Error::unsupported(
                "autocommit expressions are not implemented",
            ));
        }
    };
    match value.to_ascii_uppercase().as_str() {
        "1" | "ON" | "DEFAULT" => Ok(true),
        "0" | "OFF" => Ok(false),
        _ => Err(Error::new(
            20101,
            "HY000",
            "internal error: convert to the system variable bool type failed",
        )),
    }
}
fn index_hint_names(expr: &Expr) -> Result<Vec<&Ident>> {
    let unsupported = || Error::unsupported("table hint is not implemented");
    let Expr::Function(function) = expr else {
        return Err(unsupported());
    };
    let [name] = function.name.0.as_slice() else {
        return Err(unsupported());
    };
    let valid_marker = name.quote_style == Some('[')
        && name
            .value
            .strip_prefix(INDEX_HINT_MARKER_PREFIX)
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "use"
                        | "use_join"
                        | "use_order_by"
                        | "use_group_by"
                        | "ignore"
                        | "ignore_join"
                        | "ignore_order_by"
                        | "ignore_group_by"
                        | "force"
                        | "force_join"
                        | "force_order_by"
                        | "force_group_by"
                )
            });
    if !valid_marker {
        return Err(unsupported());
    }
    crate::bind::args(function)?
        .into_iter()
        .map(|expr| match expr {
            Expr::Identifier(name) => Ok(name),
            _ => Err(unsupported()),
        })
        .collect()
}

pub(crate) fn relation(table: &TableWithJoins) -> Result<&ObjectName> {
    let unsupported =
        || Error::unsupported("joins, table aliases and table functions are not implemented");
    let TableFactor::Table {
        name,
        alias,
        args: None,
        with_hints,
        version: None,
        with_ordinality: false,
        partitions,
        json_path: None,
    } = &table.relation
    else {
        return Err(unsupported());
    };
    if !table.joins.is_empty()
        || !partitions.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty())
    {
        return Err(unsupported());
    }
    for hint in with_hints {
        index_hint_names(hint)?;
    }
    Ok(name)
}

// Hints currently validate the chosen catalog names; row-source selection keeps
// using the existing executor. Authorization has already succeeded at both call
// sites, so an unknown index cannot disclose metadata for an inaccessible table.
pub(crate) fn validate_index_hints(table: &TableWithJoins, schema: &Schema) -> Result<()> {
    let name = relation(table)?;
    let TableFactor::Table { with_hints, .. } = &table.relation else {
        unreachable!()
    };
    for hint in with_hints {
        for index in index_hint_names(hint)? {
            let exists = if crate::schema::name_eq(&index.value, "PRIMARY") {
                !schema.primary.is_empty()
            } else {
                schema
                    .indexes
                    .iter()
                    .any(|candidate| crate::schema::name_eq(&candidate.name, &index.value))
            };
            if !exists {
                return Err(Error::new(
                    1176,
                    "42000",
                    format!(
                        "Key '{}' doesn't exist in table '{}'",
                        index.value,
                        name.0.last().expect("table name").value
                    ),
                ));
            }
        }
    }
    Ok(())
}

const MAX_JOIN_SOURCES: usize = 64;

/// A global COUNT(*) is invariant under an equivalent inner-join order.
pub(crate) fn is_global_join_count(query: &Query) -> bool {
    is_multi(query) && global_count(query, false)
}

fn global_count(query: &Query, allow_column: bool) -> bool {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit.is_some()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.limit_by.is_empty()
        || select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
    {
        return false;
    }
    let expr = match select.projection.as_slice() {
        [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] => expr,
        _ => return false,
    };
    let Expr::Function(function) = crate::bind::unparenthesized(expr) else {
        return false;
    };
    let FunctionArguments::List(args) = &function.args else {
        return false;
    };
    matches!(function.name.0.as_slice(), [name] if name.value.eq_ignore_ascii_case("count"))
        && matches!(function.parameters, FunctionArguments::None)
        && function.filter.is_none()
        && function.over.is_none()
        && function.null_treatment.is_none()
        && function.within_group.is_empty()
        && args.duplicate_treatment.is_none()
        && args.clauses.is_empty()
        && match args.args.as_slice() {
            [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)] => true,
            [
                FunctionArg::Unnamed(FunctionArgExpr::Expr(
                    Expr::Identifier(_) | Expr::CompoundIdentifier(_),
                )),
            ] => allow_column,
            _ => false,
        }
}

pub(crate) fn is_multi(query: &Query) -> bool {
    fn nested(table: &TableWithJoins) -> bool {
        !table.joins.is_empty()
            || matches!(table.relation, TableFactor::NestedJoin { .. })
            || table
                .joins
                .iter()
                .any(|join| matches!(join.relation, TableFactor::NestedJoin { .. }))
    }
    matches!(query.body.as_ref(), SetExpr::Select(s) if s.from.len() > 1 || s.from.iter().any(nested))
}

pub(crate) fn has_derived(query: &Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            if matches!(factor, TableFactor::Derived { .. }) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find).is_break()
}

pub(crate) fn has_derived_source(query: &Query) -> bool {
    matches!(query.body.as_ref(), SetExpr::Select(_))
        && sources(query).is_ok_and(|sources| {
            sources
                .iter()
                .any(|s| matches!(s.relation, TableFactor::Derived { .. }))
        })
}

pub(crate) fn aliased_schema(mut schema: Schema, alias: Option<&TableAlias>) -> Result<Schema> {
    let columns = alias.map_or(&[][..], |alias| alias.columns.as_slice());
    if columns.len() > schema.fields.len() {
        return Err(bad("too many derived column aliases"));
    }
    for (field, alias) in schema.fields.iter_mut().zip(columns) {
        field.name = alias.name.value.clone();
    }
    let mut names = HashSet::new();
    for field in &schema.fields {
        if !names.insert(crate::schema::fold_name(&field.name)) {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: ambiguous column reference '{}'",
                    alias.map_or_else(
                        || field.name.clone(),
                        |alias| format!("{}.{}", alias.name.value, field.name)
                    )
                ),
            ));
        }
    }
    Ok(schema)
}

pub(crate) fn derived_source(
    table: &TableWithJoins,
) -> Result<Option<(&Query, Option<&TableAlias>)>> {
    match &table.relation {
        TableFactor::Derived {
            lateral: false,
            subquery,
            alias,
        } if table.joins.is_empty() => {
            if alias
                .iter()
                .flat_map(|alias| &alias.columns)
                .any(|column| column.data_type.is_some())
            {
                return Err(Error::unsupported(
                    "typed derived column aliases are not implemented",
                ));
            }
            Ok(Some((subquery, alias.as_ref())))
        }
        TableFactor::Derived { .. } => Err(Error::unsupported(
            "LATERAL derived tables are not implemented",
        )),
        _ => Ok(None),
    }
}

fn one(factor: &TableFactor) -> Result<TableWithJoins> {
    let table = TableWithJoins {
        relation: factor.clone(),
        joins: vec![],
    };
    if crate::series::source(&table)?.is_none() && derived_source(&table)?.is_none() {
        relation(&table)?;
    }
    Ok(table)
}

fn validate_derived_source(table: &TableWithJoins, check_shape: bool) -> Result<()> {
    if let Some((subquery, _)) = derived_source(table)? {
        match classify(Statement::Query(Box::new(subquery.clone())), 0, check_shape)? {
            Command::Select(_, _) => Ok(()),
            _ => Err(Error::unsupported("derived query is not implemented")),
        }
    } else {
        Ok(())
    }
}

fn validate_factor(factor: &TableFactor, check_shape: bool, count: &mut usize) -> Result<()> {
    if let TableFactor::NestedJoin {
        table_with_joins,
        alias,
    } = factor
    {
        if alias.is_some() {
            return Err(Error::unsupported(
                "aliases on parenthesized JOIN sources are not implemented",
            ));
        }
        return validate_table(table_with_joins, check_shape, count, false);
    }
    let source = one(factor)?;
    validate_derived_source(&source, check_shape)?;
    *count += 1;
    Ok(())
}

fn validate_table(
    table: &TableWithJoins,
    check_shape: bool,
    count: &mut usize,
    allow_apply: bool,
) -> Result<()> {
    validate_factor(&table.relation, check_shape, count)?;
    for join in &table.joins {
        validate_factor(&join.relation, check_shape, count)?;
        let cross_apply = allow_apply
            && matches!(join.join_operator, JoinOperator::CrossApply)
            && crate::series::is_apply_factor(&join.relation);
        if join.global
            || !(cross_apply
                || matches!(
                    join.join_operator,
                    JoinOperator::CrossJoin
                        | JoinOperator::Inner(JoinConstraint::None)
                        | JoinOperator::Inner(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                        | JoinOperator::LeftOuter(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                        | JoinOperator::RightOuter(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                        | JoinOperator::FullOuter(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                ))
        {
            return Err(Error::unsupported(
                "JOIN operator or constraint is not implemented",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_from(from: &[TableWithJoins], check_shape: bool) -> Result<()> {
    let mut count = 0;
    for table in from {
        let apply = from.len() == 1
            && table.joins.len() == 1
            && matches!(
                table.relation,
                TableFactor::Table { args: None, .. } | TableFactor::Derived { lateral: false, .. }
            );
        validate_table(table, check_shape, &mut count, apply)?;
    }
    if count > MAX_JOIN_SOURCES {
        return Err(Error::resource("more than 64 join sources"));
    }
    Ok(())
}

fn append_sources(table: &TableWithJoins, result: &mut Vec<TableWithJoins>) -> Result<()> {
    fn append(factor: &TableFactor, result: &mut Vec<TableWithJoins>) -> Result<()> {
        if let TableFactor::NestedJoin {
            table_with_joins,
            alias: None,
        } = factor
        {
            return append_sources(table_with_joins, result);
        }
        result.push(one(factor)?);
        Ok(())
    }
    append(&table.relation, result)?;
    for join in &table.joins {
        append(&join.relation, result)?;
    }
    Ok(())
}

pub(crate) fn sources(query: &Query) -> Result<Vec<TableWithJoins>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    let mut result = Vec::new();
    for table in &select.from {
        append_sources(table, &mut result)?;
    }
    Ok(result)
}

pub(crate) fn multi_update(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Update { table, from, .. }
            if from.is_some()
                || !table.joins.is_empty()
                || matches!(table.relation, TableFactor::NestedJoin { .. })
    )
}

pub(crate) fn projected_update(command: &Command) -> bool {
    matches!(
        command,
        Command::Update(statement, _, order_by, _)
            if multi_update(statement) || !order_by.is_empty()
    )
}

pub(crate) fn projected_delete(delete: &Delete) -> bool {
    !delete.tables.is_empty() || delete.using.is_some()
}

pub(crate) fn projected_write(command: &Command) -> bool {
    projected_update(command)
        || matches!(command, Command::Delete(delete, _) if projected_delete(delete))
}

pub(crate) fn update_query_table(
    table: &TableWithJoins,
    from: Option<&TableWithJoins>,
) -> TableWithJoins {
    let mut query = table.clone();
    if let Some(from) = from {
        // The complete FROM tree is the right operand of the target CROSS JOIN.
        // In particular, target CROSS (b LEFT JOIN c) must not become
        // (target CROSS b) LEFT JOIN c.
        query.joins.push(Join {
            relation: nested_update_source(from.clone()),
            global: false,
            join_operator: JoinOperator::CrossJoin,
        });
    }
    query
}

pub(crate) fn update_sources(table: &TableWithJoins) -> Result<Vec<TableWithJoins>> {
    let mut result = Vec::new();
    append_sources(table, &mut result)?;
    Ok(result)
}

fn pseudo_dual(table: &TableFactor) -> bool {
    matches!(table, TableFactor::Table { name, .. }
        if name.0.len() == 1 && name.0[0].value.eq_ignore_ascii_case("dual"))
}

fn contains_dual(table: &TableWithJoins) -> bool {
    fn factor(factor: &TableFactor) -> bool {
        match factor {
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => contains_dual(table_with_joins),
            factor => pseudo_dual(factor),
        }
    }
    factor(&table.relation) || table.joins.iter().any(|join| factor(&join.relation))
}

// Pinned MO bindTable treats even quoted, unqualified DUAL as a columnless
// VALUE_SCAN. Normalize only validated live SQL, before source authorization
// and routing. Qualified db.dual and legacy stored definitions stay relations.
fn normalize_dual(statement: &mut Statement) -> Result<()> {
    if normalize_dual_sources(statement)? && matches!(statement, Statement::CreateView { .. }) {
        return Err(Error::unsupported(
            "persistent DUAL views are not implemented",
        ));
    }
    Ok(())
}

fn normalize_dual_sources(ast: &mut impl VisitMut) -> Result<bool> {
    struct Dual(bool);
    impl VisitorMut for Dual {
        type Break = Error;

        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
            let SetExpr::Select(select) = query.body.as_mut() else {
                return ControlFlow::Continue(());
            };
            if !select.from.iter().any(contains_dual) {
                return ControlFlow::Continue(());
            }
            if select.from.len() != 1
                || !select.from[0].joins.is_empty()
                || !pseudo_dual(&select.from[0].relation)
            {
                return ControlFlow::Break(Error::unsupported("DUAL joins are not implemented"));
            }
            // Never erase a hint, table function, alias column list or other
            // unimplemented clause while reducing the source to one empty row.
            if matches!(&select.from[0].relation, TableFactor::Table { with_hints, .. } if !with_hints.is_empty())
            {
                return ControlFlow::Break(Error::unsupported(
                    "DUAL index hints are not implemented",
                ));
            }
            if let Err(error) = relation(&select.from[0]) {
                return ControlFlow::Break(error);
            }
            select.from.clear();
            self.0 = true;
            ControlFlow::Continue(())
        }
    }
    let mut visitor = Dual(false);
    match ast.visit(&mut visitor) {
        ControlFlow::Break(error) => Err(error),
        ControlFlow::Continue(()) => Ok(visitor.0),
    }
}

#[cfg(test)]
#[test]
fn legacy_dual_definitions_retain_their_original_relation() {
    // Older definitions may intentionally refer to a real unqualified table
    // named dual. Changing live syntax must not reinterpret persisted SQL.
    let Command::Select(query, _) = compile_stored("SELECT n FROM dual", false).unwrap() else {
        panic!("expected stored query");
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!();
    };
    assert_eq!(select.from.len(), 1);
    assert_eq!(relation(&select.from[0]).unwrap().to_string(), "dual");
}

#[cfg(test)]
#[test]
fn index_option_extraction_tracks_secondary_constraints() {
    let (_, options, _, _) = parse_details(
        "CREATE TABLE d.t(id INT PRIMARY KEY, value INT, note VARCHAR(10), UNIQUE KEY u(value) COMMENT 'unique', KEY n(note) USING BTREE COMMENT 'ordinary')",
        false,
    )
    .unwrap();
    assert_eq!(options.len(), 2);
    assert_eq!(options[0].comment, "unique");
    assert_eq!(options[0].algorithm, "");
    assert_eq!(options[1].comment, "ordinary");
    assert_eq!(options[1].algorithm, "BTREE");

    let (_, options, _, _) = parse_details(
        "CREATE INDEX i USING BTREE ON d.t(value) COMMENT 'created'",
        false,
    )
    .unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].comment, "created");
    assert_eq!(options[0].algorithm, "BTREE");
}

fn normalize_parenthesized_in_subquery(expr: &mut Expr) {
    let Expr::InList {
        expr: left,
        list,
        negated,
    } = expr
    else {
        return;
    };
    let [item] = list.as_slice() else {
        return;
    };
    let mut candidate = item;
    while let Expr::Nested(inner) = candidate {
        candidate = inner;
    }
    let Expr::Subquery(subquery) = candidate else {
        return;
    };
    let replacement = Expr::InSubquery {
        expr: left.clone(),
        subquery: subquery.clone(),
        negated: *negated,
    };
    *expr = replacement;
}

struct NormalizeParenthesizedIn;
impl VisitorMut for NormalizeParenthesizedIn {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        // sqlparser parses IN ((SELECT ...)) as a one-item list; MO's recursive
        // select_with_parens keeps it a subquery. Normalize at the parse boundary
        // so live binding and sanitized-shape round trips observe the same AST.
        normalize_parenthesized_in_subquery(expr);
        ControlFlow::Continue(())
    }
}

fn visit_select_blocks(
    body: &mut SetExpr,
    order: Option<&OrderBy>,
    visit: &mut impl FnMut(&mut Select, Option<&OrderBy>),
) {
    match body {
        SetExpr::Select(select) => visit(select, order),
        SetExpr::SetOperation { left, right, .. } => {
            visit_select_blocks(left, None, visit);
            visit_select_blocks(right, None, visit);
        }
        // A parenthesized branch has a Query visited in its own right.
        _ => {}
    }
}

fn visit_group_blocks(
    statement: &mut Statement,
    mut visit: impl FnMut(&mut Select, Option<&OrderBy>),
) {
    struct Blocks<F>(F);
    impl<F: FnMut(&mut Select, Option<&OrderBy>)> VisitorMut for Blocks<F> {
        type Break = ();

        fn post_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
            visit_select_blocks(
                &mut query.body,
                query.order_by.as_ref(),
                &mut |select, order| {
                    if matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if !keys.is_empty())
                    {
                        (self.0)(select, order);
                    }
                },
            );
            ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Blocks(&mut visit));
}

pub(crate) fn materialize_group_parameters(node: &mut impl VisitMut, bindings: &GroupBindings) {
    struct Values<'a>(&'a [Expr]);
    impl VisitorMut for Values<'_> {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            let name = match expr {
                Expr::Value(Value::Placeholder(name))
                | Expr::MatchAgainst {
                    match_value: Value::Placeholder(name),
                    ..
                } => name,
                _ => return ControlFlow::Continue(()),
            };
            let Some(value) = name
                .strip_prefix(BIND_PARAMETER_PREFIX)
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|i| self.0.get(i))
            else {
                return ControlFlow::Continue(());
            };
            if let Expr::MatchAgainst { match_value, .. } = expr {
                let Expr::Value(value) = value else {
                    unreachable!("MATCH parameter was checked during SQL binding");
                };
                *match_value = value.clone();
            } else {
                *expr = value.clone();
            }
            ControlFlow::Continue(())
        }
    }
    let _ = node.visit(&mut Values(&bindings.values));
}

const BIND_PARAMETER_PREFIX: &str = "__mors_parameter_";

enum BoundParameters<'a> {
    Values,
    RememberValues(&'a mut Vec<Expr>),
    Positions { base: usize },
}

fn group_parameter_output<'a>(
    statement: &mut Statement,
    bindings: Option<&'a mut GroupBindings>,
    shape: &Bind<'_>,
    prepare: bool,
) -> Result<BoundParameters<'a>> {
    let Some(bindings) = bindings.filter(|_| shape.count != 0) else {
        return Ok(BoundParameters::Values);
    };
    let start = bindings.blocks.len();
    visit_group_blocks(statement, |select, order| {
        if !has_group_parameter(&select.projection)
            && !has_group_parameter(&select.group_by)
            && !has_group_parameter(&select.having)
            && !order.is_some_and(has_group_parameter)
        {
            return;
        }
        let index = bindings.blocks.len();
        // Attached tokens are metadata and excluded from AST equality and SQL
        // formatting. Keep the original source span for CTE bookkeeping.
        select.select_token.0.token = Token::Placeholder(index.to_string());
        bindings.blocks.push(None);
    });
    if bindings.blocks.len() == start {
        return Ok(BoundParameters::Values);
    }

    let mut logical = statement.clone();
    let mut bind = Bind {
        parameter_output: BoundParameters::Positions {
            base: bindings.values.len(),
        },
        params: shape.params,
        count: 0,
        prepare,
        shape: false,
        cte_check: shape.cte_check,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut logical, &mut bind) {
        return Err(error);
    }
    visit_group_blocks(&mut logical, |select, order| {
        let Some(index) = GroupBindings::block_index(select) else {
            return;
        };
        bindings.blocks[index] = Some(GroupExpressions {
            projection: select.projection.clone(),
            group_by: select.group_by.clone(),
            having: select.having.clone(),
            order_by: order.cloned(),
        });
    });
    Ok(BoundParameters::RememberValues(&mut bindings.values))
}

fn has_group_parameter(node: &impl Visit) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if let Expr::Value(Value::Placeholder(name))
            | Expr::MatchAgainst {
                match_value: Value::Placeholder(name),
                ..
            } = expr
                && name == "?"
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    node.visit(&mut Find).is_break()
}

pub(crate) fn grouped_subquery(query: &Query, select: &Select) -> bool {
    matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if !keys.is_empty())
        && (crate::bind::has_subquery(&select.projection)
            || crate::bind::has_subquery(&select.group_by)
            || crate::bind::has_subquery(&select.having)
            || crate::bind::has_subquery(&query.order_by))
}

struct Bind<'a> {
    parameter_output: BoundParameters<'a>,
    params: &'a [Cell],
    count: usize,
    prepare: bool,
    shape: bool,
    cte_check: bool,
}
impl Bind<'_> {
    fn parameter_result(&mut self, value: Expr) -> Expr {
        match &mut self.parameter_output {
            BoundParameters::Values => value,
            BoundParameters::RememberValues(values) => {
                values.push(value.clone());
                value
            }
            BoundParameters::Positions { base } => Expr::Value(Value::Placeholder(format!(
                "{BIND_PARAMETER_PREFIX}{}",
                *base + self.count - 1
            ))),
        }
    }
}

impl VisitorMut for Bind<'_> {
    type Break = Error;

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
        if self.prepare {
            // Row counts do not affect prepared metadata. Defer only direct
            // placeholders; EXECUTE compiles the original SQL with real values.
            let mut defer = |expression: &mut Expr| {
                if matches!(expression, Expr::Value(Value::Placeholder(name)) if name == "?") {
                    let value = Expr::Value(Value::Number("0".into(), false));
                    self.count += 1;
                    *expression = self.parameter_result(value);
                }
            };
            if let Some(limit) = query.limit.as_mut() {
                defer(limit);
            }
            if let Some(offset) = query.offset.as_mut() {
                defer(&mut offset.value);
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
        // sqlparser stores MATCH's search parameter as a Value, so the normal
        // Expr::Value visitor never binds it. Reuse that binding for execution;
        // metadata inference needs a non-empty string for literal validation.
        let match_placeholder = match expr {
            Expr::MatchAgainst {
                match_value: Value::Placeholder(name),
                ..
            } => Some(name.clone()),
            _ => None,
        };
        if let Some(ref name) = match_placeholder {
            if name != "?" {
                return ControlFlow::Break(Error::unsupported(
                    "only positional ? parameters are supported",
                ));
            }
            if self.prepare || matches!(self.parameter_output, BoundParameters::Positions { .. }) {
                let Expr::MatchAgainst { match_value, .. } = expr else {
                    unreachable!()
                };
                self.count += 1;
                let Expr::Value(value) = self
                    .parameter_result(Expr::Value(Value::SingleQuotedString("fulltext".into())))
                else {
                    unreachable!();
                };
                *match_value = value;
            } else {
                let mut bound = Expr::Value(Value::Placeholder(name.clone()));
                if let ControlFlow::Break(error) = self.pre_visit_expr(&mut bound) {
                    return ControlFlow::Break(error);
                }
                let Expr::Value(value) = bound else {
                    return ControlFlow::Break(Error::unsupported(
                        "MATCH AGAINST requires a string literal",
                    ));
                };
                let Expr::MatchAgainst { match_value, .. } = expr else {
                    unreachable!()
                };
                *match_value = value;
            }
        }
        // MO binds CURRENT_ROLE() at prepare time. Until the prepared-plan
        // owner retains that value, reject it rather than return a live role.
        if self.prepare
            && !self.shape
            && !self.cte_check
            && matches!(expr, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("current_role"))
        {
            return ControlFlow::Break(Error::unsupported(
                "preparing current_role is not implemented",
            ));
        }
        // Validate syntax shape before binding. Literal content is never round-tripped as SQL.
        if self.shape
            && let Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) = expr
        {
            v.clear();
        }

        if let Expr::Value(Value::Placeholder(name)) = expr {
            if name != "?" {
                return ControlFlow::Break(Error::unsupported(
                    "only positional ? parameters are supported",
                ));
            }
            let value = if self.prepare
                || matches!(self.parameter_output, BoundParameters::Positions { .. })
            {
                Cell::Null
            } else {
                match self.params.get(self.count) {
                    Some(v) => v.clone(),
                    None => return ControlFlow::Break(bad("missing parameter")),
                }
            };
            self.count += 1;
            let value = match value {
                Cell::Null => Expr::Value(Value::Null),
                Cell::Int(v) => match parse(&format!("SELECT {v}")) {
                    Ok(Statement::Query(q)) => match *q.body {
                        SetExpr::Select(s) => match &s.projection[0] {
                            SelectItem::UnnamedExpr(e) => e.clone(),
                            _ => unreachable!(),
                        },
                        _ => unreachable!(),
                    },
                    _ => return ControlFlow::Break(bad("invalid integer parameter")),
                },
                Cell::UInt(v) => Expr::Value(Value::Number(v.to_string(), false)),
                Cell::Float(v) if v.is_finite() => {
                    // Keep the existing floating-literal comparison/coercion
                    // rules. A transparent grouping excludes the generated
                    // spelling from the direct VALUES string-literal path.
                    Expr::Nested(Box::new(Expr::Value(Value::Number(
                        format!("{v:e}"),
                        false,
                    ))))
                }
                Cell::Text(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::Binary(v) => Expr::Value(Value::HexStringLiteral(
                    v.iter().map(|b| format!("{b:02x}")).collect(),
                )),
                Cell::Decimal(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::Date(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::DateTime(v) => Expr::Value(Value::SingleQuotedString(v)),
                Cell::Time(v) => Expr::Value(Value::SingleQuotedString(crate::time::format(v, 6))),
                Cell::Timestamp(_) => {
                    return ControlFlow::Break(Error::unsupported(
                        "typed TIMESTAMP parameters are not implemented",
                    ));
                }
                Cell::Vector(v) if v.iter().all(|x| x.is_finite()) => {
                    vector_parameter(serde_json::to_string(&v).unwrap(), "vecf32", v.len())
                }
                Cell::Vector64(v) if v.iter().all(|x| x.is_finite()) => {
                    vector_parameter(serde_json::to_string(&v).unwrap(), "vecf64", v.len())
                }
                _ => return ControlFlow::Break(bad("non-finite parameter")),
            };
            *expr = self.parameter_result(value);
        }
        ControlFlow::Continue(())
    }
}

fn vector_parameter(value: String, name: &str, size: usize) -> Expr {
    Expr::Cast {
        kind: CastKind::Cast,
        expr: Box::new(Expr::Value(Value::SingleQuotedString(value))),
        data_type: DataType::Custom(ObjectName(vec![Ident::new(name)]), vec![size.to_string()]),
        format: None,
    }
}

fn snapshot_word(tokens: &[Token], index: usize, expected: &str) -> bool {
    matches!(tokens.get(index), Some(Token::Word(word))
        if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
}

fn snapshot_expect_word(tokens: &[Token], index: &mut usize, expected: &str) -> Result<()> {
    if !snapshot_word(tokens, *index, expected) {
        return Err(bad(format!("expected {expected} in snapshot statement")));
    }
    *index += 1;
    Ok(())
}

fn snapshot_expect_token(tokens: &[Token], index: &mut usize, expected: Token) -> Result<()> {
    if tokens.get(*index) != Some(&expected) {
        return Err(bad("invalid snapshot statement"));
    }
    *index += 1;
    Ok(())
}

fn snapshot_identifier(tokens: &[Token], index: &mut usize, strings: bool) -> Result<String> {
    let value = match tokens.get(*index) {
        Some(Token::Word(word)) => word.value.clone(),
        Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) if strings => {
            value.clone()
        }
        _ => return Err(bad("expected snapshot identifier")),
    };
    *index += 1;
    ident(&value)
}

fn snapshot_finish(tokens: &[Token], index: usize) -> Result<()> {
    if index == tokens.len() {
        Ok(())
    } else {
        Err(Error::unsupported(
            "snapshot statement contains unsupported clauses",
        ))
    }
}

fn parse_restore_snapshot_name(tokens: &[Token], index: &mut usize) -> Result<String> {
    snapshot_expect_token(tokens, index, Token::LBrace)?;
    snapshot_expect_word(tokens, index, "snapshot")?;
    snapshot_expect_token(tokens, index, Token::Eq)?;
    let snapshot = snapshot_identifier(tokens, index, true)?;
    snapshot_expect_token(tokens, index, Token::RBrace)?;
    Ok(snapshot)
}

fn parse_branch_relation(
    tokens: &[Token],
    index: &mut usize,
    allow_qualified: bool,
) -> Result<BranchRelation> {
    let first = snapshot_identifier(tokens, index, false)?;
    let (database, name) = if allow_qualified && tokens.get(*index) == Some(&Token::Period) {
        *index += 1;
        (Some(first), snapshot_identifier(tokens, index, false)?)
    } else {
        (None, first)
    };
    let snapshot = if tokens.get(*index) == Some(&Token::LBrace) {
        Some(parse_restore_snapshot_name(tokens, index)?)
    } else {
        None
    };
    Ok(BranchRelation {
        database,
        name,
        snapshot,
    })
}

// The session variable handlers expect a standard SHOW AST. Route the
// extended SHOW syntaxes to parse_snapshot_statement before those probes.
pub(crate) fn is_snapshot_show(sql: &str) -> bool {
    let Ok(tokens) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return false;
    };
    let prefix = tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_) | Token::EOF))
        .take(3)
        .collect::<Vec<_>>();
    snapshot_word(&prefix, 0, "show")
        && (snapshot_word(&prefix, 1, "pitr")
            || (snapshot_word(&prefix, 1, "create") && snapshot_word(&prefix, 2, "table")))
}

fn parse_snapshot_statement(sql: &str, legacy: bool) -> Result<Option<Command>> {
    let raw = tokenize(sql, legacy)?;
    let mut tokens = raw
        .iter()
        .filter_map(|token| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF))
                .then_some(token.token.clone())
        })
        .collect::<Vec<_>>();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    if snapshot_word(&tokens, 0, "show")
        && snapshot_word(&tokens, 1, "create")
        && snapshot_word(&tokens, 2, "table")
        && tokens.contains(&Token::LBrace)
    {
        let mut index = 3;
        let relation = parse_branch_relation(&tokens, &mut index, true)?;
        snapshot_finish(&tokens, index)?;
        let name = relation
            .database
            .into_iter()
            .chain([relation.name])
            .map(Ident::new)
            .collect();
        return Ok(Some(Command::ShowCreate(
            ObjectName(name),
            relation.snapshot,
        )));
    }
    if snapshot_word(&tokens, 0, "show") && snapshot_word(&tokens, 1, "pitr") {
        if tokens.len() == 2 {
            return Ok(Some(Command::ShowPitr(None)));
        }
        if !snapshot_word(&tokens, 2, "where") {
            return Err(bad("invalid SHOW PITR clause"));
        }
        let mut expression = raw
            .iter()
            .filter(|token| !matches!(token.token, Token::Whitespace(_) | Token::EOF))
            .skip(3)
            .cloned()
            .collect::<Vec<_>>();
        if expression
            .last()
            .is_some_and(|token| token.token == Token::SemiColon)
        {
            expression.pop();
        }
        let dialect = MySqlDialect {};
        let mut parser = Parser::new(&dialect).with_tokens_with_locations(expression);
        let filter = parser.parse_expr().map_err(|e| bad(e.to_string()))?;
        if parser.peek_token().token != Token::EOF {
            return Err(bad("invalid SHOW PITR predicate"));
        }
        return Ok(Some(Command::ShowPitr(Some(filter))));
    }
    if snapshot_word(&tokens, 0, "data") && snapshot_word(&tokens, 1, "branch") {
        let mut index = 2;
        if snapshot_word(&tokens, index, "diff") {
            index += 1;
            let source = parse_branch_relation(&tokens, &mut index, true)?;
            snapshot_expect_word(&tokens, &mut index, "against")?;
            let target = parse_branch_relation(&tokens, &mut index, true)?;
            let columns = if snapshot_word(&tokens, index, "columns") {
                index += 1;
                snapshot_expect_token(&tokens, &mut index, Token::LParen)?;
                let mut columns = Vec::new();
                loop {
                    columns.push(snapshot_identifier(&tokens, &mut index, false)?);
                    if tokens.get(index) != Some(&Token::Comma) {
                        break;
                    }
                    index += 1;
                }
                snapshot_expect_token(&tokens, &mut index, Token::RParen)?;
                Some(columns)
            } else {
                None
            };
            let output = if snapshot_word(&tokens, index, "output") {
                index += 1;
                if snapshot_word(&tokens, index, "count") {
                    index += 1;
                    BranchOutput::Count
                } else if snapshot_word(&tokens, index, "summary") {
                    index += 1;
                    BranchOutput::Summary
                } else if snapshot_word(&tokens, index, "limit") {
                    index += 1;
                    let Some(Token::Number(number, _)) = tokens.get(index) else {
                        return Err(bad("invalid data branch output limit"));
                    };
                    let limit = number
                        .parse::<usize>()
                        .map_err(|_| bad("invalid data branch output limit"))?;
                    index += 1;
                    BranchOutput::Limit(limit)
                } else {
                    return Err(Error::unsupported(
                        "data branch output option is not implemented",
                    ));
                }
            } else {
                BranchOutput::Rows
            };
            snapshot_finish(&tokens, index)?;
            return Ok(Some(Command::DiffDataBranch {
                source,
                target,
                columns,
                output,
            }));
        }
        if snapshot_word(&tokens, index, "merge") {
            index += 1;
            let source = snapshot_identifier(&tokens, &mut index, false)?;
            snapshot_expect_word(&tokens, &mut index, "into")?;
            let target = snapshot_identifier(&tokens, &mut index, false)?;
            let conflict = if snapshot_word(&tokens, index, "when") {
                index += 1;
                snapshot_expect_word(&tokens, &mut index, "conflict")?;
                let mode = if snapshot_word(&tokens, index, "skip") {
                    BranchConflict::Skip
                } else if snapshot_word(&tokens, index, "accept") {
                    BranchConflict::Accept
                } else if snapshot_word(&tokens, index, "fail") {
                    BranchConflict::Fail
                } else {
                    return Err(bad("invalid data branch conflict option"));
                };
                index += 1;
                mode
            } else {
                BranchConflict::Fail
            };
            snapshot_finish(&tokens, index)?;
            return Ok(Some(Command::MergeDataBranch {
                source,
                target,
                conflict,
            }));
        }
        snapshot_expect_word(&tokens, &mut index, "create")?;
        snapshot_expect_word(&tokens, &mut index, "table")?;
        let target = snapshot_identifier(&tokens, &mut index, false)?;
        snapshot_expect_word(&tokens, &mut index, "from")?;
        let source = parse_branch_relation(&tokens, &mut index, false)?;
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::CreateDataBranch { target, source }));
    }
    let recognized = snapshot_word(&tokens, 0, "create") && snapshot_word(&tokens, 1, "snapshot")
        || snapshot_word(&tokens, 0, "drop") && snapshot_word(&tokens, 1, "snapshot")
        || snapshot_word(&tokens, 0, "show") && snapshot_word(&tokens, 1, "snapshots")
        || snapshot_word(&tokens, 0, "restore")
            && (snapshot_word(&tokens, 1, "account")
                || snapshot_word(&tokens, 1, "database")
                || snapshot_word(&tokens, 1, "table")
                || snapshot_word(&tokens, 1, "cluster"));
    if !recognized {
        return Ok(None);
    }
    let mut index = 2;
    if snapshot_word(&tokens, 0, "show") {
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::ShowSnapshots));
    }
    if snapshot_word(&tokens, 0, "create") {
        let mut if_not_exists = false;
        if snapshot_word(&tokens, index, "if") {
            index += 1;
            snapshot_expect_word(&tokens, &mut index, "not")?;
            snapshot_expect_word(&tokens, &mut index, "exists")?;
            if_not_exists = true;
        }
        let name = snapshot_identifier(&tokens, &mut index, false)?;
        snapshot_expect_word(&tokens, &mut index, "for")?;
        let target = if snapshot_word(&tokens, index, "cluster") {
            index += 1;
            SnapshotTarget::Cluster
        } else if snapshot_word(&tokens, index, "database") {
            index += 1;
            SnapshotTarget::Database(snapshot_identifier(&tokens, &mut index, false)?)
        } else if snapshot_word(&tokens, index, "table") {
            index += 1;
            let database = snapshot_identifier(&tokens, &mut index, false)?;
            let table = snapshot_identifier(&tokens, &mut index, false)?;
            SnapshotTarget::Table { database, table }
        } else {
            snapshot_expect_word(&tokens, &mut index, "account")?;
            let account = if index == tokens.len() {
                String::new()
            } else {
                snapshot_identifier(&tokens, &mut index, false)?
            };
            SnapshotTarget::Account(account)
        };
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::CreateSnapshot {
            name,
            target,
            if_not_exists,
        }));
    }
    if snapshot_word(&tokens, 0, "drop") {
        let mut if_exists = false;
        if snapshot_word(&tokens, index, "if") {
            index += 1;
            snapshot_expect_word(&tokens, &mut index, "exists")?;
            if_exists = true;
        }
        let name = snapshot_identifier(&tokens, &mut index, false)?;
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::DropSnapshot { name, if_exists }));
    }

    if snapshot_word(&tokens, 1, "cluster") {
        let snapshot = parse_restore_snapshot_name(&tokens, &mut index)?;
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::RestoreCluster { snapshot }));
    }
    if snapshot_word(&tokens, 1, "account") {
        let account = snapshot_identifier(&tokens, &mut index, false)?;
        let snapshot = parse_restore_snapshot_name(&tokens, &mut index)?;
        let to_account = if snapshot_word(&tokens, index, "to") {
            index += 1;
            snapshot_expect_word(&tokens, &mut index, "account")?;
            Some(snapshot_identifier(&tokens, &mut index, false)?)
        } else {
            None
        };
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::RestoreAccount {
            account,
            to_account,
            snapshot,
        }));
    }
    let table_scope = snapshot_word(&tokens, 1, "table");
    let mut parts = vec![snapshot_identifier(&tokens, &mut index, false)?];
    while tokens.get(index) == Some(&Token::Period) {
        index += 1;
        parts.push(snapshot_identifier(&tokens, &mut index, false)?);
    }
    let (account, database, table) = match (table_scope, parts.as_slice()) {
        (false, [database]) => (String::new(), database.clone(), String::new()),
        (false, [account, database]) => (account.clone(), database.clone(), String::new()),
        (true, [database, table]) => (String::new(), database.clone(), table.clone()),
        (true, [account, database, table]) => (account.clone(), database.clone(), table.clone()),
        _ => return Err(bad("invalid restore snapshot target")),
    };
    let snapshot = parse_restore_snapshot_name(&tokens, &mut index)?;
    snapshot_finish(&tokens, index)?;
    Ok(Some(if table_scope {
        Command::RestoreTable {
            account,
            database,
            table,
            snapshot,
        }
    } else {
        Command::RestoreDatabase {
            account,
            database,
            snapshot,
        }
    }))
}

pub(crate) fn compile(sql: &str, params: &[Cell], prepare: bool) -> Result<Command> {
    compile_with_legacy_strings(sql, params, prepare, false, None, None, None)
}

#[cfg(test)]
pub(crate) fn compile_with_ctes(
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<(Command, Option<ReadSelectCtes>)> {
    let (command, ctes, _) = compile_for_session(sql, params, prepare, true, None)?;
    Ok((command, ctes))
}

pub(crate) fn compile_for_session(
    sql: &str,
    params: &[Cell],
    prepare: bool,
    capture_ctes: bool,
    rewrites: Option<(&str, &BTreeMap<String, Query>)>,
) -> Result<(Command, Option<ReadSelectCtes>, GroupBindings)> {
    let mut ctes = None;
    let mut sources = GroupBindings::default();
    let command = compile_with_legacy_strings(
        sql,
        params,
        prepare,
        false,
        rewrites,
        capture_ctes.then_some(&mut ctes),
        Some(&mut sources),
    )?;
    Ok((command, ctes, sources))
}

pub(crate) fn apply_rewrites(
    statement: &mut Statement,
    database: &str,
    rules: &BTreeMap<String, Query>,
) -> Result<()> {
    if rules.is_empty() || !matches!(statement, Statement::Query(_)) {
        return Ok(());
    }
    rewrite_relations(statement, database, rules)
}

fn rewrite_relations(
    ast: &mut impl VisitMut,
    database: &str,
    rules: &BTreeMap<String, Query>,
) -> Result<()> {
    struct Apply<'a> {
        database: &'a str,
        rules: &'a BTreeMap<String, Query>,
    }
    impl VisitorMut for Apply<'_> {
        type Break = Error;
        fn post_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
            let TableFactor::Table {
                name,
                alias,
                args: None,
                with_hints,
                version: None,
                with_ordinality: false,
                partitions,
                json_path: None,
            } = factor
            else {
                return ControlFlow::Continue(());
            };
            if !with_hints.is_empty() {
                return ControlFlow::Break(Error::unsupported(
                    "index hints with relation rewrites are not implemented",
                ));
            }
            if !partitions.is_empty() {
                return ControlFlow::Continue(());
            }
            let qualified = match crate::schema::table_name(name, self.database) {
                Ok(name) => name,
                Err(error) => return ControlFlow::Break(error),
            };
            let Some(rule) = self.rules.get(&qualified) else {
                return ControlFlow::Continue(());
            };
            if crate::expr::contains_sleep(rule) || crate::aggregate::requires_group_plan(rule) {
                return ControlFlow::Break(Error::unsupported("function is not implemented"));
            }
            let alias = alias.clone().or_else(|| {
                name.0.last().cloned().map(|name| TableAlias {
                    name,
                    columns: Vec::new(),
                })
            });
            *factor = TableFactor::Derived {
                lateral: false,
                subquery: Box::new(rule.clone()),
                alias,
            };
            ControlFlow::Continue(())
        }
    }
    match ast.visit(&mut Apply { database, rules }) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

pub(crate) fn prepare_session_expression(
    expression: &mut Expr,
    database: &str,
    rules: Option<&BTreeMap<String, Query>>,
) -> Result<()> {
    reject_native_table_versions(expression)?;
    validate_nested_select_locks(expression, None)?;
    if let Some(rules) = rules.filter(|rules| !rules.is_empty()) {
        rewrite_relations(expression, database, rules)?;
    }
    normalize_dual_sources(expression)?;
    let mut bind = Bind {
        parameter_output: BoundParameters::Values,
        params: &[],
        count: 0,
        prepare: false,
        shape: false,
        cte_check: false,
    };
    match VisitMut::visit(expression, &mut bind) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

pub(crate) fn subquery_body(mut query: &Query) -> &Query {
    // Parentheses can introduce a Query around the actual SELECT/UNION.
    // Remove only clause-free wrappers; clauses on either level must keep
    // their original evaluation order and validation.
    while query.with.is_none()
        && query.order_by.is_none()
        && query.limit.is_none()
        && query.limit_by.is_empty()
        && query.offset.is_none()
        && query.fetch.is_none()
        && query.locks.is_empty()
        && query.for_clause.is_none()
        && query.settings.is_none()
        && query.format_clause.is_none()
    {
        let SetExpr::Query(inner) = query.body.as_ref() else {
            break;
        };
        query = inner;
    }
    query
}

pub(crate) fn validate_subquery(query: &Query) -> Result<()> {
    // As in compile(), validate a sanitized shape: string contents must never
    // be reconstructed as SQL, and unsupported inner clauses must not vanish.
    let mut shape = Statement::Query(Box::new(query.clone()));
    let mut bind = Bind {
        parameter_output: BoundParameters::Values,
        params: &[],
        count: 0,
        prepare: true,
        shape: true,
        cte_check: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut shape, &mut bind) {
        return Err(error);
    }
    match classify(shape, bind.count, true)? {
        Command::Select(_, _) => Ok(()),
        _ => Err(Error::unsupported("subquery is not implemented")),
    }
}

pub(crate) fn compile_stored(sql: &str, prepare: bool) -> Result<Command> {
    compile_with_legacy_strings(sql, &[], prepare, true, None, None, None)
}

fn compile_with_legacy_strings(
    sql: &str,
    params: &[Cell],
    prepare: bool,
    legacy: bool,
    rewrites: Option<(&str, &BTreeMap<String, Query>)>,
    captured: Option<&mut Option<ReadSelectCtes>>,
    group_bindings: Option<&mut GroupBindings>,
) -> Result<Command> {
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    if let Some(command) = parse_snapshot_statement(sql, legacy)? {
        if !params.is_empty() {
            return Err(bad("parameter count mismatch"));
        }
        return Ok(command);
    }
    if crate::load::has_statement_prefix(sql) {
        let tokens = tokenize(sql, legacy).map_err(|_| bad("invalid LOAD DATA statement"))?;
        if !params.is_empty() {
            return Err(bad("parameter count mismatch"));
        }
        return crate::load::parse(tokens).map(Command::Load);
    }
    let (mut statement, extracted_index_options, wide_auto_increment_start, snapshot_syntax) =
        match parse_details(sql, legacy) {
            Ok(parsed) => parsed,
            Err(error) => {
                if let Some(command) = drop_index(sql)? {
                    if !params.is_empty() {
                        return Err(bad("parameter count mismatch"));
                    }
                    return Ok(command);
                }
                return Err(error);
            }
        };
    if !snapshot_syntax {
        reject_native_table_versions(&statement)?;
    }
    validate_select_locks(&statement)?;
    let original = if captured.is_some() && !prepare && !legacy && !snapshot_syntax {
        match &statement {
            Statement::Query(query) if query.with.is_some() => Some(statement.clone()),
            _ => None,
        }
    } else {
        None
    };
    let mut retained = None;
    let mut marked_checks = None;
    if !legacy {
        marked_checks = validate_cte_parameter_order(&statement, original.is_some())?;
        if original.is_some()
            && let Statement::Query(query) = &statement
        {
            retained = capture_read_ctes(query)?;
        }
        if let Some(ctes) = &mut retained {
            statement = Statement::Query(Box::new(
                ctes.expanded
                    .take()
                    .expect("capture retains the lowered query"),
            ));
        } else {
            lower_nonrecursive_with_capture(&mut statement, None, true, None)?;
        }
    }
    if !matches!(statement, Statement::Query(_)) {
        struct IndexHints;
        impl Visitor for IndexHints {
            type Break = Error;
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Error> {
                if matches!(factor, TableFactor::Table { with_hints, .. } if !with_hints.is_empty())
                {
                    ControlFlow::Break(Error::unsupported("index hints require a SELECT statement"))
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        if let ControlFlow::Break(error) = statement.visit(&mut IndexHints) {
            return Err(error);
        }
    }
    if let Some((database, rules)) = rewrites {
        apply_rewrites(&mut statement, database, rules)?;
    }
    if crate::variables::in_statement(&statement)
        && !matches!(
            statement,
            Statement::Query(_)
                | Statement::Insert(_)
                | Statement::Update { .. }
                | Statement::Delete(_)
        )
    {
        return Err(Error::unsupported(
            "user variable expressions outside live queries and DML are not implemented",
        ));
    }
    if matches!(&statement, Statement::ShowVariable { variable }
        if variable.first().is_some_and(|name| ["INDEX", "INDEXES", "KEYS"]
            .iter().any(|index| crate::schema::name_eq(&name.value, index))))
        && let Some(name) = show_index(sql)?
    {
        if !params.is_empty() {
            return Err(bad("parameter count mismatch"));
        }
        return Ok(Command::ShowIndex(name));
    }
    if matches!(
        statement,
        Statement::ShowDatabases { .. } | Statement::ShowTables { .. }
    ) {
        // sqlparser can consume modifiers that do not survive in its SHOW AST.
        // Accept only the two explicit prefixes before interpreting the options.
        let tokens = tokenize(sql, legacy)?;
        if tokens.iter().any(|token| {
            matches!(&token.token,
            Token::Whitespace(Whitespace::MultiLineComment(comment)) if comment.starts_with('!'))
        }) {
            return Err(Error::unsupported(
                "executable comments are not implemented",
            ));
        }
        let dialect = MySqlDialect {};
        let mut parser = Parser::new(&dialect).with_tokens_with_locations(tokens);
        let keyword = if matches!(statement, Statement::ShowDatabases { .. }) {
            Keyword::DATABASES
        } else {
            Keyword::TABLES
        };
        if !parser.parse_keyword(Keyword::SHOW) || !parser.parse_keyword(keyword) {
            return Err(Error::unsupported("SHOW modifier is not implemented"));
        }
    }
    // CTAS parameters belong to its SELECT. Keep the existing rejection for
    // column definitions and table options without rejecting that source query.
    if let Statement::CreateTable(create) = &statement {
        let mut definitions = create.clone();
        definitions.query = None;
        struct DefinitionParameters;
        impl Visitor for DefinitionParameters {
            type Break = ();

            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                if matches!(expr, Expr::Value(Value::Placeholder(_))) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        if definitions.visit(&mut DefinitionParameters).is_break() {
            return Err(Error::unsupported(
                "parameters in CREATE TABLE are not implemented",
            ));
        }
    }
    // Binding replaces parameters with values. A bare grouping/sort parameter
    // must not become a positional column reference after that replacement.
    struct AggregateParameters(bool);
    impl Visitor for AggregateParameters {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if let SetExpr::Select(select) = query.body.as_ref()
                && crate::aggregate::needed(query)
                && (matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.iter().any(|e| matches!(e, Expr::Value(Value::Placeholder(_)))))
                    || query.order_by.as_ref().is_some_and(|order| {
                        order
                            .exprs
                            .iter()
                            .any(|e| matches!(e.expr, Expr::Value(Value::Placeholder(_))))
                    }))
            {
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }
    let mut aggregate_parameters = AggregateParameters(false);
    let _ = statement.visit(&mut aggregate_parameters);
    if aggregate_parameters.0 {
        return Err(Error::unsupported(
            "bare GROUP BY/ORDER BY parameters in aggregate queries are not implemented",
        ));
    }
    struct DistinctOrderParameters(bool);
    impl Visitor for DistinctOrderParameters {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if matches!(query.body.as_ref(), SetExpr::Select(select) if select.distinct.is_some())
                && query.order_by.as_ref().is_some_and(|order| {
                    order
                        .exprs
                        .iter()
                        .any(|item| matches!(item.expr, Expr::Value(Value::Placeholder(_))))
                })
            {
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }
    let mut distinct_parameters = DistinctOrderParameters(false);
    let _ = statement.visit(&mut distinct_parameters);
    if distinct_parameters.0 {
        return Err(Error::unsupported(
            "bare ORDER BY parameters in DISTINCT queries are not implemented",
        ));
    }
    if let Statement::Delete(delete) = &mut statement {
        for order in &mut delete.order_by {
            if matches!(order.expr, Expr::Value(Value::Placeholder(_))) {
                // A bound integer parameter is a constant, not a column ordinal.
                order.expr = Expr::Nested(Box::new(order.expr.clone()));
            }
        }
    }
    let mut shape = statement.clone();
    let mut shape_bind = Bind {
        parameter_output: BoundParameters::Values,
        params: &[],
        count: 0,
        prepare: true,
        shape: true,
        cte_check: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut shape, &mut shape_bind) {
        return Err(error);
    }
    if snapshot_syntax {
        classify_snapshot_select(shape, shape_bind.count, true)?;
    } else {
        classify_with_index_options(
            shape,
            shape_bind.count,
            true,
            &extracted_index_options,
            wide_auto_increment_start,
        )?;
    }
    if !legacy {
        normalize_dual(&mut statement)?;
    }
    if prepare {
        crate::labels::preserve_parameter_headings(&mut statement);
    }
    let parameter_output =
        group_parameter_output(&mut statement, group_bindings, &shape_bind, prepare)?;
    let mut bind = Bind {
        parameter_output,
        params,
        count: 0,
        prepare,
        shape: false,
        cte_check: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut statement, &mut bind) {
        return Err(error);
    }
    if !prepare {
        struct NullMathScale;
        impl Visitor for NullMathScale {
            type Break = Error;

            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
                let Expr::Function(function) = expr else {
                    return ControlFlow::Continue(());
                };
                let name = function.name.to_string().to_ascii_lowercase();
                if !matches!(
                    name.as_str(),
                    "round" | "ceil" | "ceiling" | "floor" | "truncate"
                ) {
                    return ControlFlow::Continue(());
                }
                let Ok(values) = crate::bind::args(function) else {
                    return ControlFlow::Continue(());
                };
                if values.len() == 2
                    && let Err(error) = crate::scalar_math::validate_null_scale(&name, values[1])
                {
                    return ControlFlow::Break(error);
                }
                ControlFlow::Continue(())
            }
        }
        // Preparation replaces placeholders with NULL for inference. Check
        // actual statements after binding so empty relations cannot skip it.
        if let ControlFlow::Break(error) = statement.visit(&mut NullMathScale) {
            return Err(error);
        }
    }
    let count = bind.count;
    if !prepare && count != params.len() {
        return Err(bad("parameter count mismatch"));
    }
    if snapshot_syntax {
        return classify_snapshot_select(statement, count, false);
    }
    let mut command = classify_with_index_options(
        statement,
        count,
        false,
        &extracted_index_options,
        wide_auto_increment_start,
    )?;
    if let Command::CreateView(_, _, source) = &mut command {
        let sql = sql.trim();
        *source = format!("{};", sql.strip_suffix(';').unwrap_or(sql).trim_end());
    }
    if matches!(command, Command::Select(..))
        && let (Some(output), Some(original), Some(ctes)) = (captured, original, retained)
    {
        // Ordinary compilation remains authoritative for errors and counts.
        *output = bind_captured_ctes(ctes, original, params, marked_checks);
    }
    Ok(command)
}

// Reserved identifier words adapted from MatrixOne's Apache-2.0-licensed
// mysql/keywords.go and mysql_sql.y (f964de9bf3494da9afed7e001f0b44ba23b6f8eb).
// These are lexer words whose tokens are neither ID nor in the grammar's
// non_reserved_keyword / not_keyword productions. Other SQL parsing still has
// its existing identifier policy.
const MO_RESERVED_IDENTIFIERS: &str = "
_binary add all alter analyze and apply as asc auto_update between binary both by call case ccpr
cdc centroidx change char character check collate column config constraint convert coverage
create cross cume_dist current_date current_role current_time current_timestamp current_user
database databases datalink day_hour day_microsecond day_minute day_second declare dedup default
delayed delete dense_rank desc describe distinct div drop else elseif enclosed end escape
escaped except exists explain false for force force_sync foreign from full fulltext function
group groups having high_priority hour_microsecond hour_minute hour_second if ignore ilike in
index infile inner inout insert int1 int2 int3 int4 int8 intersect interval into is iterate join
key kill leading leave left like limit lines load localtime localtimestamp lock loop
low_priority match maxvalue minus minute_microsecond minute_second mod natural not ntile null of
on optionally or order out outer outfile over partition percent_rank phyplan primary quick rank
recursive references regexp reindex remove rename repeat replace require retention right rlike
row row_number rows schema schemas second_microsecond select separator set show sql_big_result
sql_buffer_result sql_calc_found_rows sql_no_cache sql_small_result ssl starting straight_join
strict subscription sync sync_interval table temporary terminated then to trailing true union
unique until update upgrade usage use using utc_date utc_time utc_timestamp values when where
while with xor year_month
";

// sqlparser treats SHOW INDEX as ShowVariable and silently discards punctuation.
// Parse this small grammar strictly so filters and extra statements are never ignored.
fn show_index(sql: &str) -> Result<Option<ObjectName>> {
    let dialect = MySqlDialect {};
    let mut parser = Parser::new(&dialect)
        .try_with_sql(sql)
        .map_err(|error| bad(error.to_string()))?;
    if !parser.parse_keyword(Keyword::SHOW) {
        return Ok(None);
    }
    let index = matches!(parser.next_token().token, Token::Word(word)
        if word.quote_style.is_none()
            && ["INDEX", "INDEXES", "KEYS"].iter().any(|name| word.value.eq_ignore_ascii_case(name)));
    if !index {
        return Ok(None);
    }
    // MySQL executable comments are not ordinary whitespace. Until their
    // semantics are implemented, do not silently ignore them here.
    if Tokenizer::new(&dialect, sql)
        .tokenize()
        .map_err(|error| bad(error.to_string()))?
        .iter()
        .any(|token| matches!(token, Token::Whitespace(Whitespace::MultiLineComment(comment)) if comment.starts_with('!')))
    {
        return Err(Error::unsupported("executable comments are not implemented"));
    }
    if !(parser.parse_keyword(Keyword::FROM) || parser.parse_keyword(Keyword::IN)) {
        return Err(bad("expected FROM or IN after SHOW INDEX"));
    }
    let first = index_identifier(&mut parser, "SHOW INDEX")?;
    let mut parts = if parser.consume_token(&Token::Period) {
        vec![first, index_identifier(&mut parser, "SHOW INDEX")?]
    } else {
        vec![first]
    };
    if parser.parse_keyword(Keyword::FROM) || parser.parse_keyword(Keyword::IN) {
        let database = index_identifier(&mut parser, "SHOW INDEX")?;
        let table = parts.pop().expect("table identifier exists");
        parts = vec![database, table];
    }
    let _ = parser.consume_token(&Token::SemiColon);
    if parser.peek_token().token != Token::EOF {
        return Err(Error::unsupported(
            "SHOW INDEX filter or clause is not implemented",
        ));
    }
    Ok(Some(ObjectName(parts)))
}

fn index_identifier_ahead(parser: &mut Parser<'_>) -> bool {
    matches!(parser.peek_token().token, Token::Word(word)
        if word.quote_style == Some('`')
            || (word.quote_style.is_none() && !MO_RESERVED_IDENTIFIERS.split_ascii_whitespace()
                .any(|reserved| word.value.eq_ignore_ascii_case(reserved))))
}

fn parser_index_identifier(
    parser: &mut Parser<'_>,
    command: &str,
) -> std::result::Result<Ident, ParserError> {
    if !index_identifier_ahead(parser) {
        return Err(ParserError::ParserError(format!(
            "{command} requires an identifier or quoted reserved word"
        )));
    }
    parser.parse_identifier(false)
}

fn index_identifier(parser: &mut Parser<'_>, command: &str) -> Result<Ident> {
    if !index_identifier_ahead(parser) {
        return Err(Error::unsupported(format!(
            "{command} requires an identifier or quoted reserved word"
        )));
    }
    parser
        .parse_identifier(false)
        .map_err(|error| bad(error.to_string()))
}

fn show_options(
    options: &ShowStatementOptions,
    databases: bool,
) -> Result<(Option<String>, Option<ShowStatementFilter>)> {
    if options.starts_with.is_some() || options.limit.is_some() || options.limit_from.is_some() {
        return Err(Error::unsupported("SHOW modifier is not implemented"));
    }
    let database = match &options.show_in {
        None => None,
        Some(scope) if !databases && scope.parent_type.is_none() => {
            let Some(ObjectName(parts)) = &scope.parent_name else {
                return Err(bad("SHOW TABLES requires a database"));
            };
            let [name] = parts.as_slice() else {
                return Err(Error::unsupported(
                    "SHOW TABLES database is not implemented",
                ));
            };
            Some(ident(&name.value)?)
        }
        _ => return Err(Error::unsupported("SHOW scope is not implemented")),
    };
    let filter = match &options.filter_position {
        None => None,
        Some(ShowStatementFilterPosition::Suffix(
            filter @ (ShowStatementFilter::Like(_) | ShowStatementFilter::Where(_)),
        )) => Some(filter.clone()),
        _ => return Err(Error::unsupported("SHOW filter is not implemented")),
    };
    Ok((database, filter))
}

// sqlparser's MySQL DROP INDEX grammar does not accept the required ON table.
fn drop_index(sql: &str) -> Result<Option<Command>> {
    let dialect = MySqlDialect {};
    let mut parser = Parser::new(&dialect)
        .try_with_sql(sql)
        .map_err(|error| bad(error.to_string()))?;
    if !parser.parse_keyword(Keyword::DROP) || !parser.parse_keyword(Keyword::INDEX) {
        return Ok(None);
    }
    if Tokenizer::new(&dialect, sql)
        .tokenize()
        .map_err(|error| bad(error.to_string()))?
        .iter()
        .any(|token| matches!(token, Token::Whitespace(Whitespace::MultiLineComment(comment)) if comment.starts_with('!')))
    {
        return Err(Error::unsupported("executable comments are not implemented"));
    }
    let if_exists = parser.parse_keyword(Keyword::IF);
    if if_exists && !parser.parse_keyword(Keyword::EXISTS) {
        return Err(bad("expected EXISTS after IF"));
    }
    let name = ident(&index_identifier(&mut parser, "DROP INDEX")?.value)?;
    if !parser.parse_keyword(Keyword::ON) {
        return Err(bad("expected ON after index name"));
    }
    let first = index_identifier(&mut parser, "DROP INDEX")?;
    let parts = if parser.consume_token(&Token::Period) {
        vec![first, index_identifier(&mut parser, "DROP INDEX")?]
    } else {
        vec![first]
    };
    let _ = parser.consume_token(&Token::SemiColon);
    if parser.peek_token().token != Token::EOF {
        return Err(Error::unsupported("DROP INDEX clause is not implemented"));
    }
    Ok(Some(Command::DropIndex(ObjectName(parts), name, if_exists)))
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

pub(crate) fn select_for_update(query: &Query) -> Result<bool> {
    match query.locks.as_slice() {
        [] => Ok(false),
        [
            LockClause {
                lock_type: LockType::Update,
                of: None,
                nonblock: None,
            },
        ] => Ok(true),
        _ => Err(Error::unsupported(
            "only SELECT ... FOR UPDATE is implemented",
        )),
    }
}

fn validate_select_locks(statement: &Statement) -> Result<()> {
    let root = match statement {
        Statement::Query(query) => Some(query.as_ref()),
        _ => None,
    };
    validate_nested_select_locks(statement, root)
}

fn validate_nested_select_locks(ast: &impl Visit, root: Option<&Query>) -> Result<()> {
    struct NestedLocks<'a> {
        root: Option<&'a Query>,
    }
    impl Visitor for NestedLocks<'_> {
        type Break = Error;

        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Error> {
            if !query.locks.is_empty() && self.root.is_none_or(|root| !std::ptr::eq(root, query)) {
                return ControlFlow::Break(Error::unsupported(
                    "nested SELECT locking clauses are not implemented",
                ));
            }
            ControlFlow::Continue(())
        }
    }
    match ast.visit(&mut NestedLocks { root }) {
        ControlFlow::Break(error) => Err(error),
        ControlFlow::Continue(()) => Ok(()),
    }
}

pub(crate) fn validate_except_quantifier(
    op: SetOperator,
    quantifier: &SetQuantifier,
) -> Result<()> {
    if op == SetOperator::Except && *quantifier == SetQuantifier::All {
        return Err(Error::unsupported("EXCEPT/MINUS ALL clause"));
    }
    Ok(())
}

fn validate_set_operation(
    query: &Query,
    count: usize,
    check_shape: bool,
    depth: usize,
) -> Result<()> {
    if depth >= 8 {
        return Err(Error::resource("more than 8 nested set operations"));
    }
    if query.with.is_some()
        || !query.limit_by.is_empty()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
    {
        return Err(Error::unsupported("UNION query clause is not implemented"));
    }
    let SetExpr::SetOperation {
        left,
        right,
        op,
        set_quantifier:
            quantifier @ (SetQuantifier::None | SetQuantifier::Distinct | SetQuantifier::All),
    } = query.body.as_ref()
    else {
        return Err(Error::unsupported(
            "set operation quantifier is not implemented",
        ));
    };
    validate_except_quantifier(*op, quantifier)?;
    for operand in [left, right] {
        let branch = bare_query(operand.as_ref().clone());
        match branch.body.as_ref() {
            SetExpr::Select(_) => {
                if !matches!(
                    classify(Statement::Query(Box::new(branch)), count, check_shape)?,
                    Command::Select(..)
                ) {
                    return Err(Error::unsupported("UNION branch is not implemented"));
                }
            }
            SetExpr::SetOperation { .. } => {
                validate_set_operation(&branch, count, check_shape, depth + 1)?;
            }
            _ => {
                return Err(Error::unsupported(
                    "non-SELECT UNION branches are not implemented",
                ));
            }
        }
    }
    Ok(())
}

fn classify(statement: Statement, count: usize, check_shape: bool) -> Result<Command> {
    if let Statement::Query(query) = &statement {
        if has_snapshot_sources(query) {
            return classify_snapshot_select(statement, count, check_shape);
        }
        return classify_query(query, count, check_shape);
    }
    classify_with_index_options(statement, count, check_shape, &[], None)
}

// Validate the normal SELECT shape with the internal versions cleared.
// The executable query keeps the versions for the relation binder.
fn classify_snapshot_select(
    statement: Statement,
    count: usize,
    check_shape: bool,
) -> Result<Command> {
    struct ClearVersions;
    impl VisitorMut for ClearVersions {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { version, .. } = factor {
                *version = None;
            }
            ControlFlow::Continue(())
        }
    }
    let Statement::Query(query) = statement else {
        return Err(Error::unsupported("snapshot sources require a SELECT"));
    };
    let mut shape = Statement::Query(query.clone());
    let _ = VisitMut::visit(&mut shape, &mut ClearVersions);
    classify_with_index_options(shape, count, check_shape, &[], None)?;
    Ok(Command::Select(*query, count))
}

// A derived source recursively classifies its SELECT. Keep the unrelated
// statement variants and their large temporaries off each nested stack frame.
fn classify_query(query: &Query, count: usize, check_shape: bool) -> Result<Command> {
    let for_update = select_for_update(query)?;
    if matches!(query.body.as_ref(), SetExpr::SetOperation { .. }) {
        validate_set_operation(query, count, check_shape, 0)?;
        if check_shape {
            supported(
                &Statement::Query(Box::new(query.clone())),
                query.to_string(),
            )?;
        }
        return Ok(Command::Select(query.clone(), count));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(Error::unsupported("only SELECT is implemented"));
    };
    let modifier = match &select.distinct {
        None => "",
        Some(Distinct::Distinct) => "DISTINCT ",
        _ => return Err(Error::unsupported("DISTINCT ON is not implemented")),
    };
    let mut canonical = format!("SELECT {modifier}{}", join(&select.projection));
    if !select.from.is_empty() {
        if is_multi(query) {
            validate_from(&select.from, check_shape)?;
        } else if let TableFactor::Derived {
            lateral,
            subquery,
            alias,
        } = &select.from[0].relation
        {
            if *lateral {
                return Err(Error::unsupported(
                    "lateral derived tables are not implemented",
                ));
            }
            if alias
                .as_ref()
                .into_iter()
                .flat_map(|alias| &alias.columns)
                .any(|column| column.data_type.is_some())
            {
                return Err(Error::unsupported(
                    "typed derived column aliases are not implemented",
                ));
            }
            match classify(Statement::Query(subquery.clone()), 0, check_shape)? {
                Command::Select(_, _) => (),
                _ => return Err(Error::unsupported("derived query is not implemented")),
            }
        } else if crate::series::source(&select.from[0])?.is_none() {
            relation(&select.from[0])?;
        }
        canonical += &format!(" FROM {}", join(&select.from));
    }
    canonical += &where_clause(&select.selection);
    match &select.group_by {
        GroupByExpr::Expressions(expressions, modifiers) if modifiers.is_empty() => {
            if !expressions.is_empty() {
                canonical += &format!(" GROUP BY {}", join(expressions));
            }
        }
        _ => return Err(Error::unsupported("GROUP BY modifier is not implemented")),
    }
    if let Some(having) = &select.having {
        canonical += &format!(" HAVING {having}");
    }
    if let Some(order) = &query.order_by {
        canonical += &format!(" ORDER BY {}", join(&order.exprs));
    }
    if let Some(limit) = &query.limit {
        canonical += &format!(" LIMIT {limit}");
    }
    if let Some(offset) = &query.offset {
        canonical += &format!(" OFFSET {}{}", offset.value, offset.rows);
    }
    if for_update {
        canonical += " FOR UPDATE";
    }
    if check_shape {
        let mut shape = query.clone();
        if rank_mode(&shape).is_some() {
            shape.limit_by.clear();
        }
        supported(&Statement::Query(Box::new(shape)), canonical)?;
    }
    Ok(Command::Select(query.clone(), count))
}

fn classify_with_index_options(
    statement: Statement,
    count: usize,
    check_shape: bool,
    extracted_index_options: &[IndexOptions],
    wide_auto_increment_start: Option<u64>,
) -> Result<Command> {
    let extracted_index = || {
        extracted_index_options
            .first()
            .ok_or_else(|| bad("index option binding is missing"))
    };
    let supported = |statement: &Statement, canonical: String| {
        if check_shape {
            supported(statement, canonical)
        } else {
            Ok(())
        }
    };
    match &statement {
        Statement::SetVariable {
            local: false,
            hivevar: false,
            variables: OneOrManyWithParens::One(name),
            value,
        } if value.len() == 1 && count == 0 => {
            let names = &name.0;
            let unquoted = names.iter().all(|part| part.quote_style.is_none());
            let is_session_autocommit = match names.as_slice() {
                [name] => matches!(
                    name.value.to_ascii_lowercase().as_str(),
                    "autocommit" | "@@autocommit"
                ),
                [scope, name] => {
                    scope.value.eq_ignore_ascii_case("@@session")
                        && name.value.eq_ignore_ascii_case("autocommit")
                }
                _ => false,
            };
            if !unquoted || !is_session_autocommit {
                return Err(Error::unsupported(
                    "system variable assignment is not implemented",
                ));
            }
            // Shape checking intentionally clears string contents before reconstructing SQL.
            // Validate the value only on the original bound statement.
            Ok(Command::SetAutocommit(if check_shape {
                true
            } else {
                autocommit_value(&value[0])?
            }))
        }
        Statement::StartTransaction {
            modes,
            modifier: None,
            ..
        } => match modes.as_slice() {
            [] => Ok(Command::Begin(TransactionAccessMode::ReadWrite)),
            [TransactionMode::AccessMode(mode)] => Ok(Command::Begin(*mode)),
            _ => Err(Error::unsupported(
                "only one transaction access mode is implemented",
            )),
        },
        Statement::Commit { chain: false } => Ok(Command::Commit),
        Statement::Rollback {
            chain: false,
            savepoint: None,
        } => Ok(Command::Rollback),
        Statement::Rollback {
            chain: false,
            savepoint: Some(name),
        } => Ok(Command::RollbackTo(ident(&name.value)?)),
        Statement::Savepoint { name } => Ok(Command::Savepoint(ident(&name.value)?)),
        Statement::ReleaseSavepoint { name } => Ok(Command::ReleaseSavepoint(ident(&name.value)?)),
        Statement::Use(_) => {
            let name = statement.to_string();
            Ok(Command::Use(ident(
                name.strip_prefix("USE ")
                    .ok_or_else(|| bad("invalid USE"))?
                    .trim_matches('`'),
            )?))
        }
        Statement::ExplainTable {
            hive_format: None,
            has_table_keyword: false,
            table_name,
            ..
        } => Ok(Command::ExplainTable(table_name.clone())),
        Statement::Explain {
            describe_alias: DescribeAlias::Explain,
            analyze,
            verbose: false,
            query_plan: false,
            statement: inner,
            format: None,
            options: None,
        } => {
            let Statement::Query(query) = inner.as_ref() else {
                return Err(Error::unsupported("EXPLAIN only supports scalar SELECT"));
            };
            let mode = if *analyze { " ANALYZE" } else { "" };
            supported(&statement, format!("EXPLAIN{mode} {inner}"))?;
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Err(Error::unsupported("EXPLAIN only supports scalar SELECT"));
            };
            if crate::series::is_apply(query)
                || sources(query)?.len() > 1
                || has_derived_source(query)
                || crate::series::uses(query)
            {
                if !matches!(
                    classify(inner.as_ref().clone(), count, check_shape)?,
                    Command::Select(_, _)
                ) {
                    return Err(Error::unsupported("EXPLAIN APPLY requires SELECT"));
                }
            } else if select.from.len() == 1 {
                if contains_dual(&select.from[0]) {
                    return Err(Error::unsupported("EXPLAIN DUAL is not implemented"));
                }
                supported(
                    inner,
                    format!(
                        "SELECT {} FROM {}{}",
                        join(&select.projection),
                        select.from[0],
                        if *analyze {
                            where_clause(&select.selection)
                        } else {
                            String::new()
                        }
                    ),
                )?;
            } else {
                supported(inner, format!("SELECT {}", join(&select.projection)))?;
            }
            struct Scalar;
            impl Visitor for Scalar {
                type Break = Error;
                fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
                    if matches!(
                        expr,
                        Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
                    ) {
                        ControlFlow::Break(Error::unsupported(
                            "EXPLAIN subqueries are not implemented",
                        ))
                    } else {
                        ControlFlow::Continue(())
                    }
                }
            }
            if let ControlFlow::Break(error) = query.visit(&mut Scalar) {
                return Err(error);
            }
            if *analyze {
                if select.from.len() != 1
                    || is_multi(query)
                    || !global_count(query, true)
                    || crate::fulltext::needed(query)
                {
                    return Err(Error::unsupported(
                        "EXPLAIN ANALYZE requires a single table COUNT",
                    ));
                }
                relation(&select.from[0])?;
            } else if crate::aggregate::needed(query) && !is_global_join_count(query) {
                return Err(Error::unsupported("EXPLAIN aggregates are not implemented"));
            }
            Ok(Command::ExplainSelect(*query.clone(), count, *analyze))
        }
        Statement::ShowCreate {
            obj_type: ShowCreateObject::Table,
            obj_name,
        } => Ok(Command::ShowCreate(obj_name.clone(), None)),
        Statement::ShowColumns {
            extended: false,
            full,
            show_options:
                ShowStatementOptions {
                    show_in:
                        Some(ShowStatementIn {
                            parent_type: None,
                            parent_name: Some(name),
                            ..
                        }),
                    starts_with: None,
                    limit: None,
                    limit_from: None,
                    filter_position: None,
                },
        } => Ok(Command::Describe(name.clone(), *full)),
        Statement::CreateDatabase {
            db_name,
            if_not_exists,
            ..
        } => {
            supported(
                &statement,
                format!(
                    "CREATE DATABASE {}{db_name}",
                    if *if_not_exists { "IF NOT EXISTS " } else { "" }
                ),
            )?;
            if db_name.0.len() != 1 {
                return Err(bad("invalid database name"));
            }
            Ok(Command::CreateDatabase(
                ident(&db_name.0[0].value)?,
                *if_not_exists,
                None,
            ))
        }
        Statement::CreateTable(create) => {
            if create.engine.as_ref().is_some_and(|engine| {
                !engine.name.eq_ignore_ascii_case("innodb") || engine.parameters.is_some()
            }) {
                return Err(Error::unsupported("only ENGINE=InnoDB is implemented"));
            }
            if count != 0 && create.query.is_none() {
                return Err(Error::unsupported(
                    "parameters in CREATE TABLE are not implemented",
                ));
            }
            if (create.like.is_some() || create.clone.is_some())
                && (!create.columns.is_empty()
                    || !create.constraints.is_empty()
                    || create.query.is_some()
                    || (create.like.is_some() && create.clone.is_some()))
            {
                return Err(Error::unsupported(
                    "CREATE TABLE LIKE/CLONE with explicit column definitions, AS query or each other is not implemented",
                ));
            }
            let source = create
                .query
                .as_ref()
                .map(|query| {
                    if !create.columns.is_empty() || !create.constraints.is_empty() {
                        return Err(Error::unsupported(
                            "CREATE TABLE AS with explicit column definitions is not implemented",
                        ));
                    }
                    if !matches!(query.body.as_ref(), SetExpr::Select(_)) {
                        return Err(Error::unsupported(
                            "CREATE TABLE AS source is not implemented",
                        ));
                    }
                    match classify(Statement::Query(query.clone()), 0, check_shape)? {
                        Command::Select(..) => Ok(format!(" AS {query}")),
                        _ => unreachable!(),
                    }
                })
                .transpose()?;
            // Comments are validated and retained by schema(), not by this
            // clause-shape comparison. AST Display is not a lossless MySQL
            // string serializer (notably for a backslash before a quote).
            let mut shape = create.clone();
            shape.engine = None;
            shape.comment = shape.comment.as_ref().map(|comment| match comment {
                CommentDef::WithEq(_) => CommentDef::WithEq(String::new()),
                CommentDef::WithoutEq(_) => CommentDef::WithoutEq(String::new()),
                CommentDef::AfterColumnDefsWithoutEq(_) => {
                    CommentDef::AfterColumnDefsWithoutEq(String::new())
                }
            });
            for column in &mut shape.columns {
                clear_comment_values(column);
            }
            let mut definitions = shape
                .columns
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            definitions.extend(create.constraints.iter().map(ToString::to_string));
            let definitions = if source.is_some() || create.like.is_some() || create.clone.is_some()
            {
                String::new()
            } else {
                format!(" ({})", definitions.join(", "))
            };
            supported(
                &Statement::CreateTable(shape),
                format!(
                    "CREATE {}TABLE {}{}{}{}{}{}{}{}{}{}",
                    if create.temporary { "TEMPORARY " } else { "" },
                    if create.if_not_exists {
                        "IF NOT EXISTS "
                    } else {
                        ""
                    },
                    create.name,
                    definitions,
                    create
                        .like
                        .as_ref()
                        .map(|name| format!(" LIKE {name}"))
                        .unwrap_or_default(),
                    create
                        .clone
                        .as_ref()
                        .map(|name| format!(" CLONE {name}"))
                        .unwrap_or_default(),
                    create
                        .auto_increment_offset
                        .map(|v| format!(" AUTO_INCREMENT {v}"))
                        .unwrap_or_default(),
                    create
                        .default_charset
                        .as_ref()
                        .map(|v| format!(" DEFAULT CHARSET={v}"))
                        .unwrap_or_default(),
                    create
                        .collation
                        .as_ref()
                        .map(|v| format!(" COLLATE={v}"))
                        .unwrap_or_default(),
                    create
                        .comment
                        .as_ref()
                        .map(|comment| match comment {
                            CommentDef::WithEq(_) => " COMMENT = ''".to_string(),
                            CommentDef::WithoutEq(_) | CommentDef::AfterColumnDefsWithoutEq(_) => {
                                " COMMENT ''".to_string()
                            }
                        })
                        .unwrap_or_default(),
                    source.unwrap_or_default()
                ),
            )?;
            let mut parsed = schema(create, !check_shape, extracted_index_options)?;
            if !check_shape {
                crate::default_expr::bind_schema(create, &mut parsed)?;
            }
            Ok(Command::Create(
                Box::new(create.clone()),
                extracted_index_options.to_vec(),
                None,
                wide_auto_increment_start,
                count,
            ))
        }
        Statement::CreateIndex(create) if count == 0 => {
            let Some(name) = &create.name else {
                return Err(Error::unsupported("an index name is required"));
            };
            if name.0.len() != 1 {
                return Err(Error::unsupported(
                    "qualified index names are not implemented",
                ));
            }
            let columns = create
                .columns
                .iter()
                .map(|column| {
                    if column.asc.is_some()
                        || column.nulls_first.is_some()
                        || column.with_fill.is_some()
                    {
                        return Err(Error::unsupported(
                            "index column options are not implemented",
                        ));
                    }
                    match &column.expr {
                        Expr::Identifier(name) => ident(&name.value),
                        _ => Err(Error::unsupported("index expressions are not implemented")),
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            let extracted = extracted_index()?;
            let options = if extracted.fulltext {
                if create.using.is_some() || create.unique {
                    return Err(Error::unsupported(
                        "FULLTEXT index algorithm/UNIQUE options are not implemented",
                    ));
                }
                crate::schema::bind_fulltext_options(extracted)?
            } else {
                crate::schema::bind_index_options(
                    create.using.as_ref().map(|using| using.value.as_str()),
                    &[],
                    Some(extracted),
                )?
            };
            supported(
                &statement,
                format!(
                    "CREATE {}INDEX {name} ON {}{} ({})",
                    if create.unique { "UNIQUE " } else { "" },
                    create.table_name,
                    create
                        .using
                        .as_ref()
                        .map(|using| format!(" USING {using}"))
                        .unwrap_or_default(),
                    create
                        .columns
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )?;
            Ok(Command::CreateIndex(
                create.table_name.clone(),
                ident(&name.0[0].value)?,
                columns,
                create.unique,
                options,
            ))
        }
        Statement::AlterTable {
            name,
            if_exists: false,
            only: false,
            operations,
            location: None,
            on_cluster: None,
        } if !operations.is_empty() && count == 0 => {
            // As for CREATE, only the cloned shape may lose COMMENT values.
            // The original column definitions below retain their actual text.
            let mut shape = statement.clone();
            if let Statement::AlterTable { operations, .. } = &mut shape {
                for operation in operations {
                    match operation {
                        AlterTableOperation::AddColumn { column_def, .. } => {
                            clear_comment_values(column_def);
                        }
                        AlterTableOperation::ModifyColumn { options, .. } => {
                            for option in options {
                                if let ColumnOption::Comment(value) = option {
                                    value.clear();
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            let Statement::AlterTable {
                operations: shape_operations,
                ..
            } = &shape
            else {
                unreachable!()
            };
            let canonical = format!(
                "ALTER TABLE {name} {}",
                shape_operations
                    .iter()
                    .map(|operation| {
                        if let Some(name) = alter_drop_index_name(operation) {
                            format!("DROP INDEX {}", Ident::with_quote('`', name.value.clone()))
                        } else if let Some(name) = alter_drop_foreign_key_name(operation) {
                            format!(
                                "DROP FOREIGN KEY {}",
                                Ident::with_quote('`', name.value.clone())
                            )
                        } else {
                            operation.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            supported(&shape, canonical)?;
            let bind_column = |column_def: &ColumnDef| -> Result<(Field, bool, Vec<Index>)> {
                let Statement::CreateTable(mut create) =
                    parse("CREATE TABLE __mors_add (__mors_column INT)")?
                else {
                    return Err(bad("invalid column definition"));
                };
                // Reuse the AST itself: Display can alter string escaping.
                create.columns = vec![column_def.clone()];
                let mut parsed = schema(&create, !check_shape, &[])?;
                let mut field = parsed.fields.remove(0);
                if !check_shape {
                    crate::default_expr::bind_column(column_def, &mut field)?;
                }
                Ok((field, !parsed.primary.is_empty(), parsed.indexes))
            };
            let mut bound = Vec::with_capacity(operations.len());
            for operation in operations {
                let operation = match operation {
                    AlterTableOperation::DropPrimaryKey => AlterOperation::DropPrimary,
                    AlterTableOperation::AddConstraint(TableConstraint::PrimaryKey {
                        columns,
                        index_type: None,
                        index_options,
                        characteristics: None,
                        ..
                    }) if index_options.is_empty() => AlterOperation::AddPrimary(
                        columns.iter().map(|column| column.value.clone()).collect(),
                    ),
                    AlterTableOperation::AddConstraint(
                        constraint @ TableConstraint::ForeignKey { .. },
                    ) => AlterOperation::AddForeignKey(constraint.clone()),
                    AlterTableOperation::AddConstraint(TableConstraint::Index {
                        name: Some(index_name),
                        index_type,
                        columns,
                        ..
                    }) if operations.len() == 1 => {
                        let algorithm = index_type.as_ref().map(ToString::to_string);
                        let options = crate::schema::bind_index_options(
                            algorithm.as_deref(),
                            &[],
                            Some(extracted_index()?),
                        )?;
                        return Ok(Command::CreateIndex(
                            name.clone(),
                            ident(&index_name.value)?,
                            columns.iter().map(|column| column.value.clone()).collect(),
                            false,
                            options,
                        ));
                    }
                    AlterTableOperation::AddConstraint(TableConstraint::FulltextOrSpatial {
                        fulltext: true,
                        opt_index_name,
                        columns,
                        ..
                    }) if operations.len() == 1 => {
                        let index_name = opt_index_name
                            .as_ref()
                            .or_else(|| columns.first())
                            .ok_or_else(|| {
                                Error::unsupported("FULLTEXT index requires a column")
                            })?;
                        let mut options = crate::schema::bind_fulltext_options(extracted_index()?)?;
                        options.generated = opt_index_name.is_none();
                        return Ok(Command::CreateIndex(
                            name.clone(),
                            ident(&index_name.value)?,
                            columns.iter().map(|column| column.value.clone()).collect(),
                            false,
                            options,
                        ));
                    }
                    AlterTableOperation::AddConstraint(TableConstraint::Unique {
                        index_name: Some(index_name),
                        index_type,
                        columns,
                        index_options,
                        characteristics: None,
                        nulls_distinct: NullsDistinctOption::None,
                        ..
                    }) if operations.len() == 1 => {
                        let algorithm = index_type.as_ref().map(ToString::to_string);
                        let options = crate::schema::bind_index_options(
                            algorithm.as_deref(),
                            index_options,
                            Some(extracted_index()?),
                        )?;
                        return Ok(Command::CreateIndex(
                            name.clone(),
                            ident(&index_name.value)?,
                            columns.iter().map(|column| column.value.clone()).collect(),
                            true,
                            options,
                        ));
                    }
                    operation if alter_drop_index_name(operation).is_some() => {
                        let name = alter_drop_index_name(operation).expect("drop index marker");
                        AlterOperation::DropIndex(ident(&name.value)?)
                    }
                    operation if alter_drop_foreign_key_name(operation).is_some() => {
                        let name = alter_drop_foreign_key_name(operation)
                            .expect("drop foreign-key marker");
                        AlterOperation::DropForeignKey(ident(&name.value)?)
                    }
                    AlterTableOperation::DropColumn {
                        column_name,
                        if_exists: false,
                        cascade: false,
                    } => AlterOperation::DropColumn(crate::schema::column_ident(column_name)?),
                    AlterTableOperation::RenameColumn {
                        old_column_name,
                        new_column_name,
                    } => AlterOperation::RenameColumn(
                        crate::schema::column_ident(old_column_name)?,
                        crate::schema::column_ident(new_column_name)?,
                    ),
                    AlterTableOperation::ModifyColumn {
                        col_name,
                        data_type,
                        options,
                        column_position,
                    } => {
                        let column_def = ColumnDef {
                            name: col_name.clone(),
                            data_type: data_type.clone(),
                            collation: None,
                            options: options
                                .iter()
                                .cloned()
                                .map(|option| ColumnOptionDef { name: None, option })
                                .collect(),
                        };
                        let (field, primary, indexes) = bind_column(&column_def)?;
                        let default_null = options.iter().any(|option| {
                            matches!(option, ColumnOption::Default(expr)
                                if crate::schema::is_null_literal(expr))
                        });
                        AlterOperation::ModifyColumn {
                            column: crate::schema::column_ident(col_name)?,
                            field: Box::new(field),
                            position: column_position.clone(),
                            primary,
                            default_null,
                            indexes,
                        }
                    }
                    AlterTableOperation::AddColumn {
                        if_not_exists: false,
                        column_def,
                        column_position,
                        ..
                    } => {
                        let (field, primary, indexes) = bind_column(column_def)?;
                        if (!field.nullable && field.default.is_none())
                            || field.auto_increment
                            || primary
                            || !indexes.is_empty()
                        {
                            return Err(Error::unsupported(
                                "ADD COLUMN requires a nullable column or a non-null literal default, without other constraints",
                            ));
                        }
                        AlterOperation::AddColumn(Box::new(field), column_position.clone())
                    }
                    _ => {
                        return Err(Error::unsupported(
                            "ALTER TABLE operation is not implemented",
                        ));
                    }
                };
                bound.push(operation);
            }
            Ok(Command::Alter(name.clone(), bound))
        }
        Statement::CreateView { name, query, .. } if count == 0 => {
            supported(&statement, format!("CREATE VIEW {name} AS {query}"))?;
            if crate::aggregate::requires_group_plan(query) {
                return Err(Error::unsupported(
                    "stored views using MEDIAN, statistical or bitwise aggregates are not implemented",
                ));
            }
            match classify(Statement::Query(query.clone()), count, check_shape)? {
                Command::Select(query, 0)
                    if !crate::series::uses(&query)
                        && matches!(query.body.as_ref(), SetExpr::Select(select) if select.distinct.is_none()) =>
                {
                    Ok(Command::CreateView(name.clone(), query, String::new()))
                }
                _ => Err(Error::unsupported("view query is not implemented")),
            }
        }
        Statement::Drop {
            object_type: ObjectType::Database,
            if_exists,
            names,
            ..
        } if names.len() == 1 && names[0].0.len() == 1 => {
            supported(
                &statement,
                format!(
                    "DROP DATABASE {}{}",
                    if *if_exists { "IF EXISTS " } else { "" },
                    names[0]
                ),
            )?;
            Ok(Command::DropDatabase(
                ident(&names[0].0[0].value)?,
                *if_exists,
            ))
        }
        Statement::Drop {
            object_type: ObjectType::Table,
            if_exists,
            names,
            ..
        } if !names.is_empty() => {
            supported(
                &statement,
                format!(
                    "DROP TABLE {}{}",
                    if *if_exists { "IF EXISTS " } else { "" },
                    join(names)
                ),
            )?;
            if names.len() == 1 {
                Ok(Command::Drop(names[0].clone(), *if_exists))
            } else {
                Ok(Command::DropMany(names.clone(), *if_exists))
            }
        }
        Statement::Drop {
            object_type: ObjectType::View,
            if_exists,
            names,
            ..
        } if names.len() == 1 => {
            supported(
                &statement,
                format!(
                    "DROP VIEW {}{}",
                    if *if_exists { "IF EXISTS " } else { "" },
                    names[0]
                ),
            )?;
            Ok(Command::DropView(names[0].clone(), *if_exists))
        }
        Statement::Truncate {
            table_names, table, ..
        } if table_names.len() == 1 => {
            let name = &table_names[0].name;
            supported(
                &statement,
                format!("TRUNCATE {}{name}", if *table { "TABLE " } else { "" }),
            )?;
            Ok(Command::Truncate(name.clone()))
        }
        Statement::Insert(insert) => {
            if insert.ignore && insert.on.is_some() {
                return Err(Error::unsupported(
                    "INSERT IGNORE with a conflict clause is not implemented",
                ));
            }
            let source = insert
                .source
                .as_ref()
                .ok_or_else(|| Error::unsupported("INSERT requires a source"))?;
            let cols = if insert.columns.is_empty() {
                String::new()
            } else {
                format!(" ({})", join(&insert.columns))
            };
            // Unwrap only a plain grouping of the SELECT. Check the original
            // spelling below, and keep LIMIT / ORDER BY on the inner query.
            let mut input = source;
            while let SetExpr::Query(inner) = input.body.as_ref() {
                let mut outer = (**input).clone();
                *outer.body = SetExpr::Select(Box::new(empty_select()));
                if outer != bare_query(SetExpr::Select(Box::new(empty_select())))
                    || matches!(inner.body.as_ref(), SetExpr::Values(_))
                {
                    return Err(Error::unsupported("INSERT source is not implemented"));
                }
                input = inner;
            }
            let source_sql = match input.body.as_ref() {
                SetExpr::Values(values) => {
                    for value in values.rows.iter().flatten() {
                        if !crate::schema::is_default(value) {
                            validate_expr(value, None)?;
                        }
                    }
                    format!(
                        "VALUES {}",
                        values
                            .rows
                            .iter()
                            .map(|r| format!("({})", join(r)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
                SetExpr::Select(_) => {
                    match classify(Statement::Query(input.clone()), count, check_shape)? {
                        Command::Select(..) => (),
                        _ => return Err(Error::unsupported("INSERT source is not implemented")),
                    }
                    source.to_string()
                }
                _ => return Err(Error::unsupported("INSERT source is not implemented")),
            };
            let on_duplicate = match &insert.on {
                None => String::new(),
                Some(OnInsert::DuplicateKeyUpdate(assignments)) => {
                    format!(" ON DUPLICATE KEY UPDATE {}", join(assignments))
                }
                _ => {
                    return Err(Error::unsupported(
                        "INSERT conflict clause is not implemented",
                    ));
                }
            };
            if insert.replace_into && (insert.ignore || insert.on.is_some()) {
                return Err(Error::unsupported(
                    "REPLACE with conflict or IGNORE clauses is not implemented",
                ));
            }
            let canonical = if insert.replace_into {
                format!(
                    "REPLACE {}{}{} {source_sql}",
                    if insert.into { "INTO " } else { "" },
                    insert.table_name,
                    cols
                )
            } else {
                format!(
                    "INSERT {}{}{}{} {source_sql}{on_duplicate}",
                    if insert.ignore { "IGNORE " } else { "" },
                    if insert.into { "INTO " } else { "" },
                    insert.table_name,
                    cols
                )
            };
            supported(&statement, canonical)?;
            let mut insert = insert.clone();
            insert.source = Some(input.clone());
            Ok(Command::Insert(insert, count))
        }
        Statement::Update {
            table,
            assignments,
            from,
            selection,
            returning,
            ..
        } => {
            if multi_update(&statement) {
                let query = update_query_table(table, from.as_ref());
                validate_from(std::slice::from_ref(&query), check_shape)?;
            } else {
                relation(table)?;
            }
            let mut limit: Option<Box<Expr>> = None;
            let mut order_by = Vec::new();
            for item in returning.as_deref().unwrap_or_default() {
                let SelectItem::ExprWithAlias { expr, alias } = item else {
                    return Err(Error::unsupported(
                        "UPDATE RETURNING or clause is not implemented",
                    ));
                };
                if alias.quote_style != Some('[') {
                    return Err(Error::unsupported(
                        "UPDATE RETURNING or clause is not implemented",
                    ));
                }
                if alias.value == UPDATE_LIMIT_MARKER {
                    if limit.replace(Box::new(expr.clone())).is_some() {
                        return Err(Error::unsupported("duplicate UPDATE LIMIT"));
                    }
                    continue;
                }
                let (marker, nulls_first) = if let Some(marker) =
                    alias.value.strip_suffix(UPDATE_ORDER_NULLS_FIRST_SUFFIX)
                {
                    (marker, Some(true))
                } else if let Some(marker) =
                    alias.value.strip_suffix(UPDATE_ORDER_NULLS_LAST_SUFFIX)
                {
                    (marker, Some(false))
                } else {
                    (alias.value.as_str(), None)
                };
                let asc = match marker {
                    UPDATE_ORDER_MARKER => None,
                    UPDATE_ORDER_ASC_MARKER => Some(true),
                    UPDATE_ORDER_DESC_MARKER => Some(false),
                    _ => {
                        return Err(Error::unsupported(
                            "UPDATE RETURNING or clause is not implemented",
                        ));
                    }
                };
                order_by.push(OrderByExpr {
                    expr: expr.clone(),
                    asc,
                    nulls_first,
                    with_fill: None,
                });
            }
            let from_clause = from
                .as_ref()
                .map_or_else(String::new, |from| format!(" FROM {from}"));
            let order_clause = if order_by.is_empty() {
                String::new()
            } else {
                format!(" ORDER BY {}", join(&order_by))
            };
            let canonical = format!(
                "UPDATE {table} SET {}{}{}{}{}",
                join(assignments),
                from_clause,
                where_clause(selection),
                order_clause,
                limit
                    .as_deref()
                    .map_or_else(String::new, |limit| format!(" LIMIT {limit}"))
            );
            supported(&statement, canonical)?;
            let mut statement = statement.clone();
            let Statement::Update { returning, .. } = &mut statement else {
                unreachable!()
            };
            *returning = None;
            Ok(Command::Update(Box::new(statement), limit, order_by, count))
        }
        Statement::Delete(delete) => {
            let FromTable::WithFromKeyword(tables) = &delete.from else {
                return Err(Error::unsupported("DELETE requires FROM"));
            };
            if projected_delete(delete) {
                if delete.returning.is_some()
                    || !delete.order_by.is_empty()
                    || delete.limit.is_some()
                {
                    return Err(Error::unsupported(
                        "multi-table DELETE with RETURNING, ORDER BY or LIMIT is not implemented",
                    ));
                }
                if let Some(sources) = &delete.using {
                    if !delete.tables.is_empty() || tables.len() > MAX_JOIN_SOURCES {
                        return Err(Error::unsupported("invalid DELETE USING target list"));
                    }
                    for table in tables {
                        relation(table)?;
                        if !matches!(&table.relation, TableFactor::Table { alias: None, with_hints, .. } if with_hints.is_empty())
                        {
                            return Err(Error::unsupported(
                                "DELETE USING targets require plain table names",
                            ));
                        }
                    }
                    validate_from(sources, check_shape)?;
                } else {
                    validate_from(tables, check_shape)?;
                }
                return Ok(Command::Delete(delete.clone(), count));
            }
            let [table] = tables.as_slice() else {
                return Err(Error::unsupported(
                    "multi-table DELETE requires explicit targets and sources",
                ));
            };
            relation(table)?;
            supported(
                &statement,
                format!(
                    "DELETE FROM {}{}{}{}",
                    table,
                    where_clause(&delete.selection),
                    if delete.order_by.is_empty() {
                        String::new()
                    } else {
                        format!(" ORDER BY {}", join(&delete.order_by))
                    },
                    delete
                        .limit
                        .as_ref()
                        .map_or_else(String::new, |limit| format!(" LIMIT {limit}"))
                ),
            )?;
            Ok(Command::Delete(delete.clone(), count))
        }
        Statement::Query(query) => classify_query(query, count, check_shape),
        Statement::ShowDatabases {
            terse: false,
            history: false,
            show_options: options,
        } if count == 0 => {
            let (database, filter) = show_options(options, true)?;
            Ok(Command::Show(true, database, filter))
        }
        Statement::ShowTables {
            terse: false,
            history: false,
            extended: false,
            full: false,
            external: false,
            show_options: options,
        } if count == 0 => {
            let (database, filter) = show_options(options, false)?;
            Ok(Command::Show(false, database, filter))
        }
        _ => Err(Error::unsupported("SQL statement is not implemented")),
    }
}

#[cfg(test)]
mod snapshot_source_tests {
    use super::*;

    fn prepared_sources(sql: &str) -> Vec<(String, String)> {
        let Command::Select(query, _) = compile(sql, &[], true).unwrap() else {
            panic!("expected SELECT");
        };
        struct Sources(Vec<(String, String)>);
        impl Visitor for Sources {
            type Break = ();
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
                if let TableFactor::Table {
                    name,
                    version:
                        Some(TableVersion::ForSystemTimeAsOf(Expr::Value(Value::SingleQuotedString(
                            snapshot,
                        )))),
                    ..
                } = factor
                {
                    self.0.push((name.to_string(), snapshot.clone()));
                }
                ControlFlow::Continue(())
            }
        }
        let mut sources = Sources(Vec::new());
        let _ = query.visit(&mut sources);
        sources.0
    }

    #[test]
    fn snapshot_source_markers_follow_syntax_occurrences() {
        assert_eq!(
            prepared_sources(
                "SELECT (SELECT max(id) FROM d.t {snapshot='before'})                  FROM d.t {snapshot='after'} AS a JOIN d.t AS live ON a.id=live.id"
            ),
            [
                ("d.t".into(), "before".into()),
                ("d.t".into(), "after".into()),
            ]
        );
        assert_eq!(
            prepared_sources(
                "WITH q AS (SELECT id FROM d.t {snapshot='left'})                  SELECT id FROM q UNION ALL SELECT id FROM d.t {snapshot='right'}"
            ),
            [
                ("d.t".into(), "left".into()),
                ("d.t".into(), "right".into()),
            ]
        );
        let Command::Select(_, parameters) = compile(
            "SELECT ? FROM d.t {snapshot='s'} WHERE id=?",
            &[Cell::Int(13), Cell::Int(27)],
            false,
        )
        .unwrap() else {
            panic!("expected SELECT");
        };
        assert_eq!(parameters, 2);
    }

    #[test]
    fn snapshot_source_rejects_misplaced_and_unsupported_hints() {
        for sql in [
            "SELECT t {snapshot='s'} FROM t",
            "SELECT * FROM t AS alias {snapshot='s'}",
            "SELECT * FROM d {snapshot='s'}.t",
            "SELECT * FROM t {snapshot='s'} {snapshot='other'}",
            "SELECT * FROM t {snapshot=?}",
            "SELECT * FROM t {snapshot='s'} FOR UPDATE",
            "SELECT * FROM t FOR SYSTEM_TIME AS OF 's'",
            "SELECT * FROM t {snapshot='s'}, u FOR SYSTEM_TIME AS OF 's'",
            "WITH q AS (SELECT * FROM t) SELECT * FROM q {snapshot='s'}",
            "WITH q AS (SELECT * FROM t {snapshot='s'}) UPDATE t SET id=7",
            "DELETE FROM t {snapshot='s'}",
            "CREATE VIEW v AS SELECT * FROM t {snapshot='s'}",
            "CREATE TABLE copied AS SELECT * FROM t {snapshot='s'}",
        ] {
            assert!(compile(sql, &[], true).is_err(), "{sql}");
        }
    }
}

#[cfg(test)]
mod w4_p1d1_tests {
    use super::*;

    fn capture(sql: &str, params: &[Cell]) -> ReadSelectCtes {
        let (command, ctes) = compile_with_ctes(sql, params, false).unwrap();
        assert!(matches!(command, Command::Select(..)));
        ctes.expect("live SELECT should retain CTE identities")
    }

    #[test]
    fn w4_p1f3_reference_positions_come_from_original_scopes() {
        let ctes = capture(
            "WITH a AS (SELECT 1 AS n), b AS (SELECT 1 AS n) SELECT a.n FROM a JOIN b ON a.n=b.n WHERE a.n=(SELECT MAX(n) FROM a)",
            &[],
        );
        assert_eq!(ctes.references.len(), 3);
        let root = ctes.references[0].select_position.unwrap();
        assert_eq!(ctes.references[0].source_index, 0);
        assert_eq!(ctes.references[1].select_position, Some(root));
        assert_eq!(ctes.references[1].source_index, 1);
        assert_ne!(ctes.references[0].id, ctes.references[1].id);
        assert_ne!(ctes.references[2].select_position, Some(root));
        assert!(ctes.references[2].select_position.is_some());
        assert_eq!(ctes.references[2].source_index, 0);
        assert_eq!(ctes.references[0].id, ctes.references[2].id);
    }

    #[test]
    fn w4_p1d1_same_declaration_and_distinct_declarations() {
        let ctes = capture(
            "WITH a AS (SELECT 1 AS n), b AS (SELECT 1 AS n) SELECT a.n FROM a, a x, b",
            &[],
        );
        assert_eq!(ctes.declarations.len(), 2);
        assert_ne!(ctes.declarations[0].id, ctes.declarations[1].id);
        assert_eq!(ctes.references.len(), 3);
        assert_eq!(ctes.references[0].id, ctes.declarations[0].id);
        assert_eq!(ctes.references[1].id, ctes.declarations[0].id);
        assert_eq!(ctes.references[2].id, ctes.declarations[1].id);
        assert_eq!(
            ctes.references.iter().map(|r| r.factor).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn w4_p1d1_declaration_order_and_qualified_physical_name() {
        let ctes = capture(
            "WITH a AS (SELECT * FROM b), b AS (SELECT 1 AS n), c AS (SELECT * FROM b) SELECT * FROM c, d.b",
            &[],
        );
        assert!(ctes.declarations[0].references.is_empty());
        assert_eq!(ctes.declarations[2].references.len(), 1);
        assert_eq!(
            ctes.declarations[2].references[0].id,
            ctes.declarations[1].id
        );
        assert_eq!(ctes.references.len(), 1);
        assert_eq!(ctes.references[0].id, ctes.declarations[2].id);
        assert_eq!(ctes.references[0].factor, 0);
    }

    #[test]
    fn w4_p1d1_dual_references_index_original_factors() {
        struct Factors(Vec<String>);
        impl Visitor for Factors {
            type Break = ();
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
                self.0.push(factor.to_string());
                ControlFlow::Continue(())
            }
        }
        let direct = capture("WITH `dual` AS (SELECT 1 AS n) SELECT n FROM `dual`", &[]);
        let mut direct_factors = Factors(Vec::new());
        let _ = direct.root.visit(&mut direct_factors);
        assert_eq!(direct_factors.0[direct.references[0].factor], "`dual`");
        assert_eq!(direct.references[0].id, direct.declarations[0].id);
        let ctes = capture(
            "WITH `dual` AS (SELECT 1 AS n FROM DUAL), b AS (SELECT n FROM `dual`) SELECT n FROM b WHERE n=(SELECT n FROM `dual`)",
            &[],
        );
        let mut root = Factors(Vec::new());
        let _ = ctes.root.visit(&mut root);
        for reference in &ctes.references {
            let name = &root.0[reference.factor];
            assert_eq!(
                name.trim_matches('`').to_ascii_lowercase(),
                if reference.id.ordinal == 0 {
                    "dual"
                } else {
                    "b"
                }
            );
        }
        let declaration = &ctes.declarations[1];
        let mut factors = Factors(Vec::new());
        let _ = declaration.query.visit(&mut factors);
        assert_eq!(factors.0[declaration.references[0].factor], "`dual`");
        assert_eq!(declaration.references[0].id, ctes.declarations[0].id);
        assert!(
            !ctes.declarations[0]
                .input
                .to_string()
                .to_ascii_uppercase()
                .contains("FROM DUAL")
        );
        assert!(
            ctes.declarations[0]
                .query
                .to_string()
                .to_ascii_uppercase()
                .contains("FROM DUAL")
        );
    }

    #[test]
    fn w4_p1d1_parameter_binding_and_existing_rejections() {
        let query = "WITH a AS (SELECT ? AS n) SELECT n FROM a WHERE n > ?";
        let (statement, _, _, _) = parse_details(query, false).unwrap();
        assert!(
            validate_cte_parameter_order(&statement, false)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            validate_cte_parameter_order(&statement, true)
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        let ctes = capture(query, &[Cell::Int(9), Cell::Int(3)]);
        assert!(ctes.declarations[0].input.to_string().contains('9'));
        assert!(ctes.root.to_string().contains('3'));
        assert!(compile_with_ctes(query, &[Cell::Int(9)], false).is_err());
        for sql in [
            "WITH a AS (SELECT ? AS n) SELECT 1",
            "WITH a AS (SELECT ? AS n) SELECT a.n FROM a, a b",
            "WITH a AS (SELECT ? AS n), b AS (SELECT ? AS n) SELECT b.n FROM b, a",
        ] {
            let old = compile(sql, &[], true).err().expect("legacy rejection");
            let new = compile_with_ctes(sql, &[], true)
                .err()
                .expect("same rejection");
            assert_eq!(
                (old.code, old.state, old.message),
                (new.code, new.state, new.message),
                "{sql}"
            );
        }
        assert!(compile_with_ctes(query, &[], true).unwrap().1.is_none());
    }

    #[test]
    fn w4_p1d1_chained_parameters_keep_original_positions() {
        let ctes = capture(
            "WITH a AS (SELECT ? AS n), b AS (SELECT n FROM a WHERE n > ?) SELECT n FROM b WHERE n < ?",
            &[Cell::Int(9), Cell::Int(3), Cell::Int(12)],
        );
        assert_eq!(
            ctes.declarations[1].references[0].id,
            ctes.declarations[0].id
        );
        let input = ctes.declarations[1].input.to_string();
        assert!(input.contains('9'), "{input}");
        assert!(input.contains('3'), "{input}");
        assert!(!input.contains("12"), "{input}");
        assert!(ctes.root.to_string().contains("12"));
    }

    #[test]
    fn w4_p1d1_subquery_references_and_nested_scope_fallback() {
        let ctes = capture(
            "WITH a AS (SELECT 1 AS n) SELECT n FROM a WHERE n = (SELECT MAX(n) FROM a)",
            &[],
        );
        assert_eq!(ctes.references.len(), 2);
        assert!(
            ctes.references
                .iter()
                .all(|reference| reference.id == ctes.declarations[0].id)
        );
        let nested =
            "WITH a AS (SELECT 1 AS n) SELECT * FROM (WITH a AS (SELECT 2 AS n) SELECT * FROM a) q";
        assert!(compile_with_ctes(nested, &[], false).is_err());
    }
}

#[cfg(test)]
mod nested_select_tests {
    use super::*;

    #[test]
    fn nested_derived_shapes_bind_without_reentering_ddl_classification() {
        let mut inner = "SELECT id FROM t WHERE id > ?".to_owned();
        for i in 0..8 {
            inner = format!("SELECT id FROM ({inner}) d{i}");
        }
        let text = format!("SELECT l.id FROM ({inner}) l JOIN (SELECT id FROM t) r ON l.id=r.id");
        assert!(matches!(
            compile(&text, &[], true).unwrap(),
            Command::Select(_, 1)
        ));
        assert!(matches!(
            compile(&text, &[Cell::Int(1)], false).unwrap(),
            Command::Select(_, 1)
        ));
        let invalid = text.replace(
            "SELECT id FROM t WHERE",
            "SELECT DISTINCT ON (id) id FROM t WHERE",
        );
        assert!(compile(&invalid, &[], true).is_err());
    }
}
