//! Explicitly registered row preimages, committed with the authoritative rows.
use super::*;
use crate::types::{Cell as SqlCell, HistoryProtectedDdl, Schema};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

/// Dependency-inverted bridge implemented by `crate::storage` so `rocks::history`
/// never depends upward on `crate::storage`.
pub(crate) trait ColumnHistoryBridge: Send + Sync {
    fn primary_row_key(
        &self,
        table: &str,
        schema: &Schema,
        row: &[SqlCell],
    ) -> crate::types::Result<String>;

    fn is_column_history_table(
        &self,
        tx: &WriteTransaction,
        table: &str,
        id: u64,
    ) -> crate::types::Result<bool>;

    fn column_visible_history_row(
        &self,
        tx: &WriteTransaction,
        table: &str,
        schema: &Schema,
        row_key: &str,
    ) -> crate::types::Result<Option<Vec<u8>>>;

    fn column_history_value(
        &self,
        tx: &ReadTransaction,
        table: &str,
        row_key: &str,
    ) -> crate::types::Result<Option<Vec<u8>>>;

    fn collect_column_history_keys(
        &self,
        tx: &WriteTransaction,
        table: &str,
        schema: &Schema,
        keys: &mut BTreeSet<String>,
    ) -> crate::types::Result<()>;

    fn restore_column_history(
        &self,
        tx: &WriteTransaction,
        table: &str,
        schema: &Schema,
        desired: &[(String, Option<Vec<u8>>)],
        reserve_rows: &mut dyn FnMut(u64) -> crate::types::Result<std::ops::RangeInclusive<u64>>,
        on_row: &mut dyn FnMut() -> crate::types::Result<()>,
    ) -> crate::types::Result<()>;
}

const RULE: &[u8] = b"\x02pitr-rule/";
const VERSION: &[u8] = b"\x02pitr-version/";
const POLICY: &[u8] = b"\x02pitr-policy/";
const CLOCK: &[u8] = b"\x02pitr-clock";
const LIFECYCLE: &[u8] = b"\x02pitr-lifecycle/";
const CATALOG_VERSION: &[u8] = b"\x02pitr-catalog-version/";
const CATALOG_BASELINE: &[u8] = b"\x02pitr-catalog-baseline/";
const CATALOG_PREFIX: &[u8] = b"\x01catalog_v1\0";
pub(crate) const ROW_PREFIX: &[u8] = b"\x01pitr_row\0";
const HISTORY_MARKER: &[u8] = b"\0pitr_history_v1";
const HISTORY_VERSION: &[u8] = b"pitr-v7";

fn history_enabled(tx: &WriteTransaction) -> Result<bool> {
    match tx
        .tx
        .get(HISTORY_MARKER)
        .map_err(io::Error::other)?
        .as_deref()
    {
        None => Ok(false),
        Some(HISTORY_VERSION) => Ok(true),
        Some(_) => Err(io::Error::other("invalid PITR directory marker")),
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    id: u64,
    baseline: u64,
    baseline_logical: u32,
    schema: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lifecycle {
    table: String,
    rule: Rule,
    end_physical: u64,
    end_logical: u32,
}

pub(crate) struct DroppedTable {
    pub(crate) schema: Schema,
    pub(crate) rows: Vec<(String, Vec<u8>)>,
}

impl Rule {
    fn contains_time(&self, at: HistoryTime) -> bool {
        at > HistoryTime {
            physical: self.baseline,
            logical: self.baseline_logical,
        }
    }
}

pub(crate) struct NewHistoryPolicy<'a> {
    pub(crate) policy_key: &'a str,
    pub(crate) table: &'a str,
    pub(crate) id: u64,
    pub(crate) length: u32,
    pub(crate) unit: &'a str,
    pub(crate) if_not_exists: bool,
    pub(crate) account_name: &'a str,
    pub(crate) level: &'a str,
}

#[derive(Debug)]
pub(crate) enum PolicyConflict {
    Name,
    Target,
}

impl std::fmt::Display for PolicyConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Name => "PITR policy already exists",
            Self::Target => "PITR policy already exists for target",
        })
    }
}

impl std::error::Error for PolicyConflict {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    table: String,
    id: u64,
    unit: String,
    length: u32,
    uuid: String,
    created: u64,
    modified: u64,
    account_name: String,
    level: String,
}

impl Policy {
    fn range_length(&self) -> Result<u32> {
        if self.length > 100 || !matches!(self.unit.as_str(), "h" | "d" | "mo" | "y") {
            return Err(io::Error::other("invalid PITR range"));
        }
        Ok(self.length)
    }
}

// Match MO addTimeSpan: calendar subtraction normalizes an overflowing day
// into the following month (e.g. March 31 minus one month).
fn range_start(stamp: u64, length: u32, unit: &str) -> Result<u64> {
    use chrono::{Datelike, Duration, TimeZone, Utc};
    let date = Utc
        .timestamp_opt(
            (stamp / 1_000_000_000) as i64,
            (stamp % 1_000_000_000) as u32,
        )
        .single()
        .ok_or_else(|| io::Error::other("invalid PITR clock"))?;
    let start = match unit {
        "h" => date.checked_sub_signed(Duration::hours(i64::from(length))),
        "d" => date.checked_sub_signed(Duration::days(i64::from(length))),
        "mo" | "y" => {
            let months = i64::from(length) * if unit == "y" { 12 } else { 1 };
            let month = i64::from(date.year()) * 12 + i64::from(date.month0()) - months;
            let year = i32::try_from(month.div_euclid(12)).map_err(io::Error::other)?;
            let first = date
                .with_day(1)
                .and_then(|v| v.with_year(year))
                .and_then(|v| v.with_month(month.rem_euclid(12) as u32 + 1));
            first.and_then(|v| v.checked_add_signed(Duration::days(i64::from(date.day() - 1))))
        }
        _ => return Err(io::Error::other("invalid PITR unit")),
    }
    .ok_or_else(|| io::Error::other("invalid PITR range"))?;
    Ok(start.timestamp_nanos_opt().unwrap_or(i64::MIN).max(0) as u64)
}

type RowPreimageKey = (u64, Vec<u8>);
type RowPreimages = BTreeMap<RowPreimageKey, Option<Vec<u8>>>;

#[derive(Clone, Default)]
pub(super) struct Pending {
    enabled: Cell<Option<bool>>,
    registrations: RefCell<Vec<Vec<u8>>>,
    policies: RefCell<Vec<Vec<u8>>>,
    rows: RefCell<RowPreimages>,
    dropped: RefCell<Vec<Vec<u8>>>,
    catalog: RefCell<BTreeMap<Vec<u8>, Option<Vec<u8>>>>,
    catalog_bytes: Cell<usize>,
    catalog_baselines: RefCell<Vec<Vec<u8>>>,
    statement: RefCell<Option<StatementPreimages>>,
}

#[derive(Clone, Default)]
struct StatementPreimages {
    // Only reuse a validated id for byte-identical rules within this statement.
    last_rule: Option<(Vec<u8>, u64)>,
    rows: Vec<RowPreimageKey>,
    catalog: Vec<Vec<u8>>,
}

pub(super) struct Statement {
    enabled: Option<bool>,
    registrations: usize,
    policies: usize,
    dropped: usize,
    catalog_bytes: usize,
    catalog_baselines: usize,
}

impl Pending {
    #[cfg(test)]
    pub(super) fn row_count(&self) -> usize {
        self.rows.borrow().len()
    }

    pub(super) fn restore(&self, saved: &Self) {
        self.enabled.set(saved.enabled.get());
        self.registrations
            .replace(saved.registrations.borrow().clone());
        self.policies.replace(saved.policies.borrow().clone());
        self.rows.replace(saved.rows.borrow().clone());
        self.dropped.replace(saved.dropped.borrow().clone());
        self.catalog.replace(saved.catalog.borrow().clone());
        self.catalog_bytes.set(saved.catalog_bytes.get());
        self.catalog_baselines
            .replace(saved.catalog_baselines.borrow().clone());
        self.statement.replace(saved.statement.borrow().clone());
    }

    fn row_rule_id(&self, bytes: Vec<u8>) -> Result<u64> {
        let mut statement = self.statement.borrow_mut();
        if let Some((prev, id)) = statement.as_ref().and_then(|s| s.last_rule.as_ref())
            && *prev == bytes
        {
            return Ok(*id);
        }
        let id = decode_rule(&bytes)?.id;
        if let Some(state) = statement.as_mut()
            && bytes.capacity() <= 64 * 1024
        {
            state.last_rule = Some((bytes, id));
        }
        Ok(id)
    }

    pub(super) fn begin_statement(&self) -> Result<Statement> {
        if self.statement.borrow().is_some() {
            return Err(io::Error::other("nested history statement checkpoint"));
        }
        self.statement.replace(Some(StatementPreimages::default()));
        Ok(Statement {
            enabled: self.enabled.get(),
            registrations: self.registrations.borrow().len(),
            policies: self.policies.borrow().len(),
            dropped: self.dropped.borrow().len(),
            catalog_bytes: self.catalog_bytes.get(),
            catalog_baselines: self.catalog_baselines.borrow().len(),
        })
    }

    pub(super) fn end_statement(&self, checkpoint: Statement, rollback: bool) -> Result<()> {
        let inserted = self
            .statement
            .borrow_mut()
            .take()
            .ok_or_else(|| io::Error::other("missing history statement checkpoint"))?;
        if rollback {
            self.enabled.set(checkpoint.enabled);
            self.registrations
                .borrow_mut()
                .truncate(checkpoint.registrations);
            self.policies.borrow_mut().truncate(checkpoint.policies);
            self.dropped.borrow_mut().truncate(checkpoint.dropped);
            self.catalog_bytes.set(checkpoint.catalog_bytes);
            self.catalog_baselines
                .borrow_mut()
                .truncate(checkpoint.catalog_baselines);
            let mut rows = self.rows.borrow_mut();
            for key in inserted.rows {
                rows.remove(&key);
            }
            let mut catalog = self.catalog.borrow_mut();
            for key in inserted.catalog {
                catalog.remove(&key);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct HistoryTime {
    pub(crate) physical: u64,
    pub(crate) logical: u32,
}

fn decode_be_u64(bytes: &[u8], context: &str) -> Result<u64> {
    bytes
        .try_into()
        .map(u64::from_be_bytes)
        .map_err(|_| io::Error::other(context))
}

fn decode_be_u32(bytes: &[u8], context: &str) -> Result<u32> {
    bytes
        .try_into()
        .map(u32::from_be_bytes)
        .map_err(|_| io::Error::other(context))
}

// Commit timestamp and sequence are one atomic record. The sequence
// disambiguates physical keys even if the wall clock does not advance.
fn decode_clock(bytes: &[u8]) -> Result<(HistoryTime, u64)> {
    if bytes.len() != 20 {
        return Err(io::Error::other("invalid history clock"));
    }
    let time = HistoryTime {
        physical: decode_be_u64(&bytes[..8], "invalid history clock")?,
        logical: decode_be_u32(&bytes[8..12], "invalid history clock")?,
    };
    let sequence = decode_be_u64(&bytes[12..], "invalid history clock")?;
    if sequence == 0 {
        return Err(io::Error::other("invalid history sequence"));
    }
    Ok((time, sequence))
}

impl HistoryTime {
    fn advance(last: Self, physical: u64) -> Result<Self> {
        if physical > last.physical {
            Ok(Self {
                physical,
                logical: 0,
            })
        } else {
            Ok(Self {
                physical: last.physical,
                logical: last
                    .logical
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("history logical clock exhausted"))?,
            })
        }
    }
}

fn now() -> Result<u64> {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    u64::try_from(ns).map_err(io::Error::other)
}
fn key(prefix: &[u8], name: &[u8]) -> Vec<u8> {
    [prefix, name].concat()
}
fn decode_rule(bytes: &[u8]) -> Result<Rule> {
    serde_json::from_slice(bytes).map_err(io::Error::other)
}

pub(crate) struct PolicyInfo {
    pub(crate) name: String,
    pub(crate) owner: u64,
    pub(crate) target: u64,
    pub(crate) level: String,
    pub(crate) account_name: String,
    pub(crate) database: String,
    pub(crate) table: String,
    pub(crate) object_id: u64,
    pub(crate) uuid: String,
    pub(crate) created: u64,
    pub(crate) modified: u64,
    pub(crate) length: u32,
    pub(crate) unit: String,
}

fn namespace(key: &str) -> Result<(u64, &str)> {
    if let Some(key) = key.strip_prefix('\x01') {
        let (id, name) = key
            .split_once('/')
            .ok_or_else(|| io::Error::other("invalid policy namespace"))?;
        if id.len() != 16 {
            return Err(io::Error::other("invalid policy namespace"));
        }
        Ok((u64::from_str_radix(id, 16).map_err(io::Error::other)?, name))
    } else {
        Ok((0, key))
    }
}

fn policy_entries(source: table::Source<'_>) -> Result<Vec<(Vec<u8>, Policy)>> {
    let mut end = POLICY.to_vec();
    if let Some(last) = end.last_mut() {
        *last = last
            .checked_add(1)
            .ok_or_else(|| io::Error::other("invalid PITR policy prefix"))?;
    } else {
        return Err(io::Error::other("empty PITR policy prefix"));
    }
    let mut output = Vec::new();
    let mut total_bytes = 0usize;
    for item in source.raw_iter_page(POLICY.to_vec(), end, IteratorMode::Start, 64) {
        let (key, bytes) = item?;
        total_bytes = total_bytes
            .saturating_add(key.len())
            .saturating_add(bytes.len());
        if total_bytes > crate::types::MAX_SCAN {
            return Err(io::Error::other("PITR directory exceeds scan budget"));
        }
        output.push((
            key.to_vec(),
            serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        ));
    }
    Ok(output)
}

fn covers(policy: &Policy, physical: &str, schema: &Schema) -> Result<bool> {
    let (target, _) = namespace(&policy.table)?;
    let (tenant, _) = namespace(physical)?;
    if target != tenant {
        return Ok(false);
    }
    match policy.level.as_str() {
        "account" => Ok(policy.id == target),
        "database" => Ok(schema.database_id == Some(policy.id)),
        "table" => Ok(policy.table == physical && schema.id == Some(policy.id)),
        _ => Err(io::Error::other("invalid PITR policy level")),
    }
}

fn policies(source: table::Source<'_>) -> Result<Vec<PolicyInfo>> {
    let mut output = Vec::new();
    for (row_key, policy) in policy_entries(source)? {
        let name = std::str::from_utf8(&row_key[POLICY.len()..]).map_err(io::Error::other)?;
        let (owner, name) = namespace(name)?;
        let (target, logical) = namespace(&policy.table)?;
        let (database, table) = match policy.level.as_str() {
            "account" if logical.is_empty() && policy.id == target => ("", ""),
            "database" if !logical.is_empty() => (logical, ""),
            "table" => logical
                .split_once('.')
                .ok_or_else(|| io::Error::other("invalid PITR table name"))?,
            _ => return Err(io::Error::other("invalid PITR policy target")),
        };
        let length = policy.range_length()?;
        output.push(PolicyInfo {
            name: name.to_owned(),
            owner,
            target,
            level: policy.level,
            account_name: policy.account_name,
            database: database.to_owned(),
            table: table.to_owned(),
            object_id: policy.id,
            uuid: policy.uuid,
            created: policy.created,
            modified: policy.modified,
            length,
            unit: policy.unit,
        });
    }
    Ok(output)
}

impl ReadTransaction {
    /// Latest published history timestamp in this Rocks snapshot, not an external wall-clock sample.
    #[cfg(test)]
    pub(crate) fn history_time(&self) -> Result<Option<HistoryTime>> {
        let bytes = self.snapshot.get(CLOCK).map_err(io::Error::other)?;
        bytes
            .as_deref()
            .map(decode_clock)
            .transpose()
            .map(|clock| clock.map(|(time, _)| time))
    }

    pub(crate) fn history_policies(&self) -> Result<Vec<PolicyInfo>> {
        policies(table::Source::Read(self))
    }
}

impl WriteTransaction {
    #[cfg(test)]
    pub(super) fn pending_history_empty(&self) -> bool {
        self.history.registrations.borrow().is_empty()
            && self.history.policies.borrow().is_empty()
            && self.history.rows.borrow().is_empty()
            && self.history.dropped.borrow().is_empty()
            && self.history.catalog.borrow().is_empty()
            && self.history.catalog_baselines.borrow().is_empty()
    }

    #[cfg(test)]
    pub(crate) fn test_history_empty(&self) -> bool {
        self.pending_history_empty()
    }

    pub(crate) fn history_reject_replaced_target(
        &self,
        table: &str,
        current_id: u64,
        at: u64,
    ) -> Result<()> {
        let prefix = [LIFECYCLE, table.as_bytes(), b"\0"].concat();
        let snapshot = self.try_owned_snapshot()?;
        let point = HistoryTime {
            physical: at,
            logical: 0,
        };
        let mut total = 0usize;
        for entry in snapshot
            .snapshot
            .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
        {
            let (key, value) = entry.map_err(io::Error::other)?;
            if !key.starts_with(&prefix) {
                break;
            }
            total = total.saturating_add(key.len() + value.len());
            if total > crate::types::MAX_SCAN || key.len() != prefix.len() + 8 {
                return Err(io::Error::other(
                    "invalid or oversized PITR lifecycle directory",
                ));
            }
            let lifecycle: Lifecycle = serde_json::from_slice(&value).map_err(io::Error::other)?;
            let id = decode_be_u64(&key[prefix.len()..], "invalid PITR lifecycle key")?;
            if lifecycle.table != table || lifecycle.rule.id != id || lifecycle.end_physical == 0 {
                return Err(io::Error::other("invalid PITR lifecycle identity"));
            }
            let end = HistoryTime {
                physical: lifecycle.end_physical,
                logical: lifecycle.end_logical,
            };
            if id != current_id && lifecycle.rule.contains_time(point) && point < end {
                return Err(io::Error::other(
                    "PITR target name belongs to a different table identity",
                ));
            }
        }
        Ok(())
    }

    /// Resolve one deleted lifecycle under its original database policy and
    /// return its rows before any new catalog entry is created.
    pub(crate) fn history_dropped_table(
        &self,
        policy_key: &str,
        table: &str,
        database_id: u64,
        at: u64,
    ) -> Result<DroppedTable> {
        let bytes = self
            .tx
            .get(key(POLICY, policy_key.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("PITR policy does not exist"))?;
        let policy: Policy = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if policy.level != "database"
            || policy.id != database_id
            || namespace(&policy.table)?.0 != namespace(table)?.0
        {
            return Err(io::Error::other("PITR policy target or range mismatch"));
        }
        if at <= policy.created
            || at < range_start(now()?, policy.range_length()?, &policy.unit)?
            || at > now()?
        {
            return Err(io::Error::other("PITR time outside policy range"));
        }
        if self
            .tx
            .get(key(CATALOG_PREFIX, table.as_bytes()))
            .map_err(io::Error::other)?
            .is_some()
        {
            return Err(io::Error::other("PITR target name is already occupied"));
        }
        let point = HistoryTime {
            physical: at,
            logical: 0,
        };
        let prefix = [LIFECYCLE, table.as_bytes(), b"\0"].concat();
        let snapshot = self.try_owned_snapshot()?;
        let mut selected = None;
        let mut lifecycle_bytes = 0usize;
        for entry in snapshot
            .snapshot
            .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
        {
            let (key, value) = entry.map_err(io::Error::other)?;
            if !key.starts_with(&prefix) {
                break;
            }
            lifecycle_bytes = lifecycle_bytes.saturating_add(key.len() + value.len());
            if key.len() != prefix.len() + 8 || lifecycle_bytes > crate::types::MAX_SCAN {
                return Err(io::Error::other("invalid PITR lifecycle key"));
            }
            let lifecycle: Lifecycle = serde_json::from_slice(&value).map_err(io::Error::other)?;
            let id = decode_be_u64(&key[prefix.len()..], "invalid PITR lifecycle key")?;
            let schema: Schema =
                serde_json::from_slice(&lifecycle.rule.schema).map_err(io::Error::other)?;
            if lifecycle.table != table
                || lifecycle.rule.id != id
                || schema.id != Some(id)
                || schema.database_id.is_none()
                || lifecycle.end_physical == 0
            {
                return Err(io::Error::other("invalid PITR lifecycle identity"));
            }
            if schema.database_id != Some(database_id) {
                continue;
            }
            let end = HistoryTime {
                physical: lifecycle.end_physical,
                logical: lifecycle.end_logical,
            };
            if lifecycle.rule.contains_time(point) && point < end {
                if selected.is_some() {
                    return Err(io::Error::other("ambiguous PITR lifecycle"));
                }
                selected = Some((id, schema));
            }
        }
        let (id, schema) = selected
            .ok_or_else(|| io::Error::other("PITR table does not exist at requested time"))?;
        validate_shape(self, table, &schema)?;
        let prefix = [VERSION, &id.to_be_bytes()].concat();
        let mut keys = BTreeSet::new();
        for entry in snapshot
            .snapshot
            .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
        {
            let (key, _) = entry.map_err(io::Error::other)?;
            let Some(suffix) = key.strip_prefix(prefix.as_slice()) else {
                break;
            };
            let separator = suffix
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| io::Error::other("invalid history version key"))?;
            if suffix.len() != separator + 17 {
                return Err(io::Error::other("invalid history version key"));
            }
            let row = std::str::from_utf8(&suffix[..separator]).map_err(io::Error::other)?;
            if !row.starts_with(&format!("{table}/")) {
                return Err(io::Error::other("history row table mismatch"));
            }
            keys.insert(row.to_owned());
            if keys.len() > crate::types::MAX_SCAN / 64 {
                return Err(io::Error::other("PITR restore exceeds row budget"));
            }
        }
        let mut rows = Vec::new();
        let mut total = 0usize;
        for row in keys {
            let value = match snapshot.history_preimage(id, &row, point)? {
                Some(value) => value,
                None => self
                    .column_history_bridge()?
                    .column_visible_history_row(self, table, &schema, &row)
                    .map_err(|error| io::Error::other(error.message))?,
            };
            if let Some(bytes) = value {
                total = total.saturating_add(row.len() + bytes.len());
                if total > crate::types::MAX_SCAN {
                    return Err(io::Error::other("PITR restore exceeds byte budget"));
                }
                let decoded: crate::types::Row =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                if decoded.len() != schema.fields.len()
                    || !valid_historical_identity(
                        self.column_history_bridge()?,
                        table,
                        &schema,
                        &decoded,
                        &row,
                    )?
                {
                    return Err(io::Error::other("invalid historical row identity"));
                }
                rows.push((row, bytes));
            }
        }
        Ok(DroppedTable { schema, rows })
    }
    pub(super) fn is_history_hierarchy_enabled(&self) -> Result<bool> {
        history_enabled(self)
    }
    pub(crate) fn history_policies(&self) -> Result<Vec<PolicyInfo>> {
        policies(table::Source::Write(self))
    }
}

fn valid_historical_identity(
    bridge: &dyn ColumnHistoryBridge,
    table: &str,
    schema: &Schema,
    row: &crate::types::Row,
    key: &str,
) -> Result<bool> {
    if schema.primary.is_empty() {
        let Some(encoded) = key.strip_prefix(&format!("{table}/")) else {
            return Ok(false);
        };
        if encoded.len() != 16
            || !encoded
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Ok(false);
        }
        let id = (u64::from_str_radix(encoded, 16).map_err(io::Error::other)? ^ (1 << 63)) as i64;
        Ok(id > 0)
    } else {
        Ok(bridge
            .primary_row_key(table, schema, row)
            .map_err(|e| io::Error::other(e.message))?
            == key)
    }
}

fn validate_shape(tx: &WriteTransaction, table: &str, schema: &Schema) -> Result<()> {
    if schema.view
        || !schema.indexes.is_empty()
        || !schema.foreign_keys.is_empty()
        || schema.fields.iter().any(|field| field.auto_increment)
        || (!schema.primary.is_empty()
            && !schema
                .single_primary()
                .and_then(|i| schema.fields.get(i))
                .is_some_and(|field| field.kind.is_integer()))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported history table shape",
        ));
    }
    // Catalog keys of other tenants have a disjoint namespace. Foreign-key
    // targets are logical db.table names within their own tenant.
    let (namespace, logical) = if table.starts_with('\x01') {
        let (prefix, name) = table
            .split_once('/')
            .ok_or_else(|| io::Error::other("invalid tenant key"))?;
        (format!("{prefix}/"), name)
    } else {
        (String::new(), table)
    };
    for item in tx.tx.iterator(IteratorMode::From(
        CATALOG_PREFIX,
        rocksdb::Direction::Forward,
    )) {
        let (key, value) = item.map_err(io::Error::other)?;
        let Some(name) = key.strip_prefix(CATALOG_PREFIX) else {
            break;
        };
        let name = std::str::from_utf8(name).map_err(io::Error::other)?;
        let same_tenant = if namespace.is_empty() {
            !name.starts_with('\x01')
        } else {
            name.starts_with(&namespace)
        };
        if same_tenant {
            let other: Schema = serde_json::from_slice(&value).map_err(io::Error::other)?;
            if other
                .foreign_keys
                .iter()
                .any(|fk| fk.foreign_table == logical)
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "history table has an inbound foreign key",
                ));
            }
        }
    }
    Ok(())
}

impl WriteTransaction {
    /// Validate published metadata before accepting writes. Never infer
    /// a policy range or a table creation point from a different record.
    pub(crate) fn validate_history_directory(&self) -> Result<()> {
        let enabled = history_enabled(self)?;
        let clock = self.tx.get(CLOCK).map_err(io::Error::other)?;
        let policies = policy_entries(table::Source::Write(self))?;
        if enabled != clock.is_some() || (!policies.is_empty() && !enabled) {
            return Err(io::Error::other("incomplete PITR directory"));
        }
        let Some(bytes) = clock else { return Ok(()) };
        let (time, _) = decode_clock(&bytes)?;
        for (k, policy) in policies {
            policy.range_length()?;
            if policy.uuid.is_empty()
                || policy.account_name.is_empty()
                || policy.created > time.physical
                || policy.modified > time.physical
            {
                return Err(io::Error::other("invalid PITR policy metadata"));
            }
            match policy.level.as_str() {
                "database" => {
                    let baseline = self
                        .tx
                        .get(key(CATALOG_BASELINE, &k[POLICY.len()..]))
                        .map_err(io::Error::other)?;
                    if !baseline.is_some_and(|v| v.len() == 12 && v.as_slice() <= &bytes[..12]) {
                        return Err(io::Error::other("invalid PITR catalog baseline"));
                    }
                }
                "table" => {
                    let rule = self
                        .tx
                        .get(key(RULE, policy.table.as_bytes()))
                        .map_err(io::Error::other)?
                        .ok_or_else(|| io::Error::other("missing history rule"))?;
                    if decode_rule(&rule)?.id != policy.id {
                        return Err(io::Error::other("history table identity mismatch"));
                    }
                }
                "account" => {}
                _ => return Err(io::Error::other("invalid PITR policy level")),
            }
        }
        Ok(())
    }

    /// Called by the catalog owner after inserting a new object and before rows are written.
    pub(super) fn history_new_table(&self, physical: &str, schema: &Schema) -> Result<()> {
        let entries = policy_entries(table::Source::Write(self))?;
        let mut protected = false;
        for (_, p) in &entries {
            protected |= covers(p, physical, schema)?;
        }
        if !protected {
            return Ok(());
        }
        if let Err(error) = validate_shape(self, physical, schema) {
            if error.kind() == io::ErrorKind::Unsupported {
                return Ok(());
            }
            return Err(error);
        }
        self.ensure_table_history(
            physical,
            schema
                .id
                .ok_or_else(|| io::Error::other("missing history table identity"))?,
        )
    }

    fn ensure_table_history(&self, table: &str, id: u64) -> Result<()> {
        if let Some(bytes) = self
            .tx
            .get(key(RULE, table.as_bytes()))
            .map_err(io::Error::other)?
        {
            let rule = decode_rule(&bytes)?;
            let schema = self
                .tx
                .get(key(CATALOG_PREFIX, table.as_bytes()))
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing history table"))?;
            if rule.id != id || rule.schema != schema {
                return Err(io::Error::other("history table identity or schema changed"));
            }
            Ok(())
        } else {
            self.register_history(table, id)
        }
    }

    fn catalog_tables(&self) -> Result<Vec<(String, Schema)>> {
        let mut tables = Vec::new();
        let mut total = 0usize;
        for item in self.tx.iterator(IteratorMode::From(
            CATALOG_PREFIX,
            rocksdb::Direction::Forward,
        )) {
            let (key, value) = item.map_err(io::Error::other)?;
            let Some(name) = key.strip_prefix(CATALOG_PREFIX) else {
                break;
            };
            total = total.saturating_add(name.len()).saturating_add(value.len());
            if total > crate::types::MAX_SCAN {
                return Err(io::Error::other("PITR catalog exceeds scan budget"));
            }
            tables.push((
                std::str::from_utf8(name)
                    .map_err(io::Error::other)?
                    .to_owned(),
                serde_json::from_slice(&value).map_err(io::Error::other)?,
            ));
        }
        Ok(tables)
    }

    pub(crate) fn history_check_database_drop(&self, tenant: u64, database_id: u64) -> Result<()> {
        for (_, policy) in policy_entries(table::Source::Write(self))? {
            let (target, _) = namespace(&policy.table)?;
            if target == tenant
                && (policy.level == "account"
                    || (policy.level == "database" && policy.id == database_id))
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    HistoryProtectedDdl,
                ));
            }
            if target == tenant && policy.level == "table" {
                let schema = self
                    .tx
                    .get(key(CATALOG_PREFIX, policy.table.as_bytes()))
                    .map_err(io::Error::other)?;
                let protected_database = match schema {
                    Some(bytes) => {
                        let schema: Schema =
                            serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                        schema.database_id.is_none() || schema.database_id == Some(database_id)
                    }
                    None => true,
                };
                if protected_database {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        HistoryProtectedDdl,
                    ));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn history_check_account_drop(&self, tenant: u64) -> Result<()> {
        for (key, policy) in policy_entries(table::Source::Write(self))? {
            let owner =
                namespace(std::str::from_utf8(&key[POLICY.len()..]).map_err(io::Error::other)?)?.0;
            if namespace(&policy.table)?.0 == tenant || owner == tenant {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    HistoryProtectedDdl,
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn history_policy_exists(&self, policy: &str) -> Result<bool> {
        let _visible = self
            .lease
            .0
            .visibility
            .try_read()
            .inspect_err(|_| self.poisoned.set(true))?;
        self.tx
            .get(key(POLICY, policy.as_bytes()))
            .map(|v| v.is_some())
            .map_err(io::Error::other)
    }

    pub(crate) fn history_registered(&self, table: &str) -> Result<bool> {
        let _visible = self
            .lease
            .0
            .visibility
            .try_read()
            .inspect_err(|_| self.poisoned.set(true))?;
        self.tx
            .get(key(RULE, table.as_bytes()))
            .map(|rule| rule.is_some())
            .map_err(io::Error::other)
    }

    pub(crate) fn history_check_drop(&self, table: &str) -> Result<()> {
        let Some(bytes) = self
            .tx
            .get(key(CATALOG_PREFIX, table.as_bytes()))
            .map_err(io::Error::other)?
        else {
            return Ok(());
        };
        let schema: Schema = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        let registered = self.history_registered(table)?;
        for (_, policy) in policy_entries(table::Source::Write(self))? {
            if covers(&policy, table, &schema)? && !registered {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "PITR cannot drop a covered table without supported history",
                ));
            }
        }
        Ok(())
    }

    /// Called only by the ordinary DROP owner after its row cleanup. Returns
    /// false for unregistered tables so the normal catalog owner handles them.
    pub(crate) fn history_drop_catalog(&self, table: &str, database_id: u64) -> Result<bool> {
        let rule_key = key(RULE, table.as_bytes());
        let Some(bytes) = self.tx.get(&rule_key).map_err(io::Error::other)? else {
            return Ok(false);
        };
        if self.history.registrations.borrow().contains(&rule_key) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PITR cannot drop a table registered in the same transaction",
            ));
        }
        let rule = decode_rule(&bytes)?;
        let catalog_key = key(CATALOG_PREFIX, table.as_bytes());
        let current = self
            .tx
            .get(&catalog_key)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("history table missing"))?;
        if current.as_slice() != rule.schema.as_slice() {
            return Err(io::Error::other("history table identity or schema changed"));
        }
        let schema: Schema = serde_json::from_slice(&rule.schema).map_err(io::Error::other)?;
        if schema.id != Some(rule.id) || schema.database_id != Some(database_id) {
            return Err(io::Error::other("history database identity mismatch"));
        }
        validate_shape(self, table, &schema)?;
        let mut database_policy = false;
        for (_, policy) in policy_entries(table::Source::Write(self))? {
            if covers(&policy, table, &schema)? {
                if policy.level == "table" {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        HistoryProtectedDdl,
                    ));
                }
                database_policy |= policy.level == "database";
            }
        }
        if !database_policy {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                HistoryProtectedDdl,
            ));
        }
        let lifecycle_key = [LIFECYCLE, table.as_bytes(), b"\0", &rule.id.to_be_bytes()].concat();
        if self
            .tx
            .get(&lifecycle_key)
            .map_err(io::Error::other)?
            .is_some()
        {
            return Err(io::Error::other("duplicate PITR lifecycle identity"));
        }
        let lifecycle = Lifecycle {
            table: table.to_owned(),
            rule,
            end_physical: 0,
            end_logical: 0,
        };
        self.physical_put(
            &lifecycle_key,
            serde_json::to_vec(&lifecycle).map_err(io::Error::other)?,
        )?;
        self.physical_delete(rule_key)?;
        self.record_catalog_preimage(table.as_bytes(), Some(&current))?;
        self.physical_delete(catalog_key)?;
        self.history.dropped.borrow_mut().push(lifecycle_key);
        #[cfg(test)]
        crate::ownership::checkpoint("pitr_drop_lifecycle")
            .map_err(|e| io::Error::other(e.message))?;
        Ok(true)
    }

    /// Register the catalog's exact physical table identity in this transaction.
    pub(crate) fn register_history(&self, table: &str, id: u64) -> Result<()> {
        if table.is_empty() || table.as_bytes().contains(&0) || table.ends_with('/') {
            return Err(io::Error::other("invalid history table key"));
        }
        let rule_key = key(RULE, table.as_bytes());
        if self.tx.get(&rule_key).map_err(io::Error::other)?.is_some() {
            return Err(io::Error::other("history already registered"));
        }
        let schema = self
            .tx
            .get(key(CATALOG_PREFIX, table.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing history table"))?;
        let parsed: Schema = serde_json::from_slice(&schema).map_err(io::Error::other)?;
        if parsed.id != Some(id) || id == 0 {
            return Err(io::Error::other("history table identity mismatch"));
        }
        validate_shape(self, table, &parsed)?;
        self.physical_put(HISTORY_MARKER, HISTORY_VERSION)?;
        let rule = Rule {
            id,
            baseline: 0,
            baseline_logical: 0,
            schema: schema.to_vec(),
        };
        self.physical_put(
            &rule_key,
            serde_json::to_vec(&rule).map_err(io::Error::other)?,
        )?;
        self.history.registrations.borrow_mut().push(rule_key);
        self.history.enabled.set(Some(true));
        Ok(())
    }

    pub(crate) fn create_history_policy(&self, policy: NewHistoryPolicy<'_>) -> Result<()> {
        let NewHistoryPolicy {
            policy_key,
            table,
            id,
            length,
            unit,
            if_not_exists,
            account_name,
            level,
        } = policy;
        let policy_key = key(POLICY, policy_key.as_bytes());
        if self
            .tx
            .get(&policy_key)
            .map_err(io::Error::other)?
            .is_some()
        {
            return if if_not_exists {
                Ok(())
            } else {
                Err(io::Error::other(PolicyConflict::Name))
            };
        }
        if !(1..=100).contains(&length) || !["h", "d", "mo", "y"].contains(&unit) {
            return Err(io::Error::other("invalid PITR range"));
        }
        if !["account", "database", "table"].contains(&level) {
            return Err(io::Error::other("invalid PITR policy level"));
        }
        let (owner, _) =
            namespace(std::str::from_utf8(&policy_key[POLICY.len()..]).map_err(io::Error::other)?)?;
        for (key, existing) in policy_entries(table::Source::Write(self))? {
            let (creator, _) =
                namespace(std::str::from_utf8(&key[POLICY.len()..]).map_err(io::Error::other)?)?;
            if creator == owner && existing.level == level && existing.table == table {
                return Err(io::Error::other(PolicyConflict::Target));
            }
        }
        let policy = Policy {
            table: table.to_owned(),
            id,
            length,
            unit: unit.to_owned(),
            // Filled at the serialization point before this transaction can commit.
            uuid: String::new(),
            created: 0,
            modified: 0,
            account_name: account_name.to_owned(),
            level: level.to_owned(),
        };
        if level == "table" {
            if self.history_registered(table)? {
                let schema = self
                    .tx
                    .get(key(CATALOG_PREFIX, table.as_bytes()))
                    .map_err(io::Error::other)?
                    .ok_or_else(|| io::Error::other("missing history table"))?;
                validate_shape(
                    self,
                    table,
                    &serde_json::from_slice(&schema).map_err(io::Error::other)?,
                )?;
                self.ensure_table_history(table, id)?;
            } else {
                self.register_history(table, id)?;
            }
        } else {
            for (physical, schema) in self.catalog_tables()? {
                if !covers(&policy, &physical, &schema)? {
                    continue;
                }
                if let Err(error) = validate_shape(self, &physical, &schema) {
                    if error.kind() == io::ErrorKind::Unsupported {
                        continue;
                    }
                    return Err(error);
                }
                self.ensure_table_history(
                    &physical,
                    schema
                        .id
                        .ok_or_else(|| io::Error::other("missing history table identity"))?,
                )?;
            }
        }
        self.history.policies.borrow_mut().push(policy_key.clone());
        if level == "database" {
            self.history
                .catalog_baselines
                .borrow_mut()
                .push(policy_key.clone());
        }
        self.physical_put(
            policy_key,
            serde_json::to_vec(&policy).map_err(io::Error::other)?,
        )
    }

    pub(crate) fn alter_history_policy(
        &self,
        policy: &str,
        length: u32,
        unit: &str,
        if_exists: bool,
    ) -> Result<()> {
        if length > 100 || !["h", "d", "mo", "y"].contains(&unit) {
            return Err(io::Error::other("invalid PITR range"));
        }
        let policy_key = key(POLICY, policy.as_bytes());
        let Some(bytes) = self.tx.get(&policy_key).map_err(io::Error::other)? else {
            return if if_exists {
                Ok(())
            } else {
                Err(io::Error::other("PITR policy does not exist"))
            };
        };
        let mut value: Policy = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        value.unit = unit.to_owned();
        value.length = length;
        self.history.policies.borrow_mut().push(policy_key.clone());
        self.physical_put(
            policy_key,
            serde_json::to_vec(&value).map_err(io::Error::other)?,
        )
    }

    pub(crate) fn drop_history_policy(&self, policy: &str, if_exists: bool) -> Result<()> {
        let policy_key = key(POLICY, policy.as_bytes());
        let Some(bytes) = self.tx.get(&policy_key).map_err(io::Error::other)? else {
            return if if_exists {
                Ok(())
            } else {
                Err(io::Error::other("PITR policy does not exist"))
            };
        };
        let value: Policy = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        let remaining = policy_entries(table::Source::Write(self))?
            .into_iter()
            .filter(|(key, _)| *key != policy_key)
            .collect::<Vec<_>>();
        for (physical, schema) in self.catalog_tables()? {
            if !covers(&value, &physical, &schema)? {
                continue;
            }
            let mut protected = false;
            for (_, other) in &remaining {
                protected |= covers(other, &physical, &schema)?;
            }
            if !protected {
                let rule_key = key(RULE, physical.as_bytes());
                if let Some(bytes) = self.tx.get(&rule_key).map_err(io::Error::other)? {
                    if Some(decode_rule(&bytes)?.id) != schema.id {
                        return Err(io::Error::other("history table identity mismatch"));
                    }
                    self.physical_delete(rule_key)?;
                }
            }
        }
        #[cfg(test)]
        crate::ownership::checkpoint("pitr_drop_rule").map_err(|e| io::Error::other(e.message))?;
        self.physical_delete(key(CATALOG_BASELINE, &policy_key[POLICY.len()..]))?;
        self.physical_delete(policy_key)
    }

    pub(crate) fn restore_history_policy(
        &self,
        policy_key: &str,
        table: &str,
        at: u64,
        reserve_row_ids: &mut dyn FnMut(
            &WriteTransaction,
            u64,
        )
            -> crate::types::Result<std::ops::RangeInclusive<u64>>,
    ) -> Result<()> {
        let bytes = self
            .tx
            .get(key(POLICY, policy_key.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("PITR policy does not exist"))?;
        let policy: Policy = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        let schema_bytes = self
            .tx
            .get(key(CATALOG_PREFIX, table.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| {
                io::Error::other(
                    "PITR target table missing; historical directory restore is not implemented",
                )
            })?;
        let schema: Schema = serde_json::from_slice(&schema_bytes).map_err(io::Error::other)?;
        if !covers(&policy, table, &schema)? {
            return Err(io::Error::other("PITR policy target or range mismatch"));
        }
        validate_shape(self, table, &schema)?;
        if !self.history_registered(table)? {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PITR history unavailable for this table lifecycle",
            ));
        }
        if at <= policy.created {
            return Err(io::Error::other("PITR time outside policy baseline"));
        }
        let minimum = range_start(now()?, policy.range_length()?, &policy.unit)?;
        if at < minimum {
            return Err(io::Error::other("PITR time outside policy range"));
        }
        self.restore_history(
            table,
            schema
                .id
                .ok_or_else(|| io::Error::other("missing history table identity"))?,
            at,
            reserve_row_ids,
        )
    }

    /// Restore only when the complete historical catalog equals the current
    /// catalog, including object identities and schema. More complex object
    /// recreation requires the catalog and ownership owners to cooperate.
    pub(crate) fn restore_database_history(
        &self,
        policy_name: &str,
        database: &str,
        database_id: u64,
        at: u64,
        reserve_row_ids: &mut dyn FnMut(
            &WriteTransaction,
            u64,
        )
            -> crate::types::Result<std::ops::RangeInclusive<u64>>,
    ) -> Result<()> {
        let policy_bytes = self
            .tx
            .get(key(POLICY, policy_name.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("PITR policy does not exist"))?;
        let policy: Policy = serde_json::from_slice(&policy_bytes).map_err(io::Error::other)?;
        if policy.level != "database" || policy.table != database || policy.id != database_id {
            return Err(io::Error::other("PITR policy target or range mismatch"));
        }
        let baseline = self
            .tx
            .get(key(CATALOG_BASELINE, policy_name.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("PITR catalog baseline unavailable"))?;
        if baseline.len() != 12 {
            return Err(io::Error::other("invalid PITR catalog baseline"));
        }
        let baseline = HistoryTime {
            physical: decode_be_u64(&baseline[..8], "invalid PITR catalog baseline")?,
            logical: decode_be_u32(&baseline[8..], "invalid PITR catalog baseline")?,
        };
        let point = HistoryTime {
            physical: at,
            logical: 0,
        };
        if point <= baseline
            || at <= policy.created
            || at < range_start(now()?, policy.range_length()?, &policy.unit)?
            || at > now()?
        {
            return Err(io::Error::other(
                "PITR time outside catalog baseline or policy range",
            ));
        }
        let name_prefix = format!("{database}.");
        let mut current = BTreeMap::new();
        let mut budget = 0usize;
        for (name, schema) in self.catalog_tables()? {
            if !name.starts_with(&name_prefix) {
                continue;
            }
            if schema.database_id != Some(database_id) {
                return Err(io::Error::other("PITR catalog database identity mismatch"));
            }
            let bytes = self
                .tx
                .get(key(CATALOG_PREFIX, name.as_bytes()))
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("PITR catalog changed"))?;
            budget = budget
                .saturating_add(name.len())
                .saturating_add(bytes.len());
            if budget > crate::types::MAX_SCAN {
                return Err(io::Error::other("PITR catalog exceeds budget"));
            }
            current.insert(name.into_bytes(), bytes.to_vec());
        }
        let prefix = [CATALOG_VERSION, name_prefix.as_bytes()].concat();
        let snapshot = self.try_owned_snapshot()?;
        let mut first_after: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
        for entry in snapshot
            .snapshot
            .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
        {
            let (version, value) = entry.map_err(io::Error::other)?;
            if !version.starts_with(&prefix) {
                break;
            }
            budget = budget
                .saturating_add(version.len())
                .saturating_add(value.len());
            if budget > crate::types::MAX_SCAN {
                return Err(io::Error::other("PITR catalog history exceeds budget"));
            }
            let suffix = &version[CATALOG_VERSION.len()..];
            let split = suffix
                .iter()
                .position(|b| *b == 0)
                .ok_or_else(|| io::Error::other("invalid PITR catalog history key"))?;
            if suffix.len() != split + 21 {
                return Err(io::Error::other("invalid PITR catalog history key"));
            }
            let time = HistoryTime {
                physical: decode_be_u64(
                    &suffix[split + 1..split + 9],
                    "invalid PITR catalog history key",
                )?,
                logical: decode_be_u32(
                    &suffix[split + 9..split + 13],
                    "invalid PITR catalog history key",
                )?,
            };
            let old = match value.first() {
                Some(0) if value.len() == 1 => None,
                Some(1) => Some(value[1..].to_vec()),
                _ => return Err(io::Error::other("invalid PITR catalog history value")),
            };
            if time > point {
                first_after.entry(suffix[..split].to_vec()).or_insert(old);
            }
        }
        let mut historical = current.clone();
        for (name, old) in first_after {
            match old {
                Some(bytes) => {
                    historical.insert(name, bytes);
                }
                None => {
                    historical.remove(&name);
                }
            }
        }
        if historical != current {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PITR database catalog changed since the requested time",
            ));
        }
        for (name, bytes) in &historical {
            let name = std::str::from_utf8(name).map_err(io::Error::other)?;
            let schema: Schema = serde_json::from_slice(bytes).map_err(io::Error::other)?;
            if schema.database_id != Some(database_id) || schema.id.is_none() {
                return Err(io::Error::other("invalid PITR historical catalog identity"));
            }
            validate_shape(self, name, &schema)?;
            let rule_bytes = self
                .tx
                .get(key(RULE, name.as_bytes()))
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "PITR table history unavailable")
                })?;
            let rule = decode_rule(&rule_bytes)?;
            if Some(rule.id) != schema.id || rule.schema != *bytes || !rule.contains_time(point) {
                return Err(io::Error::other("PITR table identity or baseline mismatch"));
            }
            self.history_reject_replaced_target(name, rule.id, at)?;
        }
        for name in historical.keys() {
            self.restore_history_policy(
                policy_name,
                std::str::from_utf8(name).map_err(io::Error::other)?,
                at,
                reserve_row_ids,
            )?;
        }
        Ok(())
    }

    /// Reconstruct all row identities while holding the same single-writer
    /// transaction used for publishing the restored rows. Caller must abort on
    /// any error. This deliberately excludes indexed and dependent tables.
    pub(crate) fn restore_history(
        &self,
        table: &str,
        id: u64,
        at: u64,
        reserve_row_ids: &mut dyn FnMut(
            &WriteTransaction,
            u64,
        )
            -> crate::types::Result<std::ops::RangeInclusive<u64>>,
    ) -> Result<()> {
        let rule_bytes = self
            .tx
            .get(key(RULE, table.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("history table not registered"))?;
        let rule = decode_rule(&rule_bytes)?;
        let current_schema = self
            .tx
            .get(key(CATALOG_PREFIX, table.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("history table missing"))?;
        if rule.id != id || current_schema.as_slice() != rule.schema.as_slice() {
            return Err(io::Error::other("history table identity or schema changed"));
        }
        let schema: Schema = serde_json::from_slice(&current_schema).map_err(io::Error::other)?;
        validate_shape(self, table, &schema)?;
        if !rule.contains_time(HistoryTime {
            physical: at,
            logical: 0,
        }) || at > now()?
        {
            return Err(io::Error::other("history time outside available baseline"));
        }
        let snapshot = self.try_owned_snapshot()?;
        let mut keys = BTreeSet::new();
        let row_prefix = format!("{table}/");
        let version_prefix = [VERSION, &id.to_be_bytes()].concat();
        for item in snapshot.snapshot.iterator(IteratorMode::From(
            &version_prefix,
            rocksdb::Direction::Forward,
        )) {
            let (key, _) = item.map_err(io::Error::other)?;
            let Some(suffix) = key.strip_prefix(version_prefix.as_slice()) else {
                break;
            };
            let Some(separator) = suffix.iter().position(|&b| b == 0) else {
                return Err(io::Error::other("invalid history version key"));
            };
            if suffix.len() != separator + 17 {
                return Err(io::Error::other("invalid history version key"));
            }
            let row = std::str::from_utf8(&suffix[..separator]).map_err(io::Error::other)?;
            if !row.starts_with(&row_prefix) {
                return Err(io::Error::other("history row table mismatch"));
            }
            let stamp = decode_be_u64(
                &suffix[separator + 1..separator + 9],
                "invalid history version key",
            )?;
            if stamp >= at {
                keys.insert(row.to_owned());
                if keys.len() > crate::types::MAX_SCAN / 64 {
                    return Err(io::Error::other("PITR restore exceeds row budget"));
                }
            }
        }
        if let Some(table_id) = schema.id
            && self
                .column_history_bridge()?
                .is_column_history_table(self, table, table_id)
                .map_err(|error| io::Error::other(error.message))?
        {
            // Unchanged column rows are not in the version log.
            // Their current values are the baseline.
            self.column_history_bridge()?
                .collect_column_history_keys(self, table, &schema, &mut keys)
                .map_err(|error| io::Error::other(error.message))?;
        }
        if keys.len() > crate::types::MAX_SCAN / 64 {
            return Err(io::Error::other("PITR restore exceeds row budget"));
        }
        let mut bytes_total = 0usize;
        let mut desired = Vec::with_capacity(keys.len());
        for row in keys {
            let value = snapshot.history_row(table, id, &row, at)?;
            if let Some(bytes) = &value {
                bytes_total = bytes_total.saturating_add(bytes.len() + row.len());
                if bytes_total > crate::types::MAX_SCAN {
                    return Err(io::Error::other("PITR restore exceeds byte budget"));
                }
                let decoded: crate::types::Row =
                    serde_json::from_slice(bytes).map_err(io::Error::other)?;
                if decoded.len() != schema.fields.len()
                    || !valid_historical_identity(
                        self.column_history_bridge()?,
                        table,
                        &schema,
                        &decoded,
                        &row,
                    )?
                {
                    return Err(io::Error::other("invalid historical row identity"));
                }
            }
            desired.push((row, value));
        }
        self.column_history_bridge()?
            .restore_column_history(
                self,
                table,
                &schema,
                &desired,
                &mut |count| reserve_row_ids(self, count),
                &mut || {
                    #[cfg(test)]
                    crate::ownership::checkpoint("pitr_restore_row")?;
                    Ok(())
                },
            )
            .map_err(|error| io::Error::other(error.message))
    }

    fn record_catalog_preimage(&self, name: &[u8], old: Option<&[u8]>) -> Result<()> {
        if !history_enabled(self)? {
            return Ok(());
        }
        if name.is_empty() || name.contains(&0) {
            return Err(io::Error::other("invalid PITR catalog key"));
        }
        let mut catalog = self.history.catalog.borrow_mut();
        if !catalog.contains_key(name) {
            let used = self
                .history
                .catalog_bytes
                .get()
                .saturating_add(name.len())
                .saturating_add(old.map_or(0, <[u8]>::len));
            if used > crate::types::MAX_SCAN {
                return Err(io::Error::other("PITR catalog changes exceed budget"));
            }
            if let Some(inserted) = self.history.statement.borrow_mut().as_mut() {
                inserted.catalog.push(name.to_vec());
            }
            catalog.insert(name.to_vec(), old.map(<[u8]>::to_vec));
            self.history.catalog_bytes.set(used);
        }
        Ok(())
    }

    pub(crate) fn history_write(
        &self,
        prefix: &[u8],
        key_bytes: &[u8],
        old: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<()> {
        if prefix != CATALOG_PREFIX && prefix != ROW_PREFIX {
            return Ok(());
        }
        let enabled = match self.history.enabled.get() {
            Some(enabled) => enabled,
            None => {
                let enabled = history_enabled(self)?;
                self.history.enabled.set(Some(enabled));
                enabled
            }
        };
        if !enabled {
            return Ok(());
        }
        if prefix == CATALOG_PREFIX {
            if let Some(bytes) = self
                .tx
                .get(key(RULE, key_bytes))
                .map_err(io::Error::other)?
            {
                let rule = decode_rule(&bytes)?;
                if new != Some(rule.schema.as_slice()) {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        HistoryProtectedDdl,
                    ));
                }
            }
            self.record_catalog_preimage(key_bytes, old)?;
            return Ok(());
        }
        let Some(separator) = key_bytes.iter().rposition(|&b| b == b'/') else {
            return Ok(());
        };
        let Some(bytes) = self
            .tx
            .get(key(RULE, &key_bytes[..separator]))
            .map_err(io::Error::other)?
        else {
            return Ok(());
        };
        if key_bytes.contains(&0) {
            return Err(io::Error::other("invalid history row key"));
        }
        let rule_id = self.history.row_rule_id(bytes)?;
        let column_old = if old.is_none() {
            let table = std::str::from_utf8(&key_bytes[..separator])
                .map_err(|_| io::Error::other("invalid history row key"))?;
            let row = std::str::from_utf8(key_bytes)
                .map_err(|_| io::Error::other("invalid history row key"))?;
            self.column_history_bridge()?
                .column_history_value(self.column_read_snapshot(), table, row)
                .map_err(|error| io::Error::other(error.message))?
        } else {
            None
        };
        let old = old.or(column_old.as_deref());
        let key = (rule_id, key_bytes.to_vec());
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.history.rows.borrow_mut().entry(key.clone())
        {
            if let Some(inserted) = self.history.statement.borrow_mut().as_mut() {
                inserted.rows.push(key);
            }
            entry.insert(old.map(<[u8]>::to_vec));
        }
        Ok(())
    }

    pub(super) fn finish_history(&self) -> Result<()> {
        let registrations = self.history.registrations.borrow();
        let policies = self.history.policies.borrow();
        let rows = self.history.rows.borrow();
        let dropped = self.history.dropped.borrow();
        let catalog = self.history.catalog.borrow();
        let catalog_baselines = self.history.catalog_baselines.borrow();
        if registrations.is_empty()
            && policies.is_empty()
            && rows.is_empty()
            && dropped.is_empty()
            && catalog.is_empty()
            && catalog_baselines.is_empty()
        {
            return Ok(());
        }
        #[cfg(not(test))]
        let stamp = now()?;
        #[cfg(test)]
        let stamp = match self.history_test_clock {
            Some(stamp) => stamp,
            None => now()?,
        };
        let previous = self.tx.get(CLOCK).map_err(io::Error::other)?;
        let (last, sequence) = match previous {
            Some(bytes) => decode_clock(&bytes)?,
            None => (
                HistoryTime {
                    physical: 0,
                    logical: 0,
                },
                0,
            ),
        };
        // MO records policy timestamps in wall time. The logical clock
        // orders commits even when the wall clock moves backwards.
        let wall_stamp = stamp;
        let hlc = HistoryTime::advance(last, wall_stamp)?;
        let stamp = hlc.physical;
        let sequence = sequence
            .checked_add(1)
            .ok_or_else(|| io::Error::other("history sequence exhausted"))?;
        let mut clock = [0u8; 20];
        clock[..8].copy_from_slice(&stamp.to_be_bytes());
        clock[8..12].copy_from_slice(&hlc.logical.to_be_bytes());
        clock[12..].copy_from_slice(&sequence.to_be_bytes());
        self.physical_put(CLOCK, clock)?;
        self.physical_put(HISTORY_MARKER, HISTORY_VERSION)?;
        for rule_key in registrations.iter() {
            let bytes = self
                .tx
                .get(rule_key)
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing history rule"))?;
            let mut rule = decode_rule(&bytes)?;
            rule.baseline = stamp;
            rule.baseline_logical = hlc.logical;
            self.physical_put(
                rule_key,
                serde_json::to_vec(&rule).map_err(io::Error::other)?,
            )?;
        }
        for lifecycle_key in dropped.iter() {
            let bytes = self
                .tx
                .get(lifecycle_key)
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing PITR lifecycle"))?;
            let mut lifecycle: Lifecycle =
                serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            lifecycle.end_physical = hlc.physical;
            lifecycle.end_logical = hlc.logical;
            self.physical_put(
                lifecycle_key,
                serde_json::to_vec(&lifecycle).map_err(io::Error::other)?,
            )?;
        }
        #[cfg(test)]
        if !dropped.is_empty() {
            crate::ownership::checkpoint("pitr_lifecycle_staged")
                .map_err(|e| io::Error::other(e.message))?;
        }
        #[cfg(test)]
        if !registrations.is_empty() {
            crate::ownership::checkpoint("pitr_registration_staged")
                .map_err(|err| io::Error::other(err.message))?;
        }
        for policy_key in policies.iter() {
            let bytes = self
                .tx
                .get(policy_key)
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing PITR policy"))?;
            let mut policy: Policy = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            if policy.uuid.is_empty() {
                policy.created = wall_stamp;
                let ms = wall_stamp / 1_000_000;
                if ms >= 1 << 48 {
                    return Err(io::Error::other("PITR clock exceeds UUID range"));
                }
                policy.uuid = format!(
                    "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
                    ms >> 16,
                    ms & 0xffff,
                    sequence >> 52,
                    0x8000 | ((sequence >> 48) & 0xf),
                    sequence & 0xffff_ffff_ffff
                );
            }
            policy.modified = wall_stamp;
            self.physical_put(
                policy_key,
                serde_json::to_vec(&policy).map_err(io::Error::other)?,
            )?;
        }
        for policy_key in catalog_baselines.iter() {
            let name = policy_key
                .strip_prefix(POLICY)
                .ok_or_else(|| io::Error::other("invalid PITR policy key"))?;
            self.physical_put(
                key(CATALOG_BASELINE, name),
                [
                    hlc.physical.to_be_bytes().as_slice(),
                    hlc.logical.to_be_bytes().as_slice(),
                ]
                .concat(),
            )?;
        }
        #[cfg(test)]
        if !catalog_baselines.is_empty() {
            crate::ownership::checkpoint("pitr_catalog_baseline_staged")
                .map_err(|err| io::Error::other(err.message))?;
        }
        for (name, old) in catalog.iter() {
            let version = [
                CATALOG_VERSION,
                name,
                b"\0",
                &hlc.physical.to_be_bytes(),
                &hlc.logical.to_be_bytes(),
                &sequence.to_be_bytes(),
            ]
            .concat();
            let mut value = vec![u8::from(old.is_some())];
            if let Some(old) = old {
                value.extend_from_slice(old);
            }
            self.physical_put(version, value)?;
        }
        #[cfg(test)]
        if !catalog.is_empty() {
            crate::ownership::checkpoint("pitr_catalog_staged")
                .map_err(|err| io::Error::other(err.message))?;
        }
        #[cfg(test)]
        if !policies.is_empty() {
            crate::ownership::checkpoint("pitr_directory_staged")
                .map_err(|err| io::Error::other(err.message))?;
        }
        for ((id, row), old) in rows.iter() {
            let version = [
                VERSION,
                &id.to_be_bytes(),
                row,
                b"\0",
                &stamp.to_be_bytes(),
                &sequence.to_be_bytes(),
            ]
            .concat();
            let mut value = vec![2 + u8::from(old.is_some())];
            value.extend_from_slice(&hlc.logical.to_be_bytes());
            if let Some(old) = old {
                value.extend_from_slice(old);
            }
            self.physical_put(&version, value)?;
        }
        #[cfg(test)]
        if !rows.is_empty() {
            crate::ownership::checkpoint("pitr_staged")
                .map_err(|err| io::Error::other(err.message))?;
        }
        Ok(())
    }
}

impl ReadTransaction {
    /// Read one physical row as of a committed wall-clock nanosecond.
    pub(crate) fn history_row(
        &self,
        table: &str,
        id: u64,
        row: &str,
        at: u64,
    ) -> Result<Option<Vec<u8>>> {
        self.history_row_at(
            table,
            id,
            row,
            HistoryTime {
                physical: at,
                logical: 0,
            },
        )
    }

    pub(crate) fn history_row_at(
        &self,
        table: &str,
        id: u64,
        row: &str,
        at: HistoryTime,
    ) -> Result<Option<Vec<u8>>> {
        let bytes = self
            .snapshot
            .get(key(RULE, table.as_bytes()))
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("history table not registered"))?;
        let rule = decode_rule(&bytes)?;
        if id != rule.id || !row.starts_with(&format!("{table}/")) || row.as_bytes().contains(&0) {
            return Err(io::Error::other("history table identity mismatch"));
        }
        if !rule.contains_time(at) || at.physical > now()? {
            return Err(io::Error::other("history time outside available baseline"));
        }
        if let Some(old) = self.history_preimage(id, row, at)? {
            return Ok(old);
        }
        self.column_history_bridge()?
            .column_history_value(self, table, row)
            .map_err(|error| io::Error::other(error.message))
    }

    fn history_preimage(
        &self,
        id: u64,
        row: &str,
        at: HistoryTime,
    ) -> Result<Option<Option<Vec<u8>>>> {
        let prefix = [VERSION, &id.to_be_bytes(), row.as_bytes(), b"\0"].concat();
        for item in self
            .snapshot
            .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
        {
            let (key, value) = item.map_err(io::Error::other)?;
            if !key.starts_with(&prefix) {
                break;
            }
            if key.len() != prefix.len() + 16 {
                return Err(io::Error::other("invalid history version key"));
            }
            let time = decode_be_u64(
                &key[prefix.len()..prefix.len() + 8],
                "invalid history version key",
            )?;
            if time < at.physical {
                continue;
            }
            let (logical, old) = match value.first() {
                Some(2) if value.len() == 5 => (
                    decode_be_u32(&value[1..5], "invalid history version value")?,
                    None,
                ),
                Some(3) if value.len() > 5 => (
                    decode_be_u32(&value[1..5], "invalid history version value")?,
                    Some(&value[5..]),
                ),
                _ => return Err(io::Error::other("invalid history version value")),
            };
            if (HistoryTime {
                physical: time,
                logical,
            }) > at
            {
                return Ok(Some(old.map(<[u8]>::to_vec)));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::Engine,
        storage::{CATALOG, row_key},
        types::Cell,
    };

    #[test]
    fn row_rule_cache_observes_changes_and_statement_end() -> Result<()> {
        let pending = Pending::default();
        let rule = |id| {
            serde_json::to_vec(&Rule {
                id,
                baseline: 1,
                baseline_logical: 0,
                schema: vec![1],
            })
            .unwrap()
        };
        for rollback in [true, false] {
            let checkpoint = pending.begin_statement()?;
            assert_eq!(pending.row_rule_id(rule(4))?, 4);
            let cached = || {
                pending
                    .statement
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .last_rule
                    .as_ref()
                    .unwrap()
                    .0
                    .as_ptr()
            };
            let first = cached();
            assert_eq!(pending.row_rule_id(rule(4))?, 4);
            assert_eq!(first, cached());
            assert!(pending.row_rule_id(b"bad".to_vec()).is_err());
            assert_eq!(pending.row_rule_id(rule(5))?, 5);
            pending.end_statement(checkpoint, rollback)?;
            assert!(pending.statement.borrow().is_none());
        }
        Ok(())
    }

    #[test]
    fn v7_catalog_statement_undo_preserves_prior_preimages() -> Result<()> {
        let pending = Pending::default();
        pending.catalog.borrow_mut().insert(b"prior".to_vec(), None);
        pending.catalog_bytes.set(5);
        pending
            .catalog_baselines
            .borrow_mut()
            .push(b"prior".to_vec());
        let checkpoint = pending.begin_statement()?;
        pending.catalog.borrow_mut().insert(b"later".to_vec(), None);
        pending.catalog_bytes.set(10);
        pending
            .catalog_baselines
            .borrow_mut()
            .push(b"later".to_vec());
        pending
            .statement
            .borrow_mut()
            .as_mut()
            .unwrap()
            .catalog
            .push(b"later".to_vec());
        pending.end_statement(checkpoint, true)?;
        assert_eq!(
            *pending.catalog.borrow(),
            BTreeMap::from([(b"prior".to_vec(), None)])
        );
        assert_eq!(pending.catalog_bytes.get(), 5);
        assert_eq!(*pending.catalog_baselines.borrow(), vec![b"prior".to_vec()]);
        Ok(())
    }

    #[test]
    fn v7_catalog_pending_rolls_back_with_protected_drop_savepoint() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-v7-savepoint-{}-{}",
            std::process::id(),
            now()?
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(v INT)", &[], false)
                .unwrap();
            session
                .execute("CREATE PITR p FOR DATABASE default RANGE 1 'h'", &[], false)
                .unwrap();
        }
        let db = Database::builder().open(root.join("mors.rocks"))?;
        let tx = db.begin_write()?;
        let bytes = tx
            .tx
            .get(key(CATALOG_PREFIX, b"default.t"))
            .map_err(io::Error::other)?
            .unwrap();
        let schema: Schema = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        let result: crate::types::Result<()> = tx.history_drop_statement("default.t", || {
            assert!(
                tx.history_drop_catalog("default.t", schema.database_id.unwrap())
                    .unwrap()
            );
            assert_eq!(tx.history.catalog.borrow().len(), 1);
            Err(crate::types::Error::unsupported("injected rollback"))
        });
        assert!(result.is_err());
        assert!(tx.history.catalog.borrow().is_empty());
        assert_eq!(tx.history.catalog_bytes.get(), 0);
        assert!(
            tx.tx
                .get(key(CATALOG_PREFIX, b"default.t"))
                .map_err(io::Error::other)?
                .is_some()
        );
        tx.commit()?;
        let read = db.begin_read()?;
        assert!(
            read.snapshot
                .iterator(IteratorMode::From(
                    CATALOG_VERSION,
                    rocksdb::Direction::Forward
                ))
                .next()
                .transpose()
                .map_err(io::Error::other)?
                .is_none_or(|(key, _)| !key.starts_with(CATALOG_VERSION))
        );
        drop(read);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn database_pitr_requires_a_catalog_baseline_even_without_a_primary_key() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-baseline-{}-{}",
            std::process::id(),
            now()?
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            for sql in [
                "CREATE TABLE t(v INT)",
                "INSERT INTO t VALUES(7),(7)",
                "CREATE PITR p FOR DATABASE default RANGE 1 'h'",
            ] {
                session.execute(sql, &[], false).unwrap();
            }
        }
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let tx = db.begin_write()?;
            assert!(tx.tx.get(key(RULE, b"default.t")).unwrap().is_some());
            tx.tx
                .delete(key(CATALOG_BASELINE, b"p"))
                .map_err(io::Error::other)?;
            tx.commit()?;
        }
        assert!(
            Engine::open(&root)
                .err()
                .unwrap()
                .message
                .contains("invalid PITR catalog baseline")
        );
        let db = Database::builder().open(root.join("mors.rocks"))?;
        let read = db.begin_read()?;
        assert!(
            read.snapshot
                .get(key(CATALOG_BASELINE, b"p"))
                .unwrap()
                .is_none()
        );
        assert!(
            read.snapshot
                .get(key(RULE, b"default.t"))
                .unwrap()
                .is_some()
        );
        drop((read, db));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn injected_equal_wall_clock_preserves_committed_order_and_sql_target() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-equal-clock-{}-{}",
            std::process::id(),
            now()?
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY,v INT)", &[], false)
                .unwrap();
            session
                .execute("INSERT INTO t VALUES(1,10),(2,20),(3,30)", &[], false)
                .unwrap();
        }
        let path = root.join("mors.rocks");
        let physical = now()? - 1_000_000_000;
        let id;
        let (before, between, after);
        {
            let db = Database::builder().open(&path)?;
            let mut tx = db.begin_write()?;
            let schema: Schema =
                serde_json::from_slice(tx.open_table(CATALOG)?.get("default.t")?.unwrap().value())
                    .unwrap();
            id = schema.id.unwrap();
            let primary_index = schema.primary_id.unwrap();
            tx.register_history("default.t", id)?;
            tx.history_test_clock = Some(physical - 2);
            tx.commit()?;
            let write = |key: i64, value: i64, stamp| -> Result<()> {
                let mut tx = db.begin_write()?;
                let logical = row_key("default.t", key);
                let sort_key = crate::storage::column_format::sort_key_field(
                    &schema.fields[0].kind,
                    &Cell::Int(key),
                )
                .map_err(|e| io::Error::other(e.message))?;
                let (row_id, expected) = {
                    let view = crate::storage::View::Write(&tx, 0, None);
                    let _access = view.column_access();
                    let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(
                        tx.column_read_snapshot(),
                    )?;
                    crate::storage::column_layout::lookup(
                        &read,
                        0,
                        id,
                        primary_index,
                        &sort_key,
                        100,
                        65536,
                    )?
                    .unwrap()
                };
                let new_row = vec![Cell::Int(key), Cell::Int(value)];
                let bytes = serde_json::to_vec(&new_row).unwrap();
                tx.history_write(ROW_PREFIX, logical.as_bytes(), None, Some(bytes.as_slice()))?;
                tx.stage_column_row(
                    0,
                    id,
                    primary_index,
                    crate::rocks::ColumnRowMutation {
                        row_id,
                        expected: Some(expected),
                        sort_key,
                        row: Some(new_row),
                    },
                )
                .map_err(io::Error::other)?;
                tx.history_test_clock = Some(stamp);
                let tx_id = *crate::object_ids::reserve_column_ids_in(
                    &tx,
                    crate::object_ids::ColumnIdKind::Transaction,
                    1,
                )
                .map_err(|e| io::Error::other(e.message))?
                .start();
                match crate::storage::column_mvcc::Publisher::publish_in(
                    tx,
                    tx_id,
                    None,
                    None,
                    |tx, seq| {
                        tx.for_each_column_row(|tenant, table, index, row| {
                            crate::storage::column_layout::commit_row(
                                tx,
                                tenant,
                                table,
                                Some(index),
                                seq,
                                row,
                            )
                        })
                    },
                ) {
                    crate::storage::column_mvcc::CommitOutcome::Committed(_) => Ok(()),
                    crate::storage::column_mvcc::CommitOutcome::Rejected(e)
                    | crate::storage::column_mvcc::CommitOutcome::Unknown(e) => Err(e),
                }
            };
            write(3, 31, physical - 2)?;
            before = db.begin_read()?.history_time()?.unwrap();
            assert_eq!(
                before,
                HistoryTime {
                    physical: physical - 2,
                    logical: 1
                }
            );
            write(2, 21, physical)?;
            between = db.begin_read()?.history_time()?.unwrap();
            write(1, 11, physical)?;
            after = db.begin_read()?.history_time()?.unwrap();
            assert_eq!(
                between,
                HistoryTime {
                    physical,
                    logical: 0
                }
            );
            assert_eq!(
                after,
                HistoryTime {
                    physical,
                    logical: 1
                }
            );
        }
        {
            let db = Database::builder().open(&path)?;
            let read = db.begin_read()?;
            let row = |key, at| -> Result<Vec<Cell>> {
                let bytes = read
                    .history_row_at("default.t", id, &row_key("default.t", key), at)?
                    .unwrap();
                Ok(serde_json::from_slice(&bytes).unwrap())
            };
            assert_eq!(row(1, before)?, vec![Cell::Int(1), Cell::Int(10)]);
            assert_eq!(row(2, before)?, vec![Cell::Int(2), Cell::Int(20)]);
            assert_eq!(row(1, between)?, vec![Cell::Int(1), Cell::Int(10)]);
            assert_eq!(row(2, between)?, vec![Cell::Int(2), Cell::Int(21)]);
            assert_eq!(row(1, after)?, vec![Cell::Int(1), Cell::Int(11)]);
            assert_eq!(row(2, after)?, vec![Cell::Int(2), Cell::Int(21)]);
            // SQL's physical-only target is (physical, 0), not "after all equal wall times".
            let sql_row = read
                .history_row("default.t", id, &row_key("default.t", 1), physical)?
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Vec<Cell>>(&sql_row).unwrap(),
                vec![Cell::Int(1), Cell::Int(10)]
            );
            drop(read);
            let tx = db.begin_write()?;
            tx.restore_history("default.t", id, physical, &mut |tx, count| {
                crate::object_ids::reserve_column_ids_in(
                    tx,
                    crate::object_ids::ColumnIdKind::Row,
                    count,
                )
            })?;
            let tx_id = *crate::object_ids::reserve_column_ids_in(
                &tx,
                crate::object_ids::ColumnIdKind::Transaction,
                1,
            )
            .map_err(|e| io::Error::other(e.message))?
            .start();
            match crate::storage::column_mvcc::Publisher::publish_in(
                tx,
                tx_id,
                None,
                None,
                |tx, seq| {
                    tx.for_each_column_row(|tenant, table, index, row| {
                        crate::storage::column_layout::commit_row(
                            tx,
                            tenant,
                            table,
                            Some(index),
                            seq,
                            row,
                        )
                    })
                },
            ) {
                crate::storage::column_mvcc::CommitOutcome::Committed(_) => {}
                crate::storage::column_mvcc::CommitOutcome::Rejected(e)
                | crate::storage::column_mvcc::CommitOutcome::Unknown(e) => return Err(e),
            }
            let rows = db.begin_read()?;
            let view = crate::storage::View::Read(&rows, 0, None);
            let _access = view.column_access();
            for (key, value) in [(1, 10), (2, 21), (3, 31)] {
                let bytes = crate::storage::column_history_value(
                    &rows,
                    "default.t",
                    &row_key("default.t", key),
                )
                .map_err(|e| io::Error::other(e.message))?
                .unwrap();
                assert_eq!(
                    serde_json::from_slice::<Vec<Cell>>(&bytes).unwrap(),
                    vec![Cell::Int(key), Cell::Int(value)]
                );
            }
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn logical_clock_handles_equal_and_backward_physical_time() -> Result<()> {
        let last = HistoryTime {
            physical: 100,
            logical: 3,
        };
        assert_eq!(
            HistoryTime::advance(last, 100)?,
            HistoryTime {
                physical: 100,
                logical: 4
            }
        );
        assert_eq!(
            HistoryTime::advance(last, 99)?,
            HistoryTime {
                physical: 100,
                logical: 4
            }
        );
        assert_eq!(
            HistoryTime::advance(last, 101)?,
            HistoryTime {
                physical: 101,
                logical: 0
            }
        );
        assert!(
            HistoryTime::advance(
                HistoryTime {
                    physical: 100,
                    logical: u32::MAX
                },
                100
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn policy_range_uses_explicit_units_and_calendar_arithmetic() {
        assert!(
            serde_json::from_str::<Policy>(r#"{"table":"default.t","id":1,"hours":2}"#).is_err()
        );
        for unit in ["h", "d", "mo", "y"] {
            let current = Policy {
                table: "default.t".into(),
                id: 101,
                unit: unit.into(),
                length: 2,
                uuid: "01234567-89ab-7cde-8000-000000000001".into(),
                created: 1,
                modified: 2,
                account_name: "sys".into(),
                level: "table".into(),
            };
            let encoded = serde_json::to_value(&current).unwrap();
            assert!(encoded.get("hours").is_none());
            assert_eq!(encoded["unit"], unit);
            assert_eq!(encoded["length"], 2);
            let mut checked = serde_json::from_value::<Policy>(encoded).unwrap();
            assert_eq!(checked.range_length().unwrap(), 2);
            checked.length = 101;
            assert!(checked.range_length().is_err());
        }
        let ns = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .timestamp_nanos_opt()
                .unwrap() as u64
        };
        assert_eq!(
            range_start(ns("2024-03-31T12:00:00Z"), 1, "mo").unwrap(),
            ns("2024-03-02T12:00:00Z")
        );
        assert_eq!(
            range_start(ns("2024-02-29T12:00:00Z"), 1, "y").unwrap(),
            ns("2023-03-01T12:00:00Z")
        );
        assert_eq!(
            range_start(ns("2024-01-01T12:00:00Z"), 1, "d").unwrap(),
            ns("2023-12-31T12:00:00Z")
        );
        assert_eq!(
            range_start(ns("2024-01-01T12:00:00Z"), 0, "h").unwrap(),
            ns("2024-01-01T12:00:00Z")
        );
        assert!(range_start(ns("2024-01-01T12:00:00Z"), 1, "invalid").is_err());
    }

    #[test]
    fn incomplete_pitr_metadata_is_rejected_without_backfill() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-invalid-{}-{}",
            std::process::id(),
            now()?
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                .unwrap();
            session
                .execute("CREATE PITR p FOR TABLE default t RANGE 1 'h'", &[], false)
                .unwrap();
        }
        for field in [
            "unit",
            "length",
            "uuid",
            "created",
            "modified",
            "account_name",
            "level",
            "baseline_logical",
            "clock",
            "marker",
        ] {
            let damaged = match field {
                "baseline_logical" => key(RULE, b"default.t"),
                "clock" => CLOCK.to_vec(),
                "marker" => HISTORY_MARKER.to_vec(),
                _ => key(POLICY, b"p"),
            };
            let (original, bad) = {
                let db = Database::builder().open(root.join("mors.rocks"))?;
                let tx = db.begin_write()?;
                let bytes = tx.tx.get(&damaged).unwrap().unwrap();
                let bad = match field {
                    "clock" => bytes[..16].to_vec(),
                    "marker" => b"invalid".to_vec(),
                    _ => {
                        let mut record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                        assert!(
                            record.as_object_mut().unwrap().remove(field).is_some(),
                            "{field}"
                        );
                        serde_json::to_vec(&record).unwrap()
                    }
                };
                tx.tx.put(&damaged, &bad).unwrap();
                tx.commit()?;
                (bytes, bad)
            };
            assert!(Engine::open(&root).is_err(), "accepted incomplete {field}");
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let tx = db.begin_write()?;
            assert_eq!(tx.tx.get(&damaged).unwrap().unwrap(), bad);
            tx.tx.put(&damaged, original).unwrap();
            tx.commit()?;
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            let query = "SELECT pitr_id, pitr_length, pitr_unit FROM mo_catalog.mo_pitr";
            let initial = session.execute(query, &[], false).unwrap().rows;
            assert!(matches!(&initial[0][0], Cell::Text(id) if id.len()==36));
            assert_eq!(initial[0][1..], [Cell::Int(1), Cell::Text("h".into())]);
            session
                .execute("ALTER PITR p RANGE 2 'd'", &[], false)
                .unwrap();
            let after = session.execute(query, &[], false).unwrap().rows;
            assert_eq!(
                after,
                vec![vec![
                    initial[0][0].clone(),
                    Cell::Int(2),
                    Cell::Text("d".into())
                ]]
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn malformed_history_format_is_rejected() -> Result<()> {
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let at = now()?;
        let tx = db.begin_write()?;
        let rule = Rule {
            id: 101,
            baseline: at - 1,
            baseline_logical: 0,
            schema: Vec::new(),
        };
        tx.tx
            .put(key(RULE, b"default.t"), serde_json::to_vec(&rule).unwrap())
            .unwrap();
        let row = row_key("default.t", 1);
        let prefix = [VERSION, &101u64.to_be_bytes(), row.as_bytes(), b"\0"].concat();
        tx.tx
            .put([prefix.as_slice(), b"bad"].concat(), [0])
            .unwrap();
        tx.commit()?;
        assert!(
            db.begin_read()?
                .history_row("default.t", 101, &row, at)
                .is_err()
        );
        let tx = db.begin_write()?;
        tx.tx.delete([prefix.as_slice(), b"bad"].concat()).unwrap();
        tx.commit()?;
        for malformed in [vec![0], vec![1, 1], vec![2], vec![3], vec![3, 0, 0, 0, 0]] {
            let tx = db.begin_write()?;
            tx.tx
                .put(
                    [
                        prefix.as_slice(),
                        &(at + 1).to_be_bytes(),
                        &1u64.to_be_bytes(),
                    ]
                    .concat(),
                    malformed,
                )
                .unwrap();
            tx.commit()?;
            assert!(
                db.begin_read()?
                    .history_row("default.t", 101, &row, at)
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn history_fault_child() {
        let path = std::env::var("MORS_TEST_PITR_PATH").expect("missing parent test fixture");
        let engine = Engine::open(std::path::Path::new(&path)).unwrap();
        let mut session = engine.session();
        let error = session
            .execute("UPDATE t SET v=99 WHERE id=1", &[], false)
            .unwrap_err();
        assert!(error.message.contains("injected ownership failure"));
    }

    #[test]
    fn history_staged_fault_and_process_kill_leave_no_partial_commit() -> Result<()> {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for mode in ["fail", "crash", "committed"] {
            let root = std::env::temp_dir().join(format!(
                "mors-history-fault-{}-{mode}-{}",
                std::process::id(),
                now()?
            ));
            {
                let engine = Engine::open(&root).unwrap();
                let mut sql = engine.session();
                sql.execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
                    .unwrap();
                sql.execute("INSERT INTO t VALUES(1,10)", &[], false)
                    .unwrap();
            }
            let data = root.join("mors.rocks");
            let id;
            {
                let db = Database::builder().open(&data)?;
                let tx = db.begin_write()?;
                let schema = tx
                    .open_table(CATALOG)?
                    .get("default.t")?
                    .unwrap()
                    .value()
                    .to_vec();
                id = serde_json::from_slice::<Schema>(&schema)
                    .unwrap()
                    .id
                    .unwrap();
                tx.register_history("default.t", id)?;
                tx.commit()?;
            }
            let cut = now()?;
            let log = root.join("child.log");
            let stage = if mode == "committed" {
                "index_after_commit"
            } else {
                "pitr_staged"
            };
            let mut child = Command::new(std::env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    "rocks::history::tests::history_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_PITR_PATH", &root)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    stage,
                )
                .stdout(Stdio::from(std::fs::File::create(&log)?))
                .spawn()?;
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if mode != "fail"
                    && std::fs::read_to_string(&log)?
                        .contains(&format!("ownership-checkpoint:{stage}"))
                {
                    child.kill()?;
                    child.wait()?;
                    break;
                }
                if let Some(status) = child.try_wait()? {
                    assert!(mode == "fail" && status.success());
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("history fault child timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            {
                let db = Database::builder().open(&data)?;
                let read = db.begin_read()?;
                let row = row_key("default.t", 1);
                let bytes = read.history_row("default.t", id, &row, cut)?.unwrap();
                assert_eq!(
                    serde_json::from_slice::<Vec<Cell>>(&bytes).unwrap(),
                    vec![Cell::Int(1), Cell::Int(10)]
                );
                let current = read.history_row("default.t", id, &row, now()?)?.unwrap();
                assert_eq!(
                    serde_json::from_slice::<Vec<Cell>>(&current).unwrap(),
                    vec![
                        Cell::Int(1),
                        Cell::Int(if mode == "committed" { 99 } else { 10 })
                    ]
                );
                assert_eq!(
                    read.snapshot
                        .iterator(IteratorMode::From(VERSION, rocksdb::Direction::Forward))
                        .map(|x| x.unwrap())
                        .take_while(|(k, _)| k.starts_with(VERSION))
                        .count(),
                    usize::from(mode == "committed")
                );
            }
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn branch_merge_delta_is_recorded_by_existing_history_owner() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-history-branch-{}-{}",
            std::process::id(),
            now()?
        ));
        let cut;
        {
            let engine = Engine::open(&root).unwrap();
            let mut sql = engine.session();
            for query in [
                "CREATE TABLE parent(id INT PRIMARY KEY, v INT)",
                "INSERT INTO parent VALUES(1,10),(2,20)",
                "DATA BRANCH CREATE TABLE child FROM parent",
                "UPDATE child SET v=11 WHERE id=1",
                "DELETE FROM child WHERE id=2",
                "INSERT INTO child VALUES(3,30)",
                "CREATE PITR p FOR TABLE default parent RANGE 1 'h'",
            ] {
                sql.execute(query, &[], false).unwrap();
            }
            cut = now()?;
            sql.execute("DATA BRANCH MERGE child INTO parent", &[], false)
                .unwrap();
        }
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let read = db.begin_read()?;
            let name = "default.parent";
            let schema = read
                .open_table(CATALOG)?
                .get(name)?
                .unwrap()
                .value()
                .to_vec();
            let id = serde_json::from_slice::<Schema>(&schema)
                .unwrap()
                .id
                .unwrap();
            let decode = |bytes: Vec<u8>| serde_json::from_slice::<Vec<Cell>>(&bytes).unwrap();
            assert_eq!(
                decode(read.history_row(name, id, &row_key(name, 1), cut)?.unwrap()),
                vec![Cell::Int(1), Cell::Int(10)]
            );
            assert_eq!(
                decode(read.history_row(name, id, &row_key(name, 2), cut)?.unwrap()),
                vec![Cell::Int(2), Cell::Int(20)]
            );
            assert!(
                read.history_row(name, id, &row_key(name, 3), cut)?
                    .is_none()
            );
            assert_eq!(
                decode(
                    read.history_row(name, id, &row_key(name, 1), now()?)?
                        .unwrap()
                ),
                vec![Cell::Int(1), Cell::Int(11)]
            );
            assert!(
                read.history_row(name, id, &row_key(name, 2), now()?)?
                    .is_none()
            );
            assert_eq!(
                decode(
                    read.history_row(name, id, &row_key(name, 3), now()?)?
                        .unwrap()
                ),
                vec![Cell::Int(3), Cell::Int(30)]
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn sql_history_survives_restart_and_tracks_only_committed_changes() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("mors-history-{}-{}", std::process::id(), now()?));
        {
            let engine = Engine::open(&root).unwrap();
            let mut sql = engine.session();
            for query in [
                "CREATE TABLE t(id INT PRIMARY KEY, v INT)",
                "CREATE TABLE unprotected(id INT PRIMARY KEY, v INT)",
                "INSERT INTO t VALUES(1,NULL)",
                "INSERT INTO unprotected VALUES(1,0)",
            ] {
                sql.execute(query, &[], false).unwrap();
            }
        }
        let name = "default.t";
        let data = root.join("mors.rocks");
        let id;
        {
            let db = Database::builder().open(&data)?;
            let tx = db.begin_write()?;
            let schema = tx.open_table(CATALOG)?.get(name)?.unwrap().value().to_vec();
            id = serde_json::from_slice::<Schema>(&schema)
                .unwrap()
                .id
                .unwrap();
            assert!(tx.register_history(name, id + 1).is_err());
            tx.register_history(name, id)?;
            tx.commit()?;
            let tx = db.begin_write()?;
            assert!(tx.tx.get(HISTORY_MARKER).unwrap().is_some());
            tx.commit()?;
        }
        let first;
        let second;
        {
            let engine = Engine::open(&root).unwrap();
            let mut sql = engine.session();
            first = now()?;
            for query in [
                "BEGIN",
                "UPDATE t SET v=10 WHERE id=1",
                "UPDATE t SET v=20 WHERE id=1",
                "COMMIT",
                "UPDATE unprotected SET v=1 WHERE id=1",
            ] {
                sql.execute(query, &[], false).unwrap();
            }
            second = now()?;
            for query in [
                "BEGIN",
                "UPDATE t SET v=30 WHERE id=1",
                "ROLLBACK",
                "DELETE FROM t WHERE id=1",
            ] {
                sql.execute(query, &[], false).unwrap();
            }
            assert!(sql.execute("DROP TABLE t", &[], false).is_err());
        }
        {
            let db = Database::builder().open(&data)?;
            let read = db.begin_read()?;
            let row = row_key(name, 1);
            let decode = |bytes: Vec<u8>| serde_json::from_slice::<Vec<Cell>>(&bytes).unwrap();
            assert_eq!(
                decode(read.history_row(name, id, &row, first)?.unwrap()),
                vec![Cell::Int(1), Cell::Null]
            );
            assert_eq!(
                decode(read.history_row(name, id, &row, second)?.unwrap()),
                vec![Cell::Int(1), Cell::Int(20)]
            );
            assert!(read.history_row(name, id, &row, now()?)?.is_none());
            assert!(read.history_row(name, id + 1, &row, first).is_err());
            let rule = decode_rule(
                &read
                    .snapshot
                    .get(key(RULE, name.as_bytes()))
                    .unwrap()
                    .unwrap(),
            )?;
            assert!(read.history_row(name, id, &row, rule.baseline).is_err());
            assert!(read.history_row(name, id, &row, 0).is_err());
            assert!(read.history_row(name, id, &row, u64::MAX).is_err());
            assert!(
                read.history_row("default.unprotected", id, &row, first)
                    .is_err()
            );
            let versions = read
                .snapshot
                .iterator(IteratorMode::From(VERSION, rocksdb::Direction::Forward))
                .map(|x| x.unwrap())
                .take_while(|(k, _)| k.starts_with(VERSION))
                .count();
            assert_eq!(versions, 2); // one for the two updates, one for delete
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
