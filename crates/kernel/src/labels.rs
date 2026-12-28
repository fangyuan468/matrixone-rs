//! MatrixOne's automatic SELECT headings, independently of expression evaluation.
use sqlparser::ast::*;

/// MO's appendSelectList strips outer parentheses before calling tree.String.
pub(crate) fn expression(expr: &Expr) -> String {
    format(crate::bind::unparenthesized(expr))
}

/// Preparation binds parameters to NULL for type inference, after MO has
/// already generated headings from the original ParamExpr nodes.
pub(crate) fn preserve_parameter_headings(statement: &mut Statement) {
    use std::ops::ControlFlow;

    struct Parameter(bool);
    impl Visitor for Parameter {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(
                expr,
                Expr::Value(Value::Placeholder(_))
                    | Expr::MatchAgainst {
                        match_value: Value::Placeholder(_),
                        ..
                    }
            ) {
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }

    struct Preserve;
    impl VisitorMut for Preserve {
        type Break = ();

        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
            let SetExpr::Select(select) = query.body.as_mut() else {
                return ControlFlow::Continue(());
            };
            for item in &mut select.projection {
                let SelectItem::UnnamedExpr(expr) = item else {
                    continue;
                };
                let mut parameter = Parameter(false);
                let _ = Visit::visit(&*expr, &mut parameter);
                if parameter.0 {
                    let alias = Ident::with_quote('`', expression(expr));
                    *item = SelectItem::ExprWithAlias {
                        expr: expr.clone(),
                        alias,
                    };
                }
            }
            ControlFlow::Continue(())
        }
    }

    let _ = statement.visit(&mut Preserve);
}

fn format(expr: &Expr) -> String {
    match expr {
        Expr::Identifier(name) => name.value.clone(),
        Expr::CompoundIdentifier(parts) => parts
            .iter()
            .map(|part| part.value.as_str())
            .collect::<Vec<_>>()
            .join("."),
        Expr::Value(value) => literal(value),
        Expr::Nested(inner) => format!("({})", format(inner)),
        Expr::Tuple(values) => format!("({})", join(values)),
        Expr::UnaryOp { op, expr } => {
            let separator = if matches!(expr.as_ref(), Expr::UnaryOp { .. }) {
                " "
            } else {
                ""
            };
            match op {
                UnaryOperator::Not => format!("not {}", format(expr)),
                UnaryOperator::Plus => format!("+{separator}{}", format(expr)),
                UnaryOperator::Minus => format!("-{separator}{}", format(expr)),
                UnaryOperator::PGBitwiseNot => format!("~{separator}{}", format(expr)),
                UnaryOperator::BangNot => format!("!{separator}{}", format(expr)),
                _ => expr.to_string(),
            }
        }
        Expr::BinaryOp { left, op, right } => {
            format!("{} {} {}", format(left), binary(op), format(right))
        }
        Expr::Like {
            negated,
            any,
            expr,
            pattern,
            escape_char,
        } => like(
            *negated,
            *any,
            "like",
            expr,
            pattern,
            escape_char.as_deref(),
        ),
        Expr::ILike {
            negated,
            any,
            expr,
            pattern,
            escape_char,
        } => like(
            *negated,
            *any,
            "ilike",
            expr,
            pattern,
            escape_char.as_deref(),
        ),
        Expr::RLike {
            negated,
            expr,
            pattern,
            regexp,
        } => format!(
            "{} {}{} {}",
            format(expr),
            if *negated { "not " } else { "" },
            if *regexp { "regexp" } else { "rlike" },
            format(pattern)
        ),
        Expr::Between {
            expr,
            negated,
            low,
            high,
        } => format!(
            "{} {}between {} and {}",
            format(expr),
            if *negated { "not " } else { "" },
            format(low),
            format(high)
        ),
        Expr::InList {
            expr,
            list,
            negated,
        } => format!(
            "{} {}in ({})",
            format(expr),
            if *negated { "not " } else { "" },
            join(list)
        ),
        Expr::InSubquery {
            expr,
            subquery,
            negated,
        } => format!(
            "{} {}in {}",
            format(expr),
            if *negated { "not " } else { "" },
            subquery_label(subquery)
        ),
        Expr::AnyOp {
            left,
            compare_op,
            right,
            is_some,
        } => quantified(
            left,
            compare_op,
            right,
            if *is_some { "some" } else { "any" },
        ),
        Expr::AllOp {
            left,
            compare_op,
            right,
        } => quantified(left, compare_op, right, "all"),
        Expr::IsNull(value) => postfix(value, "is null"),
        Expr::IsNotNull(value) => postfix(value, "is not null"),
        Expr::IsTrue(value) => postfix(value, "is true"),
        Expr::IsNotTrue(value) => postfix(value, "is not true"),
        Expr::IsFalse(value) => postfix(value, "is false"),
        Expr::IsNotFalse(value) => postfix(value, "is not false"),
        Expr::IsUnknown(value) => postfix(value, "is unknown"),
        Expr::IsNotUnknown(value) => postfix(value, "is not unknown"),
        Expr::IsDistinctFrom(left, right) => {
            format!("{} is distinct from {}", format(left), format(right))
        }
        Expr::IsNotDistinctFrom(left, right) => {
            format!("{} is not distinct from {}", format(left), format(right))
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            let mut result = "case".to_string();
            if let Some(operand) = operand {
                result.push(' ');
                result.push_str(&format(operand));
            }
            for (condition, value) in conditions.iter().zip(results) {
                result.push_str(&format!(
                    " when {} then {}",
                    format(condition),
                    format(value)
                ));
            }
            if let Some(value) = else_result {
                result.push_str(&format!(" else {}", format(value)));
            }
            result.push_str(" end");
            result
        }
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => format!("cast({} as {})", format(expr), data_type_label(data_type)),
        Expr::TypedString { data_type, value } => {
            let name = if *data_type == DataType::Binary(None) {
                Some("BINARY")
            } else {
                crate::temporal_conversion::typed_name(data_type)
            };
            name.map_or_else(|| expr.to_string(), |name| format!("{name}({value})"))
        }
        Expr::MatchAgainst {
            columns,
            match_value,
            opt_search_modifier,
        } => {
            let pattern = match match_value {
                Value::SingleQuotedString(pattern) | Value::DoubleQuotedString(pattern) => {
                    pattern.clone()
                }
                _ => match_value.to_string(),
            };
            let modifier = opt_search_modifier
                .as_ref()
                .map(|modifier| format!(" {modifier}"))
                .unwrap_or_default();
            format!(
                "MATCH ({}) AGAINST ({pattern}{modifier})",
                columns
                    .iter()
                    .map(
                        |column| crate::schema::fulltext_column_parts(column).map_or_else(
                            || column.to_string(),
                            |(qualifier, name)| format!("{qualifier}.{name}")
                        )
                    )
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Expr::Function(function) => function_label(function).unwrap_or_else(|| expr.to_string()),
        Expr::Extract { field, expr, .. } => format!(
            "extract({}, {})",
            field.to_string().to_ascii_lowercase(),
            format(expr)
        ),
        Expr::Collate { expr, collation } => {
            format!("{} collate {}", format(expr), object_name(collation))
        }
        Expr::Ceil { expr, field } => rounding("CEIL", expr, field),
        Expr::Floor { expr, field } => rounding("FLOOR", expr, field),
        Expr::Trim {
            expr,
            trim_where,
            trim_what,
            trim_characters: None,
        } => format!(
            "trim({}{}{})",
            trim_where.as_ref().map_or(String::new(), |where_| format!(
                "{} ",
                where_.to_string().to_ascii_lowercase()
            )),
            trim_what
                .as_ref()
                .map_or(String::new(), |what| format!("{} from ", format(what))),
            format(expr)
        ),
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            let mut args = vec![format(expr)];
            args.extend(substring_from.as_deref().map(format));
            args.extend(substring_for.as_deref().map(format));
            format!("substring({})", args.join(", "))
        }
        Expr::Subquery(query) => subquery_label(query),
        Expr::Exists { subquery, negated } => format!(
            "{}exists {}",
            if *negated { "not " } else { "" },
            subquery_label(subquery)
        ),
        _ => expr.to_string(),
    }
}

fn postfix(value: &Expr, operator: &str) -> String {
    format!("{} {operator}", format(value))
}

fn like(
    negated: bool,
    any: bool,
    operator: &str,
    value: &Expr,
    pattern: &Expr,
    escape: Option<&str>,
) -> String {
    format!(
        "{} {}{any}{operator} {}{escape}",
        format(value),
        if negated { "not " } else { "" },
        format(pattern),
        any = if any { "any " } else { "" },
        escape = escape.map_or(String::new(), |escape| format!(" escape {escape}"))
    )
}

fn quantified(left: &Expr, op: &BinaryOperator, right: &Expr, quantifier: &str) -> String {
    let right = if matches!(right, Expr::Subquery(_)) {
        format(right)
    } else {
        format!("({})", format(right))
    };
    format!("{} {} {quantifier} {right}", format(left), binary(op))
}

fn binary(op: &BinaryOperator) -> String {
    match op {
        BinaryOperator::NotEq => "!=".into(),
        BinaryOperator::MyIntegerDivide => "div".into(),
        _ => op.to_string().to_ascii_lowercase(),
    }
}

fn literal(value: &Value) -> String {
    match value {
        Value::Number(number, long) => format!("{number}{}", if *long { "L" } else { "" }),
        Value::SingleQuotedString(value)
        | Value::DoubleQuotedString(value)
        | Value::EscapedStringLiteral(value)
        | Value::NationalStringLiteral(value) => escaped(value),
        Value::Boolean(value) => value.to_string(),
        Value::Null => "null".into(),
        Value::SingleQuotedByteStringLiteral(bits) | Value::DoubleQuotedByteStringLiteral(bits) => {
            format!("0b{bits}")
        }
        Value::HexStringLiteral(hex) => format!("0x{hex}"),
        _ => value.to_string(),
    }
}

fn escaped(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if matches!(chars.peek(), Some('_' | '%')) => result.push('\\'),
            '\\' => result.push_str(r"\\"),
            '\n' => result.push_str(r"\n"),
            '\0' => result.push_str(r"\0"),
            '\r' => result.push_str(r"\r"),
            '\u{8}' => result.push_str(r"\b"),
            '\u{1a}' => result.push_str(r"\Z"),
            '\t' => result.push_str(r"\t"),
            _ => result.push(ch),
        }
    }
    result
}

fn join(values: &[Expr]) -> String {
    values.iter().map(format).collect::<Vec<_>>().join(", ")
}

fn data_type_label(data_type: &DataType) -> String {
    match data_type {
        DataType::Char(None) => "varchar".into(),
        DataType::Decimal(ExactNumberInfo::None)
        | DataType::Numeric(ExactNumberInfo::None)
        | DataType::Dec(ExactNumberInfo::None) => "decimal(38)".into(),
        _ => {
            let name = data_type
                .to_string()
                .to_ascii_lowercase()
                .replace(',', ", ");
            match name.as_str() {
                "signed integer" => "integer".into(),
                "signed int" => "int".into(),
                "unsigned integer" => "integer unsigned".into(),
                "unsigned int" => "int unsigned".into(),
                _ => name,
            }
        }
    }
}

fn function_label(function: &Function) -> Option<String> {
    let FunctionArguments::List(arguments) = &function.args else {
        return None;
    };
    let name = object_name(&function.name);
    let mut args = arguments
        .args
        .iter()
        .map(|arg| match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(format(expr)),
            FunctionArg::Unnamed(FunctionArgExpr::Wildcard) => Some("*".into()),
            FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(name)) => {
                Some(format!("{name}.*"))
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let duplicate = match arguments.duplicate_treatment {
        Some(DuplicateTreatment::Distinct) => "distinct ",
        Some(DuplicateTreatment::All) => "all ",
        None => "",
    };
    if name.eq_ignore_ascii_case("group_concat") {
        let separator = match arguments.clauses.as_slice() {
            [] => ",",
            [FunctionArgumentClause::Separator(Value::SingleQuotedString(value))] => value,
            _ => return None,
        };
        args.push(separator.to_owned());
    } else if name.eq_ignore_ascii_case("serial_extract") && args.len() == 3 {
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Cast { data_type, .. })) =
            &arguments.args[2]
        else {
            return None;
        };
        return Some(format!(
            "{name}({}, {} as {})",
            args[0],
            args[1],
            data_type_label(data_type)
        ));
    } else if !arguments.clauses.is_empty() {
        return None;
    }
    Some(format!("{name}({duplicate}{})", args.join(", ")))
}

fn object_name(name: &ObjectName) -> String {
    name.0
        .iter()
        .map(|part| part.value.as_str())
        .collect::<Vec<_>>()
        .join(".")
}

fn rounding(name: &str, expr: &Expr, field: &CeilFloorKind) -> String {
    match field {
        CeilFloorKind::DateTimeField(DateTimeField::NoDateTime) => {
            format!("{name}({})", format(expr))
        }
        CeilFloorKind::DateTimeField(field) => format!(
            "{name}({} to {})",
            format(expr),
            field.to_string().to_ascii_lowercase()
        ),
        CeilFloorKind::Scale(value) => format!("{name}({}, {})", format(expr), literal(value)),
    }
}

fn subquery_label(query: &Query) -> String {
    use sqlparser::{
        dialect::GenericDialect,
        keywords::Keyword,
        tokenizer::{Token, Tokenizer},
    };
    let sql = query.to_string();
    let Ok(tokens) = Tokenizer::new(&GenericDialect {}, &sql).tokenize() else {
        return format!("({sql})");
    };
    let body = tokens
        .into_iter()
        .map(|token| match token {
            Token::Word(word)
                if word.quote_style.is_none() && word.keyword != Keyword::NoKeyword =>
            {
                word.value.to_ascii_lowercase()
            }
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value,
            token => token.to_string(),
        })
        .collect::<String>();
    format!("({body})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_unary_operators_remain_unambiguous() {
        let expr = Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: Box::new(Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr: Box::new(Expr::Value(Value::Number("1".into(), false))),
            }),
        };

        assert_eq!(expression(&expr), "- -1");
    }
}
