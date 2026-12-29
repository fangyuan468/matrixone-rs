//! Role-scoped SELECT rewrites evaluated in the caller's snapshot.
use super::role_rule_catalog::{RULES, key, parse_rule, scan, stored_rule, valid_rule_name};
use super::*;
use crate::types::{Column, Row};
use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, SetOperator, SetQuantifier};
use std::collections::{BTreeMap, BTreeSet};

fn role_by_name(view: &View<'_>, tenant: u64, name: &str) -> Result<u64> {
    let key = tenant_key(tenant, name);
    let missing = || {
        Error::new(
            20101,
            "HY000",
            format!("internal error: there is no role {name}"),
        )
    };
    match view {
        View::Read(tx, _, _) => {
            let table = tx.open_table(roles::ROLES).map_err(storage)?;
            let value = table
                .get(key.as_str())
                .map_err(storage)?
                .ok_or_else(missing)?;
            let role: roles::Role = roles::decode(value.value())?;
            Ok(role.id)
        }
        View::Write(tx, _, _) => {
            let table = tx.open_table(roles::ROLES).map_err(storage)?;
            let value = table
                .get(key.as_str())
                .map_err(storage)?
                .ok_or_else(missing)?;
            let role: roles::Role = roles::decode(value.value())?;
            Ok(role.id)
        }
    }
}

fn merge_safe(expr: &Expr) -> bool {
    struct Safety;
    impl sqlparser::ast::Visitor for Safety {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> std::ops::ControlFlow<()> {
            std::ops::ControlFlow::Break(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> std::ops::ControlFlow<()> {
            if let Expr::Function(function) = expr {
                let name = function.name.to_string().to_ascii_lowercase();
                if function.over.is_some()
                    || matches!(
                        name.as_str(),
                        "count"
                            | "min"
                            | "max"
                            | "sum"
                            | "avg"
                            | "group_concat"
                            | "any_value"
                            | "bit_and"
                            | "bit_or"
                            | "bit_xor"
                            | "median"
                            | "row_number"
                            | "rank"
                            | "dense_rank"
                            | "percent_rank"
                            | "cume_dist"
                            | "ntile"
                            | "lag"
                            | "lead"
                            | "first_value"
                            | "last_value"
                            | "nth_value"
                    )
                {
                    return std::ops::ControlFlow::Break(());
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    use sqlparser::ast::Visit;
    expr.visit(&mut Safety).is_continue()
}

fn output_column(expr: &Expr, alias: Option<&sqlparser::ast::Ident>) -> (String, String) {
    let name = alias.map_or_else(
        || match expr {
            Expr::Identifier(name) => crate::schema::fold_name(&name.value),
            Expr::CompoundIdentifier(parts) => parts
                .last()
                .map(|part| crate::schema::fold_name(&part.value))
                .unwrap_or_default(),
            _ => crate::schema::fold_name(&expr.to_string()),
        },
        |alias| crate::schema::fold_name(&alias.value),
    );
    let expression = match expr {
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
            crate::schema::fold_name(&expr.to_string())
        }
        _ => expr.to_string().trim().to_owned(),
    };
    (name, expression)
}

fn output_columns_from_body(body: &SetExpr) -> Option<Vec<(String, String)>> {
    match body {
        SetExpr::Query(query) => output_columns(query),
        SetExpr::Select(select) => {
            if select.distinct.is_some()
                || !matches!(&select.group_by, sqlparser::ast::GroupByExpr::Expressions(keys, _) if keys.is_empty())
                || select.having.is_some()
            {
                return None;
            }
            select
                .projection
                .iter()
                .map(|item| match item {
                    SelectItem::UnnamedExpr(expr) if merge_safe(expr) => {
                        Some(output_column(expr, None))
                    }
                    SelectItem::ExprWithAlias { expr, alias } if merge_safe(expr) => {
                        Some(output_column(expr, Some(alias)))
                    }
                    _ => None,
                })
                .collect()
        }
        SetExpr::SetOperation { left, .. } => output_columns_from_body(left),
        _ => None,
    }
}

fn output_columns(query: &Query) -> Option<Vec<(String, String)>> {
    if query.order_by.is_some() || query.limit.is_some() {
        return None;
    }
    output_columns_from_body(&query.body)
}

fn merge(left: Query, right: Query) -> Query {
    if output_columns(&left)
        .zip(output_columns(&right))
        .is_some_and(|(left_columns, right_columns)| left_columns == right_columns)
    {
        return crate::sql::bare_query(SetExpr::SetOperation {
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::Distinct,
            left: Box::new(SetExpr::Query(Box::new(left))),
            right: Box::new(SetExpr::Query(Box::new(right))),
        });
    }
    right
}

fn rules_for_role(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    cancel: &AtomicBool,
) -> Result<Vec<(String, String)>> {
    match view {
        View::Read(tx, _, _) => Ok(scan(
            &tx.open_table(RULES).map_err(storage)?,
            tenant,
            Some(role),
            cancel,
        )?
        .into_iter()
        .map(|(_, name, rule)| (name, rule))
        .collect()),
        View::Write(tx, _, _) => Ok(scan(
            &tx.open_table(RULES).map_err(storage)?,
            tenant,
            Some(role),
            cancel,
        )?
        .into_iter()
        .map(|(_, name, rule)| (name, rule))
        .collect()),
    }
}

pub(super) fn active(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    secondary: bool,
    cancel: &AtomicBool,
) -> Result<BTreeMap<String, Query>> {
    let roles = roles::rewrite_roles(view, identity, secondary, cancel)?;
    let mut result: BTreeMap<String, Query> = BTreeMap::new();
    for role in roles {
        for (name, rule) in rules_for_role(view, identity.tenant, role.role_id, cancel)? {
            let query = stored_rule(&rule)?;
            result
                .entry(name)
                .and_modify(|current| *current = merge(current.clone(), query.clone()))
                .or_insert(query);
        }
    }
    Ok(result)
}

pub(super) fn rows(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    let tenant = match view {
        View::Read(_, tenant, _) | View::Write(_, tenant, _) => *tenant,
    };
    let records = match view {
        View::Read(tx, _, _) => scan(
            &tx.open_table(RULES).map_err(storage)?,
            tenant,
            None,
            cancel,
        )?,
        View::Write(tx, _, _) => scan(
            &tx.open_table(RULES).map_err(storage)?,
            tenant,
            None,
            cancel,
        )?,
    };
    let valid_roles = match view {
        View::Read(tx, _, _) => {
            let mut result = BTreeSet::new();
            for entry in tx
                .open_table(roles::ROLES)
                .map_err(storage)?
                .iter()
                .map_err(storage)?
            {
                let (_, value) = entry.map_err(storage)?;
                let role: roles::Role = roles::decode(value.value())?;
                result.insert(role.id);
            }
            result
        }
        View::Write(tx, _, _) => {
            let mut result = BTreeSet::new();
            for entry in tx
                .open_table(roles::ROLES)
                .map_err(storage)?
                .iter()
                .map_err(storage)?
            {
                let (_, value) = entry.map_err(storage)?;
                let role: roles::Role = roles::decode(value.value())?;
                result.insert(role.id);
            }
            result
        }
    };
    records
        .into_iter()
        .map(|(role, name, rule)| {
            if !valid_roles.contains(&role) {
                return Err(storage("orphan role rewrite rule"));
            }
            Ok((
                String::new(),
                vec![
                    Cell::Int(roles::catalog_id(role)?),
                    Cell::Text(name),
                    Cell::Text(rule),
                ],
            ))
        })
        .collect()
}

impl Engine {
    pub(super) fn alter_role_rule(
        self: &Arc<Self>,
        tenant: u64,
        role_name: &str,
        rule_name: &str,
        rule: Option<&str>,
        actor: roles::Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        roles::check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterRole,
        )?;
        let view = View::Write(&tx, tenant, None);
        let role = role_by_name(&view, tenant, role_name)?;
        if !valid_rule_name(rule_name) {
            return Err(Error::unsupported("invalid role rule table name"));
        }
        if let Some(rule) = rule {
            parse_rule(rule)?;
            tx.open_table(RULES)
                .map_err(storage)?
                .insert(key(tenant, role, rule_name).as_str(), rule)
                .map_err(storage)?;
        } else {
            let mut rules = tx.open_table(RULES).map_err(storage)?;
            let removed = rules
                .remove(key(tenant, role, rule_name).as_str())
                .map_err(storage)?;
            if removed.is_none() {
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!(
                        "internal error: rule '{rule_name}' does not exist for role '{role_name}'"
                    ),
                ));
            }
        }
        #[cfg(test)]
        roles::lifecycle_checkpoint("role_rule_record")?;
        #[cfg(test)]
        roles::lifecycle_checkpoint("role_rule_before_commit")?;
        let result = roles::commit(tx);
        #[cfg(test)]
        roles::lifecycle_checkpoint("role_rule_after_commit")?;
        result
    }
}

impl Session {
    pub(super) fn show_role_rules_statement(
        &mut self,
        role_name: &str,
        prepare: bool,
    ) -> Result<Reply> {
        let rows = self.with_view(|view| {
            let role = role_by_name(&view, self.tenant, role_name)?;
            rules_for_role(&view, self.tenant, role, &self.cancel)
        })?;
        let rows = if prepare { Vec::new() } else { rows };
        Ok(Reply {
            columns: vec![
                Column {
                    name: "rule_name".into(),
                    kind: "varchar".into(),
                    dimension: None,
                    length: Some(200),
                    scale: None,
                    metadata: None,
                    vector64: false,
                },
                Column {
                    name: "rule".into(),
                    kind: "varchar".into(),
                    dimension: None,
                    length: Some(0),
                    scale: None,
                    metadata: None,
                    vector64: false,
                },
            ],
            rows: rows
                .into_iter()
                .map(|(name, rule)| vec![Cell::Text(name), Cell::Text(rule)])
                .collect(),
            parameters: 0,
            ..Reply::default()
        })
    }
}
