//! Explicitly registered row preimages, committed with the authoritative rows.
use super::*;
use crate::types::{HistoryProtectedDdl, Schema};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

const RULE: &[u8] = b"\x02pitr-rule/";
const VERSION: &[u8] = b"\x02pitr-version/";
const POLICY: &[u8] = b"\x02pitr-policy/";
const CLOCK: &[u8] = b"\x02pitr-clock";
const HLC: &[u8] = b"\x02pitr-hlc";
const LIFECYCLE: &[u8] = b"\x02pitr-lifecycle/";
const CATALOG_VERSION: &[u8] = b"\x02pitr-catalog-version/";
const CATALOG_BASELINE: &[u8] = b"\x02pitr-catalog-baseline/";
const ROW_PREFIX: &[u8] = b"\x01rows_v1\0";
const CATALOG_PREFIX: &[u8] = b"\x01catalog_v1\0";
pub(super) const LAYOUT_SUFFIX: &[u8] = b"+pitr-v1";
const LAYOUT_SUFFIX_V2: &[u8] = b"+pitr-v2";
const LAYOUT_SUFFIX_V3: &[u8] = b"+pitr-v3";
const LAYOUT_SUFFIX_V4: &[u8] = b"+pitr-v4";
const LAYOUT_SUFFIX_V5: &[u8] = b"+pitr-v5";
const LAYOUT_SUFFIX_V6: &[u8] = b"+pitr-v6";
const LAYOUT_SUFFIX_V7: &[u8] = b"+pitr-v7";

pub(super) fn base_layout(marker: &[u8]) -> &[u8] {
    marker
        .strip_suffix(LAYOUT_SUFFIX_V7)
        .or_else(|| marker.strip_suffix(LAYOUT_SUFFIX_V6))
        .or_else(|| marker.strip_suffix(LAYOUT_SUFFIX_V5))
        .or_else(|| marker.strip_suffix(LAYOUT_SUFFIX_V4))
        .or_else(|| marker.strip_suffix(LAYOUT_SUFFIX_V3))
        .or_else(|| marker.strip_suffix(LAYOUT_SUFFIX_V2))
        .or_else(|| marker.strip_suffix(LAYOUT_SUFFIX))
        .unwrap_or(marker)
}
pub(super) fn protected_layout(marker: &[u8]) -> bool {
    marker.ends_with(LAYOUT_SUFFIX)
        || marker.ends_with(LAYOUT_SUFFIX_V2)
        || marker.ends_with(LAYOUT_SUFFIX_V3)
        || marker.ends_with(LAYOUT_SUFFIX_V4)
        || marker.ends_with(LAYOUT_SUFFIX_V5)
        || marker.ends_with(LAYOUT_SUFFIX_V6)
        || marker.ends_with(LAYOUT_SUFFIX_V7)
}
pub(super) fn plain_row_layout(marker: &[u8]) -> bool {
    protected_layout(marker) && base_layout(marker) == b"&str:&[u8]"
}

pub(super) fn preserve_layout(marker: Option<&[u8]>, layout: &[u8]) -> Vec<u8> {
    if marker.is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V7)) {
        [layout, LAYOUT_SUFFIX_V7].concat()
    } else if marker.is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V6)) {
        [layout, LAYOUT_SUFFIX_V6].concat()
    } else if marker.is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V5)) {
        [layout, LAYOUT_SUFFIX_V5].concat()
    } else if marker.is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V4)) {
        [layout, LAYOUT_SUFFIX_V4].concat()
    } else if marker.is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V3)) {
        [layout, LAYOUT_SUFFIX_V3].concat()
    } else if marker.is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V2)) {
        [layout, LAYOUT_SUFFIX_V2].concat()
    } else if marker.is_some_and(protected_layout) {
        [layout, LAYOUT_SUFFIX].concat()
    } else {
        layout.to_vec()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Rule {
    id: u64,
    baseline: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline_logical: Option<u32>,
    schema: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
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
        match self.baseline_logical {
            Some(logical) => {
                at > (HistoryTime {
                    physical: self.baseline,
                    logical,
                })
            }
            None => at.physical > self.baseline,
        }
    }
}

pub(crate) struct NewHistoryPolicy<'a> {
    pub(crate) policy_key: &'a str,
    pub(crate) table: &'a str,
    pub(crate) id: u64,
    pub(crate) hours: u32,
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
struct Policy {
    table: String,
    id: u64,
    hours: u32,
    #[serde(default = "hour_unit")]
    unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    length: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_name: Option<String>,
    #[serde(default = "table_level", skip_serializing_if = "is_table_level")]
    level: String,
}

fn table_level() -> String {
    "table".into()
}
fn is_table_level(level: &String) -> bool {
    level == "table"
}

fn hour_unit() -> String {
    "h".to_owned()
}

impl Policy {
    fn set_range(&mut self, length: u32, unit: &str) {
        self.unit = unit.to_owned();
        // Old readers reject values over 100 instead of interpreting days,
        // months or years as hours.
        self.hours = if unit == "h" { length } else { 101 };
        self.length = if unit == "h" { None } else { Some(length) };
    }

    fn range_length(&self) -> Result<u32> {
        let length = if self.unit == "h" && self.length.is_none() {
            self.hours
        } else if self.unit != "h" && self.hours == 101 {
            self.length
                .ok_or_else(|| io::Error::other("invalid PITR range"))?
        } else {
            return Err(io::Error::other("invalid PITR range"));
        };
        if length > 100 {
            return Err(io::Error::other("invalid PITR range"));
        }
        Ok(length)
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
    pub(crate) account_name: Option<String>,
    pub(crate) database: String,
    pub(crate) table: String,
    pub(crate) object_id: u64,
    pub(crate) uuid: Option<String>,
    pub(crate) created: u64,
    pub(crate) modified: Option<u64>,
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
    *end.last_mut().unwrap() += 1;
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
        let created = if let Some(created) = policy.created {
            created
        } else {
            if policy.level != "table" {
                return Err(io::Error::other("missing PITR creation time"));
            }
            let rule = source
                .raw_get(&key(RULE, policy.table.as_bytes()))?
                .ok_or_else(|| io::Error::other("missing history rule"))?;
            let rule = decode_rule(&rule)?;
            if rule.id != policy.id {
                return Err(io::Error::other("history table identity mismatch"));
            }
            rule.baseline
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
            created,
            modified: policy.modified,
            length,
            unit: policy.unit,
        });
    }
    Ok(output)
}

impl ReadTransaction {
    /// Latest published history timestamp in this Rocks snapshot, not an external wall-clock sample.
    #[allow(dead_code)] // Shared with the transaction and history owners when integrated.
    pub(crate) fn history_time(&self) -> Result<Option<HistoryTime>> {
        let clock = self.snapshot.get(CLOCK).map_err(io::Error::other)?;
        let physical = match clock {
            None => return Ok(None),
            Some(bytes) if bytes.len() == 16 => u64::from_be_bytes(bytes[..8].try_into().unwrap()),
            Some(_) => return Err(io::Error::other("invalid history clock")),
        };
        let hlc = match self.snapshot.get(HLC).map_err(io::Error::other)? {
            None => HistoryTime {
                physical,
                logical: 0,
            },
            Some(bytes) if bytes.len() == 12 => HistoryTime {
                physical: u64::from_be_bytes(bytes[..8].try_into().unwrap()),
                logical: u32::from_be_bytes(bytes[8..].try_into().unwrap()),
            },
            Some(_) => return Err(io::Error::other("invalid history logical clock")),
        };
        Ok(Some(hlc.max(HistoryTime {
            physical,
            logical: 0,
        })))
    }

    pub(crate) fn history_policies(&self) -> Result<Vec<PolicyInfo>> {
        policies(table::Source::Read(self))
    }
}

impl WriteTransaction {
    #[allow(dead_code)] // The production pair publisher is not connected yet.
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
            let id = u64::from_be_bytes(key[prefix.len()..].try_into().unwrap());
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
        if at <= policy.created.unwrap_or(0)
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
            let id = u64::from_be_bytes(key[prefix.len()..].try_into().unwrap());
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
            let value = snapshot.history_preimage(id, &row, point)?.flatten();
            if let Some(bytes) = value {
                total = total.saturating_add(row.len() + bytes.len());
                if total > crate::types::MAX_SCAN {
                    return Err(io::Error::other("PITR restore exceeds byte budget"));
                }
                let decoded: crate::types::Row =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                if decoded.len() != schema.fields.len()
                    || !valid_historical_identity(table, &schema, &decoded, &row)?
                {
                    return Err(io::Error::other("invalid historical row identity"));
                }
                rows.push((row, bytes));
            }
        }
        Ok(DroppedTable { schema, rows })
    }
    pub(crate) fn history_policies(&self) -> Result<Vec<PolicyInfo>> {
        policies(table::Source::Write(self))
    }
}

fn valid_historical_identity(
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
        Ok(crate::storage::primary_row_key(table, schema, row)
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
    /// Upgrade previously skipped no-primary tables before sessions can write.
    /// The newly registered tables start at this transaction's commit, not at
    /// the older policy time, because their earlier mutations were not recorded.
    pub(crate) fn upgrade_no_primary_history(&self) -> Result<()> {
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        if marker.ends_with(LAYOUT_SUFFIX_V7) {
            return Ok(());
        }
        let policies = policy_entries(table::Source::Write(self))?;
        if policies.is_empty() {
            return Ok(());
        }
        let tables = self.catalog_tables()?;
        let catalog_bytes = tables.iter().try_fold(0usize, |total, (name, schema)| {
            let bytes = serde_json::to_vec(schema).map_err(io::Error::other)?;
            Ok::<_, io::Error>(total.saturating_add(name.len()).saturating_add(bytes.len()))
        })?;
        let mut checks = 0usize;
        let mut scan_bytes = 0usize;
        for (physical, schema) in &tables {
            if marker.ends_with(LAYOUT_SUFFIX_V6) {
                break;
            }
            if !schema.primary.is_empty() || schema.view || self.history_registered(physical)? {
                continue;
            }
            let mut covered = false;
            for (_, policy) in &policies {
                checks = checks.saturating_add(1);
                if checks > crate::types::MAX_SCAN / 64 {
                    return Err(io::Error::other("PITR upgrade exceeds matching budget"));
                }
                covered |= covers(policy, physical, schema)?;
            }
            if !covered {
                continue;
            }
            // validate_shape scans the catalog for inbound references. Bound
            // the aggregate work instead of applying only a per-table limit.
            scan_bytes = scan_bytes.saturating_add(catalog_bytes);
            if scan_bytes > crate::types::MAX_SCAN {
                return Err(io::Error::other("PITR upgrade exceeds catalog scan budget"));
            }
            if let Err(error) = validate_shape(self, physical, schema) {
                if error.kind() == io::ErrorKind::Unsupported {
                    continue;
                }
                return Err(error);
            }
            if generation::published(self, physical)? {
                continue;
            }
            self.ensure_table_history(
                physical,
                schema
                    .id
                    .ok_or_else(|| io::Error::other("missing history table identity"))?,
            )?;
            #[cfg(test)]
            crate::ownership::checkpoint("pitr_upgrade_rule")
                .map_err(|error| io::Error::other(error.message))?;
        }
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        self.tx
            .put(
                b"\0rows_v1",
                [base_layout(&marker), LAYOUT_SUFFIX_V7].concat(),
            )
            .map_err(io::Error::other)?;
        #[cfg(test)]
        crate::ownership::checkpoint("pitr_upgrade_marker")
            .map_err(|error| io::Error::other(error.message))?;
        for (policy_key, policy) in policies {
            if policy.level == "database" {
                self.history.catalog_baselines.borrow_mut().push(policy_key);
            }
        }
        Ok(())
    }

    fn enable_hierarchy(&self) -> Result<()> {
        self.enable_policy_directory()?;
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        self.tx
            .put(
                b"\0rows_v1",
                [
                    base_layout(&marker),
                    if marker.ends_with(LAYOUT_SUFFIX_V7) {
                        LAYOUT_SUFFIX_V7
                    } else if marker.ends_with(LAYOUT_SUFFIX_V6) {
                        LAYOUT_SUFFIX_V6
                    } else if marker.ends_with(LAYOUT_SUFFIX_V5) {
                        LAYOUT_SUFFIX_V5
                    } else if marker.ends_with(LAYOUT_SUFFIX_V4) {
                        LAYOUT_SUFFIX_V4
                    } else {
                        LAYOUT_SUFFIX_V3
                    },
                ]
                .concat(),
            )
            .map_err(io::Error::other)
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
        if generation::published(self, physical)? {
            return Ok(());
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
    fn enable_policy_directory(&self) -> Result<()> {
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        if marker.as_slice() != b"&str:&[u8]"
            && !plain_row_layout(&marker)
            && !columns::column_layout(&marker)
        {
            return Err(io::Error::other("unsupported row layout for PITR"));
        }
        self.tx
            .put(
                b"\0rows_v1",
                [
                    base_layout(&marker),
                    if marker.ends_with(LAYOUT_SUFFIX_V7) {
                        LAYOUT_SUFFIX_V7
                    } else if marker.ends_with(LAYOUT_SUFFIX_V6) {
                        LAYOUT_SUFFIX_V6
                    } else if marker.ends_with(LAYOUT_SUFFIX_V5) {
                        LAYOUT_SUFFIX_V5
                    } else if marker.ends_with(LAYOUT_SUFFIX_V4) {
                        LAYOUT_SUFFIX_V4
                    } else if marker.ends_with(LAYOUT_SUFFIX_V3) {
                        LAYOUT_SUFFIX_V3
                    } else {
                        LAYOUT_SUFFIX_V2
                    },
                ]
                .concat(),
            )
            .map_err(io::Error::other)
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
        if generation::published(self, table)? {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PITR cannot drop a table with a published generation",
            ));
        }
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
        self.tx
            .put(
                &lifecycle_key,
                serde_json::to_vec(&lifecycle).map_err(io::Error::other)?,
            )
            .map_err(io::Error::other)?;
        self.tx.delete(rule_key).map_err(io::Error::other)?;
        self.record_catalog_preimage(table.as_bytes(), Some(&current))?;
        self.tx.delete(catalog_key).map_err(io::Error::other)?;
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        self.tx
            .put(
                b"\0rows_v1",
                [
                    base_layout(&marker),
                    if marker.ends_with(LAYOUT_SUFFIX_V7) {
                        LAYOUT_SUFFIX_V7
                    } else if marker.ends_with(LAYOUT_SUFFIX_V6) {
                        LAYOUT_SUFFIX_V6
                    } else {
                        LAYOUT_SUFFIX_V5
                    },
                ]
                .concat(),
            )
            .map_err(io::Error::other)?;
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
        if generation::published(self, table)? {
            return Err(io::Error::other(
                "PITR requires rows outside a published generation",
            ));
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
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        if marker.as_slice() != b"&str:&[u8]"
            && !plain_row_layout(&marker)
            && !columns::column_layout(&marker)
        {
            return Err(io::Error::other("unsupported row layout for PITR"));
        }
        if !protected_layout(&marker) {
            self.tx
                .put(b"\0rows_v1", [marker.as_ref(), LAYOUT_SUFFIX].concat())
                .map_err(io::Error::other)?;
        }
        let rule = Rule {
            id,
            baseline: 0,
            baseline_logical: None,
            schema: schema.to_vec(),
        };
        self.tx
            .put(
                &rule_key,
                serde_json::to_vec(&rule).map_err(io::Error::other)?,
            )
            .map_err(io::Error::other)?;
        self.history.registrations.borrow_mut().push(rule_key);
        self.history.enabled.set(Some(true));
        Ok(())
    }

    pub(crate) fn create_history_policy(&self, policy: NewHistoryPolicy<'_>) -> Result<()> {
        let NewHistoryPolicy {
            policy_key,
            table,
            id,
            hours,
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
        if !(1..=100).contains(&hours) || !["h", "d", "mo", "y"].contains(&unit) {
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
        self.enable_hierarchy()?;
        let marker = self
            .tx
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing row layout"))?;
        self.tx
            .put(
                b"\0rows_v1",
                [base_layout(&marker), LAYOUT_SUFFIX_V7].concat(),
            )
            .map_err(io::Error::other)?;
        let mut policy = Policy {
            table: table.to_owned(),
            id,
            hours,
            unit: hour_unit(),
            length: None,
            uuid: None,
            created: None,
            modified: None,
            account_name: Some(account_name.to_owned()),
            level: level.to_owned(),
        };
        policy.set_range(hours, unit);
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
                if generation::published(self, &physical)? {
                    continue;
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
        self.tx
            .put(
                policy_key,
                serde_json::to_vec(&policy).map_err(io::Error::other)?,
            )
            .map_err(io::Error::other)
    }

    pub(crate) fn alter_history_policy(
        &self,
        policy: &str,
        hours: u32,
        unit: &str,
        if_exists: bool,
    ) -> Result<()> {
        if hours > 100 || !["h", "d", "mo", "y"].contains(&unit) {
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
        self.enable_policy_directory()?;
        value.set_range(hours, unit);
        self.history.policies.borrow_mut().push(policy_key.clone());
        self.tx
            .put(
                policy_key,
                serde_json::to_vec(&value).map_err(io::Error::other)?,
            )
            .map_err(io::Error::other)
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
                    self.tx.delete(rule_key).map_err(io::Error::other)?;
                }
            }
        }
        #[cfg(test)]
        crate::ownership::checkpoint("pitr_drop_rule").map_err(|e| io::Error::other(e.message))?;
        self.tx
            .delete(key(CATALOG_BASELINE, &policy_key[POLICY.len()..]))
            .map_err(io::Error::other)?;
        self.tx.delete(policy_key).map_err(io::Error::other)
    }

    pub(crate) fn restore_history_policy(
        &self,
        policy_key: &str,
        table: &str,
        at: u64,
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
        if at <= policy.created.unwrap_or(0) {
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
            physical: u64::from_be_bytes(baseline[..8].try_into().unwrap()),
            logical: u32::from_be_bytes(baseline[8..].try_into().unwrap()),
        };
        let point = HistoryTime {
            physical: at,
            logical: 0,
        };
        if point <= baseline
            || at <= policy.created.unwrap_or(0)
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
                physical: u64::from_be_bytes(suffix[split + 1..split + 9].try_into().unwrap()),
                logical: u32::from_be_bytes(suffix[split + 9..split + 13].try_into().unwrap()),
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
            )?;
        }
        Ok(())
    }

    /// Reconstruct all row identities while holding the same single-writer
    /// transaction used for publishing the restored rows. Caller must abort on
    /// any error. This deliberately excludes indexed and dependent tables.
    pub(crate) fn restore_history(&self, table: &str, id: u64, at: u64) -> Result<()> {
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
        let physical_prefix = [ROW_PREFIX, row_prefix.as_bytes()].concat();
        for item in snapshot.snapshot.iterator(IteratorMode::From(
            &physical_prefix,
            rocksdb::Direction::Forward,
        )) {
            let (key, _) = item.map_err(io::Error::other)?;
            let Some(row) = key.strip_prefix(ROW_PREFIX) else {
                break;
            };
            if !row.starts_with(row_prefix.as_bytes()) {
                break;
            }
            keys.insert(String::from_utf8(row.to_vec()).map_err(io::Error::other)?);
            if keys.len() > crate::types::MAX_SCAN / 64 {
                return Err(io::Error::other("PITR restore exceeds row budget"));
            }
        }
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
            let stamp =
                u64::from_be_bytes(suffix[separator + 1..separator + 9].try_into().unwrap());
            if stamp >= at {
                keys.insert(row.to_owned());
                if keys.len() > crate::types::MAX_SCAN / 64 {
                    return Err(io::Error::other("PITR restore exceeds row budget"));
                }
            }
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
                    || !valid_historical_identity(table, &schema, &decoded, &row)?
                {
                    return Err(io::Error::other("invalid historical row identity"));
                }
            }
            desired.push((row, value));
        }
        let mut rows = self.open_table(crate::storage::ROWS)?;
        for (row, value) in desired {
            match value {
                Some(bytes) => {
                    rows.insert(row.as_str(), bytes.as_slice())?;
                }
                None => {
                    rows.remove(row.as_str())?;
                }
            }
            #[cfg(test)]
            crate::ownership::checkpoint("pitr_restore_row")
                .map_err(|err| io::Error::other(err.message))?;
        }
        Ok(())
    }

    fn record_catalog_preimage(&self, name: &[u8], old: Option<&[u8]>) -> Result<()> {
        let marker = self.tx.get(b"\0rows_v1").map_err(io::Error::other)?;
        if !marker
            .as_deref()
            .is_some_and(|m| m.ends_with(LAYOUT_SUFFIX_V7))
        {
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

    pub(super) fn history_write(
        &self,
        rows: bool,
        prefix: &[u8],
        key_bytes: &[u8],
        old: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<()> {
        if !rows && prefix != CATALOG_PREFIX {
            return Ok(());
        }
        let enabled = match self.history.enabled.get() {
            Some(enabled) => enabled,
            None => {
                let enabled = self
                    .tx
                    .get(b"\0rows_v1")
                    .map_err(io::Error::other)?
                    .as_deref()
                    .is_some_and(protected_layout);
                self.history.enabled.set(Some(enabled));
                enabled
            }
        };
        if !enabled {
            return Ok(());
        }
        if prefix == CATALOG_PREFIX
            && let Some(bytes) = self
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
        if !rows {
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
        let rule = decode_rule(&bytes)?;
        let key = (rule.id, key_bytes.to_vec());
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
            None => (0, 0),
            Some(v) if v.len() == 16 => (
                u64::from_be_bytes(v[..8].try_into().unwrap()),
                u64::from_be_bytes(v[8..].try_into().unwrap()),
            ),
            Some(_) => return Err(io::Error::other("invalid history clock")),
        };
        // MO stores PITR policy times from the wall clock, while commit HLC
        // remains monotonic if that wall clock moves backwards.
        let wall_stamp = stamp;
        let stamp = wall_stamp.max(last);
        let sequence = sequence
            .checked_add(1)
            .ok_or_else(|| io::Error::other("history sequence exhausted"))?;
        self.tx
            .put(
                CLOCK,
                [stamp.to_be_bytes(), sequence.to_be_bytes()].concat(),
            )
            .map_err(io::Error::other)?;
        let hlc = {
            let saved = self.tx.get(HLC).map_err(io::Error::other)?;
            let saved = match saved {
                None => HistoryTime {
                    physical: last,
                    logical: 0,
                },
                Some(bytes) if bytes.len() == 12 => HistoryTime {
                    physical: u64::from_be_bytes(bytes[..8].try_into().unwrap()),
                    logical: u32::from_be_bytes(bytes[8..].try_into().unwrap()),
                },
                Some(_) => return Err(io::Error::other("invalid history logical clock")),
            };
            let saved = saved.max(HistoryTime {
                physical: last,
                logical: 0,
            });
            let hlc = HistoryTime::advance(saved, stamp)?;
            self.tx
                .put(
                    HLC,
                    [
                        hlc.physical.to_be_bytes().as_slice(),
                        hlc.logical.to_be_bytes().as_slice(),
                    ]
                    .concat(),
                )
                .map_err(io::Error::other)?;
            let marker = self
                .tx
                .get(b"\0rows_v1")
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing row layout"))?;
            self.tx
                .put(
                    b"\0rows_v1",
                    [
                        base_layout(&marker),
                        if marker.ends_with(LAYOUT_SUFFIX_V7) {
                            LAYOUT_SUFFIX_V7
                        } else if marker.ends_with(LAYOUT_SUFFIX_V6) {
                            LAYOUT_SUFFIX_V6
                        } else if marker.ends_with(LAYOUT_SUFFIX_V5) {
                            LAYOUT_SUFFIX_V5
                        } else {
                            LAYOUT_SUFFIX_V4
                        },
                    ]
                    .concat(),
                )
                .map_err(io::Error::other)?;
            hlc
        };
        for rule_key in registrations.iter() {
            let bytes = self
                .tx
                .get(rule_key)
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing history rule"))?;
            let mut rule = decode_rule(&bytes)?;
            rule.baseline = stamp;
            rule.baseline_logical = Some(hlc.logical);
            self.tx
                .put(
                    rule_key,
                    serde_json::to_vec(&rule).map_err(io::Error::other)?,
                )
                .map_err(io::Error::other)?;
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
            self.tx
                .put(
                    lifecycle_key,
                    serde_json::to_vec(&lifecycle).map_err(io::Error::other)?,
                )
                .map_err(io::Error::other)?;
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
            if policy.created.is_none() && policy.account_name.is_some() {
                policy.created = Some(wall_stamp);
                let ms = wall_stamp / 1_000_000;
                if ms >= 1 << 48 {
                    return Err(io::Error::other("PITR clock exceeds UUID range"));
                }
                policy.uuid = Some(format!(
                    "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
                    ms >> 16,
                    ms & 0xffff,
                    sequence >> 52,
                    0x8000 | ((sequence >> 48) & 0xf),
                    sequence & 0xffff_ffff_ffff
                ));
            }
            policy.modified = Some(wall_stamp);
            self.tx
                .put(
                    policy_key,
                    serde_json::to_vec(&policy).map_err(io::Error::other)?,
                )
                .map_err(io::Error::other)?;
        }
        for policy_key in catalog_baselines.iter() {
            let name = policy_key
                .strip_prefix(POLICY)
                .ok_or_else(|| io::Error::other("invalid PITR policy key"))?;
            self.tx
                .put(
                    key(CATALOG_BASELINE, name),
                    [
                        hlc.physical.to_be_bytes().as_slice(),
                        hlc.logical.to_be_bytes().as_slice(),
                    ]
                    .concat(),
                )
                .map_err(io::Error::other)?;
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
            self.tx.put(version, value).map_err(io::Error::other)?;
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
            self.tx.put(&version, value).map_err(io::Error::other)?;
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
    #[allow(dead_code)] // Internal owner API until the SQL restore path is implemented.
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
        self.snapshot
            .get(key(ROW_PREFIX, row.as_bytes()))
            .map_err(io::Error::other)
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
            let time = u64::from_be_bytes(key[prefix.len()..prefix.len() + 8].try_into().unwrap());
            if time < at.physical {
                continue;
            }
            let (logical, old) = match value.first() {
                Some(0) if value.len() == 1 => (0, None),
                Some(1) => (0, Some(&value[1..])),
                Some(2) if value.len() == 5 => {
                    (u32::from_be_bytes(value[1..5].try_into().unwrap()), None)
                }
                Some(3) if value.len() >= 5 => (
                    u32::from_be_bytes(value[1..5].try_into().unwrap()),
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
        storage::{CATALOG, ROWS, row_key},
        types::Cell,
    };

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
    fn legacy_hierarchy_registers_no_primary_only_from_upgrade_commit() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-upgrade-{}-{}",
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
                .execute("INSERT INTO t VALUES(7),(7)", &[], false)
                .unwrap();
            session
                .execute("CREATE PITR p FOR DATABASE default RANGE 1 'h'", &[], false)
                .unwrap();
        }
        // Construct the old on-disk state: the older hierarchy policy skipped
        // this table entirely. This is a fixture, not an old-binary test.
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let tx = db.begin_write()?;
            tx.tx
                .delete(key(RULE, b"default.t"))
                .map_err(io::Error::other)?;
            tx.tx
                .delete(key(CATALOG_BASELINE, b"p"))
                .map_err(io::Error::other)?;
            tx.tx
                .put(b"\0rows_v1", b"&str:&[u8]+pitr-v5")
                .map_err(io::Error::other)?;
            tx.commit()?;
        }
        let before = now()?;
        let id;
        let baseline;
        {
            let engine = Engine::open(&root).unwrap();
            drop(engine);
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let read = db.begin_read()?;
            let rule = decode_rule(
                &read
                    .snapshot
                    .get(key(RULE, b"default.t"))
                    .map_err(io::Error::other)?
                    .unwrap(),
            )?;
            id = rule.id;
            baseline = rule.baseline;
            assert!(baseline >= before);
            assert!(
                read.history_row("default.t", id, &row_key("default.t", 1), before)
                    .is_err()
            );
            assert!(
                read.snapshot
                    .get(b"\0rows_v1")
                    .map_err(io::Error::other)?
                    .unwrap()
                    .ends_with(LAYOUT_SUFFIX_V7)
            );
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            let before_sql = chrono::DateTime::from_timestamp(
                (before / 1_000_000_000) as i64,
                (before % 1_000_000_000) as u32,
            )
            .unwrap()
            .format("%Y-%m-%d %H:%M:%S%.9f")
            .to_string();
            let error = session
                .execute(
                    &format!("RESTORE ACCOUNT sys DATABASE default FROM PITR p '{before_sql}'"),
                    &[],
                    false,
                )
                .unwrap_err();
            assert!(error.message.contains("catalog baseline"), "{error:?}");
            session.execute("DELETE FROM t", &[], false).unwrap();
        }
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let read = db.begin_read()?;
            let value = read
                .history_row("default.t", id, &row_key("default.t", 1), baseline + 1)?
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<crate::types::Row>(&value).map_err(io::Error::other)?,
                vec![Cell::Int(7)]
            );
            let value = read
                .history_row("default.t", id, &row_key("default.t", 2), baseline + 1)?
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<crate::types::Row>(&value).map_err(io::Error::other)?,
                vec![Cell::Int(7)]
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn upgrade_fault_child() {
        let Ok(path) = std::env::var("MORS_TEST_PITR_UPGRADE_PATH") else {
            return;
        };
        let error = Engine::open(std::path::Path::new(&path))
            .err()
            .expect("upgrade must fail");
        assert!(error.message.contains("injected ownership failure"));
    }

    #[test]
    fn upgrade_catalog_fault_child() {
        let Ok(path) = std::env::var("MORS_TEST_PITR_UPGRADE_PATH") else {
            return;
        };
        let engine = Engine::open(std::path::Path::new(&path)).unwrap();
        let mut session = engine.session();
        let error = session
            .execute("CREATE TABLE c(v INT)", &[], false)
            .unwrap_err();
        assert!(error.message.contains("injected ownership failure"));
    }

    #[test]
    fn legacy_no_primary_upgrade_failure_and_kill_are_atomic() -> Result<()> {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for stage in [
            "pitr_upgrade_rule",
            "pitr_upgrade_marker",
            "pitr_catalog_baseline_staged",
        ] {
            for mode in ["fail", "crash"] {
                let root = std::env::temp_dir().join(format!(
                    "mors-pitr-upgrade-fault-{}-{stage}-{mode}-{}",
                    std::process::id(),
                    now()?
                ));
                {
                    let engine = Engine::open(&root).unwrap();
                    let mut s = engine.session();
                    s.execute("CREATE TABLE a(v INT)", &[], false).unwrap();
                    s.execute("CREATE TABLE b(v INT)", &[], false).unwrap();
                    s.execute("INSERT INTO a VALUES(7),(7)", &[], false)
                        .unwrap();
                    s.execute("INSERT INTO b VALUES(8)", &[], false).unwrap();
                    s.execute("CREATE PITR p FOR DATABASE default RANGE 1 'h'", &[], false)
                        .unwrap();
                }
                let data = root.join("mors.rocks");
                {
                    let db = Database::builder().open(&data)?;
                    let tx = db.begin_write()?;
                    for table in [b"default.a".as_slice(), b"default.b".as_slice()] {
                        tx.tx.delete(key(RULE, table)).map_err(io::Error::other)?;
                    }
                    tx.tx
                        .delete(key(CATALOG_BASELINE, b"p"))
                        .map_err(io::Error::other)?;
                    tx.tx
                        .put(b"\0rows_v1", b"&str:&[u8]+pitr-v5")
                        .map_err(io::Error::other)?;
                    tx.commit()?;
                }
                let log = root.join("child.log");
                let mut child = Command::new(std::env::current_exe()?)
                    .args([
                        "--exact",
                        "rocks::history::tests::upgrade_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_PITR_UPGRADE_PATH", &root)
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
                    if mode == "crash"
                        && std::fs::read_to_string(&log)?
                            .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        child.kill()?;
                        child.wait()?;
                        break;
                    }
                    if let Some(status) = child.try_wait()? {
                        assert!(
                            mode == "fail" && status.success(),
                            "{}",
                            std::fs::read_to_string(&log)?
                        );
                        break;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("PITR upgrade child timed out");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                {
                    let db = Database::builder().open(&data)?;
                    let read = db.begin_read()?;
                    assert_eq!(
                        read.snapshot
                            .get(b"\0rows_v1")
                            .map_err(io::Error::other)?
                            .unwrap()
                            .as_slice(),
                        b"&str:&[u8]+pitr-v5"
                    );
                    for table in [b"default.a".as_slice(), b"default.b".as_slice()] {
                        assert!(
                            read.snapshot
                                .get(key(RULE, table))
                                .map_err(io::Error::other)?
                                .is_none()
                        );
                    }
                    assert!(
                        read.snapshot
                            .get(key(CATALOG_BASELINE, b"p"))
                            .map_err(io::Error::other)?
                            .is_none()
                    );
                }
                drop(Engine::open(&root).unwrap());
                {
                    let db = Database::builder().open(&data)?;
                    let read = db.begin_read()?;
                    assert!(
                        read.snapshot
                            .get(b"\0rows_v1")
                            .map_err(io::Error::other)?
                            .unwrap()
                            .ends_with(LAYOUT_SUFFIX_V7)
                    );
                    for table in [b"default.a".as_slice(), b"default.b".as_slice()] {
                        assert!(
                            read.snapshot
                                .get(key(RULE, table))
                                .map_err(io::Error::other)?
                                .is_some()
                        );
                    }
                    assert!(
                        read.snapshot
                            .get(key(CATALOG_BASELINE, b"p"))
                            .map_err(io::Error::other)?
                            .is_some()
                    );
                }
                if stage == "pitr_catalog_baseline_staged" && mode == "fail" {
                    for catalog_mode in ["fail", "crash"] {
                        let log = root.join(format!("catalog-{catalog_mode}.log"));
                        let mut child = Command::new(std::env::current_exe()?)
                            .args([
                                "--exact",
                                "rocks::history::tests::upgrade_catalog_fault_child",
                                "--nocapture",
                            ])
                            .env("MORS_TEST_PITR_UPGRADE_PATH", &root)
                            .env(
                                if catalog_mode == "fail" {
                                    "MORS_TEST_OWNERSHIP_FAIL"
                                } else {
                                    "MORS_TEST_OWNERSHIP_CRASH"
                                },
                                "pitr_catalog_staged",
                            )
                            .stdout(Stdio::from(std::fs::File::create(&log)?))
                            .spawn()?;
                        let deadline = Instant::now() + Duration::from_secs(15);
                        loop {
                            if catalog_mode == "crash"
                                && std::fs::read_to_string(&log)?
                                    .contains("ownership-checkpoint:pitr_catalog_staged")
                            {
                                child.kill()?;
                                child.wait()?;
                                break;
                            }
                            if let Some(status) = child.try_wait()? {
                                assert!(
                                    catalog_mode == "fail" && status.success(),
                                    "{}",
                                    std::fs::read_to_string(&log)?
                                );
                                break;
                            }
                            if Instant::now() >= deadline {
                                let _ = child.kill();
                                let _ = child.wait();
                                panic!("PITR catalog child timed out");
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        let db = Database::builder().open(&data)?;
                        let read = db.begin_read()?;
                        assert!(
                            read.snapshot
                                .get(key(CATALOG_PREFIX, b"default.c"))
                                .map_err(io::Error::other)?
                                .is_none()
                        );
                        let prefix = [CATALOG_VERSION, b"default.c\0"].concat();
                        assert!(
                            read.snapshot
                                .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
                                .next()
                                .transpose()
                                .map_err(io::Error::other)?
                                .is_none_or(|(key, _)| !key.starts_with(&prefix))
                        );
                        assert!(
                            read.snapshot
                                .get(key(CATALOG_BASELINE, b"p"))
                                .map_err(io::Error::other)?
                                .is_some()
                        );
                    }
                }
                std::fs::remove_dir_all(root)?;
            }
        }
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
            id = serde_json::from_slice::<Schema>(
                tx.open_table(CATALOG)?.get("default.t")?.unwrap().value(),
            )
            .unwrap()
            .id
            .unwrap();
            tx.register_history("default.t", id)?;
            tx.history_test_clock = Some(physical - 2);
            tx.commit()?;
            let write = |key, value, stamp| -> Result<()> {
                let mut tx = db.begin_write()?;
                let bytes = serde_json::to_vec(&vec![Cell::Int(key), Cell::Int(value)]).unwrap();
                tx.open_table(ROWS)?
                    .insert(row_key("default.t", key).as_str(), bytes.as_slice())?;
                tx.history_test_clock = Some(stamp);
                tx.commit()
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
            tx.restore_history("default.t", id, physical)?;
            tx.commit()?;
            let rows = db.begin_read()?;
            for (key, value) in [(1, 10), (2, 21), (3, 31)] {
                let bytes = rows
                    .open_table(ROWS)?
                    .get(row_key("default.t", key).as_str())?
                    .unwrap()
                    .value()
                    .to_vec();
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
    fn legacy_equal_wall_time_remains_inclusive_after_upgrade() -> Result<()> {
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let physical = now()? - 1_000_000;
        let tx = db.begin_write()?;
        let row = row_key("default.t", 1);
        let rule = Rule {
            id: 101,
            baseline: physical - 2,
            baseline_logical: None,
            schema: Vec::new(),
        };
        tx.tx
            .put(key(RULE, b"default.t"), serde_json::to_vec(&rule).unwrap())
            .map_err(io::Error::other)?;
        tx.tx
            .put(key(ROW_PREFIX, row.as_bytes()), b"new")
            .map_err(io::Error::other)?;
        let version = [
            VERSION,
            &101u64.to_be_bytes(),
            row.as_bytes(),
            b"\0",
            &physical.to_be_bytes(),
            &1u64.to_be_bytes(),
        ]
        .concat();
        tx.tx.put(version, b"\x01old").map_err(io::Error::other)?;
        tx.commit()?;
        let read = db.begin_read()?;
        assert_eq!(
            read.history_row("default.t", 101, &row, physical - 1)?
                .as_deref(),
            Some(b"old".as_slice())
        );
        assert_eq!(
            read.history_row("default.t", 101, &row, physical)?
                .as_deref(),
            Some(b"new".as_slice())
        );
        Ok(())
    }

    #[test]
    fn policy_range_calendar_and_legacy_encoding() {
        let old: Policy =
            serde_json::from_str(r#"{"table":"default.t","id":1,"hours":2}"#).unwrap();
        assert_eq!(old.unit, "h");
        assert_eq!(old.range_length().unwrap(), 2);
        let mut newer = old;
        newer.set_range(2, "mo");
        let encoded = serde_json::to_value(&newer).unwrap();
        assert_eq!(encoded["hours"], 101); // Existing readers reject this range.
        assert_eq!(
            serde_json::from_value::<Policy>(encoded)
                .unwrap()
                .range_length()
                .unwrap(),
            2
        );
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
    fn legacy_policy_directory_remains_readable_after_upgrade() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-legacy-{}-{}",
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
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let tx = db.begin_write()?;
            let policy_key = key(POLICY, b"p");
            let bytes = tx.tx.get(&policy_key).unwrap().unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            for field in [
                "unit",
                "length",
                "uuid",
                "created",
                "modified",
                "account_name",
            ] {
                value.as_object_mut().unwrap().remove(field);
            }
            tx.tx
                .put(&policy_key, serde_json::to_vec(&value).unwrap())
                .unwrap();
            tx.tx.put(b"\0rows_v1", b"&str:&[u8]+pitr-v1").unwrap();
            tx.commit()?;
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            let before = session
                .execute(
                    "SELECT pitr_id, modified_time, pitr_unit FROM mo_catalog.mo_pitr",
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(
                before.rows,
                vec![vec![Cell::Null, Cell::Null, Cell::Text("h".into())]]
            );
            session
                .execute("ALTER PITR p RANGE 2 'd'", &[], false)
                .unwrap();
            let after = session
                .execute(
                    "SELECT pitr_id, pitr_length, pitr_unit FROM mo_catalog.mo_pitr",
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(
                after.rows,
                vec![vec![Cell::Null, Cell::Int(2), Cell::Text("d".into())]]
            );
        }
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let tx = db.begin_read()?;
            assert_eq!(
                tx.snapshot.get(b"\0rows_v1").unwrap().unwrap().as_slice(),
                b"&str:&[u8]+pitr-v7"
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn unknown_or_segmented_layout_cannot_be_registered_or_overwritten() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "mors-history-layout-{}-{}",
            std::process::id(),
            now()?
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                .unwrap();
        }
        {
            let db = Database::builder().open(root.join("mors.rocks"))?;
            let tx = db.begin_write()?;
            let schema = tx
                .open_table(CATALOG)?
                .get("default.t")?
                .unwrap()
                .value()
                .to_vec();
            let id = serde_json::from_slice::<Schema>(&schema)
                .unwrap()
                .id
                .unwrap();
            let marker = b"&str:&[u8]+sql-columns-v5+future-suffix";
            tx.tx.put(b"\0rows_v1", marker).unwrap();
            assert!(tx.register_history("default.t", id).is_err());
            assert!(tx.enable_column_layout().is_err());
            assert_eq!(tx.tx.get(b"\0rows_v1").unwrap().unwrap(), marker);
            tx.abort()?;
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
            baseline_logical: None,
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
        tx.tx
            .put(
                [
                    prefix.as_slice(),
                    &(at + 1).to_be_bytes(),
                    &1u64.to_be_bytes(),
                ]
                .concat(),
                [3],
            )
            .unwrap();
        tx.commit()?;
        assert!(
            db.begin_read()?
                .history_row("default.t", 101, &row, at)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn history_fault_child() {
        let Ok(path) = std::env::var("MORS_TEST_PITR_PATH") else {
            return;
        };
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
            assert!(protected_layout(&tx.tx.get(b"\0rows_v1").unwrap().unwrap()));
            tx.enable_column_layout()?;
            assert!(protected_layout(&tx.tx.get(b"\0rows_v1").unwrap().unwrap()));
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
