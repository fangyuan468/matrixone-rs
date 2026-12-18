//! MO-compatible default/ngram tokenization and statement-scoped MATCH evaluation.
pub(crate) mod json;
pub(crate) mod postings;
use crate::context::EvalContext;
use crate::storage::View;
use crate::types::{Cell, Error, Kind, Result, Schema, check_cancel};
use sqlparser::ast::{
    BinaryOperator, Expr, Ident, SearchModifier, UnaryOperator, Value, Visit as _, Visitor,
};
use std::{cell::RefCell, collections::HashMap};

pub(crate) fn missing_index() -> Error {
    Error::new(
        20105,
        "HY000",
        "not supported: MATCH() AGAINST() function cannot be replaced by FULLTEXT INDEX and full table scan with fulltext search is not supported yet.",
    )
}

// sqlparser 0.53 represents MATCH columns as Ident rather than ObjectName.
// The marker survives the existing SQL shape round-trip; public input using it
// directly in MATCH is rejected before normalization.
const QUALIFIED_COLUMN: &str = "__mors_fulltext_qualified_v1:";

pub(crate) fn qualified_column(qualifier: &str, column: &str) -> Ident {
    Ident::with_quote(
        '`',
        format!(
            "{QUALIFIED_COLUMN}{}",
            serde_json::to_string(&(qualifier, column)).expect("identifier serialization")
        ),
    )
}

pub(crate) fn column_parts(column: &Ident) -> Option<(String, String)> {
    (column.quote_style == Some('`')).then_some(())?;
    serde_json::from_str(column.value.strip_prefix(QUALIFIED_COLUMN)?).ok()
}

pub(crate) fn internal_column_name(name: &str) -> bool {
    name.starts_with(QUALIFIED_COLUMN)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Natural,
    Boolean,
}

#[derive(Clone)]
struct Leaf {
    text: String,
    star: bool,
    position: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operator {
    Text,
    Star,
    Join,
    Plus,
    Minus,
    Less,
    Greater,
    Rankless,
    Group,
    Phrase,
}

#[derive(Clone)]
struct Pattern {
    operator: Operator,
    text: String,
    position: i32,
    index: usize,
    children: Vec<Pattern>,
    matcher: Vec<Leaf>,
}

impl Pattern {
    fn leaf(operator: Operator, text: String) -> Self {
        Self {
            operator,
            text,
            position: 0,
            index: 0,
            children: vec![],
            matcher: vec![],
        }
    }

    fn unary(operator: Operator, text: String, children: Vec<Pattern>) -> Self {
        Self {
            operator,
            text,
            position: 0,
            index: 0,
            children,
            matcher: vec![],
        }
    }
}

#[derive(Clone)]
struct Token {
    text: String,
    position: i32,
}

enum Query {
    Natural(Vec<Leaf>),
    Boolean(Vec<Pattern>),
}

struct Prepared {
    columns: Vec<usize>,
    parser: String,
    query: Query,
    nrow: u64,
    average_doc_len: f64,
    aggcnt: Vec<u64>,
    bm25: bool,
}

pub(crate) struct Statement<'a> {
    view: &'a View<'a>,
    table: Option<String>,
    schema: Option<&'a Schema>,
    cache: RefCell<HashMap<String, Prepared>>,
}

impl<'a> Statement<'a> {
    pub(crate) fn new(
        view: &'a View<'a>,
        table: Option<String>,
        schema: Option<&'a Schema>,
    ) -> Self {
        Self {
            view,
            table,
            schema,
            cache: RefCell::new(HashMap::new()),
        }
    }
}

fn invalid_search() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: Invalid input search string.  search string converted to empty pattern",
    )
}

fn mode(modifier: &Option<SearchModifier>) -> Result<Mode> {
    match modifier {
        None | Some(SearchModifier::InNaturalLanguageMode) => Ok(Mode::Natural),
        Some(SearchModifier::InBooleanMode) => Ok(Mode::Boolean),
        _ => Err(Error::unsupported(
            "FULLTEXT query expansion is not implemented",
        )),
    }
}

fn search_string(value: &Value) -> Result<&str> {
    match value {
        Value::SingleQuotedString(value) | Value::DoubleQuotedString(value) => {
            if value.is_empty() {
                Err(crate::types::bad(
                    "SQL syntax error: AGAINST('pattern') pattern is empty.",
                ))
            } else {
                Ok(value)
            }
        }
        _ => Err(Error::unsupported(
            "MATCH AGAINST requires a string literal",
        )),
    }
}

fn index_for<'a>(schema: Option<&'a Schema>, columns: &[Ident]) -> Result<&'a crate::types::Index> {
    let schema = schema.ok_or_else(missing_index)?;
    let mut indices = Vec::with_capacity(columns.len());
    for column in columns {
        let index = crate::schema::field_index(schema, &column.value)?;
        if indices.contains(&index) {
            return Err(missing_index());
        }
        indices.push(index);
    }
    schema
        .indexes
        .iter()
        .find(|index| {
            index.is_fulltext()
                && index.columns.len() == indices.len()
                && indices.iter().all(|column| index.columns.contains(column))
        })
        .ok_or_else(missing_index)
}

pub(crate) fn validate(
    columns: &[Ident],
    value: &Value,
    modifier: &Option<SearchModifier>,
    schema: Option<&Schema>,
) -> Result<Kind> {
    let search = search_string(value)?;
    let mode = mode(modifier)?;
    let index = index_for(schema, columns)?;
    validate_multi_value(index, search, mode)?;
    Ok(Kind::Float32)
}

fn validate_multi_value(index: &crate::types::Index, search: &str, mode: Mode) -> Result<()> {
    if index.parser != "json_value" || index.columns.len() <= 1 {
        return Ok(());
    }
    fn has_phrase(pattern: &Pattern) -> bool {
        pattern.operator == Operator::Phrase || pattern.children.iter().any(has_phrase)
    }
    if mode == Mode::Natural || parse_boolean(search, true)?.iter().any(has_phrase) {
        return Err(Error::unsupported(
            "multi-column json_value natural language and phrase search are not implemented",
        ));
    }
    Ok(())
}

impl crate::context::Fulltext for Statement<'_> {
    fn eval(
        &self,
        columns: &[Ident],
        value: &Value,
        modifier: &Option<SearchModifier>,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        let key = Expr::MatchAgainst {
            columns: columns.to_vec(),
            match_value: value.clone(),
            opt_search_modifier: modifier.clone(),
        }
        .to_string();
        if !self.cache.borrow().contains_key(&key) {
            let schema = self.schema.ok_or_else(missing_index)?;
            let index = index_for(Some(schema), columns)?;
            let table = self.table.as_deref().ok_or_else(missing_index)?;
            let prepared = Prepared::new(
                self.view,
                table,
                index,
                search_string(value)?,
                mode(modifier)?,
                context.fulltext_relevancy_algorithm,
                context.cancel,
            )?;
            self.cache.borrow_mut().insert(key.clone(), prepared);
        }
        let cache = self.cache.borrow();
        let prepared = cache.get(&key).expect("prepared FULLTEXT expression");
        let score = prepared
            .tokens(row, context.cancel)?
            .and_then(|tokens| prepared.score(&tokens));
        if context.fulltext_filter {
            Ok(Cell::Int(i64::from(score.is_some())))
        } else {
            Ok(score.map_or(Cell::Null, |score| Cell::Float(f64::from(score))))
        }
    }
}

// Only a complete MATCH filter over COUNT(*) can be evaluated without
// fetching individual rows. A zero score is still a match.
pub(crate) fn run_count(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    selection: &Expr,
    context: EvalContext<'_>,
) -> Result<Option<i64>> {
    let Expr::MatchAgainst {
        columns,
        match_value,
        opt_search_modifier,
    } = selection
    else {
        return Ok(None);
    };
    let index = index_for(Some(schema), columns)?;
    if !matches!(
        index.algorithm,
        crate::types::IndexAlgorithm::FulltextRun { .. }
    ) {
        return Ok(None);
    }
    let Some(documents) = postings::documents(view, table, index, context.cancel)? else {
        return Ok(None);
    };
    let mut prepared = Prepared::empty(
        index,
        search_string(match_value)?,
        mode(opt_search_modifier)?,
        context.fulltext_relevancy_algorithm,
    )?;
    prepared.load(&documents, context.cancel)?;
    let mut count = 0u64;
    for (tokens, copies) in documents.iter() {
        check_cancel(context.cancel)?;
        if prepared.score(tokens).is_some() {
            count = count
                .checked_add(copies)
                .ok_or_else(|| Error::resource("fulltext count overflow"))?;
        }
    }
    Ok(Some(
        i64::try_from(count).map_err(|_| Error::resource("fulltext count overflow"))?,
    ))
}

impl Prepared {
    #[allow(clippy::too_many_arguments)]
    fn new(
        view: &View<'_>,
        table: &str,
        index: &crate::types::Index,
        search: &str,
        mode: Mode,
        algorithm: &str,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Self> {
        let mut prepared = Self::empty(index, search, mode, algorithm)?;
        if let Some(documents) = postings::documents(view, table, index, cancel)? {
            prepared.load(&documents, cancel)?;
            return Ok(prepared);
        }
        let mut total_doc_len = 0u64;
        view.for_each_row(table, cancel, None, None, None, &mut |(_, row)| {
            check_cancel(cancel)?;
            let Some(tokens) = prepared.tokens(&row, cancel)? else {
                return Ok(true);
            };
            prepared.accumulate(&tokens, 1, &mut total_doc_len);
            Ok(true)
        })?;
        if prepared.nrow > 0 {
            prepared.average_doc_len = total_doc_len as f64 / prepared.nrow as f64;
        }
        Ok(prepared)
    }

    fn empty(
        index: &crate::types::Index,
        search: &str,
        mode: Mode,
        algorithm: &str,
    ) -> Result<Self> {
        validate_multi_value(index, search, mode)?;
        let query = match mode {
            Mode::Natural => Query::Natural(parse_natural(search)?),
            Mode::Boolean => Query::Boolean(parse_boolean(search, index.parser == "json_value")?),
        };
        let keywords = match &query {
            Query::Natural(leaves) => leaves.len(),
            Query::Boolean(patterns) => patterns.iter().map(result_count).sum(),
        };
        let bm25 = match algorithm.to_ascii_uppercase().as_str() {
            "TF-IDF" => false,
            "BM25" => true,
            _ => {
                return Err(Error::unsupported(
                    "ft_relevancy_algorithm requires TF-IDF or BM25",
                ));
            }
        };
        Ok(Self {
            columns: index.columns.clone(),
            parser: index.parser.clone(),
            query,
            nrow: 0,
            average_doc_len: 0.0,
            aggcnt: vec![0; keywords],
            bm25,
        })
    }

    fn load(
        &mut self,
        documents: &postings::Documents,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        let mut total = 0;
        for (tokens, copies) in documents.iter() {
            check_cancel(cancel)?;
            self.accumulate(tokens, copies, &mut total);
        }
        if self.nrow > 0 {
            self.average_doc_len = total as f64 / self.nrow as f64;
        }
        Ok(())
    }

    fn accumulate(&mut self, tokens: &[Token], copies: u64, total_doc_len: &mut u64) {
        if tokens.is_empty() {
            return;
        }
        self.nrow = self.nrow.saturating_add(copies);
        *total_doc_len = total_doc_len.saturating_add((tokens.len() as u64).saturating_mul(copies));
        for (index, count) in self.document_vector(tokens).into_iter().enumerate() {
            if count > 0 {
                self.aggcnt[index] = self.aggcnt[index].saturating_add(copies);
            }
        }
    }

    fn tokens(
        &self,
        row: &[Cell],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<Vec<Token>>> {
        if matches!(self.parser.as_str(), "json" | "json_value") {
            return json::column_tokens(&self.columns, row, self.parser == "json_value", cancel);
        }
        let mut content = String::new();
        for (position, &column) in self.columns.iter().enumerate() {
            if position > 0 {
                content.push('\n');
            }
            match row.get(column) {
                Some(Cell::Text(value)) => content.push_str(value),
                Some(Cell::Null) | None => return Ok(None),
                _ => return Ok(None),
            }
        }
        Ok(Some(tokenize(&content)))
    }

    fn document_vector(&self, tokens: &[Token]) -> Vec<u8> {
        match &self.query {
            Query::Natural(leaves) => {
                let count = phrase_count(leaves, tokens).min(255) as u8;
                vec![count; leaves.len()]
            }
            Query::Boolean(patterns)
                if patterns.len() == 1 && patterns[0].operator == Operator::Phrase =>
            {
                let count = u8::from(
                    phrase_count(
                        &patterns[0]
                            .children
                            .iter()
                            .map(|pattern| Leaf {
                                text: pattern.text.clone(),
                                star: false,
                                position: pattern.position,
                            })
                            .collect::<Vec<_>>(),
                        tokens,
                    ) > 0,
                );
                vec![count; result_count(&patterns[0])]
            }
            Query::Boolean(patterns) => {
                boolean_vector(patterns, tokens, self.parser == "json_value")
            }
        }
    }

    fn score(&self, tokens: &[Token]) -> Option<f32> {
        if self.nrow == 0 {
            return None;
        }
        let counts = self.document_vector(tokens);
        match &self.query {
            Query::Natural(leaves) => {
                let mut result = None;
                for (index, _) in leaves.iter().enumerate() {
                    let score = self.leaf_score(index, counts[index], tokens.len(), 1.0)?;
                    result = Some(result.map_or(score, |previous: f32| previous + score));
                }
                result
            }
            Query::Boolean(patterns) => {
                let any_plus = patterns
                    .iter()
                    .any(|pattern| matches!(pattern.operator, Operator::Plus | Operator::Join));
                let mut result = Score::Initial;
                for pattern in patterns {
                    result =
                        self.eval_pattern(pattern, &counts, tokens.len(), 1.0, result, any_plus);
                }
                result.value()
            }
        }
    }

    fn leaf_score(&self, index: usize, count: u8, doc_len: usize, weight: f32) -> Option<f32> {
        if count == 0 {
            return None;
        }
        let idf = (self.nrow as f64 / self.aggcnt[index] as f64).log10();
        let idf_sq = (idf * idf) as f32;
        let tf = f32::from(count);
        let score = if self.bm25 && self.average_doc_len != 0.0 {
            let normalized = (1.0 - 0.75 + 0.75 * (doc_len as f64 / self.average_doc_len)) as f32;
            weight * idf_sq * (tf * 2.5 / (tf + 1.5 * normalized))
        } else {
            weight * tf * idf_sq
        };
        Some(score)
    }

    fn eval_pattern(
        &self,
        pattern: &Pattern,
        counts: &[u8],
        doc_len: usize,
        weight: f32,
        result: Score,
        any_plus: bool,
    ) -> Score {
        match pattern.operator {
            Operator::Text | Operator::Star | Operator::Join => {
                let child = self
                    .leaf_score(pattern.index, counts[pattern.index], doc_len, weight)
                    .map_or(Score::Empty, Score::Value);
                match result {
                    Score::Initial if pattern.operator == Operator::Join => child,
                    Score::Initial => child,
                    _ if pattern.operator == Operator::Join => result.plus_and(child),
                    _ if any_plus => result.plus_or(child),
                    _ => result.or(child),
                }
            }
            Operator::Plus => {
                let child = self.eval_pattern(
                    &pattern.children[0],
                    counts,
                    doc_len,
                    weight,
                    Score::Initial,
                    any_plus,
                );
                if result == Score::Initial {
                    child
                } else {
                    result.plus_and(child)
                }
            }
            Operator::Minus => {
                if result == Score::Initial {
                    return Score::Empty;
                }
                let child = self.eval_pattern(
                    &pattern.children[0],
                    counts,
                    doc_len,
                    weight,
                    Score::Initial,
                    any_plus,
                );
                if child.value().is_some() {
                    Score::Empty
                } else {
                    result
                }
            }
            Operator::Less | Operator::Greater => {
                let weight = weight
                    * if pattern.operator == Operator::Less {
                        0.9
                    } else {
                        1.1
                    };
                let child = self.eval_pattern(
                    &pattern.children[0],
                    counts,
                    doc_len,
                    weight,
                    Score::Initial,
                    any_plus,
                );
                if result == Score::Initial {
                    child
                } else {
                    result.or(child)
                }
            }
            Operator::Rankless => {
                let child = self.eval_pattern(
                    &pattern.children[0],
                    counts,
                    doc_len,
                    -weight,
                    Score::Initial,
                    any_plus,
                );
                if result == Score::Initial {
                    child
                } else if any_plus {
                    result.plus_or(child)
                } else {
                    result.or(child)
                }
            }
            Operator::Group => {
                let mut group = Score::Empty;
                for child in &pattern.children {
                    let child =
                        self.eval_pattern(child, counts, doc_len, weight, Score::Initial, any_plus);
                    group = group.combine(child);
                }
                group
            }
            Operator::Phrase => {
                let mut phrase = Score::Initial;
                for child in &pattern.children {
                    let child_score =
                        self.eval_pattern(child, counts, doc_len, weight, Score::Initial, any_plus);
                    phrase = if phrase == Score::Initial {
                        child_score
                    } else {
                        phrase.plus_and(child_score)
                    };
                }
                phrase
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Score {
    Initial,
    Empty,
    Value(f32),
}

impl Score {
    fn value(self) -> Option<f32> {
        match self {
            Self::Value(value) => Some(value),
            _ => None,
        }
    }

    fn plus_and(self, argument: Self) -> Self {
        match (self, argument) {
            (Self::Initial, _) | (_, Self::Empty | Self::Initial) => Self::Empty,
            (Self::Empty, _) => Self::Empty,
            (Self::Value(left), Self::Value(right)) => Self::Value(left + right),
        }
    }

    fn plus_or(self, argument: Self) -> Self {
        match (self, argument) {
            (Self::Initial, _) => Self::Empty,
            (Self::Value(left), Self::Value(right)) => Self::Value(left + right),
            (left, _) => left,
        }
    }

    fn or(self, argument: Self) -> Self {
        match (self, argument) {
            (Self::Initial, _) => argument,
            (Self::Value(left), Self::Value(right)) => Self::Value(left + right),
            (Self::Empty, Self::Value(_)) => argument,
            (left, _) => left,
        }
    }

    fn combine(self, argument: Self) -> Self {
        match (self, argument) {
            (Self::Initial, _) => argument,
            (Self::Value(left), Self::Value(right)) => Self::Value(left.max(right)),
            (Self::Empty, Self::Value(_)) => argument,
            (left, _) => left,
        }
    }
}

fn is_breaker(ch: char) -> bool {
    if ch.is_ascii() {
        return !ch.is_ascii_alphanumeric();
    }
    ch.is_whitespace()
        || matches!(
            unicode_general_category::get_general_category(ch),
            unicode_general_category::GeneralCategory::ConnectorPunctuation
                | unicode_general_category::GeneralCategory::DashPunctuation
                | unicode_general_category::GeneralCategory::OpenPunctuation
                | unicode_general_category::GeneralCategory::ClosePunctuation
                | unicode_general_category::GeneralCategory::InitialPunctuation
                | unicode_general_category::GeneralCategory::FinalPunctuation
                | unicode_general_category::GeneralCategory::OtherPunctuation
        )
}

fn is_latin(ch: char) -> bool {
    (ch as u32) < 0x7ff
}

#[derive(Clone, Copy)]
enum TokenState {
    Breaker,
    Latin,
    Cjk,
}

fn tokenize(input: &str) -> Vec<Token> {
    if input.is_empty() {
        return vec![];
    }
    let mut output = Vec::new();
    let mut state = TokenState::Breaker;
    let mut begin = 0usize;
    for (position, ch) in input
        .char_indices()
        .chain(std::iter::once((input.len(), ' ')))
    {
        let next = match state {
            TokenState::Breaker if is_breaker(ch) => TokenState::Breaker,
            TokenState::Breaker => {
                begin = position;
                if is_latin(ch) {
                    TokenState::Latin
                } else {
                    TokenState::Cjk
                }
            }
            TokenState::Latin if is_breaker(ch) => {
                output_latin(&input[begin..position], begin, &mut output);
                begin = position;
                TokenState::Breaker
            }
            TokenState::Latin if is_latin(ch) => TokenState::Latin,
            TokenState::Latin => {
                output_latin(&input[begin..position], begin, &mut output);
                begin = position;
                TokenState::Cjk
            }
            TokenState::Cjk if is_breaker(ch) => {
                output_cjk(&input[begin..position], begin, &mut output);
                begin = position;
                TokenState::Breaker
            }
            TokenState::Cjk if is_latin(ch) => {
                output_cjk(&input[begin..position], begin, &mut output);
                begin = position;
                TokenState::Latin
            }
            TokenState::Cjk => TokenState::Cjk,
        };
        state = next;
    }
    output
}

fn output_latin(input: &str, position: usize, output: &mut Vec<Token>) {
    let mut end = input.len().min(23);
    while !input.is_char_boundary(end) {
        end -= 1;
    }
    output.push(Token {
        text: crate::schema::fold_name(&input[..end]),
        position: position as i32,
    });
}

fn output_cjk(input: &str, position: usize, output: &mut Vec<Token>) {
    let chars = input
        .char_indices()
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    for start in 0..chars.len() {
        let end = (start + 3).min(chars.len());
        let byte_end = chars.get(end).copied().unwrap_or(input.len());
        output.push(Token {
            text: input[chars[start]..byte_end].to_owned(),
            position: (position + chars[start]) as i32,
        });
    }
}

fn parse_natural(input: &str) -> Result<Vec<Leaf>> {
    if input.chars().count() < 3 {
        return Ok(vec![Leaf {
            text: input.to_owned(),
            star: true,
            position: 0,
        }]);
    }
    let tokens = tokenize(input);
    let mut leaves = Vec::new();
    let mut overlaps: Vec<Token> = Vec::new();
    let mut current_begin = 0i32;
    let mut current_end = 0i32;
    for token in tokens {
        let length = token.text.len() as i32;
        let end = token.position + length;
        if token.position >= current_begin && token.position < current_end {
            overlaps.push(token);
            continue;
        }
        current_begin = token.position;
        current_end = end;
        let mut selected = token;
        if selected.text.chars().count() < 3
            && let Some(longest) = overlaps
                .iter()
                .find(|overlap| overlap.position + overlap.text.len() as i32 == end)
        {
            selected = longest.clone();
        }
        let star = selected.text.chars().count() < 3;
        leaves.push(Leaf {
            text: selected.text,
            star,
            position: selected.position,
        });
        overlaps.clear();
    }
    if leaves.is_empty() {
        return Err(invalid_search());
    }
    Ok(leaves)
}

fn create_boolean_pattern(input: &str) -> Result<Pattern> {
    if input.is_empty() {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: pattern is empty",
        ));
    }
    let chars = input.chars().collect::<Vec<_>>();
    let first = chars[0];
    let last = *chars.last().unwrap();
    if first == '(' && last == ')' {
        let inner = chars[1..chars.len() - 1].iter().collect::<String>();
        return Ok(Pattern::unary(
            Operator::Group,
            input.to_owned(),
            parse_boolean_raw(inner.trim())?,
        ));
    }
    let operator = match first {
        '+' => Operator::Plus,
        '-' => Operator::Minus,
        '<' => Operator::Less,
        '>' => Operator::Greater,
        '~' => Operator::Rankless,
        _ if last == '*' => Operator::Star,
        _ => Operator::Text,
    };
    if matches!(operator, Operator::Text | Operator::Star) {
        return Ok(Pattern::leaf(operator, input.to_owned()));
    }
    Ok(Pattern::unary(
        operator,
        input.to_owned(),
        parse_boolean_raw(&chars[1..].iter().collect::<String>())?,
    ))
}

fn parse_phrase(input: &str) -> Result<Vec<Pattern>> {
    let mut children = Vec::new();
    let mut offset = 0usize;
    let mut space = false;
    for (position, ch) in input.char_indices() {
        if ch == ' ' {
            if space {
                continue;
            }
            let mut child = Pattern::leaf(Operator::Text, input[offset..position].to_owned());
            child.position = offset as i32;
            children.push(child);
            space = true;
        } else {
            if space {
                offset = position;
            }
            space = false;
        }
    }
    let mut child = Pattern::leaf(Operator::Text, input[offset..].to_owned());
    child.position = offset as i32;
    children.push(child);
    Ok(vec![Pattern::unary(
        Operator::Phrase,
        input.to_owned(),
        children,
    )])
}

fn parse_boolean_raw(input: &str) -> Result<Vec<Pattern>> {
    if input.starts_with('"') && input.ends_with('"') && input.len() >= 2 {
        let phrase = input[1..input.len() - 1].trim_matches(' ');
        if phrase.is_empty() {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: phrase is empty string",
            ));
        }
        return parse_phrase(phrase);
    }
    let chars = input.chars().collect::<Vec<_>>();
    let mut patterns = Vec::new();
    let mut space = false;
    let mut offset = 0usize;
    let mut end = 0usize;
    let mut bracket = 0usize;
    for (index, &ch) in chars.iter().enumerate() {
        if bracket > 0 {
            if ch == '(' {
                bracket += 1;
                continue;
            }
            if ch != ')' {
                if index == chars.len() - 1 {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: no close bracket found",
                    ));
                }
            } else {
                bracket -= 1;
                if bracket == 0 {
                    end = index;
                    patterns.push(create_boolean_pattern(
                        &chars[offset..=end].iter().collect::<String>(),
                    )?);
                    space = true;
                }
            }
            continue;
        }
        if !space {
            if ch == ' ' {
                space = true;
                patterns.push(create_boolean_pattern(
                    &chars[offset..=end].iter().collect::<String>(),
                )?);
            } else if ch == '(' {
                if index == chars.len() - 1 {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: no close bracket found",
                    ));
                }
                bracket += 1;
                end = index;
            } else {
                end = index;
                if index == chars.len() - 1 {
                    patterns.push(create_boolean_pattern(
                        &chars[offset..=end].iter().collect::<String>(),
                    )?);
                }
            }
            continue;
        }
        if ch == ' ' {
            continue;
        }
        space = false;
        offset = index;
        end = index;
        if ch == '(' {
            if index == chars.len() - 1 {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: no close bracket found",
                ));
            }
            bracket += 1;
        }
    }
    Ok(patterns)
}

fn validate_pattern(pattern: &Pattern) -> Result<()> {
    let invalid = |message: &str| Error::new(20101, "HY000", format!("internal error: {message}"));
    match pattern.operator {
        Operator::Plus | Operator::Minus => {
            if pattern.children.len() != 1 {
                return Err(invalid("+/- must have single child with value"));
            }
            if pattern.children.iter().any(|child| {
                matches!(
                    child.operator,
                    Operator::Plus | Operator::Minus | Operator::Phrase
                )
            }) {
                return Err(invalid("double +/- operator"));
            }
        }
        Operator::Text | Operator::Star | Operator::Join => {}
        Operator::Phrase => {
            if pattern
                .children
                .iter()
                .any(|child| child.operator != Operator::Text)
            {
                return Err(invalid("PHRASE can only have text Pattern"));
            }
        }
        Operator::Group => {
            if pattern.children.is_empty() {
                return Err(invalid("sub-query is empty"));
            }
            if pattern.children.iter().any(|child| {
                matches!(
                    child.operator,
                    Operator::Plus | Operator::Minus | Operator::Phrase
                )
            }) {
                return Err(invalid("sub-query cannot have +/-/phrase operator"));
            }
        }
        _ => {
            if pattern.children.len() != 1 {
                return Err(invalid("operator must have single child only"));
            }
            if !matches!(
                pattern.children[0].operator,
                Operator::Group | Operator::Text | Operator::Star
            ) {
                return Err(invalid("double operator"));
            }
        }
    }
    for child in &pattern.children {
        validate_pattern(child)?;
    }
    Ok(())
}

fn assign_indices(pattern: &mut Pattern, index: &mut usize) {
    if matches!(
        pattern.operator,
        Operator::Text | Operator::Star | Operator::Join
    ) {
        pattern.index = *index;
        *index += 1;
        return;
    }
    for child in &mut pattern.children {
        assign_indices(child, index);
    }
}

fn prepare_matchers(pattern: &mut Pattern, value_only: bool) -> Result<()> {
    match pattern.operator {
        Operator::Text => {
            pattern.matcher = if value_only {
                vec![Leaf {
                    text: pattern.text.clone(),
                    star: false,
                    position: 0,
                }]
            } else {
                parse_natural(&pattern.text)?
            }
        }
        Operator::Phrase => return Ok(()),
        _ => {
            for child in &mut pattern.children {
                prepare_matchers(child, value_only)?;
            }
        }
    }
    Ok(())
}

fn parse_boolean(input: &str, value_only: bool) -> Result<Vec<Pattern>> {
    let parsed = parse_boolean_raw(&crate::schema::fold_name(input))?;
    for pattern in &parsed {
        validate_pattern(pattern)?;
    }
    let plus = parsed
        .iter()
        .enumerate()
        .filter(|(_, pattern)| pattern.operator == Operator::Plus)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let values = parsed
        .iter()
        .enumerate()
        .filter(|(_, pattern)| !matches!(pattern.operator, Operator::Plus | Operator::Minus))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let minus = parsed
        .iter()
        .enumerate()
        .filter(|(_, pattern)| pattern.operator == Operator::Minus)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mandatory = plus
        .iter()
        .copied()
        .filter(|&index| {
            parsed[index].children.len() == 1
                && matches!(
                    parsed[index].children[0].operator,
                    Operator::Text | Operator::Star
                )
        })
        .collect::<Vec<_>>();
    let ordered = plus
        .into_iter()
        .chain(values)
        .chain(minus)
        .collect::<Vec<_>>();
    let mut patterns = Vec::new();
    if mandatory.len() > 1 {
        patterns.push(Pattern::unary(
            Operator::Join,
            String::new(),
            mandatory
                .iter()
                .map(|&index| parsed[index].clone())
                .collect(),
        ));
    }
    for index in ordered {
        if mandatory.len() > 1 && mandatory.contains(&index) {
            continue;
        }
        patterns.push(parsed[index].clone());
    }
    let mut index = 0usize;
    for pattern in &mut patterns {
        assign_indices(pattern, &mut index);
        prepare_matchers(pattern, value_only)?;
    }
    Ok(patterns)
}

fn result_count(pattern: &Pattern) -> usize {
    if matches!(
        pattern.operator,
        Operator::Text | Operator::Star | Operator::Join
    ) {
        return 1;
    }
    pattern.children.iter().map(result_count).sum()
}

fn leaves<'a>(pattern: &'a Pattern, output: &mut Vec<&'a Pattern>) {
    if matches!(pattern.operator, Operator::Text | Operator::Star) {
        output.push(pattern);
    } else {
        for child in &pattern.children {
            leaves(child, output);
        }
    }
}

fn matching_tokens(leaf: &Leaf, token: &Token) -> bool {
    if leaf.star {
        token.text.starts_with(&leaf.text)
    } else {
        token.text == leaf.text
    }
}

fn phrase_count(leaves: &[Leaf], tokens: &[Token]) -> usize {
    let Some(first) = leaves.first() else {
        return 0;
    };
    if leaves.len() == 1 {
        return tokens
            .iter()
            .filter(|token| matching_tokens(first, token))
            .count();
    }
    let base = first.position;
    let mut anchors: HashMap<i32, usize> = HashMap::new();
    for leaf in leaves {
        let offset = leaf.position - base;
        for token in tokens.iter().filter(|token| matching_tokens(leaf, token)) {
            *anchors.entry(token.position - offset).or_default() += 1;
        }
    }
    anchors
        .values()
        .filter(|&&count| count == leaves.len())
        .count()
}

fn raw_count(pattern: &Pattern, tokens: &[Token], value_only: bool) -> u64 {
    match pattern.operator {
        Operator::Text => {
            let count = phrase_count(&pattern.matcher, tokens) as u64;
            if value_only {
                count
            } else {
                u64::from(count > 0)
            }
        }
        Operator::Star => tokens
            .iter()
            .filter(|token| {
                token
                    .text
                    .starts_with(pattern.text.strip_suffix('*').unwrap_or(&pattern.text))
            })
            .count() as u64,
        _ => 0,
    }
}

fn add_count(counts: &mut [u8], index: usize, count: u64) {
    counts[index] = counts[index].saturating_add(count.min(255) as u8);
}

fn emit_boolean(
    pattern: &Pattern,
    tokens: &[Token],
    bases: Option<&[u64]>,
    counts: &mut [u8],
    value_only: bool,
) {
    let mut found = Vec::new();
    leaves(pattern, &mut found);
    for leaf in found {
        let raw = raw_count(leaf, tokens, value_only);
        if let Some(bases) = bases {
            let count = bases.iter().fold(0u64, |sum, base| {
                sum.saturating_add(base.saturating_mul(raw))
            });
            add_count(counts, leaf.index, count);
        } else {
            add_count(counts, leaf.index, raw);
        }
    }
}

fn boolean_vector(patterns: &[Pattern], tokens: &[Token], value_only: bool) -> Vec<u8> {
    let mut counts = vec![0; patterns.iter().map(result_count).sum()];
    let Some(first) = patterns.first() else {
        return counts;
    };
    match first.operator {
        Operator::Join => {
            let mut required = Vec::new();
            leaves(first, &mut required);
            let base = required.iter().fold(1u64, |product, leaf| {
                product.saturating_mul(raw_count(leaf, tokens, value_only))
            });
            add_count(&mut counts, first.index, base);
            for pattern in &patterns[1..] {
                emit_boolean(pattern, tokens, Some(&[base]), &mut counts, value_only);
            }
        }
        Operator::Plus => {
            let mut required = Vec::new();
            leaves(first, &mut required);
            let bases = required
                .iter()
                .map(|leaf| raw_count(leaf, tokens, value_only))
                .collect::<Vec<_>>();
            for (leaf, base) in required.into_iter().zip(&bases) {
                add_count(&mut counts, leaf.index, *base);
            }
            for pattern in &patterns[1..] {
                emit_boolean(pattern, tokens, Some(&bases), &mut counts, value_only);
            }
        }
        _ => {
            for pattern in patterns {
                emit_boolean(pattern, tokens, None, &mut counts, value_only);
            }
        }
    }
    counts
}

pub(crate) fn is_projection(expr: &Expr) -> bool {
    match expr {
        Expr::Nested(inner) => is_projection(inner),
        Expr::MatchAgainst { .. } => true,
        _ => false,
    }
}

pub(crate) fn contains(expr: &Expr) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> std::ops::ControlFlow<()> {
            if matches!(expr, Expr::MatchAgainst { .. }) {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }
    }
    expr.visit(&mut Find).is_break()
}

pub(crate) fn needed(query: &sqlparser::ast::Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> std::ops::ControlFlow<Self::Break> {
            if matches!(expr, Expr::MatchAgainst { .. }) {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find).is_break()
}

// Filter evaluation treats a bare MATCH as document membership (including
// zero-score matches). A scalar comparison needs the score instead, so do
// not silently evaluate that unsupported shape as a boolean.
pub(crate) fn validate_join_filter(expr: &Expr) -> Result<()> {
    match expr {
        Expr::Nested(inner) => validate_join_filter(inner),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And | BinaryOperator::Or,
            right,
        } => {
            validate_join_filter(left)?;
            validate_join_filter(right)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => validate_join_filter(expr),
        Expr::MatchAgainst { .. } => Ok(()),
        _ if contains(expr) => Err(Error::unsupported(
            "MATCH scalar expressions in JOIN filters are not implemented",
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_tokenizer_preserves_mo_positions_and_short_cjk_suffixes() {
        let tokens = tokenize("Color is 遠東兒童中文");
        assert_eq!(
            tokens
                .iter()
                .map(|token| (token.text.as_str(), token.position))
                .collect::<Vec<_>>(),
            vec![
                ("color", 0),
                ("is", 6),
                ("遠東兒", 9),
                ("東兒童", 12),
                ("兒童中", 15),
                ("童中文", 18),
                ("中文", 21),
                ("文", 24)
            ]
        );
        assert_eq!(
            tokenize("遠東")
                .iter()
                .map(|token| token.text.as_str())
                .collect::<Vec<_>>(),
            vec!["遠東", "東"]
        );
    }

    #[test]
    fn natural_language_uses_non_overlapping_phrase_terms() {
        let leaves = parse_natural("遠東兒童中文").unwrap();
        assert_eq!(
            leaves
                .iter()
                .map(|leaf| (leaf.text.as_str(), leaf.position))
                .collect::<Vec<_>>(),
            vec![("遠東兒", 0), ("童中文", 9)]
        );
        let tokens = tokenize("遠東兒童中文\n遠東兒童中文");
        assert_eq!(phrase_count(&leaves, &tokens), 2);
    }
}
