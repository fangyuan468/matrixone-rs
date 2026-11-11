//! Single-node subset of MO's commit visibility control.
use super::*;
use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, Value};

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
        SelectItem::UnnamedExpr(expression) => (expression, expression.to_string()),
        SelectItem::ExprWithAlias { expr, alias } => (expr, alias.value.clone()),
        _ => return None,
    };
    let Expr::Function(function) = expression else {
        return None;
    };
    if function.name.0.len() != 1 || !function.name.0[0].value.eq_ignore_ascii_case("mo_ctl") {
        return None;
    }
    Some(session.with_view(|_| {
        if session.tenant != 0 || session.principal.is_some() {
            return Err(roles::denied());
        }
        if parameters != 0 {
            return Err(Error::unsupported(
                "parameterized mo_ctl is not implemented",
            ));
        }
        let args = crate::bind::args(function)?;
        if args.len() != 3 {
            return Err(Error::unsupported("mo_ctl requires three arguments"));
        }
        let service = constant_string(args[0])?.to_ascii_uppercase();
        let command = constant_string(args[1])?.to_ascii_uppercase();
        let _parameter = constant_string(args[2])?;
        if service != "CN" && service != "DN" {
            return Err(Error::new(
                20105,
                "HY000",
                format!("not supported: service type {service} not supported"),
            ));
        }
        if command != "SYNCCOMMIT" {
            return Err(Error::new(
                20105,
                "HY000",
                format!("not supported: command {command} not supported"),
            ));
        }
        let rows = if prepare {
            vec![]
        } else {
            check_cancel(&session.cancel)?;
            // A fresh redb snapshot includes all commits completed before it
            // begins and excludes concurrent uncommitted writes. It does not
            // commit or change the caller's existing transaction.
            let snapshot = session.engine.db.begin_read().map_err(storage)?;
            {
                let format = snapshot.open_table(FORMAT).map_err(storage)?;
                if format.get("version").map_err(storage)?.is_none() {
                    return Err(storage("missing storage format"));
                }
            }
            snapshot.close().map_err(storage)?;
            check_cancel(&session.cancel)?;
            let result = serde_json::json!({
                "method": "SYNCCOMMIT",
                "result": "single-node committed snapshot barrier"
            });
            vec![vec![Cell::Text(format!(
                "{}\n",
                serde_json::to_string_pretty(&result).map_err(storage)?
            ))]]
        };
        Ok(Reply {
            columns: vec![Column::new(label, &Kind::Text)],
            rows,
            ..Default::default()
        })
    }))
}
