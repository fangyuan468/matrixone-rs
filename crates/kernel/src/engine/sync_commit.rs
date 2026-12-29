//! Single-node mo_ctl barriers over synchronously committed RocksDB state.
use super::*;
use crate::kv::ReadableTable;
use crate::storage::{CATALOG, View};
use crate::types::Schema;
use sqlparser::ast::{
    CastKind, DataType, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments, Ident,
    ObjectName, Query, SelectItem, SetExpr, TableFactor, Value, Visit, Visitor,
};
use std::ops::ControlFlow;

fn constant_string(expr: &Expr) -> Result<&str> {
    match expr {
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            Ok(value.as_str())
        }
        Expr::Value(Value::Null) => Ok(""),
        _ => Err(Error::unsupported(
            "mo_ctl requires constant string arguments",
        )),
    }
}

fn invalid_input(message: impl Into<String>) -> Error {
    Error::new(20301, "HY000", message)
}

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(20105, "HY000", format!("not supported: {}", message.into()))
}

#[derive(Debug, PartialEq, Eq)]
enum FlushTarget {
    Id(u64),
    Relation { database: String, table: String },
}

fn account_id(value: &str) -> Result<u32> {
    fn underscore_ok(value: &str) -> bool {
        let bytes = value.as_bytes();
        let (mut index, mut saw_digit, hex) = if bytes.len() >= 2
            && bytes[0] == b'0'
            && matches!(bytes[1].to_ascii_lowercase(), b'b' | b'o' | b'x')
        {
            (2, true, bytes[1].eq_ignore_ascii_case(&b'x'))
        } else {
            (0, false, false)
        };
        let mut saw_underscore = false;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte.is_ascii_digit() || (hex && (b'a'..=b'f').contains(&byte.to_ascii_lowercase()))
            {
                saw_digit = true;
                saw_underscore = false;
            } else if byte == b'_' {
                if !saw_digit || saw_underscore {
                    return false;
                }
                saw_underscore = true;
            } else {
                if saw_underscore {
                    return false;
                }
                saw_digit = false;
            }
            index += 1;
        }
        !saw_underscore
    }

    let invalid = || invalid_input("handleFlush: invalid account id");
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return Err(invalid());
    }
    let (digits, radix) = if bytes[0] == b'0' {
        if bytes.len() >= 3 {
            match bytes[1].to_ascii_lowercase() {
                b'b' => (&value[2..], 2),
                b'o' => (&value[2..], 8),
                b'x' => (&value[2..], 16),
                _ => (&value[1..], 8),
            }
        } else {
            (&value[1..], 8)
        }
    } else {
        (value, 10)
    };
    let mut result = 0_u32;
    let mut underscores = false;
    for byte in digits.bytes() {
        if byte == b'_' {
            underscores = true;
            continue;
        }
        let digit = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'a'..=b'z' | b'A'..=b'Z' => u32::from(byte.to_ascii_lowercase() - b'a') + 10,
            _ => return Err(invalid()),
        };
        if digit >= radix {
            return Err(invalid());
        }
        result = result
            .checked_mul(radix)
            .and_then(|value| value.checked_add(digit))
            .ok_or_else(invalid)?;
    }
    if underscores && !underscore_ok(value) {
        return Err(invalid());
    }
    Ok(result)
}

fn flush_target(parameter: &str) -> Result<(FlushTarget, Option<u32>)> {
    let parameters = parameter.split('.').collect::<Vec<_>>();
    if parameters.is_empty() || parameters.len() > 3 {
        return Err(invalid_input(
            "handleFlush: expected \"TableId\" or \"DbName.TableName[.AccountId]\" ",
        ));
    }
    if let [id] = parameters.as_slice() {
        let invalid = || invalid_input("handleFlush: table id parse fail");
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        return id
            .parse::<u64>()
            .map(|id| (FlushTarget::Id(id), None))
            .map_err(|_| invalid());
    }
    let account = if parameters.len() == 3 {
        Some(account_id(parameters[2])?)
    } else {
        None
    };
    Ok((
        FlushTarget::Relation {
            database: parameters[0].to_owned(),
            table: parameters[1].to_owned(),
        },
        account,
    ))
}

fn schema_by_id(view: &View<'_>, id: u64, cancel: &AtomicBool) -> Result<Schema> {
    fn scan(
        table: &impl ReadableTable<&'static str, &'static [u8]>,
        id: u64,
        cancel: &AtomicBool,
    ) -> Result<Option<Schema>> {
        for entry in table.iter().map_err(storage)? {
            check_cancel(cancel)?;
            let (_, value) = entry.map_err(storage)?;
            let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
            if schema.id == Some(id) {
                return Ok(Some(schema));
            }
        }
        Ok(None)
    }
    let schema = match view {
        View::Read(tx, _, _) => scan(&tx.open_table(CATALOG).map_err(storage)?, id, cancel)?,
        View::Write(tx, _, _) => scan(&tx.open_table(CATALOG).map_err(storage)?, id, cancel)?,
    };
    schema.ok_or_else(|| Error::new(1146, "42S02", format!("no such table {id}")))
}

fn resolve_flush(
    view: &View<'_>,
    target: &FlushTarget,
    account: Option<u32>,
    current_tenant: u64,
    cancel: &AtomicBool,
) -> Result<()> {
    match target {
        FlushTarget::Id(id) => {
            if account.is_some() {
                return Err(invalid_input("handleFlush: invalid account id"));
            }
            schema_by_id(view, *id, cancel).map(|_| ())
        }
        FlushTarget::Relation { database, table } => {
            let tenant = account.map_or(current_tenant, u64::from);
            let name = crate::schema::table_name(
                &ObjectName(vec![Ident::new(database), Ident::new(table)]),
                "",
            )?;
            let target = match view {
                View::Read(tx, _, _) => View::Read(tx, tenant, None),
                View::Write(tx, _, _) => View::Write(tx, tenant, None),
            };
            target.check_tenant()?;
            let _access = target.column_access();
            target.schema(&name).map(|_| ())
        }
    }
}

// Go time.ParseDuration units and integer bounds. The local barrier has no
// asynchronous flush to wait for, but retains the public parameter semantics.
fn validate_duration(value: &str) -> Result<()> {
    if value.is_empty() {
        return Ok(());
    }

    fn leading_int(input: &str) -> Option<(u64, &str)> {
        let mut value = 0_u64;
        let mut index = 0;
        for byte in input.bytes() {
            if !byte.is_ascii_digit() {
                break;
            }
            if value > (1_u64 << 63) / 10 {
                return None;
            }
            value = value * 10 + u64::from(byte - b'0');
            if value > 1_u64 << 63 {
                return None;
            }
            index += 1;
        }
        Some((value, &input[index..]))
    }

    fn leading_fraction(input: &str) -> (u64, f64, &str) {
        let mut value = 0_u64;
        let mut scale = 1_f64;
        let mut index = 0;
        let mut overflow = false;
        for byte in input.bytes() {
            if !byte.is_ascii_digit() {
                break;
            }
            index += 1;
            if overflow {
                continue;
            }
            if value > ((1_u64 << 63) - 1) / 10 {
                overflow = true;
                continue;
            }
            let next = value * 10 + u64::from(byte - b'0');
            if next > 1_u64 << 63 {
                overflow = true;
                continue;
            }
            value = next;
            scale *= 10_f64;
        }
        (value, scale, &input[index..])
    }

    let invalid = || invalid_input(format!("time: invalid duration {value:?}"));
    let mut input = value;
    let negative = if let Some(rest) = input.strip_prefix('-') {
        input = rest;
        true
    } else {
        if let Some(rest) = input.strip_prefix('+') {
            input = rest;
        }
        false
    };
    if input == "0" {
        return Ok(());
    }
    if input.is_empty() {
        return Err(invalid());
    }
    let mut total = 0_u64;
    while !input.is_empty() {
        let first = input.as_bytes()[0];
        if first != b'.' && !first.is_ascii_digit() {
            return Err(invalid());
        }
        let before = input.len();
        let (mut integer, rest) = leading_int(input).ok_or_else(invalid)?;
        input = rest;
        let prefixed = input.len() != before;
        let mut fraction = 0_u64;
        let mut scale = 1_f64;
        let mut postfixed = false;
        if let Some(rest) = input.strip_prefix('.') {
            let before = rest.len();
            (fraction, scale, input) = leading_fraction(rest);
            postfixed = input.len() != before;
        }
        if !prefixed && !postfixed {
            return Err(invalid());
        }
        let bytes = input.as_bytes();
        let mut end = 0;
        while end < bytes.len() && !bytes[end].is_ascii_digit() && bytes[end] != b'.' {
            end += 1;
        }
        if end == 0 {
            return Err(invalid_input(format!(
                "time: missing unit in duration {value:?}"
            )));
        }
        let unit_name = &input[..end];
        let unit = match unit_name {
            "ns" => 1_u64,
            "us" | "µs" | "μs" => 1_000_u64,
            "ms" => 1_000_000_u64,
            "s" => 1_000_000_000_u64,
            "m" => 60_000_000_000_u64,
            "h" => 3_600_000_000_000_u64,
            _ => {
                return Err(invalid_input(format!(
                    "time: unknown unit {unit_name:?} in duration {value:?}"
                )));
            }
        };
        input = &input[end..];
        if integer > (1_u64 << 63) / unit {
            return Err(invalid());
        }
        integer *= unit;
        if fraction > 0 {
            integer += (fraction as f64 * (unit as f64 / scale)) as u64;
            if integer > 1_u64 << 63 {
                return Err(invalid());
            }
        }
        total = total.wrapping_add(integer);
        if total > 1_u64 << 63 {
            return Err(invalid());
        }
    }
    if !negative && total > i64::MAX as u64 {
        return Err(invalid());
    }
    Ok(())
}

fn committed_barrier(session: &Session) -> Result<()> {
    check_cancel(&session.cancel)?;
    // Every write transaction uses Immediate durability. A fresh snapshot is
    // therefore the local equivalent of waiting for the current committed TN
    // timestamp; it neither commits nor exposes the caller's active write txn.
    let snapshot = session.engine.db.begin_read().map_err(storage)?;
    {
        let format = snapshot.open_table(FORMAT).map_err(storage)?;
        if format.get("version").map_err(storage)?.is_none() {
            return Err(storage("missing storage format"));
        }
    }
    snapshot.close().map_err(storage)?;
    check_cancel(&session.cancel)
}

fn ok_result(method: &str) -> Result<Cell> {
    let result = serde_json::json!({
        "method": method,
        "result": [{"returnStr": "OK"}]
    });
    Ok(Cell::Text(format!(
        "{}\n",
        serde_json::to_string_pretty(&result).map_err(storage)?
    )))
}

fn control_args(function: &Function) -> Result<[&Expr; 3]> {
    let args = crate::bind::args(function)?;
    if args.len() != 3 {
        return Err(Error::unsupported("mo_ctl requires three arguments"));
    }
    Ok([args[0], args[1], args[2]])
}

fn is_control(function: &Function) -> bool {
    matches!(function.name.0.as_slice(), [name] if name.value.eq_ignore_ascii_case("mo_ctl"))
}

fn is_snapshot_command(function: &Function) -> bool {
    is_control(function)
        && matches!(&function.args, FunctionArguments::List(args)
        if matches!(args.args.get(1), Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)))
            if constant_string(crate::bind::unparenthesized(expr)).is_ok_and(|value| value.eq_ignore_ascii_case("GetSnapshot"))))
}

fn snapshot_projection(query: &mut Query) -> Result<&mut Expr> {
    let unsupported = || Error::unsupported("GetSnapshot requires a constant scalar SELECT");
    // Restrict the side-effecting expression to a query with exactly one
    // evaluation. Reject WHERE, LIMIT, INTO and other cardinality changes.
    let mut shape = query.clone();
    let SetExpr::Select(select) = shape.body.as_mut() else {
        return Err(unsupported());
    };
    select.projection.clear();
    select.from.clear();
    if shape != crate::sql::bare_query(SetExpr::Select(Box::new(crate::sql::empty_select()))) {
        return Err(unsupported());
    }
    let SetExpr::Select(select) = query.body.as_mut() else {
        unreachable!();
    };
    let [projection] = select.projection.as_mut_slice() else {
        return Err(unsupported());
    };
    if let SelectItem::UnnamedExpr(expr) = projection {
        let alias = Ident::new(crate::labels::expression(expr));
        *projection = SelectItem::ExprWithAlias {
            expr: expr.clone(),
            alias,
        };
    }
    let SelectItem::ExprWithAlias { expr, .. } = projection else {
        return Err(unsupported());
    };
    match select.from.as_mut_slice() {
        [] => Ok(expr),
        [source]
            if source.joins.is_empty()
                && matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) =>
        {
            let TableFactor::Derived {
                lateral: false,
                subquery,
                ..
            } = &mut source.relation
            else {
                return Err(unsupported());
            };
            snapshot_projection(subquery)
        }
        _ => Err(unsupported()),
    }
}

fn replace_snapshot_call(expr: &mut Expr, point: &str) -> Result<()> {
    if let Expr::Nested(inner) = expr {
        return replace_snapshot_call(inner, point);
    }
    let invalid_shape = || Error::unsupported("GetSnapshot requires a constant scalar SELECT");
    let Expr::Function(function) = expr else {
        return Err(invalid_shape());
    };
    if is_snapshot_command(function) {
        let [service, _, parameter] = control_args(function)?;
        if !constant_string(crate::bind::unparenthesized(service))?.eq_ignore_ascii_case("cn")
            || !matches!(crate::bind::unparenthesized(parameter), Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) if value.is_empty())
        {
            return Err(unsupported(
                "GetSnapshot requires CN and an empty parameter",
            ));
        }
        let result = serde_json::json!({"method": "GETSNAPSHOT", "result": point});
        *expr = Expr::Cast {
            kind: CastKind::Cast,
            expr: Box::new(Expr::Value(Value::SingleQuotedString(format!(
                "{}\n",
                serde_json::to_string_pretty(&result).map_err(storage)?,
            )))),
            data_type: DataType::Char(None),
            format: None,
        };
        return Ok(());
    }

    let args = crate::bind::args(function)?;
    let name = function.name.to_string().to_ascii_lowercase();
    match (name.as_str(), args.as_slice()) {
        ("json_unquote", [_]) => (),
        ("json_extract", [_, path]) => {
            constant_string(path)?;
        }
        _ => return Err(invalid_shape()),
    }
    let FunctionArguments::List(args) = &mut function.args else {
        unreachable!();
    };
    let FunctionArg::Unnamed(FunctionArgExpr::Expr(inner)) = &mut args.args[0] else {
        unreachable!();
    };
    replace_snapshot_call(inner, point)
}

pub(super) fn execute_snapshot(
    session: &Session,
    query: &Query,
    context: EvalContext<'_>,
    parameters: usize,
    prepare: bool,
) -> Option<Result<Reply>> {
    struct Call;
    impl Visitor for Call {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Function(function) if is_snapshot_command(function)) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    if !query.visit(&mut Call).is_break() {
        return None;
    }
    Some(session.with_view(|view| {
        if session.tenant != 0 || session.principal.is_some() {
            return Err(roles::denied());
        }
        if parameters != 0 {
            return Err(Error::unsupported(
                "parameterized mo_ctl is not implemented",
            ));
        }
        let mut rewritten = query.clone();
        replace_snapshot_call(snapshot_projection(&mut rewritten)?, "0-0")?;
        let (description, _) = crate::execute::route::Route::describe_select(
            crate::sql::SelectInput::plain(&rewritten),
            &view,
            context,
            &session.cancel,
        )?;
        if prepare {
            return Ok(description);
        }
        let points = &session.engine.read_points;
        let point = points.capture(session)?;
        let mut rewritten = query.clone();
        replace_snapshot_call(snapshot_projection(&mut rewritten)?, &point.id)?;
        let reply = session.engine.execution.select(
            crate::sql::SelectInput::plain(&rewritten),
            &view,
            session.engine.system_tables(),
            context,
            &session.cancel,
            None,
        )?;
        check_cancel(&session.cancel)?;
        points.publish(point)?;
        Ok(reply)
    }))
}

pub(super) fn execute(
    session: &Session,
    query: &Query,
    parameters: usize,
    prepare: bool,
) -> Option<Result<Reply>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if !select.from.is_empty()
        || select.selection.is_some()
        || query.order_by.is_some()
        || query.limit.is_some()
    {
        return None;
    }
    let [projection] = select.projection.as_slice() else {
        return None;
    };
    let (expression, label) = match projection {
        SelectItem::UnnamedExpr(expression) => (expression, crate::labels::expression(expression)),
        SelectItem::ExprWithAlias { expr, alias } => (expr, alias.value.clone()),
        _ => return None,
    };
    let Expr::Function(function) = expression else {
        return None;
    };
    if !is_control(function) {
        return None;
    }
    Some(session.with_view(|view| {
        if session.tenant != 0 || session.principal.is_some() {
            return Err(roles::denied());
        }
        if parameters != 0 {
            return Err(Error::unsupported(
                "parameterized mo_ctl is not implemented",
            ));
        }
        let args = control_args(function)?;
        let service = constant_string(args[0])?.to_ascii_uppercase();
        let command = constant_string(args[1])?.to_ascii_uppercase();
        let parameter = constant_string(args[2])?;
        if service != "CN" && service != "DN" {
            return Err(unsupported(format!("service type {service} not supported")));
        }

        let value = match command.as_str() {
            "SYNCCOMMIT" => {
                if !prepare {
                    committed_barrier(session)?;
                }
                let result = serde_json::json!({
                    "method": "SYNCCOMMIT",
                    "result": "single-node committed snapshot barrier"
                });
                Cell::Text(format!(
                    "{}\n",
                    serde_json::to_string_pretty(&result).map_err(storage)?
                ))
            }
            "FLUSH" => {
                if service != "DN" {
                    return Err(unsupported(format!("service {service} not supported")));
                }
                let (target, account) = flush_target(parameter)?;
                if !prepare {
                    resolve_flush(&view, &target, account, session.tenant, &session.cancel)?;
                    committed_barrier(session)?;
                }
                ok_result("Flush")?
            }
            "CHECKPOINT" | "GLOBALCHECKPOINT" => {
                if service != "DN" {
                    return Err(unsupported(format!("service {service} not supported")));
                }
                validate_duration(parameter)?;
                if !prepare {
                    committed_barrier(session)?;
                }
                ok_result(if command == "CHECKPOINT" {
                    "Checkpoint"
                } else {
                    "GlobalCheckpoint"
                })?
            }
            _ => return Err(unsupported(format!("command {command} not supported"))),
        };
        let rows = if prepare { vec![] } else { vec![vec![value]] };
        Ok(Reply {
            columns: vec![Column::new(label, &Kind::Varchar(65535))],
            rows,
            parameters,
            ..Default::default()
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_duration_syntax_is_validated() {
        for valid in [
            "",
            "0",
            "1ns",
            "1.5h",
            "2m45.25s",
            "+10ms",
            "-1s",
            "1µs",
            "0.0000000001s",
            "2562047h47m16.854775807s",
            "-2562047h47m16.854775808s",
        ] {
            validate_duration(valid).unwrap_or_else(|error| panic!("{valid}: {error:?}"));
        }
        for invalid in [
            "1",
            "ms",
            "1x",
            "1..2s",
            "-",
            "1e3s",
            "2562047h47m16.854775808s",
            "-2562047h47m16.854775809s",
        ] {
            assert!(validate_duration(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn flush_target_accepts_mo_name_id_and_account_forms() {
        assert_eq!(flush_target("42").unwrap(), (FlushTarget::Id(42), None));
        assert_eq!(
            flush_target("db.table").unwrap(),
            (
                FlushTarget::Relation {
                    database: "db".into(),
                    table: "table".into()
                },
                None
            )
        );
        assert_eq!(flush_target("db.table.0x10").unwrap().1, Some(16));
        assert_eq!(flush_target("db.table.0o10").unwrap().1, Some(8));
        assert_eq!(flush_target("db.table.010").unwrap().1, Some(8));
        assert_eq!(flush_target("db.table.0x_10").unwrap().1, Some(16));
        assert_eq!(flush_target("db.table.1_0").unwrap().1, Some(10));
        for invalid in [
            "",
            "x",
            "+42",
            "db.table.extra.1",
            "db.table.-1",
            "db.table.+1",
            "db.table.1__0",
        ] {
            assert!(flush_target(invalid).is_err(), "{invalid}");
        }
    }
}
