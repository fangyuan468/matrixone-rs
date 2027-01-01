use super::command::bare_query;
use crate::types::*;
use sqlparser::ast::*;
use sqlparser::dialect::{Dialect, MySqlDialect, Precedence};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer, Whitespace};
use std::ops::ControlFlow;

// sqlparser 0.53 parses DIV with parse_expr().unwrap(), which both changes
// associativity and can panic on malformed input. Preserve the MySQL dialect's
// other hooks while using its precedence-aware, fallible expression parser.
#[derive(Debug)]
pub(super) struct MoDialect {
    // Function AST Display renders POSITION(a, b). Accept that spelling only
    // for our sanitized shape round-trip; MO's public grammar requires IN.
    pub(super) canonical: bool,
    pub(super) create_table_column_pairs: bool,
}

const MAX_EXPRESSION_DEPTH: usize = 128;
const MAX_BOOLEAN_CHAIN_OPERANDS: usize = 512;
const BOOLEAN_CHAIN_REBALANCE_THRESHOLD: usize = 16;
const EXPRESSION_DEPTH_ERROR: &str = "SQL expression depth exceeds 128";
const BOOLEAN_CHAIN_ERROR: &str = "SQL boolean chain exceeds 512 operands";
pub(super) const UPDATE_LIMIT_MARKER: &str = "__mors_update_limit";
pub(super) const UPDATE_ORDER_MARKER: &str = "__mors_update_order";
pub(super) const UPDATE_ORDER_ASC_MARKER: &str = "__mors_update_order_asc";
pub(super) const UPDATE_ORDER_DESC_MARKER: &str = "__mors_update_order_desc";
pub(super) const UPDATE_ORDER_NULLS_FIRST_SUFFIX: &str = "_nulls_first";
pub(super) const UPDATE_ORDER_NULLS_LAST_SUFFIX: &str = "_nulls_last";
pub(super) const PARENTHESIZED_IN_SET_MARKER: &str = "__mors_parenthesized_in_set";
pub(super) const INDEX_HINT_MARKER_PREFIX: &str = "__mors_mysql_index_hint_";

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
pub(super) enum ExpressionDepthError {
    Depth,
    BooleanWidth,
}
impl ExpressionDepthError {
    pub(super) fn message(self) -> &'static str {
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

pub(super) struct ExpressionDepth {
    depth: usize,
    frames: Vec<(bool, Option<BooleanChain>)>,
}
impl ExpressionDepth {
    pub(super) fn new() -> Self {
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

pub(super) fn nested_update_source(table: TableWithJoins) -> TableFactor {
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

pub(super) fn alter_drop_index_name(operation: &AlterTableOperation) -> Option<&Ident> {
    match operation {
        AlterTableOperation::DropColumn {
            column_name,
            if_exists: false,
            cascade: false,
        } if column_name.quote_style == Some('[') => Some(column_name),
        _ => None,
    }
}

pub(super) fn alter_drop_foreign_key_name(operation: &AlterTableOperation) -> Option<&Ident> {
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
        // Keep the whole pair in the options list. sqlparser stores standalone
        // COLLATE in a single slot and overwrites it when another one follows.
        let keyword = |index, expected| {
            matches!(parser.peek_nth_token(index).token, Token::Word(word)
                if word.keyword == expected)
        };
        if self.create_table_column_pairs
            && keyword(0, Keyword::CHARACTER)
            && keyword(1, Keyword::SET)
            && matches!(parser.peek_nth_token(2).token, Token::Word(_))
            && keyword(3, Keyword::COLLATE)
            && matches!(parser.peek_nth_token(4).token, Token::Word(_))
        {
            let tokens = (0..5).map(|_| parser.next_token().token).collect();
            return Ok(Some(Ok(Some(ColumnOption::DialectSpecific(tokens)))));
        }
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
            return Some((|| {
                let query = parser.parse_query()?;
                // The marker introduces the entire IN subquery. A trailing
                // comma must not turn it into a scalar item in an IN list.
                let next = parser.peek_token();
                if next.token != Token::RParen {
                    return parser.expected("closing parenthesis for IN subquery", next);
                }
                Ok(Expr::Subquery(query))
            })());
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

// Adapt the parser's unexpected-token location to MO's scanner contract:
// PrePos is the end of the preceding token, and Col is the byte position after
// scanning the unexpected token. Keep this at the parsing boundary; semantic
// validation errors and recursion budgets retain their own diagnostics.
pub(super) fn syntax_error(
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

pub(crate) fn tokenize(sql: &str) -> Result<Vec<TokenWithSpan>> {
    let dialect = MySqlDialect {};
    let mut tokens = Tokenizer::new(&dialect, sql)
        .tokenize_with_location()
        .map_err(|e| bad(e.to_string()))?;
    if sql.contains(r"\_") || sql.contains(r"\%") {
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

pub(super) fn index_identifier(parser: &mut Parser<'_>, command: &str) -> Result<Ident> {
    if !index_identifier_ahead(parser) {
        return Err(Error::unsupported(format!(
            "{command} requires an identifier or quoted reserved word"
        )));
    }
    parser
        .parse_identifier(false)
        .map_err(|error| bad(error.to_string()))
}
