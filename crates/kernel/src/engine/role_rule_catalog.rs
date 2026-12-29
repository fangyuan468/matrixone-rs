//! Persistence and validation for per-tenant rewrite rules. Authorization
//! and rule precedence belong to the caller's session view.
use super::*;
use crate::kv::TableDefinition;
use crate::types::MAX_SCAN;
use sqlparser::ast::Query;

pub(super) const RULES: TableDefinition<&str, &str> = TableDefinition::new("role_rewrite_rules_v1");
const MAX_RULES: usize = 4096;

pub(super) fn key(tenant: u64, role: u64, rule_name: &str) -> String {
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

pub(super) fn valid_rule_name(name: &str) -> bool {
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
    let crate::sql::Command::Select(query, 0, _) = command else {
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

pub(super) fn stored_rule(rule: &str) -> Result<Query> {
    parse_rule(rule).map_err(|error| storage(error.message))
}

pub(super) fn scan(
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

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(RULES).map_err(storage)?;
    Ok(())
}

pub(super) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    let (start, end) = role_prefix(tenant, role);
    tx.open_table(RULES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let (start, end) = tenant_range(tenant);
    tx.open_table(RULES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    check_cancel(cancel)
}

pub(super) fn validate(
    tx: &WriteTransaction,
    role_ids: &impl ReadableTable<u64, u64>,
    tables: &[String],
) -> Result<()> {
    if !tables.iter().any(|name| name == RULES.name()) {
        return Err(storage("invalid role rule storage format"));
    }
    let mut counts = BTreeMap::<u64, usize>::new();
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
    }
    Ok(())
}
