//! Role-scoped SELECT rewrites persisted and evaluated in the caller's snapshot.
use super::*;
use crate::kv::TableDefinition;
use crate::types::{Column, MAX_SCAN, Row};
use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, SetOperator, SetQuantifier};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

const RULES: TableDefinition<&str, &str> = TableDefinition::new("role_rewrite_rules_v1");
pub(super) const GRANT_TIMES: TableDefinition<&str, u64> =
    TableDefinition::new("role_rewrite_grant_times_v1");
const MAX_RULES: usize = 4096;

fn key(tenant: u64, role: u64, rule_name: &str) -> String {
    tenant_key(tenant, &format!("{role:016x}/{rule_name}"))
}

fn role_prefix(tenant: u64, role: u64) -> (String, String) {
    (
        tenant_key(tenant, &format!("{role:016x}/")),
        tenant_key(tenant, &format!("{role:016x}0")),
    )
}

fn tenant_range(tenant: u64) -> (String, String) {
    if tenant == 0 {
        ("0".to_owned(), "g".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    }
}

fn parse_key(raw: &str) -> Result<(u64, u64, &str)> {
    let (tenant, suffix) = if let Some(rest) = raw.strip_prefix('\x01') {
        if rest.len() < 18 || !rest.is_ascii() || rest.as_bytes()[16] != b'/' {
            return Err(storage("invalid role rule tenant key"));
        }
        let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
        if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
            return Err(storage("invalid role rule tenant key"));
        }
        (tenant, &rest[17..])
    } else {
        (0, raw)
    };
    if suffix.len() < 18 || !suffix.is_ascii() || suffix.as_bytes()[16] != b'/' {
        return Err(storage("invalid role rule key"));
    }
    let role = u64::from_str_radix(&suffix[..16], 16).map_err(storage)?;
    let rule_name = &suffix[17..];
    if role == 0 || format!("{role:016x}") != suffix[..16] {
        return Err(storage("invalid role rule key"));
    }
    Ok((tenant, role, rule_name))
}

fn valid_rule_name(name: &str) -> bool {
    let Some((database, table)) = name.split_once('.') else {
        return false;
    };
    !table.contains('.')
        && crate::schema::ident(database).is_ok_and(|value| value == database)
        && crate::schema::ident(table).is_ok_and(|value| value == table)
}

pub(super) fn parse_rule(rule: &str) -> Result<Query> {
    if rule.trim().is_empty() {
        return Err(Error::new(
            20301,
            "HY000",
            "invalid input: rewrite rule SQL is empty",
        ));
    }
    let command = crate::sql::compile(rule, &[], false).map_err(|error| {
        Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: invalid rewrite rule SQL {rule:?}: {}",
                error.message
            ),
        )
    })?;
    let crate::sql::Command::Select(query, 0) = command else {
        return Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: invalid rewrite rule SQL {rule:?}: only accept SELECT-like statements as rewrites"
            ),
        ));
    };
    Ok(query)
}

fn stored_rule(rule: &str) -> Result<Query> {
    parse_rule(rule).map_err(|error| storage(error.message))
}

fn scan(
    table: &impl ReadableTable<&'static str, &'static str>,
    tenant: u64,
    role: Option<u64>,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, String, String)>> {
    let (start, end) = role.map_or_else(|| tenant_range(tenant), |role| role_prefix(tenant, role));
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    for entry in table.range(start.as_str()..end.as_str()).map_err(storage)? {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        let (stored_tenant, stored_role, name) = parse_key(key.value())?;
        if stored_tenant != tenant
            || role.is_some_and(|role| role != stored_role)
            || !valid_rule_name(name)
        {
            return Err(storage("invalid role rule metadata"));
        }
        stored_rule(value.value())?;
        bytes = bytes.saturating_add(key.value().len() + value.value().len());
        if rows.len() >= MAX_RULES || bytes > MAX_SCAN {
            return Err(Error::resource("role rule scan exceeds local-alpha budget"));
        }
        rows.push((stored_role, name.to_owned(), value.value().to_owned()));
    }
    Ok(rows)
}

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

fn format_version(view: &View<'_>) -> Result<u64> {
    match view {
        View::Read(tx, _, _) => Ok(tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value())),
        View::Write(tx, _, _) => Ok(tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value())),
    }
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(RULES).map_err(storage)?;
    initialize_grant_times(tx)
}

/// Preserve the pre-v74 deterministic role-ID order when the original grant
/// timestamps are unavailable. New and changed grants use MO's second precision.
fn initialize_grant_times(tx: &WriteTransaction) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    if version >= 74 {
        tx.open_table(GRANT_TIMES).map_err(storage)?;
        return Ok(());
    }
    let mut keys = Vec::new();
    for entry in tx
        .open_table(roles::MEMBERSHIPS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, active) = entry.map_err(storage)?;
        roles::parse_membership_key(key.value())?;
        if active.value() {
            keys.push(key.value().to_owned());
        }
    }
    for entry in tx
        .open_table(roles::EDGES)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, _) = entry.map_err(storage)?;
        roles::parse_membership_key(key.value())?;
        keys.push(key.value().to_owned());
    }
    keys.sort_unstable();
    keys.dedup();
    let mut times = tx.open_table(GRANT_TIMES).map_err(storage)?;
    for key in keys {
        times.insert(key.as_str(), 0).map_err(storage)?;
    }
    Ok(())
}

pub(super) struct GrantTransition {
    pub active: bool,
    pub granted: bool,
    pub option: bool,
}

pub(super) fn update_grant(
    tx: &WriteTransaction,
    tenant: u64,
    grantee: u64,
    role: u64,
    is_role: bool,
    transition: GrantTransition,
) -> Result<()> {
    let GrantTransition {
        active,
        granted,
        option,
    } = transition;
    if format_version(&View::Write(tx, tenant, None))? < 74 {
        return Ok(());
    }
    let key = tenant_key(tenant, &format!("{grantee:016x}/{role:016x}"));
    let mut times = tx.open_table(GRANT_TIMES).map_err(storage)?;
    if !granted {
        times.remove(key.as_str()).map_err(storage)?;
        return Ok(());
    }
    let options = if is_role {
        roles::ROLE_OPTIONS
    } else {
        roles::USER_OPTIONS
    };
    let previous_option = tx
        .open_table(options)
        .map_err(storage)?
        .get(key.as_str())
        .map_err(storage)?
        .is_some_and(|value| value.value());
    let missing = times.get(key.as_str()).map_err(storage)?.is_none();
    if !active || previous_option != option || missing {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| storage("role grant clock is before UNIX epoch"))?
            .as_secs();
        times.insert(key.as_str(), now).map_err(storage)?;
    }
    Ok(())
}

fn rules_for_role(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    cancel: &AtomicBool,
) -> Result<Vec<(String, String)>> {
    if format_version(view)? < 74 {
        return Ok(Vec::new());
    }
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
    if format_version(view)? < 74 {
        return Ok(BTreeMap::new());
    }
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
    if format_version(view)? < 74 {
        return Ok(Vec::new());
    }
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
            initialize_format(&tx, crate::storage::FormatFeature::Creator)?;
            initialize(&tx)?;
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            format.insert("version", version.max(74)).map_err(storage)?;
            drop(format);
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
    fn show_role_rules(&mut self, role_name: &str, prepare: bool) -> Result<Reply> {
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
                },
                Column {
                    name: "rule".into(),
                    kind: "varchar".into(),
                    dimension: None,
                    length: Some(0),
                    scale: None,
                    metadata: None,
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

    pub(super) fn show_role_rules_statement(
        &mut self,
        role_name: &str,
        prepare: bool,
    ) -> Result<Reply> {
        self.show_role_rules(role_name, prepare)
    }
}

pub(super) fn remove_grants(
    tx: &WriteTransaction,
    tenant: u64,
    grantee: Option<u64>,
    role: Option<u64>,
) -> Result<()> {
    if format_version(&View::Write(tx, tenant, None))? < 74 {
        return Ok(());
    }
    let (start, end) = tenant_range(tenant);
    let prefix = grantee.map(|id| tenant_key(tenant, &format!("{id:016x}/")));
    let suffix = role.map(|id| format!("/{id:016x}"));
    tx.open_table(GRANT_TIMES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !(prefix.as_ref().is_none_or(|value| key.starts_with(value))
                && suffix.as_ref().is_none_or(|value| key.ends_with(value)))
        })
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    let (start, end) = role_prefix(tenant, role);
    tx.open_table(RULES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    remove_grants(tx, tenant, None, Some(role))?;
    remove_grants(tx, tenant, Some(role), None)
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let (start, end) = tenant_range(tenant);
    tx.open_table(RULES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    tx.open_table(GRANT_TIMES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    check_cancel(cancel)
}

fn table_present(tables: &[String], name: &str) -> bool {
    tables.iter().any(|table| table == name)
}

pub(super) fn validate(
    tx: &WriteTransaction,
    version: u64,
    role_ids: &impl ReadableTable<u64, u64>,
    user_ids: &impl ReadableTable<u64, u64>,
    admins: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<()> {
    let tables: Vec<_> = tx
        .list_tables()
        .map_err(storage)?
        .map(|table| table.name().to_owned())
        .collect();
    if (version >= 74) != table_present(&tables, RULES.name())
        || (version >= 74) != table_present(&tables, GRANT_TIMES.name())
    {
        return Err(storage("invalid role rule storage format"));
    }
    if version < 74 {
        return Ok(());
    }
    let mut counts = BTreeMap::<u64, usize>::new();
    let cancel = AtomicBool::new(false);
    for entry in tx
        .open_table(RULES)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = entry.map_err(storage)?;
        let (tenant, role, name) = parse_key(key.value())?;
        if !valid_rule_name(name)
            || role_ids
                .get(role)
                .map_err(storage)?
                .map(|value| value.value())
                != Some(tenant)
            || (tenant != 0
                && tx
                    .open_table(TENANTS)
                    .map_err(storage)?
                    .get(tenant)
                    .map_err(storage)?
                    .map(|value| value.value())
                    != Some(1))
        {
            return Err(storage("invalid role rule metadata"));
        }
        stored_rule(value.value())?;
        let count = counts.entry(tenant).or_default();
        *count += 1;
        if *count > MAX_RULES {
            return Err(Error::resource("role rule catalog exceeds tenant budget"));
        }
        check_cancel(&cancel)?;
    }
    let times = tx.open_table(GRANT_TIMES).map_err(storage)?;
    let memberships = tx.open_table(roles::MEMBERSHIPS).map_err(storage)?;
    let edges = tx.open_table(roles::EDGES).map_err(storage)?;
    for entry in times.iter().map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        let (tenant, grantee, role) = roles::parse_membership_key(key.value())?;
        let account_admin_grant = version >= roles::ACCOUNT_ADMIN_MEMBERSHIP_FORMAT
            && grantee == roles::ACCOUNT_ADMIN_MEMBERSHIP_ID
            && roles::account_admin_exists(admins, tenant)?;
        let user_grant = (account_admin_grant
            || user_ids.get(grantee).map_err(storage)?.map(|v| v.value()) == Some(tenant))
            && memberships
                .get(key.value())
                .map_err(storage)?
                .is_some_and(|value| value.value());
        let role_grant = role_ids.get(grantee).map_err(storage)?.map(|v| v.value()) == Some(tenant)
            && edges.get(key.value()).map_err(storage)?.is_some();
        if role_ids.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
            || (!user_grant && !role_grant)
        {
            return Err(storage("invalid role rewrite grant time metadata"));
        }
    }
    for entry in memberships.iter().map_err(storage)? {
        let (key, active) = entry.map_err(storage)?;
        if active.value() && times.get(key.value()).map_err(storage)?.is_none() {
            return Err(storage("missing user role rewrite grant time"));
        }
    }
    for entry in edges.iter().map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        if times.get(key.value()).map_err(storage)?.is_none() {
            return Err(storage("missing inherited role rewrite grant time"));
        }
    }
    Ok(())
}
